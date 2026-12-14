//! Stereo listening set for the Enhanced default spread pan. Each base-APU song in
//! `_local/nsf-examples/` is rendered three ways, for human A/B listening:
//! - `ours-enhanced-spread`: `NsfMachine` events -> `EnhancedRenderer` stems -> `flutz_mixer` with
//!   the default Enhanced strips from `ChiptuneMixerConfig` -> Famicom board filter per side.
//! - `ours-enhanced-center`: the same with every strip centred (the pre-spread sound).
//! - `nsfplay-spread`: NSFPlay `nsf2wav` in stereo with its "Spread Pan" preset values.
//!
//! Each WAV is scaled so its mid (L+R)/2 RMS sits at -20 dBFS; the per-file gain applies to both
//! sides, so stereo balance is preserved. Output: `_local/runtime-tests/spread-pan-listen/`.
//! `cargo run --release -p flutz_chiptune --example spread_listen_probe -- [--seconds N]`
#[path = "../../nsf_system/examples/support/nsfplay.rs"]
mod nsfplay;

use flutz_chiptune::{ChiptuneMixerConfig, RenderMode};
use flutz_core::StripId;
use flutz_mixer::{
    AudioBlockView, MixerEngine, MixerSettings, MixerStripControls, MixerStripIdentity,
    MixerStripInputView,
};
use nes_hardware::{BoundedEventBuffer, ChannelId, ChipId, ClockProfile, MasterTick, Region};
use nes_render_authentic::{BoardFilter, BoardProfile};
use nes_render_enhanced::{EnhancedRenderer, PanLayout};
use nsf_system::{ExecutionBudget, NsfMachine, StopReason};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Error = Box<dyn std::error::Error>;
const RATE: u32 = nsfplay::SAMPLE_RATE;
const BLOCK: u64 = 4096;
const TARGET_MID_DBFS: f64 = -20.0;

/// NSFPlay `NSFPanDialog::OnPanSpread` table at the pinned commit, in NSFPlay channel order:
/// APU (pulse 1, pulse 2, triangle, noise, DMC), FDS, MMC5 (pulse 1, pulse 2, PCM), 5B (A, B, C),
/// VRC6 (pulse 1, pulse 2, saw), VRC7 (FM 0-5), N163 (waves 0-7). 0 = left, 128 = centre.
const NSFPLAY_SPREAD: [i32; 29] = [
    128 - 64,
    128 + 64,
    128 - 10,
    128 + 10,
    128 - 6,
    128 + 8,
    128 - 80,
    128 + 80,
    128 + 6,
    128 - 70,
    128 + 70,
    128 + 15,
    128 - 90,
    128 + 90,
    128 + 10,
    128 - 30,
    128 + 30,
    128 - 70,
    128 + 70,
    128 - 90,
    128 + 90,
    128 - 20,
    128 + 20,
    128 - 40,
    128 + 40,
    128 - 75,
    128 + 75,
    128 - 99,
    128 + 99,
];
const NSFPLAY_CHIP_ORDER: [ChipId; 7] = [
    ChipId::Apu,
    ChipId::Fds,
    ChipId::Mmc5,
    ChipId::S5b,
    ChipId::Vrc6,
    ChipId::Vrc7,
    ChipId::N163,
];

type Stereo = (Vec<f32>, Vec<f32>);

