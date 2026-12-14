//! Renders one NSF song through both the Authentic and Enhanced renderers from the same live
//! `NsfMachine` event stream, as full mixes and triangle-only solos, for human A/B listening.
//! `cargo run --release -p nsf_system --example nsf_listen_probe`
//! Options: `--nsf <path>` (default Tetris), `--song <1-based>` (default 1), `--seconds <n>`
//! (default 60), `--play authentic|enhanced|authentic-triangle|enhanced-triangle`.
#[path = "support/nsfplay.rs"]
mod nsfplay;

use nes_hardware::{BoundedEventBuffer, ChipId, ClockProfile, MasterTick, Region};
use nes_render_authentic::{AuthenticRenderer, BoardFilter, BoardProfile};
use nes_render_enhanced::EnhancedRenderer;
use nsf_system::{ExecutionBudget, NsfMachine, StopReason};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

type Error = Box<dyn std::error::Error>;
const RATE: u32 = 48_000;
const BLOCK: u64 = 4096;
const TRIANGLE: u8 = 2;
const VARIANTS: [&str; 4] = [
    "authentic",
    "enhanced",
    "authentic-triangle",
    "enhanced-triangle",
];

fn write(path: &Path, samples: &[f32]) -> Result<f64, Error> {
    let peak = samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    if samples.is_empty() || !peak.is_finite() || peak * 0.8 > 1.0 {
        return Err(format!(
            "{}: empty, non-finite or clipping (peak {peak})",
            path.display()
        )
        .into());
    }
    let pcm: Vec<i16> = samples
        .iter()
        .map(|&s| (s * 0.8 * 32767.0).round() as i16)
        .collect();
    nsfplay::write_wav(path, &pcm)?;
    if nsfplay::read_wav(path)? != pcm {
        return Err(format!("{}: PCM WAV round-trip differs", path.display()).into());
    }
    let rms = (pcm
        .iter()
        .map(|&s| (f64::from(s) / 32767.0).powi(2))
        .sum::<f64>()
        / pcm.len() as f64)
        .sqrt();
    println!(
        "WAV {} ({:.3} s, peak {peak:.6}, PCM RMS {rms:.6}, fixed gain 0.8)",
        path.display(),
        samples.len() as f64 / f64::from(RATE)
    );
    Ok(rms)
}

