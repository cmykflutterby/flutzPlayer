use super::*;

#[derive(Clone, Copy, Default)]
pub(super) struct ChiptuneFnsSettingEdits {
    pub render_mode: Option<flutz_chiptune::RenderMode>,
    pub region: Option<flutz_chiptune::Region>,
    pub board: Option<flutz_chiptune::BoardProfile>,
}

impl FlutzDesktopApp {
    pub fn chiptune_loaded(&self) -> bool {
        self.loaded_content
            .as_ref()
            .is_some_and(|content| content.kind == ContentKind::Chiptune)
    }

    pub fn chiptune_render_mode(&self) -> Option<flutz_chiptune::RenderMode> {
        self.playback
            .chiptune_transport_metadata()
            .map(|metadata| metadata.render_mode)
    }

    /// Current subsong, render mode, region and filter of the loaded chiptune.
    pub fn chiptune_transport_metadata(&self) -> Option<ChiptuneTransportMetadata> {
        self.playback.chiptune_transport_metadata()
    }

    /// Display metadata of subsong `index` (zero-based), including unsaved edits.
    pub fn chiptune_subsong_metadata(&self, index: u8) -> Option<&MetadataEditState> {
        if index == self.chiptune_metadata_subsong {
            return Some(&self.metadata_edit_state);
        }
        self.chiptune_subsong_metadata.get(usize::from(index))
    }

    /// Starts subsong `index` (zero-based); playback continues if it was playing.
    pub fn select_chiptune_subsong(&mut self, index: u8) {
        if let Err(error) = self.playback.chiptune_select_subsong(index) {
            self.set_status(format!("{error}"));
            return;
        }
        self.sync_chiptune_subsong_metadata();
    }

    /// Reanalyze: analyses only the current subsong again; the result replaces its saved one.
    pub fn reanalyze_chiptune_subsong(&mut self) {
        match self.playback.chiptune_reanalyze_subsong() {
            Ok(()) => {
                self.mark_dirty();
                self.set_status("Reanalyzing the current subsong".to_owned());
            }
            Err(error) => self.set_status(format!("{error}")),
        }
    }

    /// Rescan: analyses every subsong of the file again; the results replace all saved ones.
    pub fn rescan_chiptune_file(&mut self) {
        match self.playback.chiptune_rescan_file() {
            Ok(()) => {
                self.mark_dirty();
                self.set_status("Rescanning every subsong in the file".to_owned());
            }
            Err(error) => self.set_status(format!("{error}")),
        }
    }

    /// Marks the project dirty when the engine's saved analysis data changed (a Reanalyze or
    /// Rescan result, or a live silence cut), so the change is saved to the FNS.
    pub(super) fn sync_chiptune_analysis_revision(&mut self) {
        let Some(revision) = self
            .playback
            .chiptune_transport_metadata()
            .map(|metadata| metadata.analysis_revision)
        else {
            return;
        };
        if revision != self.chiptune_analysis_revision {
            self.chiptune_analysis_revision = revision;
            self.mark_dirty();
        }
    }

    pub fn set_chiptune_render_mode(&mut self, mode: flutz_chiptune::RenderMode) {
        match self.playback.chiptune_set_render_mode(mode) {
            Ok(()) => {
                self.chiptune_setting_edits_mut().render_mode = Some(mode);
                self.mark_dirty();
            }
            Err(error) => self.set_status(format!("{error}")),
        }
    }

    /// Changes the emulated region; the current subsong restarts on the new clock.
    pub fn set_chiptune_region(&mut self, region: flutz_chiptune::Region) {
        match self.playback.chiptune_set_region(region) {
            Ok(()) => {
                self.chiptune_setting_edits_mut().region = Some(region);
                self.mark_dirty();
            }
            Err(error) => self.set_status(format!("{error}")),
        }
    }

    pub fn set_chiptune_board_profile(&mut self, board: flutz_chiptune::BoardProfile) {
        match self.playback.chiptune_set_board_profile(board) {
            Ok(()) => {
                self.chiptune_setting_edits_mut().board = Some(board);
                self.mark_dirty();
            }
            Err(error) => self.set_status(format!("{error}")),
        }
    }

