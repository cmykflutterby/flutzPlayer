//! The one output callback. It renders whichever source is active, and when that source ends
//! inside a block it continues the same block with the staged next source, so track changes
//! never reopen the device or leave a gap.

use super::*;

/// Everything the MIDI render path needs, captured from the controller at hand-over time.
pub(super) struct MidiOutputSource {
    pub(super) engine: Arc<Mutex<MultiSoundFontPlayback>>,
    pub(super) mixer: Arc<Mutex<MixerEngine>>,
    pub(super) controls: Arc<Mutex<MixerControlState>>,
    pub(super) strips: Arc<Mutex<Vec<MidiStripDescriptor>>>,
    pub(super) scratch: Arc<Mutex<PlaybackRenderScratch>>,
    pub(super) churn: Arc<Mutex<RenderChurnDiagnostics>>,
    pub(super) soundfont_ids: Vec<String>,
    pub(super) midi_source: Option<PathBuf>,
    pub(super) midi_scan: PlaybackMidiScanDiagnostics,
}

pub(super) enum OutputSource {
    Silent,
    Decoded(Arc<Mutex<DecodedAudioPlaybackState>>),
    Chiptune(Arc<Mutex<ChiptunePlaybackState>>),
    Midi(Box<MidiOutputSource>),
}

/// What one source rendered into its part of a block.
pub(super) struct SourceRender {
    pub(super) snapshot: RealtimeMixerSnapshot,
    /// Leading frames that came from the source; the rest of its slice is silence.
    pub(super) frames_played: usize,
    pub(super) playing: bool,
}

impl SourceRender {
    fn silent() -> Self {
        Self {
            snapshot: RealtimeMixerSnapshot::default(),
            frames_played: 0,
            playing: false,
        }
    }
}

/// Output-side state shared by every source, fixed for the session.
pub(super) struct OutputContext {
    pub(super) session_output_gain: Arc<Mutex<f32>>,
    pub(super) snapshot: Arc<Mutex<SnapshotHistory>>,
    pub(super) visualizer: Arc<Mutex<VisualizerAnalyzer>>,
    pub(super) analyzer_trace: Option<Arc<Mutex<AnalyzerTrace>>>,
    pub(super) render_error_trace: Option<Arc<Mutex<RenderErrorTrace>>>,
    pub(super) frame_clock: Arc<AtomicU64>,
    pub(super) sample_rate: u32,
}

impl OutputSource {
    pub(super) fn is_playing(&self) -> bool {
        match self {
            Self::Silent => false,
            Self::Decoded(decoded) => decoded.lock().is_ok_and(|decoded| decoded.is_playing()),
            Self::Chiptune(state) => state.lock().is_ok_and(|state| state.is_playing()),
            Self::Midi(midi) => midi
                .engine
                .lock()
                .is_ok_and(|engine| engine.state() == PlaybackState::Playing),
        }
    }

    pub(super) fn pause(&self) {
        match self {
            Self::Silent => {}
            Self::Decoded(decoded) => {
                if let Ok(mut decoded) = decoded.lock() {
                    decoded.pause();
                }
            }
            Self::Chiptune(state) => {
                if let Ok(mut state) = state.lock() {
                    state.engine.pause();
                }
            }
            Self::Midi(midi) => {
                if let Ok(mut engine) = midi.engine.lock() {
                    engine.pause();
                }
            }
        }
    }

    /// Renders into `output`, which is the part of the block this source owns.
    pub(super) fn render(
        &self,
        output: &mut [f32],
        output_gain: f32,
        block_frame_end: u64,
        context: &OutputContext,
    ) -> SourceRender {
        let requested = output.len() / 2;
        match self {
            Self::Silent => {
                output.fill(0.0);
                SourceRender::silent()
            }
            Self::Decoded(decoded) => {
                let Ok(mut decoded) = decoded.lock() else {
                    output.fill(0.0);
                    return SourceRender::silent();
                };
                let (meter, frames_played) =
                    render_decoded_audio_stereo(&mut decoded, output, output_gain).unwrap_or_else(
                        |_| {
                            output.fill(0.0);
                            (MeterReading::default(), 0)
                        },
                    );
                SourceRender {
                    snapshot: meter_snapshot(meter),
                    frames_played,
                    playing: decoded.is_playing(),
                }
            }
            Self::Chiptune(state) => {
                let Ok(mut state) = state.lock() else {
                    output.fill(0.0);
                    return SourceRender::silent();
                };
                let (meter, frames_played) = render_chiptune_stereo(&mut state, output, output_gain);
                state.record_channel_states(block_frame_end);
                SourceRender {
                    snapshot: meter_snapshot(meter),
                    frames_played,
                    playing: state.is_playing(),
                }
            }
            Self::Midi(midi) => render_midi_source(midi, output, output_gain, requested, context),
        }
    }
}

