//! Reports how each subsong of an NSF ends and how much trailing silence playback leaves.
//!
//! Usage: `silence_tail_probe <file.nsf> [first_song] [last_song] [mode]` (one-based songs).
//! Modes:
//! - `--analyze` (default): loop analysis per subsong (loop window, proven or unresolved
//!   silence).
//! - `--trace`: channel meters and decoded states every quarter second of the first subsong.
//! - `--play`: renders each subsong as the app does (Enhanced, fixed 5 passes) with the live
//!   silence timeout at 2000 ms and off, and prints its duration and trailing silence.
//! - `--check`: `--play` with assertions: with the timeout on, every subsong's trailing
//!   silence is at most 2.5 s (2 s timeout plus detection window and reverb decay); a subsong
//!   that never makes sound is not cut short.
//! - `--minimum-check`: verifies analysis length and loop boundaries have a 1500 ms floor,
//!   enabled silence timeouts have a 500 ms floor, and proven silence respects its timeout.

use std::time::Instant;

use flutz_chiptune::{
    analyze_subsong, resolve_play_length, ChiptuneEngine, EngineOptions, Region, RenderMode,
    ResolvedLoopState,
};
use flutz_format_nsf::{LengthResolution, PlayTick};

const RATE: u32 = 48_000;
/// Output peak above which a 10 ms block counts as audible (about -60 dBFS).
const AUDIBLE: f32 = 1.0e-3;
/// Longest a subsong may run before the probe gives up on it.
const CAP_SECONDS: u64 = 15 * 60;
/// Length of a `--trace` run, in 0.25 s steps of four per second.
const TRACE_SECONDS: u32 = 45;

struct PlayResult {
    seconds: f64,
    /// Seconds from the last audible block to the end of the subsong; `None` when silent
    /// throughout.
    tail: Option<f64>,
    capped: bool,
}

fn play(bytes: &[u8], song: u8, silence_timeout_ms: u64, mode: RenderMode) -> PlayResult {
    let options = EngineOptions {
        loop_state: ResolvedLoopState::Counted,
        loop_count: 5,
        silence_timeout_ms,
        mode,
        ..EngineOptions::new(RATE)
    };
    let mut engine = ChiptuneEngine::open(bytes.to_vec(), options).expect("open");
    engine.select_subsong(song).expect("select");
    engine.wait_for_analysis().expect("analysis");
    engine.play();
    let block_frames = RATE as usize / 100;
    let mut block = vec![0.0_f32; block_frames * 2];
    let mut frames = 0_u64;
    let mut last_audible = None;
    let cap = CAP_SECONDS * u64::from(RATE);
    while frames < cap {
        let report = engine.render_interleaved(&mut block).expect("render");
        let played = &block[..report.frames_played * 2];
        let peak = played.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        frames += report.frames_played as u64;
        if peak > AUDIBLE {
            last_audible = Some(frames);
        }
        if report.subsongs_started > 0 || report.end_of_file {
            let seconds = frames as f64 / f64::from(RATE);
            return PlayResult {
                seconds,
                tail: last_audible.map(|at| (frames - at) as f64 / f64::from(RATE)),
                capped: false,
            };
        }
    }
    PlayResult {
        seconds: frames as f64 / f64::from(RATE),
        tail: last_audible.map(|at| (frames - at) as f64 / f64::from(RATE)),
        capped: true,
    }
}

fn describe(result: &PlayResult) -> String {
    format!(
        "{:>7.2}s{} tail={}",
        result.seconds,
        if result.capped { " (capped)" } else { "" },
        result
            .tail
            .map_or("never sounded".to_owned(), |tail| format!("{tail:.2}s"))
    )
}

