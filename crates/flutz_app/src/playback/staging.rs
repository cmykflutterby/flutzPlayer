//! Gapless track changes: the next track is loaded into a side slot through the normal
//! loaders, started and pre-rendered, and handed to the router. The callback switches to it on
//! the exact frame the current track ends; the app then adopts it with `adopt_staged`.

use std::sync::PoisonError;

use super::*;

/// Every field that belongs to one piece of loaded content. Output-side state (device, clock,
/// snapshot history, visualizer, gain) stays on the controller.
pub(super) struct ContentSlot {
    engine: Option<Arc<Mutex<MultiSoundFontPlayback>>>,
    mixer: Arc<Mutex<MixerEngine>>,
    mixer_controls: Arc<Mutex<MixerControlState>>,
    midi_strips: Arc<Mutex<Vec<MidiStripDescriptor>>>,
    render_scratch: Arc<Mutex<PlaybackRenderScratch>>,
    render_churn: Arc<Mutex<RenderChurnDiagnostics>>,
    decoded_audio: Option<Arc<Mutex<DecodedAudioPlaybackState>>>,
    chiptune: Option<Arc<Mutex<ChiptunePlaybackState>>>,
    chiptune_ui_view: ChiptuneUiView,
    loaded_midi: Option<PathBuf>,
    loaded_midi_bytes: Option<Vec<u8>>,
    loaded_soundfonts: Vec<String>,
    loaded_coverages: BTreeMap<String, SoundFontCoverage>,
    midi_transport: MidiTransportMetadata,
    last_demand_profile: MidiDemandProfile,
    last_midi_scan: PlaybackMidiScanDiagnostics,
    last_soundfont_demand: SoundFontDemandDiagnostics,
    loaded_subset_state: BTreeMap<String, LoadedSubsetState>,
    subset_transition: PlaybackSubsetTransitionDiagnostics,
    last_subset_plans: BTreeMap<String, SoundFontSubsetPlanDebug>,
    last_soundfont_load: PlaybackSoundFontLoadDiagnostics,
}

impl ContentSlot {
    /// An empty slot; MIDI mixer controls start from `controls` so a staged MIDI track plays
    /// with the current strip settings until the app re-applies its own after adopting.
    fn empty(controls: MixerControlState) -> Self {
        Self {
            engine: None,
            mixer: Arc::new(Mutex::new(MixerEngine::new(MixerSettings::default()))),
            mixer_controls: Arc::new(Mutex::new(controls)),
            midi_strips: Arc::new(Mutex::new(Vec::new())),
            render_scratch: Arc::new(Mutex::new(PlaybackRenderScratch::default())),
            render_churn: Arc::new(Mutex::new(RenderChurnDiagnostics::default())),
            decoded_audio: None,
            chiptune: None,
            chiptune_ui_view: ChiptuneUiView::default(),
            loaded_midi: None,
            loaded_midi_bytes: None,
            loaded_soundfonts: Vec::new(),
            loaded_coverages: BTreeMap::new(),
            midi_transport: MidiTransportMetadata::default(),
            last_demand_profile: MidiDemandProfile::default(),
            last_midi_scan: PlaybackMidiScanDiagnostics::default(),
            last_soundfont_demand: SoundFontDemandDiagnostics::default(),
            loaded_subset_state: BTreeMap::new(),
            subset_transition: PlaybackSubsetTransitionDiagnostics::default(),
            last_subset_plans: BTreeMap::new(),
            last_soundfont_load: PlaybackSoundFontLoadDiagnostics::default(),
        }
    }
}

/// A loaded, started next track the controller holds until the app adopts it.
pub(super) struct StagedContent {
    key: PathBuf,
    content: ContentSlot,
    summary: String,
}

/// Prerendered lead-in for MIDI and chiptune, so their first blocks after the handoff never
/// wait on cold-start work. Decoded audio streams from its cache and needs none.
const STAGED_PRERENDER_SECONDS_DIVISOR: u32 = 5;

