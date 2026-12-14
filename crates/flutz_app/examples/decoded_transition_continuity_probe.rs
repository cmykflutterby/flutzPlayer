//! End-to-end continuity of a decoded→decoded gapless transition, paced like the device.
//!
//! Plays the tail of `--from` and the head of `--to` through the controller's output router
//! (no device opened), staging `--to` at the app's lead time. The session runs at the source
//! rate, so every rendered sample must equal a sequential decode of both files: any shifted,
//! repeated or missing stream-cache window shows up as a mismatch.

use std::{
    env, fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use flutz_app::{
    app::{DatStartupSummary, SoundFontCatalogEntry},
    app_format_registry, dat_startup_summary_for_data_dir,
    playback::{AudioBackend, PlaybackController},
};
use flutz_audio_sdl3::AudioDeviceFormat;
use flutz_formats::{DecodedAudioStreamSession, DecodedAudioStreamSource};

#[cfg(feature = "jemalloc-memory")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const BLOCK_FRAMES: usize = 1_024;
/// The app stages the next track this long before the current one ends.
const STAGE_LEAD_SECONDS: f64 = 3.0;
const DEFAULT_OUTPUT: &str =
    "_local/runtime-tests/gapless-transition/decoded-transition-continuity.txt";

struct Args {
    from: PathBuf,
    to: PathBuf,
    tail_seconds: f64,
    head_seconds: f64,
    data_dir: PathBuf,
    output: PathBuf,
}

fn parse_args() -> Result<Args, String> {
    let mut from = None;
    let mut to = None;
    let mut args = Args {
        from: PathBuf::new(),
        to: PathBuf::new(),
        tail_seconds: 6.0,
        head_seconds: 2.0,
        data_dir: PathBuf::from("drops/flutzplayer/data"),
        output: PathBuf::from(DEFAULT_OUTPUT),
    };
    let mut iter = env::args().skip(1);
    while let Some(flag) = iter.next() {
        let value = iter.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--from" => from = Some(PathBuf::from(value)),
            "--to" => to = Some(PathBuf::from(value)),
            "--tail-seconds" => args.tail_seconds = value.parse().map_err(|_| "bad --tail-seconds")?,
            "--head-seconds" => args.head_seconds = value.parse().map_err(|_| "bad --head-seconds")?,
            "--data-dir" => args.data_dir = PathBuf::from(value),
            "--output" => args.output = PathBuf::from(value),
            _ => return Err(format!("unknown argument {flag}")),
        }
    }
    args.from = from.ok_or("--from is required")?;
    args.to = to.ok_or("--to is required")?;
    Ok(args)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;
    let (from_rate, from_reference) = decode_stereo(&args.from)?;
    let (to_rate, to_reference) = decode_stereo(&args.to)?;
    if from_rate != to_rate {
        return Err("--from and --to must share a sample rate (the probe compares unresampled)".into());
    }
    let from_frames = from_reference.len() / 2;
    let tail_frames = ((args.tail_seconds * f64::from(from_rate)) as usize).min(from_frames);
    let head_frames = ((args.head_seconds * f64::from(to_rate)) as usize).min(to_reference.len() / 2);
    let mut expected = from_reference[(from_frames - tail_frames) * 2..].to_vec();
    expected.extend_from_slice(&to_reference[..head_frames * 2]);

    let mut playback = PlaybackController::new(
        args.data_dir.clone(),
        soundfont_catalog(&args.data_dir)?,
        AudioBackend::Sdl3,
        false,
        false,
    );
    playback.set_session_format(AudioDeviceFormat {
        sample_rate: from_rate,
        channels: 2,
    })?;
    // Unity gain and the default (flat) PEQ, so output samples equal the decoded samples.
    playback.set_session_output_gain(1.0)?;
    let (id, name) = decoded_id(&args.from)?;
    playback.load_decoded_audio_stream(
        args.from.clone(),
        id,
        name,
        DecodedAudioStreamSource::Path(args.from.clone()),
        None,
    )?;
    playback.seek_transport_tick((from_frames - tail_frames) as u64)?;
    if !playback.wait_for_decoded_stream_cache(Duration::from_secs(10)) {
        return Err("tail cache did not warm".into());
    }
    playback.start_offline()?;

    let stage_at_frame = tail_frames.saturating_sub((STAGE_LEAD_SECONDS * f64::from(from_rate)) as usize);
    let block_duration = Duration::from_secs_f64(BLOCK_FRAMES as f64 / f64::from(from_rate));
    let mut rendered = Vec::with_capacity(expected.len() + BLOCK_FRAMES * 2);
    let mut block = vec![0.0f32; BLOCK_FRAMES * 2];
    let mut staged = false;
    let mut adopted = false;
    let mut from_misses = 0;
    let clock_start = Instant::now();
    while rendered.len() < expected.len() {
        if !staged && rendered.len() / 2 >= stage_at_frame {
            let (id, name) = decoded_id(&args.to)?;
            playback.stage_decoded_audio_stream(
                args.to.clone(),
                id,
                name,
                DecodedAudioStreamSource::Path(args.to.clone()),
                None,
            )?;
            staged = true;
        }
        playback.render_output_offline(&mut block)?;
        rendered.extend_from_slice(&block);
        if !adopted && playback.pending_output_handoff().is_some() {
            from_misses = playback.decoded_stream_miss_frames().unwrap_or(0);
            playback
                .adopt_staged(&args.to)
                .ok_or("adopt after the handoff failed")?;
            adopted = true;
        }
        // Pace like the device so stream-cache refills race playback as they do live.
        let due = block_duration * (rendered.len() / 2 / BLOCK_FRAMES) as u32;
        if let Some(wait) = due.checked_sub(clock_start.elapsed()) {
            thread::sleep(wait);
        }
    }
    let to_misses = playback.decoded_stream_miss_frames().unwrap_or(0);
    rendered.truncate(expected.len());

    let mismatched: Vec<usize> = (0..expected.len() / 2)
        .filter(|frame| {
            rendered[frame * 2] != expected[frame * 2]
                || rendered[frame * 2 + 1] != expected[frame * 2 + 1]
        })
        .collect();
    let max_diff = rendered
        .iter()
        .zip(&expected)
        .map(|(left, right)| (left - right).abs())
        .fold(0.0f32, f32::max);
    let first = mismatched.first().map_or(-1, |frame| *frame as i64);
    for at in [0usize, tail_frames / 2, tail_frames.saturating_sub(4_096), tail_frames + 4_096] {
        if at + 512 > expected.len() / 2 {
            continue;
        }
        let window = &rendered[at * 2..(at + 256) * 2];
        let shift = (-8_192i64..=8_192).find(|shift| {
            let start = at as i64 + shift;
            start >= 0
                && expected
                    .get(start as usize * 2..(start as usize + 256) * 2)
                    .is_some_and(|candidate| {
                        candidate
                            .iter()
                            .zip(window)
                            .all(|(left, right)| (left - right).abs() <= 1.0e-6)
                    })
        });
        let (sum_rendered, sum_expected) = window
            .iter()
            .zip(&expected[at * 2..(at + 256) * 2])
            .fold((0.0f64, 0.0f64), |(a, b), (r, e)| (a + f64::from(r.abs()), b + f64::from(e.abs())));
        println!(
            "diag frame={at} shift={shift:?} level_ratio={:.4} rendered0={} expected0={}",
            sum_rendered / sum_expected.max(1.0e-12),
            window[0],
            expected[at * 2],
        );
    }
    let report = format!(
        "decoded_transition_continuity from=\"{}\" to=\"{}\" rate={from_rate} tail_frames={tail_frames} head_frames={head_frames} handoff={adopted} from_miss_frames={from_misses} to_miss_frames={to_misses} mismatched_frames={} first_mismatch_frame={first} boundary_frame={tail_frames} max_diff={max_diff:e} status={}",
        args.from.display(),
        args.to.display(),
        mismatched.len(),
        if adopted && mismatched.is_empty() && from_misses == 0 && to_misses == 0 {
            "ok"
        } else {
            "failed"
        },
    );
    println!("{report}");
    if let Some(parent) = args.output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.output, format!("{report}\n"))?;
    if !report.ends_with("status=ok") {
        return Err("transition audio does not match the sequential decode".into());
    }
    Ok(())
}

