//! Seek accuracy of `DecodedAudioStreamSession`: after `seek_frame(n)` the next decoded frame
//! must be source frame `n`, exactly as a sequential decode from the start produces it.
//!
//! Pass rule: the reported frame is the target and the first `ALIGN_FRAMES` frames match the
//! sequential decode bit-for-bit. Later frames are reported (`max_diff`) but not required to
//! match: AAC noise substitution draws from a random generator whose state depends on decode
//! history, so a seeked AAC decode can differ slightly from a sequential one further on.

use std::{env, path::PathBuf};

use flutz_formats::DecodedAudioStreamSession;

/// Frames compared after each seek.
const COMPARE_FRAMES: usize = 8_192;
/// Frames right after a seek that must match the sequential decode exactly.
const ALIGN_FRAMES: usize = 256;
const MAX_SAMPLE_DIFF: f32 = 0.0;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut inputs = Vec::new();
    let mut iter = env::args().skip(1);
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--input" => inputs.push(PathBuf::from(iter.next().ok_or("--input needs a path")?)),
            _ => return Err(format!("unknown argument {flag}").into()),
        }
    }
    if inputs.is_empty() {
        inputs.push(PathBuf::from("encoded-audio/mp3-44100-stereo.mp3"));
    }
    let mut failures = 0;
    for input in &inputs {
        failures += check_input(input)?;
    }
    if failures > 0 {
        return Err(format!("{failures} seek(s) were not sample-exact").into());
    }
    println!("stream_seek_accuracy_probe status=ok");
    Ok(())
}

fn check_input(input: &PathBuf) -> Result<usize, Box<dyn std::error::Error>> {
    let format_id = input
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("audio")
        .to_ascii_lowercase();
    let mut reference_session = DecodedAudioStreamSession::open_path(input, &format_id)?;
    let channels = reference_session.metadata().channels.max(1);
    let mut reference = Vec::new();
    let mut chunk = Vec::new();
    loop {
        let window = reference_session.decode_next_frames(1 << 16, &mut chunk)?;
        reference.extend_from_slice(&chunk);
        if window.end_of_stream || window.frames_decoded == 0 {
            break;
        }
    }
    let total_frames = (reference.len() / channels) as u64;
    // Unaligned targets spread over the file, plus the last half second (the refill region).
    let mut targets: Vec<u64> = (1..8).map(|part| total_frames * part / 8 + 1_237).collect();
    targets.push(total_frames.saturating_sub(22_050) + 17);
    let mut session = DecodedAudioStreamSession::open_path(input, &format_id)?;
    let mut failures = 0;
    for target in targets {
        let reported = session.seek_frame(target)?;
        session.decode_next_frames(COMPARE_FRAMES, &mut chunk)?;
        let start = target as usize * channels;
        let expected = &reference[start..(start + chunk.len()).min(reference.len())];
        let compared = expected.len().min(chunk.len());
        let max_diff = chunk[..compared]
            .iter()
            .zip(&expected[..compared])
            .map(|(left, right)| (left - right).abs())
            .fold(0.0f32, f32::max);
        let first_diff_frame = chunk[..compared]
            .iter()
            .zip(&expected[..compared])
            .position(|(left, right)| (left - right).abs() > MAX_SAMPLE_DIFF)
            .map_or(-1, |index| (index / channels) as i64);
        let exact = reported == target
            && compared >= ALIGN_FRAMES * channels
            && chunk[..ALIGN_FRAMES * channels] == expected[..ALIGN_FRAMES * channels];
        let shift = if exact {
            0
        } else {
            find_shift(&reference, &chunk[..compared], target, channels)
        };
        println!(
            "input={} target={target} reported={reported} frames={} max_diff={max_diff:e} first_diff_frame={first_diff_frame} aligned={exact} shift_frames={shift}",
            input.display(),
            compared / channels,
        );
        if !exact {
            failures += 1;
        }
    }
    Ok(failures)
}

/// Where (relative to `target`) the decoded chunk actually starts in the reference, in frames;
/// searches one FLAC/MP3/AAC packet either way.
fn find_shift(reference: &[f32], decoded: &[f32], target: u64, channels: usize) -> i64 {
    let probe = &decoded[..decoded.len().min(256 * channels)];
    for shift in -16_384i64..=16_384 {
        let frame = target as i64 + shift;
        if frame < 0 {
            continue;
        }
        let start = frame as usize * channels;
        if reference.get(start..start + probe.len()) == Some(probe) {
            return shift;
        }
    }
    i64::MIN
}
