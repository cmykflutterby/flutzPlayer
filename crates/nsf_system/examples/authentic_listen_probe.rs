//! Generates original, headered NES 2.0 NROM programs and matching 48 kHz mono WAVs.
//! `cargo run --release -p nsf_system --example authentic_listen_probe -- --family all`
//! `--family pulse --play famicom` renders pulse1_tone and plays its Famicom WAV.
//! `--mode enhanced --family all` reproduces the set with Enhanced generators.
//! Enhanced mode requires the original `authentic-listen` set for ROM/frame-count validation.
#[path = "support/apu_harness.rs"]
mod apu_harness;
#[path = "support/apu_scenario.rs"]
mod apu_scenario;
#[path = "support/nsf_gen.rs"]
mod nsf_gen;
#[path = "support/nsfplay.rs"]
mod nsfplay;

use nes_hardware::ClockProfile;
use nes_render_authentic::{AuthenticRenderer, BoardFilter, BoardProfile};
use nes_render_enhanced::EnhancedRenderer;
use std::{fs, path::Path, process::Command};

type Error = Box<dyn std::error::Error>;
const PROFILES: [(&str, BoardProfile); 3] = [
    ("raw", BoardProfile::Raw),
    ("famicom", BoardProfile::Famicom),
    ("nes001", BoardProfile::Nes001),
];

fn render(scenario: &apu_scenario::Scenario, out: &Path, enhanced: bool) -> Result<(), Error> {
    let stem = format!("{}-ntsc", scenario.name);
    fs::write(out.join(format!("{stem}.nes")), &scenario.rom)?;
    let clock = ClockProfile::ntsc();
    let mut machine = apu_harness::ApuMachine::new(&scenario.rom, clock)?;
    let mut renderers = PROFILES.map(|(_, board)| {
        AuthenticRenderer::new(clock, 48_000, board).expect("fixed valid sample rate")
    });
    let mut enhanced_renderer = enhanced
        .then(|| EnhancedRenderer::new(clock, 48_000))
        .transpose()?;
    let mut filters = PROFILES
        .map(|(_, board)| BoardFilter::new(board, 48_000).expect("fixed valid sample rate"));
    let mut audio: [Vec<f32>; 3] = std::array::from_fn(|_| Vec::new());
    let mut events = Vec::new();
    // Include reset and a quarter second after the last scheduled register write block.
    let cycles = 7 + scenario.program_cycles() + clock.cpu_hz().num() / clock.cpu_hz().den() / 4;
    for cycle in 0..cycles {
        machine
            .begin_cycle()?
            .ok_or("CPU unexpectedly held in reset")?;
        machine.end_cycle()?;
        machine.drain_events(|event| events.push(event));
        if (cycle + 1) % 1024 == 0 || cycle + 1 == cycles {
            let end = clock.cpu_cycle_start(cycle + 1);
            if let Some(renderer) = &mut enhanced_renderer {
                let stems = renderer.render_window(&events, end)?;
                let frames = stems[0].samples.len();
                if stems.iter().any(|stem| stem.samples.len() != frames) {
                    return Err(format!("{stem}: Enhanced stems are not in lockstep").into());
                }
                for frame in 0..frames {
                    let mixed: f64 = stems
                        .iter()
                        .map(|stem| f64::from(stem.samples[frame]))
                        .sum();
                    for (filter, output) in filters.iter_mut().zip(&mut audio) {
                        output.push(filter.process(mixed) as f32);
                    }
                }
            } else {
                for (renderer, output) in renderers.iter_mut().zip(&mut audio) {
                    renderer.render_window(&events, end, output)?;
                }
            }
            events.clear();
        }
    }
    for ((name, _), samples) in PROFILES.iter().zip(audio) {
        if samples.is_empty() || samples.iter().any(|sample| !sample.is_finite()) {
            return Err(format!("{stem}/{name}: empty or non-finite audio").into());
        }
        let peak = samples
            .iter()
            .map(|sample| sample.abs())
            .fold(0.0_f32, f32::max);
        if !peak.is_finite() || peak * 0.8 > 1.0 {
            return Err(format!("{stem}/{name}: PCM would clip (peak {peak})").into());
        }
        let pcm: Vec<i16> = samples
            .iter()
            .map(|&sample| (sample * 0.8 * 32767.0).round() as i16)
            .collect();
        let wav = out.join(format!("{stem}-{name}.wav"));
        nsfplay::write_wav(&wav, &pcm)?;
        if nsfplay::read_wav(&wav)? != pcm {
            return Err(format!("{}: PCM WAV round-trip differs", wav.display()).into());
        }
        let rms = (pcm
            .iter()
            .map(|&sample| (f64::from(sample) / 32767.0).powi(2))
            .sum::<f64>()
            / pcm.len() as f64)
            .sqrt();
        println!(
            "WAV {} ({:.3} s, peak {peak:.6}, PCM RMS {rms:.6}, fixed gain 0.8)",
            wav.display(),
            samples.len() as f64 / 48_000.0
        );
    }
    println!("ROM {}", out.join(format!("{stem}.nes")).display());
    Ok(())
}

