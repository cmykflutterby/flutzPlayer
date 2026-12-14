//! Underrun investigation: how fast does `ChiptuneEngine::render_interleaved` run on one thread,
//! and how long are its worst single calls?
//!
//! Renders every fixture in a folder in both render modes with the same 512-frame blocks the
//! audio producer thread requests, timing each call. A call longer than one block period drains
//! the output ring; a sustained speed below 1x drains it continuously. Subsong changes (which
//! run INIT on the calling thread) are timed separately.
//!
//! Usage: `render_timing_probe [fixture-dir] [seconds-per-render] [--dump <dir>] [--compare <dir>] [--report <path>]`
//! Results: `_local/runtime-tests/underrun/render_timing.txt`.
//!
//! `--dump` writes the first [`CAPTURE_SECONDS`] of every render as raw little-endian f32;
//! `--compare` reports the largest sample difference against such a dump, so a renderer
//! optimisation can be checked for unchanged output.

use std::{
    env,
    fmt::Write as _,
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use flutz_chiptune::{ChiptuneEngine, EngineOptions, RenderMode};
use nes_hardware::ChipId;

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 512;
const SUBSONG_CHANGES: usize = 4;
const CAPTURE_SECONDS: f64 = 8.0;

struct Timing {
    label: String,
    audio_seconds: f64,
    wall: Duration,
    calls: Vec<Duration>,
    slowest: Vec<(Duration, f64)>,
    captured: Vec<f32>,
    events_by_chip: [u64; 7],
}

impl Timing {
    fn percentile(&self, fraction: f64) -> Duration {
        let mut sorted = self.calls.clone();
        sorted.sort();
        sorted
            .get(((sorted.len() as f64 - 1.0) * fraction).round() as usize)
            .copied()
            .unwrap_or_default()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out_dir = root.join("_local").join("runtime-tests").join("underrun");
    let mut positional = Vec::new();
    let mut dump_dir = None;
    let mut compare_dir = None;
    let mut report_path = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dump" => dump_dir = Some(PathBuf::from(args.next().ok_or("--dump needs a dir")?)),
            "--compare" => {
                compare_dir = Some(PathBuf::from(args.next().ok_or("--compare needs a dir")?));
            }
            "--report" => {
                report_path = Some(PathBuf::from(args.next().ok_or("--report needs a path")?))
            }
            _ => positional.push(arg),
        }
    }
    let fixtures = positional
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| out_dir.join("fixtures"));
    let seconds: f64 = positional
        .get(1)
        .map(|value| value.parse())
        .transpose()?
        .unwrap_or(30.0);
    if let Some(dir) = &dump_dir {
        fs::create_dir_all(dir)?;
    }
    let mut largest_difference = 0.0f32;
    let block_period = Duration::from_secs_f64(BLOCK_FRAMES as f64 / f64::from(SAMPLE_RATE));

    let mut paths: Vec<PathBuf> = fs::read_dir(&fixtures)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(ext.to_ascii_lowercase().as_str(), "nsf" | "nsfe" | "fns")
                })
        })
        .collect();
    paths.sort();
    if paths.is_empty() {
        return Err(format!("no NSF fixtures in {}", fixtures.display()).into());
    }

    let mut report = String::new();
    writeln!(
        report,
        "render_timing_probe profile={} sample_rate={SAMPLE_RATE} block_frames={BLOCK_FRAMES} block_period_ms={:.2} seconds_per_render={seconds}",
        if cfg!(debug_assertions) { "debug" } else { "release" },
        block_period.as_secs_f64() * 1000.0
    )?;
    writeln!(
        report,
        "{:<24} {:<9} {:>7} {:>8} {:>8} {:>8} {:>8} {:>6}  slowest (ms @ audio s)",
        "fixture", "mode", "speed_x", "p50_ms", "p99_ms", "max_ms", "subsong", "over"
    )?;

    for path in &paths {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("?")
            .to_owned();
        let bytes = fs::read(path)?;
        if let Err(error) = ChiptuneEngine::open(bytes.clone(), EngineOptions::new(SAMPLE_RATE)) {
            writeln!(report, "{name:<24} skipped: open failed: {error:?}")?;
            println!("{name} skipped: open failed: {error:?}");
            continue;
        }
        for mode in [RenderMode::Enhanced, RenderMode::Authentic] {
            let timing = time_render(&bytes, &name, mode, seconds)?;
            let capture_name = format!("{name}-{mode:?}.f32");
            if let Some(dir) = &dump_dir {
                let raw: Vec<u8> = timing
                    .captured
                    .iter()
                    .flat_map(|sample| sample.to_le_bytes())
                    .collect();
                fs::write(dir.join(&capture_name), raw)?;
            }
            if let Some(dir) = &compare_dir {
                let raw = fs::read(dir.join(&capture_name))?;
                let (samples, trailing) = raw.as_chunks::<4>();
                if !trailing.is_empty() {
                    return Err(format!("{capture_name}: capture has a partial sample").into());
                }
                let reference: Vec<f32> = samples
                    .iter()
                    .map(|bytes| f32::from_le_bytes(*bytes))
                    .collect();
                if reference.len() != timing.captured.len() {
                    return Err(format!("{capture_name}: capture length differs").into());
                }
                let difference = reference
                    .iter()
                    .zip(&timing.captured)
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0f32, f32::max);
                largest_difference = largest_difference.max(difference);
                writeln!(
                    report,
                    "compare {capture_name} max_abs_difference={difference:e}"
                )?;
            }
            let subsong = time_subsong_changes(&bytes, mode)?;
            let over = timing
                .calls
                .iter()
                .filter(|call| **call > block_period)
                .count();
            let slowest = timing
                .slowest
                .iter()
                .map(|(call, at)| format!("{:.2}@{at:.2}", call.as_secs_f64() * 1000.0))
                .collect::<Vec<_>>()
                .join(" ");
            let row = format!(
                "{:<24} {:<9} {:>7.2} {:>8.3} {:>8.3} {:>8.3} {:>8.2} {:>6}  {slowest}",
                timing.label,
                format!("{mode:?}"),
                timing.audio_seconds / timing.wall.as_secs_f64(),
                ms(timing.percentile(0.5)),
                ms(timing.percentile(0.99)),
                ms(timing.calls.iter().copied().max().unwrap_or_default()),
                ms(subsong),
                over,
            );
            writeln!(report, "{row}")?;
            println!("{row}");
            for (chip, count) in ChipId::ALL.into_iter().zip(timing.events_by_chip) {
                let events_per_second = count as f64 / timing.audio_seconds;
                writeln!(report, "  {} events/s: {events_per_second:.0}", chip.name())?;
                println!("  {} events/s: {events_per_second:.0}", chip.name());
            }
        }
    }
    writeln!(
        report,
        "columns: speed_x = audio seconds per wall second on one thread; subsong = slowest select_subsong + first block (ms) over {SUBSONG_CHANGES} changes; over = calls longer than one block period"
    )?;
    if compare_dir.is_some() {
        writeln!(
            report,
            "compare largest max_abs_difference={largest_difference:e}"
        )?;
        println!("compare largest max_abs_difference={largest_difference:e}");
    }
    fs::create_dir_all(&out_dir)?;
    let out_path = report_path.unwrap_or_else(|| out_dir.join("render_timing.txt"));
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&out_path, &report)?;
    println!("render_timing_probe wrote {}", out_path.display());
    Ok(())
}

