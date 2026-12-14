use std::{
    env, fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use flutz_app::{
    memory_runtime,
    playback::{AudioBackend, PlaybackController},
};
use flutz_formats::DecodedAudioStreamSource;
use flutz_synth::{PlaybackLoopMode, PlaybackLoopSettings};

#[cfg(feature = "jemalloc-memory")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const DEFAULT_INPUT: &str = "encoded-audio/memory-test.m4a";
const DEFAULT_OUTPUT: &str = "_local/runtime-tests/phase65-decoded-stream-playback-probe.txt";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = ProbeArgs::parse()?;
    memory_runtime::initialize_from_env(args.debug_memory);
    if let Some(seconds) = args.soak_audio_seconds {
        return soak(&args, seconds);
    }
    if let Some(seconds) = args.app_soak_seconds {
        return app_soak(&args, seconds);
    }
    if args.gapless_loop_check {
        return gapless_loop_check(&args);
    }
    let initial_memory = memory_runtime::snapshot();
    let registry = flutz_app::app_format_registry();
    let extension = args
        .input
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or("probe input has no extension")?;
    let descriptor = registry
        .find_by_extension(extension)
        .ok_or("probe input extension is not registered")?;

    let mut playback = PlaybackController::new(
        PathBuf::from("drops/flutzplayer/data"),
        Vec::new(),
        AudioBackend::Sdl3,
        false,
        false,
    );
    let load_started = Instant::now();
    let load_message = playback.load_decoded_audio_stream(
        args.input.clone(),
        descriptor.id,
        descriptor.friendly_name,
        DecodedAudioStreamSource::Path(args.input.clone()),
        None,
    )?;
    let load_ms = load_started.elapsed().as_secs_f64() * 1000.0;
    let metadata = playback
        .decoded_transport_metadata()
        .ok_or("decoded transport metadata was not installed")?;
    if metadata.frame_length == 0 {
        return Err("decoded stream metadata did not provide a frame length".into());
    }
    if !playback.wait_for_decoded_stream_cache(Duration::from_secs(10)) {
        return Err("decoded stream cache did not warm within 10s".into());
    }
    let load_cache = playback
        .decoded_stream_cache_debug()
        .ok_or("decoded stream cache diagnostics unavailable after load")?;
    require_streaming_cache(&load_cache, metadata.frame_length)?;

    playback.play()?;
    let first = playback.decoded_render_probe(args.frames)?;

    playback.seek_transport_fraction(0.5)?;
    if !playback.wait_for_decoded_stream_cache(Duration::from_secs(10)) {
        return Err("midpoint seek cache did not warm within 10s".into());
    }
    let midpoint_cache = playback
        .decoded_stream_cache_debug()
        .ok_or("decoded stream cache diagnostics unavailable after midpoint seek")?;
    require_streaming_cache(&midpoint_cache, metadata.frame_length)?;
    let midpoint = playback.decoded_render_probe(args.frames)?;

    let loop_start = metadata.frame_length / 3;
    let loop_end = loop_start.saturating_add((metadata.sample_rate as u64).max(args.frames as u64));
    playback.set_loop_settings(PlaybackLoopSettings {
        enabled: true,
        mode: PlaybackLoopMode::Counted,
        start_tick: loop_start,
        end_tick: loop_end.min(metadata.frame_length),
        loop_count: 2,
    })?;
    playback.seek_transport_tick(loop_end.saturating_sub((args.frames / 2) as u64))?;
    if !playback.wait_for_decoded_stream_cache(Duration::from_secs(10)) {
        return Err("loop-window seek cache did not warm within 10s".into());
    }
    let looped = playback.decoded_render_probe(args.frames)?;
    let visualizer = playback.visualizer_frame();
    let final_memory = memory_runtime::snapshot_after_pressure_remediation(false);
    let loaded_working_set_delta = final_memory
        .os
        .working_set_bytes
        .saturating_sub(initial_memory.os.working_set_bytes);

    if !args.allow_silent && first.peak == 0.0 && midpoint.peak == 0.0 && looped.peak == 0.0 {
        return Err("all decoded stream renders were silent".into());
    }
    if midpoint.scratch_growth_bytes > args.max_scratch_growth_bytes
        || looped.scratch_growth_bytes > args.max_scratch_growth_bytes
    {
        return Err("decoded stream render scratch grew after warmup".into());
    }
    if load_cache.full_sample_capacity != 0
        || midpoint_cache.full_sample_capacity != 0
        || load_cache.cache_capacity_frames as u64 >= metadata.frame_length
    {
        return Err("decoded stream cache is not bounded relative to source length".into());
    }

    let mut lines = Vec::new();
    lines.push("decoded_stream_playback_probe: ok".to_owned());
    lines.push(format!("input={}", args.input.display()));
    lines.push(format!(
        "load_message={}",
        load_message.replace('\n', " | ")
    ));
    lines.push(format!("load_ms={load_ms:.3}"));
    lines.push(format!(
        "metadata format={} sample_rate={} channels={} frame_length={} duration_seconds={:.6}",
        metadata.format_id,
        metadata.sample_rate,
        metadata.channels,
        metadata.frame_length,
        metadata.duration_seconds,
    ));
    lines.push(format!(
        "cache.load streaming={} start={} frames={} capacity_frames={} source_channels={} sample_capacity={} full_sample_capacity={} request_generation={} filled_generation={}",
        load_cache.streaming,
        load_cache.cache_start_frame,
        load_cache.cache_frames,
        load_cache.cache_capacity_frames,
        load_cache.source_channels,
        load_cache.cached_sample_capacity,
        load_cache.full_sample_capacity,
        load_cache.request_generation,
        load_cache.filled_generation,
    ));
    lines.push(format!(
        "cache.midpoint start={} frames={} capacity_frames={} last_error={}",
        midpoint_cache.cache_start_frame,
        midpoint_cache.cache_frames,
        midpoint_cache.cache_capacity_frames,
        midpoint_cache.last_error.as_deref().unwrap_or("none"),
    ));
    lines.push(format_render("render.first", &first));
    lines.push(format_render("render.midpoint", &midpoint));
    lines.push(format_render("render.loop", &looped));
    lines.push(format!(
        "visualizer sequence={} aggregate_peak={:.6} aggregate_rms={:.6}",
        visualizer.sequence, visualizer.aggregate_peak, visualizer.aggregate_rms,
    ));
    lines.push(format!(
        "memory allocator={} loaded_working_set_delta={} initial_working_set={} final_working_set={}",
        final_memory.allocator,
        loaded_working_set_delta,
        initial_memory.os.working_set_bytes,
        final_memory.os.working_set_bytes,
    ));
    lines.push("full_decode=false".to_owned());
    lines.push("status=ok".to_owned());

    if let Some(parent) = args.output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.output, lines.join("\n"))?;
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// Measurement only: plays the whole track on an infinite loop, faster than real time, and
/// samples allocator and OS memory once per audio minute to show which arena grows. It outruns the
/// decoder, so its stream-miss count is not a gap measure; use `--gapless-loop-check` for that.
fn soak(args: &ProbeArgs, audio_seconds: u64) -> Result<(), Box<dyn std::error::Error>> {
    let registry = flutz_app::app_format_registry();
    let extension = args
        .input
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or("probe input has no extension")?;
    let descriptor = registry
        .find_by_extension(extension)
        .ok_or("probe input extension is not registered")?;
    let mut playback = PlaybackController::new(
        PathBuf::from("drops/flutzplayer/data"),
        Vec::new(),
        AudioBackend::Sdl3,
        false,
        false,
    );
    playback.load_decoded_audio_stream(
        args.input.clone(),
        descriptor.id,
        descriptor.friendly_name,
        DecodedAudioStreamSource::Path(args.input.clone()),
        None,
    )?;
    let metadata = playback
        .decoded_transport_metadata()
        .ok_or("decoded transport metadata was not installed")?;
    playback.set_loop_settings(PlaybackLoopSettings {
        enabled: true,
        mode: PlaybackLoopMode::Infinite,
        start_tick: 0,
        end_tick: metadata.frame_length,
        loop_count: 0,
    })?;
    playback.play()?;

    let rate = u64::from(metadata.sample_rate.max(1));
    let total_frames = audio_seconds.saturating_mul(rate);
    let sample_every = 60 * rate;
    let mut lines = vec![format!(
        "soak input={} duration_seconds={:.1} audio_seconds={audio_seconds} block_frames={}",
        args.input.display(),
        metadata.duration_seconds,
        args.frames
    )];
    let mut rendered = 0u64;
    let mut next_sample = 0u64;
    let mut silent_blocks = 0u64;
    let mut stream_miss_frames = 0u64;
    let started = Instant::now();
    while rendered <= total_frames {
        if rendered >= next_sample {
            lines.push(soak_sample(rendered / rate));
            println!("{}", lines.last().unwrap());
            next_sample += sample_every;
        }
        playback.wait_for_decoded_stream_cache(Duration::from_secs(5));
        let report = playback.decoded_render_probe(args.frames)?;
        stream_miss_frames += report.stream_miss_frames;
        if report.peak == 0.0 {
            silent_blocks += 1;
        }
        rendered += args.frames as u64;
    }
    lines.push(format!(
        "soak silent_blocks={silent_blocks} stream_miss_frames={stream_miss_frames} wall_seconds={:.1}",
        started.elapsed().as_secs_f64()
    ));
    println!("{}", lines.last().unwrap());
    if let Some(parent) = args.output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.output, lines.join("\n"))?;
    Ok(())
}

