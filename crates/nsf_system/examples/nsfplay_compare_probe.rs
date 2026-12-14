//! NSFPlay and flutzPlayer call/write comparison (plan steps 2.4 and 7.6).
//!
//! Drives the patched `nsf2wav` reference tool as a subprocess (with `PATH` reduced to the
//! Windows system directory, so no MSYS2 is needed at run time) and stores reference captures
//! under `_local/runtime-tests/nsfplay-ref/`:
//!
//! - `examples/<slug>/regs/song-NNN.json`: `LOG_CPU=1` writes for every subsong, grouped as
//!   `init` plus one list per play tick, first 600 play ticks (fixture matrix Section 2).
//! - `examples/<slug>/audio/song-NNN/{mix,pulse1,pulse2,triangle,noise,dmc}.wav`: 60 s of the
//!   start song, the next song (wrapping) and the last song. Channel files solo one channel
//!   through `MASK`.
//! - `generated/<family>/<name>/`: the generator's NSF and `.expect.json`, the reference
//!   `writes.json`, flutzPlayer's `flutz-writes.json`, and optionally the mix and per-channel
//!   WAVs. Both players are checked against the generator's register table.
//! - `at-variants/<slug>/`: the five NSF/NSF2 fixtures from fixture matrix Section 4, with
//!   reference and flutzPlayer per-call APU write groups.
//! - `manifest.json`: tool, settings and every capture with its checks.
//!
//! Captures are skipped when their stamp (tool, input bytes and settings) is unchanged; use
//! `--force` to redo them.
//!
//! Usage: `cargo run -p nsf_system --example nsfplay_compare_probe -- [--set examples|generated|at-variants|chip-vrc6]
//! [--no-audio] [--force] [--tool PATH] [--out DIR] [--examples DIR]
//! [--vrc6-examples DIR]`

#[path = "support/nsf_gen.rs"]
mod nsf_gen;
#[path = "support/nsfplay.rs"]
mod nsfplay;

use nes_hardware::{CpuBusCycle, NullEventSink, Region};
use nsf_format::parse;
use nsf_system::NsfMachine;
use nsfplay::{fnv1a, solo_mask, NsfHeader, Render, Tool, CHANNELS, SAMPLE_RATE};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const REG_PLAY_TICKS: usize = 600;
const AUDIO_SECONDS: u32 = 60;
/// Allowed difference between the counted and the expected number of `PLAY` calls.
const PLAY_COUNT_SLACK: i64 = 1;
/// NSFPlay differences the owner accepted in step 7.6, pinned by their exact report text so any
/// change in values or position fails again. See the Phase 7 tracker for the evidence.
const ACCEPTED_DIFFERENCES: [(&str, &str); 3] = [
    (
        "frame/frame_modes: frame_modes song 1: PLAY(21) writes differ at write 0 (NSFPlay 1 writes, flutzPlayer 1): expected Some((16401, 1)), got Some((16401, 65))",
        "stock APU frame-IRQ flag ($4015 bit 6) after a parity-B $4017=$00 write; flutzPlayer passes hardware-verified apu_test 3, 4 and 6",
    ),
    (
        "at/nsf2_irq.nsf: nsf2_irq.nsf song 1: INIT writes differ at write 0 (NSFPlay 0 writes, flutzPlayer 14): expected None, got Some((16401, 31))",
        "NSFPlay suppresses IRQs during its first-INIT warm-up; the NSF2 spec's nsf2_irq.s expects IRQ-driven output before PLAY",
    ),
    (
        "at/nsf2_saw_song.nsf: nsf2_saw_song.nsf song 1: PLAY(6) writes differ at write 33 (NSFPlay 33 writes, flutzPlayer 35): expected None, got Some((16400, 135))",
        "player PLAY-to-DMC-IRQ phase; the IRQ pattern was hardware-approved through fme7_saw_song.nes",
    ),
];

