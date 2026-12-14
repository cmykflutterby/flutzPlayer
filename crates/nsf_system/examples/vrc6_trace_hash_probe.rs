//! Hashes the complete audio event trace of real NSF files so publication changes can be checked
//! for exact equality (event payloads, channels, timestamps and order) before and after a change.
//!
//! Each file runs its starting song twice: once with a sink that wants VRC6 divider-timer events
//! (the default stream) and once with a sink that declines them (the Enhanced stream).
//!
//! Usage:
//! `cargo run --release -p nsf_system --example vrc6_trace_hash_probe -- <dir> <seconds> --write <file>`
//! `cargo run --release -p nsf_system --example vrc6_trace_hash_probe -- <dir> <seconds> --compare <file>`

use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    path::PathBuf,
};

use nes_hardware::{AudioEventSink, AudioSinkError, Region, TimedAudioEvent};
use nsf_format::parse;
use nsf_system::NsfMachine;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct HashSink {
    hasher: DefaultHasher,
    events: u64,
    wants_timers: bool,
    suppressed_timers: u64,
}

impl HashSink {
    fn new(wants_timers: bool) -> Self {
        Self {
            hasher: DefaultHasher::new(),
            events: 0,
            wants_timers,
            suppressed_timers: 0,
        }
    }
}

impl AudioEventSink for HashSink {
    fn remaining_capacity(&self) -> usize {
        usize::MAX
    }

    fn push(&mut self, event: TimedAudioEvent) -> std::result::Result<(), AudioSinkError> {
        event.hash(&mut self.hasher);
        self.events += 1;
        Ok(())
    }

    fn wants_vrc6_divider_timers(&self) -> bool {
        self.wants_timers
    }

    fn record_suppressed_vrc6_divider_timers(&mut self, count: u64) {
        self.suppressed_timers += count;
    }
}

fn trace(bytes: &[u8], seconds: u64, wants_timers: bool) -> Result<String> {
    let file = parse(bytes)?;
    let mut machine = NsfMachine::new(&file, Region::Ntsc)?;
    let mut sink = HashSink::new(wants_timers);
    machine.start_track(&file, file.header().starting_song, &mut sink)?;
    let cpu = machine.clock_profile().cpu_hz();
    let cycles = seconds * cpu.num() / cpu.den();
    for _ in 0..cycles {
        machine.clock_cpu_cycle(&mut sink)?;
    }
    Ok(format!(
        "events={} suppressed_timers={} hash={:016x}",
        sink.events,
        sink.suppressed_timers,
        sink.hasher.finish()
    ))
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().ok_or("expected <dir>")?);
    let seconds: u64 = args.next().ok_or("expected <seconds>")?.parse()?;
    let (mode, path) = (
        args.next().ok_or("expected --write or --compare")?,
        PathBuf::from(args.next().ok_or("expected an output/compare file")?),
    );

    let mut files: Vec<_> = fs::read_dir(&dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("nsf"))
        })
        .collect();
    files.sort();

    let mut report = String::new();
    for path in &files {
        let bytes = fs::read(path)?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        for (label, wants_timers) in [("timers", true), ("no-timers", false)] {
            let line = format!("{name} {label} {}\n", trace(&bytes, seconds, wants_timers)?);
            print!("{line}");
            report.push_str(&line);
        }
    }

    match mode.as_str() {
        "--write" => {
            fs::write(&path, &report)?;
            println!("wrote {}", path.display());
        }
        "--compare" => {
            let expected = fs::read_to_string(&path)?;
            if expected != report {
                for (want, got) in expected.lines().zip(report.lines()) {
                    if want != got {
                        println!("MISMATCH\n  want: {want}\n  got:  {got}");
                    }
                }
                return Err("event traces differ from the recorded baseline".into());
            }
            println!(
                "PASS: {} traces identical to {}",
                files.len() * 2,
                path.display()
            );
        }
        _ => return Err("expected --write or --compare".into()),
    }
    Ok(())
}
