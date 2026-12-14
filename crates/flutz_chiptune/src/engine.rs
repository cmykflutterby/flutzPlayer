//! Chiptune playback engine: subsong order, transport, rendering and seek.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
};

use flutz_core::{FlutzError, StripId};
use flutz_format_nsf::{
    resolve_mixer_settings, FnsMixerDefaults, MasterMixerRecord, MixerStripRecord,
    ResolvedFilterProfile, ResolvedLoopState, ResolvedRegion, ResolvedRenderMode,
};
use flutz_mixer::{
    db_to_gain, effects::LimiterControls, AudioBlockView, MasterControls, MeterReading,
    MixerEngine, MixerSettings, MixerStripControls, MixerStripIdentity, MixerStripInputView,
};
use nes_hardware::{
    AudioEventSink, AudioSinkError, BoundedEventBuffer, ChannelId, ChipId, ClockProfile,
    DeadlineSchedule, MasterTick, Region, TimedAudioEvent,
};
use nes_render_authentic::{AuthenticRenderer, BoardFilter, BoardProfile, ChannelControl};
use nes_render_enhanced::{EnhancedRenderer, SequencerPosition, SequencerPositions};
use nsf_system::{
    nsf_format, ExecutionBudget, MachineCheckpointError, MachineError, NsfMachine,
    NsfMachineCheckpoint, PlayerRoutine, StopReason,
};

use crate::{
    analysis::AnalysisResult,
    analysis_queue::{AnalysisJob, AnalysisQueue},
    channel_state::{apply_channel_events, reset_channel_states, ChannelState},
    length::{
        minimum_analysis_ticks, resolve_loop_settings, resolve_play_length,
        resolve_subsong_settings,
    },
    seek::{seek_checkpoint_cancellable, CheckpointCache, SeekResult},
    swing_meter::SwingMeter,
    ChipStrip, ChiptuneMaster, ChiptuneMixerConfig, MasterDefaults, MixerConfigError, RenderMode,
    ResolvedPlayLength, SubsongOrder,
};

/// Output frames rendered per internal block; longer requests are split.
const MAX_BLOCK_FRAMES: usize = 4096;
const EVENT_CAPACITY: usize = 65_536;
const RUN_BUDGET: ExecutionBudget = ExecutionBudget {
    max_cpu_cycles: 1_000_000,
};
/// Longest silent INIT before audio starts anyway (NSFPlay's INIT bound); the same bound
/// applies to the wait for the first PLAY deadline after INIT returns.
const INIT_PREROLL_SECONDS: u64 = 1;

#[derive(Debug)]
pub enum EngineError {
    Parse(nsf_format::NsfError),
    Format(FlutzError),
    Machine(MachineError),
    Checkpoint(MachineCheckpointError),
    Enhanced(nes_render_enhanced::RenderError),
    Authentic(nes_render_authentic::RenderError),
    Mixer(FlutzError),
    MixerConfig(MixerConfigError),
    InvalidSampleRate,
    /// The output slice does not hold whole interleaved stereo frames.
    OddOutputLength(usize),
    InvalidSubsong {
        index: u8,
        songs: u8,
    },
    /// The machine stopped before the render window end for a reason other than progress.
    MachineStalled(StopReason),
    SeekBehindStart {
        start: u64,
        target: u64,
    },
    SeekStalled {
        reached: u64,
        target: u64,
    },
    SeekOvershot {
        reached: u64,
        target: u64,
    },
    SeekWorkerPanicked,
    SeekCancelled,
    AnalysisCancelled,
    AnalysisWorkerPanicked,
    MissingLoopCheckpoint(u64),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(error) => write!(f, "NSF parse failed: {error}"),
            Self::Format(error) => write!(f, "NSF/FNS settings failed: {error}"),
            Self::Machine(error) => write!(f, "NSF machine failed: {error}"),
            Self::Checkpoint(error) => write!(f, "machine checkpoint failed: {error}"),
            Self::Enhanced(error) => write!(f, "Enhanced renderer failed: {error}"),
            Self::Authentic(error) => write!(f, "Authentic renderer failed: {error}"),
            Self::Mixer(error) => write!(f, "mixer failed: {error}"),
            Self::MixerConfig(error) => write!(f, "mixer configuration failed: {error}"),
            Self::InvalidSampleRate => f.write_str("sample rate must be nonzero"),
            Self::OddOutputLength(len) => {
                write!(f, "interleaved stereo output has odd length {len}")
            }
            Self::InvalidSubsong { index, songs } => {
                write!(f, "subsong {index} is outside the {songs} subsongs")
            }
            Self::MachineStalled(stop) => write!(f, "NSF machine made no progress ({stop:?})"),
            Self::SeekBehindStart { start, target } => {
                write!(f, "seek start play tick {start} is after target {target}")
            }
            Self::SeekStalled { reached, target } => {
                write!(f, "seek stalled at play tick {reached} of {target}")
            }
            Self::SeekOvershot { reached, target } => {
                write!(
                    f,
                    "seek passed target play tick {target} (reached {reached})"
                )
            }
            Self::SeekWorkerPanicked => f.write_str("seek worker thread panicked"),
            Self::SeekCancelled => f.write_str("subsong seek was cancelled"),
            Self::AnalysisCancelled => f.write_str("subsong analysis was cancelled"),
            Self::AnalysisWorkerPanicked => f.write_str("subsong analysis worker panicked"),
            Self::MissingLoopCheckpoint(tick) => {
                write!(f, "loop checkpoint at play tick {tick} is unavailable")
            }
        }
    }
}

impl std::error::Error for EngineError {}

/// Engine defaults used when a file is opened; render settings can be changed live.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EngineOptions {
    pub sample_rate: u32,
    /// Region used at open, unless [`Self::region_follows_file`] picks the file's own region.
    pub region: Region,
    /// When true, a file that declares exactly one of NTSC or PAL opens in that region (a
    /// Dendy-only file opens as PAL); files declaring both, or neither, open in [`Self::region`].
    pub region_follows_file: bool,
    pub mode: RenderMode,
    pub board: BoardProfile,
    /// Length of every subsong until length resolution (step 11.3) supplies per-subsong values.
    pub track_length_ms: u64,
    pub loop_state: ResolvedLoopState,
    pub loop_count: u64,
    pub unresolved_silence_action: UnresolvedSilenceAction,
    /// Live silence cut-off: once a subsong has made sound, this many milliseconds of
    /// continuous silence end it (or restart it when looping forever). 0 disables the check.
    /// See [`ChiptuneEngine::set_silence_timeout_ms`].
    pub silence_timeout_ms: u64,
    /// Master sections each render mode starts with and the mixer `HW` button returns to; FNS
    /// mixer settings still apply on top.
    pub master_defaults: MasterDefaults,
}

impl EngineOptions {
    /// NTSC, Enhanced, Famicom board, 150 s subsongs, built-in master defaults.
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            region: Region::Ntsc,
            region_follows_file: false,
            mode: RenderMode::Enhanced,
            board: BoardProfile::Famicom,
            track_length_ms: 150_000,
            loop_state: ResolvedLoopState::Off,
            loop_count: 2,
            unresolved_silence_action: UnresolvedSilenceAction::Continue,
            silence_timeout_ms: 0,
            master_defaults: MasterDefaults::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnresolvedSilenceAction {
    End,
    Loop,
    Continue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportState {
    Stopped,
    Playing,
    Paused,
}

/// What one [`ChiptuneEngine::render_interleaved`] call did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderReport {
    /// Stereo frames of playback written; the rest of the slice is silence.
    pub frames_played: usize,
    /// Number of times rendering used another CPU execution budget to finish a block.
    pub budget_exhaustions: usize,
    /// Raw audio-event counts for APU, VRC6, VRC7, FDS, MMC5, N163 and S5B, in chip-ID order.
    pub events_by_chip: [u64; 7],
    /// The last subsong (zero-based) the engine moved on to during the call.
    pub subsong_started: Option<u8>,
    /// How many subsongs started during the call; more than one when the call spans short
    /// subsongs.
    pub subsongs_started: u32,
    /// Set when the last subsong in order finished: the host should advance to its next item.
    /// The engine is then stopped at the start of the file's first subsong.
    pub end_of_file: bool,
}

enum Output {
    Enhanced {
        renderer: Box<EnhancedRenderer>,
        strips: Vec<ChipStrip>,
        mixer: Box<MixerEngine>,
        filters: [BoardFilter; 2],
        settle_filters: bool,
        master_pan: f64,
        /// Post-fader level of each strip over the last `render_interleaved` call.
        meters: Vec<MeterReading>,
        /// Each strip's contribution to the engine output (see `channel_mix_meters`).
        mix_meters: Vec<MeterReading>,
        /// Recent swing of each strip's stem, kept across calls (see `swing_meter`).
        swing_meters: Vec<SwingMeter>,
    },
    Authentic {
        renderer: Box<AuthenticRenderer>,
        mono: Vec<f32>,
        strips: Vec<ChipStrip>,
        mixer: Box<MixerEngine>,
        master_pan: f64,
    },
}

/// Audio frame 0 of a subsong: the machine state right after the CPU cycle that reaches the
/// first PLAY deadline following INIT's return (the first INIT stage for NSF2 non-returning
/// INIT). INIT and the wait for that deadline run silently before it, so subsong time starts
/// at the first PLAY as in NSFPlay, while the hardware itself is clocked without exception.
struct AudioOrigin {
    checkpoint: NsfMachineCheckpoint,
    at: MasterTick,
    play_tick: u64,
    /// Absolute renderer frame of the origin; renderer frames count from master tick 0.
    frames: u64,
}

/// Loop section the engine replays, in machine play ticks.
#[derive(Clone)]
struct LoopWindow {
    start: u64,
    end: u64,
    checkpoint: NsfMachineCheckpoint,
}

struct Playback {
    song: u8,
    machine: NsfMachine,
    sink: BoundedEventBuffer,
    pending: Vec<TimedAudioEvent>,
    output: Output,
    /// Absolute renderer frame; see [`AudioOrigin::frames`].
    frames: u64,
    origin: AudioOrigin,
    schedule: Option<DeadlineSchedule>,
    length: ResolvedPlayLength,
    /// Absolute renderer frame at which the resolved length ends.
    end_frame: u64,
    play_rate_us: u16,
    loop_state: ResolvedLoopState,
    loop_count: u64,
    loop_passes_completed: u64,
    analysis_result: Option<AnalysisResult>,
    loop_window: Option<LoopWindow>,
    checkpoints: CheckpointCache,
    apu_mixe_gains: [f64; 2],
    vrc6_mixe_millibels: i16,
    channel_states: Vec<ChannelState>,
    silence: SilenceWatch,
    /// A recorded live silence cut sets the length; reaching it ends the pass like a proven
    /// silent ending.
    silence_cut: bool,
}

/// Peak-to-peak swing below which a channel source counts as silent (about -60 dBFS). A
/// channel parked at a constant level is inaudible DC, so swing rather than level is measured.
const SILENCE_SWING: f32 = 1.0e-3;
/// Output frames per silence evaluation window: 50 ms at 48 kHz.
const SILENCE_WINDOW_DIVISOR: u64 = 20;

/// Shortest enabled live silence timeout; zero still disables detection.
pub const MIN_SILENCE_TIMEOUT_MS: u32 = 500;

fn clamp_silence_timeout_ms(timeout_ms: u64) -> u64 {
    if timeout_ms == 0 {
        0
    } else {
        timeout_ms.max(u64::from(MIN_SILENCE_TIMEOUT_MS))
    }
}

/// Live silence detector over the pre-fader channel sources (Enhanced stems, or the Authentic
/// hardware mix), so mixer mutes, master effects and DC offsets do not affect it.
#[derive(Default)]
struct SilenceWatch {
    /// Silence only counts after the subsong has made sound, so silent intros are kept.
    heard_sound: bool,
    /// Sound was actually observed since the last reset; a seek assumes `heard_sound`.
    observed_sound: bool,
    /// A loop restore happened since sound was last observed, so the silent stretch is not
    /// one continuous span of the subsong.
    restored_since_sound: bool,
    silent_frames: u64,
    window_frames: u64,
    ranges: Vec<(f32, f32)>,
}

impl SilenceWatch {
    fn reset(&mut self, heard_sound: bool) {
        self.heard_sound = heard_sound;
        self.observed_sound = false;
        self.restored_since_sound = false;
        self.silent_frames = 0;
        self.window_frames = 0;
        self.ranges.clear();
    }

