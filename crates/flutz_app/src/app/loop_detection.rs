use super::*;
use flutz_autoloop::{
    detect_loops, rank_retained_pairs, retained_pair_prefix, DetectionCompletion, DetectionOptions,
    LoopPair, PcmView, RankingOptions,
};
use std::mem::size_of;

const LOOP_ANALYSIS_PCM_LIMIT_BYTES: usize = 256 * 1024 * 1024;
const LOOP_ANALYSIS_CHUNK_FRAMES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopDetectionStatus {
    Unavailable,
    Idle,
    ValidatingSavedList,
    Running,
    Complete {
        pair_count: usize,
        completion: Option<DetectionCompletion>,
    },
    Failed(String),
    Unsupported(String),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct LoopDetectionStamp {
    content_generation: u64,
    job_generation: u64,
    endpoint_edit_generation: u64,
}

struct LoopDetectionJobResult {
    stamp: LoopDetectionStamp,
    sample_rate: u32,
    channels: usize,
    frame_count: u64,
    pairs: Option<Vec<LoopPairRecord>>,
    completion: Option<DetectionCompletion>,
    detect: bool,
    error: Option<String>,
}

pub(super) struct PendingLoopDetection {
    stamp: LoopDetectionStamp,
    pub(super) cancellation: CancellationToken,
    receiver: mpsc::Receiver<LoopDetectionJobResult>,
}

impl FlutzDesktopApp {
    pub(crate) fn loop_detection_content_generation(&self) -> u64 {
        self.content_generation
    }

    pub fn loop_detection_status(&self) -> &LoopDetectionStatus {
        &self.loop_detection_status
    }

    pub fn loop_pair_list(&self) -> Option<&LoopPairList> {
        let content = self.loaded_content.as_ref()?;
        if !content.loop_pairs_usable {
            return None;
        }
        content.decoded_wrapper.as_ref()?.loop_pairs.as_ref()
    }

    /// Applies finished background decoded-load and loop-detection results; `update` calls this each frame.
    pub fn process_pending_content_jobs(&mut self) {
        self.process_pending_decoded_audio_load();
        self.process_pending_loop_detection();
    }

    pub fn has_pending_content_jobs(&self) -> bool {
        self.pending_decoded_audio_load.is_some() || self.pending_loop_detection.is_some()
    }

    pub fn start_loop_detection(&mut self) {
        let Some(content) = self.loaded_content.as_ref() else {
            self.loop_detection_status = LoopDetectionStatus::Unavailable;
            self.set_status("Load decoded audio before detecting loops");
            return;
        };
        if content.mastering != MasteringCapability::DecodedAudioPeq {
            self.loop_detection_status = LoopDetectionStatus::Unavailable;
            self.set_status("Loop detection is available for decoded audio only");
            return;
        }
        let Some(wrapper) = content.decoded_wrapper.as_ref() else {
            self.loop_detection_status =
                LoopDetectionStatus::Failed("decoded audio metadata is unavailable".to_owned());
            self.set_status("Loop detection unavailable: decoded audio metadata is missing");
            return;
        };
        let Some(source) = analysis_source(content, wrapper) else {
            self.loop_detection_status =
                LoopDetectionStatus::Failed("decoded audio source is unavailable".to_owned());
            self.set_status("Loop detection unavailable: encoded source data is missing");
            return;
        };
        let Some(playback) = self.playback.decoded_transport_metadata() else {
            self.loop_detection_status =
                LoopDetectionStatus::Unsupported("decoded playback metadata is unavailable".into());
            self.set_status("Loop detection unsupported: playback frame coordinates are unknown");
            return;
        };
        if playback.frame_length == 0 {
            let reason = "playback does not provide a known source-frame length".to_owned();
            self.loop_detection_status = LoopDetectionStatus::Unsupported(reason.clone());
            self.set_status(format!("Loop detection unsupported: {reason}"));
            return;
        }
        let format_id = content.format_id.clone();
        if let Err(error) = self.schedule_loop_job(source, format_id, true) {
            self.loop_detection_status = LoopDetectionStatus::Failed(error.clone());
            self.set_status(format!("Loop detection failed to start: {error}"));
            return;
        }
        self.loop_detection_status = LoopDetectionStatus::Running;
        self.set_status("Detecting loops from an independent decoded audio stream");
    }

    pub fn cancel_loop_detection(&mut self) {
        if self.pending_loop_detection.is_none() {
            return;
        }
        self.cancel_pending_loop_detection();
        self.loop_detection_status = if self
            .loaded_content
            .as_ref()
            .is_some_and(|content| content.mastering == MasteringCapability::DecodedAudioPeq)
        {
            LoopDetectionStatus::Idle
        } else {
            LoopDetectionStatus::Unavailable
        };
        self.set_status("Loop detection canceled");
    }

    pub fn navigate_detected_loop_pair(&mut self, next: bool) -> Result<()> {
        let list = self.loop_pair_list().ok_or_else(|| {
            FlutzError::InvalidInput("no validated loop-pair list is available".into())
        })?;
        let pair_count = retained_pair_prefix(&list.pairs).len();
        if pair_count == 0 {
            return Err(FlutzError::InvalidInput(
                "no detected loop pairs are available".into(),
            ));
        }
        let selected = list
            .selected_index
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index < pair_count);
        let next_index =
            loop_pair_navigation_index(selected, pair_count, next).ok_or_else(|| {
                FlutzError::InvalidInput("no detected loop pairs are available".into())
            })?;
        let next_index = u64::try_from(next_index).map_err(|_| {
            FlutzError::InvalidInput("loop-pair index exceeds supported range".into())
        })?;
        self.select_detected_loop_pair(next_index)
    }

    pub fn select_detected_loop_pair(&mut self, index: u64) -> Result<()> {
        let playback = self
            .playback
            .decoded_transport_metadata()
            .ok_or_else(|| FlutzError::InvalidInput("decoded audio is not loaded".into()))?;
        let content = self
            .loaded_content
            .as_ref()
            .filter(|content| {
                content.mastering == MasteringCapability::DecodedAudioPeq
                    && content.loop_pairs_usable
            })
            .ok_or_else(|| {
                FlutzError::InvalidInput("no validated loop-pair list is available".into())
            })?;
        let list = content
            .decoded_wrapper
            .as_ref()
            .and_then(|wrapper| wrapper.loop_pairs.as_ref())
            .ok_or_else(|| FlutzError::InvalidInput("loop detection has not completed".into()))?;
        if list.source_sample_rate != u64::from(playback.sample_rate)
            || list.source_channels != playback.channels as u64
            || list.source_frame_count != playback.frame_length
        {
            return Err(FlutzError::InvalidInput(
                "saved loop-pair coordinates do not match the decoded source".into(),
            ));
        }
        let pair = usize::try_from(index)
            .ok()
            .and_then(|index| retained_pair_prefix(&list.pairs).get(index))
            .map(|record| record.pair)
            .ok_or_else(|| FlutzError::InvalidInput("loop-pair index is out of range".into()))?;

        let trace = self.begin_user_trace("loop_detection.select_pair");
        self.cancel_pending_loop_detection();
        self.loop_endpoint_edit_generation = self.loop_endpoint_edit_generation.wrapping_add(1);
        let previous = self.loop_state_tuple();
        let previous_endpoints = (self.loop_start_tick, self.loop_end_tick);
        self.loop_start_tick = pair.start_frame();
        self.loop_end_tick = pair.end_frame();
        if let Err(error) = self
            .playback
            .set_loop_settings(self.current_loop_settings())
        {
            self.loop_start_tick = previous_endpoints.0;
            self.loop_end_tick = previous_endpoints.1;
            self.set_status(format!("Failed to apply selected loop pair: {error}"));
            self.finish_user_trace(trace, "loop_detection.select_pair", "error");
            return Err(error);
        }
        if previous != self.loop_state_tuple() {
            self.mark_dirty();
        }
        let mut changed_list = false;
        if let Some(saved_list) = self
            .loaded_content
            .as_mut()
            .and_then(|content| content.decoded_wrapper.as_mut())
            .and_then(|wrapper| wrapper.loop_pairs.as_mut())
        {
            changed_list = saved_list.selected_index != Some(index);
            saved_list.selected_index = Some(index);
        }
        if changed_list {
            self.mark_dirty();
        }
        self.finish_user_trace(trace, "loop_detection.select_pair", "ok");
        Ok(())
    }

    pub(super) fn process_pending_loop_detection(&mut self) {
        let Some(pending) = &self.pending_loop_detection else {
            return;
        };
        let stamp = pending.stamp;
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending_loop_detection = None;
                let message = "loop detection worker exited without reporting a result".to_owned();
                self.loop_detection_status = LoopDetectionStatus::Failed(message.clone());
                self.set_status(message);
                return;
            }
        };
        self.pending_loop_detection = None;
        if result.stamp != stamp || !self.is_current_loop_detection_stamp(stamp) {
            return;
        }
        if let Some(error) = result.error {
            if error == "loop detection was cancelled" {
                self.loop_detection_status = LoopDetectionStatus::Idle;
                return;
            }
            self.loop_detection_status = LoopDetectionStatus::Failed(error.clone());
            self.set_status(format!("Loop detection failed: {error}"));
            return;
        }
        let Some(playback) = self.playback.decoded_transport_metadata() else {
            self.loop_detection_status = LoopDetectionStatus::Unsupported(
                "decoded playback metadata is unavailable".to_owned(),
            );
            self.set_status("Loop detection unsupported: playback frame coordinates are unknown");
            return;
        };
        if playback.sample_rate != result.sample_rate
            || playback.channels != result.channels
            || playback.frame_length == 0
            || playback.frame_length != result.frame_count
        {
            let reason = format!(
                "independent decode is {} Hz/{} ch/{} frames; playback is {} Hz/{} ch/{} frames",
                result.sample_rate,
                result.channels,
                result.frame_count,
                playback.sample_rate,
                playback.channels,
                playback.frame_length
            );
            if let Some(content) = self.loaded_content.as_mut() {
                content.loop_pairs_usable = false;
            }
            self.loop_detection_status = LoopDetectionStatus::Unsupported(reason.clone());
            self.set_status(format!(
                "Loop-pair list disabled: independent decode coordinates do not match playback ({reason})"
            ));
            return;
        }
        if !result.detect {
            self.validate_loaded_loop_pairs(
                result.sample_rate,
                result.channels,
                result.frame_count,
            );
            return;
        }
        let Some(pairs) = result.pairs else {
            self.loop_detection_status =
                LoopDetectionStatus::Failed("worker returned no detection result".to_owned());
            self.set_status("Loop detection failed: worker returned no detection result");
            return;
        };
        let pairs = retain_detected_prefix(pairs);
        let pair_count = pairs.len();
        let auto_select = pair_count > 0
            && should_auto_select_detected_pair(result.stamp, self.loop_endpoint_edit_generation);
        let mut next_list = detected_pair_list(
            result.sample_rate,
            result.channels,
            result.frame_count,
            pairs,
        );
        if self
            .loaded_content
            .as_ref()
            .and_then(|content| content.decoded_wrapper.as_ref())
            .is_none()
        {
            self.loop_detection_status = LoopDetectionStatus::Failed(
                "decoded audio wrapper metadata is unavailable".to_owned(),
            );
            self.set_status("Loop detection failed: wrapper metadata is unavailable");
            return;
        }
        let previous_loop_state = self.loop_state_tuple();
        if auto_select {
            next_list.selected_index = Some(0);
            let first_pair = next_list.pairs[0].pair;
            let previous_endpoints = (self.loop_start_tick, self.loop_end_tick);
            self.loop_start_tick = first_pair.start_frame();
            self.loop_end_tick = first_pair.end_frame();
            if let Err(error) = self
                .playback
                .set_loop_settings(self.current_loop_settings())
            {
                self.loop_start_tick = previous_endpoints.0;
                self.loop_end_tick = previous_endpoints.1;
                self.loop_detection_status = LoopDetectionStatus::Failed(error.to_string());
                self.set_status(format!("Failed to apply first detected loop pair: {error}"));
                return;
            }
        }
        let mut persisted_list_changed = false;
        if let Some(content) = self.loaded_content.as_mut() {
            let Some(wrapper) = content.decoded_wrapper.as_mut() else {
                unreachable!("decoded wrapper was checked before updating detection results");
            };
            persisted_list_changed =
                wrapper.loop_pairs.as_ref() != Some(&next_list) || !content.loop_pairs_usable;
            wrapper.loop_pairs = Some(next_list);
            content.loop_pairs_usable = true;
        }
        let loop_changed = auto_select && self.loop_state_tuple() != previous_loop_state;
        if persisted_list_changed || loop_changed {
            self.mark_dirty();
        }
        let completion = result.completion;
        self.loop_detection_status = LoopDetectionStatus::Complete {
            pair_count,
            completion,
        };
        self.set_status(format!("Loop detection complete: {pair_count} pair(s)"));
    }

    pub(super) fn begin_content_generation(&mut self) -> u64 {
        self.cancel_pending_loop_detection();
        self.chiptune_subsong_setting_edits.clear();
        self.chiptune_project_file = None;
        self.content_generation = self.content_generation.wrapping_add(1);
        self.loop_endpoint_edit_generation = self.loop_endpoint_edit_generation.wrapping_add(1);
        self.loop_detection_status = LoopDetectionStatus::Unavailable;
        self.content_generation
    }

    pub(super) fn note_loop_endpoint_edit(&mut self) -> bool {
        self.loop_endpoint_edit_generation = self.loop_endpoint_edit_generation.wrapping_add(1);
        let mut selection_cleared = false;
        if let Some(list) = self
            .loaded_content
            .as_mut()
            .and_then(|content| content.decoded_wrapper.as_mut())
            .and_then(|wrapper| wrapper.loop_pairs.as_mut())
        {
            selection_cleared = list.selected_index.take().is_some();
        }
        if selection_cleared {
            self.mark_dirty();
        }
        selection_cleared
    }

    pub(super) fn validate_loaded_loop_pairs(
        &mut self,
        sample_rate: u32,
        channels: usize,
        frame_count: u64,
    ) {
        let Some(list) = self
            .loaded_content
            .as_ref()
            .and_then(|content| content.decoded_wrapper.as_ref())
            .and_then(|wrapper| wrapper.loop_pairs.as_ref())
            .cloned()
        else {
            self.loop_detection_status = LoopDetectionStatus::Idle;
            return;
        };
        let source_matches = list.source_sample_rate == u64::from(sample_rate)
            && list.source_channels == channels as u64
            && list.source_frame_count == frame_count;
        let loop_matches = list.selected_index.is_none_or(|index| {
            usize::try_from(index)
                .ok()
                .and_then(|index| list.pairs.get(index))
                .is_some_and(|record| {
                    active_loop_matches_pair(
                        Some(MediaLoop {
                            enabled: self.loop_enabled,
                            mode: match self.loop_mode {
                                LoopMode::None => MediaLoopMode::None,
                                LoopMode::Infinite => MediaLoopMode::Infinite,
                                LoopMode::Counted => MediaLoopMode::Counted,
                            },
                            unit: LoopUnit::SampleFrames {
                                start: self.loop_start_tick,
                                end: self.loop_end_tick,
                            },
                            loop_count: self.loop_count as u64,
                        }),
                        record.pair,
                    )
                })
        });
        if !source_matches {
            if let Some(content) = self.loaded_content.as_mut() {
                content.loop_pairs_usable = false;
            }
            let reason = format!(
                "saved list is {} Hz/{} ch/{} frames; decoded source is {} Hz/{} ch/{} frames",
                list.source_sample_rate,
                list.source_channels,
                list.source_frame_count,
                sample_rate,
                channels,
                frame_count
            );
            self.loop_detection_status = LoopDetectionStatus::Unsupported(reason.clone());
            self.set_status(
                match self
                    .loaded_content
                    .as_ref()
                    .and_then(|content| content.loop_pair_warning.as_deref())
                {
                    Some(warning) => {
                        format!("Saved loop pairs disabled: {reason}. Wrapper warning: {warning}")
                    }
                    None => format!("Saved loop pairs disabled: {reason}"),
                },
            );
            return;
        }
        if let Some(content) = self.loaded_content.as_mut() {
            content.loop_pairs_usable = true;
        }
        if !loop_matches {
            if let Some(saved_list) = self
                .loaded_content
                .as_mut()
                .and_then(|content| content.decoded_wrapper.as_mut())
                .and_then(|wrapper| wrapper.loop_pairs.as_mut())
            {
                saved_list.selected_index = None;
            }
            self.mark_dirty();
            self.loop_detection_status = LoopDetectionStatus::Complete {
                pair_count: list.pairs.len(),
                completion: None,
            };
            let warning = self
                .loaded_content
                .as_ref()
                .and_then(|content| content.loop_pair_warning.as_deref())
                .map(|warning| format!(". Wrapper warning: {warning}"))
                .unwrap_or_default();
            self.set_status(format!(
                "Saved loop-pair selection cleared: it no longer matches the active loop{warning}"
            ));
        } else {
            self.loop_detection_status = LoopDetectionStatus::Complete {
                pair_count: list.pairs.len(),
                completion: None,
            };
            let warning = self
                .loaded_content
                .as_ref()
                .and_then(|content| content.loop_pair_warning.as_deref())
                .map(|warning| format!(". Wrapper warning: {warning}"))
                .unwrap_or_default();
            self.set_status(format!(
                "Loaded {} saved loop pair(s){warning}",
                list.pairs.len()
            ));
        }
    }

    fn cancel_pending_loop_detection(&mut self) {
        self.loop_job_generation = self.loop_job_generation.wrapping_add(1);
        if let Some(pending) = self.pending_loop_detection.take() {
            pending.cancellation.cancel();
        }
    }

    pub(super) fn schedule_saved_loop_list_validation(&mut self) {
        let Some(content) = self.loaded_content.as_ref() else {
            return;
        };
        let Some(wrapper) = content.decoded_wrapper.as_ref() else {
            return;
        };
        let Some(source) = analysis_source(content, wrapper) else {
            self.loop_detection_status = LoopDetectionStatus::Unsupported(
                "saved loop-pair source bytes are unavailable".to_owned(),
            );
            self.set_status("Saved loop pairs disabled: source bytes are unavailable");
            return;
        };
        let format_id = content.format_id.clone();
        if let Err(error) = self.schedule_loop_job(source, format_id, false) {
            self.loop_detection_status = LoopDetectionStatus::Failed(error.clone());
            self.set_status(format!(
                "Saved loop-pair validation failed to start: {error}"
            ));
            return;
        }
        self.loop_detection_status = LoopDetectionStatus::ValidatingSavedList;
        let warning = self
            .loaded_content
            .as_ref()
            .and_then(|content| content.loop_pair_warning.as_deref())
            .map(|warning| format!(". Wrapper warning: {warning}"))
            .unwrap_or_default();
        self.set_status(format!(
            "Verifying saved loop-pair frame coordinates{warning}"
        ));
    }

    fn schedule_loop_job(
        &mut self,
        source: DecodedAudioStreamSource,
        format_id: String,
        detect: bool,
    ) -> std::result::Result<(), String> {
        self.cancel_pending_loop_detection();
        self.loop_job_generation = self.loop_job_generation.wrapping_add(1);
        let content_generation = self
            .loaded_content
            .as_ref()
            .map(|content| content.generation)
            .ok_or_else(|| "decoded audio is no longer loaded".to_owned())?;
        let stamp = self.loop_detection_stamp(content_generation);
        let cancellation = CancellationToken::default();
        let worker_cancellation = cancellation.clone();
        let (sender, receiver) = mpsc::channel();
        let waker = self.ui_waker.clone();
        thread::Builder::new()
            .name(if detect {
                "flutz-loop-detect".to_owned()
            } else {
                "flutz-loop-validate".to_owned()
            })
            .spawn(move || {
                let _memory_domain = crate::memory_runtime::bind_worker_thread(
                    crate::memory_runtime::MemoryDomain::FileLoad,
                );
                let result =
                    run_loop_detection_job(stamp, source, format_id, worker_cancellation, detect);
                let _ = sender.send(result);
                if let Some(waker) = waker {
                    waker();
                }
            })
            .map_err(|error| error.to_string())?;
        self.pending_loop_detection = Some(PendingLoopDetection {
            stamp,
            cancellation,
            receiver,
        });
        Ok(())
    }

    fn loop_detection_stamp(&self, content_generation: u64) -> LoopDetectionStamp {
        LoopDetectionStamp {
            content_generation,
            job_generation: self.loop_job_generation,
            endpoint_edit_generation: self.loop_endpoint_edit_generation,
        }
    }

    fn is_current_loop_detection_stamp(&self, stamp: LoopDetectionStamp) -> bool {
        self.loaded_content.as_ref().is_some_and(|content| {
            loop_detection_stamp_is_current(stamp, content.generation, self.loop_job_generation)
        })
    }
}