/// Sequential decode of a whole file as interleaved stereo (mono duplicated, extra channels
/// dropped, matching the player's stereo fold for the first two channels).
fn decode_stereo(path: &Path) -> Result<(u32, Vec<f32>), Box<dyn std::error::Error>> {
    let (id, _) = decoded_id(path)?;
    let mut session = DecodedAudioStreamSession::open_path(path, &id)?;
    let channels = session.metadata().channels.max(1);
    let rate = session.metadata().sample_rate;
    let mut stereo = Vec::new();
    let mut chunk = Vec::new();
    loop {
        let window = session.decode_next_frames(1 << 16, &mut chunk)?;
        for frame in chunk.chunks_exact(channels) {
            stereo.push(frame[0]);
            stereo.push(if channels == 1 { frame[0] } else { frame[1] });
        }
        if window.end_of_stream || window.frames_decoded == 0 {
            break;
        }
    }
    Ok((rate, stereo))
}

fn decoded_id(path: &Path) -> Result<(String, String), Box<dyn std::error::Error>> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or("input has no extension")?
        .to_ascii_lowercase();
    let registry = app_format_registry();
    let descriptor = registry
        .find_by_extension(&extension)
        .ok_or("input extension is not registered")?;
    Ok((descriptor.id.to_string(), descriptor.friendly_name.to_string()))
}

fn soundfont_catalog(
    data_dir: &Path,
) -> Result<Vec<SoundFontCatalogEntry>, Box<dyn std::error::Error>> {
    match dat_startup_summary_for_data_dir(data_dir)? {
        DatStartupSummary::Available { soundfonts, .. } => Ok(soundfonts),
        DatStartupSummary::Unavailable(error) => Err(error.into()),
    }
}