fn main() -> Result<(), Error> {
    let mut seconds: u32 = 30;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--seconds" => {
                seconds = args.next().ok_or("--seconds requires a value")?.parse()?;
            }
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    if seconds == 0 {
        return Err("--seconds must be positive".into());
    }
    check_table()?;

    let root = nsfplay::repo_root();
    let examples = root.join("_local").join("nsf-examples");
    let out = root
        .join("_local")
        .join("runtime-tests")
        .join("spread-pan-listen");
    fs::create_dir_all(&out)?;
    let tool = nsfplay::Tool::open(nsfplay::default_tool_path())?;
    let mut nsfs: Vec<PathBuf> = fs::read_dir(&examples)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    nsfs.retain(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("nsf")));
    nsfs.sort();
    if nsfs.is_empty() {
        return Err(format!("no .nsf files in {}", examples.display()).into());
    }

    let mut readme = String::from(
        "Enhanced spread-pan listening set (song 1 of each base-APU example).\n\
         Per song:\n\
         - ours-enhanced-spread: our Enhanced renderer with the default spread pans (the new default).\n\
         - ours-enhanced-center: the same, every channel centred (previous sound).\n\
         - nsfplay-spread: NSFPlay with its mixer \"Spread Pan\" preset.\n\
         Listen for: pulse 1 left and pulse 2 right about as wide as NSFPlay; triangle, noise and\n\
         DMC near centre; no channel missing from either side; spread vs centre otherwise the same.\n\
         Levels: each file scaled to -20 dBFS mid RMS (gain on both sides). Our files start at\n\
         song init like NSFPlay's; small start offsets are expected.\n\
         Width = side RMS / mid RMS in dB (more negative = narrower); L-R = left minus right RMS.\n\n",
    );
    let _ = writeln!(
        readme,
        "{:<14} {:<22} {:>9} {:>8} {:>8}",
        "song", "source", "width dB", "L-R dB", "gain dB"
    );
    for nsf in &nsfs {
        let stem = short_name(nsf);
        println!("{stem}: rendering {seconds} s");
        let (spread, center) = render_ours(nsf, seconds)?;
        if center.0 != center.1 {
            return Err(format!("{stem}: centred render is not mono").into());
        }
        let reference = render_nsfplay(&tool, nsf, seconds, &out.join(format!("{stem}-raw.wav")))?;
        for (source, audio) in [
            ("ours-enhanced-spread", &spread),
            ("ours-enhanced-center", &center),
            ("nsfplay-spread", &reference),
        ] {
            let (width, balance, gain) =
                write_scaled(&out.join(format!("{stem}-{source}.wav")), audio)?;
            let line = format!("{stem:<14} {source:<22} {width:>9.2} {balance:>8.2} {gain:>8.2}");
            println!("{line}");
            let _ = writeln!(readme, "{line}");
        }
    }
    fs::write(out.join("README.txt"), readme)?;
    println!("wrote {} songs to {}", nsfs.len(), out.display());
    Ok(())
}

/// Our layout must be NSFPlay's spread table divided by 128.
fn check_table() -> Result<(), Error> {
    let ours: Vec<f64> = NSFPLAY_CHIP_ORDER
        .iter()
        .flat_map(|&chip| PanLayout::SPREAD.chip(chip).iter().copied())
        .collect();
    let theirs: Vec<f64> = NSFPLAY_SPREAD
        .iter()
        .map(|&v| f64::from(v - 128) / 128.0)
        .collect();
    if ours != theirs {
        return Err(
            format!("PanLayout::SPREAD differs from NSFPlay: {ours:?} vs {theirs:?}").into(),
        );
    }
    Ok(())
}

