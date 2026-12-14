//! Phase 11 playback-engine probe. Headless; uses only public APIs.
//! `cargo run --release -p flutz_chiptune --example engine_probe -- --step <11.1|11.2|11.3a|11.3b|11.3c|11.4|11.5|11.6|12.2|12.3|all|listen>`
//! `12.2` checks the per-channel mixer meters the app's chiptune mixer panel shows.
//! `12.3` checks the NSF panel's engine data: decoded channel states, pitch, native regions and
//! the per-subsong metadata mapping.
//! Fixtures: `_local/nsf-examples/` (7 NTSC NSF files).
//! Run the single step that covers a change. `all` (and `11.6`, which it includes) takes hours
//! and is for phase verification gates only.
//! `listen` writes Authentic/Enhanced WAV excerpts to `_local/runtime-tests/phase-11-listen/`.

#[path = "support/engine_end_to_end.rs"]
mod engine_end_to_end;

use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::Hasher,
    path::{Path, PathBuf},
    sync::Arc,
};

use flutz_chiptune::{
    analyze_subsong, resolve_play_length, seek_checkpoint, BoardProfile, ChiptuneEngine,
    EngineOptions, LoopAnalysis, LoopAnalysisSource, Region, RenderMode, ShapeEvent, SubsongOrder,
    TransportState, UnresolvedSilenceAction, CHECKPOINT_INTERVAL,
};
use flutz_format_nsf::{
    write_fns, FnsDefaults, FnsFile, LengthResolution, MasterMixerRecord, MixerSetRecord,
    MixerStripRecord, OptionalU64, PlayTick, RawEnum, SubsongRecord, TimingRecord,
};
use flutz_formats::{SourceAudioBlock, TrackMetadata};
use flutz_mixer::MixerStripControls;
use nes_hardware::{
    BoundedEventBuffer, ChannelId, ChipId, StateHash, TimedAudioEvent, MAX_EVENTS_PER_CPU_CYCLE,
};
use nsf_system::{nsf_format, NsfMachine};

type Error = Box<dyn std::error::Error>;
const RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 1024;
const SEEK_TARGET: u64 = 1_234;
const TRACE_PLAY_TICKS: u64 = 120;

fn main() -> Result<(), Error> {
    let mut step = String::from("all");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--step" => step = args.next().ok_or("--step requires a value")?,
            "all" => step = arg,
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    let examples = examples()?;
    match step.as_str() {
        "11.1" => step_11_1(&examples)?,
        "11.2" => step_11_2(&examples)?,
        "11.3a" => step_11_3a()?,
        "11.3b" => step_11_3b(&examples)?,
        "11.3c" => step_11_3c(&examples)?,
        "11.4" => step_11_4(&examples)?,
        "11.5" => step_11_5()?,
        "11.6" => engine_end_to_end::verify(&examples)?,
        "12.2" => step_12_2(&examples)?,
        "12.3" => step_12_3()?,
        "listen" => engine_end_to_end::listen(&examples)?,
        "all" => {
            step_11_1(&examples)?;
            step_11_2(&examples)?;
            step_11_3a()?;
            step_11_3b(&examples)?;
            step_11_3c(&examples)?;
            step_11_4(&examples)?;
            step_11_5()?;
            step_12_2(&examples)?;
            step_12_3()?;
            engine_end_to_end::verify(&examples)?;
        }
        _ => return Err(format!("unknown step {step}").into()),
    }
    println!("engine_probe {step}: all cases ok");
    Ok(())
}

// ---------------------------------------------------------------- 11.5

fn step_11_5() -> Result<(), Error> {
    let source = nsfe_tone_source(None);
    for mode in [RenderMode::Enhanced, RenderMode::Authentic] {
        let mut reference = ChiptuneEngine::open(source.clone(), options(mode, 150_000))?;
        let mut muted = ChiptuneEngine::open(source.clone(), options(mode, 150_000))?;
        check(
            reference.is_reference_mix(),
            format!("{mode:?} starts at hardware defaults"),
        )?;
        let mut config = muted.mixer_config().clone();
        config.set_controls_for(
            mode,
            ChannelId::new(ChipId::Apu, 0),
            MixerStripControls {
                mute: true,
                ..MixerStripControls::default()
            },
        )?;
        muted.set_mixer_config(config)?;
        check(
            !muted.is_reference_mix(),
            format!("{mode:?} controls leave reference mix"),
        )?;
        reference.play();
        muted.play();
        let reference_audio = render_frames(&mut reference, 4_096)?;
        let muted_audio = render_frames(&mut muted, 4_096)?;
        check(
            rms(&reference_audio) > 1.0e-5,
            format!("{mode:?} APU tone is audible"),
        )?;
        check(
            rms(&muted_audio) < 1.0e-8,
            format!("{mode:?} APU strip mute is applied"),
        )?;

        for solo_index in [0, 1] {
            let mut solo = ChiptuneEngine::open(source.clone(), options(mode, 150_000))?;
            let mut solo_config = solo.mixer_config().clone();
            let channel = ChannelId::new(ChipId::Apu, solo_index);
            let controls = solo_config.controls(channel).ok_or("missing solo strip")?;
            solo_config.set_controls(
                channel,
                MixerStripControls {
                    solo: true,
                    ..controls
                },
            )?;
            solo.set_mixer_config(solo_config)?;
            solo.play();
            let level = rms(&render_frames(&mut solo, 4_096)?);
            check(
                if solo_index == 0 {
                    level > 1.0e-5
                } else {
                    level < 1.0e-8
                },
                format!("{mode:?} solo includes only APU strip {solo_index}: RMS {level}"),
            )?;
        }
    }

    verify_engine_pan(&source)?;

    let expansion_player = [
        0xa9, 0x3f, 0x8d, 0x00, 0x40, // Enable pulse 1.
        0xa9, 0x40, 0x8d, 0x02, 0x40, // Set pulse timer low.
        0xa9, 0x08, 0x8d, 0x03, 0x40, // Set pulse timer high and length.
        0xa9, 0x01, 0x8d, 0x15, 0x40, // Enable pulse 1.
        0xa9, 0x0f, 0x8d, 0x00, 0x90, // Write VRC6 pulse volume.
        0x60,
    ];
    let mut expansion_source = synthetic_nsf(&expansion_player);
    expansion_source[123] = 0x01;
    for mode in [RenderMode::Enhanced, RenderMode::Authentic] {
        let mut engine = ChiptuneEngine::open(expansion_source.clone(), options(mode, 150_000))?;
        check(
            engine
                .mixer_config()
                .strips()
                .iter()
                .any(|strip| strip.channel.chip == ChipId::Vrc6),
            format!("{mode:?} creates mixer strips for declared VRC6 channels"),
        )?;
        engine.play();
        let audio = render_frames(&mut engine, 4_096)?;
        check(
            audio.iter().all(|sample| sample.is_finite()) && rms(&audio) > 1.0e-5,
            format!("{mode:?} continues rendering APU audio with ignored VRC6 writes"),
        )?;
    }

    let mut unity = ChiptuneEngine::open(source.clone(), options(RenderMode::Enhanced, 150_000))?;
    let mut half_gain =
        ChiptuneEngine::open(source.clone(), options(RenderMode::Enhanced, 150_000))?;
    let mut config = half_gain.mixer_config().clone();
    config.set_controls_for(
        RenderMode::Enhanced,
        ChannelId::new(ChipId::Apu, 0),
        MixerStripControls {
            volume: 0.5,
            ..MixerStripControls::default()
        },
    )?;
    half_gain.set_mixer_config(config)?;
    unity.play();
    half_gain.play();
    for _ in 0..3 {
        render_frames(&mut unity, 4_096)?;
        render_frames(&mut half_gain, 4_096)?;
    }
    let unity_audio = render_frames(&mut unity, 4_096)?;
    let half_audio = render_frames(&mut half_gain, 4_096)?;
    let strip_ratio = rms(&half_audio) / rms(&unity_audio);
    check(
        (strip_ratio - 0.5).abs() < 0.005,
        format!("Enhanced strip volume applies linearly: ratio={strip_ratio}"),
    )?;

    let mut authentic =
        ChiptuneEngine::open(source.clone(), options(RenderMode::Authentic, 150_000))?;
    let mut attenuated = ChiptuneEngine::open(source, options(RenderMode::Authentic, 150_000))?;
    let mut config = attenuated.mixer_config().clone();
    let mut master = config.master();
    master.controls.volume_db = -6.0;
    config.set_master(master);
    attenuated.set_mixer_config(config)?;
    authentic.play();
    attenuated.play();
    let reference_audio = render_frames(&mut authentic, 4_096)?;
    let attenuated_audio = render_frames(&mut attenuated, 4_096)?;
    let master_ratio = rms(&attenuated_audio) / rms(&reference_audio);
    check(
        (master_ratio - 10.0_f64.powf(-6.0 / 20.0)).abs() < 0.01,
        format!("Authentic master gain is applied once: ratio={master_ratio}"),
    )?;

    let base = fns_for(nsfe_tone_source(None), None, None);
    let mut saved = fns_for(nsfe_tone_source(None), None, None);
    saved.mixer_sets = vec![MixerSetRecord {
        scope: RawEnum(1),
        subsong_index: 0,
        render_mode: RawEnum(2),
        has_master: true,
        master: MasterMixerRecord {
            volume_db: -3.0,
            pan: 0.25,
            ..MasterMixerRecord::default()
        },
        strips: vec![
            MixerStripRecord {
                chip: 0,
                channel: 0,
                volume: 0.4,
                mute: true,
                pan: -0.5,
                ..MixerStripRecord::default()
            },
            MixerStripRecord {
                chip: 1,
                channel: 0,
                volume: 0.2,
                ..MixerStripRecord::default()
            },
        ],
        ..MixerSetRecord::default()
    }];
    let base_engine = ChiptuneEngine::open(
        Arc::<[u8]>::from(write_fns(&base)?),
        options(RenderMode::Enhanced, 150_000),
    )?;
    let saved_engine = ChiptuneEngine::open(
        Arc::<[u8]>::from(write_fns(&saved)?),
        options(RenderMode::Enhanced, 150_000),
    )?;
    let saved_controls = saved_engine
        .mixer_config()
        .controls_for(RenderMode::Enhanced, ChannelId::new(ChipId::Apu, 0))
        .ok_or("saved FNS strip missing")?;
    check(
        saved_controls.volume == 0.4
            && saved_controls.mute
            && saved_controls.pan == -0.5
            && saved_engine
                .mixer_config()
                .master_for(RenderMode::Enhanced)
                .controls
                .volume_db
                == -3.0
            && saved_engine
                .mixer_config()
                .master_for(RenderMode::Enhanced)
                .pan
                == 0.25
            && base_engine.is_reference_mix()
            && !saved_engine.is_reference_mix(),
        "FNS mixer sets load per-mode strip and master settings",
    )?;

    let base_source = nsfe_tone_source(None);
    let mixe_source = nsfe_tone_source(Some(600));
    let mut base_engine =
        ChiptuneEngine::open(base_source, options(RenderMode::Authentic, 150_000))?;
    let mut mixe_engine =
        ChiptuneEngine::open(mixe_source, options(RenderMode::Authentic, 150_000))?;
    base_engine.play();
    mixe_engine.play();
    let base_audio = render_frames(&mut base_engine, 4_096)?;
    let mixe_audio = render_frames(&mut mixe_engine, 4_096)?;
    let mixe_ratio = rms(&mixe_audio) / rms(&base_audio);
    check(
        (mixe_ratio - 10.0_f64.powf(600.0 / 2_000.0)).abs() < 0.02,
        format!("Authentic APU mixe gain is applied to the nonlinear output: ratio={mixe_ratio}"),
    )?;
    let mut enhanced_base = ChiptuneEngine::open(
        nsfe_tone_source(None),
        options(RenderMode::Enhanced, 150_000),
    )?;
    let mut enhanced_mixe = ChiptuneEngine::open(
        nsfe_tone_source(Some(600)),
        options(RenderMode::Enhanced, 150_000),
    )?;
    enhanced_base.play();
    enhanced_mixe.play();
    let enhanced_base_audio = render_frames(&mut enhanced_base, 4_096)?;
    let enhanced_mixe_audio = render_frames(&mut enhanced_mixe, 4_096)?;
    let enhanced_mixe_ratio = rms(&enhanced_mixe_audio) / rms(&enhanced_base_audio);
    check(
        (enhanced_mixe_ratio - 10.0_f64.powf(600.0 / 2_000.0)).abs() < 0.02,
        format!("Enhanced APU mixe stem gain is applied: ratio={enhanced_mixe_ratio}"),
    )?;
    println!("11.5 mixer adapter: measured gain, pan, mute and solo, master-once processing, FNS settings, APU mixe gains, and silent expansion inputs: ok");
    Ok(())
}

