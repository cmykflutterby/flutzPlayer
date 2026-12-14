//! Authentic output equivalence probe: renders Authentic mode through the public engine API and
//! writes raw little-endian f32 interleaved stereo, or compares a new render with a saved
//! baseline. Used to check that renderer optimizations do not change output.
//!
//! Usage:
//!   authentic_equivalence_probe -- <fixture-dir> <out-dir> [seconds]
//!   authentic_equivalence_probe -- <fixture-dir> <out-dir> [seconds] --compare <baseline-dir>
//!
//! Every `*.nsf` in the fixture directory renders subsong 1 twice: once with default controls
//! and once with strip edits (volume, mute and a mid-render solo) that exercise the control
//! paths. Compare mode reports differing samples and the largest absolute difference and fails
//! unless output is identical (`-0.0 == 0.0`).

use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use flutz_chiptune::{ChannelId, ChipId, ChiptuneEngine, EngineOptions, RenderMode};

const RATE: u32 = 48_000;
const BLOCK: usize = 512;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn edit(engine: &mut ChiptuneEngine, edits: &[(ChannelId, f64, bool, bool)]) -> Result<()> {
    let mut config = engine.mixer_config().clone();
    for &(channel, volume, mute, solo) in edits {
        let Some(mut controls) = config.controls_for(RenderMode::Authentic, channel) else {
            continue;
        };
        controls.volume = volume;
        controls.mute = mute;
        controls.solo = solo;
        config.set_controls_for(RenderMode::Authentic, channel, controls)?;
    }
    engine.set_mixer_config(config)?;
    Ok(())
}

fn render(bytes: &[u8], seconds: f64, controlled: bool) -> Result<Vec<f32>> {
    let mut options = EngineOptions::new(RATE);
    options.mode = RenderMode::Authentic;
    let mut engine = ChiptuneEngine::open(bytes.to_vec(), options)?;
    engine.select_subsong(0)?;
    engine.play();
    let apu = |index| ChannelId::new(ChipId::Apu, index);
    let vrc6 = |index| ChannelId::new(ChipId::Vrc6, index);
    if controlled {
        edit(
            &mut engine,
            &[
                (apu(0), 0.7, false, false),
                (vrc6(1), 1.6, false, false),
                (vrc6(2), 1.0, true, false),
            ],
        )?;
    }
    let blocks = (seconds * f64::from(RATE)) as usize / BLOCK;
    let mut all = Vec::with_capacity(blocks * BLOCK * 2);
    let mut out = vec![0.0f32; BLOCK * 2];
    for block in 0..blocks {
        if controlled && block == blocks / 2 {
            edit(
                &mut engine,
                &[(apu(1), 1.0, false, true), (vrc6(0), 1.3, false, true)],
            )?;
        }
        engine.render_interleaved(&mut out)?;
        all.extend_from_slice(&out);
    }
    Ok(all)
}

fn read_f32(path: &Path) -> Result<Vec<f32>> {
    Ok(fs::read(path)?
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: authentic_equivalence_probe <fixture-dir> <out-dir> [seconds] [--compare <baseline-dir>]";
    let fixtures = PathBuf::from(args.first().ok_or(usage)?);
    let out_dir = PathBuf::from(args.get(1).ok_or(usage)?);
    let mut seconds = 20.0;
    let mut baseline = None;
    let mut rest = args.iter().skip(2);
    while let Some(arg) = rest.next() {
        if arg == "--compare" {
            baseline = Some(PathBuf::from(rest.next().ok_or(usage)?));
        } else {
            seconds = arg.parse()?;
        }
    }
    fs::create_dir_all(&out_dir)?;
    let mut files: Vec<PathBuf> = fs::read_dir(&fixtures)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("nsf"))
        })
        .collect();
    files.sort();
    if files.is_empty() {
        return Err("no .nsf fixtures found".into());
    }
    let mut failures = 0;
    for file in &files {
        let bytes = fs::read(file)?;
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        for controlled in [false, true] {
            let samples = render(&bytes, seconds, controlled)?;
            let name = format!(
                "{stem}-{}.f32",
                if controlled { "controls" } else { "default" }
            );
            let encoded: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            fs::write(out_dir.join(&name), encoded)?;
            let Some(baseline) = &baseline else {
                println!("{name}: wrote {} samples", samples.len());
                continue;
            };
            let reference = read_f32(&baseline.join(&name))?;
            let length_matches = reference.len() == samples.len();
            let mut differing = 0usize;
            let mut max_diff = 0.0f64;
            for (a, b) in reference.iter().zip(&samples) {
                if a != b {
                    differing += 1;
                    max_diff = max_diff.max((f64::from(*a) - f64::from(*b)).abs());
                }
            }
            let identical = length_matches && differing == 0;
            failures += usize::from(!identical);
            println!(
                "{name}: samples={} differing={differing} max_abs_diff={max_diff:.3e} {}",
                samples.len(),
                if identical { "IDENTICAL" } else { "DIFFERENT" }
            );
        }
    }
    if failures > 0 {
        return Err(format!("authentic_equivalence_probe: {failures} render(s) differ").into());
    }
    println!("authentic_equivalence_probe status=ok");
    Ok(())
}