/// Prints channel meters and decoded states every quarter second for the first 12 seconds.
fn trace(bytes: &[u8], song: u8) {
    let options = EngineOptions {
        track_length_ms: 60_000,
        ..EngineOptions::new(RATE)
    };
    let mut engine = ChiptuneEngine::open(bytes.to_vec(), options).expect("open");
    engine.select_subsong(song).expect("select");
    engine.play();
    let mut block = vec![0.0_f32; RATE as usize / 2];
    for step in 0..TRACE_SECONDS * 4 {
        engine.render_interleaved(&mut block).expect("render");
        let out_peak = block.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        let meters: Vec<String> = engine
            .channel_meters()
            .iter()
            .map(|(id, meter)| format!("{}{}={:.4}", id.chip.as_u8(), id.index, meter.peak))
            .collect();
        println!(
            "t={:>5.2}s out={out_peak:.4} {}",
            f64::from(step + 1) * 0.25,
            meters.join(" ")
        );
        for state in engine.channel_states() {
            let s = state.snapshot;
            if s.volume != 0 || s.gate || s.dac_level != 0 {
                println!("        {state:?}");
            }
        }
    }
}

fn analyze(bytes: &[u8], song: u8) {
    let play_us = f64::from(u16::from_le_bytes([bytes[0x6E], bytes[0x6F]]).max(1));
    let secs = |tick: Option<u64>| {
        tick.map_or("-".to_owned(), |t| {
            format!("{:.2}s", t as f64 * play_us / 1e6)
        })
    };
    let started = Instant::now();
    let analysis = analyze_subsong(bytes, Region::Ntsc, song).expect("analysis");
    println!(
        "song {:>3}: source={:?} loop={}..{} proven_silence={} silent_from={} unresolved={}..{} ({:.1}s cpu)",
        song + 1,
        analysis.source,
        secs(analysis.loop_start),
        secs(analysis.loop_end),
        analysis.proven_silence_end,
        secs(analysis.proven_silence_start),
        secs(analysis.unresolved_silence_start),
        secs(analysis.unresolved_silence_end),
        started.elapsed().as_secs_f64(),
    );
}

