//! Gapless track transitions through the controller's public API, rendered offline through the
//! same output router the device callback uses (no device is opened).
//!
//! Chain: decoded → decoded → MIDI → NSF → decoded, then a manual skip to a staged track.
//! Checks per handoff: the staged track takes over inside the block where the active one ends,
//! a decoded track's handoff lands exactly on its resampled end
//! (`ceil(remaining_source_frames × session_rate / source_rate)`), adopting keeps the output
//! clock running, an adopted decoded stream never misses its cache, and the device stays closed.

use std::{
    env, fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use flutz_app::{
    app::{DatStartupSummary, SoundFontCatalogEntry},
    app_format_registry, dat_startup_summary_for_data_dir,
    playback::{
        AudioBackend, ChiptuneLoopDefaults, ChiptuneLoopStyle, ChiptuneOpenDefaults,
        OutputHandoff, PlaybackController,
    },
};
use flutz_audio_sdl3::AudioDeviceFormat;
use flutz_formats::DecodedAudioStreamSource;

#[cfg(feature = "jemalloc-memory")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const SESSION_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 1_024;
/// How far before its end a decoded track is positioned before the handoff.
const DECODED_TAIL_SECONDS: f64 = 0.5;
/// Stands in for the playlist lead time so a staged stream's cache fills before the handoff.
const STAGE_LEAD: Duration = Duration::from_millis(1_000);
/// Upper bound on rendered audio while waiting for a track to end.
const MAX_WAIT_SECONDS: u64 = 600;
const DEFAULT_OUTPUT: &str = "_local/runtime-tests/gapless-transition/gapless-transition-probe.txt";

struct Args {
    decoded_a: PathBuf,
    decoded_b: PathBuf,
    midi: PathBuf,
    nsf: PathBuf,
    data_dir: PathBuf,
    output: PathBuf,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = Self {
            decoded_a: PathBuf::from("encoded-audio/mp3-44100-stereo.mp3"),
            decoded_b: PathBuf::from("encoded-audio/memory-test.m4a"),
            midi: PathBuf::from(
                "MIDI Files/Covers/Games/Super Mario Bros. 3 - Koji Kondo - Fortress (Mark Jansen).mid",
            ),
            nsf: PathBuf::from(
                "_local/nsf-examples/Dr. Mario (1990-07-27)(Nintendo R&D1)(Nintendo).nsf",
            ),
            data_dir: PathBuf::from("drops/flutzplayer/data"),
            output: PathBuf::from(DEFAULT_OUTPUT),
        };
        let mut iter = env::args().skip(1);
        while let Some(flag) = iter.next() {
            let value = iter
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| format!("{flag} needs a value"))?;
            match flag.as_str() {
                "--decoded-a" => args.decoded_a = value,
                "--decoded-b" => args.decoded_b = value,
                "--midi" => args.midi = value,
                "--nsf" => args.nsf = value,
                "--data-dir" => args.data_dir = value,
                "--output" => args.output = value,
                _ => return Err(format!("unknown argument {flag}")),
            }
        }
        Ok(args)
    }
}

struct Probe {
    playback: PlaybackController,
    lines: Vec<String>,
    handoffs: u64,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse()?;
    let catalog = soundfont_catalog(&args.data_dir)?;
    let mut playback =
        PlaybackController::new(args.data_dir.clone(), catalog, AudioBackend::Sdl3, false, false);
    playback.set_session_format(AudioDeviceFormat {
        sample_rate: SESSION_RATE,
        channels: 2,
    })?;
    // Short, non-looping chiptune subsongs so the NSF ends in bounded time.
    playback.set_chiptune_loop_defaults(ChiptuneLoopDefaults {
        style: ChiptuneLoopStyle::None,
        iterations: 1,
        silence_timeout_ms: 2_000,
    });
    playback.set_chiptune_open_defaults(ChiptuneOpenDefaults {
        track_length_ms: 3_000,
        ..ChiptuneOpenDefaults::default()
    });
    let mut probe = Probe {
        playback,
        lines: Vec::new(),
        handoffs: 0,
    };

    // decoded A → decoded B
    probe
        .playback
        .load_decoded_audio_stream(
            args.decoded_a.clone(),
            decoded_id(&args.decoded_a)?.0,
            decoded_id(&args.decoded_a)?.1,
            DecodedAudioStreamSource::Path(args.decoded_a.clone()),
            None,
        )?;
    let expected = probe.position_decoded_tail()?;
    probe.playback.start_offline()?;
    probe.stage_decoded(&args.decoded_b)?;
    probe.transition("decoded_to_decoded", &args.decoded_b, Some(expected))?;
    probe.require_no_stream_misses("decoded_b_after_adopt")?;

