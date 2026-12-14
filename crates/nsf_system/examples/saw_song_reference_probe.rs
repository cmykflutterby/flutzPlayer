//! Third-party listening references for the Phase 7.6 saw-song hardware comparison: an NSFPlay
//! render of the pinned `nsf2_saw_song.nsf` and FCEUX captures of the generated saw-song ROMs.
//!
//! `cargo run --release -p nsf_system --example saw_song_reference_probe [-- options]`
//!
//! Options:
//! - `--rom <stem>`: FCEUX capture of `_local/runtime-tests/nsf-host-listen/<stem>.nes`;
//!   repeatable, default `fme7_saw_song`.
//! - `--skip-nsfplay` / `--skip-fceux`: run only one reference.
//! - `--seconds <n>`: length of each WAV, default 60.
//!
//! Prerequisites: `.\nsf-audio\get-test-files.ps1`, `nsf_irq_rom_probe` (the ROMs),
//! `crates\nsf_system\examples\nsfplay\build-nsf2wav.ps1` and
//! `crates\nsf_system\examples\fceux\get-fceux.ps1`.
//!
//! FCEUX has no unattended WAV recorder, so the probe starts it with
//! `-avi <file> -avicapture <frame>`: it records an AVI from power-on and exits on that frame.
//! FCEUX first shows the Windows video-compression dialog; any choice works (only the PCM audio
//! track is kept), so press OK. The probe then writes the audio track to `<stem>-fceux.wav` and
//! deletes the AVI.
#[path = "support/nsfplay.rs"]
mod nsfplay;

use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

type ProbeError = Box<dyn Error>;

const FCEUX_VERSION: &str = "2.8.0";
// FCEUX's NTSC frame rate, 39375000 / 655171 Hz.
const NTSC_FPS: f64 = 60.098_813_897_440_5;
// Leaves time for the human to answer the codec dialog.
const FCEUX_TIMEOUT: Duration = Duration::from_secs(15 * 60);

struct Options {
    roms: Vec<String>,
    nsfplay: bool,
    fceux: bool,
    seconds: u32,
}

fn parse_options() -> Result<Options, ProbeError> {
    let mut options = Options {
        roms: Vec::new(),
        nsfplay: true,
        fceux: true,
        seconds: 60,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--rom" => options
                .roms
                .push(args.next().ok_or("--rom needs a ROM stem")?),
            "--skip-nsfplay" => options.nsfplay = false,
            "--skip-fceux" => options.fceux = false,
            "--seconds" => {
                options.seconds = args.next().ok_or("--seconds needs a value")?.parse()?;
            }
            other => return Err(format!("unknown option {other}").into()),
        }
    }
    if options.roms.is_empty() {
        options.roms.push("fme7_saw_song".into());
    }
    if options.seconds == 0 {
        return Err("--seconds must be positive".into());
    }
    Ok(options)
}

fn report(path: &Path, samples: &[i16], source: &str) -> Result<(), ProbeError> {
    let stats = nsfplay::stats(samples);
    let rms = stats.rms / 32768.0;
    println!(
        "WAV {} ({source}; {:.3} s, peak {:.6}, RMS {rms:.6})",
        path.display(),
        stats.samples as f64 / f64::from(nsfplay::SAMPLE_RATE),
        f64::from(stats.peak) / 32768.0
    );
    if rms < 0.01 {
        return Err(format!("{}: reference is silent", path.display()).into());
    }
    Ok(())
}

fn render_nsfplay(out: &Path, seconds: u32) -> Result<(), ProbeError> {
    let nsf = nsfplay::repo_root()
        .join("_local")
        .join("nsf-tests")
        .join("at")
        .join("nsf2_saw_song.nsf");
    if !nsf.exists() {
        return Err(format!(
            "{}: missing; run .\\nsf-audio\\get-test-files.ps1",
            nsf.display()
        )
        .into());
    }
    let tool = nsfplay::Tool::open(nsfplay::default_tool_path())?;
    let wav = out.join("nsf2_saw_song-nsfplay.wav");
    tool.render(&nsfplay::Render {
        nsf: &nsf,
        track: 1,
        ms: seconds * 1000,
        mask: None,
        log: None,
        config: &[],
        wav: &wav,
    })?;
    let samples = nsfplay::read_wav(&wav)?;
    report(
        &wav,
        &samples,
        &format!("NSFPlay {}", nsfplay::nsfplay_commit()),
    )
}

/// The PCM audio stream of an AVI: format fields and concatenated sample data.
struct AviAudio {
    format: u16,
    channels: u16,
    rate: u32,
    bits: u16,
    data: Vec<u8>,
}

/// Walks RIFF chunks in `bytes`, descending into `LIST`/`RIFF` containers.
fn walk_chunks(bytes: &[u8], each: &mut impl FnMut(&[u8; 4], &[u8])) {
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let id: [u8; 4] = bytes[at..at + 4].try_into().expect("four bytes");
        let len =
            u32::from_le_bytes(bytes[at + 4..at + 8].try_into().expect("four bytes")) as usize;
        let body = &bytes[at + 8..(at + 8 + len).min(bytes.len())];
        if (&id == b"LIST" || &id == b"RIFF") && body.len() >= 4 {
            walk_chunks(&body[4..], each);
        } else {
            each(&id, body);
        }
        at += 8 + len + (len & 1);
    }
}

