use crate::{
    coarse::{CoarseSearch, CoarseStart},
    ranking::minimum_frames,
    refine::{
        candidate_storage_limit, context_frames, refine_seed, RefinementBudget, RefinementConfig,
        RefinementOutcome,
    },
    CancellationToken, DetectionCompletion, DetectionCounters, DetectionError, DetectionOptions,
    DetectionReport, EmptyReason, LoopCandidate, PcmView,
};

/// Detects and ranks loop candidates in borrowed, decoded source PCM.
pub fn detect_loops(
    pcm: PcmView<'_>,
    options: &DetectionOptions,
    cancellation: &CancellationToken,
) -> Result<DetectionReport, DetectionError> {
    let mut coarse = match CoarseSearch::prepare(pcm, options, cancellation)? {
        CoarseStart::TooShort => {
            return Ok(DetectionReport {
                candidates: Vec::new(),
                completion: DetectionCompletion::Exhausted,
                empty_reason: Some(EmptyReason::TooShort),
                counters: DetectionCounters::default(),
            });
        }
        CoarseStart::Ready(coarse) => coarse,
    };

    let context_frames = context_frames(
        pcm.sample_rate(),
        options.refinement_context_seconds,
        coarse.plan.windows[0].frames,
    )?;
    let pair_limit = options.pair_limit;
    let storage_limit = candidate_storage_limit(pair_limit);
    let retained_minimum_frames = options
        .minimum_retained_loop_seconds
        .map_or(0, |seconds| minimum_frames(seconds, pcm.sample_rate()));
    let mut excluded_short_pairs = 0_u64;
    let mut candidates: Vec<LoopCandidate> = Vec::new();
    let mut refinement_budget = RefinementBudget {
        remaining: coarse.plan.refinement_budget,
        comparisons: 0,
    };
    let total_tile_count = coarse.total_tile_count();
    let mut refinement_was_truncated = false;
    let mut completion = None;
    let mut expected_tile_index = 0_u64;
    let mut coarse_tiles = 0_u64;

    while let Some(tile) = coarse.next_tile()? {
        debug_assert_eq!(tile.index, expected_tile_index);
        expected_tile_index += 1;
        coarse_tiles += 1;
        let remaining_tile_count = total_tile_count - tile.index;
        let mut tile_refinement_budget = RefinementBudget {
            remaining: refinement_budget.remaining.div_ceil(remaining_tile_count),
            comparisons: 0,
        };
        let mut tile_budget_reached = false;
        for seed in tile.seeds {
            let outcome = refine_seed(
                pcm,
                seed,
                RefinementConfig {
                    minimum_loop_frames: coarse.plan.minimum_loop_frames,
                    grid_step_frames: coarse.plan.grid_step_frames,
                    context_frames,
                },
                cancellation,
                &mut tile_refinement_budget,
            )?;
            match outcome {
                RefinementOutcome::WorkBudgetReached => {
                    tile_budget_reached = true;
                    break;
                }
                RefinementOutcome::Rejected => {}
                RefinementOutcome::Qualified(candidate) => {
                    let pair = candidate.pair();
                    if pair.end_frame() - pair.start_frame() < retained_minimum_frames {
                        excluded_short_pairs += 1;
                        continue;
                    }
                    if let Some(existing_index) = candidates.iter().position(|existing| {
                        endpoints_are_near(
                            existing.pair(),
                            candidate.pair(),
                            endpoint_tolerance_frames(options.endpoint_tolerance_ms, pcm),
                        )
                    }) {
                        if compare_candidates(candidate, candidates[existing_index]).is_lt() {
                            candidates[existing_index] = candidate;
                        }
                    } else {
                        if candidates.len() == storage_limit {
                            completion = Some(DetectionCompletion::MemoryLimitReached);
                            break;
                        }
                        reserve_candidate_slot(&mut candidates, storage_limit)?;
                        candidates.push(candidate);
                        if pair_limit.is_some_and(|limit| candidates.len() == limit) {
                            completion = Some(DetectionCompletion::PairLimitReached);
                            break;
                        }
                    }
                }
            }
        }

        refinement_budget.remaining = refinement_budget
            .remaining
            .checked_sub(tile_refinement_budget.comparisons)
            .ok_or(DetectionError::FrameCountOverflow)?;
        refinement_budget.comparisons = refinement_budget
            .comparisons
            .checked_add(tile_refinement_budget.comparisons)
            .ok_or(DetectionError::FrameCountOverflow)?;
        refinement_was_truncated |= tile_budget_reached;

        if completion.is_some() {
            break;
        }
        if refinement_budget.remaining == 0 && tile.index + 1 < total_tile_count {
            completion = Some(DetectionCompletion::WorkBudgetReached);
            break;
        }
        if let Some(coarse_completion) = coarse.completion() {
            if coarse_completion != DetectionCompletion::Exhausted {
                completion = Some(coarse_completion);
            }
            break;
        }
    }

    let completion = completion
        .or_else(|| {
            if refinement_was_truncated {
                Some(DetectionCompletion::WorkBudgetReached)
            } else {
                coarse.completion()
            }
        })
        .unwrap_or(DetectionCompletion::Exhausted);
    candidates.sort_unstable_by(|left, right| compare_candidates(*left, *right));
    let empty_reason = if candidates.is_empty() {
        coarse
            .empty_reason()
            .or(Some(EmptyReason::NoQualifiedCandidates))
    } else {
        None
    };
    let scalar_comparisons = coarse
        .counters
        .scalar_comparisons
        .checked_add(refinement_budget.comparisons)
        .ok_or(DetectionError::FrameCountOverflow)?;
    Ok(DetectionReport {
        candidates,
        completion,
        empty_reason,
        counters: DetectionCounters {
            tested_pairs: coarse.counters.tested_pair_windows,
            scalar_comparisons,
            refinement_comparisons: refinement_budget.comparisons,
            coarse_tiles,
            coarse_grid_step_frames: coarse.plan.grid_step_frames,
            estimated_coarse_comparisons: coarse.plan.estimated_scalar_comparisons,
            coarse_grid_fits_budget: coarse.plan.full_grid_fits,
            excluded_short_pairs,
        },
    })
}

