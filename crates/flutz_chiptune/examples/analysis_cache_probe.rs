//! Analysis cache probe (13.9 finding): loop analysis must survive transport stop and subsong
//! changes until a new file is opened. Through the public engine API it checks that, after the
//! first analysis of a subsong finishes:
//! - `stop()` keeps the analysis and starts no new analysis worker (RERUN), with the same loop
//!   analysis and resolved length as before (CHANGED);
//! - selecting another subsong and coming back also reuses it;
//! - the output after stop and play matches the output of the first play (AUDIO).
//!
//! Usage: `analysis_cache_probe -- <file.nsf> [song] [other_song]` (one-based). Output is
//! printed; nothing is written.

use std::{env, fs, time::Instant};

use flutz_chiptune::{ChiptuneEngine, EngineOptions};

const RATE: u32 = 48_000;
const BLOCK: usize = 1_024;
const BLOCKS: usize = 48;

fn render(engine: &mut ChiptuneEngine) -> Result<Vec<f32>, Box<dyn std::error::Error>> {
    let mut all = Vec::with_capacity(BLOCK * 2 * BLOCKS);
    let mut out = vec![0.0f32; BLOCK * 2];
    for _ in 0..BLOCKS {
        engine.render_interleaved(&mut out)?;
        all.extend_from_slice(&out);
    }
    Ok(all)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: analysis_cache_probe <file.nsf> [song] [other_song]")?;
    let song = args
        .next()
        .map(|s| s.parse::<u8>())
        .transpose()?
        .unwrap_or(1)
        .max(1)
        - 1;
    let other = args
        .next()
        .map(|s| s.parse::<u8>())
        .transpose()?
        .unwrap_or(song + 2)
        .max(1)
        - 1;
    let mut engine = ChiptuneEngine::open(fs::read(&path)?, EngineOptions::new(RATE))?;
    engine.select_subsong(song)?;
    let started = Instant::now();
    engine.wait_for_analysis()?;
    println!(
        "first analysis: {:.1}s analyzing_after={}",
        started.elapsed().as_secs_f64(),
        engine.is_analyzing()
    );
    let analysis = engine
        .loop_analysis()
        .cloned()
        .ok_or("no analysis after wait")?;
    let length = engine.resolved_length_frames();
    println!("analysis: {analysis:?} length_frames={length}");
    engine.play();
    let first = render(&mut engine)?;

    let mut failures = 0;
    let check = |step: &str, engine: &ChiptuneEngine| -> usize {
        let rerun = engine.is_analyzing();
        let changed =
            engine.loop_analysis() != Some(&analysis) || engine.resolved_length_frames() != length;
        println!(
            "{step}: analyzing={rerun} same_analysis={} length_frames={}{}{}",
            engine.loop_analysis() == Some(&analysis),
            engine.resolved_length_frames(),
            if rerun { " RERUN" } else { "" },
            if changed { " CHANGED" } else { "" }
        );
        usize::from(rerun) + usize::from(changed)
    };

    let started = Instant::now();
    engine.stop()?;
    println!("stop: {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
    failures += check("after stop", &engine);
    engine.play();
    let again = render(&mut engine)?;
    let audio_same = first == again;
    println!(
        "replay audio identical: {audio_same}{}",
        if audio_same { "" } else { " AUDIO" }
    );
    failures += usize::from(!audio_same);

    if other != song {
        engine.select_subsong(other)?;
        engine.select_subsong(song)?;
        failures += check("after subsong round trip", &engine);
    }

    println!(
        "analysis_cache_probe status={}",
        if failures == 0 { "ok" } else { "fail" }
    );
    if failures > 0 {
        return Err(format!("analysis_cache_probe: {failures} failure(s)").into());
    }
    Ok(())
}
