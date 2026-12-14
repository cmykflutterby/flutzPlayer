//! Composite seam quality and best-first ordering of retained loop pairs.
//!
//! ```text
//! penalty = join_ratio + MISMATCH_WEIGHT * normalized_mismatch
//!         + min(CORRECTION_CAP, reweighted seam correction)
//! quality = 1 / (1 + penalty), in (0, 1], higher is better
//! ```
//!
//! Pairs are sorted by fixed-width quality buckets (best first), then by loop
//! length (longer first), then by detector order and endpoints. All weights
//! are static source constants; nothing is trained or loaded at runtime.

use std::cmp::Ordering;

use crate::{
    seam::{self, Availability, Measurement, FEATURE_COUNT},
    CancellationToken, DetectionError, LoopPair, PcmView,
};

/// Whether the default ranking options sort pairs by composite quality.
///
/// When false, pairs keep detector order; the short-loop policy still applies.
pub const RANKING_ENABLED: bool = true;

/// Default minimum loop length, in seconds, for a pair to be ranked.
pub const DEFAULT_MINIMUM_RANKED_LOOP_SECONDS: f64 = 1.0;

/// Default handling of pairs shorter than the minimum ranked length.
pub const DEFAULT_SHORT_LOOP_POLICY: ShortLoopPolicy = ShortLoopPolicy::Exclude;

/// Default width of the quality buckets treated as ties.
///
/// Chosen from development data as the largest margin at or below the median
/// natural-control robust sigma that still separates clean from damaged pairs
/// as often as the join ratio alone.
pub const DEFAULT_TIE_MARGIN: f64 = 0.05;

const MISMATCH_WEIGHT: f64 = 1.0;
/// Correction weights in seam feature order: jump, DC, envelope, balance, width.
const CORRECTION_WEIGHTS: [f64; FEATURE_COUNT] = [0.025, 0.05, 0.025, 0.0, 0.2];
const CORRECTION_CAP: f64 = 0.4;
/// Normalized mismatch used when no detector context fits around a pair.
/// Uncorrelated equal-energy contexts score 2.0, so this is poor but not worst.
const MISMATCH_UNAVAILABLE: f64 = 1.0;

/// How pairs shorter than the minimum ranked length are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortLoopPolicy {
    /// Dropped and never retained. Detection applies the same rule at
    /// retention so short pairs never consume a slot under the pair limit.
    Exclude,
    /// Kept and ranked like any other pair.
    RankNormally,
}

/// Settings for [`rank_retained_pairs`], validated before ranking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankingOptions {
    /// Sort by composite quality; when false, detector order is kept.
    pub enabled: bool,
    /// Minimum loop length in seconds used by [`ShortLoopPolicy::Exclude`].
    pub minimum_ranked_loop_seconds: f64,
    /// Handling of pairs shorter than `minimum_ranked_loop_seconds`.
    pub short_loop_policy: ShortLoopPolicy,
    /// Width of the fixed quality buckets treated as ties, in `(0, 1]`.
    pub tie_margin: f64,
}

impl Default for RankingOptions {
    fn default() -> Self {
        Self {
            enabled: RANKING_ENABLED,
            minimum_ranked_loop_seconds: DEFAULT_MINIMUM_RANKED_LOOP_SECONDS,
            short_loop_policy: DEFAULT_SHORT_LOOP_POLICY,
            tie_margin: DEFAULT_TIE_MARGIN,
        }
    }
}

impl RankingOptions {
    /// Checks the minimum length and tie margin.
    pub fn validate(&self) -> Result<(), DetectionError> {
        if !self.minimum_ranked_loop_seconds.is_finite() || self.minimum_ranked_loop_seconds < 0.0 {
            return Err(DetectionError::InvalidOption("minimum_ranked_loop_seconds"));
        }
        if !self.tie_margin.is_finite() || self.tie_margin <= 0.0 || self.tie_margin > 1.0 {
            return Err(DetectionError::InvalidOption("tie_margin"));
        }
        Ok(())
    }

    /// The minimum retained loop length implied by these options, for
    /// [`crate::DetectionOptions::minimum_retained_loop_seconds`].
    pub fn retention_minimum_seconds(&self) -> Option<f64> {
        match self.short_loop_policy {
            ShortLoopPolicy::Exclude => Some(self.minimum_ranked_loop_seconds),
            ShortLoopPolicy::RankNormally => None,
        }
    }
}

/// One pair after ranking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankedPair {
    /// The unchanged source-frame interval.
    pub pair: LoopPair,
    /// Position in the list supplied to [`rank_retained_pairs`].
    pub detector_index: usize,
    /// Composite quality in `(0, 1]` for in-memory diagnostics, or `None`
    /// when ranking is disabled. Not intended for persistence or display.
    pub quality: Option<f64>,
}