fn time_render(
    bytes: &[u8],
    label: &str,
    mode: RenderMode,
    seconds: f64,
) -> Result<Timing, Box<dyn std::error::Error>> {
    let mut options = EngineOptions::new(SAMPLE_RATE);
    options.mode = mode;
    let mut engine = ChiptuneEngine::open(bytes.to_vec(), options)?;
    engine.play();
    let blocks = (seconds * f64::from(SAMPLE_RATE) / BLOCK_FRAMES as f64).ceil() as usize;
    let mut output = vec![0.0f32; BLOCK_FRAMES * 2];
    let mut calls = Vec::with_capacity(blocks);
    let mut slowest: Vec<(Duration, f64)> = Vec::new();
    let capture_blocks = (CAPTURE_SECONDS * f64::from(SAMPLE_RATE) / BLOCK_FRAMES as f64) as usize;
    let mut captured = Vec::with_capacity(capture_blocks * BLOCK_FRAMES * 2);
    let mut events_by_chip = [0_u64; 7];
    let started = Instant::now();
    for block in 0..blocks {
        let call_started = Instant::now();
        let report = engine.render_interleaved(&mut output)?;
        for (total, count) in events_by_chip.iter_mut().zip(report.events_by_chip) {
            *total = total.saturating_add(count);
        }
        let call = call_started.elapsed();
        if block < capture_blocks {
            captured.extend_from_slice(&output);
        }
        calls.push(call);
        let at = (block * BLOCK_FRAMES) as f64 / f64::from(SAMPLE_RATE);
        slowest.push((call, at));
        slowest.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        slowest.truncate(3);
    }
    Ok(Timing {
        label: label.chars().take(24).collect(),
        audio_seconds: (blocks * BLOCK_FRAMES) as f64 / f64::from(SAMPLE_RATE),
        wall: started.elapsed(),
        calls,
        slowest,
        captured,
        events_by_chip,
    })
}

/// Slowest `select_subsong` plus the first block after it, as the NSF panel's subsong
/// buttons and the end-of-subsong advance both run them on the thread that holds the engine.
fn time_subsong_changes(
    bytes: &[u8],
    mode: RenderMode,
) -> Result<Duration, Box<dyn std::error::Error>> {
    let mut options = EngineOptions::new(SAMPLE_RATE);
    options.mode = mode;
    let mut engine = ChiptuneEngine::open(bytes.to_vec(), options)?;
    engine.play();
    let mut output = vec![0.0f32; BLOCK_FRAMES * 2];
    let songs = usize::from(engine.order().songs().max(1));
    let mut worst = Duration::ZERO;
    for change in 1..=SUBSONG_CHANGES {
        let index = u8::try_from(change % songs).unwrap_or(0);
        let started = Instant::now();
        engine.select_subsong(index)?;
        engine.render_interleaved(&mut output)?;
        worst = worst.max(started.elapsed());
    }
    Ok(worst)
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}