fn verify_engine_pan(source: &[u8]) -> Result<(), Error> {
    let mut engine = ChiptuneEngine::open(source.to_vec(), EngineOptions::new(RATE))?;
    let channel = ChannelId::new(ChipId::Apu, 0);
    for (mode, expected_ratio) in [
        (RenderMode::Enhanced, 1.0 / 3.0),
        (RenderMode::Authentic, 1.0),
        (RenderMode::Enhanced, 1.0 / 3.0),
    ] {
        engine.set_render_mode(mode)?;
        engine.play();
        render_frames(&mut engine, 4_096)?;
        let audio = render_frames(&mut engine, 4_096)?;
        let ratio = stereo_rms_ratio(&audio);
        check(
            (ratio - expected_ratio).abs() < 0.001,
            format!("{mode:?} default pan: right/left RMS {ratio} != {expected_ratio}"),
        )?;
    }

    let mut config = engine.mixer_config().clone();
    config.set_controls(
        channel,
        MixerStripControls {
            pan: 0.5,
            ..MixerStripControls::default()
        },
    )?;
    engine.set_mixer_config(config)?;
    render_frames(&mut engine, 4_096)?;
    let ratio = stereo_rms_ratio(&render_frames(&mut engine, 4_096)?);
    let expected = (std::f64::consts::FRAC_PI_4 * 1.5).tan();
    check(
        (ratio - expected).abs() < 0.001,
        format!("Enhanced edited pan: right/left RMS {ratio} != {expected}"),
    )
}

fn stereo_rms_ratio(samples: &[f32]) -> f64 {
    let [left, right] = samples
        .as_chunks::<2>()
        .0
        .iter()
        .fold([0.0, 0.0], |[left, right], &[l, r]| {
            [left + f64::from(l).powi(2), right + f64::from(r).powi(2)]
        });
    (right / left).sqrt()
}

fn rms(samples: &[f32]) -> f64 {
    (samples
        .iter()
        .map(|&sample| f64::from(sample).powi(2))
        .sum::<f64>()
        / samples.len() as f64)
        .sqrt()
}

fn examples() -> Result<Vec<PathBuf>, Error> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = root.join("_local").join("nsf-examples");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    files.retain(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("nsf")));
    files.sort();
    if files.len() != 7 {
        return Err(format!("expected 7 examples in {}", dir.display()).into());
    }
    Ok(files)
}

fn find<'a>(examples: &'a [PathBuf], prefix: &str) -> Result<&'a PathBuf, Error> {
    examples
        .iter()
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix))
        })
        .ok_or_else(|| format!("no example starting with {prefix}").into())
}

fn bytes(path: &Path) -> Result<Arc<[u8]>, Error> {
    Ok(fs::read(path)?.into())
}

fn options(mode: RenderMode, track_length_ms: u64) -> EngineOptions {
    EngineOptions {
        mode,
        track_length_ms,
        ..EngineOptions::new(RATE)
    }
}

fn name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("?")
}

fn check(condition: bool, message: impl Into<String>) -> Result<(), Error> {
    if condition {
        Ok(())
    } else {
        Err(message.into().into())
    }
}

// ---------------------------------------------------------------- 12.3

fn step_12_3() -> Result<(), Error> {
    verify_channel_states()?;
    verify_subsong_metadata()?;
    verify_copyright_split()?;
    println!(
        "12.3 decoded channel states, pitch, native regions, per-subsong metadata mapping and copyright split: ok"
    );
    Ok(())
}

fn verify_channel_states() -> Result<(), Error> {
    let mut engine = ChiptuneEngine::open(
        nsfe_tone_source(None),
        options(RenderMode::Enhanced, 10_000),
    )?;
    let pulse = ChannelId::new(ChipId::Apu, 0);
    check(
        engine
            .channel_states()
            .iter()
            .map(|state| state.channel)
            .eq(engine
                .mixer_config()
                .strips()
                .iter()
                .map(|strip| strip.channel)),
        "channel states follow strip order",
    )?;
    engine.play();
    render_frames(&mut engine, BLOCK_FRAMES)?;
    let state = |engine: &ChiptuneEngine| {
        engine
            .channel_states()
            .iter()
            .find(|state| state.channel == pulse)
            .map(|state| state.snapshot)
            .ok_or("pulse 1 state missing")
    };
    let playing = state(&engine)?;
    check(
        playing.period == 0x40
            && playing.volume == 15
            && playing.gate
            && playing.shape == Some(ShapeEvent::Duty(0)),
        format!("pulse 1 decodes period, volume, gate and duty: {playing:?}"),
    )?;
    let hz = engine
        .channel_frequency_hz(pulse, playing.period)
        .ok_or("pulse 1 is pitched")?;
    let expected = 1_789_772.727 / (16.0 * 65.0);
    check(
        (hz - expected).abs() < 0.5,
        format!("pulse 1 pitch {hz} Hz, expected {expected}"),
    )?;
    check(
        engine
            .channel_frequency_hz(ChannelId::new(ChipId::Apu, 3), 4)
            .is_none(),
        "noise is unpitched",
    )?;
    engine.set_render_mode(RenderMode::Authentic)?;
    check(
        state(&engine)? == playing,
        "a mode switch reseeds the same channel state from the machine",
    )?;
    check(
        engine.region_is_native(Region::Ntsc) && !engine.region_is_native(Region::Pal),
        "NTSC-only source marks only NTSC native",
    )?;
    Ok(())
}

