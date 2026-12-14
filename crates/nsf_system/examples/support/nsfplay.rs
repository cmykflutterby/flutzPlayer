//! Shared NSFPlay (`nsf2wav`) helpers for the `nsf_system` probes: tool discovery and
//! subprocess runs, `LOG_CPU` log parsing, WAV reading and writing, and the NSF header fields
//! the probes need before the NSF reader exists. Included with `#[path]`; not a cargo target.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const SAMPLE_RATE: u32 = 48_000;
/// NSFPlay `MASK` bit order for the base APU.
pub const CHANNELS: [&str; 5] = ["pulse1", "pulse2", "triangle", "noise", "dmc"];
pub const NTSC_DEFAULT_RATE_US: u32 = 16_639;
pub const PAL_DEFAULT_RATE_US: u32 = 19_997;

pub fn repo_root() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    std::path::absolute(&root).unwrap_or(root)
}

pub fn nsfplay_commit() -> &'static str {
    include_str!("../nsfplay/UPSTREAM.md")
        .lines()
        .find_map(|l| l.strip_prefix("- Commit: `"))
        .and_then(|l| l.split('`').next())
        .expect("UPSTREAM.md names the commit")
}

pub fn default_tool_path() -> PathBuf {
    repo_root()
        .join("_local")
        .join("tools")
        .join("nsfplay")
        .join(nsfplay_commit())
        .join("nsf2wav.exe")
}

pub fn fnv1a(seed: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(seed ^ 0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    })
}

/// `MASK` value that mutes every channel except `channel` (a set bit mutes).
pub fn solo_mask(channel: usize) -> u32 {
    0x7FFF_FFFF & !(1u32 << channel)
}

pub struct Tool {
    pub exe: PathBuf,
    pub hash: u64,
    path_env: String,
}

pub struct Render<'a> {
    pub nsf: &'a Path,
    /// 1-based, as nsf2wav's `-t`. nsf2wav wraps an out-of-range track to 1, so callers check.
    pub track: u32,
    pub ms: u32,
    pub mask: Option<u32>,
    pub log: Option<&'a Path>,
    pub config: &'a [String],
    pub wav: &'a Path,
}

impl Tool {
    pub fn open(exe: PathBuf) -> Result<Tool, String> {
        let bytes = std::fs::read(&exe)
            .map_err(|e| format!("{}: {e} (run build-init.ps1)", exe.display()))?;
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        Ok(Tool {
            exe,
            hash: fnv1a(0, &bytes),
            path_env: format!(r"{system_root}\System32"),
        })
    }

