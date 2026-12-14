use flutz_chiptune::{
    BoardProfile, ChannelId, ChannelState, ChipId, ChiptuneEngine, ChiptuneMixerConfig,
    EngineOptions, MasterDefaults, Region, RenderMode, ResolvedLoopState, ShapeEvent,
    TransportState,
};
use flutz_formats::TrackMetadata;
use std::sync::{MutexGuard, PoisonError, TryLockError};

use super::*;

/// Channel-state records kept for the audible-frame lookup; each covers one audio callback.
const CHANNEL_HISTORY_ENTRIES: usize = 1024;

/// Last engine values the UI read. UI queries use `try_lock` so they never wait for the audio
/// producer's render; while the producer holds the engine they return these values instead.
/// Engine changes made through the controller refresh every field while they hold the lock.
#[derive(Default)]
pub(in crate::playback) struct ChiptuneUiView {
    metadata: Option<ChiptuneTransportMetadata>,
    sidestepped: Vec<String>,
    mixer_config: Option<ChiptuneMixerConfig>,
    meters: Vec<(ChannelId, MeterReading)>,
    channel_display: Vec<ChiptuneChannelDisplay>,
    native_regions: [bool; 2],
    render_error: Option<String>,
    playing: bool,
    transport: (f32, u64, f64, f64),
    state_label: &'static str,
}

enum EngineAccess<'a> {
    Ready(MutexGuard<'a, ChiptunePlaybackState>),
    /// The audio producer holds the engine.
    Busy,
    Poisoned,
}

fn region_index(region: Region) -> usize {
    match region {
        Region::Ntsc => 0,
        Region::Pal => 1,
    }
}

/// What the app shows for the loaded chiptune file and its current subsong.
#[derive(Debug, Clone)]
pub struct ChiptuneTransportMetadata {
    pub path: PathBuf,
    pub format_id: String,
    pub friendly_name: String,
    pub sample_rate: u32,
    /// Zero-based current subsong.
    pub subsong: u8,
    pub songs: u8,
    /// Resolved length of the current subsong in output frames from its audio origin.
    pub length_frames: u64,
    /// Resolved length of the current subsong in play ticks from its audio origin.
    pub length_play_ticks: u64,
    pub render_mode: RenderMode,
    pub region: Region,
    pub board: BoardProfile,
    /// Passes the current subsong plays before the next one starts; `None` loops forever.
    pub loop_passes: Option<u64>,
    /// Silence, in milliseconds after the subsong has made sound, that ends it; 0 = off.
    pub silence_timeout_ms: u32,
    /// Increases whenever saved analysis data changes (Reanalyze, Rescan, a live silence cut),
    /// so the app knows the FNS has unsaved changes.
    pub analysis_revision: u64,
    /// Effective loop range, relative to the audio origin; `None` when looping is disabled.
    pub loop_range_play_ticks: Option<(u64, u64)>,
    /// Background analysis is queued or running.
    pub analysis_active: bool,
    /// Subsongs with known analysis data, and the file's subsong count.
    pub analyzed_subsongs: (usize, usize),
}

/// How chiptune subsongs loop when neither an FNS file nor the user overrides it. Mirrors the
/// `[chiptune] loop_style` ini values `fixed`, `infinite` and `none`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChiptuneLoopStyle {
    /// Play each subsong a fixed number of passes, then move on.
    Fixed,
    Infinite,
    /// Looping disabled: each subsong plays once, then moves on.
    None,
}

impl ChiptuneLoopStyle {
    pub fn as_ini_str(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Infinite => "infinite",
            Self::None => "none",
        }
    }

    /// Case-insensitive; `None` for anything unrecognised.
    pub fn from_ini_str(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fixed" => Some(Self::Fixed),
            "infinite" => Some(Self::Infinite),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// Default loop behaviour for chiptune files (the `[chiptune]` ini loop keys, Phase 12.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChiptuneLoopDefaults {
    pub style: ChiptuneLoopStyle,
    /// Passes per subsong for [`ChiptuneLoopStyle::Fixed`], 1–255.
    pub iterations: u8,
    /// Milliseconds of silence, after a subsong has made sound, that end it (restart it when
    /// looping forever); 0 never cuts silence. The `[chiptune] silence_timeout_ms` ini key.
    pub silence_timeout_ms: u32,
}

/// Longest silence timeout the FAM/NES panel and the ini accept.
pub const CHIPTUNE_SILENCE_TIMEOUT_MAX_MS: u32 = 60_000;

impl Default for ChiptuneLoopDefaults {
    fn default() -> Self {
        Self {
            style: ChiptuneLoopStyle::Fixed,
            iterations: 5,
            silence_timeout_ms: 2_000,
        }
    }
}

/// How a chiptune file opens when an FNS file does not say otherwise (the `[chiptune]` render,
/// region and master ini keys). `Default` takes every value from `flutz_chiptune`'s
/// [`EngineOptions::new`], so the crate is the single source of the defaults.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChiptuneOpenDefaults {
    pub render_mode: RenderMode,
    pub board: BoardProfile,
    /// The user's own region: used when `region_follows_file` is set but the file declares both
    /// regions or neither, and the forced region otherwise.
    pub region: Region,
    /// Play a file in the one region it declares (the ini `region = native`).
    pub region_follows_file: bool,
    /// Subsong length when neither the file nor analysis supplies one.
    pub track_length_ms: u64,
    pub master_defaults: MasterDefaults,
}

impl Default for ChiptuneOpenDefaults {
    fn default() -> Self {
        let options = EngineOptions::new(AudioDeviceConfig::default().sample_rate);
        Self {
            render_mode: options.mode,
            board: options.board,
            region: options.region,
            region_follows_file: true,
            track_length_ms: options.track_length_ms,
            master_defaults: options.master_defaults,
        }
    }
}