fn minimum_check(bytes: &[u8], song: u8) {
    let file = nsf_system::nsf_format::parse(bytes).expect("parse");
    for region in [Region::Ntsc, Region::Pal] {
        let source_region = match region {
            Region::Ntsc => nsf_system::nsf_format::Region::Ntsc,
            Region::Pal => nsf_system::nsf_format::Region::Pal,
        };
        let period_us = u64::from(file.header().rates.period_us(source_region));
        for ticks in [0, 1] {
            let length =
                resolve_play_length(None, bytes, song, region, 150_000, Some(PlayTick(ticks)))
                    .expect("resolve");
            assert_eq!(length.source, LengthResolution::Analysis);
            assert!(length.play_ticks.0 * period_us >= 1_500_000);
        }
    }

    for mode in [RenderMode::Enhanced, RenderMode::Authentic] {
        for loop_state in [ResolvedLoopState::Infinite, ResolvedLoopState::Counted] {
            let mut engine = ChiptuneEngine::open(
                bytes.to_vec(),
                EngineOptions {
                    mode,
                    loop_state,
                    loop_count: 3,
                    silence_timeout_ms: 0,
                    ..EngineOptions::new(RATE)
                },
            )
            .expect("open");
            engine.select_subsong(song).expect("select");
            engine.wait_for_analysis().expect("analysis");
            let length_frames = engine.resolved_length_frames();
            assert!(length_frames >= u64::from(RATE) * 3 / 2);
            engine.play();
            let mut block = vec![0.0; RATE as usize / 10 * 2];
            let mut ended = false;
            let mut elapsed_blocks = 0;
            for step in 0..60 {
                let report = engine.render_interleaved(&mut block).expect("render");
                elapsed_blocks = step + 1;
                if step < 12 {
                    assert_eq!(report.subsongs_started, 0);
                    assert!(!report.end_of_file);
                    assert!(engine.position_frames() >= u64::from(RATE) / 10 * (step + 1));
                }
                if report.subsongs_started != 0 || report.end_of_file {
                    ended = true;
                    break;
                }
            }
            if loop_state == ResolvedLoopState::Infinite {
                assert!(!ended, "infinite subsong unexpectedly ended");
            } else {
                assert!(ended, "three passes did not end within six seconds");
                assert!(elapsed_blocks >= 40, "three passes ended too early");
            }
            println!(
                "song {}: {mode:?} {loop_state:?} length={:.3}s elapsed={:.1}s ok",
                song + 1,
                length_frames as f64 / f64::from(RATE),
                elapsed_blocks as f64 / 10.0,
            );
        }
    }

    let mut silent = vec![0; 0x87];
    silent[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    silent[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x01, 0x80]);
    silent[0x6e..0x70].copy_from_slice(&16_639_u16.to_le_bytes());
    silent[0x78..0x7a].copy_from_slice(&19_997_u16.to_le_bytes());
    silent[0x80..].copy_from_slice(&[0x60, 0xa9, 0x00, 0x8d, 0x00, 0x40, 0x60]);
    for mode in [RenderMode::Enhanced, RenderMode::Authentic] {
        let mut engine = ChiptuneEngine::open(
            silent.clone(),
            EngineOptions {
                mode,
                loop_state: ResolvedLoopState::Infinite,
                silence_timeout_ms: 1,
                ..EngineOptions::new(RATE)
            },
        )
        .expect("open silent fixture");
        assert_eq!(engine.silence_timeout_ms(), 500);
        for (input, expected) in [(0, 0), (1, 500), (499, 500), (500, 500), (2000, 2000)] {
            engine.set_silence_timeout_ms(input);
            assert_eq!(engine.silence_timeout_ms(), expected);
        }
        engine.wait_for_analysis().expect("silent analysis");
        assert!(
            engine
                .loop_analysis()
                .expect("analysis result")
                .proven_silence_end
        );
        assert!(engine.resolved_length_frames() >= u64::from(RATE) * 2);
        engine.play();
        let mut block = vec![0.0; RATE as usize / 10 * 2];
        for _ in 0..45 {
            let report = engine
                .render_interleaved(&mut block)
                .expect("silent render");
            assert_eq!(report.subsongs_started, 0);
            assert!(!report.end_of_file);
        }
        println!("silent fixture: {mode:?} minimum timeout and infinite restart ok");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: silence_tail_probe <file.nsf> [first_song] [last_song] [--analyze|--trace|--play|--check|--minimum-check]");
        std::process::exit(2);
    };
    let bytes = std::fs::read(path).expect("read NSF");
    let total = bytes[6];
    let first: u8 = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    let last: u8 = args
        .get(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(total)
        .min(total);
    let mode = args.get(3).map_or("--analyze", String::as_str);
    let mut failures = 0;
    for song in first - 1..last {
        match mode {
            "--minimum-check" => minimum_check(&bytes, song),
            "--trace" => {
                trace(&bytes, song);
                return;
            }
            "--play" | "--check" => {
                let on = play(&bytes, song, 2000, RenderMode::Enhanced);
                if mode == "--check" {
                    for (label, result) in [
                        ("Enhanced", on),
                        ("Authentic", play(&bytes, song, 2000, RenderMode::Authentic)),
                    ] {
                        let ok = match result.tail {
                            Some(tail) => !result.capped && tail <= 2.5,
                            None => result.seconds > 2.5,
                        };
                        println!(
                            "song {:>3}: {label:<9} timeout 2000 ms {} {}",
                            song + 1,
                            describe(&result),
                            if ok { "ok" } else { "FAIL" }
                        );
                        failures += usize::from(!ok);
                    }
                } else {
                    let off = play(&bytes, song, 0, RenderMode::Enhanced);
                    println!(
                        "song {:>3}: timeout 2000 ms {} | off {}",
                        song + 1,
                        describe(&on),
                        describe(&off)
                    );
                }
            }
            _ => analyze(&bytes, song),
        }
    }
    if failures > 0 {
        eprintln!("silence_tail_probe: {failures} subsong(s) failed");
        std::process::exit(1);
    }
}
