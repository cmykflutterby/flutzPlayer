use std::cmp::Ordering;

use crate::{
    CancellationToken, DetectionCompletion, DetectionError, DetectionOptions, EmptyReason,
    LoopPair, PcmView,
};

const STARTS_PER_TILE: u64 = 32;
const ACTIVITY_RMS_FLOOR: f64 = 1.0e-5;
const CANCELLATION_COMPARISONS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CoarseSeed {
    pub(crate) pair: LoopPair,
    pub(crate) comparison_frames: u64,
    pub(crate) mean_absolute_difference: f64,
    pub(crate) backward_context: bool,
}

#[derive(Debug)]
pub(crate) struct CoarseTile {
    pub(crate) index: u64,
    pub(crate) seeds: Vec<CoarseSeed>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CoarseCounters {
    pub(crate) tested_pair_windows: u64,
    pub(crate) active_pair_windows: u64,
    pub(crate) scalar_comparisons: u64,
}

#[derive(Debug)]
pub(crate) struct ComparisonWindow {
    pub(crate) frames: u64,
    pub(crate) last_forward_endpoint: u64,
    pub(crate) scalar_comparisons_per_pair: u128,
    tap_offsets: Vec<usize>,
}

#[derive(Debug)]
pub(crate) struct CoarsePlan {
    pub(crate) minimum_loop_frames: u64,
    pub(crate) grid_step_frames: u64,
    pub(crate) coarse_budget: u64,
    pub(crate) refinement_budget: u64,
    pub(crate) estimated_scalar_comparisons: u128,
    pub(crate) full_grid_fits: bool,
    pub(crate) windows: Vec<ComparisonWindow>,
}

pub(crate) enum CoarseStart<'pcm, 'cancel> {
    Ready(CoarseSearch<'pcm, 'cancel>),
    TooShort,
}

pub(crate) struct CoarseSearch<'pcm, 'cancel> {
    pcm: PcmView<'pcm>,
    cancellation: &'cancel CancellationToken,
    pub(crate) plan: CoarsePlan,
    pub(crate) counters: CoarseCounters,
    seeds_per_window: usize,
    tile_count: u64,
    next_tile: u64,
    emitted_seeds: u64,
    observed_activity: bool,
    budget_reached: bool,
}

struct WindowScorer<'window, 'pcm, 'cancel> {
    pcm: PcmView<'pcm>,
    window: &'window ComparisonWindow,
    cancellation: &'cancel CancellationToken,
    budget: u64,
    counters: &'window mut CoarseCounters,
    observed_activity: &'window mut bool,
    shortlist: Vec<CoarseSeed>,
    shortlist_limit: usize,
}