fn hex16(v: u64) -> String {
    format!("{v:016x}")
}
fn groups_json(groups: &[Vec<(u16, u8)>]) -> serde_json::Value {
    let list = |g: &Vec<(u16, u8)>| {
        g.iter()
            .map(|&(a, v)| serde_json::json!([a, v]))
            .collect::<Vec<_>>()
    };
    serde_json::json!({
        "init": list(&groups[0]),
        "play_ticks": groups[1..].iter().map(list).collect::<Vec<_>>(),
    })
}

fn run_flutz_log(
    bytes: &[u8],
    song_index: u8,
    region: Region,
    expected_groups: usize,
    duration_ms: Option<u32>,
) -> Result<Vec<Vec<(u16, u8)>>, String> {
    let file = parse(bytes).map_err(|error| error.to_string())?;
    let mut machine = NsfMachine::new(&file, region).map_err(|error| error.to_string())?;
    let mut sink = NullEventSink;
    machine
        .start_track(&file, song_index, &mut sink)
        .map_err(|error| error.to_string())?;

    let mut groups = Vec::with_capacity(expected_groups);
    let mut current = Vec::new();
    let mut init_open = true;
    let mut play_open = false;
    let mut cycles = 0u64;
    let run_to_cycle = duration_ms.map(|duration_ms| {
        let start = machine
            .clock_profile()
            .cpu_cycle_start(machine.cpu_cycles());
        let duration = machine
            .clock_profile()
            .master_ticks_for_micros(u64::from(duration_ms) * 1_000);
        machine
            .clock_profile()
            .cpu_cycles_before(start.saturating_add(duration))
    });

    while run_to_cycle.map_or(groups.len() < expected_groups, |end| {
        machine.cpu_cycles() < end
    }) {
        let cycle = machine
            .clock_cpu_cycle(&mut sink)
            .map_err(|error| error.to_string())?;
        cycles += 1;
        if cycles > 30_000_000 {
            return Err(format!(
                "flutzPlayer produced {} of {expected_groups} call groups within 30 million CPU cycles ({} scheduled PLAY calls, {} deadlines; PC=${:04X})",
                groups.len(),
                machine.scheduled_play_calls(),
                machine.play_ticks_started(),
                machine.registers().pc
            ));
        }

        if let Some(CpuBusCycle::Write(write)) = cycle.cpu_bus_cycle {
            if nsf_gen::nsfplay_logs_write(write.address) {
                current.push((write.address, write.value));
            }
        }
        if cycle.play_started {
            if init_open {
                groups.push(std::mem::take(&mut current));
                init_open = false;
            } else if play_open {
                groups.push(std::mem::take(&mut current));
            }
            play_open = true;
        }
    }

    if run_to_cycle.is_some() && (init_open || play_open) {
        groups.push(current);
    }
    if groups.len() != expected_groups {
        return Err(format!(
            "flutzPlayer produced {} call groups, NSFPlay produced {expected_groups}",
            groups.len()
        ));
    }
    Ok(groups)
}

fn compare_groups(
    name: &str,
    song: u32,
    reference: &[Vec<(u16, u8)>],
    flutz: &[Vec<(u16, u8)>],
) -> Result<usize, String> {
    if reference.len() != flutz.len() {
        return Err(format!(
            "{name} song {song}: call count differs, NSFPlay {} vs flutzPlayer {}",
            reference.len().saturating_sub(1),
            flutz.len().saturating_sub(1)
        ));
    }
    for (index, (expected, actual)) in reference.iter().zip(flutz).enumerate() {
        if expected != actual {
            let call = if index == 0 {
                "INIT".to_string()
            } else {
                format!("PLAY({})", index - 1)
            };
            let write_index = expected
                .iter()
                .zip(actual)
                .position(|(expected, actual)| expected != actual)
                .unwrap_or(expected.len().min(actual.len()));
            return Err(format!(
                "{name} song {song}: {call} writes differ at write {write_index} (NSFPlay {} writes, flutzPlayer {}): expected {:?}, got {:?}",
                expected.len(),
                actual.len(),
                expected.get(write_index),
                actual.get(write_index)
            ));
        }
    }
    Ok(flutz.iter().map(Vec::len).sum())
}