    /// True when the loaded file declares `region` as supported.
    pub fn chiptune_region_is_native(&self, region: flutz_chiptune::Region) -> bool {
        self.playback.chiptune_region_is_native(region)
    }

    /// Expansion chips the file requests that are not emulated yet (silent).
    pub fn chiptune_sidestepped_chips(&self) -> Vec<String> {
        self.playback.chiptune_sidestepped_chips()
    }

    /// Decoded channel states of the audio being heard, in mixer-strip order.
    pub fn chiptune_channel_display(&self) -> Vec<ChiptuneChannelDisplay> {
        self.playback.chiptune_channel_display()
    }

    /// Swaps the metadata editor to the engine's current subsong, keeping the previous
    /// subsong's edits in memory.
    pub(super) fn sync_chiptune_subsong_metadata(&mut self) {
        if !self.chiptune_loaded() || self.chiptune_subsong_metadata.is_empty() {
            return;
        }
        let Some(subsong) = self
            .playback
            .chiptune_transport_metadata()
            .map(|metadata| metadata.subsong)
        else {
            return;
        };
        if subsong == self.chiptune_metadata_subsong {
            return;
        }
        if let Some(previous) = self
            .chiptune_subsong_metadata
            .get_mut(usize::from(self.chiptune_metadata_subsong))
        {
            previous.clone_from(&self.metadata_edit_state);
        }
        self.chiptune_metadata_subsong = subsong;
        if let Some(next) = self.chiptune_subsong_metadata.get(usize::from(subsong)) {
            self.metadata_edit_state.clone_from(next);
        }
        self.refresh_project_title_from_metadata();
    }

    fn chiptune_setting_edits_mut(&mut self) -> &mut ChiptuneFnsSettingEdits {
        let subsong = self
            .chiptune_transport_metadata()
            .map_or(self.chiptune_metadata_subsong, |metadata| metadata.subsong);
        self.chiptune_subsong_setting_edits
            .entry(subsong)
            .or_default()
    }

    /// Title bar text: `album – project_name` for chiptunes, else the project name.
    pub(super) fn refresh_project_title_from_metadata(&mut self) {
        let metadata = &self.metadata_edit_state;
        self.project_title = if self.chiptune_loaded() && !metadata.album.trim().is_empty() {
            format!(
                "{} – {}",
                metadata.album.trim(),
                metadata.project_name.trim()
            )
        } else {
            metadata.project_name.clone()
        };
    }

    fn apply_metadata_for_chiptune(&mut self, path: &Path) {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let records = match self.playback.chiptune_subsong_metadata() {
            Ok(records) => records,
            Err(error) => {
                self.set_status(format!("chiptune metadata unavailable: {error}"));
                Vec::new()
            }
        };
        self.chiptune_subsong_metadata = records
            .iter()
            .enumerate()
            .map(|(index, metadata)| {
                MetadataEditState::from_track_metadata(
                    metadata,
                    format!("Song {}", index + 1),
                    file_name.clone(),
                )
            })
            .collect();
        self.chiptune_metadata_subsong = self
            .playback
            .chiptune_transport_metadata()
            .map_or(0, |metadata| metadata.subsong);
        match self
            .chiptune_subsong_metadata
            .get(usize::from(self.chiptune_metadata_subsong))
        {
            Some(current) => self.metadata_edit_state = current.clone(),
            None => self.apply_metadata_for_plain_midi(path),
        }
        self.refresh_project_title_from_metadata();
        self.metadata_edit_dirty = false;
    }

    /// The loaded file's mixer strips and master section, both render modes.
    pub fn chiptune_mixer_config(&self) -> Option<flutz_chiptune::ChiptuneMixerConfig> {
        self.playback.chiptune_mixer_config()
    }

    /// Applies a mixer edit to the engine before its next rendered block.
    pub fn set_chiptune_mixer_config(&mut self, config: flutz_chiptune::ChiptuneMixerConfig) {
        match self.playback.set_chiptune_mixer_config(config) {
            Ok(()) => self.mark_dirty(),
            Err(error) => self.set_status(format!("{error}")),
        }
    }