impl PlaybackController {
    fn swap_content(&mut self, slot: ContentSlot) -> ContentSlot {
        let ui_view = mem::take(
            &mut *self
                .chiptune_ui_view
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let previous = ContentSlot {
            engine: mem::replace(&mut self.engine, slot.engine),
            mixer: mem::replace(&mut self.mixer, slot.mixer),
            mixer_controls: mem::replace(&mut self.mixer_controls, slot.mixer_controls),
            midi_strips: mem::replace(&mut self.midi_strips, slot.midi_strips),
            render_scratch: mem::replace(&mut self.render_scratch, slot.render_scratch),
            render_churn: mem::replace(&mut self.render_churn, slot.render_churn),
            decoded_audio: mem::replace(&mut self.decoded_audio, slot.decoded_audio),
            chiptune: mem::replace(&mut self.chiptune, slot.chiptune),
            chiptune_ui_view: ui_view,
            loaded_midi: mem::replace(&mut self.loaded_midi, slot.loaded_midi),
            loaded_midi_bytes: mem::replace(&mut self.loaded_midi_bytes, slot.loaded_midi_bytes),
            loaded_soundfonts: mem::replace(&mut self.loaded_soundfonts, slot.loaded_soundfonts),
            loaded_coverages: mem::replace(&mut self.loaded_coverages, slot.loaded_coverages),
            midi_transport: mem::replace(&mut self.midi_transport, slot.midi_transport),
            last_demand_profile: mem::replace(
                &mut self.last_demand_profile,
                slot.last_demand_profile,
            ),
            last_midi_scan: mem::replace(&mut self.last_midi_scan, slot.last_midi_scan),
            last_soundfont_demand: mem::replace(
                &mut self.last_soundfont_demand,
                slot.last_soundfont_demand,
            ),
            loaded_subset_state: mem::replace(
                &mut self.loaded_subset_state,
                slot.loaded_subset_state,
            ),
            subset_transition: mem::replace(&mut self.subset_transition, slot.subset_transition),
            last_subset_plans: mem::replace(&mut self.last_subset_plans, slot.last_subset_plans),
            last_soundfont_load: mem::replace(
                &mut self.last_soundfont_load,
                slot.last_soundfont_load,
            ),
        };
        *self
            .chiptune_ui_view
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = slot.chiptune_ui_view;
        previous
    }

    /// Pauses the device before a content change (clearing its queued audio); skipped while
    /// staging, where the current track keeps playing.
    pub(super) fn pause_device_for_load(&mut self) {
        if self.staging {
            return;
        }
        if let Some(audio) = &mut self.audio {
            if let Err(error) = audio.pause() {
                self.audio_error = Some(format!("audio pause failed: {error}"));
            }
        }
        memory_runtime::record_audio_working_set();
    }

    /// Output-side resets after a load replaced the playing content; skipped while staging.
    pub(super) fn reset_output_after_load(&mut self) {
        if self.staging {
            return;
        }
        if let Ok(mut snapshot_history) = self.latest_snapshot.lock() {
            snapshot_history.clear();
        }
        self.reset_visualizer_to_silence();
        self.rendered_frame_clock.store(0, Ordering::Relaxed);
        self.reset_flux_guard();
        self.sync_router_active();
        memory_runtime::decay_idle_reuse_preserving(false);
        memory_runtime::release_after_content_change();
    }

    pub fn stage_decoded_audio_buffer(
        &mut self,
        path: PathBuf,
        format_id: impl Into<String>,
        friendly_name: impl Into<String>,
        buffer: DecodedAudioBuffer,
        peq: Option<PeqPresetFile>,
    ) -> Result<()> {
        let key = path.clone();
        let (format_id, friendly_name) = (format_id.into(), friendly_name.into());
        self.stage_with(key, move |controller| {
            controller.load_decoded_audio_buffer(path, format_id, friendly_name, buffer, peq)
        })
    }

    pub fn stage_decoded_audio_stream(
        &mut self,
        path: PathBuf,
        format_id: impl Into<String>,
        friendly_name: impl Into<String>,
        source: DecodedAudioStreamSource,
        peq: Option<PeqPresetFile>,
    ) -> Result<()> {
        let key = path.clone();
        let (format_id, friendly_name) = (format_id.into(), friendly_name.into());
        self.stage_with(key, move |controller| {
            controller.load_decoded_audio_stream(path, format_id, friendly_name, source, peq)
        })
    }

    pub fn stage_chiptune(
        &mut self,
        path: PathBuf,
        format_id: impl Into<String>,
        friendly_name: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Result<()> {
        let key = path.clone();
        let (format_id, friendly_name) = (format_id.into(), friendly_name.into());
        self.stage_with(key, move |controller| {
            controller.load_chiptune(path, format_id, friendly_name, bytes)
        })
    }

    /// Stages MIDI (or FMID-extracted MIDI) bytes; `key` is the playlist path the app adopts
    /// with, `source_name` the name the MIDI loader records.
    pub fn stage_midi_bytes(
        &mut self,
        key: PathBuf,
        midi_bytes: Vec<u8>,
        source_name: impl Into<String>,
        requested_soundfonts: &[String],
    ) -> Result<()> {
        let source_name = source_name.into();
        self.stage_with(key, move |controller| {
            controller.load_midi_bytes(midi_bytes, source_name, requested_soundfonts)
        })
    }

    fn stage_with(
        &mut self,
        key: PathBuf,
        load: impl FnOnce(&mut Self) -> Result<String>,
    ) -> Result<()> {
        let _allocation_scope = AllocationScopeGuard::enter(AllocationScope::PlaybackLoad);
        self.unstage();
        self.resolve_session_format();
        let controls = self
            .mixer_controls
            .lock()
            .map(|controls| controls.clone())
            .unwrap_or_default();
        let active = self.swap_content(ContentSlot::empty(controls));
        self.staging = true;
        let loaded = load(self);
        let started = loaded.and_then(|summary| {
            let source = self.current_output_source();
            start_source(&source)?;
            let prerender = self.prerender(&source);
            Ok((summary, source, prerender))
        });
        self.staging = false;
        let staged = self.swap_content(active);
        let (summary, source, prerender) = started?;
        let mut router = lock_router(&self.router)?;
        router.staged = Some(StagedOutput {
            source,
            prerender,
            key: key.clone(),
        });
        drop(router);
        self.staged = Some(StagedContent {
            key,
            content: staged,
            summary,
        });
        Ok(())
    }

    fn prerender(&self, source: &OutputSource) -> Vec<f32> {
        if matches!(source, OutputSource::Decoded(_) | OutputSource::Silent) {
            return Vec::new();
        }
        let frames = (self.audio_config.sample_rate / STAGED_PRERENDER_SECONDS_DIVISOR) as usize;
        let mut prerender = vec![0.0; frames * 2];
        let context = self.output_context();
        let output_gain = self
            .session_output_gain
            .lock()
            .map(|gain| *gain)
            .unwrap_or(1.0);
        let block = self.audio_config.internal_block_frames.max(1) as usize * 2;
        let mut played = 0;
        for chunk in prerender.chunks_mut(block) {
            let rendered = source.render(chunk, output_gain, 0, &context);
            played += rendered.frames_played;
            if !rendered.playing {
                break;
            }
        }
        prerender.truncate(played.min(frames) * 2);
        prerender
    }

    /// Drops a staged next track that has not started playing yet.
    pub fn unstage(&mut self) {
        let staged = self.router.lock().ok().and_then(|mut router| router.staged.take());
        drop(staged);
        self.staged = None;
    }

    /// The path of the staged next track, if one is waiting.
    pub fn staged_path(&self) -> Option<&Path> {
        self.staged.as_ref().map(|staged| staged.key.as_path())
    }

    /// The most recent gapless handoff the callback made that the app has not adopted yet.
    pub fn pending_output_handoff(&self) -> Option<OutputHandoff> {
        self.router.lock().ok()?.last_handoff.clone()
    }

    /// Gapless handoffs made since the controller was created.
    pub fn output_handoff_count(&self) -> u64 {
        self.router
            .lock()
            .map(|router| router.handoff_count)
            .unwrap_or(0)
    }

    /// Makes the staged track for `path` the loaded content and returns its load summary, or
    /// `None` when nothing is staged for `path`. After a handoff the audio is already playing
    /// it, so nothing restarts; before one (manual skip to the staged track) it starts now.
    pub fn adopt_staged(&mut self, path: &Path) -> Option<String> {
        if self.staged.as_ref()?.key != path {
            return None;
        }
        let handed_off = self.handoff_pending_for(path);
        if !handed_off {
            // Silence the device first so the callback cannot start the staged source ahead
            // of the clock reset below.
            self.pause_device_for_load();
        }
        let retired = {
            let mut router = self.router.lock().ok()?;
            let handed_off_now = router
                .last_handoff
                .as_ref()
                .is_some_and(|handoff| handoff.key == path);
            if !handed_off_now && !router.promote_staged(path) {
                return None;
            }
            router.last_handoff = None;
            mem::take(&mut router.retired)
        };
        let staged = self.staged.take()?;
        let previous = self.swap_content(staged.content);
        if !handed_off {
            if let Ok(mut snapshot_history) = self.latest_snapshot.lock() {
                snapshot_history.clear();
            }
            self.reset_visualizer_to_silence();
            self.rendered_frame_clock.store(0, Ordering::Relaxed);
            self.reset_flux_guard();
        }
        drop(retired);
        drop(previous);
        memory_runtime::release_after_content_change();
        Some(staged.summary)
    }

    fn handoff_pending_for(&self, path: &Path) -> bool {
        self.router.lock().is_ok_and(|router| {
            router
                .last_handoff
                .as_ref()
                .is_some_and(|handoff| handoff.key == path)
        })
    }
    /// Starts the loaded content without opening the audio device, for offline probes that
    /// drive `render_output_offline`.
    pub fn start_offline(&mut self) -> Result<()> {
        let source = self.current_output_source();
        start_source(&source)?;
        lock_router(&self.router)?.active_was_playing = source.is_playing();
        Ok(())
    }

    /// Renders one interleaved stereo block through the output router exactly as the device
    /// callback does (including gapless handoffs), for offline probes. Refuses while a device
    /// is open, since its callback would render concurrently.
    pub fn render_output_offline(&self, output: &mut [f32]) -> Result<()> {
        if self.audio.is_some() {
            return Err(FlutzError::InvalidInput(
                "offline render needs the audio device closed".to_owned(),
            ));
        }
        let context = self.output_context();
        lock_router(&self.router)?.render(output, &context);
        Ok(())
    }

    /// Session output frames rendered since the last content load or seek reset.
    pub fn output_frame_clock(&self) -> u64 {
        self.rendered_frame_clock.load(Ordering::Relaxed)
    }

    /// True while the audio device is open.
    pub fn audio_output_open(&self) -> bool {
        self.audio.is_some()
    }
    pub(super) fn output_context(&self) -> OutputContext {
        OutputContext {
            session_output_gain: Arc::clone(&self.session_output_gain),
            snapshot: Arc::clone(&self.latest_snapshot),
            visualizer: Arc::clone(&self.visualizer_analyzer),
            analyzer_trace: self.analyzer_trace.as_ref().map(Arc::clone),
            render_error_trace: self.render_error_trace.as_ref().map(Arc::clone),
            frame_clock: Arc::clone(&self.rendered_frame_clock),
            sample_rate: self.audio_config.sample_rate,
        }
    }
}

/// Puts staged content into its playing state without touching the device.
fn start_source(source: &OutputSource) -> Result<()> {
    match source {
        OutputSource::Silent => Ok(()),
        OutputSource::Decoded(decoded) => {
            decoded
                .lock()
                .map_err(|_| FlutzError::Runtime("decoded audio lock is poisoned".to_owned()))?
                .play();
            Ok(())
        }
        OutputSource::Chiptune(state) => {
            let mut state = state
                .lock()
                .map_err(|_| FlutzError::Runtime("chiptune engine lock is poisoned".to_owned()))?;
            state.engine.play();
            Ok(())
        }
        OutputSource::Midi(midi) => midi
            .engine
            .lock()
            .map_err(|_| FlutzError::Runtime("playback engine lock is poisoned".to_owned()))?
            .play(),
    }
}