    // decoded B → MIDI
    let expected = probe.position_decoded_tail()?;
    probe.playback.stage_midi_bytes(
        args.midi.clone(),
        fs::read(&args.midi)?,
        args.midi.display().to_string(),
        &[],
    )?;
    probe.transition("decoded_to_midi", &args.midi, Some(expected))?;

    // MIDI → NSF
    probe.playback.set_loop_enabled(false)?;
    probe.playback.seek_transport_fraction(0.97)?;
    probe.playback.stage_chiptune(
        args.nsf.clone(),
        "nsf",
        "NSF",
        fs::read(&args.nsf)?,
    )?;
    probe.transition("midi_to_nsf", &args.nsf, None)?;

    // NSF (last subsong) → decoded A
    let songs = probe
        .playback
        .chiptune_transport_metadata()
        .ok_or("chiptune metadata missing after adopt")?
        .songs;
    probe.playback.chiptune_select_subsong(songs.saturating_sub(1))?;
    if !probe.playback.playback_active() {
        probe.playback.start_offline()?;
    }
    probe.stage_decoded(&args.decoded_a)?;
    probe.transition("nsf_to_decoded", &args.decoded_a, None)?;
    probe.require_no_stream_misses("decoded_a_after_adopt")?;

    // Manual skip: adopt a staged track before the active one ends.
    probe.stage_decoded(&args.decoded_b)?;
    let summary = probe
        .playback
        .adopt_staged(&args.decoded_b)
        .ok_or("manual skip did not adopt the staged track")?;
    require(
        probe.playback.output_frame_clock() == 0,
        "manual skip resets the output clock",
    )?;
    probe.render_seconds(0.5)?;
    require(
        probe.playback.output_handoff_count() == probe.handoffs,
        "manual skip is not counted as a handoff",
    )?;
    probe.require_playing_path(&args.decoded_b)?;
    probe.require_no_stream_misses("manual_skip_after_adopt")?;
    probe.line(format!("case=manual_skip summary=\"{summary}\" status=ok"));

    // A normal load drops a waiting stage.
    probe.stage_decoded(&args.decoded_a)?;
    probe.playback.load_decoded_audio_stream(
        args.decoded_b.clone(),
        decoded_id(&args.decoded_b)?.0,
        decoded_id(&args.decoded_b)?.1,
        DecodedAudioStreamSource::Path(args.decoded_b.clone()),
        None,
    )?;
    require(
        probe.playback.staged_path().is_none(),
        "a normal load unstages the waiting track",
    )?;
    probe.line("case=load_unstages status=ok".to_owned());

    require(
        !probe.playback.audio_output_open(),
        "no audio device was opened",
    )?;
    probe.line("gapless_transition_probe status=ok".to_owned());
    if let Some(parent) = args.output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.output, probe.lines.join("\n") + "\n")?;
    Ok(())
}

impl Probe {
    fn line(&mut self, line: String) {
        println!("{line}");
        self.lines.push(line);
    }

    /// Seeks the loaded decoded track to its last half second; returns the expected session
    /// frame of its end on the (seek-reset) output clock.
    fn position_decoded_tail(&mut self) -> Result<u64, Box<dyn std::error::Error>> {
        let metadata = self
            .playback
            .decoded_transport_metadata()
            .ok_or("decoded metadata missing")?;
        let tail = (DECODED_TAIL_SECONDS * f64::from(metadata.sample_rate)) as u64;
        let start = metadata.frame_length.saturating_sub(tail);
        self.playback.seek_transport_tick(start)?;
        if !self
            .playback
            .wait_for_decoded_stream_cache(Duration::from_secs(10))
        {
            return Err("decoded tail cache did not warm".into());
        }
        let remaining = metadata.frame_length - start;
        let session_frames = if metadata.sample_rate == SESSION_RATE {
            remaining
        } else {
            (remaining * u64::from(SESSION_RATE)).div_ceil(u64::from(metadata.sample_rate))
        };
        Ok(session_frames)
    }

    fn stage_decoded(&mut self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let (id, name) = decoded_id(path)?;
        self.playback.stage_decoded_audio_stream(
            path.to_owned(),
            id,
            name,
            DecodedAudioStreamSource::Path(path.to_owned()),
            None,
        )?;
        thread::sleep(STAGE_LEAD);
        Ok(())
    }

