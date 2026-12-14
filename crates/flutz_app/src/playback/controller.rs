use super::*;

impl PlaybackController {
    pub fn new(
        data_dir: PathBuf,
        catalog: Vec<SoundFontCatalogEntry>,
        audio_backend: AudioBackend,
        debug_analyzer: bool,
        debug_render_errors: bool,
    ) -> Self {
        let mut soundfont_cache = SoundFontRuntimeCache::default();
        soundfont_cache.set_worker_memory_binder(Some(Arc::new(|| {
            Box::new(memory_runtime::bind_worker_thread(
                MemoryDomain::SoundFontDecode,
            ))
        })));
        Self {
            data_dir,
            catalog,
            engine: None,
            mixer: Arc::new(Mutex::new(MixerEngine::new(MixerSettings::default()))),
            mixer_controls: Arc::new(Mutex::new(MixerControlState::default())),
            session_output_gain: Arc::new(Mutex::new(0.5)),
            latest_snapshot: Arc::new(Mutex::new(SnapshotHistory::default())),
            visualizer_analyzer: Arc::new(Mutex::new(VisualizerAnalyzer::new(
                VisualizerAnalyzerConfig::with_sample_rate(
                    AudioDeviceConfig::default().sample_rate,
                ),
            ))),
            analyzer_trace: debug_analyzer
                .then(AnalyzerTrace::open)
                .flatten()
                .map(|trace| Arc::new(Mutex::new(trace))),
            render_error_trace: debug_render_errors
                .then(RenderErrorTrace::open)
                .flatten()
                .map(|trace| Arc::new(Mutex::new(trace))),
            rendered_frame_clock: Arc::new(AtomicU64::new(0)),
            audio_backend,
            audio: None,
            audio_config: AudioDeviceConfig::default(),
            session_format: None,
            router: Arc::new(Mutex::new(OutputRouter::new())),
            staging: false,
            staged: None,
            flux_guard: Mutex::new(FluxGuard::default()),
            audio_error: None,
            decoded_audio: None,
            chiptune: None,
            chiptune_ui_view: Mutex::new(ChiptuneUiView::default()),
            chiptune_loop_defaults: ChiptuneLoopDefaults::default(),
            chiptune_open_defaults: ChiptuneOpenDefaults::default(),
            loaded_midi: None,
            loaded_midi_bytes: None,
            loaded_soundfonts: Vec::new(),
            loaded_coverages: BTreeMap::new(),
            soundfont_cache,
            midi_transport: MidiTransportMetadata::default(),
            midi_strips: Arc::new(Mutex::new(Vec::new())),
            render_scratch: Arc::new(Mutex::new(PlaybackRenderScratch::default())),
            render_churn: Arc::new(Mutex::new(RenderChurnDiagnostics::default())),
            lifecycle: PlaybackLifecycleDiagnostics::default(),
            last_demand_profile: MidiDemandProfile::default(),
            last_midi_scan: PlaybackMidiScanDiagnostics::default(),
            last_soundfont_demand: SoundFontDemandDiagnostics::default(),
            loaded_subset_state: BTreeMap::new(),
            subset_transition: PlaybackSubsetTransitionDiagnostics::default(),
            last_subset_plans: BTreeMap::new(),
            last_soundfont_load: PlaybackSoundFontLoadDiagnostics::default(),
            ui_waker: None,
            last_prewarm: None,
        }
    }

    /// Installs the callback the audio thread uses to wake the UI when
    /// playback stops on its own; streams opened afterwards pick it up.
    pub fn set_ui_waker(&mut self, waker: UiWaker) {
        if let Ok(mut router) = self.router.lock() {
            router.ui_waker = Some(Arc::clone(&waker));
        }
        self.ui_waker = Some(waker);
    }

    /// Pins the session output format instead of querying the device, for probes and offline
    /// renders. Only allowed before any content is loaded, since loaded content renders at
    /// the format it was loaded with.
    pub fn set_session_format(&mut self, format: AudioDeviceFormat) -> Result<()> {
        if format.sample_rate == 0 || format.channels == 0 {
            return Err(FlutzError::InvalidInput(
                "session format needs a sample rate and channels".to_owned(),
            ));
        }
        if self.has_loaded_content() {
            return Err(FlutzError::InvalidInput(
                "session format can only be set before content is loaded".to_owned(),
            ));
        }
        self.apply_session_format(format);
        Ok(())
    }

    /// The fixed output format every source renders at; queried from the default device on
    /// first use (the most channels, then the highest rate), falling back to 48 kHz stereo.
    pub fn resolve_session_format(&mut self) -> AudioDeviceFormat {
        if let Some(format) = self.session_format {
            return format;
        }
        let format = AudioOutput::default_device_formats(self.audio_backend)
            .ok()
            .and_then(|formats| select_session_format(&formats))
            .unwrap_or(AudioDeviceFormat {
                sample_rate: AudioDeviceConfig::default().sample_rate,
                channels: 2,
            });
        self.apply_session_format(format);
        format
    }