    fn mark_restored(&mut self) {
        self.restored_since_sound = true;
    }

    /// The current silent stretch followed real sound in one continuous span, so where it
    /// expires is a point of the subsong itself.
    fn span_is_continuous(&self) -> bool {
        self.observed_sound && !self.restored_since_sound
    }

    fn observe<'a>(
        &mut self,
        sources: impl Iterator<Item = &'a [f32]>,
        frames: u64,
        sample_rate: u32,
    ) {
        let mut count = 0;
        for (index, samples) in sources.enumerate() {
            if index == self.ranges.len() {
                self.ranges.push((f32::INFINITY, f32::NEG_INFINITY));
            }
            let range = &mut self.ranges[index];
            for &sample in samples {
                range.0 = range.0.min(sample);
                range.1 = range.1.max(sample);
            }
            count = index + 1;
        }
        self.ranges.truncate(count);
        self.window_frames += frames;
        if self.window_frames < (u64::from(sample_rate) / SILENCE_WINDOW_DIVISOR).max(1) {
            return;
        }
        let sounding = self
            .ranges
            .iter()
            .any(|&(low, high)| high - low > SILENCE_SWING);
        if sounding {
            self.heard_sound = true;
            self.observed_sound = true;
            self.restored_since_sound = false;
            self.silent_frames = 0;
        } else if self.heard_sound {
            self.silent_frames += self.window_frames;
        }
        self.window_frames = 0;
        self.ranges.fill((f32::INFINITY, f32::NEG_INFINITY));
    }

    fn expired(&self, timeout_ms: u64, sample_rate: u32) -> bool {
        timeout_ms != 0
            && self.heard_sound
            && self.silent_frames.saturating_mul(1000)
                >= timeout_ms.saturating_mul(u64::from(sample_rate))
    }
}

#[derive(Clone, Copy)]
struct MixerAdapterSettings<'a> {
    config: &'a ChiptuneMixerConfig,
    apu_mixe_gains: [f64; 2],
    vrc6_mixe_millibels: i16,
}

/// Inputs that change a subsong's analysis result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AnalysisKey {
    pub(crate) song: u8,
    pub(crate) region: Region,
    pub(crate) stop_on_silence: bool,
}

fn region_order(region: Region) -> u8 {
    match region {
        Region::Ntsc => 0,
        Region::Pal => 1,
    }
}

/// Readable `ANLS` records of this engine's payload layout; others are dropped and the
/// subsong is analysed again.
fn stored_analyses(
    fns: &flutz_format_nsf::FnsFile,
    songs: u8,
) -> std::collections::HashMap<AnalysisKey, crate::loop_state::StoredAnalysis> {
    fns.analyses
        .iter()
        .filter_map(|record| {
            let song = u8::try_from(record.subsong_index)
                .ok()
                .filter(|&song| song < songs)?;
            let stored = crate::loop_state::decode_payload(&record.payload)?;
            Some((
                AnalysisKey {
                    song,
                    region: stored.region,
                    stop_on_silence: stored.stop_on_silence,
                },
                stored,
            ))
        })
        .collect()
}