fn loop_detection_stamp_is_current(
    stamp: LoopDetectionStamp,
    loaded_content_generation: u64,
    current_job_generation: u64,
) -> bool {
    stamp.content_generation == loaded_content_generation
        && stamp.job_generation == current_job_generation
}

fn loop_pair_navigation_index(
    selected_index: Option<usize>,
    pair_count: usize,
    next: bool,
) -> Option<usize> {
    if pair_count == 0 {
        return None;
    }
    let selected_index = selected_index.filter(|index| *index < pair_count);
    Some(match (selected_index, next) {
        (Some(index), true) => (index + 1) % pair_count,
        (Some(index), false) => (index + pair_count - 1) % pair_count,
        (None, true) => 0,
        (None, false) => pair_count - 1,
    })
}

fn should_auto_select_detected_pair(
    stamp: LoopDetectionStamp,
    current_endpoint_edit_generation: u64,
) -> bool {
    stamp.endpoint_edit_generation == current_endpoint_edit_generation
}

fn retain_detected_prefix(pairs: Vec<LoopPairRecord>) -> Vec<LoopPairRecord> {
    let retained_count = retained_pair_prefix(&pairs).len();
    pairs.into_iter().take(retained_count).collect()
}

fn detected_pair_list(
    sample_rate: u32,
    channels: usize,
    frame_count: u64,
    pairs: Vec<LoopPairRecord>,
) -> LoopPairList {
    LoopPairList {
        source_sample_rate: u64::from(sample_rate),
        source_channels: channels as u64,
        source_frame_count: frame_count,
        selected_index: None,
        header_extensions: Vec::new(),
        pair_record_length: 16,
        pairs: retain_detected_prefix(pairs),
    }
}