    pub(super) fn session_sample_rate(&mut self) -> u32 {
        self.resolve_session_format().sample_rate
    }

    fn apply_session_format(&mut self, format: AudioDeviceFormat) {
        self.session_format = Some(format);
        // Sources render stereo; the backend maps stereo onto the device's channel layout.
        self.audio_config = AudioDeviceConfig {
            sample_rate: format.sample_rate,
            channels: 2,
            internal_block_frames: PlaybackConfig::default().block_frames as u16,
            ..AudioDeviceConfig::default()
        };
        if let Ok(mut analyzer) = self.visualizer_analyzer.lock() {
            *analyzer = VisualizerAnalyzer::new(VisualizerAnalyzerConfig::with_sample_rate(
                format.sample_rate,
            ));
        }
    }

    fn has_loaded_content(&self) -> bool {
        self.engine.is_some() || self.decoded_audio.is_some() || self.chiptune.is_some()
    }

    pub fn play(&mut self) -> Result<AudioPlaybackStatus> {
        self.prewarm_if_resuming_cold();
        if let Some(status) = self.chiptune_play()? {
            return Ok(status);
        }
        if let Some(decoded) = self.decoded_audio.as_ref().map(Arc::clone) {
            {
                let mut decoded = decoded.lock().map_err(|_| {
                    FlutzError::Runtime("decoded audio lock is poisoned".to_owned())
                })?;
                decoded.play();
            }
            if let Err(error) = self.ensure_audio_stream() {
                let message = format!("audio unavailable: {error}");
                self.audio_error = Some(message.clone());
                if let Ok(mut decoded) = decoded.lock() {
                    decoded.pause();
                }
                return Ok(AudioPlaybackStatus::AudioUnavailable(message));
            }
            if let Some(audio) = &mut self.audio {
                if let Err(error) = audio.resume() {
                    self.audio = None;
                    let message = format!("audio resume failed: {error}");
                    self.audio_error = Some(message.clone());
                    if let Ok(mut decoded) = decoded.lock() {
                        decoded.pause();
                    }
                    return Ok(AudioPlaybackStatus::AudioUnavailable(message));
                }
            }
            self.update_latency_control();
            self.audio_error = None;
            memory_runtime::note_audio_activity();
            return Ok(AudioPlaybackStatus::Audible);
        }
        let engine = self.engine.as_ref().ok_or_else(|| {
            FlutzError::InvalidInput("load a MIDI file before playing".to_owned())
        })?;
        {
            let mut engine = engine
                .lock()
                .map_err(|_| FlutzError::Runtime("playback engine lock is poisoned".to_owned()))?;
            if engine.state() == PlaybackState::Paused {
                engine.resume();
            } else {
                engine.play()?;
            }
        }
        if let Err(error) = self.ensure_audio_stream() {
            let message = format!("audio unavailable: {error}");
            self.audio_error = Some(message.clone());
            if let Some(engine) = &self.engine {
                if let Ok(mut engine) = engine.lock() {
                    engine.pause();
                }
            }
            return Ok(AudioPlaybackStatus::AudioUnavailable(message));
        }
        if let Some(audio) = &mut self.audio {
            if let Err(error) = audio.resume() {
                self.audio = None;
                let message = format!("audio resume failed: {error}");
                self.audio_error = Some(message.clone());
                if let Some(engine) = &self.engine {
                    if let Ok(mut engine) = engine.lock() {
                        engine.pause();
                    }
                }
                return Ok(AudioPlaybackStatus::AudioUnavailable(message));
            }
        }
        self.update_latency_control();
        self.audio_error = None;
        memory_runtime::note_audio_activity();
        Ok(AudioPlaybackStatus::Audible)
    }