struct PendingSeek {
    song: u8,
    target: u64,
    worker: Option<JoinHandle<Result<SeekResult, EngineError>>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for PendingSeek {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Plays one NSF file: subsong order, transport, buffered stereo output and seek.
pub struct ChiptuneEngine {
    bytes: Arc<[u8]>,
    fns: Option<flutz_format_nsf::FnsFile>,
    regions: nsf_format::Regions,
    /// Host defaults before per-file and per-subsong FNS overrides.
    base_options: EngineOptions,
    options: EngineOptions,
    mixer_config: ChiptuneMixerConfig,
    clock: ClockProfile,
    order: SubsongOrder,
    state: TransportState,
    playback: Playback,
    seek: Option<PendingSeek>,
    /// Analysis the current subsong is waiting for from `analyzer`.
    analysis: Option<AnalysisKey>,
    /// Background analysis of every subsong of this file without a saved result.
    analyzer: AnalysisQueue,
    /// Finished analyses for this file. Stop, subsong changes and region round trips reuse
    /// them instead of analysing again; they last until the engine is replaced by a new file.
    analysis_cache: std::collections::HashMap<AnalysisKey, AnalysisResult>,
    /// Analyses saved in the opened FNS, restored into `analysis_cache` on first use.
    stored_analyses: std::collections::HashMap<AnalysisKey, crate::loop_state::StoredAnalysis>,
    /// Play ticks where the live silence timeout ended a subsong before its resolved end. The
    /// earliest wins; Reanalyze and Rescan clear them.
    silence_cuts: std::collections::HashMap<AnalysisKey, u64>,
    /// Subsongs whose Reanalyze or Rescan result has not arrived; only a fresh analysis
    /// satisfies them.
    forced_analyses: std::collections::HashSet<AnalysisKey>,
    /// Counts changes to saved analysis data that the host has not been told about by any
    /// other call: recorded silence cuts and analysis results that fill in or change points.
    analysis_revision: u64,
    /// Last known points per subsong (from the opened FNS, then from each accepted result),
    /// so a result only counts as a change when it adds or alters them.
    known_points: std::collections::HashMap<AnalysisKey, (crate::LoopAnalysis, bool)>,
    loop_override: Option<ResolvedLoopState>,
    loop_count_override: Option<u64>,
    /// Mixer settings edited through [`Self::set_mixer_config`], per zero-based subsong. A
    /// subsong reload (stop, region or board change, returning to it) restores its edits;
    /// subsongs never edited load their FNS or hardware defaults.
    mixer_edits: BTreeMap<u8, ChiptuneMixerConfig>,
    memory_hooks: crate::ChiptuneMemoryHooks,
}

impl ChiptuneEngine {
    /// Loads the file stopped at its starting subsong.
    pub fn open(bytes: impl Into<Arc<[u8]>>, options: EngineOptions) -> Result<Self, EngineError> {
        Self::open_with_memory_hooks(bytes, options, crate::ChiptuneMemoryHooks::default())
    }

    /// Loads a file with host allocator scopes for background analysis and seek jobs.
    pub fn open_with_memory_hooks(
        bytes: impl Into<Arc<[u8]>>,
        options: EngineOptions,
        memory_hooks: crate::ChiptuneMemoryHooks,
    ) -> Result<Self, EngineError> {
        if options.sample_rate == 0 {
            return Err(EngineError::InvalidSampleRate);
        }
        let input = bytes.into();
        let (bytes, fns) = if input.starts_with(b"FNSF") {
            let fns = flutz_format_nsf::read_fns(&input).map_err(EngineError::Format)?;
            (Arc::<[u8]>::from(fns.source.bytes.clone()), Some(fns))
        } else {
            (input, None)
        };
        let file = nsf_format::parse(&bytes).map_err(EngineError::Parse)?;
        let header = file.header();
        let regions = header.regions;
        let mut options = options;
        if let Some(timeout_ms) = fns
            .as_ref()
            .and_then(|file| file.defaults.silence_timeout_ms)
        {
            options.silence_timeout_ms = u64::from(timeout_ms);
        }
        options.silence_timeout_ms = clamp_silence_timeout_ms(options.silence_timeout_ms);
        let order = SubsongOrder::new(header.songs, header.starting_song);
        let base_options = options;
        options = resolve_engine_options(fns.as_ref(), &bytes, order.first(), base_options)?;
        let length = resolve_play_length(
            fns.as_ref(),
            &bytes,
            order.first(),
            options.region,
            options.track_length_ms,
            None,
        )?;
        let mixer_config = load_mixer_config(
            &file,
            fns.as_ref(),
            order.first(),
            options.mode,
            options.master_defaults,
        )?;
        let apu_mixe_gains = apu_mixe_gains(&file);
        let vrc6_mixe_millibels = vrc6_mixe_millibels(&file);
        let playback = start_playback(
            &file,
            options,
            order.first(),
            length,
            fns.as_ref(),
            &bytes,
            MixerAdapterSettings {
                config: &mixer_config,
                apu_mixe_gains,
                vrc6_mixe_millibels,
            },
        )?;
        let stored_analyses = fns
            .as_ref()
            .map(|fns| stored_analyses(fns, header.songs))
            .unwrap_or_default();
        let silence_cuts = stored_analyses
            .iter()
            .filter_map(|(key, stored)| stored.silence_cut.map(|tick| (*key, tick)))
            .collect();
        let known_points = stored_analyses
            .iter()
            .map(|(key, stored)| (*key, (stored.analysis.clone(), stored.authoritative)))
            .collect();
        let mut engine = Self {
            clock: playback.machine.clock_profile(),
            analyzer: AnalysisQueue::new(Arc::clone(&bytes), memory_hooks.analysis.clone()),
            bytes,
            fns,
            regions,
            base_options,
            options,
            mixer_config,
            order,
            state: TransportState::Stopped,
            playback,
            seek: None,
            analysis: None,
            analysis_cache: std::collections::HashMap::new(),
            stored_analyses,
            silence_cuts,
            forced_analyses: std::collections::HashSet::new(),
            analysis_revision: 0,
            known_points,
            loop_override: None,
            loop_count_override: None,
            mixer_edits: BTreeMap::new(),
            memory_hooks,
        };
        engine.start_analysis_if_needed()?;
        engine.queue_background_analyses()?;
        Ok(engine)
    }

    pub fn options(&self) -> EngineOptions {
        self.options
    }

    /// Resolved strip and master settings for both render modes.
    pub fn mixer_config(&self) -> &ChiptuneMixerConfig {
        &self.mixer_config
    }

    /// Replaces mixer settings and applies them at the next render-block boundary.
    pub fn set_mixer_config(
        &mut self,
        mut mixer_config: ChiptuneMixerConfig,
    ) -> Result<(), EngineError> {
        mixer_config.set_mode(self.options.mode);
        for strip in self.mixer_config.strips() {
            if mixer_config
                .controls_for(self.options.mode, strip.channel)
                .is_none()
            {
                return Err(EngineError::MixerConfig(MixerConfigError::UnknownChannel(
                    strip.channel,
                )));
            }
        }
        if self.options.mode == RenderMode::Authentic {
            authentic_channel_controls(&mixer_config)?;
        }
        self.mixer_edits
            .insert(self.playback.song, mixer_config.clone());
        self.mixer_config = mixer_config;
        self.sync_mixer_config()
    }

    /// Mixer settings edited this session for subsong `song` (zero-based), if any.
    pub fn subsong_mixer_edit(&self, song: u8) -> Option<&ChiptuneMixerConfig> {
        self.mixer_edits.get(&song)
    }

    /// True when the active mode's strips and master match their hardware defaults.
    pub fn is_reference_mix(&self) -> bool {
        self.mixer_config.is_hardware_default()
    }

    /// Switches renderers before the next rendered block without restarting the hardware.
    pub fn set_render_mode(&mut self, mode: RenderMode) -> Result<(), EngineError> {
        if mode == self.options.mode {
            return Ok(());
        }
        let mut mixer_config = self.mixer_config.clone();
        mixer_config.set_mode(mode);
        let output = new_output(
            mode,
            self.clock,
            self.options.sample_rate,
            self.options.board,
            &mixer_config,
            self.playback.apu_mixe_gains,
            self.playback.vrc6_mixe_millibels,
        )?;
        self.playback.output = output;
        self.options.mode = mode;
        self.mixer_config = mixer_config;
        let checkpoint = self.playback.machine.checkpoint();
        resync_output(&mut self.playback, self.clock, &checkpoint)
    }

    /// Changes output sample rate before the next rendered block, rebuilding renderers only.
    pub fn set_sample_rate(&mut self, sample_rate: u32) -> Result<(), EngineError> {
        if sample_rate == 0 {
            return Err(EngineError::InvalidSampleRate);
        }
        if sample_rate == self.options.sample_rate {
            return Ok(());
        }
        let authentic_controls = authentic_channel_controls(&self.mixer_config)?;
        let apu_mixe_gains = self.playback.apu_mixe_gains;
        let _vrc6_mixe_millibels = self.playback.vrc6_mixe_millibels;
        match &mut self.playback.output {
            Output::Enhanced {
                renderer,
                filters,
                settle_filters,
                ..
            } => {
                #[cfg(feature = "vrc6")]
                let mut next_renderer = EnhancedRenderer::new(self.clock, sample_rate)
                    .map_err(EngineError::Enhanced)?;
                #[cfg(not(feature = "vrc6"))]
                let next_renderer = EnhancedRenderer::new(self.clock, sample_rate)
                    .map_err(EngineError::Enhanced)?;
                #[cfg(feature = "vrc6")]
                next_renderer.set_vrc6_mixe_millibels(_vrc6_mixe_millibels);
                let next_filters = [
                    BoardFilter::new(self.options.board, sample_rate)
                        .map_err(EngineError::Authentic)?,
                    BoardFilter::new(self.options.board, sample_rate)
                        .map_err(EngineError::Authentic)?,
                ];
                **renderer = next_renderer;
                *filters = next_filters;
                *settle_filters = true;
            }
            Output::Authentic { renderer, .. } => {
                let mut next_renderer =
                    AuthenticRenderer::new(self.clock, sample_rate, self.options.board)
                        .map_err(EngineError::Authentic)?;
                authentic_controls.apply(&mut next_renderer)?;
                next_renderer
                    .set_mixe_gains(apu_mixe_gains[0], apu_mixe_gains[1])
                    .map_err(EngineError::Authentic)?;
                #[cfg(feature = "vrc6")]
                next_renderer
                    .set_vrc6_mixe_millibels(_vrc6_mixe_millibels)
                    .map_err(EngineError::Authentic)?;
                **renderer = next_renderer;
            }
        }
        self.options.sample_rate = sample_rate;
        let checkpoint = self.playback.machine.checkpoint();
        resync_output(&mut self.playback, self.clock, &checkpoint)?;
        self.playback.origin.frames = self
            .clock
            .frames_before(self.playback.origin.at, sample_rate);
        self.playback.end_frame =
            resolved_end_frame(&self.playback, self.clock, self.options, self.fns.as_ref());
        Ok(())
    }

    fn sync_mixer_config(&mut self) -> Result<(), EngineError> {
        let mode = self.options.mode;
        let mut config = self.mixer_config.clone();
        config.set_mode(mode);
        let strips = config.strips();
        let master = config.master_for(mode);
        let authentic_controls = authentic_channel_controls(&config)?;
        match &mut self.playback.output {
            Output::Enhanced {
                strips: output_strips,
                mixer,
                master_pan,
                ..
            } => {
                *output_strips = strips;
                mixer.set_settings(mixer_settings(master));
                *master_pan = master.pan;
            }
            Output::Authentic {
                renderer,
                strips,
                mixer,
                master_pan,
                ..
            } => {
                authentic_controls.apply(renderer)?;
                *strips = config.strips();
                mixer.set_settings(mixer_settings(master));
                *master_pan = master.pan;
            }
        }
        Ok(())
    }

    /// Changes the board output filter before the next rendered block.
    pub fn set_board_profile(&mut self, board: BoardProfile) -> Result<(), EngineError> {
        if board == self.options.board {
            return Ok(());
        }
        match &mut self.playback.output {
            Output::Enhanced {
                filters,
                settle_filters,
                ..
            } => {
                let next_filters = [
                    BoardFilter::new(board, self.options.sample_rate)
                        .map_err(EngineError::Authentic)?,
                    BoardFilter::new(board, self.options.sample_rate)
                        .map_err(EngineError::Authentic)?,
                ];
                *filters = next_filters;
                *settle_filters = true;
            }
            Output::Authentic { renderer, .. } => renderer
                .set_board_profile(board)
                .map_err(EngineError::Authentic)?,
        }
        self.options.board = board;
        Ok(())
    }

    /// Restarts the current subsong using the new region's hardware clock.
    pub fn set_region(&mut self, region: Region) -> Result<(), EngineError> {
        if region == self.options.region {
            return Ok(());
        }
        let previous_region = self.options.region;
        let song = self.playback.song;
        self.options.region = region;
        if let Err(error) = self.load_subsong(song) {
            self.options.region = previous_region;
            return Err(error);
        }
        self.clock = self.playback.machine.clock_profile();
        Ok(())
    }

    pub fn order(&self) -> SubsongOrder {
        self.order
    }

    pub fn state(&self) -> TransportState {
        self.state
    }

    /// Zero-based current subsong.
    pub fn current_subsong(&self) -> u8 {
        self.playback.song
    }

    /// Play deadlines reached in the current subsong.
    pub fn play_tick(&self) -> u64 {
        self.playback.machine.play_ticks_started()
    }

    /// Play tick at audio frame 0: the first PLAY deadline after INIT returned.
    pub fn audio_origin_play_tick(&self) -> u64 {
        self.playback.origin.play_tick
    }

    /// Output frames played in the current subsong since its audio origin.
    pub fn position_frames(&self) -> u64 {
        self.playback.frames - self.playback.origin.frames
    }

    /// Read-only view of the hardware, for diagnostics.
    pub fn machine(&self) -> &NsfMachine {
        &self.playback.machine
    }

    /// Checkpoints cached for the current subsong.
    pub fn checkpoints(&self) -> &CheckpointCache {
        &self.playback.checkpoints
    }

    pub fn resolved_length(&self) -> ResolvedPlayLength {
        self.playback.length
    }

    /// Resolved subsong length in output frames, without loop repeats or silence timeouts.
    pub fn resolved_length_frames(&self) -> u64 {
        self.playback
            .end_frame
            .saturating_sub(self.playback.origin.frames)
    }

    pub fn loop_analysis(&self) -> Option<&crate::LoopAnalysis> {
        self.playback
            .analysis_result
            .as_ref()
            .map(|result| &result.analysis)
    }

    /// Effective loop range relative to the audio origin, in play ticks, for host timelines.
    pub fn loop_range_play_ticks(&self) -> Option<(u64, u64)> {
        if self.playback.loop_state == ResolvedLoopState::Off {
            return None;
        }
        let length = self.playback.length.play_ticks.0;
        if !self.playback.silence_cut
            && !self
                .playback
                .analysis_result
                .as_ref()
                .is_some_and(|result| result.analysis.proven_silence_end)
        {
            if let Some(window) = &self.playback.loop_window {
                let origin = self.playback.origin.play_tick;
                return Some((
                    window.start.saturating_sub(origin).min(length),
                    window.end.saturating_sub(origin).min(length),
                ));
            }
        }
        Some((0, length))
    }

    pub fn is_analyzing(&self) -> bool {
        self.analysis.is_some()
    }

    /// Subsong analyses still waiting or running in the background, including the current
    /// subsong's. Finished ones are kept for [`Self::analysis_records`].
    pub fn background_analyses_remaining(&self) -> usize {
        self.analyzer.remaining()
    }

    /// Subsongs with known analysis data (finished this session or saved in the FNS), and the
    /// file's subsong count.
    pub fn analysis_progress(&self) -> (usize, usize) {
        let mut known = [false; 256];
        for key in self.analysis_cache.keys().chain(self.stored_analyses.keys()) {
            known[usize::from(key.song)] = true;
        }
        let total = usize::from(self.order.songs());
        (known[..total].iter().filter(|known| **known).count(), total)
    }

    /// Finished and saved analyses as FNS `ANLS` records, for writing into a saved FNS so a
    /// reopened file loops without analysing again. Payloads are defined by this engine.
    pub fn analysis_records(&self) -> Vec<flutz_format_nsf::AnalysisRecord> {
        let mut keys: Vec<AnalysisKey> = self
            .analysis_cache
            .keys()
            .chain(self.stored_analyses.keys())
            .copied()
            .collect();
        keys.sort_by_key(|key| (key.song, region_order(key.region), key.stop_on_silence));
        keys.dedup();
        keys.into_iter()
            .filter_map(|key| {
                let extras = |authoritative| crate::loop_state::PayloadExtras {
                    authoritative,
                    silence_cut: self.silence_cuts.get(&key).copied(),
                };
                let payload = if let Some(result) = self.analysis_cache.get(&key) {
                    crate::loop_state::encode_payload(
                        key.region,
                        key.stop_on_silence,
                        &result.analysis,
                        result.loop_state.as_deref(),
                        extras(result.authoritative),
                    )
                } else {
                    let stored = self.stored_analyses.get(&key)?;
                    crate::loop_state::encode_payload(
                        key.region,
                        key.stop_on_silence,
                        &stored.analysis,
                        stored.loop_state.as_deref(),
                        extras(stored.authoritative),
                    )
                };
                Some(flutz_format_nsf::AnalysisRecord {
                    subsong_index: u64::from(key.song),
                    payload,
                })
            })
            .collect()
    }

    pub fn wait_for_analysis(&mut self) -> Result<(), EngineError> {
        self.finish_analysis()
    }

    /// Collects finished analysis without rendering, changing transport state, or waiting on
    /// an unfinished job. Hosts call this while paused/stopped as well as during playback.
    pub fn poll_analysis(&mut self) -> Result<bool, EngineError> {
        let Some(done) = self.analyzer.try_recv() else {
            return Ok(false);
        };
        self.accept_analysis(done)?;
        self.receive_analysis_results()?;
        Ok(true)
    }

    /// Analyses the current subsong again from scratch: length, loop points and silence. Its
    /// cached, saved and silence-cut results are dropped; until the new result arrives,
    /// playback keeps the old values. The result then replaces them, including a length the
    /// file declares, and is saved by [`Self::analysis_records`]. Other subsongs are untouched.
    pub fn reanalyze_current_subsong(&mut self) -> Result<(), EngineError> {
        self.receive_analysis_results()?;
        let key = self.current_analysis_key();
        self.forget_analysis(key);
        self.analyzer.prioritize(key, AnalysisJob::Analyze);
        self.analysis = Some(key);
        Ok(())
    }

    /// [`Self::reanalyze_current_subsong`] for every subsong of the file, the current one
    /// first, then the rest in play order. All earlier results and silence cuts are dropped.
    pub fn rescan_all_subsongs(&mut self) -> Result<(), EngineError> {
        self.receive_analysis_results()?;
        let current = self.current_analysis_key();
        let mut keys = vec![current];
        let songs = self.order.songs();
        for offset in 1..u16::from(songs) {
            let song = u8::try_from((u16::from(current.song) + offset) % u16::from(songs))
                .expect("subsong index is below the u8 song count");
            keys.push(self.analysis_key_for(song)?);
        }
        self.analysis_cache.clear();
        self.stored_analyses.clear();
        self.silence_cuts.clear();
        self.forced_analyses = keys.iter().copied().collect();
        self.analyzer
            .replace_all(keys.into_iter().map(|key| (key, AnalysisJob::Analyze)));
        self.analysis = Some(current);
        Ok(())
    }

    /// Increases whenever saved analysis data changes without a host call: a live silence
    /// cut is recorded, or an analysis result fills in missing points or changes known ones.
    /// Hosts compare it to mark the file as having unsaved changes.
    pub fn analysis_revision(&self) -> u64 {
        self.analysis_revision
    }

    /// Play ticks from the audio origin at which the live silence timeout ended the current
    /// subsong early, when one was recorded; it caps [`Self::resolved_length`].
    pub fn silence_cut_play_ticks(&self) -> Option<u64> {
        self.silence_cuts
            .get(&self.current_analysis_key())
            .map(|tick| tick.saturating_sub(self.playback.origin.play_tick))
    }

    fn current_analysis_key(&self) -> AnalysisKey {
        AnalysisKey {
            song: self.playback.song,
            region: self.options.region,
            stop_on_silence: self.options.unresolved_silence_action
                != UnresolvedSilenceAction::Continue,
        }
    }

    fn analysis_key_for(&self, song: u8) -> Result<AnalysisKey, EngineError> {
        if song == self.playback.song {
            return Ok(self.current_analysis_key());
        }
        let options =
            resolve_engine_options(self.fns.as_ref(), &self.bytes, song, self.base_options)?;
        Ok(AnalysisKey {
            song,
            region: options.region,
            stop_on_silence: options.unresolved_silence_action != UnresolvedSilenceAction::Continue,
        })
    }

    fn forget_analysis(&mut self, key: AnalysisKey) {
        self.analysis_cache.remove(&key);
        self.stored_analyses.remove(&key);
        self.silence_cuts.remove(&key);
        self.forced_analyses.insert(key);
    }

    /// Starts or resumes output. Pending length and loop analysis keeps running and is applied
    /// by [`Self::render_interleaved`] at the first block boundary after it finishes; call
    /// [`Self::wait_for_analysis`] first to play with the analyzed length from frame 0.
    pub fn play(&mut self) {
        self.state = TransportState::Playing;
    }

    /// Overrides the resolved loop state for this and later subsongs; `None` restores the
    /// per-subsong value resolved from FNS settings and engine options.
    pub fn set_loop_override(
        &mut self,
        state: Option<ResolvedLoopState>,
    ) -> Result<(), EngineError> {
        self.loop_override = state;
        self.apply_loop_overrides()
    }

    /// Overrides the number of passes a counted loop plays (at least one) for this and later
    /// subsongs; `None` restores the per-subsong value resolved from FNS settings and options.
    pub fn set_loop_count_override(&mut self, count: Option<u64>) -> Result<(), EngineError> {
        self.loop_count_override = count.map(|count| count.max(1));
        self.apply_loop_overrides()
    }

    fn apply_loop_overrides(&mut self) -> Result<(), EngineError> {
        let (resolved_state, resolved_count) = resolve_loop_settings(
            self.fns.as_ref(),
            &self.bytes,
            self.playback.song,
            self.options,
        )?;
        self.playback.loop_state = self.loop_override.unwrap_or(resolved_state);
        self.playback.loop_count = self.loop_count_override.unwrap_or(resolved_count);
        if self.analysis.is_none() && self.playback.analysis_result.is_none() {
            self.start_analysis_if_needed()?;
        }
        Ok(())
    }

    pub fn loop_override(&self) -> Option<ResolvedLoopState> {
        self.loop_override
    }

    pub fn loop_count_override(&self) -> Option<u64> {
        self.loop_count_override
    }

    /// Passes a counted loop plays for the current subsong.
    pub fn loop_count(&self) -> u64 {
        self.playback.loop_count
    }

    /// Changes the live silence cut-off; 0 disables it, nonzero values are at least 500 ms.
    /// Silence already counted in the current subsong carries over.
    pub fn set_silence_timeout_ms(&mut self, timeout_ms: u64) {
        self.options.silence_timeout_ms = clamp_silence_timeout_ms(timeout_ms);
    }

    pub fn silence_timeout_ms(&self) -> u64 {
        self.options.silence_timeout_ms
    }

    /// Loop state in effect for the current subsong.
    pub fn loop_state(&self) -> ResolvedLoopState {
        self.playback.loop_state
    }

    /// Starts a seek to the last play tick at or before output frame `frame` of the current
    /// subsong, counted from its audio origin; see [`Self::seek_to_play_tick`].
    pub fn seek_to_frame(&mut self, frame: u64) {
        let target = self.playback.origin.frames.saturating_add(frame);
        let origin_tick = self.playback.origin.play_tick;
        let mut low = origin_tick;
        let mut high = origin_tick.saturating_add(1);
        while tick_frame(&self.playback, self.clock, self.options, high) <= target {
            low = high;
            high = origin_tick.saturating_add((high - origin_tick).saturating_mul(2));
            if high == u64::MAX {
                break;
            }
        }
        while high - low > 1 {
            let mid = low + (high - low) / 2;
            if tick_frame(&self.playback, self.clock, self.options, mid) <= target {
                low = mid;
            } else {
                high = mid;
            }
        }
        self.seek_to_play_tick(low);
    }

    /// Holds the position; output is silence until [`Self::play`].
    pub fn pause(&mut self) {
        if self.state == TransportState::Playing {
            self.state = TransportState::Paused;
        }
    }

    /// Returns to the start of the current subsong.
    pub fn stop(&mut self) -> Result<(), EngineError> {
        self.state = TransportState::Stopped;
        self.load_subsong(self.playback.song)
    }

    /// Starts subsong `index` (zero-based) from its beginning; the transport state is kept.
    pub fn select_subsong(&mut self, index: u8) -> Result<(), EngineError> {
        if index >= self.order.songs() {
            return Err(EngineError::InvalidSubsong {
                index,
                songs: self.order.songs(),
            });
        }
        self.load_subsong(index)
    }

    /// Starts a seek to play tick `target` of the current subsong on a worker thread. Output is
    /// silence until the seek lands; [`Self::wait_for_seek`] blocks until it does. Targets
    /// before [`Self::audio_origin_play_tick`] land on the audio origin.
    pub fn seek_to_play_tick(&mut self, target: u64) {
        self.seek = None;
        let target = target.max(self.playback.origin.play_tick);
        let current = self.playback.machine.play_ticks_started();
        // The live machine is the nearest start when it is still before the target.
        let from = match self.playback.checkpoints.at_or_before(target) {
            Some((tick, _)) if current < target && current > tick => {
                Some(self.playback.machine.checkpoint())
            }
            Some((_, checkpoint)) => Some(checkpoint.clone()),
            None if current < target => Some(self.playback.machine.checkpoint()),
            None => None,
        };
        let bytes = Arc::clone(&self.bytes);
        let region = self.options.region;
        let song = self.playback.song;
        let memory = self.memory_hooks.seek.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let worker = thread::spawn(move || {
            let _memory = memory.as_ref().map(|bind| bind());
            let result = seek_checkpoint_cancellable(
                &bytes,
                region,
                song,
                target,
                from.as_ref(),
                Some(&worker_cancelled),
            );
            drop(from);
            result
        });
        self.seek = Some(PendingSeek {
            song,
            target,
            worker: Some(worker),
            cancelled,
        });
    }

    pub fn is_seeking(&self) -> bool {
        self.seek.is_some()
    }

    /// Target of an in-flight seek as (play tick, output frames since the audio origin), so a
    /// host can show the requested position before the seek lands.
    pub fn pending_seek(&self) -> Option<(u64, u64)> {
        let target = self.seek.as_ref()?.target;
        let frames = tick_frame(&self.playback, self.clock, self.options, target)
            .saturating_sub(self.playback.origin.frames);
        Some((target, frames))
    }

    /// Blocks until a pending seek lands.
    pub fn wait_for_seek(&mut self) -> Result<(), EngineError> {
        match self.seek.take() {
            Some(seek) => self.finish_seek(seek),
            None => Ok(()),
        }
    }

    /// Post-fader level of each mixer strip over the last 40–80 ms, in strip order, at channel
    /// full scale: 1.0 is the channel's highest DAC level at strip volume 1.0. Periodic channels
    /// read their stem's swing, so a held DC level (a halted triangle, an idle DMC) reads 0;
    /// noise reads twice its mean. Band-limited edges can overshoot 1.0 slightly. Empty in
    /// Authentic mode, whose channels are mixed by the hardware model into one stream before
    /// the mixer.
    pub fn channel_meters(&self) -> Vec<(ChannelId, MeterReading)> {
        match &self.playback.output {
            Output::Enhanced { strips, meters, .. } => strips
                .iter()
                .enumerate()
                .map(|(index, strip)| {
                    (
                        strip.channel,
                        meters.get(index).copied().unwrap_or_default(),
                    )
                })
                .collect(),
            Output::Authentic { .. } => Vec::new(),
        }
    }

    /// Each mixer strip's contribution to the engine output over the last 40–80 ms, in strip
    /// order, in output sample units: 1.0 is the level at which the output clips. Includes the
    /// strip fader, the chip's mix weighting and headroom, and the master volume, so channels
    /// read relative to the whole mix. Held DC reads 0, as in `channel_meters`. Empty in
    /// Authentic mode.
    pub fn channel_mix_meters(&self) -> Vec<(ChannelId, MeterReading)> {
        match &self.playback.output {
            Output::Enhanced {
                strips, mix_meters, ..
            } => strips
                .iter()
                .enumerate()
                .map(|(index, strip)| {
                    (
                        strip.channel,
                        mix_meters.get(index).copied().unwrap_or_default(),
                    )
                })
                .collect(),
            Output::Authentic { .. } => Vec::new(),
        }
    }

    /// Decoded state of every mixer-strip channel at the end of the last rendered block, in strip
    /// order. Channels of chips the machine does not emulate stay at their defaults.
    pub fn channel_states(&self) -> &[ChannelState] {
        &self.playback.channel_states
    }

    /// Frequency of `channel` playing `period` on the current region's clock, or `None` when the
    /// channel is unpitched, uses a chip-specific pitch rule, or is not emulated.
    pub fn channel_frequency_hz(&self, channel: ChannelId, period: u32) -> Option<f64> {
        self.playback
            .machine
            .channel_descriptors()
            .find(|descriptor| descriptor.id == channel)?
            .period_rule
            .frequency_hz(&self.clock, period)
    }

    /// True when the source file declares `region` as supported.
    pub fn region_is_native(&self, region: Region) -> bool {
        let region = match region {
            Region::Ntsc => nsf_format::Region::Ntsc,
            Region::Pal => nsf_format::Region::Pal,
        };
        self.regions.supports(region)
    }

    /// Original NSF, NSFe or NSF2 bytes; for an FNS file, its embedded source.
    pub fn source_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The FNS project the engine was opened from, if any.
    pub fn fns(&self) -> Option<&flutz_format_nsf::FnsFile> {
        self.fns.as_ref()
    }

    /// Fills interleaved stereo `output`. Stopped, paused or seeking engines write silence and
    /// keep their position. At the end of a subsong the next one in order starts in the same
    /// call; after the last one the engine signals end of file and stops.
    pub fn render_interleaved(&mut self, output: &mut [f32]) -> Result<RenderReport, EngineError> {
        if !output.len().is_multiple_of(2) {
            return Err(EngineError::OddOutputLength(output.len()));
        }
        if self.seek.as_ref().is_some_and(|seek| {
            seek.worker
                .as_ref()
                .is_some_and(|worker| worker.is_finished())
        }) {
            self.wait_for_seek()?;
        }
        self.receive_analysis_results()?;
        let mut report = RenderReport::default();
        if self.state != TransportState::Playing || self.seek.is_some() {
            if let Output::Enhanced {
                meters,
                mix_meters,
                swing_meters,
                ..
            } = &mut self.playback.output
            {
                meters.fill(MeterReading::default());
                mix_meters.fill(MeterReading::default());
                swing_meters.iter_mut().for_each(SwingMeter::reset);
            }
            output.fill(0.0);
            return Ok(report);
        }
        let mut written = 0;
        while written < output.len() {
            if self.handle_loop_or_silence_boundary(&mut report, output, written)? {
                if self.state != TransportState::Playing {
                    break;
                }
                continue;
            }
            let remaining_in_song = self.playback.end_frame.saturating_sub(self.playback.frames);
            if remaining_in_song == 0 {
                if self.playback.loop_state != ResolvedLoopState::Off
                    && (self.playback.loop_window.is_none()
                        || self.playback.silence_cut
                        || self
                            .playback
                            .analysis_result
                            .as_ref()
                            .is_some_and(|result| result.analysis.proven_silence_end))
                {
                    let completed = self.playback.loop_passes_completed.saturating_add(1);
                    if self.playback.loop_state == ResolvedLoopState::Infinite
                        || completed < self.playback.loop_count.max(1)
                    {
                        let checkpoint = self.playback.origin.checkpoint.clone();
                        self.playback.loop_passes_completed = completed;
                        self.restore_checkpoint(&checkpoint)?;
                        continue;
                    }
                }
                self.finish_subsong(&mut report, output, written)?;
                if report.end_of_file {
                    break;
                }
                continue;
            }
            let frames = ((output.len() - written) / 2)
                .min(MAX_BLOCK_FRAMES)
                .min(usize::try_from(remaining_in_song).unwrap_or(usize::MAX))
                .min(self.frames_until_analysis_boundary());
            if frames == 0 {
                continue;
            }
            let block = &mut output[written..written + frames * 2];
            let (budget_exhaustions, events_by_chip) = self.render_block(block)?;
            report.budget_exhaustions += budget_exhaustions;
            for (total, count) in report.events_by_chip.iter_mut().zip(events_by_chip) {
                *total = total.saturating_add(count);
            }
            written += frames * 2;
            report.frames_played += frames;
            if self
                .playback
                .silence
                .expired(self.options.silence_timeout_ms, self.options.sample_rate)
            {
                self.record_silence_cut();
                self.end_silent_subsong(&mut report, output, written)?;
                if report.end_of_file {
                    break;
                }
            }
        }
        Ok(report)
    }

    /// The live silence timeout fired: a subsong looping forever restarts from its audio origin,
    /// any other moves on as if it had ended.
    fn end_silent_subsong(
        &mut self,
        report: &mut RenderReport,
        output: &mut [f32],
        written: usize,
    ) -> Result<(), EngineError> {
        if self.playback.loop_state == ResolvedLoopState::Infinite {
            let checkpoint = self.playback.origin.checkpoint.clone();
            self.restore_checkpoint(&checkpoint)?;
            self.playback.silence.reset(false);
            Ok(())
        } else {
            self.finish_subsong(report, output, written)
        }
    }

    fn load_subsong(&mut self, song: u8) -> Result<(), EngineError> {
        // The previous subsong's analysis keeps running in the background.
        self.analysis = None;
        self.seek = None;
        let file = nsf_format::parse(&self.bytes).map_err(EngineError::Parse)?;
        let options = if song == self.playback.song {
            self.options
        } else {
            resolve_engine_options(self.fns.as_ref(), &self.bytes, song, self.base_options)?
        };
        let length = resolve_play_length(
            self.fns.as_ref(),
            &self.bytes,
            song,
            options.region,
            options.track_length_ms,
            None,
        )?;
        let mixer_config = match self.mixer_edits.get(&song) {
            Some(edited) => {
                let mut edited = edited.clone();
                edited.set_mode(options.mode);
                edited
            }
            None => load_mixer_config(
                &file,
                self.fns.as_ref(),
                song,
                options.mode,
                options.master_defaults,
            )?,
        };
        let apu_mixe_gains = apu_mixe_gains(&file);
        let vrc6_mixe_millibels = vrc6_mixe_millibels(&file);
        self.playback = start_playback(
            &file,
            options,
            song,
            length,
            self.fns.as_ref(),
            &self.bytes,
            MixerAdapterSettings {
                config: &mixer_config,
                apu_mixe_gains,
                vrc6_mixe_millibels,
            },
        )?;
        self.options = options;
        self.mixer_config = mixer_config;
        if let Some(state) = self.loop_override {
            self.playback.loop_state = state;
        }
        if let Some(count) = self.loop_count_override {
            self.playback.loop_count = count;
        }
        self.start_analysis_if_needed()
    }

    fn start_analysis_if_needed(&mut self) -> Result<(), EngineError> {
        self.analysis = None;
        // Results the worker already sent count as finished.
        self.receive_analysis_results()?;
        let key = self.current_analysis_key();
        self.apply_silence_cut();
        let needs_length_analysis = matches!(
            self.playback.length.source,
            flutz_format_nsf::LengthResolution::DefaultLength
                | flutz_format_nsf::LengthResolution::Preference
        );
        // Reanalyze, Rescan and silence-cut results apply even where the file declares a length.
        let has_override = self.forced_analyses.contains(&key)
            || self.silence_cuts.contains_key(&key)
            || self
                .analysis_cache
                .get(&key)
                .is_some_and(|result| result.authoritative)
            || self
                .stored_analyses
                .get(&key)
                .is_some_and(|stored| stored.authoritative);
        if !needs_length_analysis
            && !has_override
            && self.playback.loop_state == ResolvedLoopState::Off
            && self.options.unresolved_silence_action == UnresolvedSilenceAction::Continue
        {
            return Ok(());
        }
        if let Some(result) = self.analysis_cache.get(&key).cloned() {
            return self.apply_analysis(result);
        }
        let stored = self.stored_analyses.get(&key).cloned();
        if let Some(stored) = &stored {
            if let Some(result) =
                crate::loop_state::try_restore_saved(&self.bytes, key.song, stored)?
            {
                self.analysis_cache.insert(key, result.clone());
                return self.apply_analysis(result);
            }
        }
        let job = match stored {
            Some(stored) => AnalysisJob::Restore(stored),
            None => AnalysisJob::Analyze,
        };
        self.analyzer.prioritize(key, job);
        self.analysis = Some(key);
        Ok(())
    }

    /// Queues every subsong without a finished or saved analysis, in play order from the
    /// current subsong, keyed by each subsong's own resolved region and silence setting.
    fn queue_background_analyses(&mut self) -> Result<(), EngineError> {
        let songs = self.order.songs();
        let current = self.playback.song;
        for offset in 1..u16::from(songs) {
            let song = u8::try_from((u16::from(current) + offset) % u16::from(songs))
                .expect("subsong index is below the u8 song count");
            let options =
                resolve_engine_options(self.fns.as_ref(), &self.bytes, song, self.base_options)?;
            let key = AnalysisKey {
                song,
                region: options.region,
                stop_on_silence: options.unresolved_silence_action
                    != UnresolvedSilenceAction::Continue,
            };
            if !self.analysis_cache.contains_key(&key) && !self.stored_analyses.contains_key(&key) {
                self.analyzer.enqueue(key, AnalysisJob::Analyze);
            }
        }
        Ok(())
    }

    /// Takes results the worker has sent so far without waiting.
    fn receive_analysis_results(&mut self) -> Result<(), EngineError> {
        while let Some(done) = self.analyzer.try_recv() {
            self.accept_analysis(done)?;
        }
        Ok(())
    }

    fn finish_analysis(&mut self) -> Result<(), EngineError> {
        self.receive_analysis_results()?;
        while self.analysis.is_some() {
            let done = self.analyzer.recv()?;
            self.accept_analysis(done)?;
        }
        Ok(())
    }

    /// Caches a result and applies it when the current subsong is waiting for it. Errors are
    /// reported only for the current subsong; other subsongs are analysed again when selected.
    /// A Reanalyze or Rescan request is satisfied only by a fresh analysis, which then
    /// replaces declared lengths.
    fn accept_analysis(
        &mut self,
        done: crate::analysis_queue::JobResult,
    ) -> Result<(), EngineError> {
        let key = done.key;
        let current = self.analysis == Some(key);
        let forced = self.forced_analyses.contains(&key);
        match done.result {
            Ok(_) if forced && !done.fresh => {}
            Ok(mut result) => {
                if forced {
                    self.forced_analyses.remove(&key);
                    result.authoritative = true;
                }
                let points = (result.analysis.clone(), result.authoritative);
                if self.known_points.get(&key) != Some(&points) {
                    self.known_points.insert(key, points);
                    self.analysis_revision += 1;
                }
                self.analysis_cache.insert(key, result.clone());
                if current {
                    self.analysis = None;
                    self.apply_analysis(result)?;
                }
            }
            Err(EngineError::AnalysisCancelled) => {}
            Err(error) if current => {
                self.analysis = None;
                return Err(error);
            }
            Err(_) => {}
        }
        Ok(())
    }

    /// Applies a finished analysis of the current subsong: analysed length, loop window and
    /// its checkpoints.
    fn apply_analysis(&mut self, result: AnalysisResult) -> Result<(), EngineError> {
        let origin_tick = self.playback.origin.play_tick;
        let mut window = match (result.analysis.loop_start, result.analysis.loop_end) {
            // A loop that starts before the audio origin repeats with the same period
            // from the origin, since the hardware is deterministic.
            (Some(start), Some(end)) if start < origin_tick => Some(LoopWindow {
                start: origin_tick,
                end: end + (origin_tick - start),
                checkpoint: self.playback.origin.checkpoint.clone(),
            }),
            (Some(start), Some(end)) => {
                result
                    .loop_start_checkpoint
                    .clone()
                    .map(|checkpoint| LoopWindow {
                        start,
                        end,
                        checkpoint,
                    })
            }
            _ => None,
        };
        if let Some(window) = &mut window {
            let minimum_ticks = minimum_analysis_ticks(
                self.playback.play_rate_us,
                if result.analysis.proven_silence_end {
                    self.options.silence_timeout_ms
                } else {
                    0
                },
            );
            window.end = window.end.max(origin_tick.saturating_add(minimum_ticks));
            let analysed = flutz_format_nsf::PlayTick(window.end - origin_tick);
            let mut length = if result.authoritative {
                ResolvedPlayLength {
                    play_ticks: flutz_format_nsf::PlayTick(
                        analysed
                            .0
                            .max(minimum_analysis_ticks(self.playback.play_rate_us, 0)),
                    ),
                    source: flutz_format_nsf::LengthResolution::Analysis,
                }
            } else {
                resolve_play_length(
                    self.fns.as_ref(),
                    &self.bytes,
                    self.playback.song,
                    self.options.region,
                    self.options.track_length_ms,
                    Some(analysed),
                )?
            };
            if result.analysis.proven_silence_end {
                let silent_from = result
                    .analysis
                    .proven_silence_start
                    .unwrap_or(window.start)
                    .min(window.start);
                length.play_ticks.0 = length
                    .play_ticks
                    .0
                    .min(silent_from.saturating_sub(origin_tick));
                length.play_ticks.0 = length.play_ticks.0.max(minimum_ticks);
                length.source = flutz_format_nsf::LengthResolution::Analysis;
            }
            self.playback.length = length;
        } else {
            // A fresh result replaces earlier values, so start again from the resolved length.
            self.playback.length = resolve_play_length(
                self.fns.as_ref(),
                &self.bytes,
                self.playback.song,
                self.options.region,
                self.options.track_length_ms,
                None,
            )?;
        }
        self.playback.end_frame =
            resolved_end_frame(&self.playback, self.clock, self.options, self.fns.as_ref());
        self.playback.silence_cut = false;
        self.apply_silence_cut();
        // The loop-start checkpoint sits at the instruction boundary after its play tick (see
        // `loop_state`), so it is not cached for seeks, which need the exact tick start.
        if let (Some(tick), Some(checkpoint)) = (
            result.analysis.loop_end,
            result.loop_end_checkpoint.as_ref(),
        ) {
            self.playback.checkpoints.insert(tick, checkpoint.clone());
        }
        self.playback.loop_window = window;
        self.playback.analysis_result = Some(result);
        Ok(())
    }

    /// Ends the current subsong at its recorded live silence cut when that comes before the
    /// resolved end, whatever the length's source.
    fn apply_silence_cut(&mut self) {
        let Some(&cut) = self.silence_cuts.get(&self.current_analysis_key()) else {
            return;
        };
        let ticks = cut.saturating_sub(self.playback.origin.play_tick);
        if ticks == 0
            || tick_frame(&self.playback, self.clock, self.options, cut) >= self.playback.end_frame
        {
            return;
        }
        self.playback.length = ResolvedPlayLength {
            play_ticks: flutz_format_nsf::PlayTick(ticks),
            source: flutz_format_nsf::LengthResolution::Analysis,
        };
        self.playback.end_frame =
            resolved_end_frame(&self.playback, self.clock, self.options, self.fns.as_ref());
        self.playback.silence_cut = true;
    }

    /// The live silence timeout just expired. When the silent stretch was one continuous span
    /// after real sound and ends before the resolved end, its play tick becomes the subsong's
    /// silence cut (the earliest wins), saved with its analysis.
    fn record_silence_cut(&mut self) {
        if !self.playback.silence.span_is_continuous()
            || self.playback.frames >= self.playback.end_frame
        {
            return;
        }
        let tick = self.playback.machine.play_ticks_started();
        if tick <= self.playback.origin.play_tick {
            return;
        }
        let key = self.current_analysis_key();
        if self.silence_cuts.get(&key).is_some_and(|&cut| cut <= tick) {
            return;
        }
        self.silence_cuts.insert(key, tick);
        self.analysis_revision += 1;
        self.apply_silence_cut();
        // The cut is saved inside the subsong's analysis record, so make sure one will exist.
        if !self.analysis_cache.contains_key(&key) && !self.stored_analyses.contains_key(&key) {
            self.analyzer.enqueue(key, AnalysisJob::Analyze);
        }
    }

    fn frames_until_analysis_boundary(&self) -> usize {
        let Some(result) = &self.playback.analysis_result else {
            return usize::MAX;
        };
        let mut boundary = None;
        if self.playback.loop_state != ResolvedLoopState::Off && !result.analysis.proven_silence_end
        {
            boundary = self
                .playback
                .loop_window
                .as_ref()
                .map(|window| tick_frame(&self.playback, self.clock, self.options, window.end));
        }
        if self.options.unresolved_silence_action != UnresolvedSilenceAction::Continue {
            if let Some(tick) = result.analysis.unresolved_silence_end {
                let frame = tick_frame(&self.playback, self.clock, self.options, tick);
                boundary = Some(boundary.map_or(frame, |current: u64| current.min(frame)));
            }
        }
        boundary.map_or(usize::MAX, |frame| {
            usize::try_from(frame.saturating_sub(self.playback.frames).max(1)).unwrap_or(usize::MAX)
        })
    }

    fn handle_loop_or_silence_boundary(
        &mut self,
        report: &mut RenderReport,
        output: &mut [f32],
        written: usize,
    ) -> Result<bool, EngineError> {
        let Some(result) = &self.playback.analysis_result else {
            return Ok(false);
        };
        let proven_silence_end = result.analysis.proven_silence_end;
        let silence_end = result.analysis.unresolved_silence_end;
        if self.options.unresolved_silence_action != UnresolvedSilenceAction::Continue {
            if let Some(tick) = silence_end {
                if self.playback.frames
                    >= tick_frame(&self.playback, self.clock, self.options, tick)
                {
                    match self.options.unresolved_silence_action {
                        UnresolvedSilenceAction::End => {
                            self.finish_subsong(report, output, written)?;
                            return Ok(true);
                        }
                        UnresolvedSilenceAction::Loop => {
                            let checkpoint = self.playback.origin.checkpoint.clone();
                            self.restore_checkpoint(&checkpoint)?;
                            return Ok(true);
                        }
                        UnresolvedSilenceAction::Continue => {}
                    }
                }
            }
        }

        let Some(window) = self.playback.loop_window.clone() else {
            return Ok(false);
        };
        if proven_silence_end
            || self.playback.loop_state == ResolvedLoopState::Off
            || self.playback.frames
                < tick_frame(&self.playback, self.clock, self.options, window.end)
        {
            return Ok(false);
        }
        let completed = self.playback.loop_passes_completed.saturating_add(1);
        if self.playback.loop_state == ResolvedLoopState::Infinite
            || completed < self.playback.loop_count.max(1)
        {
            self.playback.loop_passes_completed = completed;
            self.restore_checkpoint(&window.checkpoint)?;
        } else {
            self.finish_subsong(report, output, written)?;
        }
        Ok(true)
    }

    fn finish_subsong(
        &mut self,
        report: &mut RenderReport,
        output: &mut [f32],
        written: usize,
    ) -> Result<(), EngineError> {
        if let Some(next) = self.order.next(self.playback.song) {
            self.load_subsong(next)?;
            report.subsong_started = Some(next);
            report.subsongs_started += 1;
        } else {
            self.state = TransportState::Stopped;
            self.load_subsong(self.order.first())?;
            report.end_of_file = true;
            output[written..].fill(0.0);
        }
        Ok(())
    }

    fn restore_checkpoint(&mut self, checkpoint: &NsfMachineCheckpoint) -> Result<(), EngineError> {
        self.playback.silence.mark_restored();
        resync_output(&mut self.playback, self.clock, checkpoint)
    }

    fn finish_seek(&mut self, mut seek: PendingSeek) -> Result<(), EngineError> {
        let result = seek
            .worker
            .take()
            .expect("pending seek owns its worker")
            .join()
            .map_err(|_| EngineError::SeekWorkerPanicked)??;
        if seek.song != self.playback.song {
            return Ok(());
        }
        for (tick, checkpoint) in result.passed {
            self.playback.checkpoints.insert(tick, checkpoint);
        }
        // A seek lands mid-subsong on the user's request, so silence there counts at once.
        self.playback.silence.reset(true);
        resync_output(&mut self.playback, self.clock, &result.checkpoint)
    }

    fn render_block(&mut self, block: &mut [f32]) -> Result<(usize, [u64; 7]), EngineError> {
        let rate = self.options.sample_rate;
        let playback = &mut self.playback;
        let frames = (block.len() / 2) as u64;
        let end_frame = playback.frames + frames;
        let tick = frame_tick(self.clock, rate, end_frame);
        let mut budget_exhaustions = 0;
        let mut events_by_chip = [0_u64; 7];
        loop {
            let (report, run_events) = {
                let mut sink = EventCountingSink {
                    inner: &mut playback.sink,
                    events_by_chip: [0; 7],
                };
                let report = playback
                    .machine
                    .run_until(tick, &mut sink, RUN_BUDGET)
                    .map_err(EngineError::Machine)?;
                (report, sink.events_by_chip)
            };
            for (total, count) in events_by_chip.iter_mut().zip(run_events) {
                *total = total.saturating_add(count);
            }
            playback.pending.extend(playback.sink.drain());
            match report.stop {
                StopReason::Reached => break,
                StopReason::BudgetExhausted if report.cpu_cycles > 0 => budget_exhaustions += 1,
                StopReason::SinkFull if report.cpu_cycles > 0 => {}
                stop => return Err(EngineError::MachineStalled(stop)),
            }
        }
        let split = playback.pending.partition_point(|event| event.at < tick);
        let events = &playback.pending[..split];
        apply_channel_events(&mut playback.channel_states, events);
        match &mut playback.output {
            Output::Enhanced {
                renderer,
                strips,
                mixer,
                filters,
                settle_filters,
                master_pan,
                meters,
                mix_meters,
                swing_meters,
            } => {
                let stems = renderer
                    .render_window_all(events, tick)
                    .map_err(EngineError::Enhanced)?;
                #[cfg(feature = "vrc6")]
                let mix_headroom = if strips
                    .iter()
                    .any(|strip| strip.channel.chip == ChipId::Vrc6)
                {
                    renderer.vrc6_mix_headroom(playback.apu_mixe_gains)
                } else {
                    1.0
                };
                #[cfg(not(feature = "vrc6"))]
                let mix_headroom = 1.0;
                playback
                    .silence
                    .observe(stems.iter().map(|stem| &stem.samples[..]), frames, rate);
                let view_gain = |channel: ChannelId| -> f32 {
                    (if channel.chip == ChipId::Apu {
                        if channel.index < 2 {
                            playback.apu_mixe_gains[0] as f32
                        } else {
                            playback.apu_mixe_gains[1] as f32
                        }
                    } else {
                        1.0
                    }) * mix_headroom
                };
                let views: Vec<MixerStripInputView<'_>> = strips
                    .iter()
                    .enumerate()
                    .map(|(index, strip)| {
                        let input = stems
                            .iter()
                            .find(|stem| stem.channel == strip.channel)
                            .map(|stem| AudioBlockView::Split {
                                left: &stem.samples,
                                right: &stem.samples,
                                gain: view_gain(strip.channel),
                            })
                            .unwrap_or(AudioBlockView::Silence {
                                frame_count: block.len() / 2,
                            });
                        MixerStripInputView {
                            identity: MixerStripIdentity::ChipChannel {
                                strip_id: StripId(index as u64),
                                chip_id: strip.channel.chip.as_u8(),
                                channel_index: strip.channel.index,
                            },
                            controls: strip.controls,
                            automatic_processing: false,
                            block: input,
                        }
                    })
                    .collect();
                let mix = mixer
                    .mix_views_interleaved(&views, block)
                    .map_err(EngineError::Mixer)?;
                meters.resize(strips.len(), MeterReading::default());
                mix_meters.resize(strips.len(), MeterReading::default());
                swing_meters.resize_with(strips.len(), || SwingMeter::new(rate));
                let master_gain = db_to_gain(mixer.settings().master.volume_db) as f32;
                // Channel full scale: 1.0 is the channel's loudest output at strip volume 1.0.
                for ((((meter, mix_meter), swing_meter), strip), config) in meters
                    .iter_mut()
                    .zip(mix_meters.iter_mut())
                    .zip(swing_meters.iter_mut())
                    .zip(&mix.strips)
                    .zip(strips.iter())
                {
                    let full_scale = renderer
                        .channel_full_scale(config.channel)
                        .map_or(0.0, |scale| scale as f32);
                    let gain = if full_scale > f32::EPSILON {
                        strip.applied_gain.max(0.0) / full_scale
                    } else {
                        0.0
                    };
                    let levels = stems
                        .iter()
                        .find(|stem| stem.channel == config.channel)
                        .map_or(Default::default(), |stem| {
                            swing_meter.observe(&stem.samples)
                        });
                    let is_noise = config.channel == ChannelId::new(ChipId::Apu, 3);
                    // Noise is 0 when gated off and its bit is set about half the time, so
                    // twice the mean is its volume. Its swing is not usable: band-limited
                    // random steps overshoot by up to ~1.8x.
                    let level = if is_noise {
                        2.0 * levels.mean
                    } else {
                        levels.swing
                    };
                    meter.peak = level * gain;
                    // Twice the AC RMS, so a square wave reads its swing.
                    meter.rms = if is_noise {
                        meter.peak
                    } else {
                        2.0 * levels.ac_rms * gain
                    };
                    meter.headroom = (1.0 - meter.peak).max(0.0);
                    // The board filters remove DC, so a stem swinging by `level` reaches
                    // ±level/2 in the output.
                    let output_gain = strip.applied_gain.max(0.0)
                        * view_gain(config.channel)
                        * master_gain;
                    mix_meter.peak = 0.5 * level * output_gain;
                    mix_meter.rms = if is_noise {
                        mix_meter.peak
                    } else {
                        levels.ac_rms * output_gain
                    };
                    mix_meter.headroom = (1.0 - mix_meter.peak).max(0.0);
                }
                apply_master_pan(block, *master_pan);
                for frame in block.as_chunks_mut::<2>().0 {
                    for (sample, filter) in frame.iter_mut().zip(filters.iter_mut()) {
                        if *settle_filters {
                            filter.settle(f64::from(*sample));
                        }
                        *sample = filter.process(f64::from(*sample)) as f32;
                    }
                    *settle_filters = false;
                }
            }
            Output::Authentic {
                renderer,
                mono,
                strips,
                mixer,
                master_pan,
            } => {
                mono.clear();
                renderer
                    .render_window(events, tick, mono)
                    .map_err(EngineError::Authentic)?;
                playback
                    .silence
                    .observe(std::iter::once(&mono[..]), frames, rate);
                let views: Vec<MixerStripInputView<'_>> = strips
                    .iter()
                    .enumerate()
                    .map(|(index, strip)| {
                        let (controls, block) = if strip.channel == ChannelId::new(ChipId::Apu, 0) {
                            (
                                MixerStripControls::default(),
                                AudioBlockView::Split {
                                    left: mono,
                                    right: mono,
                                    gain: 1.0,
                                },
                            )
                        } else {
                            (
                                strip.controls,
                                AudioBlockView::Silence {
                                    frame_count: block.len() / 2,
                                },
                            )
                        };
                        MixerStripInputView {
                            identity: MixerStripIdentity::ChipChannel {
                                strip_id: StripId(index as u64),
                                chip_id: strip.channel.chip.as_u8(),
                                channel_index: strip.channel.index,
                            },
                            controls,
                            automatic_processing: false,
                            block,
                        }
                    })
                    .collect();
                mixer
                    .mix_views_interleaved(&views, block)
                    .map_err(EngineError::Mixer)?;
                apply_master_pan(block, *master_pan);
            }
        }
        playback.pending.drain(..split);
        playback.frames = end_frame;
        Ok((budget_exhaustions, events_by_chip))
    }
}

/// First master tick at which `frame` whole output frames lie before the tick.
fn frame_tick(clock: ClockProfile, rate: u32, frame: u64) -> MasterTick {
    let ticks = (u128::from(frame) * u128::from(clock.master_hz.num()))
        .div_ceil(u128::from(rate) * u128::from(clock.master_hz.den()));
    MasterTick(u64::try_from(ticks).unwrap_or(u64::MAX))
}

fn start_playback(
    file: &nsf_format::NsfFile<'_>,
    options: EngineOptions,
    song: u8,
    length: ResolvedPlayLength,
    fns: Option<&flutz_format_nsf::FnsFile>,
    source_bytes: &[u8],
    mixer_settings: MixerAdapterSettings<'_>,
) -> Result<Playback, EngineError> {
    let mut machine = NsfMachine::new(file, options.region).map_err(EngineError::Machine)?;
    let mut sink = BoundedEventBuffer::with_capacity(EVENT_CAPACITY);
    machine
        .start_track(file, song, &mut sink)
        .map_err(EngineError::Machine)?;
    let mut checkpoints = CheckpointCache::default();
    checkpoints.insert(0, machine.checkpoint());
    let schedule = run_silent_init(&mut machine, &mut sink, file.features().non_returning_init)?;
    let origin_checkpoint = machine.checkpoint();
    let clock = machine.clock_profile();
    let origin_at = clock.cpu_cycle_start(machine.cpu_cycles());
    let rate = options.sample_rate;
    let (loop_state, loop_count) = resolve_loop_settings(fns, source_bytes, song, options)?;
    let output = new_output(
        options.mode,
        clock,
        rate,
        options.board,
        mixer_settings.config,
        mixer_settings.apu_mixe_gains,
        mixer_settings.vrc6_mixe_millibels,
    )?;
    let mut playback = Playback {
        song,
        play_rate_us: machine.play_rate_us(),
        schedule,
        origin: AudioOrigin {
            checkpoint: origin_checkpoint.clone(),
            at: origin_at,
            play_tick: machine.play_ticks_started(),
            frames: 0,
        },
        machine,
        sink,
        pending: Vec::new(),
        output,
        frames: 0,
        length,
        end_frame: 0,
        loop_state,
        loop_count,
        loop_passes_completed: 0,
        analysis_result: None,
        loop_window: None,
        checkpoints,
        apu_mixe_gains: mixer_settings.apu_mixe_gains,
        vrc6_mixe_millibels: mixer_settings.vrc6_mixe_millibels,
        channel_states: mixer_settings
            .config
            .strips()
            .iter()
            .map(|strip| ChannelState {
                channel: strip.channel,
                snapshot: Default::default(),
            })
            .collect(),
        silence: SilenceWatch::default(),
        silence_cut: false,
    };
    resync_output(&mut playback, clock, &origin_checkpoint)?;
    playback.origin.frames = playback.frames;
    playback.end_frame = resolved_end_frame(&playback, clock, options, fns);
    Ok(playback)
}

struct EventCountingSink<'a> {
    inner: &'a mut BoundedEventBuffer,
    events_by_chip: [u64; 7],
}

impl AudioEventSink for EventCountingSink<'_> {
    fn remaining_capacity(&self) -> usize {
        self.inner.remaining_capacity()
    }