/// Measurement only: plays the file through the full app (UI frames, real audio device) in real
/// time and samples memory every 15 wall seconds, covering paths the offline soak bypasses.
fn app_soak(args: &ProbeArgs, wall_seconds: u64) -> Result<(), Box<dyn std::error::Error>> {
    use egui_kittest::Harness;
    use flutz_app::app::{AppStartupConfig, DatStartupSummary, FlutzDesktopApp};
    use flutz_media_controls::NoopMediaControlsBackend;

    let _main_domain = memory_runtime::bind_current_thread(memory_runtime::MemoryDomain::App);
    let data_dir = PathBuf::from("_local/runtime-tests/decoded-soak/app-data");
    fs::create_dir_all(&data_dir)?;
    let input = fs::canonicalize(&args.input)?;
    let mut harness = Harness::builder().build_eframe(|cc| {
        FlutzDesktopApp::new_with_context(
            &cc.egui_ctx,
            AppStartupConfig {
                data_dir,
                dat_summary: DatStartupSummary::Unavailable("probe runs without DAT files".into()),
                audio_backend: Default::default(),
                debug_memory: args.debug_memory,
                debug_latency: false,
                debug_analyzer: false,
                debug_render_errors: false,
                launch_open_path: None,
            },
            Box::new(NoopMediaControlsBackend::default()),
        )
    });
    harness.state_mut().open_project_path(input.clone());
    let load_deadline = Instant::now() + Duration::from_secs(30);
    while harness.state().has_pending_content_jobs() && Instant::now() < load_deadline {
        harness.step();
        std::thread::sleep(Duration::from_millis(16));
    }
    if args.app_loop {
        harness.state_mut().set_loop_enabled(true);
    }
    if !args.app_idle {
        harness.state_mut().play();
    }

    let mut lines = vec![format!(
        "app_soak input={} wall_seconds={wall_seconds} loop={}",
        input.display(),
        args.app_loop
    )];
    let started = Instant::now();
    let mut next_sample = Duration::ZERO;
    while started.elapsed() <= Duration::from_secs(wall_seconds) {
        if started.elapsed() >= next_sample {
            let mut line = soak_sample(started.elapsed().as_secs());
            line.push_str(&format!(" tick={}", harness.state().transport_tick()));
            println!("{line}");
            lines.push(line);
            next_sample += Duration::from_secs(15);
        }
        harness.step();
        std::thread::sleep(Duration::from_millis(16));
    }
    if let Some(parent) = args.output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.output, lines.join("\n"))?;
    Ok(())
}