    pub fn pause(&mut self) -> Result<()> {
        {
            // Held across the content change so the callback cannot read the pause as an end.
            let router = Arc::clone(&self.router);
            let mut router = lock_router(&router)?;
            self.chiptune_pause_locked()?;
            if let Some(decoded) = &self.decoded_audio {
                decoded
                    .lock()
                    .map_err(|_| {
                        FlutzError::Runtime("decoded audio lock is poisoned".to_owned())
                    })?
                    .pause();
            }
            if let Some(engine) = &self.engine {
                engine
                    .lock()
                    .map_err(|_| {
                        FlutzError::Runtime("playback engine lock is poisoned".to_owned())
                    })?
                    .pause();
            }
            // After a handoff the controller has not adopted yet, the router plays new content.
            router.active.pause();
            router.active_was_playing = false;
        }
        if let Some(audio) = &mut self.audio {
            if let Err(error) = audio.pause() {
                self.audio = None;
                self.audio_error = Some(format!("audio pause failed: {error}"));
            }
        }
        memory_runtime::record_audio_working_set();
        self.mixer
            .lock()
            .map_err(|_| FlutzError::Runtime("mixer lock is poisoned".to_owned()))?
            .reset_state_and_release_scratch();
        if let Ok(mut snapshot_history) = self.latest_snapshot.lock() {
            snapshot_history.clear();
        }
        self.reset_visualizer_to_silence();
        self.rendered_frame_clock.store(0, Ordering::Relaxed);
        self.reset_flux_guard();
        memory_runtime::decay_idle_reuse_preserving(false);
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        {
            let router = Arc::clone(&self.router);
            let mut router = lock_router(&router)?;
            self.chiptune_stop_locked()?;
            if let Some(decoded) = &self.decoded_audio {
                decoded
                    .lock()
                    .map_err(|_| {
                        FlutzError::Runtime("decoded audio lock is poisoned".to_owned())
                    })?
                    .stop();
            }
            if let Some(engine) = &self.engine {
                engine
                    .lock()
                    .map_err(|_| {
                        FlutzError::Runtime("playback engine lock is poisoned".to_owned())
                    })?
                    .stop();
            }
            router.active_was_playing = false;
        }
        // Drops any staged next track and an un-adopted handoff, back to the loaded content.
        self.sync_router_active();
        if let Some(audio) = &mut self.audio {
            if let Err(error) = audio.pause() {
                self.audio = None;
                self.audio_error = Some(format!("audio pause failed: {error}"));
            }
        }
        memory_runtime::record_audio_working_set();
        self.mixer
            .lock()
            .map_err(|_| FlutzError::Runtime("mixer lock is poisoned".to_owned()))?
            .reset_state_and_release_scratch();
        if let Ok(mut snapshot_history) = self.latest_snapshot.lock() {
            snapshot_history.clear();
        }
        self.reset_visualizer_to_silence();
        self.rendered_frame_clock.store(0, Ordering::Relaxed);
        self.reset_flux_guard();
        memory_runtime::decay_idle_reuse_preserving(false);
        Ok(())
    }

    pub fn release_idle_resources(&mut self) -> Result<()> {
        self.stop()?;
        self.audio = None;
        self.audio_error = None;
        self.engine = None;
        self.decoded_audio = None;
        self.chiptune = None;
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
        self.soundfont_cache.clear();
        self.sync_router_active();
        self.mixer
            .lock()
            .map_err(|_| FlutzError::Runtime("mixer lock is poisoned".to_owned()))?
            .reset_state_and_release_scratch();
        if let Ok(mut snapshot_history) = self.latest_snapshot.lock() {
            snapshot_history.clear();
        }
        self.render_scratch
            .lock()
            .map_err(|_| {
                FlutzError::Runtime("playback render scratch lock is poisoned".to_owned())
            })?
            .release_capacity();
        self.reset_visualizer_to_silence();
        self.rendered_frame_clock.store(0, Ordering::Relaxed);
        self.reset_flux_guard();
        memory_runtime::aggressive_release();
        Ok(())
    }

    pub fn retry_audio(&mut self) -> Result<()> {
        self.audio = None;
        self.audio_error = None;
        self.reset_flux_guard();
        self.ensure_audio_stream()?;
        Ok(())
    }

    pub fn status_line(&self) -> String {
        if let Some(status) = self.chiptune_status_line() {
            return status;
        }
        if let Some(decoded) = &self.decoded_audio {
            return decoded
                .lock()
                .map(|decoded| {
                    format!(
                        "{}, {} Hz, {} channel(s), {}",
                        decoded.metadata.friendly_name,
                        decoded.metadata.sample_rate,
                        decoded.metadata.channels,
                        self.audio_status_text()
                    )
                })
                .unwrap_or_else(|_| "decoded audio unavailable".to_owned());
        }
        let Some(engine) = &self.engine else {
            return "no MIDI loaded".to_owned();
        };
        match engine.lock() {
            Ok(engine) => format!(
                "{} synth(s), {} Hz, {}",
                engine.instance_count(),
                engine.sample_rate(),
                self.audio_status_text()
            ),
            Err(_) => "playback engine unavailable".to_owned(),
        }
    }

    pub fn audio_status_text(&self) -> String {
        if let Some(error) = &self.audio_error {
            format!("audio unavailable ({error})")
        } else if let Some(audio) = &self.audio {
            let diagnostics = audio.diagnostics();
            let device = diagnostics
                .opened_device_name
                .as_deref()
                .unwrap_or("default playback");
            format!("audio ready via {} ({device})", audio.backend_name())
        } else {
            "audio closed".to_owned()
        }
    }

