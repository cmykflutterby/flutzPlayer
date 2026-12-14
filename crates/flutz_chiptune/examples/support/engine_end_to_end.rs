use std::{
    fs::File,
    io::{BufWriter, Write},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

use super::{
    bytes, check, fs, name, nsf_format, Arc, ChiptuneEngine, EngineOptions, Error, Path, PathBuf,
    RenderMode, TransportState, RATE,
};

const FRAMES_PER_BLOCK: usize = 4096;
const LISTEN_SECONDS: u32 = 15;
const MODES: [RenderMode; 2] = [RenderMode::Authentic, RenderMode::Enhanced];

pub fn verify(examples: &[PathBuf]) -> Result<(), Error> {
    let mut jobs = Vec::new();
    for path in examples {
        let source = bytes(path)?;
        let file = nsf_format::parse(&source)?;
        for song in 0..file.header().songs {
            jobs.push((path, Arc::clone(&source), song));
        }
    }

    let workers = thread::available_parallelism()?;
    let workers = (workers.get() / 2).clamp(1, 12).min(jobs.len());
    println!(
        "11.6 end-to-end: {} subsongs in both modes ({workers} workers)",
        jobs.len()
    );
    let next = AtomicUsize::new(0);
    let finished = AtomicUsize::new(0);
    let results = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut frames = 0;
                    while let Some((path, source, song)) =
                        jobs.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        match verify_subsong(Arc::clone(source), *song) {
                            Ok(pair_frames) => frames += pair_frames,
                            Err(error) => {
                                next.store(jobs.len(), Ordering::Relaxed);
                                return Err(format!(
                                    "{} subsong {}: {error}",
                                    name(path),
                                    song + 1
                                ));
                            }
                        }
                        let done = finished.fetch_add(1, Ordering::Relaxed) + 1;
                        if done.is_multiple_of(16) {
                            println!("11.6 end-to-end: {done}/{} subsongs complete", jobs.len());
                        }
                    }
                    Ok(frames)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join())
            .collect::<Vec<_>>()
    });
    let mut frames = 0;
    for result in results {
        frames += result.map_err(|_| "end-to-end playback worker panicked")??;
    }
    check(
        finished.load(Ordering::Relaxed) == jobs.len(),
        "end-to-end playback did not reach every subsong",
    )?;
    println!(
        "11.6 end-to-end: {} subsongs, {} complete renders, {frames} stereo frames; no budget exhaustion, panics or audio event overflow",
        jobs.len(),
        jobs.len() * MODES.len()
    );
    Ok(())
}

fn verify_subsong(source: Arc<[u8]>, song: u8) -> Result<u64, Error> {
    let mut engine = ChiptuneEngine::open(
        source,
        EngineOptions {
            mode: MODES[0],
            ..EngineOptions::new(RATE)
        },
    )?;
    if engine.current_subsong() != song {
        engine.select_subsong(song)?;
    }
    engine.wait_for_analysis()?;
    let length = engine.resolved_length_frames();
    let origin = engine.audio_origin_play_tick();
    let mut output = [0.0; FRAMES_PER_BLOCK * 2];
    engine.play();

    for mode in MODES {
        if engine.options().mode != mode {
            // Reuse the resolved length and replay from the same hardware origin.
            engine.seek_to_play_tick(origin);
            engine.wait_for_seek()?;
            engine.set_render_mode(mode)?;
            check(
                engine.position_frames() == 0,
                "could not rewind to audio origin",
            )?;
        }
        let mut frames = 0;
        while frames < length {
            let count = (length - frames).min(FRAMES_PER_BLOCK as u64) as usize;
            let block = &mut output[..count * 2];
            let report = engine
                .render_interleaved(block)
                .map_err(|error| format!("{mode:?} at frame {frames}/{length}: {error}"))?;
            if report.frames_played != count
                || report.subsongs_started != 0
                || report.end_of_file
                || report.budget_exhaustions != 0
                || !block.iter().all(|sample| sample.is_finite())
            {
                return Err(format!("{mode:?} at frame {frames}/{length}: {report:?}").into());
            }
            frames += count as u64;
        }
        check(
            engine.position_frames() == length,
            format!("{mode:?} did not reach the resolved duration of {length} frames"),
        )?;
    }

    let report = engine.render_interleaved(&mut output[..2])?;
    let next = engine.order().next(song);
    check(
        report.subsong_started == next
            && report.subsongs_started == u32::from(next.is_some())
            && report.end_of_file == next.is_none()
            && report.frames_played == usize::from(next.is_some())
            && report.budget_exhaustions == 0
            && engine.current_subsong() == next.unwrap_or_else(|| engine.order().first())
            && engine.state()
                == if next.is_some() {
                    TransportState::Playing
                } else {
                    TransportState::Stopped
                },
        format!("wrong transition after {length} frames: {report:?}"),
    )?;
    Ok(length * MODES.len() as u64)
}

pub fn listen(examples: &[PathBuf]) -> Result<(), Error> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("_local")
        .join("runtime-tests")
        .join("phase-11-listen");
    fs::create_dir_all(&dir)?;
    let dir = dir.canonicalize()?;
    for path in examples {
        let source = bytes(path)?;
        let title = name(path)
            .split(['[', '('])
            .next()
            .ok_or("missing title")?
            .trim();
        for mode in MODES {
            let mut engine = ChiptuneEngine::open(
                Arc::clone(&source),
                EngineOptions {
                    mode,
                    ..EngineOptions::new(RATE)
                },
            )?;
            let song = engine.current_subsong() + 1;
            engine.play();
            let mut audio = vec![0.0; (RATE * LISTEN_SECONDS * 2) as usize];
            for block in audio.chunks_mut(FRAMES_PER_BLOCK * 2) {
                let report = engine.render_interleaved(block)?;
                check(
                    report.frames_played * 2 == block.len()
                        && report.subsongs_started == 0
                        && report.budget_exhaustions == 0
                        && block.iter().all(|sample| sample.is_finite()),
                    format!("{title} subsong {song} {mode:?} listening render: {report:?}"),
                )?;
            }
            let out = dir.join(format!("{title} - {song:03} - {mode:?}.wav"));
            let peak = audio
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
            write_wav(&out, &audio)?;
            println!("{title} subsong {song} {mode:?}: {LISTEN_SECONDS} s, peak {peak:.4}");
        }
    }
    println!("Listening WAVs: {}", dir.display());
    Ok(())
}

fn write_wav(path: &Path, samples: &[f32]) -> Result<(), Error> {
    let data_len = u32::try_from(samples.len() * 2)?;
    let mut out = BufWriter::new(File::create(path)?);
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + data_len).to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    out.write_all(&16_u32.to_le_bytes())?;
    for value in [1_u16, 2] {
        out.write_all(&value.to_le_bytes())?;
    }
    out.write_all(&RATE.to_le_bytes())?;
    out.write_all(&(RATE * 4).to_le_bytes())?;
    for value in [4_u16, 16] {
        out.write_all(&value.to_le_bytes())?;
    }
    out.write_all(b"data")?;
    out.write_all(&data_len.to_le_bytes())?;
    for &sample in samples {
        let pcm = (sample * 32768.0).round() as i16;
        out.write_all(&pcm.to_le_bytes())?;
    }
    out.flush()?;
    Ok(())
}