    fn push(&mut self, event: TimedAudioEvent) -> Result<(), AudioSinkError> {
        let chip_index = usize::from(event.channel.chip.as_u8());
        self.inner.push(event)?;
        self.events_by_chip[chip_index] += 1;
        Ok(())
    }

    /// Neither renderer reads per-cycle VRC6 divider timers during playback: Enhanced takes them
    /// from resync snapshots and Authentic renders DAC levels only.
    fn wants_vrc6_divider_timers(&self) -> bool {
        false
    }

    fn record_suppressed_vrc6_divider_timers(&mut self, count: u64) {
        self.events_by_chip[usize::from(ChipId::Vrc6.as_u8())] += count;
    }
}

fn new_output(
    mode: RenderMode,
    clock: ClockProfile,
    rate: u32,
    board: BoardProfile,
    mixer_config: &ChiptuneMixerConfig,
    apu_mixe_gains: [f64; 2],
    _vrc6_mixe_millibels: i16,
) -> Result<Output, EngineError> {
    let master = mixer_config.master_for(mode);
    let mixer = Box::new(MixerEngine::new(mixer_settings(master)));
    let mut output = match mode {
        RenderMode::Enhanced => Output::Enhanced {
            renderer: Box::new(EnhancedRenderer::new(clock, rate).map_err(EngineError::Enhanced)?),
            strips: mixer_config.strips(),
            mixer,
            filters: [
                BoardFilter::new(board, rate).map_err(EngineError::Authentic)?,
                BoardFilter::new(board, rate).map_err(EngineError::Authentic)?,
            ],
            settle_filters: false,
            master_pan: master.pan,
            meters: Vec::new(),
            mix_meters: Vec::new(),
            swing_meters: Vec::new(),
        },
        RenderMode::Authentic => Output::Authentic {
            renderer: {
                let mut renderer =
                    AuthenticRenderer::new(clock, rate, board).map_err(EngineError::Authentic)?;
                authentic_channel_controls(mixer_config)?.apply(&mut renderer)?;
                Box::new(renderer)
            },
            mono: Vec::new(),
            strips: mixer_config.strips(),
            mixer,
            master_pan: master.pan,
        },
    };
    if let Output::Authentic { renderer, .. } = &mut output {
        renderer
            .set_mixe_gains(apu_mixe_gains[0], apu_mixe_gains[1])
            .map_err(EngineError::Authentic)?;
        #[cfg(feature = "vrc6")]
        renderer
            .set_vrc6_mixe_millibels(_vrc6_mixe_millibels)
            .map_err(EngineError::Authentic)?;
    }
    #[cfg(feature = "vrc6")]
    if let Output::Enhanced { renderer, .. } = &mut output {
        renderer.set_vrc6_mixe_millibels(_vrc6_mixe_millibels);
    }
    Ok(output)
}