/// One channel's decoded state as heard now, with its pitch when the channel has one.
#[derive(Debug, Clone, Copy)]
pub struct ChiptuneChannelDisplay {
    pub state: ChannelState,
    pub frequency_hz: Option<f64>,
}

impl ChiptuneChannelDisplay {
    pub fn label(&self) -> String {
        chiptune_channel_label(self.state.channel)
    }

    /// Waveform setting in player terms, such as a pulse duty percentage.
    pub fn shape_label(&self) -> String {
        let chip = self.state.channel.chip;
        match self.state.snapshot.shape {
            None => "—".to_owned(),
            Some(ShapeEvent::Duty(duty)) if chip == ChipId::Apu => match duty {
                0 => "12.5%".to_owned(),
                1 => "25%".to_owned(),
                2 => "50%".to_owned(),
                3 => "75%".to_owned(),
                other => format!("duty {other}"),
            },
            // VRC6 duty register d gives a high part of (d + 1) / 16.
            Some(ShapeEvent::Duty(duty)) if chip == ChipId::Vrc6 && duty < 8 => {
                format!("{}%", f64::from(duty + 1) * 6.25)
            }
            Some(ShapeEvent::Duty(duty)) => format!("duty {duty}"),
            Some(ShapeEvent::NoiseMode { short }) => {
                if short { "short" } else { "long" }.to_owned()
            }
            Some(ShapeEvent::DigitizedMode(digitized)) => {
                if digitized { "digitized" } else { "tone" }.to_owned()
            }
            Some(ShapeEvent::ToneNoiseMix { tone, noise }) => match (tone, noise) {
                (true, true) => "tone+noise".to_owned(),
                (true, false) => "tone".to_owned(),
                (false, true) => "noise".to_owned(),
                (false, false) => "off".to_owned(),
            },
            Some(_) => "other".to_owned(),
        }
    }
}

/// Player label for a hardware channel, used by mixer strips and the Chips tab.
pub fn chiptune_channel_label(channel: ChannelId) -> String {
    const APU: [&str; 5] = [
        "APU Pulse 1",
        "APU Pulse 2",
        "APU Triangle",
        "APU Noise",
        "APU DMC",
    ];
    const VRC6: [&str; 3] = ["VRC6 Pulse 1", "VRC6 Pulse 2", "VRC6 Saw"];
    let labels: &[&str] = match channel.chip {
        ChipId::Apu => &APU,
        ChipId::Vrc6 => &VRC6,
        chip => return format!("{} {}", chip.name(), u16::from(channel.index) + 1),
    };
    labels
        .get(usize::from(channel.index))
        .map_or_else(|| channel.to_string(), |label| (*label).to_owned())
}

/// Channel states recorded at the end of each rendered callback buffer, so the panel can show
/// the state of the audio being heard rather than the render-ahead position. Storage is
/// preallocated at load; recording never allocates.
struct ChannelStateHistory {
    frame_ends: Vec<u64>,
    states: Vec<Vec<ChannelState>>,
    next: usize,
    len: usize,
}

impl ChannelStateHistory {
    fn new(channels: usize) -> Self {
        Self {
            frame_ends: vec![0; CHANNEL_HISTORY_ENTRIES],
            states: (0..CHANNEL_HISTORY_ENTRIES)
                .map(|_| Vec::with_capacity(channels))
                .collect(),
            next: 0,
            len: 0,
        }
    }

    fn clear(&mut self) {
        self.next = 0;
        self.len = 0;
    }

    fn record(&mut self, frame_end: u64, states: &[ChannelState]) {
        let entry = &mut self.states[self.next];
        entry.clear();
        let fit = states.len().min(entry.capacity());
        entry.extend_from_slice(&states[..fit]);
        self.frame_ends[self.next] = frame_end;
        self.next = (self.next + 1) % CHANNEL_HISTORY_ENTRIES;
        self.len = (self.len + 1).min(CHANNEL_HISTORY_ENTRIES);
    }

    /// The newest record ending at or before `frame`, else the oldest record.
    fn at(&self, frame: u64) -> Option<&[ChannelState]> {
        let mut oldest = None;
        for age in 1..=self.len {
            let index = (self.next + CHANNEL_HISTORY_ENTRIES - age) % CHANNEL_HISTORY_ENTRIES;
            if self.frame_ends[index] <= frame {
                return Some(&self.states[index]);
            }
            oldest = Some(index);
        }
        oldest.map(|index| self.states[index].as_slice())
    }
}

pub(in crate::playback) struct ChiptunePlaybackState {
    pub(in crate::playback) engine: ChiptuneEngine,
    path: PathBuf,
    format_id: String,
    friendly_name: String,
    render_error: Option<String>,
    channel_history: ChannelStateHistory,
}

impl ChiptunePlaybackState {
    fn metadata(&self) -> ChiptuneTransportMetadata {
        let options = self.engine.options();
        ChiptuneTransportMetadata {
            path: self.path.clone(),
            format_id: self.format_id.clone(),
            friendly_name: self.friendly_name.clone(),
            sample_rate: options.sample_rate,
            subsong: self.engine.current_subsong(),
            songs: self.engine.order().songs(),
            length_frames: self.engine.resolved_length_frames(),
            length_play_ticks: self.engine.resolved_length().play_ticks.0,
            render_mode: options.mode,
            region: options.region,
            board: options.board,
            loop_passes: match self.engine.loop_state() {
                ResolvedLoopState::Infinite => None,
                ResolvedLoopState::Counted => Some(self.engine.loop_count().max(1)),
                ResolvedLoopState::Off => Some(1),
            },
            silence_timeout_ms: u32::try_from(options.silence_timeout_ms).unwrap_or(u32::MAX),
            analysis_revision: self.engine.analysis_revision(),
            loop_range_play_ticks: self.engine.loop_range_play_ticks(),
            analysis_active: self.engine.background_analyses_remaining() > 0,
            analyzed_subsongs: self.engine.analysis_progress(),
        }
    }

