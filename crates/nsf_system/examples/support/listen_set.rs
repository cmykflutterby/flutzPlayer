use std::{
    fs,
    path::{Path, PathBuf},
};

use nes_hardware::{ClockProfile, MasterTick, Region};
use nes_render_authentic::{AuthenticRenderer, BoardFilter, BoardProfile};
use nes_render_enhanced::{ChannelGains, EnhancedRenderer};
use nsf_system::{ExecutionBudget, NsfMachine, StopReason};

use super::{mesen::Mesen, nsf_gen, nsfplay, Options};

const RATE: u32 = nsfplay::SAMPLE_RATE;
const CALIBRATION_TICKS: usize = 600;
const CALIBRATION_SECONDS: u64 = 1;
const TARGET_RMS: f64 = 0.1;
const APU_WRITE_START: u16 = 0x4000;
const APU_WRITE_END: u16 = 0x4017;

type Result<T> = std::result::Result<T, String>;

struct SetCase {
    stem: String,
    label: String,
    path: PathBuf,
    bytes: Vec<u8>,
    duration_ms: u32,
}

struct Capture {
    samples: Vec<i16>,
    first_write_cycle: u64,
}

fn sanitized_stem(value: &str) -> String {
    let mut stem = String::new();
    let mut separator = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            if separator && !stem.is_empty() {
                stem.push('-');
            }
            stem.push(ch.to_ascii_lowercase());
            separator = false;
        } else {
            separator = true;
        }
    }
    stem
}

fn fixture_case(out: &Path, family: &str, name: &str) -> Result<SetCase> {
    let spec = nsf_gen::family(family)
        .into_iter()
        .find(|spec| spec.name == name)
        .ok_or_else(|| format!("fixture generator has no {family}/{name} case"))?;
    let generated = nsf_gen::generate(spec)?;
    let path = out.join("inputs").join(format!("{name}.nsf"));
    fs::create_dir_all(path.parent().expect("fixture input has a parent"))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    fs::write(&path, &generated.bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(SetCase {
        stem: name.to_string(),
        label: format!("generated {family} fixture `{name}`"),
        path,
        bytes: generated.bytes,
        duration_ms: generated.min_render_ms,
    })
}

fn calibration_case(out: &Path) -> Result<SetCase> {
    let mut song = nsf_gen::Song::new(vec![nsf_gen::w(0x4015, 0x01), nsf_gen::w(0x4017, 0x40)]);
    song.case(
        "50% duty pulse 1, period $0FD, constant volume 15",
        &[nsf_gen::Channel::Pulse1],
        vec![(
            vec![
                nsf_gen::w(0x4000, 0xBF),
                nsf_gen::w(0x4002, 0xFD),
                nsf_gen::w(0x4003, 0x08),
            ],
            CALIBRATION_TICKS,
        )],
    );
    let generated = nsf_gen::generate(nsf_gen::Spec {
        family: "calibration",
        name: "calibration-tone".into(),
        title: "Pulse 1 calibration tone".into(),
        region: nsf_gen::Region::Ntsc,
        rate_ntsc_us: 16_639,
        rate_pal_us: 19_997,
        chips: 0,
        layout: nsf_gen::Layout::Flat { dmc_samples: false },
        song,
    })?;
    let path = out.join("inputs").join("calibration-tone.nsf");
    fs::create_dir_all(path.parent().expect("calibration input has a parent"))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    fs::write(&path, &generated.bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(SetCase {
        stem: "calibration-tone".into(),
        label: "50% duty pulse 1, period $0FD, constant volume 15".into(),
        path,
        bytes: generated.bytes,
        duration_ms: 10_000,
    })
}

fn base_apu_cases(root: &Path, out: &Path) -> Result<Vec<SetCase>> {
    let mut cases = Vec::new();
    for (family, name) in [
        ("pulse", "pulse1_tone"),
        ("triangle", "triangle_tone"),
        ("noise", "noise_tone"),
        ("dmc", "dmc_rates"),
        ("frame", "frame_modes"),
    ] {
        cases.push(fixture_case(out, family, name)?);
    }

    let test_dir = root.join("_local").join("nsf-tests").join("at");
    for name in [
        "db_apu.nsf",
        "dac_square.nsf",
        "dac_tnd0.nsf",
        "dac_tnd1.nsf",
        "dac_tnd2.nsf",
        "dac_tnd3.nsf",
        "tri_silence.nsf",
    ] {
        cases.push(file_case(&test_dir.join(name), 10_000)?);
    }

    let examples = root.join("_local").join("nsf-examples");
    for name in [
        "Dr. Mario (1990-07-27)(Nintendo R&D1)(Nintendo).nsf",
        "Mega Man 2 [RockMan 2 - Dr. Wily no Nazo] (1988-12-24)(Capcom).nsf",
        "Teenage Mutant Ninja Turtles [Gekikame Ninja Den] (1989-05-12)(Konami).nsf",
        "Teenage Mutant Ninja Turtles II - The Arcade Game [Teenage Mutant Ninja Turtles] (1990-12-07)(Konami).nsf",
        "Teenage Mutant Ninja Turtles III - The Manhattan Project [Teenage Mutant Ninja Turtles II - The Manhattan Project] (1991-12-13)(Konami).nsf",
        "Tetris (1989-11)(Nintendo R&D1)(Nintendo).nsf",
        "The Adventures Of Bayou Billy (SFX).nsf",
    ] {
        cases.push(file_case(&examples.join(name), 30_000)?);
    }

    Ok(cases)
}

fn file_case(path: &Path, duration_ms: u32) -> Result<SetCase> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let header = nsfplay::NsfHeader::read(&bytes)?;
    if header.songs == 0 {
        return Err(format!("{} has no songs", path.display()));
    }
    let stem = sanitized_stem(
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("{} has a non-UTF-8 filename", path.display()))?,
    );
    Ok(SetCase {
        stem,
        label: format!(
            "{}; subsong 1 of {}",
            path.file_name().unwrap_or_default().to_string_lossy(),
            header.songs
        ),
        path: path.to_path_buf(),
        bytes,
        duration_ms,
    })
}

