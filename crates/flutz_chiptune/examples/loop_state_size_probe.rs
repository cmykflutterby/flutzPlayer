//! Loop-state size probe: for each subsong, analyses its loop, then measures the two ways to
//! restore the loop-start machine state without analysing again:
//! - stored state: bytes of CPU RAM ($0000-$07FF) and cartridge RAM ($6000-$7FFF) at the loop
//!   start, raw, nonzero, and with zero runs collapsed (a simple size estimate, not a format);
//! - fast-forward: wall time of `seek_checkpoint` from track start to the loop start.
//!
//! Usage: `loop_state_size_probe -- <file.nsf|dir> [max_songs]`. Output is printed; nothing is
//! written.

use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Instant,
};

use flutz_chiptune::{analyze_subsong, seek_checkpoint, Region};
use nes_hardware::NullEventSink;
use nsf_system::{nsf_format, NsfMachine, NsfMachineCheckpoint};

const RAM: std::ops::Range<u16> = 0x0000..0x0800;
const WRAM: std::ops::Range<u16> = 0x6000..0x8000;

/// Bytes after replacing each zero run of 3+ with a 3-byte marker and prefixing literal runs
/// with a 1-byte length (runs over 255 split).
fn zero_rle_size(bytes: &[u8]) -> usize {
    let mut size = 0;
    let mut index = 0;
    while index < bytes.len() {
        let zeros = bytes[index..].iter().take_while(|b| **b == 0).count();
        if zeros >= 3 {
            size += 3;
            index += zeros;
            continue;
        }
        let mut literal = 0_usize;
        while index < bytes.len() {
            let zeros = bytes[index..].iter().take_while(|b| **b == 0).count();
            if zeros >= 3 {
                break;
            }
            literal += 1;
            index += 1;
        }
        size += literal + literal.div_ceil(255);
    }
    size
}

fn read_range(machine: &NsfMachine, range: std::ops::Range<u16>) -> Vec<u8> {
    range
        .map(|address| machine.memory().peek(address).value)
        .collect()
}

fn files(path: &Path) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    if path.is_dir() {
        let mut files: Vec<PathBuf> = fs::read_dir(path)?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("nsf"))
            })
            .collect();
        files.sort();
        Ok(files)
    } else {
        Ok(vec![path.to_path_buf()])
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let path = PathBuf::from(
        args.next()
            .ok_or("usage: loop_state_size_probe <file.nsf|dir> [max_songs]")?,
    );
    let max_songs = args.next().map(|s| s.parse::<u8>()).transpose()?;
    println!(
        "inline NsfMachineCheckpoint size: {} bytes (includes the 2048-byte CPU RAM array and Vec headers; heap memory excluded)",
        std::mem::size_of::<NsfMachineCheckpoint>()
    );
    println!(
        "{:<22} {:>4} {:>9} {:>9} {:>8} {:>8} {:>8} {:>8}",
        "file", "song", "loop_s", "analyze", "ff_ms", "raw_B", "nz_B", "rle_B"
    );
    for file_path in files(&path)? {
        let bytes = fs::read(&file_path)?;
        let file = nsf_format::parse(&bytes)?;
        let songs = file.header().songs;
        let songs = max_songs.map_or(songs, |max| songs.min(max));
        let name = file_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (mut total_rle, mut total_raw, mut total_ff_ms, mut looped) = (0usize, 0usize, 0f64, 0);
        for song in 0..songs {
            let started = Instant::now();
            let analysis = analyze_subsong(&bytes, Region::Ntsc, song)?;
            let analyze_ms = started.elapsed().as_secs_f64() * 1000.0;
            let Some(loop_start) = analysis.loop_start else {
                println!(
                    "{name:<22} {:>4} {:>9} {analyze_ms:>8.0}ms {:>8}",
                    song + 1,
                    "none",
                    "-"
                );
                continue;
            };
            let started = Instant::now();
            let seek = seek_checkpoint(&bytes, Region::Ntsc, song, loop_start, None)?;
            let ff_ms = started.elapsed().as_secs_f64() * 1000.0;
            let mut machine = NsfMachine::new(&file, Region::Ntsc)?;
            machine.restore(&seek.checkpoint, &mut NullEventSink)?;
            let mut memory = read_range(&machine, RAM);
            memory.extend(read_range(&machine, WRAM));
            let nonzero = memory.iter().filter(|b| **b != 0).count();
            let rle = zero_rle_size(&memory);
            let loop_seconds = loop_start as f64 * f64::from(machine.play_rate_us()) / 1_000_000.0;
            println!(
                "{name:<22} {:>4} {loop_seconds:>8.1}s {analyze_ms:>7.0}ms {ff_ms:>8.1} {:>8} {nonzero:>8} {rle:>8}",
                song + 1,
                memory.len()
            );
            total_rle += rle;
            total_raw += memory.len();
            total_ff_ms += ff_ms;
            looped += 1;
        }
        println!(
            "{name:<22} total: {looped} looped subsongs, raw {total_raw} B, rle {total_rle} B, fast-forward {total_ff_ms:.0} ms"
        );
    }
    Ok(())
}
