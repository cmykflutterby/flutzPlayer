//! Saved loop analysis probe (13.9): FNS `ANLS` records must let a reopened file loop exactly
//! like a fresh analysis, without analysing again. For each `<file> <song>` pair it:
//! - analyses the subsong from the NSF, seeks shortly before the loop end and renders across
//!   the loop wrap (reference audio);
//! - saves `analysis_records()` into an FNS and reopens it: no analysis may run (RERUN), the
//!   loop analysis must match (CHANGED) and the audio across the wrap must be bit-identical
//!   (AUDIO);
//! - corrupts the saved loop-start state: the engine must fall back to fast-forwarding, then
//!   produce the same analysis and audio;
//! - changes the payload marker: the record must be ignored and analysis must run again.
//!
//! A subsong without a loop only checks that its saved result opens without analysing again.
//!
//! Usage: `loop_state_probe -- <file.nsf> <song> [<file.nsf> <song> ...]` (songs one-based).
//! Output is printed; nothing is written.

use std::{env, fs, path::Path, time::Instant};

use flutz_chiptune::{ChiptuneEngine, EngineOptions, ResolvedLoopState};
use flutz_format_nsf::{read_fns, write_fns, AnalysisRecord, FnsFile};
use flutz_formats::SourceAudioBlock;

const RATE: u32 = 48_000;
const BLOCK: usize = 1_024;
const BLOCKS: usize = 141;
const LEAD_TICKS: u64 = 60;

fn render(engine: &mut ChiptuneEngine) -> Result<Vec<f32>, Box<dyn std::error::Error>> {
    let mut all = Vec::with_capacity(BLOCK * 2 * BLOCKS);
    let mut out = vec![0.0f32; BLOCK * 2];
    for _ in 0..BLOCKS {
        engine.render_interleaved(&mut out)?;
        all.extend_from_slice(&out);
    }
    Ok(all)
}

/// Opens `bytes` at `song` (zero-based) with infinite looping.
fn open(bytes: Vec<u8>, song: u8) -> Result<ChiptuneEngine, Box<dyn std::error::Error>> {
    let mut engine = ChiptuneEngine::open(bytes, EngineOptions::new(RATE))?;
    engine.set_loop_override(Some(ResolvedLoopState::Infinite))?;
    engine.select_subsong(song)?;
    Ok(engine)
}

/// Seeks shortly before the loop end and renders across the wrap. Returns the audio and
/// whether the position moved back (the loop wrapped).
fn render_across_wrap(
    engine: &mut ChiptuneEngine,
) -> Result<(Vec<f32>, bool), Box<dyn std::error::Error>> {
    let end = engine
        .loop_analysis()
        .and_then(|analysis| analysis.loop_end)
        .ok_or("no loop end")?;
    engine.seek_to_play_tick(end.saturating_sub(LEAD_TICKS));
    engine.wait_for_seek()?;
    engine.play();
    let before = engine.position_frames();
    let audio = render(engine)?;
    let wrapped = engine.position_frames() < before + (BLOCK * BLOCKS) as u64;
    Ok((audio, wrapped))
}

fn fns_bytes(
    source: &[u8],
    name: &str,
    analyses: Vec<AnalysisRecord>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let file = FnsFile {
        source: SourceAudioBlock {
            format_id: "nsf".to_owned(),
            original_filename: name.to_owned(),
            media_type: "audio/x-nsf".to_owned(),
            bytes: source.to_vec(),
        },
        analyses,
        ..FnsFile::default()
    };
    Ok(write_fns(&file)?)
}