    /// Runs nsf2wav without fade or the player's own fade (`PLAY_ADVANCE=1`), with `PATH`
    /// reduced to the Windows system directory.
    pub fn render(&self, r: &Render) -> Result<(), String> {
        let mut cmd = Command::new(&self.exe);
        cmd.env("PATH", &self.path_env)
            .args([
                "-q",
                "-t",
                &r.track.to_string(),
                "-l",
                &r.ms.to_string(),
                "-f",
                "0",
                "-s",
            ])
            .arg(SAMPLE_RATE.to_string())
            .args(["-C", "PLAY_ADVANCE=1"]);
        if let Some(mask) = r.mask {
            cmd.arg("-C").arg(format!("MASK={mask}"));
        }
        if let Some(log) = r.log {
            if log.exists() {
                std::fs::remove_file(log).map_err(|e| format!("{}: {e}", log.display()))?;
            }
            cmd.args(["-C", "LOG_CPU=1", "-C"])
                .arg(format!("LOG_CPU_FILE={}", log.display()));
        }
        for kv in r.config {
            cmd.arg("-C").arg(kv);
        }
        cmd.arg(r.nsf).arg(r.wav).stdin(Stdio::null());
        let out = cmd
            .output()
            .map_err(|e| format!("{}: {e}", self.exe.display()))?;
        if !out.status.success() {
            return Err(format!(
                "nsf2wav failed ({}) on {} track {}: {}",
                out.status,
                r.nsf.display(),
                r.track,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }
}

/// `LOG_CPU=1` log split into groups: index 0 is `INIT`, index `n + 1` is `PLAY(n)`.
/// Patched cycle fields are accepted and ignored for compatibility.
pub fn parse_log(text: &str) -> Result<Vec<Vec<(u16, u8)>>, String> {
    let mut groups: Vec<Vec<(u16, u8)>> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        let bad = || format!("log line {}: unexpected `{line}`", i + 1);
        let inner = |prefix: &str| line.strip_prefix(prefix).and_then(|r| r.strip_suffix(')'));
        if line.is_empty() || line.starts_with("BEGIN(") {
            continue;
        } else if line.starts_with("INIT(") {
            if !groups.is_empty() {
                return Err(format!("log line {}: second INIT", i + 1));
            }
            groups.push(Vec::new());
        } else if let Some(n) = inner("PLAY(") {
            let n: usize = n
                .split(',')
                .next()
                .unwrap_or("")
                .parse()
                .map_err(|_| bad())?;
            if groups.is_empty() || n != groups.len() - 1 {
                return Err(format!("log line {}: PLAY({n}) out of sequence", i + 1));
            }
            groups.push(Vec::new());
        } else if let Some(args) = inner("WRITE(") {
            let fields: Vec<_> = args.split(',').collect();
            if !(2..=3).contains(&fields.len())
                || fields
                    .get(2)
                    .is_some_and(|cycle| cycle.parse::<u64>().is_err())
            {
                return Err(bad());
            }
            let a = u16::from_str_radix(fields[0], 16).map_err(|_| bad())?;
            let v = u8::from_str_radix(fields[1], 16).map_err(|_| bad())?;
            groups
                .last_mut()
                .ok_or_else(|| format!("log line {}: WRITE before INIT", i + 1))?
                .push((a, v));
        } else {
            return Err(bad());
        }
    }
    if groups.is_empty() {
        return Err("log has no INIT".into());
    }
    Ok(groups)
}

#[derive(Debug)]
pub enum TimedCpuLogEvent {
    Init { song: u8, region: u8 },
    Play { tick: usize },
    Write { address: u16, value: u8 },
    Read { address: u16 },
}

#[derive(Debug)]
pub struct TimedCpuLogEntry {
    pub cycle: u64,
    pub event: TimedCpuLogEvent,
}

/// Parses the patched `LOG_CPU=2/3` format. Bus-access timings are instruction-entry clocks,
/// not individual bus-cycle timestamps; INIT/PLAY markers use the current player clock.
pub fn parse_timed_log(text: &str) -> Result<Vec<TimedCpuLogEntry>, String> {
    let mut entries = Vec::new();
    let mut last_play = None;
    let mut saw_init = false;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        let bad = || format!("timed log line {}: unexpected `{line}`", index + 1);
        let inner = |prefix: &str| line.strip_prefix(prefix).and_then(|r| r.strip_suffix(')'));
        if line.is_empty() || line.starts_with("BEGIN(") {
            continue;
        }
        let (event, cycle) = if let Some(args) = inner("INIT(") {
            let fields: Vec<_> = args.split(',').collect();
            if fields.len() != 3 || saw_init {
                return Err(bad());
            }
            saw_init = true;
            (
                TimedCpuLogEvent::Init {
                    song: u8::from_str_radix(fields[0], 16).map_err(|_| bad())?,
                    region: u8::from_str_radix(fields[1], 16).map_err(|_| bad())?,
                },
                fields[2].parse::<u64>().map_err(|_| bad())?,
            )
        } else if let Some(args) = inner("PLAY(") {
            let fields: Vec<_> = args.split(',').collect();
            if fields.len() != 2 || !saw_init {
                return Err(bad());
            }
            let tick = fields[0].parse::<usize>().map_err(|_| bad())?;
            if last_play.is_some_and(|last| tick != last + 1) {
                return Err(bad());
            }
            last_play = Some(tick);
            (
                TimedCpuLogEvent::Play { tick },
                fields[1].parse::<u64>().map_err(|_| bad())?,
            )
        } else if let Some(args) = inner("WRITE(") {
            let fields: Vec<_> = args.split(',').collect();
            if fields.len() != 3 || !saw_init {
                return Err(bad());
            }
            (
                TimedCpuLogEvent::Write {
                    address: u16::from_str_radix(fields[0], 16).map_err(|_| bad())?,
                    value: u8::from_str_radix(fields[1], 16).map_err(|_| bad())?,
                },
                fields[2].parse::<u64>().map_err(|_| bad())?,
            )
        } else if let Some(args) = inner("READ(") {
            let fields: Vec<_> = args.split(',').collect();
            if fields.len() != 2 || !saw_init {
                return Err(bad());
            }
            (
                TimedCpuLogEvent::Read {
                    address: u16::from_str_radix(fields[0], 16).map_err(|_| bad())?,
                },
                fields[1].parse::<u64>().map_err(|_| bad())?,
            )
        } else {
            return Err(bad());
        };
        entries.push(TimedCpuLogEntry { cycle, event });
    }
    if !saw_init {
        return Err("timed log has no INIT marker".into());
    }
    Ok(entries)
}

/// Reads a 16-bit mono PCM WAV at [`SAMPLE_RATE`].
pub fn read_wav(path: &Path) -> Result<Vec<i16>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let bad = || {
        format!(
            "{}: not a 16-bit mono {SAMPLE_RATE} Hz PCM WAV",
            path.display()
        )
    };
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(bad());
    }
    let mut at = 12;
    let (mut format_ok, mut data) = (false, None);
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let len = u32::from_le_bytes(b[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &b[at + 8..(at + 8 + len).min(b.len())];
        if id == b"fmt " && body.len() >= 16 {
            let u16_at = |o: usize| u16::from_le_bytes([body[o], body[o + 1]]);
            let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            format_ok = u16_at(0) == 1 && u16_at(2) == 1 && rate == SAMPLE_RATE && u16_at(14) == 16;
        } else if id == b"data" {
            data = Some(body);
        }
        at += 8 + len + (len & 1);
    }
    let data = data.filter(|_| format_ok).ok_or_else(bad)?;
    Ok(data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes(*s))
        .collect())
}