// ---------------------------------------------------------------------------------------------
// Capture helpers

struct Run {
    tool: Tool,
    force: bool,
    audio: bool,
    problems: Vec<String>,
    accepted: Vec<String>,
    rendered: usize,
    skipped: usize,
}

impl Run {
    fn fail(&mut self, what: impl Into<String>) {
        let what = what.into();
        if let Some((_, reason)) = ACCEPTED_DIFFERENCES
            .iter()
            .find(|(difference, _)| *difference == what)
        {
            println!("ACCEPTED: {what} ({reason})");
            self.accepted.push(what);
            return;
        }
        eprintln!("FAIL: {what}");
        self.problems.push(what);
    }

    /// True when `dir/stamp.txt` already holds `stamp` (and `--force` is off).
    fn up_to_date(&self, dir: &Path, stamp: &str) -> bool {
        !self.force && std::fs::read_to_string(dir.join("stamp.txt")).is_ok_and(|s| s == stamp)
    }

    fn reset_dir(dir: &Path) -> Result<(), String> {
        if dir.exists() {
            std::fs::remove_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
    }

    /// Mix plus one solo WAV per channel; returns per-file stats for the manifest.
    fn capture_audio(
        &mut self,
        nsf: &Path,
        track: u32,
        ms: u32,
        dir: &Path,
    ) -> Result<serde_json::Value, String> {
        let mut files = serde_json::Map::new();
        let expected = (ms as u64 * SAMPLE_RATE as u64 / 1000) as usize;
        let masks = std::iter::once(("mix", None)).chain(
            CHANNELS
                .iter()
                .enumerate()
                .map(|(i, c)| (*c, Some(solo_mask(i)))),
        );
        for (name, mask) in masks {
            let wav = dir.join(format!("{name}.wav"));
            self.tool.render(&Render {
                nsf,
                track,
                ms,
                mask,
                log: None,
                config: &[],
                wav: &wav,
            })?;
            self.rendered += 1;
            let stats = nsfplay::stats(&nsfplay::read_wav(&wav)?);
            if stats.samples != expected {
                return Err(format!(
                    "{}: {} samples, expected {expected}",
                    wav.display(),
                    stats.samples
                ));
            }
            files.insert(name.into(), serde_json::json!({ "samples": stats.samples, "peak": stats.peak, "rms": (stats.rms * 10.0).round() / 10.0 }));
        }
        Ok(serde_json::Value::Object(files))
    }
}

// ---------------------------------------------------------------------------------------------
// Example files

fn read_header(bytes: &[u8]) -> Result<NsfHeader, String> {
    let h = NsfHeader::read(bytes)?;
    if h.region & 3 != 0 || h.chips != 0 {
        return Err(
            "examples are NTSC base-APU files by contract (fixture matrix Section 2)".into(),
        );
    }
    Ok(h)
}
fn read_vrc6_header(bytes: &[u8]) -> Result<NsfHeader, String> {
    let h = NsfHeader::read(bytes)?;
    if h.region & 3 != 0 || h.chips != 1 {
        return Err("VRC6 references must be NTSC NSF files with only VRC6 enabled".into());
    }
    Ok(h)
}
/// Lowercase words of the file name before the first `(` or `[`, joined by `-`.
fn slug(file_name: &str) -> String {
    let stem = file_name.trim_end_matches(".nsf");
    let head = stem.split(['(', '[']).next().unwrap_or(stem);
    head.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("-")
}

fn audio_songs(h: &NsfHeader) -> Vec<u32> {
    let next = h.start % h.songs + 1;
    let mut songs = vec![h.start];
    for s in [next, h.songs] {
        if !songs.contains(&s) {
            songs.push(s);
        }
    }
    songs
}

fn capture_example(
    run: &mut Run,
    nsf: &Path,
    out: &Path,
    vrc6: bool,
) -> Result<serde_json::Value, String> {
    let bytes = std::fs::read(nsf).map_err(|e| format!("{}: {e}", nsf.display()))?;
    let h = if vrc6 {
        read_vrc6_header(&bytes)?
    } else {
        read_header(&bytes)?
    };
    let file_name = nsf.file_name().unwrap().to_string_lossy().into_owned();
    let dir = out.join(slug(&file_name));
    let reg_ms = ((REG_PLAY_TICKS as u64 + 4) * h.ntsc_us as u64 / 1000 + 100) as u32;
    let audio = audio_songs(&h);
    let settings = format!(
        "flutz-machine-v1; regs {REG_PLAY_TICKS} ticks {reg_ms} ms; audio {} {AUDIO_SECONDS} s {:?}",
        run.audio, audio
    );
    let stamp = format!(
        "{} {} {}",
        hex16(run.tool.hash),
        hex16(fnv1a(0, &bytes)),
        settings
    );

    let mut entry = serde_json::json!({
        "file": file_name,
        "dir": dir.file_name().unwrap().to_string_lossy(),
        "songs": h.songs,
        "start_song": h.start,
        "play_period_us": h.ntsc_us,
        "reg_play_ticks": REG_PLAY_TICKS,
        "audio_songs": audio,
        "audio_seconds": if run.audio { AUDIO_SECONDS } else { 0 },
    });
    if run.up_to_date(&dir, &stamp) {
        let previous = std::fs::read_to_string(dir.join("capture.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        if let Some(previous) = previous {
            run.skipped += 1;
            println!("  up to date  {}", dir.display());
            return Ok(previous);
        }
    }
    Run::reset_dir(&dir)?;
    std::fs::create_dir_all(dir.join("regs")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir.join("flutz")).map_err(|e| e.to_string())?;
    let log = dir.join("regs").join("nsf2wav.log");
    let scratch_wav = dir.join("regs").join("render.wav");
    let mut writes_total = 0;
    let mut flutz_writes_total = 0;
    for song in 1..=h.songs {
        run.tool.render(&Render {
            nsf,
            track: song,
            ms: reg_ms,
            mask: None,
            log: Some(&log),
            config: &[],
            wav: &scratch_wav,
        })?;
        run.rendered += 1;
        let text = std::fs::read_to_string(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let mut groups =
            nsfplay::parse_log(&text).map_err(|e| format!("{file_name} song {song}: {e}"))?;
        let minimum_groups = if vrc6 { 2 } else { REG_PLAY_TICKS + 1 };
        if groups.len() < minimum_groups {
            return Err(format!(
                "{file_name} song {song}: only {} play ticks in {reg_ms} ms (minimum {minimum})",
                groups.len().saturating_sub(1),
                minimum = minimum_groups - 1
            ));
        }
        if groups.len() > REG_PLAY_TICKS + 1 {
            groups.truncate(REG_PLAY_TICKS + 1);
        }
        let flutz = run_flutz_log(
            &bytes,
            (song - 1) as u8,
            Region::Ntsc,
            groups.len(),
            (vrc6 && groups.len() == 2).then_some(reg_ms),
        )?;
        std::fs::write(
            dir.join("flutz").join(format!("song-{song:03}.json")),
            serde_json::to_string(&groups_json(&flutz)).unwrap(),
        )
        .map_err(|e| e.to_string())?;
        flutz_writes_total += compare_groups(&file_name, song, &groups, &flutz)?;
        writes_total += groups.iter().map(Vec::len).sum::<usize>();
        let json = serde_json::to_string(&groups_json(&groups)).unwrap();
        std::fs::write(dir.join("regs").join(format!("song-{song:03}.json")), json)
            .map_err(|e| e.to_string())?;
    }
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&scratch_wav);
    entry["reg_writes"] = serde_json::json!(writes_total);
    entry["flutz_reg_writes"] = serde_json::json!(flutz_writes_total);
    entry["matching_songs"] = serde_json::json!(h.songs);

    if run.audio {
        let mut audio_entries = serde_json::Map::new();
        for &song in &audio {
            let song_dir = dir.join("audio").join(format!("song-{song:03}"));
            std::fs::create_dir_all(&song_dir).map_err(|e| e.to_string())?;
            let stats = run.capture_audio(nsf, song, AUDIO_SECONDS * 1000, &song_dir)?;
            if stats["mix"]["peak"] == 0 {
                println!("  note: {file_name} song {song} mix is silent");
            }
            audio_entries.insert(format!("song-{song:03}"), stats);
        }
        entry["audio"] = serde_json::Value::Object(audio_entries);
    }
    println!(
        "  captured    {} ({} songs, {} writes)",
        dir.display(),
        h.songs,
        writes_total
    );
    std::fs::write(
        dir.join("capture.json"),
        serde_json::to_string_pretty(&entry).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    std::fs::write(dir.join("stamp.txt"), stamp).map_err(|e| e.to_string())?;
    Ok(entry)
}

// ---------------------------------------------------------------------------------------------
// Generated files

fn capture_generated(
    run: &mut Run,
    g: &nsf_gen::Generated,
    out: &Path,
) -> Result<serde_json::Value, String> {
    let dir = out.join(g.family).join(&g.name);
    let settings = format!(
        "flutz-machine-v1; {} ms; audio {}",
        g.min_render_ms, run.audio
    );
    let stamp = format!(
        "{} {} {}",
        hex16(run.tool.hash),
        hex16(fnv1a(0, &g.bytes)),
        settings
    );
    if run.up_to_date(&dir, &stamp) {
        if let Some(previous) = std::fs::read_to_string(dir.join("capture.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
        {
            run.skipped += 1;
            return Ok(previous);
        }
    }
    Run::reset_dir(&dir)?;
    let nsf = dir.join(format!("{}.nsf", g.name));
    std::fs::write(&nsf, &g.bytes).map_err(|e| e.to_string())?;
    std::fs::write(
        dir.join(format!("{}.expect.json", g.name)),
        serde_json::to_string_pretty(&g.expect).unwrap(),
    )
    .map_err(|e| e.to_string())?;

    let log = dir.join("nsf2wav.log");
    let mix = dir.join("mix.wav");
    run.tool.render(&Render {
        nsf: &nsf,
        track: 1,
        ms: g.min_render_ms,
        mask: None,
        log: Some(&log),
        config: &[],
        wav: &mix,
    })?;
    run.rendered += 1;
    let text = std::fs::read_to_string(&log).map_err(|e| e.to_string())?;
    let groups = nsfplay::parse_log(&text)?;
    let region = if g.played_as_pal {
        Region::Pal
    } else {
        Region::Ntsc
    };
    let flutz = run_flutz_log(&g.bytes, 0, region, groups.len(), None)?;
    std::fs::write(
        dir.join("flutz-writes.json"),
        serde_json::to_string(&groups_json(&flutz)).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    let flutz_writes = compare_groups(&g.name, 1, &groups, &flutz)?;
    std::fs::write(
        dir.join("writes.json"),
        serde_json::to_string(&groups_json(&groups)).unwrap(),
    )
    .map_err(|e| e.to_string())?;

    let mut checks = Vec::new();
    let expected = &g.expected_groups;
    let mismatch = (0..expected.len()).find(|&i| groups.get(i) != Some(&expected[i]));
    match mismatch {
        None => checks.push("log equals register table".to_string()),
        Some(i) => {
            let at = if i == 0 {
                "INIT".to_string()
            } else {
                format!("PLAY({})", i - 1)
            };
            return Err(format!(
                "{}: NSFPlay log differs from the register table at {at}: got {:04X?}, expected {:04X?}",
                g.name,
                groups.get(i),
                expected[i]
            ));
        }
    }
    if let Some(extra) = groups[expected.len().min(groups.len())..]
        .iter()
        .position(|t| !t.is_empty())
    {
        return Err(format!(
            "{}: writes after the end of the table at PLAY({})",
            g.name,
            expected.len() - 1 + extra
        ));
    }
    checks.push("no writes after the table".to_string());
    let plays = groups.len() as i64 - 1;
    // NSFPlay issues the first PLAY at time zero.
    let expected_plays = (g.min_render_ms as u64 * 1000 / g.play_period_us as u64) as i64 + 1;
    if (plays - expected_plays).abs() > PLAY_COUNT_SLACK {
        return Err(format!(
            "{}: {plays} PLAY calls in {} ms, expected about {expected_plays} for a {} us play period",
            g.name, g.min_render_ms, g.play_period_us
        ));
    }
    checks.push(format!("{plays} PLAY calls (expected {expected_plays})"));

    let mut entry = serde_json::json!({
        "family": g.family,
        "name": g.name,
        "played_as": if g.played_as_pal { "pal" } else { "ntsc" },
        "play_period_us": g.play_period_us,
        "render_ms": g.min_render_ms,
        "table_play_ticks": g.play_ticks,
        "logged_play_calls": plays,
        "checks": checks,
        "flutz_matching_groups": flutz.len(),
        "flutz_matching_writes": flutz_writes,
    });
    if run.audio {
        entry["audio"] = run.capture_audio(&nsf, 1, g.min_render_ms, &dir)?;
    }
    std::fs::write(
        dir.join("capture.json"),
        serde_json::to_string_pretty(&entry).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    std::fs::write(dir.join("stamp.txt"), stamp).map_err(|e| e.to_string())?;
    Ok(entry)
}

// ---------------------------------------------------------------------------------------------
// NSF/NSF2 fixtures

const AT_VARIANTS: [&str; 5] = [
    "nsf2_init_no_play.nsf",
    "nsf2_init_play.nsf",
    "nsf2_irq.nsf",
    "nsf2_saw_song.nsf",
    "nsf_init_y.nsf",
];

fn capture_at_variant(
    run: &mut Run,
    root: &Path,
    name: &str,
    out: &Path,
) -> Result<serde_json::Value, String> {
    let nsf = root.join("_local").join("nsf-tests").join("at").join(name);
    let bytes = std::fs::read(&nsf).map_err(|error| format!("{}: {error}", nsf.display()))?;
    let header = NsfHeader::read(&bytes)?;
    let file = parse(&bytes).map_err(|error| error.to_string())?;
    let suppressed = file.features().suppressed_play;
    let period_us = u64::from(header.ntsc_us);
    let render_ms = if suppressed {
        1_000
    } else {
        ((REG_PLAY_TICKS as u64 + 4) * period_us / 1_000 + 100) as u32
    };
    let dir = out.join(slug(name));
    let settings = format!("flutz-machine-v1; {render_ms} ms; suppressed {suppressed}");
    let stamp = format!(
        "{} {} {}",
        hex16(run.tool.hash),
        hex16(fnv1a(0, &bytes)),
        settings
    );
    if run.up_to_date(&dir, &stamp) {
        if let Some(previous) = std::fs::read_to_string(dir.join("capture.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
        {
            run.skipped += 1;
            return Ok(previous);
        }
    }

    Run::reset_dir(&dir)?;
    std::fs::create_dir_all(dir.join("regs")).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(dir.join("flutz")).map_err(|error| error.to_string())?;
    let log = dir.join("regs").join("nsf2wav.log");
    let wav = dir.join("regs").join("render.wav");
    let mut total_writes = 0;
    let mut total_calls = 0;
    for song in 1..=header.songs {
        run.tool.render(&Render {
            nsf: &nsf,
            track: song,
            ms: render_ms,
            mask: None,
            log: Some(&log),
            config: &[],
            wav: &wav,
        })?;
        run.rendered += 1;
        let reference = nsfplay::parse_log(
            &std::fs::read_to_string(&log)
                .map_err(|error| format!("{}: {error}", log.display()))?,
        )?;
        if !suppressed && reference.len() < 2 {
            return Err(format!("{name} song {song}: NSFPlay produced no PLAY call"));
        }
        let flutz = run_flutz_log(
            &bytes,
            (song - 1) as u8,
            Region::Ntsc,
            reference.len(),
            suppressed.then_some(render_ms),
        )?;
        std::fs::write(
            dir.join("regs").join(format!("song-{song:03}.json")),
            serde_json::to_string(&groups_json(&reference)).unwrap(),
        )
        .map_err(|error| error.to_string())?;
        std::fs::write(
            dir.join("flutz").join(format!("song-{song:03}.json")),
            serde_json::to_string(&groups_json(&flutz)).unwrap(),
        )
        .map_err(|error| error.to_string())?;
        let write_count = compare_groups(name, song, &reference, &flutz)?;
        total_writes += write_count;
        total_calls += reference.len().saturating_sub(1);
    }
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&wav);
    let entry = serde_json::json!({
        "file": name,
        "songs": header.songs,
        "nsf2_flags": file.header().nsf2_flags,
        "render_ms": render_ms,
        "logged_play_calls": total_calls,
        "matching_register_writes": total_writes,
    });
    std::fs::write(
        dir.join("capture.json"),
        serde_json::to_string_pretty(&entry).unwrap(),
    )
    .map_err(|error| error.to_string())?;
    std::fs::write(dir.join("stamp.txt"), stamp).map_err(|error| error.to_string())?;
    Ok(entry)
}

// ---------------------------------------------------------------------------------------------

fn main() -> ExitCode {
    let root = nsfplay::repo_root();
    let commit = nsfplay::nsfplay_commit();
    let mut tool_path = nsfplay::default_tool_path();
    let mut out = root
        .join("_local")
        .join("runtime-tests")
        .join("nsfplay-ref");
    let mut examples_dir = root.join("_local").join("nsf-examples");
    let mut vrc6_examples_dir = None;
    let (mut do_examples, mut do_generated, mut do_at_variants, mut audio, mut force) =
        (true, true, true, true, false);
    let mut vrc6_only = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} needs a value"))
        };
        match arg.as_str() {
            "--tool" => tool_path = PathBuf::from(value("--tool")),
            "--out" => out = PathBuf::from(value("--out")),
            "--examples" => examples_dir = PathBuf::from(value("--examples")),
            "--vrc6-examples" => vrc6_examples_dir = Some(PathBuf::from(value("--vrc6-examples"))),
            "--set" => match value("--set").as_str() {
                "examples" => {
                    do_generated = false;
                    do_at_variants = false;
                }
                "generated" => {
                    do_examples = false;
                    do_at_variants = false;
                }
                "at-variants" => {
                    do_examples = false;
                    do_generated = false;
                }
                "chip-vrc6" => {
                    do_examples = false;
                    do_at_variants = false;
                    do_generated = true;
                    vrc6_only = true;
                }
                other => {
                    eprintln!("unknown set {other} (examples|generated|at-variants|chip-vrc6)");
                    return ExitCode::from(2);
                }
            },
            "--no-audio" => audio = false,
            "--force" => force = true,
            other => {
                eprintln!("unknown argument {other}");
                return ExitCode::from(2);
            }
        }
    }
    if vrc6_examples_dir.is_some() && !vrc6_only {
        eprintln!("--vrc6-examples requires --set chip-vrc6");
        return ExitCode::from(2);
    }

    let tool = match Tool::open(tool_path.clone()) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("FAIL: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut run = Run {
        tool,
        force,
        audio,
        problems: Vec::new(),
        accepted: Vec::new(),
        rendered: 0,
        skipped: 0,
    };
    let mut example_entries = Vec::new();
    let mut generated_entries = Vec::new();
    let mut at_entries = Vec::new();

    if do_examples {
        println!("examples: {}", examples_dir.display());
        let mut files: Vec<PathBuf> = std::fs::read_dir(&examples_dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("nsf")))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        if files.is_empty() {
            run.fail(format!("no .nsf files in {}", examples_dir.display()));
        }
        let mut slugs: Vec<String> = files
            .iter()
            .map(|f| slug(&f.file_name().unwrap().to_string_lossy()))
            .collect();
        slugs.sort();
        slugs.dedup();
        if slugs.len() != files.len() {
            run.fail("example file names do not give unique directory names");
        }
        for f in &files {
            match capture_example(&mut run, f, &out.join("examples"), false) {
                Ok(e) => example_entries.push(e),
                Err(e) => run.fail(e),
            }
        }
    }

    if do_generated {
        println!("generated set:");
        let generated_families: Vec<&str> = if vrc6_only {
            vec!["vrc6"]
        } else {
            nsf_gen::FAMILIES.to_vec()
        };
        for family in generated_families {
            for spec in nsf_gen::family(family) {
                let name = spec.name.clone();
                let result = nsf_gen::generate(spec)
                    .and_then(|g| capture_generated(&mut run, &g, &out.join("generated")));
                match result {
                    Ok(e) => {
                        println!(
                            "  {family:>8}/{name:<20} {}",
                            e["checks"]
                                .as_array()
                                .map(|c| c
                                    .iter()
                                    .filter_map(|c| c.as_str())
                                    .collect::<Vec<_>>()
                                    .join("; "))
                                .unwrap_or_default()
                        );
                        generated_entries.push(e);
                    }

                    Err(e) => run.fail(format!("{family}/{name}: {e}")),
                }
            }
        }
    }

    if let Some(directory) = vrc6_examples_dir {
        println!("VRC6 references: {}", directory.display());
        let mut files: Vec<PathBuf> = std::fs::read_dir(&directory)
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("nsf")))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        if files.is_empty() {
            run.fail(format!("no .nsf files in {}", directory.display()));
        }
        for file in &files {
            match capture_example(&mut run, file, &out.join("vrc6-references"), true) {
                Ok(entry) => example_entries.push(entry),
                Err(error) => run.fail(error),
            }
        }
    }

    if do_at_variants {
        println!("at variants:");
        for name in AT_VARIANTS {
            match capture_at_variant(&mut run, &root, name, &out.join("at-variants")) {
                Ok(entry) => {
                    println!(
                        "  matched {} PLAY calls and {} register writes",
                        entry["logged_play_calls"].as_u64().unwrap_or(0),
                        entry["matching_register_writes"].as_u64().unwrap_or(0)
                    );
                    at_entries.push(entry);
                }
                Err(error) => run.fail(format!("at/{name}: {error}")),
            }
        }
    }

    let manifest = serde_json::json!({
        "tool": { "nsfplay_commit": commit, "exe": tool_path.display().to_string(), "fnv1a64": hex16(run.tool.hash) },
        "settings": {
            "sample_rate": SAMPLE_RATE,
            "channels": 1,
            "fade_ms": 0,
            "config": ["PLAY_ADVANCE=1", "LOG_CPU=1 (register logs only)"],
            "solo_masks": CHANNELS.iter().enumerate().map(|(i, c)| serde_json::json!({ "channel": c, "mask": solo_mask(i) })).collect::<Vec<_>>(),
            "reg_play_ticks": REG_PLAY_TICKS,
            "audio_seconds": AUDIO_SECONDS,
        },
        "examples": example_entries,
        "generated": generated_entries,
        "at_variants": at_entries,
        "problems": run.problems,
        "accepted_differences": run.accepted,
    });
    if let Err(e) = std::fs::create_dir_all(&out).and_then(|_| {
        std::fs::write(
            out.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
    }) {
        run.fail(format!("write manifest: {e}"));
    }

    println!(
        "output: {}",
        std::path::absolute(&out).unwrap_or(out.clone()).display()
    );
    println!(
        "nsf2wav runs: {} rendered, {} captures up to date",
        run.rendered, run.skipped
    );
    if run.problems.is_empty() {
        println!(
            "PASS: {} examples, {} generated files, {} at variants ({} accepted differences)",
            example_entries.len(),
            generated_entries.len(),
            at_entries.len(),
            run.accepted.len()
        );
        ExitCode::SUCCESS
    } else {
        eprintln!("FAIL: {} problem(s)", run.problems.len());
        ExitCode::FAILURE
    }
}