/// Gapless loop wrap: a 3 s loop region (longer than the pinned loop start) rendered at real-time
/// pace through several wraps must never play a frame the stream cache was not ready for.
fn gapless_loop_check(args: &ProbeArgs) -> Result<(), Box<dyn std::error::Error>> {
    let registry = flutz_app::app_format_registry();
    let extension = args
        .input
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or("probe input has no extension")?;
    let descriptor = registry
        .find_by_extension(extension)
        .ok_or("probe input extension is not registered")?;
    let mut playback = PlaybackController::new(
        PathBuf::from("drops/flutzplayer/data"),
        Vec::new(),
        AudioBackend::Sdl3,
        false,
        false,
    );
    playback.load_decoded_audio_stream(
        args.input.clone(),
        descriptor.id,
        descriptor.friendly_name,
        DecodedAudioStreamSource::Path(args.input.clone()),
        None,
    )?;
    let metadata = playback
        .decoded_transport_metadata()
        .ok_or("decoded transport metadata was not installed")?;
    let rate = u64::from(metadata.sample_rate.max(1));
    let loop_start = metadata.frame_length / 3;
    let loop_end = (loop_start + 3 * rate).min(metadata.frame_length);
    if loop_end - loop_start <= 2 * rate {
        return Err("probe input is too short for a 3 s loop region past its first third".into());
    }
    playback.set_loop_settings(PlaybackLoopSettings {
        enabled: true,
        mode: PlaybackLoopMode::Infinite,
        start_tick: loop_start,
        end_tick: loop_end,
        loop_count: 0,
    })?;
    playback.seek_transport_tick(loop_end - rate / 2)?;
    if !playback.wait_for_decoded_stream_cache(Duration::from_secs(10)) {
        return Err("pre-wrap cache did not warm within 10s".into());
    }
    let pin_deadline = Instant::now() + Duration::from_secs(10);
    let pinned = loop {
        let cache = playback
            .decoded_stream_cache_debug()
            .ok_or("decoded stream cache diagnostics unavailable")?;
        if cache.pinned_frames > 0 || Instant::now() >= pin_deadline {
            break cache;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if pinned.pinned_start_frame != loop_start || pinned.pinned_frames == 0 {
        return Err(format!(
            "loop start was not pinned: start={} frames={}",
            pinned.pinned_start_frame, pinned.pinned_frames
        )
        .into());
    }

    let wraps = 3u64;
    let (rendered, misses) =
        paced_loop_render(&mut playback, loop_end - rate / 2, loop_end - loop_start, wraps, rate, args.frames)?;
    let mut line = format!(
        "gapless_loop_check input={} loop={}..{} pinned_frames={} wraps={wraps} rendered_frames={rendered} stream_miss_frames={misses}",
        args.input.display(),
        loop_start,
        loop_end,
        pinned.pinned_frames,
    );
    let mut total_misses = misses;
    if metadata.frame_length <= 30 * rate {
        playback.set_loop_settings(PlaybackLoopSettings {
            enabled: true,
            mode: PlaybackLoopMode::Infinite,
            start_tick: 0,
            end_tick: metadata.frame_length,
            loop_count: 0,
        })?;
        std::thread::sleep(Duration::from_millis(200));
        let (rendered, misses) = paced_loop_render(
            &mut playback,
            metadata.frame_length - rate / 2,
            metadata.frame_length,
            2,
            rate,
            args.frames,
        )?;
        total_misses += misses;
        line.push_str(&format!(
            " whole_track_wraps=2 whole_track_rendered_frames={rendered} whole_track_stream_miss_frames={misses}"
        ));
    }
    line.push_str(if total_misses == 0 { " status=ok" } else { " status=fail" });
    println!("{line}");
    if let Some(parent) = args.output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.output, &line)?;
    if total_misses > 0 {
        return Err(format!("{total_misses} frames played as silence across loop wraps").into());
    }
    Ok(())
}

/// Seeks to `from`, then renders at real-time pace through `wraps` loop lengths; returns
/// (rendered frames, frames that played as silence because the stream was not ready).
fn paced_loop_render(
    playback: &mut PlaybackController,
    from: u64,
    loop_length: u64,
    wraps: u64,
    rate: u64,
    block_frames: usize,
) -> Result<(u64, u64), Box<dyn std::error::Error>> {
    playback.seek_transport_tick(from)?;
    if !playback.wait_for_decoded_stream_cache(Duration::from_secs(10)) {
        return Err("pre-wrap cache did not warm within 10s".into());
    }
    let total_frames = rate / 2 + wraps * loop_length;
    let block = block_frames as u64;
    let block_time = Duration::from_secs_f64(block as f64 / rate as f64);
    let started = Instant::now();
    let mut rendered = 0u64;
    let mut misses = 0u64;
    playback.play()?;
    while rendered < total_frames {
        misses += playback.decoded_render_probe(block_frames)?.stream_miss_frames;
        rendered += block;
        let due = block_time * (rendered / block) as u32;
        if let Some(wait) = due.checked_sub(started.elapsed()) {
            std::thread::sleep(wait);
        }
    }
    Ok((rendered, misses))
}

fn soak_sample(audio_second: u64) -> String {
    let snapshot = memory_runtime::snapshot();
    let arenas = memory_runtime::domain_page_bytes();
    let managed_active: usize = arenas.iter().map(|(_, active, _)| active).sum();
    let mut line = format!(
        "t={audio_second}s ws={} jemalloc_active={} jemalloc_resident={} managed_active={} unmanaged_active={}",
        snapshot.os.working_set_bytes,
        snapshot.totals.active_bytes,
        snapshot.totals.resident_bytes,
        managed_active,
        snapshot.totals.active_bytes.saturating_sub(managed_active),
    );
    for (name, active, dirty) in arenas {
        if active > 0 || dirty > 0 {
            line.push_str(&format!(" {name}={active}/{dirty}"));
        }
    }
    line
}

fn require_streaming_cache(
    cache: &flutz_app::playback::DecodedStreamCacheDebug,
    frame_length: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    if !cache.streaming {
        return Err("decoded playback did not use streaming mode".into());
    }
    if cache.full_sample_capacity != 0 || cache.full_sample_len != 0 {
        return Err("decoded streaming playback retained a full decoded sample buffer".into());
    }
    if cache.cache_frames == 0 {
        return Err("decoded stream cache is empty".into());
    }
    if cache.cache_capacity_frames as u64 >= frame_length {
        return Err("decoded stream cache capacity covers the full source".into());
    }
    if let Some(error) = &cache.last_error {
        return Err(format!("decoded stream worker reported error: {error}").into());
    }
    Ok(())
}

fn format_render(label: &str, report: &flutz_app::playback::DecodedRenderProbeReport) -> String {
    format!(
        "{label} frames={} samples={} peak={:.6} rms={:.6} peq_generation={} scratch_growth_bytes={}",
        report.frames,
        report.samples,
        report.peak,
        report.rms,
        report.peq_generation,
        report.scratch_growth_bytes,
    )
}

struct ProbeArgs {
    input: PathBuf,
    output: PathBuf,
    frames: usize,
    max_scratch_growth_bytes: usize,
    debug_memory: bool,
    allow_silent: bool,
    soak_audio_seconds: Option<u64>,
    app_soak_seconds: Option<u64>,
    app_loop: bool,
    app_idle: bool,
    gapless_loop_check: bool,
}

impl ProbeArgs {
    fn parse() -> Result<Self, Box<dyn std::error::Error>> {
        let mut input = PathBuf::from(DEFAULT_INPUT);
        let mut output = PathBuf::from(DEFAULT_OUTPUT);
        let mut frames = 4096usize;
        let mut max_scratch_growth_bytes = 0usize;
        let mut debug_memory = false;
        let mut allow_silent = false;
        let mut soak_audio_seconds = None;
        let mut app_soak_seconds = None;
        let mut app_loop = false;
        let mut app_idle = false;
        let mut gapless_loop_check = false;
        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--input" => input = PathBuf::from(next_arg(&mut args, "--input")?),
                "--output" => output = PathBuf::from(next_arg(&mut args, "--output")?),
                "--frames" => {
                    frames = next_arg(&mut args, "--frames")?
                        .parse()
                        .map_err(|_| "--frames requires a positive integer")?;
                }
                "--max-scratch-growth-bytes" => {
                    max_scratch_growth_bytes = next_arg(&mut args, "--max-scratch-growth-bytes")?
                        .parse()
                        .map_err(|_| {
                            "--max-scratch-growth-bytes requires a non-negative integer"
                        })?;
                }
                "--debug-memory" => debug_memory = true,
                "--allow-silent" => allow_silent = true,
                "--soak-audio-seconds" => {
                    soak_audio_seconds = Some(
                        next_arg(&mut args, "--soak-audio-seconds")?
                            .parse()
                            .map_err(|_| "--soak-audio-seconds requires a positive integer")?,
                    );
                }
                "--app-soak-seconds" => {
                    app_soak_seconds = Some(
                        next_arg(&mut args, "--app-soak-seconds")?
                            .parse()
                            .map_err(|_| "--app-soak-seconds requires a positive integer")?,
                    );
                }
                "--app-loop" => app_loop = true,
                "--app-idle" => app_idle = true,
                "--gapless-loop-check" => gapless_loop_check = true,
                "--help" | "-h" => {
                    println!(
                        "usage: decoded_stream_playback_probe [--input PATH] [--output PATH] [--frames N] [--max-scratch-growth-bytes N] [--debug-memory] [--allow-silent] [--soak-audio-seconds N] [--app-soak-seconds N] [--app-loop] [--app-idle] [--gapless-loop-check]"
                    );
                    std::process::exit(0);
                }
                other => return Err(format!("unknown argument: {other}").into()),
            }
        }
        if frames == 0 {
            return Err("--frames must be positive".into());
        }
        Ok(Self {
            input,
            output,
            frames,
            max_scratch_growth_bytes,
            debug_memory,
            allow_silent,
            soak_audio_seconds,
            app_soak_seconds,
            app_loop,
            app_idle,
            gapless_loop_check,
        })
    }
}

fn next_arg(
    args: &mut impl Iterator<Item = String>,
    flag: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    args.next()
        .ok_or_else(|| format!("{flag} requires a value").into())
}