fn verify_subsong_metadata() -> Result<(), Error> {
    let mut source = b"NSFE".to_vec();
    append_nsfe_chunk(
        &mut source,
        b"INFO",
        &[0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0, 0, 2],
    );
    append_nsfe_chunk(&mut source, b"DATA", &[0x60]);
    append_nsfe_chunk(
        &mut source,
        b"auth",
        b"Probe Game\0Probe Artist\0(c) 1990 Probe Soft\0Probe Ripper\0",
    );
    append_nsfe_chunk(&mut source, b"tlbl", b"Intro\0\0");
    append_nsfe_chunk(&mut source, b"text", b"Probe notes");
    append_nsfe_chunk(&mut source, b"NEND", &[]);

    let songs = flutz_format_nsf::resolve_subsong_metadata(&source, None)?;
    check(songs.len() == 2, "one record per subsong")?;
    let first = &songs[0];
    check(
        first.album == "Probe Game"
            && first.album_artist == "Probe Artist"
            && first.composer == "Probe Artist"
            && first.artist == "Probe Artist"
            && first.copyright == "(c) 1990 Probe Soft"
            && first.date == "1990"
            && first.publisher == "Probe Soft"
            && first.encoded_by == "Probe Ripper"
            && first.notes == "Probe notes"
            && first.project_name == "Intro"
            && first.track_number == "1"
            && first.track_total == "2",
        format!("subsong 1 maps the source fields: {first:?}"),
    )?;
    check(
        songs[1].project_name == "Song 2" && songs[1].track_number == "2",
        format!(
            "a missing label falls back to the track number: {:?}",
            songs[1]
        ),
    )?;

    let mut garbled = b"NSFE".to_vec();
    append_nsfe_chunk(
        &mut garbled,
        b"INFO",
        &[0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0, 0, 2],
    );
    append_nsfe_chunk(&mut garbled, b"DATA", &[0x60]);
    append_nsfe_chunk(&mut garbled, b"auth", b"Game\0File Artist\0\0\0");
    append_nsfe_chunk(&mut garbled, b"tlbl", b"\x83\x81\x83\x8b\0Clean\0");
    append_nsfe_chunk(&mut garbled, b"taut", b"\x82\xa0\x82\xa2\0\0");
    append_nsfe_chunk(&mut garbled, b"NEND", &[]);
    let garbled_songs = flutz_format_nsf::resolve_subsong_metadata(&garbled, None)?;
    check(
        garbled_songs[0].project_name == "Song 1"
            && garbled_songs[0].artist == "File Artist"
            && garbled_songs[1].project_name == "Clean",
        format!("an unparsable label or author falls back: {garbled_songs:?}"),
    )?;

    let mut fns = fns_for(source.clone(), None, None);
    fns.metadata.album = "Edited Game".to_owned();
    fns.subsongs = vec![SubsongRecord {
        subsong_index: 1,
        metadata: TrackMetadata {
            project_name: "Edited Two".to_owned(),
            ..TrackMetadata::default()
        },
        ..SubsongRecord::default()
    }];
    let songs = flutz_format_nsf::resolve_subsong_metadata(&source, Some(&fns))?;
    check(
        songs[0].album == "Edited Game"
            && songs[0].project_name == "Intro"
            && songs[1].project_name == "Edited Two"
            && songs[1].source_filename == "length-probe.nsfe",
        format!("META and SUBS override the source: {songs:?}"),
    )?;
    let engine = ChiptuneEngine::open(write_fns(&fns)?, options(RenderMode::Enhanced, 1_000))?;
    check(
        engine.source_bytes() == source.as_slice()
            && engine.fns().map(|file| &file.metadata) == Some(&fns.metadata),
        "an FNS-opened engine exposes its embedded source and project",
    )?;
    Ok(())
}