    pub fn playback_active(&self) -> bool {
        if let Some(playing) = self.chiptune_playing() {
            return playing;
        }
        if self.engine_state() == Some(PlaybackState::Playing) {
            return true;
        }
        self.decoded_audio
            .as_ref()
            .and_then(|decoded| decoded.lock().ok().map(|decoded| decoded.is_playing()))
            .unwrap_or(false)
    }

    /// Opens the device once per session. The callback renders through the router, so loads
    /// and gapless handoffs change what it plays without reopening the device.
    pub(super) fn ensure_audio_stream(&mut self) -> Result<()> {
        if self.audio.is_some() {
            return Ok(());
        }
        if !self.has_loaded_content() {
            return Err(FlutzError::InvalidInput(
                "load content before opening audio".to_owned(),
            ));
        }
        self.resolve_session_format();
        let router = Arc::clone(&self.router);
        let context = self.output_context();

        let audio =
            AudioOutput::open_f32_stream(self.audio_backend, self.audio_config, move |output| {
                let _allocation_scope = AllocationScopeGuard::enter(AllocationScope::AudioCallback);
                let waker = match router.lock() {
                    Ok(mut router) => {
                        let wake = router.render(output, &context);
                        wake.then(|| router.ui_waker.clone()).flatten()
                    }
                    Err(_) => {
                        output.fill(0.0);
                        None
                    }
                };
                // Woken outside the router lock so the UI can act on the end immediately.
                if let Some(waker) = waker {
                    waker();
                }
            })
            .map_err(FlutzError::Runtime)?;
        self.audio = Some(audio);
        self.audio_error = None;
        Ok(())
    }

    /// Points the router at the controller's loaded content, dropping any staged source and
    /// un-adopted handoff. Replaced sources are dropped here, on the control thread.
    pub(super) fn sync_router_active(&mut self) {
        self.staged = None;
        let source = self.current_output_source();
        let released = match self.router.lock() {
            Ok(mut router) => router.set_active(source),
            Err(_) => Vec::new(),
        };
        drop(released);
    }

    pub(super) fn current_output_source(&self) -> OutputSource {
        if let Some(chiptune) = &self.chiptune {
            return OutputSource::Chiptune(Arc::clone(chiptune));
        }
        if let Some(decoded) = &self.decoded_audio {
            return OutputSource::Decoded(Arc::clone(decoded));
        }
        if let Some(engine) = &self.engine {
            return OutputSource::Midi(Box::new(MidiOutputSource {
                engine: Arc::clone(engine),
                mixer: Arc::clone(&self.mixer),
                controls: Arc::clone(&self.mixer_controls),
                strips: Arc::clone(&self.midi_strips),
                scratch: Arc::clone(&self.render_scratch),
                churn: Arc::clone(&self.render_churn),
                soundfont_ids: self.loaded_soundfonts.clone(),
                midi_source: self.loaded_midi.clone(),
                midi_scan: self.last_midi_scan.clone(),
            }));
        }
        OutputSource::Silent
    }
    pub(super) fn record_engine_replacement(&mut self) {
        let Some(engine) = &self.engine else {
            return;
        };
        let Ok(engine) = engine.lock() else {
            return;
        };
        let memory = engine.memory_debug();
        self.lifecycle.engine_replacements = self.lifecycle.engine_replacements.saturating_add(1);
        self.lifecycle.cumulative_replaced_engine_estimated_bytes = self
            .lifecycle
            .cumulative_replaced_engine_estimated_bytes
            .saturating_add(memory.estimated_bytes as u64);
        self.lifecycle.last_replaced_engine_estimated_bytes = memory.estimated_bytes;
        self.lifecycle.last_replaced_engine_instances = memory.instance_count;
        self.lifecycle.last_replaced_stem_effects = memory.stem_effects;
        self.lifecycle.last_replaced_stem_effect_bytes = memory.stem_effect_bytes;
    }
}

impl Drop for PlaybackController {
    fn drop(&mut self) {
        if let Some(audio) = &mut self.audio {
            let _ = audio.pause();
        }
        self.audio = None;
        if let Ok(mut mixer) = self.mixer.lock() {
            mixer.reset_state_and_release_scratch();
        }
        self.soundfont_cache.clear();
        memory_runtime::purge_domain(MemoryDomain::FileLoad);
        memory_runtime::purge_domain(MemoryDomain::PlaybackLoad);
        memory_runtime::purge_domain(MemoryDomain::SoundFontDecode);
        memory_runtime::decay_idle_reuse_preserving(false);
    }
}

pub(super) fn lock_router(router: &Mutex<OutputRouter>) -> Result<MutexGuard<'_, OutputRouter>> {
    router
        .lock()
        .map_err(|_| FlutzError::Runtime("output router lock is poisoned".to_owned()))
}