fn main() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    let mut family = String::from("all");
    let mut play = None;
    let mut mode = String::from("authentic");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--family" => family = args.next().ok_or("--family requires a name")?,
            "--mode" => mode = args.next().ok_or("--mode requires authentic or enhanced")?,
            "--play" => {
                play = Some(
                    args.next()
                        .ok_or("--play requires raw, famicom or nes001")?,
                )
            }
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    if mode != "authentic" && mode != "enhanced" {
        return Err("--mode requires authentic or enhanced".into());
    }
    if let Some(profile) = &play {
        if !PROFILES.iter().any(|(name, _)| name == profile) {
            return Err("--play requires raw, famicom or nes001".into());
        }
    }
    let selected: Vec<_> = [
        ("pulse", "pulse1_tone"),
        ("triangle", "triangle_tone"),
        ("noise", "noise_tone"),
        ("dmc", "dmc_rates"),
        ("frame", "frame_modes"),
    ]
    .into_iter()
    .filter(|(name, _)| family == "all" || family == *name)
    .collect();
    if selected.is_empty() {
        return Err("--family requires all, pulse, triangle, noise, dmc or frame".into());
    }
    let out = nsfplay::repo_root()
        .join("_local")
        .join("runtime-tests")
        .join(format!("{mode}-listen"));
    fs::create_dir_all(&out)?;
    let mut guide = String::from(
        "Phase 8 provisional listening fixtures; Mesen listening set not yet implemented.\r\n\
         Original generated test programs; NES 2.0 header, mapper 0, NTSC, 32 KiB PRG and CHR RAM.\r\n\
         ROM and WAV run the same CPU scenario, not an NSF-player wrapper; these do NOT resolve Phase 7.6 scheduling differences.\r\n\
         Start WAV at its beginning and power/reset the matching ROM. Compare after the short reset transient.\r\n\
         WAVs: mono PCM16, 48000 Hz, fixed gain 0.8 (no per-file normalization).\r\n\
         Raw has no board filter and may have DC; hardware headphone/line paths remove DC. Prefer Famicom or NES-001 for the corresponding console.\r\n\
         Each program runs its listed cases once then spins; remaining channel output may continue on hardware. WAV includes 0.25 s of this tail.\r\n\
         Console oscillator, initial DAC phase, board revision and capture circuitry can differ. This is listening material, not proof of hardware equivalence.\r\n\
         Substitute triangle, noise, dmc or frame; --play raw|famicom|nes001. Windows playback is synchronous via SoundPlayer.\r\n\r\n"
    );
    guide.push_str(&format!(
        "Renderer: {mode}\r\n\
         Regenerate: cargo run --release -p nsf_system --example authentic_listen_probe -- --mode {mode} --family all\r\n\
         Hear one: cargo run --release -p nsf_system --example authentic_listen_probe -- --mode {mode} --family pulse --play famicom\r\n\r\n"
    ));
    if mode == "enhanced" {
        guide.push_str(
            "Enhanced stems are summed with their fixed linear gains, then passed through the same Raw/Famicom/NES-001 board filters used for the Authentic set.\r\n\
             Compare each WAV with the identically named file in ..\\authentic-listen\\. ROM bytes and total frame counts are identical.\r\n\
             Listen for pitch, note timing, missing sound and unexpected clicks; waveform smoothness and loudness can differ intentionally.\r\n\
             Levels are NOT loudness-matched: Enhanced uses linear channel gains; Authentic uses nonlinear mixing.\r\n\
             Authentic reconstruction delays every channel by nominally 15.5 samples; Enhanced uses this delay for noise only. These are not sample-aligned null-test files.\r\n\
             This is an initial human check, not completion of the 8.5 exactness or 8.6/8.7 listening gates.\r\n\r\n",
        );
    } else {
        guide.push_str("Authentic reconstruction delay: nominally 15.5 device samples.\r\n\r\n");
    }
    for (family, name) in selected {
        let specs = nsf_gen::family(family);
        let spec = specs
            .iter()
            .find(|spec| spec.name == name)
            .ok_or("missing scenario spec")?;
        let scenario = apu_scenario::build(spec, apu_scenario::Region::Ntsc)?;
        render(&scenario, &out, mode == "enhanced")?;
        if mode == "enhanced" {
            let reference = out
                .parent()
                .ok_or("missing output parent")?
                .join("authentic-listen");
            if fs::read(reference.join(format!("{name}-ntsc.nes")))? != scenario.rom {
                return Err(format!("{name}: ROM differs from original Authentic fixture").into());
            }
            for (profile, _) in PROFILES {
                let filename = format!("{name}-ntsc-{profile}.wav");
                let original = nsfplay::read_wav(&reference.join(&filename))?;
                let enhanced = nsfplay::read_wav(&out.join(&filename))?;
                if enhanced.len() != original.len() {
                    return Err(format!("{filename}: frame count differs from Authentic").into());
                }
            }
            println!("MATCH {name}: original ROM bytes and all three WAV frame counts");
        }
        guide.push_str(&format!("{name}-ntsc.nes\r\n"));
        for case in &scenario.cases {
            let start = (f64::from(scenario.init_cycles + 7) + case.first_tick as f64 * 29_781.0)
                / (ClockProfile::ntsc().cpu_hz().num() as f64
                    / ClockProfile::ntsc().cpu_hz().den() as f64);
            guide.push_str(&format!(
                "  about {start:.3} s: {} ({} tick blocks; DMC DMA may delay this)\r\n",
                case.label, case.ticks
            ));
        }
        if let Some(profile) = &play {
            let wav = out.join(format!("{name}-ntsc-{profile}.wav"));
            if !cfg!(windows) {
                return Err("--play currently requires Windows SoundPlayer".into());
            }
            let status = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; $p=[System.Media.SoundPlayer]::new($env:FLUTZ_LISTEN_WAV); $p.Load(); $p.PlaySync(); $p.Dispose()"])
                .env("FLUTZ_LISTEN_WAV", &wav).status()?;
            if !status.success() {
                return Err(format!("WAV playback failed: {status}").into());
            }
        }
    }
    let guide_path = out.join("README.txt");
    fs::write(&guide_path, guide)?;
    println!("GUIDE {}", guide_path.display());
    Ok(())
}