fn load_mixer_config(
    file: &nsf_format::NsfFile<'_>,
    fns: Option<&flutz_format_nsf::FnsFile>,
    song: u8,
    active_mode: RenderMode,
    master_defaults: MasterDefaults,
) -> Result<ChiptuneMixerConfig, EngineError> {
    let expansion_bits = file.header().expansion_bits;
    let expansions = [
        (ChipId::Vrc6, 0),
        (ChipId::Vrc7, 1),
        (ChipId::Fds, 2),
        (ChipId::Mmc5, 3),
        (ChipId::N163, 4),
        (ChipId::S5b, 5),
    ]
    .into_iter()
    .filter_map(|(chip, bit)| (expansion_bits & (1 << bit) != 0).then_some(chip))
    .collect::<Vec<_>>();
    let mut config = ChiptuneMixerConfig::load(&expansions, active_mode);
    config.set_master_defaults(master_defaults);
    for (mode, file_mode) in [
        (RenderMode::Authentic, ResolvedRenderMode::Authentic),
        (RenderMode::Enhanced, ResolvedRenderMode::Enhanced),
    ] {
        let defaults = hardware_mixer_defaults(&config, mode);
        let mixer_sets = fns.map_or(&[][..], |file| file.mixer_sets.as_slice());
        let resolved = resolve_mixer_settings(mixer_sets, u64::from(song), file_mode, &defaults);
        config.set_master_for(mode, master_from_record(&resolved.master));
        for record in resolved.strips {
            let Some(chip) = u8::try_from(record.chip).ok().and_then(ChipId::from_u8) else {
                continue;
            };
            let Ok(channel) = u8::try_from(record.channel) else {
                continue;
            };
            let channel = ChannelId::new(chip, channel);
            if config.controls_for(mode, channel).is_none() {
                continue;
            }
            config
                .set_controls_for(mode, channel, strip_controls_from_record(&record))
                .map_err(EngineError::MixerConfig)?;
        }
    }
    config.set_mode(active_mode);
    Ok(config)
}