    /// Each strip's contribution to the chiptune output from the latest audio block, where 1.0
    /// clips; empty in Authentic mode.
    pub fn chiptune_channel_meters(
        &self,
    ) -> Vec<(flutz_chiptune::ChannelId, flutz_mixer::MeterReading)> {
        self.playback.chiptune_channel_meters()
    }

    /// Shown meter height (0..=1) for a chiptune strip: its mix contribution on the dB meter
    /// scale, with ballistics.
    pub fn chiptune_meter_level(&self, channel: flutz_chiptune::ChannelId) -> f32 {
        self.chiptune_meter_levels
            .iter()
            .find(|(shown, _)| *shown == channel)
            .map_or(0.0, |(_, level)| *level)
    }

    pub(super) fn refresh_chiptune_meter_levels(&mut self, elapsed_seconds: f32) {
        let meters = self.playback.chiptune_channel_meters();
        self.chiptune_meter_levels
            .retain(|(channel, _)| meters.iter().any(|(metered, _)| metered == channel));
        for (channel, meter) in meters {
            let target = crate::repaint_policy::db_meter_fraction(meter.peak);
            match self
                .chiptune_meter_levels
                .iter_mut()
                .find(|(shown, _)| *shown == channel)
            {
                Some((_, level)) => {
                    *level = crate::repaint_policy::db_meter_ballistics(
                        *level,
                        target,
                        elapsed_seconds,
                    );
                }
                None => self.chiptune_meter_levels.push((channel, target)),
            }
        }
    }

    /// Passes the current subsong plays before playback moves on; `None` loops forever.
    pub fn chiptune_loop_passes(&self) -> Option<Option<u64>> {
        self.chiptune_transport_metadata()
            .map(|metadata| metadata.loop_passes)
    }

    /// Loops every subsong of the loaded file forever (the transport ⟲ button's ON state).
    pub fn set_chiptune_loop_infinite(&mut self) {
        self.set_loop_enabled(true);
    }

    /// Plays every subsong of the loaded file `passes` times (1–255), then moves on.
    pub fn set_chiptune_loop_passes(&mut self, passes: u8) {
        match self
            .playback
            .chiptune_set_loop_passes(u64::from(passes.max(1)))
        {
            Ok(()) => self.mark_dirty(),
            Err(error) => {
                self.set_status(format!("{error}"));
                return;
            }
        }
        if self.loop_enabled {
            self.set_loop_enabled(false);
        }
    }

    /// Loop defaults for chiptune files opened later; FNS loop settings still take priority.
    pub fn set_chiptune_loop_defaults(&mut self, defaults: ChiptuneLoopDefaults) {
        self.playback.set_chiptune_loop_defaults(defaults);
    }

    /// Render mode, filter, region, length and master defaults for chiptune files opened later
    /// (the `[chiptune]` ini keys); the mixer `HW` button resets to these masters.
    pub fn set_chiptune_open_defaults(&mut self, defaults: ChiptuneOpenDefaults) {
        self.playback.set_chiptune_open_defaults(defaults);
    }

    pub fn chiptune_open_defaults(&self) -> ChiptuneOpenDefaults {
        self.playback.chiptune_open_defaults()
    }

    pub fn chiptune_loop_defaults(&self) -> ChiptuneLoopDefaults {
        self.playback.chiptune_loop_defaults()
    }

    /// The loaded file's silence timeout in milliseconds (0 = off).
    pub fn chiptune_silence_timeout_ms(&self) -> Option<u32> {
        self.chiptune_transport_metadata()
            .map(|metadata| metadata.silence_timeout_ms)
    }

    /// Changes the loaded file's silence timeout (0 = off) until another file is opened.
    pub fn set_chiptune_silence_timeout_ms(&mut self, timeout_ms: u32) {
        match self.playback.chiptune_set_silence_timeout_ms(timeout_ms) {
            Ok(()) => self.mark_dirty(),
            Err(error) => self.set_status(format!("{error}")),
        }
    }