fn mesen_input(case: &SetCase, out: &Path) -> Result<PathBuf> {
    let mut bytes = case.bytes.clone();
    if bytes.len() < 8 || &bytes[..5] != b"NESM\x1A" {
        return Err(format!("{} is not an NSF 1 file", case.path.display()));
    }
    bytes[7] = 1;
    let path = out
        .join("inputs")
        .join(format!("{}-mesen-track1.nsf", case.stem));
    fs::create_dir_all(path.parent().expect("Mesen input has a parent"))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

fn cpu_rate(pal: bool) -> u64 {
    if pal {
        1_662_607
    } else {
        1_789_773
    }
}

fn frames_at_cycle(cycle: u64, pal: bool) -> usize {
    (u128::from(cycle) * u128::from(RATE) / u128::from(cpu_rate(pal))) as usize
}

fn duration_frames(duration_ms: u32) -> u64 {
    u64::from(duration_ms) * u64::from(RATE) / 1000
}

fn render_ours(
    case: &SetCase,
    song: u32,
    first_write_cycle: u64,
    duration_frames: u64,
    board: BoardProfile,
) -> Result<(Vec<f32>, Vec<f32>)> {
    let header = nsfplay::NsfHeader::read(&case.bytes)?;
    let pal = header.plays_pal();
    let region = if pal { Region::Pal } else { Region::Ntsc };
    let clock = if pal {
        ClockProfile::pal()
    } else {
        ClockProfile::ntsc()
    };
    let file = nsf_format::parse(&case.bytes).map_err(|e| e.to_string())?;
    let mut machine = NsfMachine::new(&file, region).map_err(|e| e.to_string())?;
    let mut sink = nes_hardware::BoundedEventBuffer::with_capacity(65_536);
    machine
        .start_track(&file, (song - 1) as u8, &mut sink)
        .map_err(|e| e.to_string())?;

    let mut authentic = AuthenticRenderer::new(clock, RATE, board).map_err(|e| e.to_string())?;
    let mut enhanced = EnhancedRenderer::new(clock, RATE).map_err(|e| e.to_string())?;
    let mut enhanced_filter = BoardFilter::new(board, RATE).map_err(|e| e.to_string())?;
    let first_frame = frames_at_cycle(first_write_cycle, pal);
    let total_frames = first_frame as u64 + duration_frames + u64::from(RATE) / 2;
    let mut authentic_audio = Vec::new();
    let mut enhanced_audio = Vec::new();
    let mut events: Vec<_> = sink.drain().collect();

    for frame in (4096..total_frames)
        .step_by(4096)
        .chain(std::iter::once(total_frames))
    {
        let tick = MasterTick(
            (u128::from(frame) * u128::from(clock.master_hz.num()))
                .div_ceil(u128::from(RATE) * u128::from(clock.master_hz.den())) as u64,
        );
        loop {
            let report = machine
                .run_until(
                    tick,
                    &mut sink,
                    ExecutionBudget {
                        max_cpu_cycles: 1_000_000,
                    },
                )
                .map_err(|e| e.to_string())?;
            events.extend(sink.drain());
            match report.stop {
                StopReason::Reached => break,
                StopReason::SinkFull | StopReason::BudgetExhausted if report.cpu_cycles > 0 => {}
                stop => {
                    return Err(format!(
                        "{} stopped before its audio deadline: {stop:?}",
                        case.stem
                    ))
                }
            }
        }
        let split = events.partition_point(|event| event.at < tick);
        let window = &events[..split];
        authentic
            .render_window(window, tick, &mut authentic_audio)
            .map_err(|e| e.to_string())?;
        let stems = enhanced
            .render_window(window, tick)
            .map_err(|e| e.to_string())?;
        let frames = stems[0].samples.len();
        if stems.iter().any(|stem| stem.samples.len() != frames) {
            return Err(format!("{} has unlocked Enhanced stems", case.stem));
        }
        for index in 0..frames {
            let mixed = stems
                .iter()
                .map(|stem| f64::from(stem.samples[index]))
                .sum();
            enhanced_audio.push(enhanced_filter.process(mixed) as f32);
        }
        events.drain(..split);
    }

    let end = first_frame
        .checked_add(duration_frames as usize)
        .ok_or_else(|| format!("{} sample range overflow", case.stem))?;
    if authentic_audio.len() < end || enhanced_audio.len() < end {
        return Err(format!(
            "{} render is short: authentic {}, enhanced {}, need {end}",
            case.stem,
            authentic_audio.len(),
            enhanced_audio.len()
        ));
    }
    let clip = first_frame..end;
    Ok((
        authentic_audio[clip.clone()].to_vec(),
        enhanced_audio[clip].to_vec(),
    ))
}

fn capture_nsfplay(
    tool: &nsfplay::Tool,
    case: &SetCase,
    song: u32,
    duration_frames: u64,
    work: &Path,
) -> Result<Capture> {
    let raw = work.join(format!("{}-nsfplay.raw.wav", case.stem));
    let log = work.join(format!("{}-nsfplay.log", case.stem));
    let duration_ms = case.duration_ms.saturating_add(1500);
    let timed_config = ["LOG_CPU=3".to_string()];
    tool.render(&nsfplay::Render {
        nsf: &case.path,
        track: song,
        ms: duration_ms,
        mask: None,
        log: Some(&log),
        config: &timed_config,
        wav: &raw,
    })?;
    let log_text = fs::read_to_string(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let entries = nsfplay::parse_timed_log(&log_text)?;
    let first_write_cycle = entries
        .iter()
        .find_map(|entry| match &entry.event {
            nsfplay::TimedCpuLogEvent::Write { address, .. }
                if (APU_WRITE_START..=APU_WRITE_END).contains(address) =>
            {
                Some(entry.cycle)
            }
            _ => None,
        })
        .ok_or_else(|| format!("{} log has no base-APU write", case.stem))?;
    let pal = nsfplay::NsfHeader::read(&case.bytes)?.plays_pal();
    let first_frame = frames_at_cycle(first_write_cycle, pal);
    let samples = nsfplay::read_wav(&raw)?;
    let end = first_frame
        .checked_add(duration_frames as usize)
        .ok_or_else(|| format!("{} sample range overflow", case.stem))?;
    if samples.len() < end {
        return Err(format!(
            "{} NSFPlay WAV has {} samples, need {end}",
            case.stem,
            samples.len()
        ));
    }
    let samples = samples[first_frame..end].to_vec();
    fs::remove_file(&raw).map_err(|e| format!("{}: {e}", raw.display()))?;
    fs::remove_file(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    Ok(Capture {
        samples,
        first_write_cycle,
    })
}

fn capture_mesen(
    mesen: &mut Mesen,
    case: &SetCase,
    out: &Path,
    duration_frames: u64,
) -> Result<Capture> {
    let path = mesen_input(case, out)?;
    let raw = out.join(format!("{}-mesen.raw.wav", case.stem));
    let first_write_cycle = mesen
        .capture_nsf_wav(&path, duration_frames, &raw)
        .map_err(|e| e.to_string())?;
    let pal = nsfplay::NsfHeader::read(&case.bytes)?.plays_pal();
    let first_frame = frames_at_cycle(first_write_cycle, pal);
    let samples = nsfplay::read_stereo_wav_mono(&raw)?;
    let end = first_frame
        .checked_add(duration_frames as usize)
        .ok_or_else(|| format!("{} sample range overflow", case.stem))?;
    if samples.len() < end {
        return Err(format!(
            "{} Mesen WAV has {} samples, need {end}",
            case.stem,
            samples.len()
        ));
    }
    let samples = samples[first_frame..end].to_vec();
    fs::remove_file(&raw).map_err(|e| format!("{}: {e}", raw.display()))?;
    Ok(Capture {
        samples,
        first_write_cycle,
    })
}

fn rms_f32(samples: &[f32]) -> Result<f64> {
    if samples.is_empty() || samples.iter().any(|sample| !sample.is_finite()) {
        return Err("cannot calibrate empty or non-finite rendered audio".into());
    }
    Ok((samples
        .iter()
        .map(|sample| f64::from(*sample).powi(2))
        .sum::<f64>()
        / samples.len() as f64)
        .sqrt())
}

fn rms_i16(samples: &[i16]) -> Result<f64> {
    if samples.is_empty() {
        return Err("cannot calibrate empty PCM audio".into());
    }
    Ok((samples
        .iter()
        .map(|sample| (f64::from(*sample) / 32768.0).powi(2))
        .sum::<f64>()
        / samples.len() as f64)
        .sqrt())
}

fn write_f32(path: &Path, samples: &[f32], gain: f64) -> Result<(f64, i32)> {
    let pcm = samples
        .iter()
        .map(|sample| {
            let scaled = f64::from(*sample) * gain * 32768.0;
            if !scaled.is_finite() || scaled < -32768.0 || scaled > 32767.0 {
                return Err(format!("{} would clip after calibration", path.display()));
            }
            Ok(scaled.round() as i16)
        })
        .collect::<Result<Vec<_>>>()?;
    let stats = nsfplay::stats(&pcm);
    nsfplay::write_wav(path, &pcm)?;
    if nsfplay::read_wav(path)? != pcm {
        return Err(format!("{} PCM WAV round-trip differs", path.display()));
    }
    Ok((rms_i16(&pcm)?, stats.peak))
}

fn write_i16(path: &Path, samples: &[i16], gain: f64) -> Result<(f64, i32)> {
    let pcm = samples
        .iter()
        .map(|sample| {
            let scaled = f64::from(*sample) * gain;
            if !scaled.is_finite() || scaled < -32768.0 || scaled > 32767.0 {
                return Err(format!("{} would clip after calibration", path.display()));
            }
            Ok(scaled.round() as i16)
        })
        .collect::<Result<Vec<_>>>()?;
    let stats = nsfplay::stats(&pcm);
    nsfplay::write_wav(path, &pcm)?;
    if nsfplay::read_wav(path)? != pcm {
        return Err(format!("{} PCM WAV round-trip differs", path.display()));
    }
    Ok((rms_i16(&pcm)?, stats.peak))
}

fn loudness_table() -> String {
    let gains = ChannelGains::DEFAULT;
    let authentic = [
        95.88 / (8128.0 / 15.0 + 100.0) / 15.0,
        159.79 / (8227.0 / 15.0 + 100.0) / 15.0,
        159.79 / (12241.0 / 15.0 + 100.0) / 15.0,
        159.79 / (22638.0 / 127.0 + 100.0) / 127.0,
    ];
    let enhanced = [gains.pulse, gains.triangle, gains.noise, gains.dmc];
    let names = ["pulse", "triangle", "noise", "DMC"];
    let mut output = String::from("Enhanced/Authentic solo full-scale level per DAC step:\n");
    for index in 0..names.len() {
        let db = 20.0 * (enhanced[index] / authentic[index]).log10();
        output.push_str(&format!(
            "  {:8} {:0.7} / {:0.7} = {:+.2} dB\n",
            names[index], enhanced[index], authentic[index], db
        ));
    }
    output
}

fn calibration_gain(source_rms: f64) -> Result<f64> {
    if !source_rms.is_finite() || source_rms <= 0.0 {
        return Err(format!(
            "calibration source is silent or invalid (RMS {source_rms})"
        ));
    }
    let gain = TARGET_RMS / source_rms;
    if !gain.is_finite() || gain <= 0.0 {
        return Err(format!("invalid calibration gain {gain}"));
    }
    Ok(gain)
}

fn main_calibrate(
    tool: &nsfplay::Tool,
    mesen: &mut Mesen,
    calibration: &SetCase,
    out: &Path,
    board: BoardProfile,
) -> Result<(f64, f64, f64, f64, u64, u64)> {
    let frames = duration_frames(calibration.duration_ms);
    let nsfplay = capture_nsfplay(tool, calibration, 1, frames, out)?;
    let (authentic, enhanced) =
        render_ours(calibration, 1, nsfplay.first_write_cycle, frames, board)?;
    let mesen = capture_mesen(mesen, calibration, out, frames)?;
    let calibration_window = (RATE as usize * CALIBRATION_SECONDS as usize)
        ..(RATE as usize * (CALIBRATION_SECONDS as usize + 1));
    let rms_authentic = rms_f32(&authentic[calibration_window.clone()])?;
    let rms_enhanced = rms_f32(&enhanced[calibration_window.clone()])?;
    let rms_mesen = rms_i16(&mesen.samples[calibration_window.clone()])?;
    let rms_nsfplay = rms_i16(&nsfplay.samples[calibration_window])?;
    Ok((
        calibration_gain(rms_authentic)?,
        calibration_gain(rms_enhanced)?,
        calibration_gain(rms_mesen)?,
        calibration_gain(rms_nsfplay)?,
        nsfplay.first_write_cycle,
        mesen.first_write_cycle,
    ))
}

pub fn run(options: &Options) -> Result<()> {
    let board = options.board.unwrap_or(BoardProfile::Famicom);
    let root = nsfplay::repo_root();
    let out = options
        .out
        .clone()
        .unwrap_or_else(|| root.join("_local").join("runtime-tests").join("mesen-wav"))
        .join(options.run.as_deref().unwrap_or("base-apu"));
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;

    let mut cases = base_apu_cases(&root, &out)?;
    if let Some(only) = options.only.as_deref() {
        let names: Vec<_> = only.split(',').collect();
        for name in &names {
            if !cases.iter().any(|case| case.stem == *name) {
                return Err(format!("unknown base-APU case `{name}`"));
            }
        }
        cases.retain(|case| names.contains(&case.stem.as_str()));
    }
    let calibration = calibration_case(&out)?;
    let tool = nsfplay::Tool::open(options.tool.clone())?;
    let mut mesen = Mesen::open(&root).map_err(|e| e.to_string())?;
    mesen.configure_wave_capture();

    println!(
        "Base-APU set: {} items, output {}",
        cases.len(),
        out.display()
    );
    print!("{}", loudness_table());
    let (
        gain_authentic,
        gain_enhanced,
        gain_mesen,
        gain_nsfplay,
        calibration_nsfplay_cycle,
        calibration_mesen_cycle,
    ) = main_calibrate(&tool, &mut mesen, &calibration, &out, board)?;

    let mut readme = format!("Our renderer board profile: {:?}\n\n", board);
    readme.push_str(
        r#"Phase 8.6 base-APU listening set

Each item has four 48 kHz mono PCM16 WAVs, cropped to the first base-APU register write:
  <item>-ours-authentic.wav  Authentic renderer, board profile listed above
  <item>-ours-enhanced.wav  Enhanced renderer, standard channel gains and same board filter
  <item>-mesen.wav          Mesen 2.1.1 stereo capture, downmixed at centered panning
  <item>-nsfplay.wav        NSFPlay reference

The Authentic, Enhanced, Mesen and NSFPlay sources each use one fixed calibration gain for this
whole set. Calibration uses a 50% duty pulse-1 tone at period $0FD and constant volume 15. One
gain per source sets its RMS to -20 dBFS without changing source channel balance. Mesen receives a
copy of each NSF with its start-song header set to subsong 1; the original NSF bytes and player code
are unchanged. Mesen runs uncapped debugger steps with 48 kHz output, master/channel volumes 100,
centered panning, and EQ/reverb/crossfeed/stereo filtering disabled. Its stereo samples are averaged
to mono.

tri_silence.nsf alternates an audible triangle tone with held-DAC silence; it is NOT all silent.
The default Famicom profile AC-couples ours like the console and references. --board raw keeps the
DAC DC offset and note-stop DC steps, which are not part of the console's audible output.
The triangle fixture starts with timer periods 0, 1 and 2 (ultrasonic/near-Nyquist stress cases),
then periods $100 and $7FF (audible tone and sub-bass). Enhanced excludes harmonics above Nyquist.
The generated fixtures also cover the full pulse duty sweep, both noise modes, DMC rate sweep
and frame counter modes. Mesen/NSFPlay have their own output filtering; this is not a null test.

"#,
    );
    readme.push_str(&loudness_table());
    readme.push_str(&format!(
        "\nCalibration gains to -20 dBFS RMS:\n  Authentic: {gain_authentic:.8}\n  Enhanced: {gain_enhanced:.8}\n  Mesen: {gain_mesen:.8}\n  NSFPlay: {gain_nsfplay:.8}\nCalibration first-write cycles: NSFPlay {calibration_nsfplay_cycle}, Mesen {calibration_mesen_cycle}\n\nItems:\n"
    ));

    for case in cases {
        let frames = duration_frames(case.duration_ms);
        let nsfplay = capture_nsfplay(&tool, &case, 1, frames, &out)?;
        let (authentic, enhanced) =
            render_ours(&case, 1, nsfplay.first_write_cycle, frames, board)?;
        let mesen = capture_mesen(&mut mesen, &case, &out, frames)?;
        let files = [
            (
                "ours-authentic",
                write_f32(
                    &out.join(format!("{}-ours-authentic.wav", case.stem)),
                    &authentic,
                    gain_authentic,
                )?,
            ),
            (
                "ours-enhanced",
                write_f32(
                    &out.join(format!("{}-ours-enhanced.wav", case.stem)),
                    &enhanced,
                    gain_enhanced,
                )?,
            ),
            (
                "mesen",
                write_i16(
                    &out.join(format!("{}-mesen.wav", case.stem)),
                    &mesen.samples,
                    gain_mesen,
                )?,
            ),
            (
                "nsfplay",
                write_i16(
                    &out.join(format!("{}-nsfplay.wav", case.stem)),
                    &nsfplay.samples,
                    gain_nsfplay,
                )?,
            ),
        ];
        let pal = nsfplay::NsfHeader::read(&case.bytes)?.plays_pal();
        readme.push_str(&format!(
            "\n{} ({:.3}s, {}): {}\n",
            case.stem,
            frames as f64 / f64::from(RATE),
            if pal { "PAL" } else { "NTSC" },
            case.label
        ));
        readme.push_str(&format!(
            "  First-write cycles: NSFPlay {}, Mesen {}\n",
            nsfplay.first_write_cycle, mesen.first_write_cycle
        ));
        for (renderer, (rms, peak)) in files {
            readme.push_str(&format!("  {renderer}: RMS {:.6}, peak {}\n", rms, peak));
        }
        println!(
            "{} rendered ({:.3}s)",
            case.stem,
            frames as f64 / f64::from(RATE)
        );
    }

    fs::write(out.join("README.txt"), readme).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("README {}", out.join("README.txt").display());
    Ok(())
}