/// Reads stereo PCM16 from Mesen and downmixes centered channels to mono.
pub fn read_stereo_wav_mono(path: &Path) -> Result<Vec<i16>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let bad = || {
        format!(
            "{}: not a stereo 16-bit {SAMPLE_RATE} Hz PCM WAV",
            path.display()
        )
    };
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(bad());
    }

    let mut at = 12usize;
    let mut format_ok = false;
    let mut data = None;
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let length = u32::from_le_bytes(b[at + 4..at + 8].try_into().unwrap()) as usize;
        let start = at + 8;
        let end = start
            .checked_add(length)
            .filter(|&end| end <= b.len())
            .ok_or_else(bad)?;
        let body = &b[start..end];
        if id == b"fmt " && body.len() >= 16 {
            let u16_at = |offset: usize| u16::from_le_bytes([body[offset], body[offset + 1]]);
            let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            format_ok = u16_at(0) == 1
                && u16_at(2) == 2
                && rate == SAMPLE_RATE
                && u16_at(12) == 4
                && u16_at(14) == 16;
        } else if id == b"data" {
            data = Some(body);
        }
        at = end.checked_add(length & 1).ok_or_else(bad)?;
    }

    let data = data
        .filter(|data| format_ok && data.len().is_multiple_of(4))
        .ok_or_else(bad)?;
    Ok(data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|frame| {
            let left = i16::from_le_bytes([frame[0], frame[1]]) as i32;
            let right = i16::from_le_bytes([frame[2], frame[3]]) as i32;
            ((left + right) / 2) as i16
        })
        .collect())
}

pub fn write_wav(path: &Path, samples: &[i16]) -> Result<(), String> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    b.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, b).map_err(|e| format!("{}: {e}", path.display()))
}

pub struct WavStats {
    pub samples: usize,
    pub peak: i32,
    pub rms: f64,
}

pub fn stats(samples: &[i16]) -> WavStats {
    let peak = samples.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0);
    let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = if samples.is_empty() {
        0.0
    } else {
        (sum / samples.len() as f64).sqrt()
    };
    WavStats {
        samples: samples.len(),
        peak,
        rms,
    }
}

/// Header fields the probes need, read straight from the NSF 1 header.
pub struct NsfHeader {
    pub songs: u32,
    pub start: u32,
    pub ntsc_us: u32,
    pub pal_us: u32,
    pub region: u8,
    pub chips: u8,
}

impl NsfHeader {
    pub fn read(bytes: &[u8]) -> Result<NsfHeader, String> {
        if bytes.len() < 0x80 || &bytes[..5] != b"NESM\x1A" {
            return Err("not an NSF".into());
        }
        let (songs, start) = (bytes[6] as u32, bytes[7] as u32);
        if songs == 0 || start == 0 || start > songs {
            return Err(format!("bad song count {songs} / start {start}"));
        }
        let rate = |at: usize, default: u32| match u16::from_le_bytes([bytes[at], bytes[at + 1]]) {
            0 => default,
            us => us as u32,
        };
        Ok(NsfHeader {
            songs,
            start,
            ntsc_us: rate(0x6E, NTSC_DEFAULT_RATE_US),
            pal_us: rate(0x78, PAL_DEFAULT_RATE_US),
            region: bytes[0x7A],
            chips: bytes[0x7B],
        })
    }

    /// Region NSFPlay plays with its default `REGION=0`: PAL for PAL-only and PAL-preferring
    /// dual files (region byte `& 3` of 1 or 3).
    pub fn plays_pal(&self) -> bool {
        matches!(self.region & 3, 1 | 3)
    }

    pub fn play_period_us(&self) -> u32 {
        if self.plays_pal() {
            self.pal_us
        } else {
            self.ntsc_us
        }
    }
}