    /// Opens an NSF, NSFe or FNS file. ⟲ follows the resolved loop: ON only for infinite loops.
    pub(super) fn load_chiptune_path(
        &mut self,
        path: PathBuf,
        descriptor: FormatDescriptor,
        autoplay: bool,
        playlist_entry_load: bool,
    ) {
        let content_generation = self.begin_content_generation();
        let trace = self.begin_user_trace("file.load_chiptune");
        let loaded = match self.adopt_staged_playback(&path, autoplay) {
            Some(summary) => Ok(summary),
            None => {
                let bytes = match fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        self.set_status(format!("failed to read {}: {error}", path.display()));
                        self.finish_user_trace(trace, "file.load_chiptune", "read_error");
                        return;
                    }
                };
                self.playback.load_chiptune(
                    path.clone(),
                    descriptor.id,
                    descriptor.friendly_name,
                    bytes,
                )
            }
        };
        let summary = match loaded {
            Ok(summary) => summary,
            Err(error) => {
                self.set_status(format!("{error}"));
                self.finish_user_trace(trace, "file.load_chiptune", "error");
                return;
            }
        };
        match self.playback.chiptune_fns_project() {
            Ok(project) => self.chiptune_project_file = Some(project),
            Err(error) => {
                self.set_status(format!("FNS save state unavailable: {error}"));
                self.chiptune_project_file = None;
            }
        }

        self.loaded_content = Some(LoadedContentState {
            generation: content_generation,
            kind: ContentKind::Chiptune,
            format_id: descriptor.id.to_owned(),
            friendly_name: descriptor.friendly_name.to_owned(),
            mastering: descriptor.mastering,
            wrapped_extension: Some("fns".to_owned()),
            decoded_wrapper: None,
            loop_pairs_usable: false,
            loop_pair_warning: None,
            decoded_source_path: None,
            decoded_source_bytes: None,
        });
        self.current_path = Some(path.display().to_string());
        self.transport_position = 0.0;
        self.run_state = AppRunState::Idle;
        self.apply_metadata_for_chiptune(&path);

        self.soundfonts.clear();
        self.coverage_cache.clear();
        self.selected_soundfont = 0;
        self.mixer_assignment_mode = MixerAssignmentMode::Manual;
        self.master = MasterControls::default();
        self.smart_mix = SmartMixControls::default();
        // ⟲ mirrors the resolved loop (FNS settings, else the loop defaults), read before the
        // sync below so turning it off cannot override an infinite default: ON only when the
        // file loops forever. A playlist's repeat-track mode turns it on; other repeat modes
        // keep the resolved loop so fixed/none still advance and infinite still holds.
        let loops_forever = self.chiptune_loop_passes() == Some(None);
        self.loop_enabled = loops_forever;
        self.loop_mode = if loops_forever {
            LoopMode::Infinite
        } else {
            LoopMode::None
        };
        self.loop_start_tick = 0;
        self.loop_end_tick = 0;
        self.loop_count = 1;
        self.sync_playback_output_volume();
        self.sync_playback_loop_settings();
        let repeat_track = self
            .playlist
            .as_ref()
            .is_some_and(|playlist| playlist.repeat_mode == PlaylistRepeatMode::Track);
        if playlist_entry_load && repeat_track {
            self.sync_loop_button_from_playlist_repeat_mode(false);
        }
        self.reset_strip_layout();
        self.sync_playback_controls();
        self.peq_edit_state = PeqEditState::default();
        // A new engine starts at revision 0; results that already arrived during the load
        // still count as changes.
        self.chiptune_analysis_revision = 0;
        self.dirty = false;

        let sidestepped = self.playback.chiptune_sidestepped_chips();
        if sidestepped.is_empty() {
            self.set_status(summary);
        } else {
            self.set_status(format!(
                "{summary}. Expansion chips not emulated (silent): {}",
                sidestepped.join(", ")
            ));
        }
        self.finish_user_trace(trace, "file.load_chiptune", "ok");
        if autoplay {
            self.play();
        }
    }
}