fn analysis_source(
    content: &LoadedContentState,
    wrapper: &FlutzAudioWrapper,
) -> Option<DecodedAudioStreamSource> {
    if let Some(bytes) = &content.decoded_source_bytes {
        let hint_extension = Path::new(&wrapper.source.original_filename)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_owned);
        Some(DecodedAudioStreamSource::Bytes {
            bytes: Arc::clone(bytes),
            hint_extension,
        })
    } else {
        content
            .decoded_source_path
            .clone()
            .map(DecodedAudioStreamSource::Path)
    }
}

fn run_loop_detection_job(
    stamp: LoopDetectionStamp,
    source: DecodedAudioStreamSource,
    format_id: String,
    cancellation: CancellationToken,
    detect: bool,
) -> LoopDetectionJobResult {
    let mut result = LoopDetectionJobResult {
        stamp,
        sample_rate: 0,
        channels: 0,
        frame_count: 0,
        pairs: None,
        completion: None,
        detect,
        error: None,
    };
    let decoded = decode_analysis_source(source, &format_id, &cancellation, detect);
    let (sample_rate, channels, frame_count, samples) = match decoded {
        Ok(decoded) => decoded,
        Err(error) => {
            result.error = Some(error);
            return result;
        }
    };
    result.sample_rate = sample_rate;
    result.channels = channels;
    result.frame_count = frame_count;
    if !detect {
        return result;
    }
    let pcm = match PcmView::new_with_cancellation(&samples, sample_rate, channels, &cancellation) {
        Ok(pcm) => pcm,
        Err(error) => {
            result.error = Some(error.to_string());
            return result;
        }
    };
    let report = match detect_loops(pcm, &DetectionOptions::default(), &cancellation) {
        Ok(report) => report,
        Err(error) => {
            result.error = Some(error.to_string());
            return result;
        }
    };
    let retained: Vec<LoopPair> = retained_pair_prefix(&report.candidates)
        .iter()
        .map(|candidate| candidate.pair())
        .collect();
    // Ranking runs only on a fresh detection; saved lists keep their order.
    let ranked =
        match rank_retained_pairs(pcm, &retained, &RankingOptions::default(), &cancellation) {
            Ok(ranked) => ranked,
            Err(error) => {
                result.error = Some(error.to_string());
                return result;
            }
        };
    result.pairs = Some(
        ranked
            .pairs
            .iter()
            .map(|ranked| LoopPairRecord {
                pair: ranked.pair,
                extensions: Vec::new(),
            })
            .collect(),
    );
    result.completion = Some(report.completion);
    result
}