fn resolve_engine_options(
    fns: Option<&flutz_format_nsf::FnsFile>,
    source_bytes: &[u8],
    song: u8,
    mut options: EngineOptions,
) -> Result<EngineOptions, EngineError> {
    let settings = resolve_subsong_settings(fns, source_bytes, song, options)?;
    options.mode = match settings.render_mode {
        ResolvedRenderMode::Authentic => RenderMode::Authentic,
        ResolvedRenderMode::Enhanced => RenderMode::Enhanced,
    };
    options.region = match settings.region {
        ResolvedRegion::Ntsc => Region::Ntsc,
        ResolvedRegion::Pal => Region::Pal,
    };
    options.board = match settings.filter_profile {
        ResolvedFilterProfile::Famicom => BoardProfile::Famicom,
        ResolvedFilterProfile::Nes001 => BoardProfile::Nes001,
        ResolvedFilterProfile::Raw => BoardProfile::Raw,
    };
    Ok(options)
}

fn hardware_mixer_defaults(config: &ChiptuneMixerConfig, mode: RenderMode) -> FnsMixerDefaults {
    let mut mode_config = config.clone();
    mode_config.set_mode(mode);
    FnsMixerDefaults {
        master: master_to_record(mode_config.master()),
        strips: mode_config
            .strips()
            .into_iter()
            .map(|strip| {
                let controls = strip.controls;
                MixerStripRecord {
                    chip: u64::from(strip.channel.chip.as_u8()),
                    channel: u64::from(strip.channel.index),
                    volume: controls.volume,
                    mute: controls.mute,
                    pan: controls.pan,
                    gain_db: controls.gain_db,
                    limiter_enabled: controls.limiter.enabled,
                    limiter_amount: controls.limiter.amount,
                    limiter_release: controls.limiter.release,
                    reverb: controls.reverb,
                    chorus: controls.chorus,
                    ..MixerStripRecord::default()
                }
            })
            .collect(),
    }
}

