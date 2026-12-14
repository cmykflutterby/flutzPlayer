//! Measures real output underruns while a release-mode `PlaybackController` runs without a UI.
//!
//! Usage: `audio_underrun_probe <nsf-path> [seconds] [sdl3|wasapi]`
//! No repaint/update loop is driven. The playback producer and hardware callback run normally;
//! diagnostics are read once after the timed interval.

use std::{
    env, fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use flutz_app::{
    app_format_registry,
    playback::{AudioBackend, AudioPlaybackStatus, PlaybackController},
};
use flutz_formats::ContentKind;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let path = PathBuf::from(
        args.next()
            .ok_or("usage: audio_underrun_probe <nsf-path> [seconds] [sdl3|wasapi]")?,
    );
    let seconds = args
        .next()
        .map(|value| value.parse())
        .transpose()?
        .unwrap_or(30u64);
    let backend = args
        .next()
        .map(|value| AudioBackend::parse(&value))
        .transpose()?
        .unwrap_or_default();
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .ok_or("fixture has no extension")?
        .to_ascii_lowercase();
    let descriptor = app_format_registry()
        .find_by_extension(&extension)
        .copied()
        .ok_or_else(|| format!("no format registered for .{extension}"))?;
    if descriptor.content_kind != ContentKind::Chiptune {
        return Err(format!("{} is not a chiptune format", path.display()).into());
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data_dir = root
        .join("_local")
        .join("runtime-tests")
        .join("underrun")
        .join("data");
    fs::create_dir_all(&data_dir)?;
    let mut playback = PlaybackController::new(data_dir, Vec::new(), backend, false, false);
    let summary = playback.load_chiptune(
        path.clone(),
        descriptor.id,
        descriptor.friendly_name,
        fs::read(&path)?,
    )?;
    match playback.play()? {
        AudioPlaybackStatus::Audible => {}
        status => return Err(format!("could not start audio: {status:?}").into()),
    }

    println!(
        "started backend={} file={} duration={}s summary={summary}",
        backend_name(backend),
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("?"),
        seconds
    );
    let started = Instant::now();
    thread::sleep(Duration::from_secs(seconds));
    let elapsed = started.elapsed();
    let metrics = playback.debug_metrics();
    let diagnostics = metrics
        .audio_diagnostics
        .ok_or("audio stream diagnostics unavailable")?;
    let stats = diagnostics.stats;
    let deficit = stats
        .frames_requested
        .saturating_sub(stats.frames_delivered);
    let underrun_percent = if stats.frames_requested == 0 {
        0.0
    } else {
        deficit as f64 * 100.0 / stats.frames_requested as f64
    };
    println!(
        "result elapsed_s={:.3} transport_s={:.3} backend={} device={} sample_rate={} ring_frames={}/{} underruns={} missing_frames={} missing_percent={:.4} requested_frames={} delivered_frames={} producer_frames={} state={:?}",
        elapsed.as_secs_f64(),
        metrics.transport_seconds,
        metrics.audio_backend,
        diagnostics.opened_device_name.as_deref().unwrap_or("default"),
        metrics.audio_config.sample_rate,
        diagnostics.ring_available_frames,
        diagnostics.ring_capacity_frames,
        stats.underrun_count,
        deficit,
        underrun_percent,
        stats.frames_requested,
        stats.frames_delivered,
        stats.producer_rendered_frames,
        diagnostics.state
    );
    Ok(())
}

fn backend_name(backend: AudioBackend) -> &'static str {
    match backend {
        AudioBackend::Sdl3 => "sdl3",
        #[cfg(windows)]
        AudioBackend::Wasapi => "wasapi",
    }
}