fn main() -> Result<(), Error> {
    let root = nsfplay::repo_root();
    let mut nsf = root
        .join("_local")
        .join("nsf-examples")
        .join("Tetris (1989-11)(Nintendo R&D1)(Nintendo).nsf");
    let mut song: u8 = 1;
    let mut seconds: u64 = 60;
    let mut play = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or(format!("{arg} requires a value"))?;
        match arg.as_str() {
            "--nsf" => nsf = PathBuf::from(value),
            "--song" => song = value.parse()?,
            "--seconds" => seconds = value.parse()?,
            "--play" if VARIANTS.contains(&value.as_str()) => play = Some(value),
            "--play" => return Err(format!("--play requires one of {VARIANTS:?}").into()),
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    if seconds == 0 {
        return Err("--seconds must be positive".into());
    }

    let bytes = fs::read(&nsf)?;
    let file = nsf_format::parse(&bytes)?;
    if song == 0 || song > file.header().songs {
        return Err(format!("--song must be 1..={}", file.header().songs).into());
    }
    let profile = ClockProfile::ntsc();
    let board = BoardProfile::Famicom;
    let mut machine = NsfMachine::new(&file, Region::Ntsc)?;
    let mut sink = BoundedEventBuffer::with_capacity(65_536);
    machine.start_track(&file, song - 1, &mut sink)?;

    let mut authentic = AuthenticRenderer::new(profile, RATE, board)?;
    let mut authentic_triangle = AuthenticRenderer::new(profile, RATE, board)?;
    let mut enhanced = EnhancedRenderer::new(profile, RATE)?;
    let mut mix_filter = BoardFilter::new(board, RATE)?;
    let mut triangle_filter = BoardFilter::new(board, RATE)?;
    let mut audio: [Vec<f32>; 4] = std::array::from_fn(|_| Vec::new());

    let mut events: Vec<_> = sink.drain().collect();
    let frames = seconds * u64::from(RATE);
    for frame in (BLOCK..frames)
        .step_by(BLOCK as usize)
        .chain(std::iter::once(frames))
    {
        let tick = MasterTick(
            (u128::from(frame) * u128::from(profile.master_hz.num()))
                .div_ceil(u128::from(RATE) * u128::from(profile.master_hz.den()))
                as u64,
        );
        let report = machine.run_until(
            tick,
            &mut sink,
            ExecutionBudget {
                max_cpu_cycles: 1_000_000,
            },
        )?;
        if report.stop != StopReason::Reached {
            return Err(format!("machine stopped early: {:?}", report.stop).into());
        }
        events.extend(sink.drain());
        // A completed CPU cycle can end just past the requested device deadline.
        let split = events.partition_point(|event| event.at < tick);
        let window = &events[..split];
        let triangle_only: Vec<_> = window
            .iter()
            .filter(|e| e.channel.chip == ChipId::Apu && e.channel.index == TRIANGLE)
            .copied()
            .collect();
        authentic.render_window(window, tick, &mut audio[0])?;
        authentic_triangle.render_window(&triangle_only, tick, &mut audio[2])?;
        let stems = enhanced.render_window(window, tick)?;
        let count = stems[0].samples.len();
        if stems.iter().any(|stem| stem.samples.len() != count) {
            return Err("Enhanced stems are not in lockstep".into());
        }
        for i in 0..count {
            let mixed: f64 = stems.iter().map(|s| f64::from(s.samples[i])).sum();
            audio[1].push(mix_filter.process(mixed) as f32);
            let tri = f64::from(stems[usize::from(TRIANGLE)].samples[i]);
            audio[3].push(triangle_filter.process(tri) as f32);
        }
        events.drain(..split);
    }
    if audio.iter().any(|a| a.len() as u64 != frames) {
        return Err("renderers produced different frame counts".into());
    }

    let out = root
        .join("_local")
        .join("runtime-tests")
        .join("nsf-render-listen");
    fs::create_dir_all(&out)?;
    let stem = format!(
        "{}-song{song}",
        nsf.file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.split(['(', ' ']).next())
            .filter(|s| !s.is_empty())
            .unwrap_or("nsf")
            .to_ascii_lowercase()
    );
    let mut rms = [0.0; 4];
    for (i, variant) in VARIANTS.iter().enumerate() {
        rms[i] = write(
            &out.join(format!("{stem}-{variant}-famicom.wav")),
            &audio[i],
        )?;
    }
    if rms.contains(&0.0) {
        return Err("a rendered variant is silent".into());
    }
    let db = |a: f64, b: f64| 20.0 * (a / b).log10();
    println!(
        "LEVEL enhanced vs authentic: mix {:+.2} dB, triangle solo {:+.2} dB",
        db(rms[1], rms[0]),
        db(rms[3], rms[2])
    );

    // Per-50 ms triangle solo comparison: cycles counted with a hysteresis band at 30% of the
    // window peak, so staircase steps and band-limited ringing do not add false crossings.
    let window = (RATE / 20) as usize;
    let analyse = |samples: &[f32]| -> Vec<Option<usize>> {
        let global = samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        samples
            .chunks(window)
            .map(|chunk| {
                let peak = chunk.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
                (peak > global * 0.05).then(|| {
                    let band = peak * 0.3;
                    let (mut high, mut cycles) = (false, 0);
                    for &s in chunk {
                        if !high && s > band {
                            high = true;
                            cycles += 1;
                        } else if high && s < -band {
                            high = false;
                        }
                    }
                    cycles
                })
            })
            .collect()
    };
    let (tri_a, tri_e) = (analyse(&audio[2]), analyse(&audio[3]));
    let (mut both, mut pitch_diff, mut activity_diff, mut examples) = (0, 0, 0, Vec::new());
    for (i, (a, e)) in tri_a.iter().zip(&tri_e).enumerate() {
        let at = i as f64 * 0.05;
        match (a, e) {
            (Some(a), Some(e)) => {
                both += 1;
                if a.abs_diff(*e) > 1 {
                    pitch_diff += 1;
                    if examples.len() < 8 {
                        examples.push(format!("{at:.2}s cycles {a}/{e}"));
                    }
                }
            }
            (None, None) => {}
            _ => {
                activity_diff += 1;
                if examples.len() < 8 {
                    let only = if a.is_some() {
                        "authentic-only"
                    } else {
                        "enhanced-only"
                    };
                    examples.push(format!("{at:.2}s {only}"));
                }
            }
        }
    }
    println!(
        "PITCH triangle solo 50 ms windows: {both} active in both, {pitch_diff} differ by >1 cycle, {activity_diff} active in only one; examples (authentic/enhanced): {examples:?}"
    );
    let guide = format!(
        "NSF render A/B listening set: Authentic vs Enhanced from one live NsfMachine run.\r\n\
         Source: {}\r\nSong {song}, NTSC, first {seconds} s, mono PCM16 {RATE} Hz, Famicom board filter, fixed gain 0.8 (no normalization).\r\n\r\n\
         {stem}-authentic-famicom.wav            full mix, Authentic (stepped DACs, nonlinear APU mixer)\r\n\
         {stem}-enhanced-famicom.wav             full mix, Enhanced (band-limited generators, linear channel gains)\r\n\
         {stem}-authentic-triangle-famicom.wav   triangle only, Authentic (4-bit 32-step staircase)\r\n\
         {stem}-enhanced-triangle-famicom.wav    triangle only, Enhanced (continuous ramp)\r\n\r\n\
         Measured level, Enhanced vs Authentic: mix {:+.2} dB, triangle solo {:+.2} dB.\r\n\
         Expected: same notes, pitch and timing. Enhanced triangle should sound slightly softer and purer (less\r\n\
         staircase buzz). Report wrong pitch or octave, missing/extra notes, clicks at note starts/stops, a\r\n\
         sustained tone where Authentic is silent, or anything other than a smoother, quieter version.\r\n\r\n\
         Regenerate: cargo run --release -p nsf_system --example nsf_listen_probe\r\n\
         Hear one:   cargo run --release -p nsf_system --example nsf_listen_probe -- --play enhanced-triangle\r\n\
         Options: --song N, --seconds N, --nsf <path>, --play authentic|enhanced|authentic-triangle|enhanced-triangle\r\n",
        nsf.display(),
        db(rms[1], rms[0]),
        db(rms[3], rms[2])
    );
    fs::write(out.join("README.txt"), guide)?;
    println!("GUIDE {}", out.join("README.txt").display());

    if let Some(variant) = play {
        if !cfg!(windows) {
            return Err("--play currently requires Windows SoundPlayer".into());
        }
        let wav = out.join(format!("{stem}-{variant}-famicom.wav"));
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; $p=[System.Media.SoundPlayer]::new($env:FLUTZ_LISTEN_WAV); $p.Load(); $p.PlaySync(); $p.Dispose()"])
            .env("FLUTZ_LISTEN_WAV", &wav)
            .status()?;
        if !status.success() {
            return Err(format!("WAV playback failed: {status}").into());
        }
    }
    Ok(())
}
