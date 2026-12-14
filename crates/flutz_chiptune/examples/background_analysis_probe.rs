//! Background analysis probe (13.9): opening a file queues loop analysis for every subsong
//! without a saved result, so later subsong changes find it finished.
//!
//! Usage: `background_analysis_probe -- <file.nsf> [song]` (one-based; default 2). Use a real
//! file with short subsongs, such as Super Mario Bros. Through the public engine API it checks:
//! - selecting `song` right after opening moves it ahead of the queue: its result matches an
//!   engine that analysed only that subsong (CHANGED), and dropping the engine while the queue
//!   is busy returns quickly (SLOWDROP above one second);
//! - left alone, every subsong is analysed without being selected, and `analysis_records()`
//!   holds all of them (MISSING);
//! - selecting each subsong afterwards starts no analysis (RERUN) and matches an engine that
//!   analysed only that subsong (CHANGED);
//! - an FNS saved with those records opens with nothing queued (QUEUED).
//!
//! Output is printed; nothing is written.

use std::{
    env, fs,
    thread::sleep,
    time::{Duration, Instant},
};

use flutz_chiptune::{ChiptuneEngine, EngineOptions, LoopAnalysis};
use flutz_format_nsf::{write_fns, FnsFile};
use flutz_formats::SourceAudioBlock;

const RATE: u32 = 48_000;
const TIMEOUT: Duration = Duration::from_secs(1_200);

fn open(bytes: Vec<u8>) -> Result<ChiptuneEngine, Box<dyn std::error::Error>> {
    Ok(ChiptuneEngine::open(bytes, EngineOptions::new(RATE))?)
}

/// Analysis of `song` from an engine that analyses only that subsong first.
fn alone(bytes: &[u8], song: u8) -> Result<LoopAnalysis, Box<dyn std::error::Error>> {
    let mut engine = open(bytes.to_vec())?;
    engine.select_subsong(song)?;
    engine.wait_for_analysis()?;
    Ok(engine.loop_analysis().cloned().ok_or("no analysis")?)
}

/// Renders stopped blocks, as the app's audio callback does, until `records` analyses are
/// finished and received.
fn wait_for_records(
    engine: &mut ChiptuneEngine,
    records: usize,
) -> Result<bool, Box<dyn std::error::Error>> {
    let started = Instant::now();
    let mut block = vec![0.0f32; 512];
    while started.elapsed() < TIMEOUT {
        engine.render_interleaved(&mut block)?;
        if engine.analysis_records().len() >= records {
            return Ok(true);
        }
        sleep(Duration::from_millis(20));
    }
    Ok(false)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: background_analysis_probe <file.nsf> [song]")?;
    let song = args
        .next()
        .map(|s| s.parse::<u8>())
        .transpose()?
        .unwrap_or(2)
        .max(1)
        - 1;
    let bytes = fs::read(&path)?;
    let mut failures = 0;

    // Select a subsong at once: it is analysed ahead of the queue.
    let mut engine = open(bytes.clone())?;
    let queued = engine.background_analyses_remaining();
    let started = Instant::now();
    engine.select_subsong(song)?;
    engine.wait_for_analysis()?;
    let waited = started.elapsed().as_secs_f64();
    let started = Instant::now();
    let expected = alone(&bytes, song)?;
    let alone_s = started.elapsed().as_secs_f64();
    let same = engine.loop_analysis() == Some(&expected);
    println!(
        "queued at open={queued}; song {} selected at open: ready after {waited:.1}s (alone {alone_s:.1}s) same_as_alone={same}{}",
        song + 1,
        if same { "" } else { " CHANGED" }
    );
    failures += usize::from(!same);
    let remaining = engine.background_analyses_remaining();
    let started = Instant::now();
    drop(engine);
    let drop_s = started.elapsed().as_secs_f64();
    println!(
        "drop with {remaining} queued: {:.1} ms{}",
        drop_s * 1000.0,
        if drop_s > 1.0 { " SLOWDROP" } else { "" }
    );
    failures += usize::from(drop_s > 1.0);

    // Leave the queue alone: every subsong is analysed without being selected.
    let mut engine = open(bytes.clone())?;
    let songs = engine.order().songs();
    let started = Instant::now();
    let complete = wait_for_records(&mut engine, usize::from(songs))?;
    let records = engine.analysis_records();
    println!(
        "all {songs} subsongs analysed in background: {complete} after {:.1}s records={} remaining={}{}",
        started.elapsed().as_secs_f64(),
        records.len(),
        engine.background_analyses_remaining(),
        if complete { "" } else { " MISSING" }
    );
    failures += usize::from(!complete);

    for song in 0..songs {
        engine.select_subsong(song)?;
        let rerun = engine.is_analyzing();
        let same = engine.loop_analysis() == Some(&alone(&bytes, song)?);
        println!(
            "song {}: analyzing={rerun} same_as_alone={same}{}{}",
            song + 1,
            if rerun { " RERUN" } else { "" },
            if same { "" } else { " CHANGED" }
        );
        failures += usize::from(rerun) + usize::from(!same);
    }

    let saved = write_fns(&FnsFile {
        source: SourceAudioBlock {
            format_id: "nsf".to_owned(),
            original_filename: "background.nsf".to_owned(),
            media_type: "audio/x-nsf".to_owned(),
            bytes: bytes.clone(),
        },
        analyses: records,
        ..FnsFile::default()
    })?;
    let reopened = open(saved)?;
    let remaining = reopened.background_analyses_remaining();
    let ready = !reopened.is_analyzing() && reopened.loop_analysis().is_some();
    println!(
        "saved FNS: remaining={remaining} current_ready={ready}{}",
        if remaining == 0 && ready {
            ""
        } else {
            " QUEUED"
        }
    );
    failures += usize::from(remaining != 0 || !ready);

    println!(
        "background_analysis_probe status={}",
        if failures == 0 { "ok" } else { "fail" }
    );
    if failures > 0 {
        return Err(format!("background_analysis_probe: {failures} failure(s)").into());
    }
    Ok(())
}