/// The ordered result of [`rank_retained_pairs`].
#[derive(Debug, Clone, PartialEq)]
pub struct RankedPairs {
    /// Pairs best first, or in supplied order when ranking is disabled.
    pub pairs: Vec<RankedPair>,
    /// Number of supplied pairs dropped by [`ShortLoopPolicy::Exclude`].
    pub dropped_short: usize,
}

/// Scores and orders pairs supplied in detector order.
///
/// Frames are never changed. Pairs must lie within `pcm`. Cancellation is
/// checked per pair and inside seam scoring.
pub fn rank_retained_pairs(
    pcm: PcmView<'_>,
    pairs: &[LoopPair],
    options: &RankingOptions,
    cancellation: &CancellationToken,
) -> Result<RankedPairs, DetectionError> {
    options.validate()?;
    let minimum_frames = minimum_frames(options.minimum_ranked_loop_seconds, pcm.sample_rate());
    let seam_context = seam::seam_context_frames(pcm.sample_rate());
    let pass_one_context = seam::pass_one_context_frames(pcm.sample_rate());
    let mut ranked = Vec::new();
    ranked
        .try_reserve_exact(pairs.len())
        .map_err(|_| DetectionError::AllocationFailed)?;
    let mut dropped_short = 0;
    for (detector_index, &pair) in pairs.iter().enumerate() {
        cancellation.check_cancelled()?;
        if pair.end_frame() > pcm.frame_count() {
            return Err(DetectionError::InvalidLoopPair {
                start_frame: pair.start_frame(),
                end_frame: pair.end_frame(),
                frame_count: pcm.frame_count(),
            });
        }
        if options.short_loop_policy == ShortLoopPolicy::Exclude
            && loop_frames(pair) < minimum_frames
        {
            dropped_short += 1;
            continue;
        }
        let quality = if options.enabled {
            let measurement =
                seam::measure(pcm, pair, seam_context, pass_one_context, cancellation)?;
            let quality = composite_quality(&measurement);
            if !quality.is_finite() || quality <= 0.0 || quality > 1.0 {
                return Err(DetectionError::InvalidQuality);
            }
            Some(quality)
        } else {
            None
        };
        ranked.push(RankedPair {
            pair,
            detector_index,
            quality,
        });
    }
    if options.enabled {
        ranked.sort_by(|left, right| compare(left, right, options.tie_margin));
    }
    Ok(RankedPairs {
        pairs: ranked,
        dropped_short,
    })
}

pub(crate) fn minimum_frames(seconds: f64, sample_rate: u32) -> u64 {
    (seconds * f64::from(sample_rate)).ceil() as u64
}

/// Inactive (near-silent) features count as neutral zeros. Unavailable
/// features are dropped and the remaining weights scaled back up to the full
/// correction weight; with none usable the correction is the cap, so missing
/// evidence is never treated as a perfect seam.
fn composite_quality(measurement: &Measurement) -> f64 {
    let total_weight: f64 = CORRECTION_WEIGHTS.iter().sum();
    let (mut weighted, mut usable_weight) = (0.0, 0.0);
    for (feature, weight) in measurement.features.iter().zip(CORRECTION_WEIGHTS) {
        if matches!(
            feature.availability,
            Availability::Available | Availability::Inactive
        ) {
            weighted += feature.surprise * weight;
            usable_weight += weight;
        }
    }
    let correction = if total_weight == 0.0 {
        0.0
    } else if usable_weight > 0.0 {
        weighted / usable_weight * total_weight
    } else {
        CORRECTION_CAP
    };
    let penalty = measurement.join_ratio
        + MISMATCH_WEIGHT * measurement.mismatch.unwrap_or(MISMATCH_UNAVAILABLE)
        + correction.min(CORRECTION_CAP);
    1.0 / (1.0 + penalty)
}

fn quality_bucket(quality: Option<f64>, tie_margin: f64) -> u64 {
    quality.map_or(0, |quality| (quality / tie_margin).floor() as u64)
}

fn loop_frames(pair: LoopPair) -> u64 {
    pair.end_frame() - pair.start_frame()
}

fn compare(left: &RankedPair, right: &RankedPair, tie_margin: f64) -> Ordering {
    quality_bucket(right.quality, tie_margin)
        .cmp(&quality_bucket(left.quality, tie_margin))
        .then_with(|| loop_frames(right.pair).cmp(&loop_frames(left.pair)))
        .then_with(|| left.detector_index.cmp(&right.detector_index))
        .then_with(|| left.pair.start_frame().cmp(&right.pair.start_frame()))
        .then_with(|| left.pair.end_frame().cmp(&right.pair.end_frame()))
}