fn short_name(nsf: &Path) -> String {
    let name = nsf
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("nsf")
        .split(['(', '[', '-'])
        .next()
        .unwrap_or("nsf")
        .trim()
        .to_ascii_lowercase();
    let mut short: String = name
        .split_whitespace()
        .map(|word| {
            if word.chars().all(|c| c.is_ascii_alphabetic()) && word.len() > 3 {
                word.to_string()
            } else {
                word.chars().filter(char::is_ascii_alphanumeric).collect()
            }
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if short.is_empty() {
        short = "nsf".into();
    }
    // Disambiguate the three TMNT titles by their sequel numeral.
    let full = nsf.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if full.starts_with("Teenage Mutant Ninja Turtles III") {
        "tmnt3".into()
    } else if full.starts_with("Teenage Mutant Ninja Turtles II") {
        "tmnt2".into()
    } else if full.starts_with("Teenage Mutant Ninja Turtles") {
        "tmnt1".into()
    } else {
        short
    }
}

fn identity(index: usize, channel: ChannelId) -> MixerStripIdentity {
    MixerStripIdentity::ChipChannel {
        strip_id: StripId(index as u64),
        chip_id: channel.chip.as_u8(),
        channel_index: channel.index,
    }
}

/// Renders song 1 once and mixes the same stems with spread and centred strips.
fn render_ours(nsf: &Path, seconds: u32) -> Result<(Stereo, Stereo), Error> {
    let bytes = fs::read(nsf)?;
    let file = nsf_format::parse(&bytes)?;
    let clock = ClockProfile::ntsc();
    let mut machine = NsfMachine::new(&file, Region::Ntsc)?;
    let mut sink = BoundedEventBuffer::with_capacity(65_536);
    machine.start_track(&file, 0, &mut sink)?;
    let mut renderer = EnhancedRenderer::new(clock, RATE)?;

    let config = ChiptuneMixerConfig::load(&[], RenderMode::Enhanced);
    let spread_strips = config.strips();
    let center_controls = MixerStripControls::default();
    let mut engines = [
        MixerEngine::new(MixerSettings::default()),
        MixerEngine::new(MixerSettings::default()),
    ];
    let mut filters = [
        [
            BoardFilter::new(BoardProfile::Famicom, RATE)?,
            BoardFilter::new(BoardProfile::Famicom, RATE)?,
        ],
        [
            BoardFilter::new(BoardProfile::Famicom, RATE)?,
            BoardFilter::new(BoardProfile::Famicom, RATE)?,
        ],
    ];
    let mut outputs: [Stereo; 2] = Default::default();

    let mut events: Vec<_> = sink.drain().collect();
    let frames = u64::from(seconds) * u64::from(RATE);
    for frame in (BLOCK..frames)
        .step_by(BLOCK as usize)
        .chain(std::iter::once(frames))
    {
        let tick = MasterTick(
            (u128::from(frame) * u128::from(clock.master_hz.num()))
                .div_ceil(u128::from(RATE) * u128::from(clock.master_hz.den())) as u64,
        );
        loop {
            let report = machine.run_until(
                tick,
                &mut sink,
                ExecutionBudget {
                    max_cpu_cycles: 1_000_000,
                },
            )?;
            events.extend(sink.drain());
            match report.stop {
                StopReason::Reached => break,
                StopReason::SinkFull | StopReason::BudgetExhausted if report.cpu_cycles > 0 => {}
                stop => return Err(format!("machine stopped early: {stop:?}").into()),
            }
        }
        let split = events.partition_point(|event| event.at < tick);
        let stems = renderer.render_window(&events[..split], tick)?;
        events.drain(..split);
        if stems.len() != spread_strips.len()
            || stems
                .iter()
                .zip(&spread_strips)
                .any(|(stem, strip)| stem.channel != strip.channel)
        {
            return Err("Enhanced stems do not match the mixer strips".into());
        }

        for (set, engine) in engines.iter_mut().enumerate() {
            let views: Vec<MixerStripInputView<'_>> = stems
                .iter()
                .zip(&spread_strips)
                .enumerate()
                .map(|(i, (stem, strip))| MixerStripInputView {
                    identity: identity(i, strip.channel),
                    controls: if set == 0 {
                        strip.controls
                    } else {
                        center_controls
                    },
                    automatic_processing: false,
                    block: AudioBlockView::Split {
                        left: &stem.samples,
                        right: &stem.samples,
                        gain: 1.0,
                    },
                })
                .collect();
            let mixed = engine.mix_views(&views)?.output.frames;
            let [left_filter, right_filter] = &mut filters[set];
            for f in mixed {
                outputs[set]
                    .0
                    .push(left_filter.process(f64::from(f.left)) as f32);
                outputs[set]
                    .1
                    .push(right_filter.process(f64::from(f.right)) as f32);
            }
        }
    }
    let [spread, center] = outputs;
    if spread.0.len() as u64 != frames || center.0.len() as u64 != frames {
        return Err("render produced the wrong frame count".into());
    }
    Ok((spread, center))
}

fn render_nsfplay(
    tool: &nsfplay::Tool,
    nsf: &Path,
    seconds: u32,
    wav: &Path,
) -> Result<Stereo, Error> {
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut cmd = Command::new(&tool.exe);
    cmd.env("PATH", format!(r"{system_root}\System32"))
        .args(["-q", "-t", "1", "-l"])
        .arg((seconds * 1000).to_string())
        .args(["-f", "0", "-c", "2", "-s"])
        .arg(RATE.to_string())
        .args(["-C", "PLAY_ADVANCE=1"]);
    for (index, pan) in NSFPLAY_SPREAD.iter().enumerate() {
        cmd.arg("-C").arg(format!("CHANNEL_{index:02}_PAN={pan}"));
    }
    let output = cmd.arg(nsf).arg(wav).stdin(Stdio::null()).output()?;
    if !output.status.success() {
        return Err(format!(
            "nsf2wav failed on {}: {}",
            nsf.display(),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let audio = read_stereo(wav)?;
    fs::remove_file(wav)?;
    Ok(audio)
}

fn read_stereo(path: &Path) -> Result<Stereo, Error> {
    let bytes = fs::read(path)?;
    let bad = || format!("{}: not stereo PCM16 at {RATE} Hz", path.display());
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad().into());
    }
    let mut at = 12;
    let mut format_ok = false;
    while at + 8 <= bytes.len() {
        let length = u32::from_le_bytes(bytes[at + 4..at + 8].try_into()?) as usize;
        let body = bytes.get(at + 8..at + 8 + length).ok_or_else(bad)?;
        match &bytes[at..at + 4] {
            b"fmt " if body.len() >= 16 => {
                let u16_at = |o: usize| u16::from_le_bytes([body[o], body[o + 1]]);
                format_ok = u16_at(0) == 1
                    && u16_at(2) == 2
                    && u32::from_le_bytes(body[4..8].try_into().unwrap_or_default()) == RATE
                    && u16_at(14) == 16;
            }
            b"data" if format_ok => {
                let sample = |frame: &[u8; 4], o: usize| {
                    f32::from(i16::from_le_bytes([frame[o], frame[o + 1]])) / 32768.0
                };
                return Ok(body
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|frame| (sample(frame, 0), sample(frame, 2)))
                    .unzip());
            }
            _ => {}
        }
        at += 8 + length + (length & 1);
    }
    Err(bad().into())
}

fn rms(samples: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = samples.fold((0.0, 0usize), |(s, n), v| (s + v * v, n + 1));
    (sum / count.max(1) as f64).sqrt()
}

/// Writes stereo PCM16 scaled to the target mid RMS; returns (width dB, L-R dB, gain dB).
fn write_scaled(path: &Path, (left, right): &Stereo) -> Result<(f64, f64, f64), Error> {
    let pairs = || {
        left.iter()
            .zip(right)
            .map(|(&l, &r)| (f64::from(l), f64::from(r)))
    };
    let mid = rms(pairs().map(|(l, r)| (l + r) / 2.0));
    let side = rms(pairs().map(|(l, r)| (l - r) / 2.0));
    if mid == 0.0 || !mid.is_finite() {
        return Err(format!("{}: silent or non-finite", path.display()).into());
    }
    let peak = pairs().fold(0.0_f64, |p, (l, r)| p.max(l.abs()).max(r.abs()));
    let gain = (10f64.powf(TARGET_MID_DBFS / 20.0) / mid).min(0.98 / peak);
    let db = |v: f64| 20.0 * v.log10();
    let width = if side == 0.0 {
        f64::NEG_INFINITY
    } else {
        db(side / mid)
    };
    let balance = db(rms(pairs().map(|(l, _)| l)) / rms(pairs().map(|(_, r)| r)));

    let frames = left.len() as u32;
    let data_len = frames * 4;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    for v in [1u16, 2] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&RATE.to_le_bytes());
    b.extend_from_slice(&(RATE * 4).to_le_bytes());
    for v in [4u16, 16] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for (l, r) in pairs() {
        for v in [l, r] {
            b.extend_from_slice(&((v * gain * 32767.0).round() as i16).to_le_bytes());
        }
    }
    fs::write(path, b)?;
    Ok((width, balance, db(gain)))
}
