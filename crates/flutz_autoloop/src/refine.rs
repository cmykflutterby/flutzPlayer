use crate::{
    coarse::CoarseSeed, CancellationToken, DetectionError, LoopCandidate, LoopPair, PcmView,
};

const ACTIVITY_RMS_FLOOR: f64 = 1.0e-5;
const MAX_NORMALIZED_MISMATCH: f64 = 1.0;
const MAX_JOIN_DISCONTINUITY_RATIO: f64 = 4.0;
const REFINEMENT_SEARCH_TAPS: u64 = 128;
const CANCELLATION_COMPARISONS: usize = 1024;
const MAX_RESULT_STORAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub(crate) enum RefinementOutcome {
    Qualified(LoopCandidate),
    Rejected,
    WorkBudgetReached,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RefinementConfig {
    pub(crate) minimum_loop_frames: u64,
    pub(crate) grid_step_frames: u64,
    pub(crate) context_frames: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RefinementBudget {
    pub(crate) remaining: u64,
    pub(crate) comparisons: u64,
}

#[derive(Debug, Clone, Copy)]
struct ContextScore {
    end_frame: u64,
    normalized_mismatch: f64,
    reference_rms: f64,
    active: bool,
    comparisons: u64,
}

#[derive(Debug, Clone, Copy)]
struct ContextScoring {
    context_frames: u64,
    score_frames: u64,
    backward_context: bool,
}

pub(crate) fn context_frames(
    sample_rate: u32,
    requested_seconds: f64,
    shortest_window_frames: u64,
) -> Result<u64, DetectionError> {
    let frames = (requested_seconds * f64::from(sample_rate)).ceil();
    if !frames.is_finite() || frames >= u64::MAX as f64 {
        return Err(DetectionError::FrameCountOverflow);
    }
    let frames = (frames as u64).max(1);
    Ok(frames.min(shortest_window_frames))
}

pub(crate) fn refine_seed(
    pcm: PcmView<'_>,
    seed: CoarseSeed,
    config: RefinementConfig,
    cancellation: &CancellationToken,
    budget: &mut RefinementBudget,
) -> Result<RefinementOutcome, DetectionError> {
    debug_assert!(config.context_frames <= seed.comparison_frames);
    cancellation.check_cancelled()?;

    let start = seed.pair.start_frame();
    let initial_end = seed.pair.end_frame();
    if !is_valid_end(
        pcm.frame_count(),
        start,
        initial_end,
        config.minimum_loop_frames,
        config.context_frames,
        seed.backward_context,
    ) {
        return Ok(RefinementOutcome::Rejected);
    }
    let search_frames = config.context_frames.min(REFINEMENT_SEARCH_TAPS);
    let mut best = match score_context(
        pcm,
        start,
        initial_end,
        ContextScoring {
            context_frames: config.context_frames,
            score_frames: search_frames,
            backward_context: seed.backward_context,
        },
        cancellation,
        budget.remaining,
    )? {
        Some(score) => {
            charge_comparisons(budget, score.comparisons)?;
            score
        }
        None => return Ok(RefinementOutcome::WorkBudgetReached),
    };

    let mut distance = config.grid_step_frames / 2;
    while distance > 0 {
        cancellation.check_cancelled()?;
        let center = best.end_frame;
        let lower = center.checked_sub(distance);
        let upper = center.checked_add(distance);
        for candidate_end in [lower, upper].into_iter().flatten() {
            if candidate_end == best.end_frame
                || !is_valid_end(
                    pcm.frame_count(),
                    start,
                    candidate_end,
                    config.minimum_loop_frames,
                    config.context_frames,
                    seed.backward_context,
                )
            {
                continue;
            }
            let Some(score) = score_context(
                pcm,
                start,
                candidate_end,
                ContextScoring {
                    context_frames: config.context_frames,
                    score_frames: search_frames,
                    backward_context: seed.backward_context,
                },
                cancellation,
                budget.remaining,
            )?
            else {
                return Ok(RefinementOutcome::WorkBudgetReached);
            };
            charge_comparisons(budget, score.comparisons)?;
            if compare_context_scores(score, best).is_lt() {
                best = score;
            }
        }
        distance /= 2;
    }

    best = match score_context(
        pcm,
        start,
        best.end_frame,
        ContextScoring {
            context_frames: config.context_frames,
            score_frames: config.context_frames,
            backward_context: seed.backward_context,
        },
        cancellation,
        budget.remaining,
    )? {
        Some(score) => {
            charge_comparisons(budget, score.comparisons)?;
            score
        }
        None => return Ok(RefinementOutcome::WorkBudgetReached),
    };

    if !best.active || best.normalized_mismatch > MAX_NORMALIZED_MISMATCH {
        return Ok(RefinementOutcome::Rejected);
    }
    if budget.remaining < pcm.channels() as u64 {
        return Ok(RefinementOutcome::WorkBudgetReached);
    }
    let join_discontinuity_ratio =
        join_discontinuity_ratio(pcm, start, best.end_frame, best.reference_rms, cancellation)?;
    budget.remaining -= pcm.channels() as u64;
    budget.comparisons = budget
        .comparisons
        .checked_add(pcm.channels() as u64)
        .ok_or(DetectionError::FrameCountOverflow)?;
    if join_discontinuity_ratio > MAX_JOIN_DISCONTINUITY_RATIO {
        return Ok(RefinementOutcome::Rejected);
    }

    let pair = LoopPair::try_new(start, best.end_frame, pcm.frame_count())?;
    let candidate = LoopCandidate::try_new(pair, best.normalized_mismatch)?;
    Ok(RefinementOutcome::Qualified(candidate))
}

pub(crate) fn candidate_storage_limit(configured_limit: Option<usize>) -> usize {
    let memory_limit = MAX_RESULT_STORAGE_BYTES / std::mem::size_of::<LoopCandidate>();
    configured_limit.map_or(memory_limit, |limit| limit.min(memory_limit))
}

fn score_context(
    pcm: PcmView<'_>,
    start: u64,
    end: u64,
    scoring: ContextScoring,
    cancellation: &CancellationToken,
    remaining_budget: u64,
) -> Result<Option<ContextScore>, DetectionError> {
    let ContextScoring {
        context_frames,
        score_frames,
        backward_context,
    } = scoring;
    let Some(comparison_count) = score_frames.checked_mul(pcm.channels() as u64) else {
        return Err(DetectionError::FrameCountOverflow);
    };
    if comparison_count > remaining_budget {
        return Ok(None);
    }
    if !is_valid_end(
        pcm.frame_count(),
        start,
        end,
        1,
        context_frames,
        backward_context,
    ) {
        return Ok(None);
    }

    let first_context = if backward_context {
        start - context_frames
    } else {
        start
    };
    let second_context = if backward_context {
        end - context_frames
    } else {
        end
    };
    let first_base = sample_offset(first_context, pcm.channels())?;
    let second_base = sample_offset(second_context, pcm.channels())?;
    let score_frames =
        usize::try_from(score_frames).map_err(|_| DetectionError::FrameCountOverflow)?;
    let score_frames_u64 =
        u64::try_from(score_frames).map_err(|_| DetectionError::FrameCountOverflow)?;
    let mut mismatch_energy = 0.0;
    let mut signal_energy = 0.0;
    let mut active = false;
    let mut comparisons_since_cancel = 0;
    let samples = pcm.samples();

    for channel in 0..pcm.channels() {
        let mut first_mean = 0.0;
        let mut second_mean = 0.0;
        let mut first_variance = 0.0;
        let mut second_variance = 0.0;
        for tap_index in 0..score_frames {
            if comparisons_since_cancel >= CANCELLATION_COMPARISONS {
                cancellation.check_cancelled()?;
                comparisons_since_cancel = 0;
            }
            let frame_offset = if score_frames == 1 {
                0
            } else {
                usize::try_from(
                    (tap_index as u128 * u128::from(context_frames - 1))
                        / (score_frames - 1) as u128,
                )
                .map_err(|_| DetectionError::FrameCountOverflow)?
            };
            let scalar_offset = frame_offset
                .checked_mul(pcm.channels())
                .ok_or(DetectionError::FrameCountOverflow)?;
            let first_index = first_base
                .checked_add(scalar_offset)
                .and_then(|index| index.checked_add(channel))
                .ok_or(DetectionError::FrameCountOverflow)?;
            let second_index = second_base
                .checked_add(scalar_offset)
                .and_then(|index| index.checked_add(channel))
                .ok_or(DetectionError::FrameCountOverflow)?;
            let first = f64::from(
                *samples
                    .get(first_index)
                    .ok_or(DetectionError::FrameCountOverflow)?,
            );
            let second = f64::from(
                *samples
                    .get(second_index)
                    .ok_or(DetectionError::FrameCountOverflow)?,
            );
            let difference = first - second;
            mismatch_energy += difference * difference;
            signal_energy += 0.5 * (first * first + second * second);

            let count = (tap_index + 1) as f64;
            let first_delta = first - first_mean;
            first_mean += first_delta / count;
            first_variance += first_delta * (first - first_mean);
            let second_delta = second - second_mean;
            second_mean += second_delta / count;
            second_variance += second_delta * (second - second_mean);
            comparisons_since_cancel += 1;
        }
        let floor_energy = ACTIVITY_RMS_FLOOR * ACTIVITY_RMS_FLOOR;
        active |= first_variance / score_frames_u64 as f64 > floor_energy
            || second_variance / score_frames_u64 as f64 > floor_energy;
    }

    let floor_energy = ACTIVITY_RMS_FLOOR * ACTIVITY_RMS_FLOOR * comparison_count as f64;
    let normalized_mismatch = mismatch_energy / signal_energy.max(floor_energy);
    Ok(Some(ContextScore {
        end_frame: end,
        normalized_mismatch,
        reference_rms: (signal_energy / comparison_count as f64).sqrt(),
        active,
        comparisons: comparison_count,
    }))
}

fn is_valid_end(
    frame_count: u64,
    start: u64,
    end: u64,
    minimum_loop_frames: u64,
    context_frames: u64,
    backward_context: bool,
) -> bool {
    if end <= start || end - start < minimum_loop_frames {
        return false;
    }
    if backward_context {
        start >= context_frames && end >= context_frames && end <= frame_count
    } else {
        start
            .checked_add(context_frames)
            .is_some_and(|last| last <= frame_count)
            && end
                .checked_add(context_frames)
                .is_some_and(|last| last <= frame_count)
    }
}

fn compare_context_scores(left: ContextScore, right: ContextScore) -> std::cmp::Ordering {
    right
        .active
        .cmp(&left.active)
        .then_with(|| {
            left.normalized_mismatch
                .total_cmp(&right.normalized_mismatch)
        })
        .then_with(|| left.end_frame.cmp(&right.end_frame))
}

fn join_discontinuity_ratio(
    pcm: PcmView<'_>,
    start: u64,
    end: u64,
    reference_rms: f64,
    cancellation: &CancellationToken,
) -> Result<f64, DetectionError> {
    let before_end = pcm
        .frame_samples(end - 1)
        .ok_or(DetectionError::FrameCountOverflow)?;
    let after_start = pcm
        .frame_samples(start)
        .ok_or(DetectionError::FrameCountOverflow)?;
    let mut discontinuity_energy = 0.0;
    for (channel, (&before, &after)) in before_end.iter().zip(after_start).enumerate() {
        if channel.is_multiple_of(CANCELLATION_COMPARISONS) {
            cancellation.check_cancelled()?;
        }
        let before = f64::from(before);
        let after = f64::from(after);
        let difference = before - after;
        discontinuity_energy += difference * difference;
    }
    let join_rms = (discontinuity_energy / pcm.channels() as f64).sqrt();
    Ok(join_rms / reference_rms.max(ACTIVITY_RMS_FLOOR))
}

fn charge_comparisons(
    budget: &mut RefinementBudget,
    comparisons: u64,
) -> Result<(), DetectionError> {
    budget.remaining = budget
        .remaining
        .checked_sub(comparisons)
        .ok_or(DetectionError::FrameCountOverflow)?;
    budget.comparisons = budget
        .comparisons
        .checked_add(comparisons)
        .ok_or(DetectionError::FrameCountOverflow)?;
    Ok(())
}

fn sample_offset(frame: u64, channels: usize) -> Result<usize, DetectionError> {
    usize::try_from(frame)
        .ok()
        .and_then(|frame| frame.checked_mul(channels))
        .ok_or(DetectionError::FrameCountOverflow)
}