fn check_subsong(path: &str, song: u8) -> Result<usize, Box<dyn std::error::Error>> {
    let source = fs::read(path)?;
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("probe.nsf")
        .to_owned();
    println!("== {name} song {}", song + 1);
    let mut failures = 0;

    let mut fresh = open(source.clone(), song)?;
    let started = Instant::now();
    fresh.wait_for_analysis()?;
    let analysis = fresh.loop_analysis().cloned().ok_or("no analysis")?;
    println!(
        "fresh analysis: {:.1}s {analysis:?}",
        started.elapsed().as_secs_f64()
    );
    if analysis.loop_start.is_none() || analysis.loop_end.is_none() {
        // No loop to cross: the saved result must still open without analysing again.
        let records = fresh.analysis_records();
        let saved = fns_bytes(&source, &name, records)?;
        let engine = open(saved, song)?;
        let restored = !engine.is_analyzing() && engine.loop_analysis() == Some(&analysis);
        println!(
            "no loop: saved result restored={restored}{}",
            if restored { "" } else { " RERUN" }
        );
        return Ok(usize::from(!restored));
    }
    let length = fresh.resolved_length_frames();
    let (reference, wrapped) = render_across_wrap(&mut fresh)?;
    let records: Vec<AnalysisRecord> = fresh
        .analysis_records()
        .into_iter()
        .filter(|record| record.subsong_index == u64::from(song))
        .collect();
    let sizes: Vec<usize> = records.iter().map(|record| record.payload.len()).collect();
    println!(
        "wrapped={wrapped} records={} payload_bytes={sizes:?}",
        records.len()
    );
    if !wrapped || records.is_empty() {
        println!("NOWRAP/NORECORD");
        failures += 1;
    }
    let saved = fns_bytes(&source, &name, records.clone())?;
    if read_fns(&saved)?.analyses != records {
        println!("ROUNDTRIP");
        failures += 1;
    }
    println!(
        "fns bytes={} source bytes={} ({:.2}x)",
        saved.len(),
        source.len(),
        saved.len() as f64 / source.len() as f64
    );

    let compare = |label: &str,
                   bytes: Vec<u8>,
                   expect_rerun: bool|
     -> Result<usize, Box<dyn std::error::Error>> {
        let started = Instant::now();
        let mut engine = open(bytes, song)?;
        let analyzing = engine.is_analyzing();
        let opened_ms = started.elapsed().as_secs_f64() * 1000.0;
        engine.wait_for_analysis()?;
        let same =
            engine.loop_analysis() == Some(&analysis) && engine.resolved_length_frames() == length;
        let (audio, _) = render_across_wrap(&mut engine)?;
        let identical = audio == reference;
        println!(
            "{label}: open+select {opened_ms:.1} ms analyzing={analyzing} same_analysis={same} audio_identical={identical}{}{}{}",
            if analyzing != expect_rerun { " RERUN" } else { "" },
            if same { "" } else { " CHANGED" },
            if identical { "" } else { " AUDIO" }
        );
        Ok(usize::from(analyzing != expect_rerun) + usize::from(!same) + usize::from(!identical))
    };

    failures += compare("saved", saved, false)?;

    let mut corrupt = records.clone();
    for record in &mut corrupt {
        if let Some(last) = record.payload.last_mut() {
            *last ^= 0x5a;
        }
    }
    failures += compare(
        "corrupt state (fast-forward fallback)",
        fns_bytes(&source, &name, corrupt)?,
        true,
    )?;

    let mut foreign = records;
    for record in &mut foreign {
        if let Some(byte) = record.payload.first_mut() {
            *byte ^= 0xff;
        }
    }
    let engine = open(fns_bytes(&source, &name, foreign)?, song)?;
    let ignored = engine.is_analyzing() && engine.loop_analysis().is_none();
    println!(
        "foreign payload: analysis restarted={ignored}{}",
        if ignored { "" } else { " FOREIGN" }
    );
    failures += usize::from(!ignored);
    Ok(failures)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 2 || !args.len().is_multiple_of(2) {
        return Err("usage: loop_state_probe <file.nsf> <song> [<file.nsf> <song> ...]".into());
    }
    let mut failures = 0;
    for pair in args.chunks(2) {
        let song = pair[1].parse::<u8>()?.max(1) - 1;
        failures += check_subsong(&pair[0], song)?;
    }
    println!(
        "loop_state_probe status={}",
        if failures == 0 { "ok" } else { "fail" }
    );
    if failures > 0 {
        return Err(format!("loop_state_probe: {failures} failure(s)").into());
    }
    Ok(())
}