fn master_from_record(record: &MasterMixerRecord) -> ChiptuneMaster {
    ChiptuneMaster {
        controls: MasterControls {
            volume_db: record.volume_db,
            limiter: LimiterControls {
                enabled: record.limiter_enabled,
                amount: record.limiter_amount,
                release: record.limiter_release,
            },
            reverb: record.reverb,
            chorus: record.chorus,
            eq_low_db: record.eq_low_db,
            eq_mid_db: record.eq_mid_db,
            eq_high_db: record.eq_high_db,
        },
        pan: record.pan,
    }
}

fn master_to_record(master: ChiptuneMaster) -> MasterMixerRecord {
    MasterMixerRecord {
        volume_db: master.controls.volume_db,
        limiter_enabled: master.controls.limiter.enabled,
        limiter_amount: master.controls.limiter.amount,
        limiter_release: master.controls.limiter.release,
        reverb: master.controls.reverb,
        chorus: master.controls.chorus,
        eq_low_db: master.controls.eq_low_db,
        eq_mid_db: master.controls.eq_mid_db,
        eq_high_db: master.controls.eq_high_db,
        pan: master.pan,
    }
}

fn strip_controls_from_record(record: &MixerStripRecord) -> MixerStripControls {
    MixerStripControls {
        volume: record.volume,
        mute: record.mute,
        solo: false,
        pan: record.pan,
        gain_db: record.gain_db,
        limiter: LimiterControls {
            enabled: record.limiter_enabled,
            amount: record.limiter_amount,
            release: record.limiter_release,
        },
        reverb: record.reverb,
        chorus: record.chorus,
    }
}