    pub(in crate::playback) fn record_channel_states(&mut self, frame_end: u64) {
        self.channel_history
            .record(frame_end, self.engine.channel_states());
    }

    fn sidestepped_chips(&self) -> Vec<String> {
        self.engine
            .machine()
            .memory()
            .sidestep_report()
            .chips
            .iter()
            .map(|entry| entry.chip.name().to_owned())
            .collect()
    }

    fn native_regions(&self) -> [bool; 2] {
        [
            self.engine.region_is_native(Region::Ntsc),
            self.engine.region_is_native(Region::Pal),
        ]
    }

    fn transport_values(&self) -> (f32, u64, f64, f64) {
        (
            self.transport_fraction(),
            self.position_play_ticks(),
            self.position_seconds(),
            self.duration_seconds(),
        )
    }

    /// Channel states recorded for `audible_frame`, else the engine's current states.
    fn channel_display(&self, audible_frame: u64) -> Vec<ChiptuneChannelDisplay> {
        let states = self
            .channel_history
            .at(audible_frame)
            .unwrap_or_else(|| self.engine.channel_states());
        states
            .iter()
            .map(|channel| ChiptuneChannelDisplay {
                state: *channel,
                frequency_hz: self
                    .engine
                    .channel_frequency_hz(channel.channel, channel.snapshot.period),
            })
            .collect()
    }

    pub(in crate::playback) fn clear_channel_history(&mut self) {
        self.channel_history.clear();
    }

    pub(in crate::playback) fn is_playing(&self) -> bool {
        self.engine.state() == TransportState::Playing
    }

    pub(in crate::playback) fn position_play_ticks(&self) -> u64 {
        self.engine
            .pending_seek()
            .map_or_else(|| self.engine.play_tick(), |(tick, _)| tick)
            .saturating_sub(self.engine.audio_origin_play_tick())
    }

    /// Output frames since the audio origin, reporting a pending seek's target until it lands.
    fn position_frames(&self) -> u64 {
        self.engine
            .pending_seek()
            .map_or_else(|| self.engine.position_frames(), |(_, frames)| frames)
    }

    pub(in crate::playback) fn position_seconds(&self) -> f64 {
        self.position_frames() as f64 / f64::from(self.engine.options().sample_rate.max(1))
    }

    pub(in crate::playback) fn duration_seconds(&self) -> f64 {
        self.engine.resolved_length_frames() as f64
            / f64::from(self.engine.options().sample_rate.max(1))
    }

    pub(in crate::playback) fn transport_fraction(&self) -> f32 {
        let length = self.engine.resolved_length_frames();
        if length == 0 {
            return 0.0;
        }
        (self.position_frames() as f64 / length as f64).clamp(0.0, 1.0) as f32
    }

    pub(in crate::playback) fn state_label(&self) -> &'static str {
        match self.engine.state() {
            TransportState::Stopped => "Stopped",
            TransportState::Playing => "Playing",
            TransportState::Paused => "Paused",
        }
    }
}

/// Renders one audio callback buffer and reports the frames that came from the song; render
/// failures pause the engine and leave silence.
pub(in crate::playback) fn render_chiptune_stereo(
    state: &mut ChiptunePlaybackState,
    output: &mut [f32],
    output_gain: f32,
) -> (MeterReading, usize) {
    let _allocation_scope = AllocationScopeGuard::enter(AllocationScope::PlaybackRender);
    let report = match state.engine.render_interleaved(output) {
        Ok(report) => report,
        Err(error) => {
            output.fill(0.0);
            state.engine.pause();
            state.render_error = Some(error.to_string());
            return (MeterReading::default(), 0);
        }
    };
    for sample in output.iter_mut() {
        *sample *= output_gain;
    }
    (MeterReading::from_interleaved(output), report.frames_played)
}

fn chiptune_lock_error() -> FlutzError {
    FlutzError::Runtime("chiptune engine lock is poisoned".to_owned())
}