fn verify_copyright_split() -> Result<(), Error> {
    for (text, year, publisher) in [
        ("1986 Nintendo", "1986", "Nintendo"),
        ("Nintendo 1985", "1985", "Nintendo"),
        ("©1990 Konami", "1990", "Konami"),
        ("(C) 1991, Sunsoft", "1991", "Sunsoft"),
        ("Capcom", "", "Capcom"),
        ("12345 Studio", "", "12345 Studio"),
        ("", "", ""),
    ] {
        let split = flutz_format_nsf::split_nsf_copyright(text);
        check(
            split == (year.to_owned(), publisher.to_owned()),
            format!("copyright {text:?} split as {split:?}"),
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 12.2

fn step_12_2(examples: &[PathBuf]) -> Result<(), Error> {
    const BLOCKS: usize = 47;
    let nsf = bytes(find(examples, "Dr. Mario")?)?;
    let mut engine = ChiptuneEngine::open(nsf.to_vec(), options(RenderMode::Enhanced, 150_000))?;
    engine.play();
    let peaks = |engine: &mut ChiptuneEngine| -> Result<Vec<f32>, Error> {
        let mut peaks = vec![0.0f32; 5];
        for _ in 0..BLOCKS {
            render_frames(engine, BLOCK_FRAMES)?;
            let meters = engine.channel_meters();
            check(
                meters
                    .iter()
                    .map(|(channel, _)| *channel)
                    .eq((0..5).map(|index| ChannelId::new(ChipId::Apu, index))),
                "Enhanced meters list the five APU channels in strip order",
            )?;
            for (peak, (_, meter)) in peaks.iter_mut().zip(&meters) {
                *peak = peak.max(meter.peak);
            }
        }
        Ok(peaks)
    };
    let before = peaks(&mut engine)?;
    let (loudest, _) = before
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .ok_or("no meters")?;
    check(
        before[loudest] > 0.0 && before.iter().all(|peak| peak.is_finite() && *peak <= 4.0),
        format!("Enhanced meters show playing channels: {before:?}"),
    )?;

    let mut config = engine.mixer_config().clone();
    let channel = ChannelId::new(ChipId::Apu, loudest as u8);
    let controls = config.controls(channel).ok_or("missing strip")?;
    config.set_controls(
        channel,
        MixerStripControls {
            mute: true,
            ..controls
        },
    )?;
    engine.set_mixer_config(config.clone())?;
    let muted = peaks(&mut engine)?;
    check(
        muted[loudest] == 0.0 && muted.iter().any(|peak| *peak > 0.0),
        format!("muting {channel} zeroes only its meter: {muted:?}"),
    )?;
    config.set_controls(channel, controls)?;
    engine.set_mixer_config(config.clone())?;

    // Mix meters are the channel reading times a fixed output scale (full scale / 2, mix
    // weighting, master volume), so their ratio to it is exact per block and moves with the
    // master volume only.
    let mix_ratio = |engine: &mut ChiptuneEngine| -> Result<f32, Error> {
        for _ in 0..BLOCKS {
            render_frames(engine, BLOCK_FRAMES)?;
            let full = engine.channel_meters()[loudest].1.peak;
            let mix = engine.channel_mix_meters()[loudest].1.peak;
            if full > 0.05 {
                return Ok(mix / full);
            }
        }
        Err(format!("{channel} never sounded for the mix-meter ratio").into())
    };
    let ratio_0db = mix_ratio(&mut engine)?;
    let mut master = config.master();
    master.controls.volume_db -= 6.0;
    config.set_master(master);
    engine.set_mixer_config(config)?;
    let ratio_minus_6db = mix_ratio(&mut engine)?;
    let master_step = ratio_minus_6db / ratio_0db;
    check(
        ratio_0db > 0.0
            && ratio_0db < 1.0
            && (master_step - 10f32.powf(-6.0 / 20.0)).abs() < 1e-3,
        format!(
            "mix meters read the channel's share of the output and follow the master volume: \
             share {ratio_0db:.4}, -6 dB step {master_step:.4}"
        ),
    )?;

    engine.pause();
    let mut silence = vec![0.0; BLOCK_FRAMES * 2];
    engine.render_interleaved(&mut silence)?;
    check(
        engine
            .channel_meters()
            .iter()
            .chain(&engine.channel_mix_meters())
            .all(|(_, meter)| meter.peak == 0.0),
        "paused render clears the meters",
    )?;

    engine.set_render_mode(RenderMode::Authentic)?;
    engine.play();
    render_frames(&mut engine, BLOCK_FRAMES)?;
    check(
        engine.channel_meters().is_empty() && engine.channel_mix_meters().is_empty(),
        "Authentic reports no per-channel meters",
    )?;
    println!(
        "12.2 Enhanced per-channel meters follow playback and mute, clear when paused, and are absent in Authentic: ok (peaks {before:?})"
    );
    Ok(())
}

// ---------------------------------------------------------------- 11.4

fn step_11_4(examples: &[PathBuf]) -> Result<(), Error> {
    let nsf = bytes(find(examples, "Dr. Mario")?)?;
    verify_mode_and_rate_switch(&nsf)?;
    verify_region_restart()?;
    for mode in [RenderMode::Enhanced, RenderMode::Authentic] {
        verify_filter_switch(&nsf, mode)?;
    }
    println!(
        "11.4 live mode/rate switches preserve hardware state, region changes restart the current subsong, and filter changes apply on the next block: ok"
    );
    Ok(())
}

fn verify_mode_and_rate_switch(nsf: &[u8]) -> Result<(), Error> {
    const FIFTY_MS_AT_48_KHZ: usize = RATE as usize / 20;
    const FIFTY_MS_AT_32_KHZ: usize = 32_000 / 20;
    let mut reference = ChiptuneEngine::open(nsf.to_vec(), options(RenderMode::Enhanced, 150_000))?;
    let mut switched = ChiptuneEngine::open(nsf.to_vec(), options(RenderMode::Enhanced, 150_000))?;
    reference.play();
    switched.play();

    check(
        render_frames(&mut reference, FIFTY_MS_AT_48_KHZ)?
            == render_frames(&mut switched, FIFTY_MS_AT_48_KHZ)?,
        "unmodified engines produce identical output before switching",
    )?;
    switched.set_sample_rate(32_000)?;
    check(
        switched.machine().same_state(reference.machine())
            && switched.position_frames().abs_diff(1_600) <= 2,
        "rate switch preserves hardware state and rebases elapsed frames",
    )?;
    reference.set_sample_rate(32_000)?;
    check(
        switched.machine().same_state(reference.machine()),
        "matching renderer rebuilds preserve the exact hardware state",
    )?;
    let options_before_invalid_rate = switched.options();
    check(
        switched.set_sample_rate(0).is_err()
            && switched.options() == options_before_invalid_rate
            && switched.machine().same_state(reference.machine()),
        "zero sample rate is rejected without changing engine state",
    )?;

    render_frames(&mut switched, FIFTY_MS_AT_32_KHZ)?;
    render_frames(&mut reference, FIFTY_MS_AT_32_KHZ)?;
    check(
        switched.machine().same_state(reference.machine())
            && switched.position_frames().abs_diff(3_200) <= 2
            && switched.options().sample_rate == 32_000,
        format!(
            "rate switch advances the same hardware time: position={}, state_equal={}",
            switched.position_frames(),
            switched.machine().same_state(reference.machine())
        ),
    )?;

    switched.set_render_mode(RenderMode::Authentic)?;
    check(
        switched.machine().same_state(reference.machine()),
        "mode switch preserves the exact hardware state",
    )?;
    render_frames(&mut switched, FIFTY_MS_AT_32_KHZ)?;
    render_frames(&mut reference, FIFTY_MS_AT_32_KHZ)?;
    check(
        switched.machine().same_state(reference.machine())
            && switched.state() == TransportState::Playing
            && switched.position_frames().abs_diff(4_800) <= 2
            && switched.options().mode == RenderMode::Authentic,
        format!(
            "mode switch preserves transport and hardware: position={}, state_equal={}",
            switched.position_frames(),
            switched.machine().same_state(reference.machine())
        ),
    )?;
    switched.set_sample_rate(RATE)?;
    reference.set_sample_rate(RATE)?;
    check(
        switched.machine().same_state(reference.machine())
            && switched.position_frames().abs_diff(7_200) <= 2,
        "Authentic rate rebuild preserves hardware and rebases output position",
    )?;
    render_frames(&mut switched, FIFTY_MS_AT_48_KHZ)?;
    render_frames(&mut reference, FIFTY_MS_AT_48_KHZ)?;
    check(
        switched.machine().same_state(reference.machine())
            && switched.position_frames().abs_diff(9_600) <= 2,
        "Authentic rate rebuild continues with the same hardware trace",
    )?;
    Ok(())
}

fn verify_region_restart() -> Result<(), Error> {
    let mut nsf = synthetic_nsf(&[0x60]);
    nsf[6] = 2;
    let mut engine = ChiptuneEngine::open(
        nsf.clone(),
        EngineOptions {
            region: Region::Ntsc,
            ..EngineOptions::new(RATE)
        },
    )?;
    engine.select_subsong(1)?;
    engine.play();
    render_frames(&mut engine, 1_024)?;
    let previous_rate = engine.machine().play_rate_us();
    check(
        engine.position_frames() > 0,
        "region probe advances before restart",
    )?;

    engine.set_region(Region::Pal)?;
    let mut pal_reference = ChiptuneEngine::open(
        nsf,
        EngineOptions {
            region: Region::Pal,
            ..EngineOptions::new(RATE)
        },
    )?;
    pal_reference.select_subsong(1)?;
    check(
        engine.state() == TransportState::Playing
            && engine.current_subsong() == 1
            && engine.position_frames() == 0
            && engine.machine().clock_profile().region == Region::Pal
            && engine.machine().play_rate_us() != previous_rate
            && engine.machine().same_state(pal_reference.machine()),
        "region switch restarts selected subsong at the PAL hardware origin",
    )
}

fn verify_filter_switch(nsf: &[u8], mode: RenderMode) -> Result<(), Error> {
    const FRAMES: usize = 2_400;
    let mut reference = ChiptuneEngine::open(nsf.to_vec(), options(mode, 150_000))?;
    let mut switched = ChiptuneEngine::open(nsf.to_vec(), options(mode, 150_000))?;
    reference.play();
    switched.play();

    let before_reference = render_frames(&mut reference, FRAMES)?;
    let before_switched = render_frames(&mut switched, FRAMES)?;
    check(
        before_reference == before_switched,
        format!("{mode:?} output agrees before the filter change"),
    )?;
    switched.set_board_profile(BoardProfile::Raw)?;
    check(
        switched.machine().same_state(reference.machine()),
        format!("{mode:?} filter switch preserves hardware state"),
    )?;
    let after_reference = render_frames(&mut reference, FRAMES)?;
    let after_switched = render_frames(&mut switched, FRAMES)?;
    check(
        after_reference != after_switched
            && switched.machine().same_state(reference.machine())
            && switched.options().board == BoardProfile::Raw,
        format!("{mode:?} filter takes effect on the next block without changing hardware"),
    )
}

fn render_frames(engine: &mut ChiptuneEngine, frames: usize) -> Result<Vec<f32>, Error> {
    let mut output = vec![0.0; frames * 2];
    let report = engine.render_interleaved(&mut output)?;
    check(
        report.frames_played == frames,
        format!(
            "requested {frames} frames, rendered {}",
            report.frames_played
        ),
    )?;
    Ok(output)
}

// ---------------------------------------------------------------- 11.3a / 11.3b

fn nsfe_source(time_ms: Option<i32>) -> Vec<u8> {
    let mut bytes = b"NSFE".to_vec();
    append_nsfe_chunk(
        &mut bytes,
        b"INFO",
        &[0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0, 0, 1],
    );
    append_nsfe_chunk(&mut bytes, b"DATA", &[0x60, 0x60]);
    if let Some(time_ms) = time_ms {
        append_nsfe_chunk(&mut bytes, b"time", &time_ms.to_le_bytes());
    }
    append_nsfe_chunk(&mut bytes, b"NEND", &[]);
    bytes
}

fn nsfe_tone_source(pulse_millibels: Option<i16>) -> Vec<u8> {
    let player = [
        0xa9, 0x3f, // LDA #$3f: pulse volume and duty.
        0x8d, 0x00, 0x40, // STA $4000
        0xa9, 0x40, // LDA #$40: pulse timer low.
        0x8d, 0x02, 0x40, // STA $4002
        0xa9, 0x08, // LDA #$08: pulse timer high and length.
        0x8d, 0x03, 0x40, // STA $4003
        0xa9, 0x01, // LDA #$01: enable pulse 1.
        0x8d, 0x15, 0x40, // STA $4015
        0x60, // RTS
    ];
    let mut bytes = b"NSFE".to_vec();
    append_nsfe_chunk(
        &mut bytes,
        b"INFO",
        &[0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0, 0, 1],
    );
    append_nsfe_chunk(&mut bytes, b"DATA", &player);
    if let Some(millibels) = pulse_millibels {
        let [lo, hi] = millibels.to_le_bytes();
        append_nsfe_chunk(&mut bytes, b"mixe", &[0, lo, hi]);
    }
    append_nsfe_chunk(&mut bytes, b"NEND", &[]);
    bytes
}

fn append_nsfe_chunk(bytes: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(id);
    bytes.extend_from_slice(payload);
}

fn fns_for(source: Vec<u8>, timing: Option<TimingRecord>, default_ms: Option<u64>) -> FnsFile {
    FnsFile {
        source: SourceAudioBlock {
            format_id: "nsfe".to_owned(),
            original_filename: "length-probe.nsfe".to_owned(),
            media_type: "audio/x-nsf".to_owned(),
            bytes: source,
        },
        metadata: TrackMetadata::default(),
        defaults: FnsDefaults {
            default_length_ms: default_ms
                .map(|value| OptionalU64 { set: true, value })
                .unwrap_or_default(),
            ..FnsDefaults::default()
        },
        subsongs: vec![SubsongRecord {
            subsong_index: 0,
            timings: timing.into_iter().collect(),
            ..SubsongRecord::default()
        }],
        ..FnsFile::default()
    }
}

fn step_11_3a() -> Result<(), Error> {
    let source = nsfe_source(Some(20_000));
    let timing = TimingRecord {
        region: RawEnum(1),
        length_play_ticks: PlayTick(777),
        ..TimingRecord::default()
    };
    let subsong = fns_for(source.clone(), Some(timing), None);
    let subsong_length = resolve_play_length(
        Some(&subsong),
        &source,
        0,
        Region::Ntsc,
        500,
        Some(PlayTick(900)),
    )?;
    check(
        subsong_length.source == LengthResolution::SubsongTiming
            && subsong_length.play_ticks == PlayTick(777),
        "SUBS timing takes precedence",
    )?;

    let source_length =
        resolve_play_length(None, &source, 0, Region::Ntsc, 500, Some(PlayTick(900)))?;
    check(
        source_length.source == LengthResolution::SourceTime && source_length.play_ticks.0 > 900,
        "NSFe time takes precedence over analysis",
    )?;
    let source_file = fns_for(source.clone(), None, None);
    let encoded = write_fns(&source_file)?;
    let engine = ChiptuneEngine::open(
        Arc::<[u8]>::from(encoded),
        options(RenderMode::Enhanced, 500),
    )?;
    check(
        engine.resolved_length() == source_length,
        "FNS wrapper carries source time into engine",
    )?;

    let analyzed = resolve_play_length(
        None,
        &nsfe_source(None),
        0,
        Region::Ntsc,
        500,
        Some(PlayTick(900)),
    )?;
    check(
        analyzed.source == LengthResolution::Analysis && analyzed.play_ticks == PlayTick(900),
        "analysis precedes defaults",
    )?;

    let defaults = fns_for(nsfe_source(None), None, Some(250));
    let default_length = resolve_play_length(
        Some(&defaults),
        &defaults.source.bytes,
        0,
        Region::Ntsc,
        500,
        Some(PlayTick(900)),
    )?;
    check(
        default_length.source == LengthResolution::Analysis,
        "analysis precedes NDEF",
    )?;
    let file_default = resolve_play_length(
        Some(&defaults),
        &defaults.source.bytes,
        0,
        Region::Ntsc,
        500,
        None,
    )?;
    check(
        file_default.source == LengthResolution::DefaultLength && file_default.play_ticks.0 < 900,
        "NDEF default precedes preference",
    )?;
    let preference = resolve_play_length(None, &nsfe_source(None), 0, Region::Ntsc, 500, None)?;
    check(
        preference.source == LengthResolution::Preference
            && preference.play_ticks.0 > file_default.play_ticks.0,
        "ini preference is final fallback",
    )?;
    println!(
        "11.3a length resolution: SUBS, NSFe time, analysis, NDEF, preference; FNS engine load, ok"
    );
    Ok(())
}

fn step_11_3b(examples: &[PathBuf]) -> Result<(), Error> {
    // Music drivers repeat identical register writes on consecutive PLAY ticks while a note is
    // held; those must not be reported as loops (Mega Man 2 song 0 used to yield a 1-tick loop).
    let mut fixture_loops = Vec::new();
    for (name, song) in [("Mega Man 2", 0_u8), ("Dr. Mario", 0_u8)] {
        let path = examples
            .iter()
            .find(|path| path.to_string_lossy().contains(name))
            .ok_or_else(|| format!("{name} fixture missing"))?;
        let found = analyze_subsong(&fs::read(path)?, Region::Ntsc, song)?;
        let length = found
            .loop_start
            .zip(found.loop_end)
            .map(|(start, end)| end - start);
        check(
            length.is_none_or(|ticks| ticks >= 60),
            format!("{name} song {song} has no sub-second loop: {found:?}"),
        )?;
        fixture_loops.push(format!("{name} song {song}: {found:?}"));
    }
    println!("11.3b fixture loops: {}", fixture_loops.join("; "));
    let loop_program = [
        0xe6, 0x01, // INC $01, monotonically increasing counter defeats the state hash
        0xd0, 0x02, // BNE to frame-sequencer restart
        0xe6, 0x02, // INC $02
        0xa9, 0x40, // LDA #$40
        0x8d, 0x17, 0x40, // STA $4017: restart frame sequencer each play
        0xe6, 0x00, // INC $00
        0xa5, 0x00, // LDA $00
        0xc9, 0xf0, // CMP #240
        0xd0, 0x04, // BNE to write
        0xa9, 0x00, // LDA #0
        0x85, 0x00, // STA $00
        0xa5, 0x00, // LDA $00
        0x8d, 0x00, 0x40, // STA $4000
        0xa9, 0x08, // LDA #8
        0x8d, 0x02, 0x40, // STA $4002
        0xa9, 0x01, // LDA #1
        0x8d, 0x15, 0x40, // STA $4015
        0xa9, 0xf8, // LDA #$F8
        0x8d, 0x03, 0x40, // STA $4003
        0x60, // RTS
    ];
    let bytes = synthetic_nsf(&loop_program);
    let analysis = analyze_subsong(&bytes, Region::Ntsc, 0)?;
    check(
        is_register_write_loop(&analysis, 240),
        format!("240-tick register-write period: {analysis:?}"),
    )?;
    let write_pattern = [
        0xe6, 0x01, // INC $01, monotonically increasing counter
        0xd0, 0x02, // BNE to phase
        0xe6, 0x02, // INC $02
        0xe6, 0x00, // INC $00, repeating write phase
        0xa5, 0x00, // LDA $00
        0xc9, 120, // CMP #120
        0xd0, 0x04, // BNE to write
        0xa9, 0x00, // LDA #0
        0x85, 0x00, // STA $00
        0xa5, 0x00, // LDA $00
        0x8d, 0x00, 0x40, // STA $4000
        0x60, // RTS
    ];
    let fallback = analyze_subsong(&synthetic_nsf(&write_pattern), Region::Ntsc, 0)?;
    check(
        is_register_write_loop(&fallback, 120),
        format!("120-tick register-write fallback: {fallback:?}"),
    )?;
    let never_repeating_counter = [0xe6, 0x00, 0xd0, 0x02, 0xe6, 0x01, 0x60];
    let mut bounded_nsf = synthetic_nsf(&never_repeating_counter);
    bounded_nsf[0x6e..0x70].copy_from_slice(&u16::MAX.to_le_bytes());
    let bounded = analyze_subsong(&bounded_nsf, Region::Ntsc, 0)?;
    check(
        bounded.source == LoopAnalysisSource::Default
            && bounded.loop_start.is_none()
            && bounded.loop_end.is_none(),
        format!("15-minute analysis bound: {bounded:?}"),
    )?;
    println!(
        "11.3b analysis: 240-tick register-write period, 120-tick register-write fallback, 15-minute default bound, {analysis:?}, {fallback:?}, {bounded:?}"
    );
    Ok(())
}

/// NSFPlay-style write detection reports the earliest earlier match of the newest 30 s, so the
/// loop may span several pattern periods but must be a whole number of them.
fn is_register_write_loop(analysis: &LoopAnalysis, period: u64) -> bool {
    match (analysis.loop_start, analysis.loop_end) {
        (Some(start), Some(end)) => {
            analysis.source == LoopAnalysisSource::RegisterWrites
                && start >= 1
                && end > start
                && (end - start).is_multiple_of(period)
        }
        _ => false,
    }
}

fn synthetic_nsf(player: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0_u8; 0x80 + player.len() + 1];
    bytes[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    bytes[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x01, 0x80]);
    bytes[0x80] = 0x60;
    bytes[0x81..0x81 + player.len()].copy_from_slice(player);
    bytes
}

fn step_11_3c(examples: &[PathBuf]) -> Result<(), Error> {
    let silence_player = [
        0xe6, 0x00, // INC $00
        0xd0, 0x02, // BNE to RTS
        0xe6, 0x01, // INC $01
        0x60, // RTS
    ];
    let silence_nsf = synthetic_nsf(&silence_player);
    for action in [UnresolvedSilenceAction::End, UnresolvedSilenceAction::Loop] {
        let mut engine = ChiptuneEngine::open(
            silence_nsf.clone(),
            EngineOptions {
                unresolved_silence_action: action,
                ..EngineOptions::new(RATE)
            },
        )?;
        engine.wait_for_analysis()?;
        let analysis = engine
            .loop_analysis()
            .ok_or("silence analysis result missing")?;
        check(
            analysis.source == LoopAnalysisSource::Default
                && analysis.unresolved_silence_start == Some(0)
                && analysis.unresolved_silence_end.is_some(),
            format!("{action:?} unresolved silence: {analysis:?}"),
        )?;
        let end_tick = analysis.unresolved_silence_end.unwrap();
        let end_frames = (end_tick - engine.audio_origin_play_tick())
            * u64::from(RATE)
            * u64::from(engine.machine().play_rate_us())
            / 1_000_000;
        engine.play();
        let mut buffer = vec![0.0_f32; (end_frames as usize + 512) * 2];
        let report = engine.render_interleaved(&mut buffer)?;
        match action {
            UnresolvedSilenceAction::End => check(
                report.end_of_file
                    && engine.state() == TransportState::Stopped
                    && (report.frames_played as u64).abs_diff(end_frames) <= 4,
                format!("end action stops at the 10-second silence timeout: {report:?}"),
            )?,
            UnresolvedSilenceAction::Loop => check(
                !report.end_of_file
                    && engine.state() == TransportState::Playing
                    && engine.play_tick() < end_tick
                    && report.frames_played == buffer.len() / 2,
                "loop action restarts the subsong at the silence timeout",
            )?,
            UnresolvedSilenceAction::Continue => unreachable!(),
        }
    }

    let mut continuing = ChiptuneEngine::open(
        silence_nsf,
        EngineOptions {
            unresolved_silence_action: UnresolvedSilenceAction::Continue,
            ..EngineOptions::new(RATE)
        },
    )?;
    let timeout = 10_000_000_u64.div_ceil(u64::from(continuing.machine().play_rate_us()));
    continuing.play();
    let mut buffer = vec![0.0_f32; 482_048 * 2];
    let report = continuing.render_interleaved(&mut buffer)?;
    check(
        !report.end_of_file
            && continuing.state() == TransportState::Playing
            && continuing.play_tick() > timeout,
        format!(
            "continue action plays through unresolved silence: report={report:?}, tick={}, timeout={timeout}",
            continuing.play_tick()
        ),
    )?;

    proven_silence_loop_ends_at_start()?;
    counted_loop_plays_twice()?;
    init_is_not_audio()?;
    verify_no_fade_on_stop(examples)?;
    println!(
        "11.3c proven-silence end, unresolved-silence actions, infinite/counted/off looping, silent INIT pre-roll and no-fade stop behavior: ok"
    );
    Ok(())
}

fn proven_silence_loop_ends_at_start() -> Result<(), Error> {
    let init = [
        0xa9, 0x3f, // LDA #$3F
        0x8d, 0x00, 0x40, // STA $4000
        0xa9, 0x08, // LDA #8
        0x8d, 0x02, 0x40, // STA $4002
        0xa9, 0x01, // LDA #1
        0x8d, 0x15, 0x40, // STA $4015
        0xa9, 0xf8, // LDA #$F8
        0x8d, 0x03, 0x40, // STA $4003
        0x60, // RTS
    ];
    let play = [
        0xe6, 0x00, // INC $00
        0xa5, 0x00, // LDA $00
        0xc9, 0x01, // CMP #1
        0xf0, 0x0f, // BEQ to RTS: keep the first PLAY audible
        0xc9, 0x02, // CMP #2
        0xd0, 0x05, // BNE to disable
        0xa9, 0x40, // LDA #$40
        0x8d, 0x17, 0x40, // STA $4017: make the transition write unique
        0xa9, 0x00, // LDA #0
        0x8d, 0x15, 0x40, // STA $4015: silence the APU
        0x60, // RTS
        0x60, // RTS
    ];
    let mut bytes = synthetic_nsf(&[init.as_slice(), play.as_slice()].concat());
    bytes[0x0a..0x0c].copy_from_slice(&0x8001_u16.to_le_bytes());
    bytes[0x0c..0x0e].copy_from_slice(&0x8016_u16.to_le_bytes());
    let mut options = EngineOptions::new(RATE);
    options.loop_state = flutz_format_nsf::ResolvedLoopState::Infinite;
    let mut engine = ChiptuneEngine::open(bytes, options)?;
    engine.wait_for_analysis()?;
    let analysis = engine
        .loop_analysis()
        .ok_or("proven-silence analysis result missing")?;
    check(
        analysis.proven_silence_end
            && analysis.proven_silence_start == Some(2)
            && analysis.loop_start.is_some_and(|start| start >= 2)
            && engine.resolved_length().play_ticks.0 == 1
            && engine.resolved_length().source == LengthResolution::Analysis,
        format!(
            "repeating silent ending: {analysis:?}, {:?}",
            engine.resolved_length()
        ),
    )?;
    let expected_frames = u64::from(RATE) * u64::from(engine.machine().play_rate_us()) / 1_000_000;
    engine.play();
    let mut output = vec![0.0_f32; (expected_frames as usize + 512) * 2];
    let report = engine.render_interleaved(&mut output)?;
    check(
        report.end_of_file
            && engine.state() == TransportState::Stopped
            && (report.frames_played as u64).abs_diff(expected_frames) <= 2
            && output[..report.frames_played * 2]
                .iter()
                .any(|&sample| sample != 0.0),
        format!("proven-silence loop stops at s: {report:?}"),
    )?;
    Ok(())
}

/// INIT runs on the hardware before audio frame 0, which is the first PLAY deadline after
/// INIT returns; an INIT that never returns starts audio after the one-second bound.
fn init_is_not_audio() -> Result<(), Error> {
    let long_init = [
        0x60, // PLAY at $8001: RTS
        0xa2, 0x00, // INIT at $8002: LDX #0
        0xa0, 0x00, // LDY #0
        0x88, // DEY
        0xd0, 0xfd, // BNE DEY
        0xca, // DEX
        0xd0, 0xfa, // BNE DEY
        0x60, // RTS
    ];
    let mut bytes = synthetic_nsf(&long_init);
    bytes[0x0a..0x0c].copy_from_slice(&0x8002_u16.to_le_bytes());
    let mut engine = ChiptuneEngine::open(bytes, EngineOptions::new(RATE))?;
    check(
        engine.position_frames() == 0
            && engine.audio_origin_play_tick() == 1
            && engine.play_tick() == 1
            && engine.machine().cpu_cycles() > 320_000,
        format!(
            "long INIT ends before audio frame 0 at the first PLAY: tick {}, cycles {}",
            engine.play_tick(),
            engine.machine().cpu_cycles()
        ),
    )?;
    let period = u64::from(engine.machine().play_rate_us());
    let frames = 21 * period * u64::from(RATE) / 2_000_000;
    engine.play();
    let mut buffer = vec![0.0_f32; frames as usize * 2];
    let report = engine.render_interleaved(&mut buffer)?;
    check(
        report.frames_played == frames as usize && engine.play_tick() == 11,
        format!(
            "10.5 play periods after the first PLAY reach play tick 11, got {}",
            engine.play_tick()
        ),
    )?;

    let endless_init = [
        0x60, // PLAY at $8001: RTS
        0x4c, 0x02, 0x80, // INIT at $8002: JMP $8002
    ];
    let mut bytes = synthetic_nsf(&endless_init);
    bytes[0x0a..0x0c].copy_from_slice(&0x8002_u16.to_le_bytes());
    let mut engine = ChiptuneEngine::open(bytes, EngineOptions::new(RATE))?;
    // One second of NTSC CPU cycles, after the startup profile's register writes.
    let one_second = 1_789_772_u64;
    check(
        engine.position_frames() == 0
            && engine.audio_origin_play_tick() == 0
            && (one_second..one_second + 64).contains(&engine.machine().cpu_cycles()),
        format!(
            "endless INIT starts audio after one second: cycles {}",
            engine.machine().cpu_cycles()
        ),
    )?;
    engine.play();
    let mut buffer = vec![0.0_f32; BLOCK_FRAMES * 2];
    let report = engine.render_interleaved(&mut buffer)?;
    check(
        report.frames_played == BLOCK_FRAMES && engine.position_frames() == BLOCK_FRAMES as u64,
        "endless INIT still renders",
    )?;
    Ok(())
}

fn counted_loop_plays_twice() -> Result<(), Error> {
    let write_pattern = [
        0xe6, 0x01, // INC $01
        0xd0, 0x02, // BNE to phase
        0xe6, 0x02, // INC $02
        0xe6, 0x00, // INC $00
        0xa5, 0x00, // LDA $00
        0xc9, 120, // CMP #120
        0xd0, 0x04, // BNE to write
        0xa9, 0x00, // LDA #0
        0x85, 0x00, // STA $00
        0xa5, 0x00, // LDA $00
        0x8d, 0x00, 0x40, // STA $4000: vary pulse control across the 120-tick cycle
        0xa9, 0x08, // LDA #8
        0x8d, 0x02, 0x40, // STA $4002
        0xa9, 0xf8, // LDA #$F8
        0x8d, 0x03, 0x40, // STA $4003
        0xa9, 0x01, // LDA #1
        0x8d, 0x15, 0x40, // STA $4015
        0x60, // RTS
    ];
    let source = synthetic_nsf(&write_pattern);
    let render_with_loop = |loop_state: flutz_format_nsf::ResolvedLoopState,
                            count: u64|
     -> Result<(u64, u64, u64, u64), Error> {
        let mut options = EngineOptions::new(RATE);
        options.loop_state = loop_state;
        options.loop_count = count;
        let mut engine = ChiptuneEngine::open(source.clone(), options)?;
        engine.wait_for_analysis()?;
        let analysis = engine
            .loop_analysis()
            .ok_or("counted-loop analysis result missing")?;
        let (start, end) = (
            analysis.loop_start.ok_or("loop start missing")?,
            analysis.loop_end.ok_or("loop end missing")?,
        );
        let period = u64::from(engine.machine().play_rate_us());
        engine.play();
        let mut output = vec![0.0_f32; 4096 * 2];
        let mut total_frames = 0_u64;
        for _ in 0..500 {
            let report = engine.render_interleaved(&mut output)?;
            total_frames += report.frames_played as u64;
            if report.end_of_file {
                return Ok((start, end, period, total_frames));
            }
        }
        Err(format!("count-{count} playback did not end").into())
    };
    let (start, end, period, one_pass) =
        render_with_loop(flutz_format_nsf::ResolvedLoopState::Counted, 1)?;
    check(
        start >= 1 && end > start && (end - start).is_multiple_of(120),
        format!("counted-loop period is {start}..{end}"),
    )?;
    let ticks_frames = |ticks: u64| ticks * period * u64::from(RATE) / 1_000_000;
    let nominal_pass = ticks_frames(end - 1);
    check(
        one_pass.abs_diff(nominal_pass) <= 2,
        format!("one loop pass was {one_pass} frames, nominal {nominal_pass}"),
    )?;
    let (_, _, _, two_passes) = render_with_loop(flutz_format_nsf::ResolvedLoopState::Counted, 2)?;
    check(
        two_passes
            .saturating_sub(one_pass)
            .abs_diff(ticks_frames(end - start))
            <= 2,
        format!("count-2 output was {two_passes} frames, one pass {one_pass}"),
    )?;
    let (_, _, _, loop_off_frames) = render_with_loop(flutz_format_nsf::ResolvedLoopState::Off, 2)?;
    check(
        loop_off_frames == one_pass,
        format!("loop OFF rendered {loop_off_frames} frames, one pass {one_pass}"),
    )?;

    let mut infinite_options = EngineOptions::new(RATE);
    infinite_options.loop_state = flutz_format_nsf::ResolvedLoopState::Infinite;
    infinite_options.loop_count = 1;
    let mut infinite = ChiptuneEngine::open(source, infinite_options)?;
    infinite.wait_for_analysis()?;
    infinite.play();
    let requested = one_pass as usize * 3 + 1024;
    let mut output = vec![0.0_f32; requested * 2];
    let report = infinite.render_interleaved(&mut output)?;
    check(
        !report.end_of_file
            && report.frames_played == requested
            && infinite.state() == TransportState::Playing,
        format!("loop INFINITE continues through three passes: {report:?}"),
    )?;
    Ok(())
}

fn verify_no_fade_on_stop(examples: &[PathBuf]) -> Result<(), Error> {
    let path = find(examples, "Dr. Mario")?;
    let file_bytes = bytes(path)?;
    let file = nsf_format::parse(&file_bytes)?;
    let final_song = file.header().songs - 1;
    let mut short = ChiptuneEngine::open(file_bytes.clone(), options(RenderMode::Enhanced, 100))?;
    short.select_subsong(final_song)?;
    let mut reference = ChiptuneEngine::open(file_bytes, options(RenderMode::Enhanced, 1_000))?;
    reference.select_subsong(final_song)?;
    short.play();
    reference.play();
    let frames = (100 * u64::from(RATE) / 1000) as usize;
    let mut short_output = vec![0.0_f32; frames * 2];
    let mut reference_output = vec![0.0_f32; frames * 2];
    let short_report = short.render_interleaved(&mut short_output)?;
    let reference_report = reference.render_interleaved(&mut reference_output)?;
    check(
        short_report.frames_played == frames && reference_report.frames_played == frames,
        "both real-NSF renders cover the same pre-stop interval",
    )?;
    let tail_start = frames.saturating_sub(256) * 2;
    check(
        short_output[tail_start..] == reference_output[tail_start..],
        "real NSF final samples match uninterrupted playback (no fade)",
    )?;
    let mut silence = vec![1.0_f32; 2];
    let stopped = short.render_interleaved(&mut silence)?;
    check(
        stopped.end_of_file && silence.iter().all(|&sample| sample == 0.0),
        "real NSF signals end after its unattenuated final sample",
    )?;
    Ok(())
}

// ---------------------------------------------------------------- 11.1

fn step_11_1(examples: &[PathBuf]) -> Result<(), Error> {
    order_non_one_start(examples)?;
    order_start_one(examples)?;
    select_subsong(examples)?;
    pause_resume_identical(examples)?;
    stop_returns_to_start(examples)?;
    Ok(())
}

/// TMNT II starts at subsong 96 (header byte), zero-based 95, of 120. Playback must go
/// 95, 96, ..., 119, then signal end of file without wrapping.
fn order_non_one_start(examples: &[PathBuf]) -> Result<(), Error> {
    let path = find(examples, "Teenage Mutant Ninja Turtles II -")?;
    const LENGTH_MS: u64 = 20;
    let engine = ChiptuneEngine::open(bytes(path)?, options(RenderMode::Enhanced, LENGTH_MS))?;
    check(
        engine.current_subsong() == 95,
        "TMNT II loads at subsong 95",
    )?;
    let order: Vec<u8> = engine.order().iter().collect();
    check(
        order == (95..120).collect::<Vec<u8>>(),
        format!("order {order:?}"),
    )?;
    check(engine.state() == TransportState::Stopped, "opens stopped")?;

    let per_song = (LENGTH_MS * u64::from(RATE) / 1000) as usize;
    // 256-frame calls never span two 960-frame subsongs, so every start is reported by number;
    // 1,024-frame calls can span two and must still count both.
    for frames in [256, BLOCK_FRAMES] {
        let mut engine =
            ChiptuneEngine::open(bytes(path)?, options(RenderMode::Enhanced, LENGTH_MS))?;
        engine.play();
        let mut started = Vec::new();
        let mut started_count = 0;
        let mut played = 0_usize;
        let mut buffer = vec![0.0_f32; frames * 2];
        let mut end_of_file = false;
        for _ in 0..10_000 {
            let report = engine.render_interleaved(&mut buffer)?;
            played += report.frames_played;
            started.extend(report.subsong_started);
            started_count += report.subsongs_started;
            if report.end_of_file {
                end_of_file = true;
                check(
                    buffer[report.frames_played * 2..].iter().all(|&s| s == 0.0),
                    "silence after end of file",
                )?;
                break;
            }
        }
        check(end_of_file, "end of file signalled")?;
        check(
            started_count == 24,
            format!("{started_count} subsong starts"),
        )?;
        if frames < per_song {
            check(
                started == (96..120).collect::<Vec<u8>>(),
                format!("subsongs started {started:?}"),
            )?;
        }
        check(
            played == per_song * 25,
            format!("played {played} frames, expected {}", per_song * 25),
        )?;
        check(
            engine.state() == TransportState::Stopped && engine.current_subsong() == 95,
            "stopped at the first subsong after end of file",
        )?;
        buffer.fill(1.0);
        let report = engine.render_interleaved(&mut buffer)?;
        check(
            report.frames_played == 0 && buffer.iter().all(|&s| s == 0.0),
            "stopped engine writes silence",
        )?;
    }
    println!(
        "11.1 order-non-one-start: 95..=119 then end of file (no wrap), {per_song} frames each, 256- and 1024-frame calls, ok"
    );
    Ok(())
}

fn order_start_one(examples: &[PathBuf]) -> Result<(), Error> {
    let path = find(examples, "Tetris")?;
    let file_bytes = bytes(path)?;
    let header = nsf_format::parse(&file_bytes)?.header().clone();
    let order = SubsongOrder::new(header.songs, header.starting_song);
    check(
        order.first() == 0 && order.iter().count() == 31 && order.next(30).is_none(),
        "Tetris order is 0..31 with no wrap",
    )?;
    check(
        SubsongOrder::new(5, 9).first() == 0,
        "out-of-range starting song falls back to 0",
    )?;
    println!("11.1 order-start-one: Tetris 0..=30, no wrap; bad start falls back to 0, ok");
    Ok(())
}

fn select_subsong(examples: &[PathBuf]) -> Result<(), Error> {
    let path = find(examples, "Teenage Mutant Ninja Turtles II -")?;
    let mut engine = ChiptuneEngine::open(bytes(path)?, options(RenderMode::Authentic, 20))?;
    engine.select_subsong(3)?;
    check(engine.current_subsong() == 3, "selected subsong 3")?;
    check(
        engine.select_subsong(120).is_err(),
        "subsong 120 of 120 is rejected",
    )?;
    engine.play();
    let mut buffer = vec![0.0_f32; BLOCK_FRAMES * 2];
    let report = engine.render_interleaved(&mut buffer)?;
    check(
        report.subsong_started == Some(4),
        format!("after subsong 3 comes 4, got {:?}", report.subsong_started),
    )?;
    println!("11.1 select-subsong: select 3 then numeric order continues at 4; 120 rejected, ok");
    Ok(())
}

/// Same block sizes with and without a pause; the played samples must be identical.
fn pause_resume_identical(examples: &[PathBuf]) -> Result<(), Error> {
    const BLOCKS: usize = 40;
    const PAUSE_AFTER: usize = 13;
    const PAUSED_BLOCKS: usize = 7;
    for mode in [RenderMode::Enhanced, RenderMode::Authentic] {
        for path in [find(examples, "Dr. Mario")?, find(examples, "Mega Man 2")?] {
            let file_bytes = bytes(path)?;
            let mut straight = ChiptuneEngine::open(file_bytes.clone(), options(mode, 150_000))?;
            straight.play();
            let mut expected = Vec::new();
            let mut buffer = vec![0.0_f32; BLOCK_FRAMES * 2];
            for _ in 0..BLOCKS {
                straight.render_interleaved(&mut buffer)?;
                expected.extend_from_slice(&buffer);
            }

            let mut paused = ChiptuneEngine::open(file_bytes, options(mode, 150_000))?;
            paused.play();
            let mut actual = Vec::new();
            for block in 0..BLOCKS {
                if block == PAUSE_AFTER {
                    paused.pause();
                    let tick = paused.play_tick();
                    let frames = paused.position_frames();
                    for _ in 0..PAUSED_BLOCKS {
                        buffer.fill(1.0);
                        let report = paused.render_interleaved(&mut buffer)?;
                        check(
                            report.frames_played == 0 && buffer.iter().all(|&s| s == 0.0),
                            "paused engine writes silence",
                        )?;
                    }
                    check(
                        paused.play_tick() == tick && paused.position_frames() == frames,
                        "pause holds the position",
                    )?;
                    check(paused.state() == TransportState::Paused, "paused state")?;
                    paused.play();
                }
                paused.render_interleaved(&mut buffer)?;
                actual.extend_from_slice(&buffer);
            }
            check(
                expected.iter().any(|&s| s != 0.0),
                format!("{}: render is not silent", name(path)),
            )?;
            check(
                actual == expected,
                format!("{} {mode:?}: pause/resume changed samples", name(path)),
            )?;
        }
    }
    println!(
        "11.1 pause-resume-identical: Dr. Mario and Mega Man 2, both modes, {BLOCKS} x {BLOCK_FRAMES} frames with a {PAUSED_BLOCKS}-block pause, sample-identical, ok"
    );
    Ok(())
}

fn stop_returns_to_start(examples: &[PathBuf]) -> Result<(), Error> {
    let path = find(examples, "Mega Man 2")?;
    let file_bytes = bytes(path)?;
    let mut buffer = vec![0.0_f32; BLOCK_FRAMES * 2];
    let mut fresh =
        ChiptuneEngine::open(file_bytes.clone(), options(RenderMode::Enhanced, 150_000))?;
    fresh.play();
    let mut expected = Vec::new();
    for _ in 0..8 {
        fresh.render_interleaved(&mut buffer)?;
        expected.extend_from_slice(&buffer);
    }
    let mut engine = ChiptuneEngine::open(file_bytes, options(RenderMode::Enhanced, 150_000))?;
    engine.play();
    for _ in 0..20 {
        engine.render_interleaved(&mut buffer)?;
    }
    engine.stop()?;
    check(
        engine.state() == TransportState::Stopped
            && engine.play_tick() == engine.audio_origin_play_tick()
            && engine.position_frames() == 0,
        "stop returns to the start",
    )?;
    engine.play();
    let mut actual = Vec::new();
    for _ in 0..8 {
        engine.render_interleaved(&mut buffer)?;
        actual.extend_from_slice(&buffer);
    }
    check(actual == expected, "play after stop equals a fresh start")?;
    println!("11.1 stop-returns-to-start: play after stop equals a fresh start, ok");
    Ok(())
}

// ---------------------------------------------------------------- 11.2

fn state_hash(machine: &NsfMachine) -> u64 {
    let mut hasher = DefaultHasher::new();
    machine.state_hash(&mut hasher);
    hasher.finish()
}

/// Clocks one CPU cycle at a time until `target` play ticks have started.
fn run_to_play_tick(
    machine: &mut NsfMachine,
    sink: &mut BoundedEventBuffer,
    target: u64,
    mut trace: Option<&mut Vec<TimedAudioEvent>>,
) -> Result<u64, Error> {
    let mut cycles = 0_u64;
    while machine.play_ticks_started() < target {
        machine.clock_cpu_cycle(sink)?;
        match trace.as_deref_mut() {
            Some(trace) => trace.extend(sink.drain()),
            None => sink.clear(),
        }
        cycles += 1;
        if cycles > 2_000_000_000 {
            return Err("play schedule stalled".into());
        }
    }
    Ok(cycles)
}

fn step_11_2(examples: &[PathBuf]) -> Result<(), Error> {
    for path in examples {
        let file_bytes = bytes(path)?;
        let file = nsf_format::parse(&file_bytes)?;
        let song = SubsongOrder::new(file.header().songs, file.header().starting_song).first();

        // Unseeked reference: play tick 1,234, then the event trace of the next 120 ticks.
        let mut reference = NsfMachine::new(&file, Region::Ntsc)?;
        let mut sink = BoundedEventBuffer::with_capacity(MAX_EVENTS_PER_CPU_CYCLE * 4);
        reference.start_track(&file, song, &mut sink)?;
        sink.clear();
        run_to_play_tick(&mut reference, &mut sink, SEEK_TARGET, None)?;
        let reference_hash = state_hash(&reference);
        let mut reference_trace = Vec::new();
        run_to_play_tick(
            &mut reference,
            &mut sink,
            SEEK_TARGET + TRACE_PLAY_TICKS,
            Some(&mut reference_trace),
        )?;

        // Seek from init on the worker path; restore into a fresh machine.
        let from_init = seek_checkpoint(&file_bytes, Region::Ntsc, song, SEEK_TARGET, None)?;
        let passed: Vec<u64> = from_init.passed.iter().map(|(tick, _)| *tick).collect();
        check(
            passed == [0, CHECKPOINT_INTERVAL, 2 * CHECKPOINT_INTERVAL],
            format!("{}: checkpoints passed {passed:?}", name(path)),
        )?;
        let mut seeked = NsfMachine::new(&file, Region::Ntsc)?;
        seeked.restore(&from_init.checkpoint, &mut sink)?;
        sink.clear();
        check(
            seeked.play_ticks_started() == SEEK_TARGET,
            format!("{}: lands on play tick {SEEK_TARGET}", name(path)),
        )?;
        check(
            state_hash(&seeked) == reference_hash,
            format!("{}: seek-from-init hash", name(path)),
        )?;
        let mut seeked_trace = Vec::new();
        run_to_play_tick(
            &mut seeked,
            &mut sink,
            SEEK_TARGET + TRACE_PLAY_TICKS,
            Some(&mut seeked_trace),
        )?;
        check(
            !reference_trace.is_empty() && seeked_trace == reference_trace,
            format!("{}: post-seek event trace differs", name(path)),
        )?;

        // Seek from the cached play-tick-600 checkpoint.
        let (_, checkpoint_600) = &from_init.passed[1];
        let from_checkpoint = seek_checkpoint(
            &file_bytes,
            Region::Ntsc,
            song,
            SEEK_TARGET,
            Some(checkpoint_600),
        )?;
        check(
            from_checkpoint.checkpoint == from_init.checkpoint,
            format!("{}: checkpoint vs init seek state", name(path)),
        )?;
        let mut from_cp = NsfMachine::new(&file, Region::Ntsc)?;
        from_cp.restore(&from_checkpoint.checkpoint, &mut sink)?;
        sink.clear();
        check(
            state_hash(&from_cp) == reference_hash,
            format!("{}: seek-from-checkpoint hash", name(path)),
        )?;

        // The engine: worker-thread seek, renderer resync, playback continues.
        for mode in [RenderMode::Enhanced, RenderMode::Authentic] {
            let mut engine = ChiptuneEngine::open(file_bytes.clone(), options(mode, 150_000))?;
            engine.play();
            let mut buffer = vec![0.0_f32; BLOCK_FRAMES * 2];
            engine.render_interleaved(&mut buffer)?;
            engine.seek_to_play_tick(SEEK_TARGET);
            let pending = engine.pending_seek();
            engine.wait_for_seek()?;
            check(
                engine.play_tick() == SEEK_TARGET && state_hash(engine.machine()) == reference_hash,
                format!(
                    "{} {mode:?}: engine seek lands on {SEEK_TARGET}",
                    name(path)
                ),
            )?;
            check(
                pending == Some((SEEK_TARGET, engine.position_frames()))
                    && engine.pending_seek().is_none(),
                format!(
                    "{} {mode:?}: pending seek reports its target {pending:?}",
                    name(path)
                ),
            )?;
            let cached: Vec<u64> = engine.checkpoints().play_ticks().collect();
            check(
                cached == [0, CHECKPOINT_INTERVAL, 2 * CHECKPOINT_INTERVAL],
                format!("{} {mode:?}: cache {cached:?}", name(path)),
            )?;
            let start_frame = engine.position_frames();
            let mut peak = 0.0_f32;
            for _ in 0..47 {
                let report = engine.render_interleaved(&mut buffer)?;
                check(report.frames_played == BLOCK_FRAMES, "plays after seek")?;
                peak = buffer.iter().fold(peak, |p, s| p.max(s.abs()));
                check(buffer.iter().all(|s| s.is_finite()), "finite output")?;
            }
            check(
                engine.position_frames() == start_frame + 47 * BLOCK_FRAMES as u64,
                "frame position advances from the seek point",
            )?;
            check(
                peak > 0.0,
                format!("{} {mode:?}: audible after seek", name(path)),
            )?;

            // Backward seek uses the cache (1,200) and lands on the same state.
            engine.seek_to_play_tick(SEEK_TARGET);
            engine.wait_for_seek()?;
            check(
                engine.play_tick() == SEEK_TARGET && state_hash(engine.machine()) == reference_hash,
                format!("{} {mode:?}: backward seek from cache", name(path)),
            )?;
        }
        println!(
            "11.2 seek {}: tick {SEEK_TARGET} reached, {} trace events equal, init = checkpoint-600 hash, engine both modes ok",
            name(path),
            reference_trace.len()
        );
    }
    Ok(())
}