    fn transition(
        &mut self,
        label: &str,
        next: &Path,
        expected_frame: Option<u64>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        require(
            self.playback.staged_path() == Some(next),
            &format!("{label}: next track is staged"),
        )?;
        let handoff = self.render_until_handoff()?;
        require(handoff.key == next, &format!("{label}: handoff is to the staged track"))?;
        if let Some(expected) = expected_frame {
            require(
                handoff.output_frame == expected,
                &format!(
                    "{label}: handoff at frame {} equals the resampled end {expected}",
                    handoff.output_frame
                ),
            )?;
        }
        let summary = self
            .playback
            .adopt_staged(next)
            .ok_or_else(|| format!("{label}: adopt after handoff failed"))?;
        let clock = self.playback.output_frame_clock();
        require(
            clock >= handoff.output_frame,
            &format!("{label}: adopting after a handoff keeps the output clock"),
        )?;
        require(
            self.playback.pending_output_handoff().is_none(),
            &format!("{label}: adopt consumes the handoff"),
        )?;
        self.render_seconds(0.25)?;
        require(
            self.playback.playback_active(),
            &format!("{label}: adopted track is playing"),
        )?;
        self.line(format!(
            "case={label} handoff_frame={} expected_frame={} summary=\"{summary}\" status=ok",
            handoff.output_frame,
            expected_frame.map_or_else(|| "n/a".to_owned(), |frame| frame.to_string()),
        ));
        Ok(())
    }

    fn render_until_handoff(&mut self) -> Result<OutputHandoff, Box<dyn std::error::Error>> {
        let mut block = vec![0.0f32; BLOCK_FRAMES * 2];
        let max_blocks = MAX_WAIT_SECONDS * u64::from(SESSION_RATE) / BLOCK_FRAMES as u64;
        for _ in 0..max_blocks {
            self.playback.render_output_offline(&mut block)?;
            if self.playback.output_handoff_count() > self.handoffs {
                self.handoffs = self.playback.output_handoff_count();
                return self
                    .playback
                    .pending_output_handoff()
                    .ok_or_else(|| "handoff counted without a pending handoff".into());
            }
        }
        Err("active track did not end within the render limit".into())
    }

    fn render_seconds(&mut self, seconds: f64) -> Result<(), Box<dyn std::error::Error>> {
        let mut block = vec![0.0f32; BLOCK_FRAMES * 2];
        let blocks = (seconds * f64::from(SESSION_RATE) / BLOCK_FRAMES as f64).ceil() as usize;
        for _ in 0..blocks {
            self.playback.render_output_offline(&mut block)?;
        }
        Ok(())
    }

    fn require_no_stream_misses(&mut self, label: &str) -> Result<(), Box<dyn std::error::Error>> {
        let misses = self
            .playback
            .decoded_stream_miss_frames()
            .ok_or_else(|| format!("{label}: no decoded track loaded"))?;
        require(misses == 0, &format!("{label}: {misses} stream miss frames"))?;
        self.line(format!("case={label} stream_miss_frames=0 status=ok"));
        Ok(())
    }

    fn require_playing_path(&self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let metadata = self
            .playback
            .decoded_transport_metadata()
            .ok_or("decoded metadata missing")?;
        require(metadata.path == path, "the adopted track is the loaded content")
    }
}

fn decoded_id(path: &Path) -> Result<(String, String), Box<dyn std::error::Error>> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or("decoded input has no extension")?
        .to_ascii_lowercase();
    let registry = app_format_registry();
    let descriptor = registry
        .find_by_extension(&extension)
        .ok_or("decoded input extension is not registered")?;
    Ok((descriptor.id.to_string(), descriptor.friendly_name.to_string()))
}

fn require(condition: bool, message: &str) -> Result<(), Box<dyn std::error::Error>> {
    if condition {
        Ok(())
    } else {
        Err(format!("check failed: {message}").into())
    }
}

fn soundfont_catalog(
    data_dir: &Path,
) -> Result<Vec<SoundFontCatalogEntry>, Box<dyn std::error::Error>> {
    match dat_startup_summary_for_data_dir(&data_dir.to_path_buf())? {
        DatStartupSummary::Available { soundfonts, .. } => Ok(soundfonts),
        DatStartupSummary::Unavailable(error) => Err(error.into()),
    }
}