impl PlaybackController {
    fn try_chiptune(&self) -> Option<EngineAccess<'_>> {
        let state = self.chiptune.as_ref()?;
        Some(match state.try_lock() {
            Ok(guard) => EngineAccess::Ready(guard),
            Err(TryLockError::WouldBlock) => EngineAccess::Busy,
            Err(TryLockError::Poisoned(_)) => EngineAccess::Poisoned,
        })
    }

    fn with_ui_view<R>(&self, access: impl FnOnce(&mut ChiptuneUiView) -> R) -> R {
        let mut view = self
            .chiptune_ui_view
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        access(&mut view)
    }

    /// Reads a UI value without waiting on the audio producer: fresh from the engine when its
    /// lock is free (and remembered), else the remembered value. `None` when no chiptune is
    /// loaded or the engine lock is poisoned.
    fn ui_read<T>(
        &self,
        fresh: impl FnOnce(&ChiptunePlaybackState) -> T,
        remember: impl FnOnce(&mut ChiptuneUiView, &T),
        remembered: impl FnOnce(&ChiptuneUiView) -> T,
    ) -> Option<T> {
        match self.try_chiptune()? {
            EngineAccess::Ready(state) => {
                let value = fresh(&state);
                drop(state);
                self.with_ui_view(|view| remember(view, &value));
                Some(value)
            }
            EngineAccess::Busy => Some(self.with_ui_view(|view| remembered(view))),
            EngineAccess::Poisoned => None,
        }
    }

    fn audible_frame(&self) -> u64 {
        self.rendered_frame_clock
            .load(Ordering::Relaxed)
            .saturating_sub(self.estimated_output_latency_frames())
    }

    /// Refreshes every remembered UI value; callers hold the engine lock.
    fn remember_ui_view(&self, state: &ChiptunePlaybackState) {
        let view = ChiptuneUiView {
            metadata: Some(state.metadata()),
            sidestepped: state.sidestepped_chips(),
            mixer_config: Some(state.engine.mixer_config().clone()),
            meters: state.engine.channel_mix_meters(),
            channel_display: state.channel_display(self.audible_frame()),
            native_regions: state.native_regions(),
            render_error: state.render_error.clone(),
            playing: state.is_playing(),
            transport: state.transport_values(),
            state_label: state.state_label(),
        };
        self.with_ui_view(|remembered| *remembered = view);
    }
    /// Opens an NSF, NSFe or FNS file stopped at its starting subsong, replacing other content.
    pub fn load_chiptune(
        &mut self,
        path: PathBuf,
        format_id: impl Into<String>,
        friendly_name: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Result<String> {
        let _allocation_scope = AllocationScopeGuard::enter(AllocationScope::PlaybackLoad);
        let sample_rate = self.session_sample_rate();
        let defaults = self.chiptune_loop_defaults;
        let open = self.chiptune_open_defaults;
        let options = EngineOptions {
            region: open.region,
            region_follows_file: open.region_follows_file,
            mode: open.render_mode,
            board: open.board,
            track_length_ms: open.track_length_ms,
            master_defaults: open.master_defaults,
            loop_state: match defaults.style {
                ChiptuneLoopStyle::Fixed => ResolvedLoopState::Counted,
                ChiptuneLoopStyle::Infinite => ResolvedLoopState::Infinite,
                ChiptuneLoopStyle::None => ResolvedLoopState::Off,
            },
            loop_count: u64::from(defaults.iterations.max(1)),
            silence_timeout_ms: u64::from(
                defaults
                    .silence_timeout_ms
                    .min(CHIPTUNE_SILENCE_TIMEOUT_MAX_MS),
            ),
            ..EngineOptions::new(sample_rate)
        };
        let memory_hooks = flutz_chiptune::ChiptuneMemoryHooks {
            analysis: Some(Arc::new(|| {
                Box::new(memory_runtime::bind_worker_thread(
                    MemoryDomain::ChiptuneAnalysis,
                ))
            })),
            seek: Some(Arc::new(|| {
                Box::new(memory_runtime::bind_worker_thread(
                    MemoryDomain::ChiptuneSeek,
                ))
            })),
        };
        let engine = ChiptuneEngine::open_with_memory_hooks(bytes, options, memory_hooks).map_err(
            |error| FlutzError::UnsupportedFormat(format!("chiptune open failed: {error}")),
        )?;
        self.pause_device_for_load();

        self.audio_error = None;
        self.engine = None;
        self.decoded_audio = None;
        self.loaded_midi = None;
        self.loaded_midi_bytes = None;
        self.loaded_soundfonts.clear();
        self.loaded_coverages.clear();
        self.loaded_subset_state.clear();
        self.last_subset_plans.clear();
        self.subset_transition = PlaybackSubsetTransitionDiagnostics::default();
        self.midi_transport = MidiTransportMetadata::default();
        if let Ok(mut midi_strips) = self.midi_strips.lock() {
            midi_strips.clear();
        }


        let channel_history = ChannelStateHistory::new(engine.channel_states().len());
        let state = ChiptunePlaybackState {
            engine,
            path,
            format_id: format_id.into(),
            friendly_name: friendly_name.into(),
            render_error: None,
            channel_history,
        };
        let metadata = state.metadata();
        let summary = format!(
            "Loaded {}, {} subsong(s), {} Hz",
            metadata.friendly_name, metadata.songs, metadata.sample_rate
        );
        self.remember_ui_view(&state);
        self.chiptune = Some(Arc::new(Mutex::new(state)));
        self.mixer
            .lock()
            .map_err(|_| FlutzError::Runtime("mixer lock is poisoned".to_owned()))?
            .reset_state_and_release_scratch();
        self.soundfont_cache.release_unused();
        self.render_scratch
            .lock()
            .map_err(|_| {
                FlutzError::Runtime("playback render scratch lock is poisoned".to_owned())
            })?
            .release_capacity();
        self.reset_output_after_load();
        Ok(summary)
    }

    pub fn chiptune_transport_metadata(&self) -> Option<ChiptuneTransportMetadata> {
        self.ui_read(
            |state| Some(state.metadata()),
            |view, value| view.metadata.clone_from(value),
            |view| view.metadata.clone(),
        )
        .flatten()
    }

    /// Services completed analysis while stopped or paused too, without waiting for the
    /// audio producer or an unfinished analysis.
    pub fn poll_chiptune_analysis(&self) -> Result<()> {
        match self.try_chiptune() {
            Some(EngineAccess::Ready(mut state)) => {
                let _allocation_scope = AllocationScopeGuard::enter(AllocationScope::PlaybackLoad);
                match state.engine.poll_analysis() {
                    Ok(true) => {
                        self.remember_ui_view(&state);
                        Ok(())
                    }
                    Ok(false) => Ok(()),
                    Err(error) => Err(FlutzError::Runtime(format!("chiptune analysis: {error}"))),
                }
            }
            Some(EngineAccess::Poisoned) => Err(chiptune_lock_error()),
            Some(EngineAccess::Busy) | None => Ok(()),
        }
    }

    /// Expansion chips the file requests that the machine does not emulate yet; their
    /// channels stay silent.
    pub fn chiptune_sidestepped_chips(&self) -> Vec<String> {
        self.ui_read(
            ChiptunePlaybackState::sidestepped_chips,
            |view, value| view.sidestepped.clone_from(value),
            |view| view.sidestepped.clone(),
        )
        .unwrap_or_default()
    }

    pub fn chiptune_mixer_config(&self) -> Option<ChiptuneMixerConfig> {
        self.ui_read(
            |state| Some(state.engine.mixer_config().clone()),
            |view, value| view.mixer_config.clone_from(value),
            |view| view.mixer_config.clone(),
        )
        .flatten()
    }

    /// Each Enhanced strip's contribution to the engine output, where 1.0 clips.
    pub fn chiptune_channel_meters(&self) -> Vec<(ChannelId, MeterReading)> {
        self.ui_read(
            |state| state.engine.channel_mix_meters(),
            |view, value| view.meters.clone_from(value),
            |view| view.meters.clone(),
        )
        .unwrap_or_default()
    }

    /// Every subsong's resolved display metadata, in subsong index order.
    pub fn chiptune_subsong_metadata(&self) -> Result<Vec<TrackMetadata>> {
        let state = self
            .chiptune
            .as_ref()
            .ok_or_else(|| FlutzError::InvalidInput("no chiptune is loaded".to_owned()))?;
        let state = state.lock().map_err(|_| chiptune_lock_error())?;
        flutz_format_nsf::resolve_subsong_metadata(state.engine.source_bytes(), state.engine.fns())
    }

    /// Base FNS project document for saving. Existing FNS settings, unknown chunks and source
    /// bytes are retained; NSF/NSFe sources start a new document embedding the untouched source.
    pub fn chiptune_fns_project(&self) -> Result<flutz_format_nsf::FnsFile> {
        let state = self
            .chiptune
            .as_ref()
            .ok_or_else(|| FlutzError::InvalidInput("no chiptune is loaded".to_owned()))?
            .lock()
            .map_err(|_| chiptune_lock_error())?;
        if let Some(file) = state.engine.fns() {
            return Ok(file.clone());
        }

        let original_filename = state
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let media_type = if state.format_id.eq_ignore_ascii_case("nsfe") {
            "audio/x-nsfe"
        } else {
            "audio/x-nsf"
        };
        Ok(flutz_format_nsf::FnsFile {
            source: flutz_formats::SourceAudioBlock {
                format_id: state.format_id.clone(),
                original_filename,
                media_type: media_type.to_owned(),
                bytes: state.engine.source_bytes().to_vec(),
            },
            ..flutz_format_nsf::FnsFile::default()
        })
    }

    /// Writes current engine settings, edited mixer scopes and finished loop analyses into an
    /// FNS document.
    pub fn update_chiptune_fns_settings(
        &self,
        file: &mut flutz_format_nsf::FnsFile,
        default_silence_timeout_ms: u32,
    ) -> Result<()> {
        let state = self
            .chiptune
            .as_ref()
            .ok_or_else(|| FlutzError::InvalidInput("no chiptune is loaded".to_owned()))?
            .lock()
            .map_err(|_| chiptune_lock_error())?;
        let engine = &state.engine;
        if let Some(loop_state) = engine.loop_override() {
            let raw_state = match loop_state {
                ResolvedLoopState::Off => 1,
                ResolvedLoopState::Infinite => 2,
                ResolvedLoopState::Counted => 3,
            };
            let loop_count = engine.loop_count_override().unwrap_or(engine.loop_count());
            for song in 0..engine.order().songs() {
                let record = upsert_subsong_record(file, u64::from(song));
                record.loop_state = flutz_format_nsf::RawEnum(raw_state);
                record.loop_count = if loop_state == ResolvedLoopState::Counted {
                    flutz_format_nsf::OptionalU64 {
                        set: true,
                        value: loop_count.max(1),
                    }
                } else {
                    flutz_format_nsf::OptionalU64::default()
                };
            }
        }
        let silence_timeout_ms = u32::try_from(engine.silence_timeout_ms()).unwrap_or(u32::MAX);
        file.defaults.silence_timeout_ms =
            (silence_timeout_ms != default_silence_timeout_ms).then_some(silence_timeout_ms);

        for song in 0..engine.order().songs() {
            if let Some(config) = engine.subsong_mixer_edit(song) {
                write_subsong_mixer_sets(file, u64::from(song), config);
            }
        }
        file.analyses = engine.analysis_records();
        Ok(())
    }

    /// True when the loaded file declares `region` as supported.
    pub fn chiptune_region_is_native(&self, region: Region) -> bool {
        self.ui_read(
            ChiptunePlaybackState::native_regions,
            |view, value| view.native_regions = *value,
            |view| view.native_regions,
        )
        .is_some_and(|native| native[region_index(region)])
    }

    /// Decoded channel states of the audio being heard, in mixer-strip order.
    pub fn chiptune_channel_display(&self) -> Vec<ChiptuneChannelDisplay> {
        let audible_frame = self.audible_frame();
        self.ui_read(
            |state| state.channel_display(audible_frame),
            |view, value| view.channel_display.clone_from(value),
            |view| view.channel_display.clone(),
        )
        .unwrap_or_default()
    }

    /// Starts subsong `index` (zero-based) from its beginning, keeping the transport state.
    pub fn chiptune_select_subsong(&mut self, index: u8) -> Result<()> {
        let Some(state) = self.chiptune.as_ref().map(Arc::clone) else {
            return Ok(());
        };
        let was_playing = {
            let mut state = state.lock().map_err(|_| chiptune_lock_error())?;
            let was_playing = state.is_playing();
            let selected = state.engine.select_subsong(index);
            self.remember_ui_view(&state);
            selected
                .map_err(|error| FlutzError::InvalidInput(format!("chiptune subsong: {error}")))?;
            was_playing
        };
        self.reset_audible_output_after_reposition(was_playing);
        Ok(())
    }

    /// Analyses only the current subsong again (length, loop points, silence); the result
    /// replaces its saved one.
    pub fn chiptune_reanalyze_subsong(&mut self) -> Result<()> {
        self.chiptune_change(|state| {
            state
                .engine
                .reanalyze_current_subsong()
                .map_err(|error| FlutzError::Runtime(format!("chiptune reanalyze: {error}")))
        })
    }

    /// Analyses every subsong of the file again; the results replace all saved ones.
    pub fn chiptune_rescan_file(&mut self) -> Result<()> {
        self.chiptune_change(|state| {
            state
                .engine
                .rescan_all_subsongs()
                .map_err(|error| FlutzError::Runtime(format!("chiptune rescan: {error}")))
        })
    }

    /// Switches between Authentic and Enhanced rendering without restarting the subsong.
    pub fn chiptune_set_render_mode(&mut self, mode: RenderMode) -> Result<()> {
        self.chiptune_change(|state| {
            state
                .engine
                .set_render_mode(mode)
                .map_err(|error| FlutzError::Runtime(format!("chiptune render mode: {error}")))
        })
    }

    /// Changes the board output filter without restarting the subsong.
    pub fn chiptune_set_board_profile(&mut self, board: BoardProfile) -> Result<()> {
        self.chiptune_change(|state| {
            state
                .engine
                .set_board_profile(board)
                .map_err(|error| FlutzError::Runtime(format!("chiptune filter: {error}")))
        })
    }

    /// Changes the emulated region; the current subsong restarts on the new clock.
    pub fn chiptune_set_region(&mut self, region: Region) -> Result<()> {
        let Some(state) = self.chiptune.as_ref().map(Arc::clone) else {
            return Ok(());
        };
        let was_playing = {
            let mut state = state.lock().map_err(|_| chiptune_lock_error())?;
            let was_playing = state.is_playing();
            let changed = state.engine.set_region(region);
            self.remember_ui_view(&state);
            changed.map_err(|error| FlutzError::Runtime(format!("chiptune region: {error}")))?;
            was_playing
        };
        self.reset_audible_output_after_reposition(was_playing);
        Ok(())
    }

    pub fn set_chiptune_mixer_config(&mut self, config: ChiptuneMixerConfig) -> Result<()> {
        self.chiptune_change(|state| {
            state
                .engine
                .set_mixer_config(config)
                .map_err(|error| FlutzError::InvalidInput(format!("chiptune mixer: {error}")))
        })
    }

    /// Applies `change` under the engine lock (waiting for the producer), then refreshes the
    /// remembered UI values so the next non-blocking read cannot return pre-change state.
    /// The router lock is held across the change so a stop or restart in it is never read by
    /// the callback as the song ending on its own.
    fn chiptune_change(
        &self,
        change: impl FnOnce(&mut ChiptunePlaybackState) -> Result<()>,
    ) -> Result<()> {
        let mut router = lock_router(&self.router)?;
        let result = self.chiptune_change_locked(change);
        router.active_was_playing = router.active.is_playing();
        result
    }

    /// chiptune_change for callers that already hold the router lock.
    fn chiptune_change_locked(
        &self,
        change: impl FnOnce(&mut ChiptunePlaybackState) -> Result<()>,
    ) -> Result<()> {
        let _allocation_scope = AllocationScopeGuard::enter(AllocationScope::PlaybackLoad);
        let Some(state) = &self.chiptune else {
            return Ok(());
        };
        let mut state = state.lock().map_err(|_| chiptune_lock_error())?;
        let result = change(&mut state);
        self.remember_ui_view(&state);
        result
    }

    pub(in crate::playback) fn chiptune_play(&mut self) -> Result<Option<AudioPlaybackStatus>> {
        let Some(state) = self.chiptune.as_ref().map(Arc::clone) else {
            return Ok(None);
        };
        {
            let mut state = state.lock().map_err(|_| chiptune_lock_error())?;
            state.render_error = None;
            state.engine.play();
            self.remember_ui_view(&state);
        }
        let pause_engine = |controller: &PlaybackController,
                            state: &Arc<Mutex<ChiptunePlaybackState>>| {
            if let Ok(mut state) = state.lock() {
                state.engine.pause();
                controller.remember_ui_view(&state);
            }
        };
        if let Err(error) = self.ensure_audio_stream() {
            let message = format!("audio unavailable: {error}");
            self.audio_error = Some(message.clone());
            pause_engine(self, &state);
            return Ok(Some(AudioPlaybackStatus::AudioUnavailable(message)));
        }
        if let Some(audio) = &mut self.audio {
            if let Err(error) = audio.resume() {
                self.audio = None;
                let message = format!("audio resume failed: {error}");
                self.audio_error = Some(message.clone());
                pause_engine(self, &state);
                return Ok(Some(AudioPlaybackStatus::AudioUnavailable(message)));
            }
        }
        self.update_latency_control();
        self.audio_error = None;
        memory_runtime::note_audio_activity();
        Ok(Some(AudioPlaybackStatus::Audible))
    }

    pub(in crate::playback) fn chiptune_pause_locked(&mut self) -> Result<()> {
        self.chiptune_change_locked(|state| {
            state.engine.pause();
            Ok(())
        })
    }

    pub(in crate::playback) fn chiptune_stop_locked(&mut self) -> Result<()> {
        self.chiptune_change_locked(|state| {
            state.clear_channel_history();
            state
                .engine
                .stop()
                .map_err(|error| FlutzError::Runtime(format!("chiptune stop failed: {error}")))
        })
    }

    pub(in crate::playback) fn chiptune_status_line(&self) -> Option<String> {
        self.chiptune.as_ref()?;
        let status = self.ui_read(
            |state| (Some(state.metadata()), state.render_error.clone()),
            |view, (metadata, error)| {
                view.metadata.clone_from(metadata);
                view.render_error.clone_from(error);
            },
            |view| (view.metadata.clone(), view.render_error.clone()),
        );
        let Some((Some(metadata), error)) = status else {
            return Some("chiptune engine unavailable".to_owned());
        };
        let error = error
            .as_deref()
            .map(|error| format!(", render stopped: {error}"))
            .unwrap_or_default();
        Some(format!(
            "{}, subsong {}/{}, {} Hz, {}{error}",
            metadata.friendly_name,
            u16::from(metadata.subsong) + 1,
            metadata.songs,
            metadata.sample_rate,
            self.audio_status_text()
        ))
    }

    pub(in crate::playback) fn chiptune_playing(&self) -> Option<bool> {
        self.chiptune.as_ref()?;
        Some(
            self.ui_read(
                ChiptunePlaybackState::is_playing,
                |view, value| view.playing = *value,
                |view| view.playing,
            )
            .unwrap_or(false),
        )
    }

    pub(in crate::playback) fn chiptune_seek_frame(&mut self, frame: u64) -> Result<bool> {
        self.chiptune_reposition(|state| state.engine.seek_to_frame(frame))
    }

    pub(in crate::playback) fn chiptune_seek_fraction(&mut self, fraction: f32) -> Result<bool> {
        let Some(length) = self
            .chiptune_transport_metadata()
            .map(|metadata| metadata.length_frames)
        else {
            return Ok(false);
        };
        let frame = (length as f64 * f64::from(fraction.clamp(0.0, 1.0))).round() as u64;
        self.chiptune_seek_frame(frame)
    }

    pub(in crate::playback) fn chiptune_seek_seconds(&mut self, seconds: f64) -> Result<bool> {
        let Some(sample_rate) = self
            .chiptune_transport_metadata()
            .map(|metadata| metadata.sample_rate)
        else {
            return Ok(false);
        };
        let frame = (seconds.max(0.0) * f64::from(sample_rate)).round() as u64;
        self.chiptune_seek_frame(frame)
    }

    /// Seeks to `tick` play ticks after the current subsong's audio origin.
    pub(in crate::playback) fn chiptune_seek_play_tick(&mut self, tick: u64) -> Result<bool> {
        self.chiptune_reposition(|state| {
            let origin = state.engine.audio_origin_play_tick();
            state.engine.seek_to_play_tick(origin.saturating_add(tick));
        })
    }

    /// Repositions under the engine lock, reading whether it was playing in the same critical
    /// section, then resets audible output.
    fn chiptune_reposition(
        &mut self,
        reposition: impl FnOnce(&mut ChiptunePlaybackState),
    ) -> Result<bool> {
        let Some(state) = self.chiptune.as_ref().map(Arc::clone) else {
            return Ok(false);
        };
        let was_playing = {
            let mut state = state.lock().map_err(|_| chiptune_lock_error())?;
            let was_playing = state.is_playing();
            reposition(&mut state);
            self.remember_ui_view(&state);
            was_playing
        };
        self.reset_audible_output_after_reposition(was_playing);
        Ok(true)
    }

    /// Loop ON repeats the current subsong forever. OFF returns to a fixed pass count chosen in
    /// the NSF panel, else to the subsong's resolved loop settings (FNS values, then the
    /// [`ChiptuneLoopDefaults`] in effect when the file was opened). If those resolve to an
    /// infinite loop, OFF plays the default fixed pass count instead so the button has an effect.
    pub(in crate::playback) fn chiptune_set_loop_enabled(&mut self, enabled: bool) -> Result<bool> {
        if self.chiptune.is_none() {
            return Ok(false);
        }
        let default_passes = u64::from(self.chiptune_loop_defaults.iterations.max(1));
        self.chiptune_change(|state| {
            let engine = &mut state.engine;
            let off = engine
                .loop_count_override()
                .map(|_| ResolvedLoopState::Counted);
            let apply = |engine: &mut ChiptuneEngine| {
                engine.set_loop_override(if enabled {
                    Some(ResolvedLoopState::Infinite)
                } else {
                    off
                })?;
                if !enabled && engine.loop_state() == ResolvedLoopState::Infinite {
                    engine.set_loop_count_override(Some(default_passes))?;
                    engine.set_loop_override(Some(ResolvedLoopState::Counted))?;
                }
                Ok::<(), flutz_chiptune::EngineError>(())
            };
            apply(engine).map_err(|error| {
                FlutzError::Runtime(format!("chiptune loop change failed: {error}"))
            })
        })?;
        Ok(true)
    }

    /// Plays every subsong of the loaded file `passes` times (at least one) before moving on.
    pub fn chiptune_set_loop_passes(&mut self, passes: u64) -> Result<()> {
        self.chiptune_change(|state| {
            state
                .engine
                .set_loop_count_override(Some(passes.max(1)))
                .and_then(|()| {
                    state
                        .engine
                        .set_loop_override(Some(ResolvedLoopState::Counted))
                })
                .map_err(|error| {
                    FlutzError::Runtime(format!("chiptune loop change failed: {error}"))
                })
        })
    }

    /// Loop defaults for chiptune files opened after this call.
    pub fn set_chiptune_loop_defaults(&mut self, defaults: ChiptuneLoopDefaults) {
        self.chiptune_loop_defaults = ChiptuneLoopDefaults {
            iterations: defaults.iterations.max(1),
            silence_timeout_ms: if defaults.silence_timeout_ms == 0 {
                0
            } else {
                defaults.silence_timeout_ms.clamp(
                    flutz_chiptune::MIN_SILENCE_TIMEOUT_MS,
                    CHIPTUNE_SILENCE_TIMEOUT_MAX_MS,
                )
            },
            ..defaults
        };
    }

    /// Changes the loaded file's silence timeout (clamped to
    /// [`CHIPTUNE_SILENCE_TIMEOUT_MAX_MS`]; 0 = off) until another file is opened.
    pub fn chiptune_set_silence_timeout_ms(&mut self, timeout_ms: u32) -> Result<()> {
        let timeout_ms = u64::from(timeout_ms.min(CHIPTUNE_SILENCE_TIMEOUT_MAX_MS));
        self.chiptune_change(|state| {
            state.engine.set_silence_timeout_ms(timeout_ms);
            Ok(())
        })
    }

    pub fn chiptune_loop_defaults(&self) -> ChiptuneLoopDefaults {
        self.chiptune_loop_defaults
    }

    /// Render, region, length and master defaults for chiptune files opened after this call.
    pub fn set_chiptune_open_defaults(&mut self, defaults: ChiptuneOpenDefaults) {
        self.chiptune_open_defaults = ChiptuneOpenDefaults {
            track_length_ms: defaults.track_length_ms.max(1),
            ..defaults
        };
    }

    pub fn chiptune_open_defaults(&self) -> ChiptuneOpenDefaults {
        self.chiptune_open_defaults
    }

    pub(in crate::playback) fn chiptune_transport_values(&self) -> Option<(f32, u64, f64, f64)> {
        self.ui_read(
            ChiptunePlaybackState::transport_values,
            |view, value| view.transport = *value,
            |view| view.transport,
        )
    }

    pub(in crate::playback) fn chiptune_debug_transport(&self) -> Option<(String, f64, u64, f64)> {
        self.ui_read(
            |state| (state.state_label(), state.transport_values()),
            |view, (label, transport)| {
                view.state_label = label;
                view.transport = *transport;
            },
            |view| (view.state_label, view.transport),
        )
        .map(|(label, (_, ticks, seconds, duration))| (label.to_owned(), seconds, ticks, duration))
    }

    /// Plays and renders `frames` through the audio-callback render path without opening an
    /// audio device, for probes.
    pub fn chiptune_render_probe(&mut self, frames: usize) -> Result<ChiptuneRenderProbeReport> {
        let state = self.chiptune.as_ref().ok_or_else(|| {
            FlutzError::InvalidInput("load a chiptune before probing render".to_owned())
        })?;
        let mut output = vec![0.0f32; frames.saturating_mul(2)];
        let output_gain = self
            .session_output_gain
            .lock()
            .map(|gain| *gain)
            .unwrap_or(1.0);
        let mut state = state.lock().map_err(|_| chiptune_lock_error())?;
        if !state.is_playing() {
            state.engine.play();
        }
        let (meter, _) = render_chiptune_stereo(&mut state, &mut output, output_gain);
        self.remember_ui_view(&state);
        if let Some(error) = &state.render_error {
            return Err(FlutzError::Runtime(format!(
                "chiptune render failed: {error}"
            )));
        }
        Ok(ChiptuneRenderProbeReport {
            frames,
            peak: meter.peak,
            rms: meter.rms,
            playing: state.is_playing(),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ChiptuneRenderProbeReport {
    pub frames: usize,
    pub peak: f32,
    pub rms: f32,
    /// False once the render reached the end of the file and the engine stopped.
    pub playing: bool,
}

fn upsert_subsong_record(
    file: &mut flutz_format_nsf::FnsFile,
    subsong_index: u64,
) -> &mut flutz_format_nsf::SubsongRecord {
    if let Some(index) = file
        .subsongs
        .iter()
        .position(|record| record.subsong_index == subsong_index)
    {
        return &mut file.subsongs[index];
    }
    file.subsongs.push(flutz_format_nsf::SubsongRecord {
        subsong_index,
        ..flutz_format_nsf::SubsongRecord::default()
    });
    file.subsongs
        .last_mut()
        .expect("subsong record was just inserted")
}

fn write_subsong_mixer_sets(
    file: &mut flutz_format_nsf::FnsFile,
    subsong_index: u64,
    config: &ChiptuneMixerConfig,
) {
    for (mode, render_mode) in [(RenderMode::Authentic, 1), (RenderMode::Enhanced, 2)] {
        let master = config.master_for(mode);
        let controls = master.controls;
        let mut mode_config = config.clone();
        mode_config.set_mode(mode);
        let strips = mode_config
            .strips()
            .into_iter()
            .map(|strip| flutz_format_nsf::MixerStripRecord {
                chip: u64::from(strip.channel.chip.as_u8()),
                channel: u64::from(strip.channel.index),
                volume: strip.controls.volume,
                mute: strip.controls.mute,
                pan: strip.controls.pan,
                gain_db: strip.controls.gain_db,
                limiter_enabled: strip.controls.limiter.enabled,
                limiter_amount: strip.controls.limiter.amount,
                limiter_release: strip.controls.limiter.release,
                reverb: strip.controls.reverb,
                chorus: strip.controls.chorus,
                ..flutz_format_nsf::MixerStripRecord::default()
            })
            .collect::<Vec<_>>();
        let mut set = flutz_format_nsf::MixerSetRecord {
            scope: flutz_format_nsf::RawEnum(2),
            subsong_index,
            render_mode: flutz_format_nsf::RawEnum(render_mode),
            has_master: true,
            master: flutz_format_nsf::MasterMixerRecord {
                volume_db: controls.volume_db,
                limiter_enabled: controls.limiter.enabled,
                limiter_amount: controls.limiter.amount,
                limiter_release: controls.limiter.release,
                reverb: controls.reverb,
                chorus: controls.chorus,
                eq_low_db: controls.eq_low_db,
                eq_mid_db: controls.eq_mid_db,
                eq_high_db: controls.eq_high_db,
                pan: master.pan,
            },
            strips,
            trailing: Vec::new(),
        };
        if let Some(existing) = file.mixer_sets.iter().find(|existing| {
            existing.scope.0 == 2
                && existing.subsong_index == subsong_index
                && existing.render_mode.0 == render_mode
        }) {
            set.trailing.clone_from(&existing.trailing);
            for strip in &mut set.strips {
                if let Some(previous) = existing.strips.iter().find(|previous| {
                    previous.chip == strip.chip && previous.channel == strip.channel
                }) {
                    strip.trailing.clone_from(&previous.trailing);
                }
            }
        }
        if let Some(existing) = file.mixer_sets.iter_mut().find(|existing| {
            existing.scope.0 == 2
                && existing.subsong_index == subsong_index
                && existing.render_mode.0 == render_mode
        }) {
            *existing = set;
        } else {
            file.mixer_sets.push(set);
        }
    }
}