fn decode_analysis_source(
    source: DecodedAudioStreamSource,
    format_id: &str,
    cancellation: &CancellationToken,
    retain_pcm: bool,
) -> std::result::Result<(u32, usize, u64, Vec<f32>), String> {
    decode_analysis_source_with_limit(
        source,
        format_id,
        cancellation,
        retain_pcm,
        LOOP_ANALYSIS_PCM_LIMIT_BYTES,
    )
}

fn decode_analysis_source_with_limit(
    source: DecodedAudioStreamSource,
    format_id: &str,
    cancellation: &CancellationToken,
    retain_pcm: bool,
    pcm_limit_bytes: usize,
) -> std::result::Result<(u32, usize, u64, Vec<f32>), String> {
    cancellation
        .check_cancelled()
        .map_err(|error| error.to_string())?;
    let mut session = DecodedAudioStreamSession::open(source, format_id, Default::default())
        .map_err(|error| format!("cannot open independent decoded stream: {error}"))?;
    let stream_metadata = session.metadata().clone();
    let channels = stream_metadata.channels;
    let sample_rate = stream_metadata.sample_rate;
    if channels == 0 || sample_rate == 0 {
        return Err("independent decoder reported invalid audio metadata".to_owned());
    }
    let max_samples = pcm_limit_bytes / size_of::<f32>();
    if channels > max_samples {
        return Err("one decoded PCM frame exceeds the analysis memory limit".to_owned());
    }
    if retain_pcm {
        if let Some(expected_frames) = stream_metadata.frame_length {
            let expected_samples = usize::try_from(expected_frames)
                .ok()
                .and_then(|frames| frames.checked_mul(channels))
                .ok_or_else(|| "decoded stream size cannot fit in memory".to_owned())?;
            if expected_samples > max_samples {
                return Err(format!(
                    "decoded PCM would exceed the {} MiB analysis limit",
                    pcm_limit_bytes / (1024 * 1024)
                ));
            }
        }
    }
    let chunk_frames = LOOP_ANALYSIS_CHUNK_FRAMES
        .min(max_samples / channels)
        .max(1);
    let mut chunk = Vec::new();
    let mut samples = Vec::new();
    let mut frame_count = 0u64;
    loop {
        cancellation
            .check_cancelled()
            .map_err(|error| error.to_string())?;
        let window = session
            .decode_next_frames(chunk_frames, &mut chunk)
            .map_err(|error| format!("independent audio decode failed: {error}"))?;
        if window.start_frame != frame_count
            || window.frames_decoded.checked_mul(channels) != Some(window.samples_decoded)
            || chunk.len() != window.samples_decoded
        {
            return Err(
                "independent decoder returned inconsistent source-frame coordinates".into(),
            );
        }
        if retain_pcm {
            let new_len = samples
                .len()
                .checked_add(chunk.len())
                .ok_or_else(|| "decoded PCM size overflowed".to_owned())?;
            if new_len > max_samples {
                return Err(format!(
                    "decoded PCM exceeded the {} MiB analysis limit; no partial detection was used",
                    pcm_limit_bytes / (1024 * 1024)
                ));
            }
            if new_len > samples.capacity() {
                let grown_capacity = samples
                    .capacity()
                    .saturating_mul(2)
                    .max(new_len)
                    .min(max_samples);
                samples
                    .try_reserve_exact(grown_capacity.saturating_sub(samples.len()))
                    .map_err(|error| format!("cannot reserve decoded PCM: {error}"))?;
            }
            samples.extend_from_slice(&chunk);
        }
        frame_count = frame_count
            .checked_add(window.frames_decoded as u64)
            .ok_or_else(|| "decoded source-frame count overflowed".to_owned())?;
        if window.end_of_stream {
            break;
        }
        if window.frames_decoded == 0 {
            return Err("independent decoder made no progress before end of stream".to_owned());
        }
    }
    if retain_pcm && (samples.len() / channels) as u64 != frame_count {
        return Err("retained PCM length does not match decoded source frames".to_owned());
    }
    Ok((sample_rate, channels, frame_count, samples))
}

fn active_loop_matches_pair(region: Option<MediaLoop>, pair: flutz_autoloop::LoopPair) -> bool {
    region.is_some_and(|region| {
        region.unit
            == LoopUnit::SampleFrames {
                start: pair.start_frame(),
                end: pair.end_frame(),
            }
    })
}

pub(super) fn wrapper_warning_status(warnings: &[WrapperWarning]) -> Option<String> {
    (!warnings.is_empty()).then(|| {
        warnings
            .iter()
            .map(|warning| format!("{warning:?}"))
            .collect::<Vec<_>>()
            .join("; ")
    })
}