fn mixer_settings(master: ChiptuneMaster) -> MixerSettings {
    MixerSettings {
        master: master.controls,
        ..MixerSettings::default()
    }
}

/// Authentic strip controls for each chip the hardware model mixes.
struct AuthenticControls {
    apu: [ChannelControl; 5],
    #[cfg(feature = "vrc6")]
    vrc6: [ChannelControl; 3],
}

impl AuthenticControls {
    fn apply(&self, renderer: &mut AuthenticRenderer) -> Result<(), EngineError> {
        renderer
            .set_channel_controls(self.apu)
            .map_err(EngineError::Authentic)?;
        #[cfg(feature = "vrc6")]
        renderer
            .set_vrc6_channel_controls(self.vrc6)
            .map_err(EngineError::Authentic)?;
        Ok(())
    }
}

/// Solo is mixer-wide, so it is resolved here into mutes across every chip before the
/// renderer's per-chip mixers see the controls. APU strips are required; strips of an expansion
/// chip the file does not declare default to unity.
fn authentic_channel_controls(
    config: &ChiptuneMixerConfig,
) -> Result<AuthenticControls, EngineError> {
    let any_solo = config.strips().iter().any(|strip| {
        config
            .controls_for(RenderMode::Authentic, strip.channel)
            .is_some_and(|controls| controls.solo)
    });
    let resolve = |channel: ChannelId, required: bool| -> Result<ChannelControl, EngineError> {
        let Some(control) = config.controls_for(RenderMode::Authentic, channel) else {
            return if required {
                Err(EngineError::MixerConfig(MixerConfigError::UnknownChannel(
                    channel,
                )))
            } else {
                Ok(ChannelControl::default())
            };
        };
        let muted = control.mute || (any_solo && !control.solo);
        ChannelControl::new(control.volume, muted, false).map_err(EngineError::Authentic)
    };
    let mut apu = [ChannelControl::default(); 5];
    for (index, control) in apu.iter_mut().enumerate() {
        *control = resolve(ChannelId::new(ChipId::Apu, index as u8), true)?;
    }
    #[cfg(feature = "vrc6")]
    let mut vrc6 = [ChannelControl::default(); 3];
    #[cfg(feature = "vrc6")]
    for (index, control) in vrc6.iter_mut().enumerate() {
        *control = resolve(ChannelId::new(ChipId::Vrc6, index as u8), false)?;
    }
    Ok(AuthenticControls {
        apu,
        #[cfg(feature = "vrc6")]
        vrc6,
    })
}

fn apu_mixe_gains(file: &nsf_format::NsfFile<'_>) -> [f64; 2] {
    let mix = &file.metadata().mix_millibels;
    [0_u8, 1_u8].map(|device| {
        let default_millibels = if device == 0 { 0 } else { -2_000 };
        let millibels = mix.get(&device).copied().unwrap_or(default_millibels);
        10.0_f64.powf((f64::from(millibels) - f64::from(default_millibels)) / 2_000.0)
    })
}

fn vrc6_mixe_millibels(file: &nsf_format::NsfFile<'_>) -> i16 {
    file.metadata().mix_millibels.get(&2).copied().unwrap_or(0)
}

fn apply_master_pan(block: &mut [f32], pan: f64) {
    let (left_gain, right_gain) = MixerStripControls {
        pan,
        ..MixerStripControls::default()
    }
    .pan_gains();
    for frame in block.as_chunks_mut::<2>().0 {
        frame[0] *= left_gain;
        frame[1] *= right_gain;
    }
}

/// Clocks the hardware with its audio discarded until the audio origin: INIT's return (the
/// first stage of NSF2 non-returning INIT) and then the next PLAY deadline. Each phase is
/// bounded to [`INIT_PREROLL_SECONDS`]; a phase that runs out starts audio where it stopped.
///
/// Returns the machine's PLAY deadline schedule, rebuilt from the NSF rule it follows: the
/// schedule starts at the CPU cycle where INIT returns, or at track start for NSF2
/// non-returning INIT. `None` when INIT never returned.
fn run_silent_init(
    machine: &mut NsfMachine,
    sink: &mut BoundedEventBuffer,
    non_returning_init: bool,
) -> Result<Option<DeadlineSchedule>, EngineError> {
    let clock = machine.clock_profile();
    let period = u32::from(machine.play_rate_us());
    let schedule_at = |at| DeadlineSchedule::new(at, period, clock);
    let mut schedule =
        non_returning_init.then(|| schedule_at(clock.cpu_cycle_start(machine.cpu_cycles())));
    let limit = clock
        .cpu_hz()
        .mul_floor(INIT_PREROLL_SECONDS)
        .unwrap_or(u64::MAX);
    let mut init_returned = false;
    let mut cycles = 0_u64;
    sink.clear();
    while cycles < limit {
        let at = clock.cpu_cycle_start(machine.cpu_cycles());
        let cycle = machine
            .clock_cpu_cycle(sink)
            .map_err(EngineError::Machine)?;
        sink.clear();
        cycles += 1;
        if init_returned && cycle.play_deadlines_reached != 0 {
            break;
        }
        if !init_returned && cycle.call_returned == Some(PlayerRoutine::Init) {
            init_returned = true;
            cycles = 0;
            schedule.get_or_insert_with(|| schedule_at(at));
        }
    }
    Ok(schedule)
}

/// Restores `checkpoint` into the machine and resynchronizes the renderer to it.
fn resync_output(
    playback: &mut Playback,
    clock: ClockProfile,
    checkpoint: &NsfMachineCheckpoint,
) -> Result<(), EngineError> {
    playback.sink.clear();
    playback.pending.clear();
    playback
        .machine
        .restore(checkpoint, &mut playback.sink)
        .map_err(EngineError::Checkpoint)?;
    let snapshots: Vec<TimedAudioEvent> = playback.sink.drain().collect();
    reset_channel_states(&mut playback.channel_states, &snapshots);
    let at = clock.cpu_cycle_start(playback.machine.cpu_cycles());
    match &mut playback.output {
        Output::Enhanced {
            renderer,
            filters,
            settle_filters,
            ..
        } => {
            let apu = playback.machine.apu();
            let pulse = |index| {
                apu.pulse(index)
                    .map(|state| SequencerPosition {
                        step: state.sequence_position,
                        step_cycles: u32::from(state.step_cycles),
                    })
                    .unwrap_or_default()
            };
            let triangle = apu.triangle();
            renderer
                .resync(
                    at,
                    &snapshots,
                    SequencerPositions {
                        pulse: [pulse(0), pulse(1)],
                        triangle: SequencerPosition {
                            step: triangle.sequence_position,
                            step_cycles: u32::from(triangle.step_cycles),
                        },
                    },
                )
                .map_err(EngineError::Enhanced)?;
            *settle_filters = true;
            for filter in filters {
                filter.settle(0.0);
            }
            playback.frames = renderer.frames_rendered();
        }
        Output::Authentic { renderer, .. } => {
            renderer
                .resync(at, &snapshots)
                .map_err(EngineError::Authentic)?;
            playback.frames = renderer.frames_rendered();
        }
    }
    Ok(())
}

/// Absolute renderer frame of the machine state right after the CPU cycle that reaches play
/// deadline `tick`, the same point a play-tick checkpoint restores to. Without a schedule
/// (INIT never returned) ticks are spaced nominally from the audio origin.
fn tick_frame(playback: &Playback, clock: ClockProfile, options: EngineOptions, tick: u64) -> u64 {
    let rate = options.sample_rate;
    match playback.schedule {
        Some(schedule) => {
            let cycle = clock.cpu_cycles_before(schedule.deadline(tick)) + 1;
            clock.frames_before(clock.cpu_cycle_start(cycle), rate)
        }
        None => {
            let ticks = tick.saturating_sub(playback.origin.play_tick);
            let frames = u128::from(ticks) * u128::from(rate) * u128::from(playback.play_rate_us)
                / 1_000_000;
            playback
                .origin
                .frames
                .saturating_add(u64::try_from(frames).unwrap_or(u64::MAX))
        }
    }
}

/// Absolute renderer frame at which the resolved length ends. Millisecond lengths run from
/// the audio origin; play-tick lengths count PLAY deadlines from it.
fn resolved_end_frame(
    playback: &Playback,
    clock: ClockProfile,
    options: EngineOptions,
    fns: Option<&flutz_format_nsf::FnsFile>,
) -> u64 {
    let length = playback.length;
    let milliseconds = match length.source {
        flutz_format_nsf::LengthResolution::Preference => Some(options.track_length_ms),
        flutz_format_nsf::LengthResolution::DefaultLength => fns.and_then(|file| {
            file.defaults
                .default_length_ms
                .set
                .then_some(file.defaults.default_length_ms.value)
        }),
        _ => None,
    };
    if let Some(milliseconds) = milliseconds {
        let frames = u128::from(milliseconds) * u128::from(options.sample_rate) / 1000;
        return playback
            .origin
            .frames
            .saturating_add(u64::try_from(frames).unwrap_or(u64::MAX));
    }
    tick_frame(
        playback,
        clock,
        options,
        playback
            .origin
            .play_tick
            .saturating_add(length.play_ticks.0),
    )
}