fn meter_snapshot(meter: MeterReading) -> RealtimeMixerSnapshot {
    RealtimeMixerSnapshot {
        output_meter: meter,
        strips: BTreeMap::new(),
    }
}

fn render_midi_source(
    midi: &MidiOutputSource,
    output: &mut [f32],
    output_gain: f32,
    requested: usize,
    context: &OutputContext,
) -> SourceRender {
    let (Ok(mut engine), Ok(mut mixer), Ok(strips), Ok(mut scratch)) = (
        midi.engine.lock(),
        midi.mixer.lock(),
        midi.strips.lock(),
        midi.scratch.lock(),
    ) else {
        output.fill(0.0);
        return SourceRender::silent();
    };
    // The synth stops after the block that reaches the end, so a block that started playing
    // counts as played in full.
    let was_playing = engine.state() == PlaybackState::Playing;
    let controls = clone_mixer_controls_with_recovery(
        &midi.controls,
        context.render_error_trace.as_ref(),
        "audio-callback",
        midi.midi_source.as_deref(),
    );
    let report = render_mixed_audio_guarded(
        &mut engine,
        &mut mixer,
        &mut scratch,
        &controls,
        output_gain,
        &midi.soundfont_ids,
        &strips,
        output,
        context.render_error_trace.as_ref(),
        RenderFailureContext {
            source: "audio-callback",
            frames_requested: requested,
            midi_source: midi.midi_source.as_deref(),
            midi_scan: &midi.midi_scan,
        },
    );
    let playing = engine.state() == PlaybackState::Playing;
    match report {
        Some(report) => {
            if let Ok(mut churn) = midi.churn.lock() {
                churn.record(report.churn);
            }
            SourceRender {
                snapshot: report.snapshot,
                frames_played: if was_playing { requested } else { 0 },
                playing,
            }
        }
        None => {
            output.fill(0.0);
            SourceRender {
                playing,
                ..SourceRender::silent()
            }
        }
    }
}

/// The next track, already playing and pre-rendered, waiting for the active source to end.
pub(super) struct StagedOutput {
    pub(super) source: OutputSource,
    pub(super) prerender: Vec<f32>,
    /// Identifies the staged content so the controller can adopt it after the handoff.
    pub(super) key: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputHandoff {
    pub key: PathBuf,
    /// Session output frame (on the rendered-frame clock) where the staged source's first
    /// frame played.
    pub output_frame: u64,
}

pub(super) struct OutputRouter {
    pub(super) active: OutputSource,
    /// The active source was playing after the last block; a fall to not-playing in the
    /// callback is a natural end. Transport calls clear it under the router lock.
    pub(super) active_was_playing: bool,
    pub(super) staged: Option<StagedOutput>,
    /// Pre-rendered frames of the source that just became active, played before live frames.
    prefix: Vec<f32>,
    prefix_read: usize,
    pub(super) last_handoff: Option<OutputHandoff>,
    pub(super) handoff_count: u64,
    /// Sources replaced in the callback; dropped later on a control thread, never in the
    /// callback, because dropping may join worker threads.
    pub(super) retired: Vec<OutputSource>,
    pub(super) ui_waker: Option<UiWaker>,
}

impl OutputRouter {
    pub(super) fn new() -> Self {
        Self {
            active: OutputSource::Silent,
            active_was_playing: false,
            staged: None,
            prefix: Vec::new(),
            prefix_read: 0,
            last_handoff: None,
            handoff_count: 0,
            retired: Vec::with_capacity(4),
            ui_waker: None,
        }
    }