impl<'pcm, 'cancel> CoarseSearch<'pcm, 'cancel> {
    pub(crate) fn prepare(
        pcm: PcmView<'pcm>,
        options: &DetectionOptions,
        cancellation: &'cancel CancellationToken,
    ) -> Result<CoarseStart<'pcm, 'cancel>, DetectionError> {
        cancellation.check_cancelled()?;
        options.validate()?;

        let Some(minimum_loop_frames) = duration_frames_within(
            options.minimum_loop_seconds,
            pcm.sample_rate(),
            pcm.frame_count(),
        ) else {
            return Ok(CoarseStart::TooShort);
        };

        let mut windows = Vec::with_capacity(options.comparison_windows_seconds.len());
        for &seconds in &options.comparison_windows_seconds {
            let Some(frames) =
                duration_frames_within(seconds, pcm.sample_rate(), pcm.frame_count())
            else {
                break;
            };
            let last_forward_endpoint = pcm.frame_count() - frames;
            if last_forward_endpoint < minimum_loop_frames {
                break;
            }
            if windows
                .last()
                .is_some_and(|window: &ComparisonWindow| window.frames == frames)
            {
                continue;
            }
            windows.push(make_window(
                frames,
                last_forward_endpoint,
                pcm.channels(),
                options.frame_taps_per_window,
            )?);
        }
        if windows.is_empty() {
            return Ok(CoarseStart::TooShort);
        }

        let coarse_budget = options.comparison_budget / 2;
        let refinement_budget = options.comparison_budget - coarse_budget;
        let base_step =
            u64::from(pcm.sample_rate()).div_ceil(u64::from(options.coarse_steps_per_second));
        let mut step = base_step;
        let mut estimate = estimated_work(&windows, step, minimum_loop_frames, pcm.frame_count());
        if estimate > u128::from(coarse_budget) {
            let mut low = base_step;
            let mut high = (pcm.frame_count() - minimum_loop_frames).max(base_step);
            if conservative_work_bound(&windows, high, minimum_loop_frames, pcm.frame_count())
                <= u128::from(coarse_budget)
            {
                while low < high {
                    cancellation.check_cancelled()?;
                    let middle = low + (high - low) / 2;
                    if conservative_work_bound(
                        &windows,
                        middle,
                        minimum_loop_frames,
                        pcm.frame_count(),
                    ) <= u128::from(coarse_budget)
                    {
                        high = middle;
                    } else {
                        low = middle + 1;
                    }
                }
                step = low;
            } else {
                step = high;
            }
            estimate = estimated_work(&windows, step, minimum_loop_frames, pcm.frame_count());
        }

        let last_start_index = (pcm.frame_count() - minimum_loop_frames) / step;
        let tile_count = last_start_index / STARTS_PER_TILE + 1;
        let plan = CoarsePlan {
            minimum_loop_frames,
            grid_step_frames: step,
            coarse_budget,
            refinement_budget,
            estimated_scalar_comparisons: estimate,
            full_grid_fits: estimate <= u128::from(coarse_budget),
            windows,
        };
        Ok(CoarseStart::Ready(Self {
            pcm,
            cancellation,
            plan,
            counters: CoarseCounters::default(),
            seeds_per_window: options.seeds_per_tile_window,
            tile_count,
            next_tile: 0,
            emitted_seeds: 0,
            observed_activity: false,
            budget_reached: false,
        }))
    }

    pub(crate) const fn total_tile_count(&self) -> u64 {
        self.tile_count
    }