fn endpoint_tolerance_frames(tolerance_ms: f64, pcm: PcmView<'_>) -> u64 {
    let frames = (tolerance_ms * f64::from(pcm.sample_rate()) / 1000.0).floor();
    if !frames.is_finite() || frames >= pcm.frame_count() as f64 {
        pcm.frame_count()
    } else {
        frames as u64
    }
}

fn endpoints_are_near(
    left: crate::LoopPair,
    right: crate::LoopPair,
    tolerance_frames: u64,
) -> bool {
    left.start_frame().abs_diff(right.start_frame()) <= tolerance_frames
        && left.end_frame().abs_diff(right.end_frame()) <= tolerance_frames
}

fn compare_candidates(left: LoopCandidate, right: LoopCandidate) -> std::cmp::Ordering {
    left.mismatch_score()
        .total_cmp(&right.mismatch_score())
        .then_with(|| left.pair().start_frame().cmp(&right.pair().start_frame()))
        .then_with(|| left.pair().end_frame().cmp(&right.pair().end_frame()))
}

fn reserve_candidate_slot(
    candidates: &mut Vec<LoopCandidate>,
    storage_limit: usize,
) -> Result<(), DetectionError> {
    if candidates.len() < candidates.capacity() {
        return Ok(());
    }
    let target_capacity = candidates
        .capacity()
        .saturating_mul(2)
        .max(8)
        .min(storage_limit);
    if target_capacity <= candidates.len() {
        return Err(DetectionError::AllocationFailed);
    }
    candidates
        .try_reserve_exact(target_capacity - candidates.len())
        .map_err(|_| DetectionError::AllocationFailed)?;
    if candidates.capacity() > storage_limit {
        return Err(DetectionError::AllocationFailed);
    }
    Ok(())
}