    /// Replaces the active source from the control thread, dropping any staged source,
    /// pending prefix and handoff. Returns what was replaced so the caller drops it outside
    /// the lock.
    pub(super) fn set_active(&mut self, source: OutputSource) -> Vec<OutputSource> {
        let mut released = mem::take(&mut self.retired);
        released.push(mem::replace(&mut self.active, source));
        if let Some(staged) = self.staged.take() {
            released.push(staged.source);
        }
        self.active_was_playing = false;
        self.prefix.clear();
        self.prefix_read = 0;
        self.last_handoff = None;
        self.retired = Vec::with_capacity(4);
        released
    }

    /// Makes the staged source for key active now (a manual skip before the natural end).
    /// The replaced source is retired, not dropped. Returns false when key is not staged.
    pub(super) fn promote_staged(&mut self, key: &Path) -> bool {
        if self.staged.as_ref().is_none_or(|staged| staged.key != key) {
            return false;
        }
        let Some(staged) = self.staged.take() else {
            return false;
        };
        let previous = mem::replace(&mut self.active, staged.source);
        self.retired.push(previous);
        self.prefix = staged.prerender;
        self.prefix_read = 0;
        self.active_was_playing = true;
        true
    }

    /// Renders one device block. Returns true when the UI should wake (an end or a handoff).
    pub(super) fn render(&mut self, output: &mut [f32], context: &OutputContext) -> bool {
        let block_frames = output.len() / 2;
        let output_gain = context
            .session_output_gain
            .lock()
            .map(|gain| *gain)
            .unwrap_or(1.0);
        let clock = context.frame_clock.load(Ordering::Relaxed);
        let block_frame_end = clock.saturating_add(block_frames as u64);
        let mut offset = 0;
        let mut snapshot = None;
        let mut wake = false;
        let mut any_playing = false;
        loop {
            offset += self.drain_prefix(&mut output[offset * 2..]);
            if offset == block_frames {
                any_playing = true;
                break;
            }
            let rendered = self.active.render(
                &mut output[offset * 2..],
                output_gain,
                block_frame_end,
                context,
            );
            let ended = self.active_was_playing && !rendered.playing;
            self.active_was_playing = rendered.playing;
            any_playing |= rendered.playing || rendered.frames_played > 0;
            snapshot = Some(rendered.snapshot);
            if !ended {
                break;
            }
            wake = true;
            let Some(staged) = self.staged.take() else {
                break;
            };
            let handoff_frame = offset + rendered.frames_played.min(block_frames - offset);
            let previous = mem::replace(&mut self.active, staged.source);
            self.retired.push(previous);
            self.prefix = staged.prerender;
            self.prefix_read = 0;
            self.active_was_playing = true;
            self.handoff_count = self.handoff_count.saturating_add(1);
            self.last_handoff = Some(OutputHandoff {
                key: staged.key,
                output_frame: clock.saturating_add(handoff_frame as u64),
            });
            offset = handoff_frame;
        }
        if any_playing {
            memory_runtime::note_audio_activity();
        }
        let snapshot = snapshot.unwrap_or_else(|| {
            meter_snapshot(MeterReading::from_interleaved(output))
        });
        let rendered_frame_end = context
            .frame_clock
            .fetch_add(block_frames as u64, Ordering::Relaxed)
            .saturating_add(block_frames as u64);
        if let Ok(mut history) = context.snapshot.lock() {
            history.record(rendered_frame_end, snapshot, context.sample_rate);
        }
        if let Ok(mut analyzer) = context.visualizer.lock() {
            let frame = analyzer.ingest_interleaved_stereo(
                output,
                block_frames as f32 / context.sample_rate.max(1) as f32,
            );
            record_analyzer_trace_arc(context.analyzer_trace.as_ref(), &frame);
        }
        wake
    }

    /// Copies pre-rendered frames into the start of `output`; returns the frames copied.
    fn drain_prefix(&mut self, output: &mut [f32]) -> usize {
        let available = self.prefix.len() - self.prefix_read;
        let take = available.min(output.len()) & !1;
        output[..take].copy_from_slice(&self.prefix[self.prefix_read..self.prefix_read + take]);
        self.prefix_read += take;
        if self.prefix_read >= self.prefix.len() && !self.prefix.is_empty() {
            // Keep the allocation; the next staged prerender replaces it wholesale anyway.
            self.prefix.clear();
            self.prefix_read = 0;
        }
        take / 2
    }
}