    pub(crate) fn next_tile(&mut self) -> Result<Option<CoarseTile>, DetectionError> {
        if self.completion().is_some() {
            return Ok(None);
        }
        self.cancellation.check_cancelled()?;

        let tile_index = self.next_tile;
        self.next_tile += 1;
        let first_start_index = tile_index
            .checked_mul(STARTS_PER_TILE)
            .ok_or(DetectionError::FrameCountOverflow)?;
        let last_start_index = first_start_index.saturating_add(STARTS_PER_TILE - 1);
        let step = self.plan.grid_step_frames;
        let mut seeds: Vec<CoarseSeed> = Vec::with_capacity(
            self.plan
                .windows
                .len()
                .saturating_mul(self.seeds_per_window),
        );

        for window in &self.plan.windows {
            let max_start_index =
                (window.last_forward_endpoint - self.plan.minimum_loop_frames) / step;
            if first_start_index <= max_start_index {
                let mut scorer = WindowScorer {
                    pcm: self.pcm,
                    window,
                    cancellation: self.cancellation,
                    budget: self.plan.coarse_budget,
                    counters: &mut self.counters,
                    observed_activity: &mut self.observed_activity,
                    shortlist: Vec::with_capacity(self.seeds_per_window),
                    shortlist_limit: self.seeds_per_window,
                };
                let regular_end_count = window.last_forward_endpoint / step;
                let has_terminal_endpoint = !window.last_forward_endpoint.is_multiple_of(step);
                let mut reached_budget = false;

                'starts: for start_index in
                    first_start_index..=last_start_index.min(max_start_index)
                {
                    let start = start_index
                        .checked_mul(step)
                        .ok_or(DetectionError::FrameCountOverflow)?;
                    let earliest_end = start
                        .checked_add(self.plan.minimum_loop_frames)
                        .ok_or(DetectionError::FrameCountOverflow)?;
                    let first_end_index = earliest_end.div_ceil(step);
                    if first_end_index <= regular_end_count {
                        for end_index in first_end_index..=regular_end_count {
                            let end = end_index
                                .checked_mul(step)
                                .ok_or(DetectionError::FrameCountOverflow)?;
                            if !scorer.evaluate(start, end, false)? {
                                reached_budget = true;
                                break 'starts;
                            }
                        }
                    }
                    if has_terminal_endpoint
                        && earliest_end <= window.last_forward_endpoint
                        && !scorer.evaluate(start, window.last_forward_endpoint, false)?
                    {
                        reached_budget = true;
                        break 'starts;
                    }
                }

                for seed in scorer.shortlist {
                    if let Some(previous) =
                        seeds.iter_mut().find(|previous| previous.pair == seed.pair)
                    {
                        if compare_seeds(&seed, previous).is_lt() {
                            *previous = seed;
                        }
                    } else {
                        seeds.push(seed);
                    }
                }
                if reached_budget {
                    self.budget_reached = true;
                    break;
                }
            }

            let last_backward_start = self.pcm.frame_count() - self.plan.minimum_loop_frames;
            let last_backward_start_index = last_backward_start / step;
            let first_backward_start_index = window.frames.div_ceil(step);
            let backward_start_index = first_start_index.max(first_backward_start_index);
            let last_tile_backward_index = last_start_index.min(last_backward_start_index);
            let has_regular_backward_start = backward_start_index <= last_tile_backward_index;
            let has_terminal_backward_start = tile_index
                == last_backward_start_index / STARTS_PER_TILE
                && !last_backward_start.is_multiple_of(step)
                && last_backward_start >= window.frames;
            if has_regular_backward_start || has_terminal_backward_start {
                let mut scorer = WindowScorer {
                    pcm: self.pcm,
                    window,
                    cancellation: self.cancellation,
                    budget: self.plan.coarse_budget,
                    counters: &mut self.counters,
                    observed_activity: &mut self.observed_activity,
                    shortlist: Vec::with_capacity(self.seeds_per_window),
                    shortlist_limit: self.seeds_per_window,
                };
                if has_regular_backward_start {
                    for start_index in backward_start_index..=last_tile_backward_index {
                        let start = start_index
                            .checked_mul(step)
                            .ok_or(DetectionError::FrameCountOverflow)?;
                        if !scorer.evaluate(start, self.pcm.frame_count(), true)? {
                            self.budget_reached = true;
                            break;
                        }
                    }
                }
                if !self.budget_reached
                    && has_terminal_backward_start
                    && !scorer.evaluate(last_backward_start, self.pcm.frame_count(), true)?
                {
                    self.budget_reached = true;
                }
                for seed in scorer.shortlist {
                    if let Some(previous) =
                        seeds.iter_mut().find(|previous| previous.pair == seed.pair)
                    {
                        if compare_seeds(&seed, previous).is_lt() {
                            *previous = seed;
                        }
                    } else {
                        seeds.push(seed);
                    }
                }
            }
            if self.budget_reached {
                break;
            }
        }

        seeds.sort_unstable_by(compare_seeds);
        self.emitted_seeds +=
            u64::try_from(seeds.len()).map_err(|_| DetectionError::FrameCountOverflow)?;
        Ok(Some(CoarseTile {
            index: tile_index,
            seeds,
        }))
    }

    pub(crate) fn completion(&self) -> Option<DetectionCompletion> {
        if self.budget_reached {
            Some(DetectionCompletion::WorkBudgetReached)
        } else if self.next_tile == self.tile_count {
            Some(DetectionCompletion::Exhausted)
        } else {
            None
        }
    }

    pub(crate) fn empty_reason(&self) -> Option<EmptyReason> {
        let completion = self.completion()?;
        if self.emitted_seeds != 0 {
            None
        } else if completion == DetectionCompletion::Exhausted && !self.observed_activity {
            Some(EmptyReason::NoActivity)
        } else {
            Some(EmptyReason::NoQualifiedCandidates)
        }
    }
}

fn duration_frames_within(seconds: f64, sample_rate: u32, limit: u64) -> Option<u64> {
    let frames = (seconds * f64::from(sample_rate)).ceil();
    if !frames.is_finite() || frames >= u64::MAX as f64 {
        return None;
    }
    let frames = frames as u64;
    (frames > 0 && frames <= limit).then_some(frames)
}