fn read_avi_audio(path: &Path) -> Result<AviAudio, ProbeError> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"AVI " {
        return Err(format!("{}: not an AVI file", path.display()).into());
    }
    let mut stream = 0_usize;
    let mut audio_stream = None;
    let mut audio: Option<AviAudio> = None;
    let mut chunks = Vec::new();
    walk_chunks(&bytes[12..], &mut |id, body| match id {
        b"strh" => {
            if body.len() >= 4 && &body[..4] == b"auds" {
                audio_stream = Some(stream);
            }
            stream += 1;
        }
        b"strf" if audio_stream == Some(stream.wrapping_sub(1)) && audio.is_none() => {
            if body.len() >= 16 {
                let word = |at: usize| u16::from_le_bytes([body[at], body[at + 1]]);
                audio = Some(AviAudio {
                    format: word(0),
                    channels: word(2),
                    rate: u32::from_le_bytes(body[4..8].try_into().expect("four bytes")),
                    bits: word(14),
                    data: Vec::new(),
                });
            }
        }
        _ => {
            if id[2..] == *b"wb" {
                chunks.push((
                    std::str::from_utf8(&id[..2])
                        .ok()
                        .and_then(|digits| digits.parse::<usize>().ok()),
                    body.to_vec(),
                ));
            }
        }
    });
    let index = audio_stream.ok_or("AVI has no audio stream (is FCEUX sound enabled?)")?;
    let mut audio = audio.ok_or("AVI audio stream has no WAVEFORMATEX")?;
    for (stream, body) in chunks {
        if stream == Some(index) {
            audio.data.extend_from_slice(&body);
        }
    }
    Ok(audio)
}

fn fceux_exe() -> PathBuf {
    nsfplay::repo_root()
        .join("_local")
        .join("tools")
        .join("fceux")
        .join(FCEUX_VERSION)
        .join("app")
        .join("fceux64.exe")
}

fn capture_fceux(out: &Path, stem: &str, seconds: u32) -> Result<(), ProbeError> {
    let exe = fceux_exe();
    if !exe.exists() {
        return Err(format!(
            "{}: missing; run .\\crates\\nsf_system\\examples\\fceux\\get-fceux.ps1",
            exe.display()
        )
        .into());
    }
    let rom = out.join(format!("{stem}.nes"));
    if !rom.exists() {
        return Err(format!(
            "{}: missing; run cargo run --release -p nsf_system --example nsf_irq_rom_probe",
            rom.display()
        )
        .into());
    }
    let scratch = nsfplay::repo_root()
        .join("_local")
        .join("runtime-tests")
        .join("fceux-capture");
    fs::create_dir_all(&scratch)?;
    let avi = scratch.join(format!("{stem}.avi"));
    if avi.exists() {
        fs::remove_file(&avi)?;
    }
    // Two spare frames cover the AVI starting just after power-on.
    let frames = (f64::from(seconds) * NTSC_FPS).ceil() as u32 + 2;
    println!(
        "FCEUX {FCEUX_VERSION}: capturing {stem}.nes for {frames} frames. Press OK in the video-compression dialog (any codec); FCEUX closes itself after about {seconds} s."
    );
    let mut child = Command::new(&exe)
        .current_dir(exe.parent().ok_or("FCEUX path has no folder")?)
        .arg("-avi")
        .arg(&avi)
        .arg("-avicapture")
        .arg(frames.to_string())
        .arg(&rom)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|error| format!("{}: {error}", exe.display()))?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > FCEUX_TIMEOUT {
            child.kill()?;
            child.wait()?;
            return Err(format!("FCEUX did not finish {stem} within {FCEUX_TIMEOUT:?}").into());
        }
        thread::sleep(Duration::from_millis(250));
    };
    if !avi.exists() {
        return Err(format!(
            "FCEUX exited ({status}) without writing {}; the codec dialog may have been cancelled",
            avi.display()
        )
        .into());
    }
    let audio = read_avi_audio(&avi)?;
    if audio.format != 1 || audio.channels != 1 || audio.bits != 16 {
        return Err(format!(
            "FCEUX AVI audio is format {} / {} channels / {} bits, expected mono PCM16",
            audio.format, audio.channels, audio.bits
        )
        .into());
    }
    if audio.rate != nsfplay::SAMPLE_RATE {
        return Err(format!(
            "FCEUX sound rate is {} Hz; set Config > Sound > Rate to {} in {} and rerun",
            audio.rate,
            nsfplay::SAMPLE_RATE,
            exe.display()
        )
        .into());
    }
    let mut samples: Vec<i16> = audio
        .data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|sample| i16::from_le_bytes(*sample))
        .collect();
    let wanted = (seconds * nsfplay::SAMPLE_RATE) as usize;
    if samples.len() + nsfplay::SAMPLE_RATE as usize / 10 < wanted {
        return Err(format!(
            "FCEUX captured only {:.3} s of audio for {stem}",
            samples.len() as f64 / f64::from(nsfplay::SAMPLE_RATE)
        )
        .into());
    }
    samples.truncate(wanted);
    let wav = out.join(format!("{stem}-fceux.wav"));
    nsfplay::write_wav(&wav, &samples)?;
    fs::remove_file(&avi)?;
    report(
        &wav,
        &samples,
        &format!("FCEUX {FCEUX_VERSION} AVI audio track"),
    )
}

fn main() -> Result<(), ProbeError> {
    let options = parse_options()?;
    let out = nsfplay::repo_root()
        .join("_local")
        .join("runtime-tests")
        .join("nsf-host-listen");
    fs::create_dir_all(&out)?;
    if options.nsfplay {
        render_nsfplay(&out, options.seconds)?;
    }
    if options.fceux {
        for stem in &options.roms {
            capture_fceux(&out, stem, options.seconds)?;
        }
    }
    println!("PASS: saw-song listening references in {}", out.display());
    Ok(())
}