fn make_window(
    frames: u64,
    last_forward_endpoint: u64,
    channels: usize,
    max_taps: usize,
) -> Result<ComparisonWindow, DetectionError> {
    let tap_count = usize::try_from(frames.min(max_taps as u64))
        .map_err(|_| DetectionError::FrameCountOverflow)?;
    let mut tap_offsets = Vec::with_capacity(tap_count);
    for tap in 0..tap_count {
        let frame_offset = if tap_count == 1 {
            0
        } else {
            u64::try_from((tap as u128 * u128::from(frames - 1)) / (tap_count - 1) as u128)
                .map_err(|_| DetectionError::FrameCountOverflow)?
        };
        tap_offsets.push(sample_offset(frame_offset, channels)?);
    }
    let activity_checks = if tap_count == 1 { 2 } else { 0 };
    Ok(ComparisonWindow {
        frames,
        last_forward_endpoint,
        scalar_comparisons_per_pair: (tap_count + activity_checks) as u128 * channels as u128,
        tap_offsets,
    })
}

fn estimated_work(windows: &[ComparisonWindow], step: u64, minimum: u64, frame_count: u64) -> u128 {
    windows.iter().fold(0_u128, |total, window| {
        let last_regular_index = u128::from(window.last_forward_endpoint / step);
        let separation = u128::from(minimum.div_ceil(step));
        let regular_starts = if last_regular_index >= separation {
            last_regular_index - separation + 1
        } else {
            0
        };
        let terminal_pairs = if window.last_forward_endpoint.is_multiple_of(step) {
            0
        } else {
            u128::from((window.last_forward_endpoint - minimum) / step) + 1
        };
        let first_backward_index = u128::from(window.frames.div_ceil(step));
        let last_backward_index = u128::from((frame_count - minimum) / step);
        let regular_backward = if last_backward_index >= first_backward_index {
            last_backward_index - first_backward_index + 1
        } else {
            0
        };
        let terminal_backward = u128::from(
            !(frame_count - minimum).is_multiple_of(step) && frame_count - minimum >= window.frames,
        );
        let pairs = triangular(regular_starts)
            .saturating_add(terminal_pairs)
            .saturating_add(regular_backward)
            .saturating_add(terminal_backward);
        total.saturating_add(pairs.saturating_mul(window.scalar_comparisons_per_pair))
    })
}

fn conservative_work_bound(
    windows: &[ComparisonWindow],
    step: u64,
    minimum: u64,
    frame_count: u64,
) -> u128 {
    // Ignoring minimum separation gives a monotonic upper bound for grid sizing.
    windows.iter().fold(0_u128, |total, window| {
        let intervals = u128::from(window.last_forward_endpoint / step)
            + u128::from(!window.last_forward_endpoint.is_multiple_of(step));
        let backward_starts = u128::from((frame_count - minimum) / step) + 1;
        total.saturating_add(
            triangular(intervals)
                .saturating_add(backward_starts)
                .saturating_add(1)
                .saturating_mul(window.scalar_comparisons_per_pair),
        )
    })
}

fn triangular(count: u128) -> u128 {
    if count.is_multiple_of(2) {
        (count / 2).saturating_mul(count + 1)
    } else {
        count.saturating_mul(count.div_ceil(2))
    }
}

fn sample_offset(frame: u64, channels: usize) -> Result<usize, DetectionError> {
    usize::try_from(frame)
        .ok()
        .and_then(|frame| frame.checked_mul(channels))
        .ok_or(DetectionError::FrameCountOverflow)
}

impl WindowScorer<'_, '_, '_> {
    fn evaluate(
        &mut self,
        start: u64,
        end: u64,
        backward_context: bool,
    ) -> Result<bool, DetectionError> {
        self.cancellation.check_cancelled()?;
        let remaining = self.budget - self.counters.scalar_comparisons;
        if self.window.scalar_comparisons_per_pair > u128::from(remaining) {
            return Ok(false);
        }

        let pcm = self.pcm;
        let window = self.window;
        if backward_context && (start < window.frames || end < window.frames || start >= end) {
            return Err(DetectionError::InvalidLoopPair {
                start_frame: start,
                end_frame: end,
                frame_count: pcm.frame_count(),
            });
        }
        let start_context = if backward_context {
            start - window.frames
        } else {
            start
        };
        let end_context = if backward_context {
            end - window.frames
        } else {
            end
        };
        let start_base = sample_offset(start_context, pcm.channels())?;
        let end_base = sample_offset(end_context, pcm.channels())?;
        // A single scoring tap needs neighboring context to detect DC activity.
        let neighbor_bases = if window.tap_offsets.len() == 1 {
            Some((
                sample_offset(
                    activity_neighbor(start_context, window.frames, pcm.frame_count()),
                    pcm.channels(),
                )?,
                sample_offset(
                    activity_neighbor(end_context, window.frames, pcm.frame_count()),
                    pcm.channels(),
                )?,
            ))
        } else {
            None
        };
        let mut difference_sum = 0.0;
        let mut active_start = false;
        let mut active_end = false;
        let mut since_cancellation = 0;
        let samples = pcm.samples();
        for channel in 0..pcm.channels() {
            if since_cancellation >= CANCELLATION_COMPARISONS {
                self.cancellation.check_cancelled()?;
                since_cancellation = 0;
            }
            let mut mean_start = 0.0;
            let mut mean_end = 0.0;
            let mut variance_start = 0.0;
            let mut variance_end = 0.0;
            let mut first_start = 0.0;
            let mut first_end = 0.0;
            // Welford variance keeps a constant per-channel DC offset inactive.
            for (tap_index, &offset) in window.tap_offsets.iter().enumerate() {
                let a = f64::from(samples[start_base + offset + channel]);
                let b = f64::from(samples[end_base + offset + channel]);
                difference_sum += (a - b).abs();
                if tap_index == 0 {
                    first_start = a;
                    first_end = b;
                }
                let count = (tap_index + 1) as f64;
                let delta_start = a - mean_start;
                let delta_end = b - mean_end;
                mean_start += delta_start / count;
                mean_end += delta_end / count;
                variance_start += delta_start * (a - mean_start);
                variance_end += delta_end * (b - mean_end);
            }
            if let Some((neighbor_start, neighbor_end)) = neighbor_bases {
                active_start |= (first_start - f64::from(samples[neighbor_start + channel])).abs()
                    > 2.0 * ACTIVITY_RMS_FLOOR;
                active_end |= (first_end - f64::from(samples[neighbor_end + channel])).abs()
                    > 2.0 * ACTIVITY_RMS_FLOOR;
                since_cancellation += 2;
            } else {
                let floor = ACTIVITY_RMS_FLOOR * ACTIVITY_RMS_FLOOR;
                active_start |= variance_start / window.tap_offsets.len() as f64 > floor;
                active_end |= variance_end / window.tap_offsets.len() as f64 > floor;
            }
            since_cancellation += window.tap_offsets.len();
        }

        self.counters.tested_pair_windows += 1;
        self.counters.scalar_comparisons += u64::try_from(window.scalar_comparisons_per_pair)
            .map_err(|_| DetectionError::FrameCountOverflow)?;
        *self.observed_activity |= active_start || active_end;
        if active_start && active_end {
            self.counters.active_pair_windows += 1;
            let denominator = window.tap_offsets.len() as f64 * pcm.channels() as f64;
            let seed = CoarseSeed {
                pair: LoopPair::try_new(start, end, pcm.frame_count())?,
                comparison_frames: window.frames,
                mean_absolute_difference: difference_sum / denominator,
                backward_context,
            };
            insert_seed(&mut self.shortlist, seed, self.shortlist_limit);
        }
        Ok(true)
    }
}

fn activity_neighbor(anchor: u64, window_frames: u64, frame_count: u64) -> u64 {
    if window_frames > 1 {
        anchor + window_frames - 1
    } else if anchor < frame_count - 1 {
        anchor + 1
    } else {
        anchor - 1
    }
}

fn insert_seed(shortlist: &mut Vec<CoarseSeed>, seed: CoarseSeed, limit: usize) {
    let position = shortlist
        .binary_search_by(|existing| compare_seeds(existing, &seed))
        .unwrap_or_else(|position| position);
    if position < limit {
        if shortlist.len() == limit {
            shortlist.pop();
        }
        shortlist.insert(position, seed);
    }
}

fn compare_seeds(left: &CoarseSeed, right: &CoarseSeed) -> Ordering {
    left.mean_absolute_difference
        .total_cmp(&right.mean_absolute_difference)
        .then_with(|| left.pair.start_frame().cmp(&right.pair.start_frame()))
        .then_with(|| left.pair.end_frame().cmp(&right.pair.end_frame()))
        .then_with(|| left.comparison_frames.cmp(&right.comparison_frames))
}
