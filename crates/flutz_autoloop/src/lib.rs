//! Frame-based loop candidate detection for borrowed, decoded audio.
//!
//! The crate accepts interleaved source PCM and expresses loop coordinates as
//! source frames with an exclusive end. The detector borrows input rather than
//! retaining or copying the complete audio buffer.
//!
//! Callers validate input with [`PcmView::new`], validate tunable settings with
//! [`DetectionOptions::validate`], and share a [`CancellationToken`] with work
//! that may be cancelled. The detector searches bounded tiles and returns
//! source-frame candidates scored against a fixed full-resolution context.
//! [`rank_retained_pairs`] then orders retained pairs best first by a static
//! composite seam quality, breaking near-ties in favor of longer loops.

use std::{
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

mod coarse;
mod detector;
mod ranking;
mod refine;
mod seam;

const SAMPLE_VALIDATION_BLOCK: usize = 4096;
const MAX_FRAME_TAPS_PER_WINDOW: usize = 64;
const MAX_SEEDS_PER_TILE_WINDOW: usize = 4;

/// Default maximum number of retained loop pairs.
pub const MAX_LOOP_PAIRS: usize = 255;

/// Whether the default retained-pair limit is enforced.
pub const LOOP_PAIR_LIMIT_ENABLED: bool = true;

const _: () = assert!(!LOOP_PAIR_LIMIT_ENABLED || MAX_LOOP_PAIRS > 0);

pub use detector::detect_loops;
pub use ranking::{
    rank_retained_pairs, RankedPair, RankedPairs, RankingOptions, ShortLoopPolicy,
    DEFAULT_MINIMUM_RANKED_LOOP_SECONDS, DEFAULT_SHORT_LOOP_POLICY, DEFAULT_TIE_MARGIN,
    RANKING_ENABLED,
};

/// Returns the configured retained-pair limit, or `None` when disabled.
pub const fn effective_pair_limit() -> Option<usize> {
    if LOOP_PAIR_LIMIT_ENABLED {
        Some(MAX_LOOP_PAIRS)
    } else {
        None
    }
}

/// Returns a slice containing only the allowed prefix of a pair list.
///
/// The input order is preserved. The returned slice does not allocate or
/// modify the input.
pub fn retained_pair_prefix<T>(pairs: &[T]) -> &[T] {
    let retained_count = match effective_pair_limit() {
        Some(limit) => pairs.len().min(limit),
        None => pairs.len(),
    };
    &pairs[..retained_count]
}

/// A checked borrowed view of interleaved source-rate PCM samples.
#[derive(Debug, Clone, Copy)]
pub struct PcmView<'a> {
    samples: &'a [f32],
    sample_rate: u32,
    channels: usize,
    frame_count: u64,
}

impl<'a> PcmView<'a> {
    /// Validates and borrows an interleaved PCM slice.
    pub fn new(
        samples: &'a [f32],
        sample_rate: u32,
        channels: usize,
    ) -> Result<Self, DetectionError> {
        Self::new_with_cancellation(
            samples,
            sample_rate,
            channels,
            &CancellationToken::default(),
        )
    }

    /// Validates PCM while periodically checking a cancellation token.
    pub fn new_with_cancellation(
        samples: &'a [f32],
        sample_rate: u32,
        channels: usize,
        cancellation: &CancellationToken,
    ) -> Result<Self, DetectionError> {
        if sample_rate == 0 {
            return Err(DetectionError::InvalidSampleRate);
        }
        if channels == 0 {
            return Err(DetectionError::InvalidChannelCount);
        }
        if !samples.len().is_multiple_of(channels) {
            return Err(DetectionError::IncompleteFrame {
                sample_count: samples.len(),
                channel_count: channels,
            });
        }

        let frame_count = u64::try_from(samples.len() / channels)
            .map_err(|_| DetectionError::FrameCountOverflow)?;

        for (block_index, block) in samples.chunks(SAMPLE_VALIDATION_BLOCK).enumerate() {
            cancellation.check_cancelled()?;
            let block_start = block_index
                .checked_mul(SAMPLE_VALIDATION_BLOCK)
                .ok_or(DetectionError::FrameCountOverflow)?;
            for (offset, sample) in block.iter().enumerate() {
                if !sample.is_finite() {
                    return Err(DetectionError::NonFiniteSample {
                        sample_index: block_start + offset,
                    });
                }
            }
        }
        cancellation.check_cancelled()?;

        Ok(Self {
            samples,
            sample_rate,
            channels,
            frame_count,
        })
    }

    /// The original interleaved samples, borrowed without copying.
    pub const fn samples(self) -> &'a [f32] {
        self.samples
    }

    /// The source sample rate in frames per second.
    pub const fn sample_rate(self) -> u32 {
        self.sample_rate
    }

    /// The number of interleaved channels in each frame.
    pub const fn channels(self) -> usize {
        self.channels
    }

    /// The number of complete frames in the input.
    pub const fn frame_count(self) -> u64 {
        self.frame_count
    }

    /// Returns one frame's channel samples, or `None` for an invalid frame.
    pub fn frame_samples(self, frame: u64) -> Option<&'a [f32]> {
        if frame >= self.frame_count {
            return None;
        }
        let frame_index = usize::try_from(frame).ok()?;
        let start = frame_index.checked_mul(self.channels)?;
        let end = start.checked_add(self.channels)?;
        self.samples.get(start..end)
    }
}

/// A loop interval expressed in source frames as `[start_frame, end_frame)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LoopPair {
    start_frame: u64,
    end_frame: u64,
}

impl LoopPair {
    /// Creates a pair when it is nonempty and within the decoded frame range.
    pub fn try_new(
        start_frame: u64,
        end_frame: u64,
        frame_count: u64,
    ) -> Result<Self, DetectionError> {
        if start_frame >= end_frame || end_frame > frame_count {
            return Err(DetectionError::InvalidLoopPair {
                start_frame,
                end_frame,
                frame_count,
            });
        }
        Ok(Self {
            start_frame,
            end_frame,
        })
    }

    /// The inclusive starting frame of this loop interval.
    pub const fn start_frame(self) -> u64 {
        self.start_frame
    }

    /// The exclusive ending frame of this loop interval.
    pub const fn end_frame(self) -> u64 {
        self.end_frame
    }
}

/// Initial tunable search settings, validated before a detection run.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectionOptions {
    /// Candidate comparison windows in seconds, in strictly increasing order.
    pub comparison_windows_seconds: [f64; 8],
    /// Minimum accepted loop length, independent of comparison window size.
    pub minimum_loop_seconds: f64,
    /// Total scalar sample comparisons allowed across search and refinement.
    pub comparison_budget: u64,
    /// Maximum frame taps used to score a coarse comparison window.
    pub frame_taps_per_window: usize,
    /// Number of coarse seeds retained per time tile and window.
    pub seeds_per_tile_window: usize,
    /// Full-resolution context length used while refining a candidate.
    pub refinement_context_seconds: f64,
    /// Endpoint deduplication tolerance in milliseconds.
    pub endpoint_tolerance_ms: f64,
    /// Coarse grid density in steps per second.
    pub coarse_steps_per_second: u32,
    /// Maximum retained pairs, or `None` for no pair limit. Defaults to
    /// [`effective_pair_limit`].
    pub pair_limit: Option<usize>,
    /// Qualified pairs shorter than this are rejected before they count toward
    /// `pair_limit`, or `None` to retain every qualified length. Defaults to
    /// [`RankingOptions::retention_minimum_seconds`] of the default ranking.
    pub minimum_retained_loop_seconds: Option<f64>,
}

impl Default for DetectionOptions {
    fn default() -> Self {
        Self {
            comparison_windows_seconds: [0.25, 1.0, 2.0, 5.0, 10.0, 15.0, 20.0, 25.0],
            minimum_loop_seconds: 0.5,
            comparison_budget: 50_000_000,
            frame_taps_per_window: 64,
            seeds_per_tile_window: 4,
            refinement_context_seconds: 0.25,
            endpoint_tolerance_ms: 2.0,
            coarse_steps_per_second: 6,
            pair_limit: effective_pair_limit(),
            minimum_retained_loop_seconds: RankingOptions::default().retention_minimum_seconds(),
        }
    }
}

impl DetectionOptions {
    /// Checks numeric, ordering and nonzero constraints on the search options.
    pub fn validate(&self) -> Result<(), DetectionError> {
        if !self.minimum_loop_seconds.is_finite() || self.minimum_loop_seconds <= 0.0 {
            return Err(DetectionError::InvalidOption("minimum_loop_seconds"));
        }
        if self
            .comparison_windows_seconds
            .iter()
            .any(|window| !window.is_finite() || *window <= 0.0)
        {
            return Err(DetectionError::InvalidOption("comparison_windows_seconds"));
        }
        if self
            .comparison_windows_seconds
            .windows(2)
            .any(|windows| windows[0] >= windows[1])
        {
            return Err(DetectionError::InvalidOption(
                "comparison_windows_seconds ordering",
            ));
        }
        if self.comparison_budget == 0 {
            return Err(DetectionError::InvalidOption("comparison_budget"));
        }
        if self.frame_taps_per_window == 0 || self.frame_taps_per_window > MAX_FRAME_TAPS_PER_WINDOW
        {
            return Err(DetectionError::InvalidOption("frame_taps_per_window"));
        }
        if self.seeds_per_tile_window == 0 || self.seeds_per_tile_window > MAX_SEEDS_PER_TILE_WINDOW
        {
            return Err(DetectionError::InvalidOption("seeds_per_tile_window"));
        }
        if !self.refinement_context_seconds.is_finite() || self.refinement_context_seconds <= 0.0 {
            return Err(DetectionError::InvalidOption("refinement_context_seconds"));
        }
        if !self.endpoint_tolerance_ms.is_finite() || self.endpoint_tolerance_ms <= 0.0 {
            return Err(DetectionError::InvalidOption("endpoint_tolerance_ms"));
        }
        if self.coarse_steps_per_second == 0 {
            return Err(DetectionError::InvalidOption("coarse_steps_per_second"));
        }
        if self.pair_limit == Some(0) {
            return Err(DetectionError::InvalidOption("pair_limit"));
        }
        if self
            .minimum_retained_loop_seconds
            .is_some_and(|seconds| !seconds.is_finite() || seconds < 0.0)
        {
            return Err(DetectionError::InvalidOption(
                "minimum_retained_loop_seconds",
            ));
        }
        Ok(())
    }
}

/// The outcome that ended a detection search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionCompletion {
    /// The search exhausted its permitted candidate space.
    Exhausted,
    /// The configured retained-pair limit was reached.
    PairLimitReached,
    /// The comparison budget was reached before search exhaustion.
    WorkBudgetReached,
    /// The bounded retained-result storage was filled before search exhaustion.
    MemoryLimitReached,
}

/// Why a completed search has no retained candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyReason {
    /// There were no frames or not enough context for a legal comparison.
    TooShort,
    /// No evaluated window contained sufficient non-DC channel activity.
    NoActivity,
    /// Candidates were evaluated but none passed qualification.
    NoQualifiedCandidates,
}

/// Work performed by a detector run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DetectionCounters {
    /// Number of coarse pair/window evaluations.
    ///
    /// A frame pair compared with multiple windows counts once per window.
    pub tested_pairs: u64,
    /// Number of scalar sample comparisons across all search stages.
    pub scalar_comparisons: u64,
    /// Number of scalar comparisons made during full-resolution refinement.
    pub refinement_comparisons: u64,
    /// Number of coarse time tiles visited.
    pub coarse_tiles: u64,
    /// Frame spacing used by the coarse search.
    pub coarse_grid_step_frames: u64,
    /// Estimated comparisons for the complete coarse grid.
    pub estimated_coarse_comparisons: u128,
    /// Whether the complete coarse grid fit its reserved budget.
    pub coarse_grid_fits_budget: bool,
    /// Qualified pairs rejected by `minimum_retained_loop_seconds`.
    pub excluded_short_pairs: u64,
}

/// A qualified pair and its normalized mean-square mismatch score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoopCandidate {
    pair: LoopPair,
    mismatch_score: f64,
}

impl LoopCandidate {
    /// Creates a candidate with a finite, nonnegative mismatch score.
    pub fn try_new(pair: LoopPair, mismatch_score: f64) -> Result<Self, DetectionError> {
        if !mismatch_score.is_finite() || mismatch_score < 0.0 {
            return Err(DetectionError::InvalidScore);
        }
        Ok(Self {
            pair,
            mismatch_score,
        })
    }

    /// The candidate's source-frame interval.
    pub const fn pair(self) -> LoopPair {
        self.pair
    }

    /// Its finite, nonnegative normalized mean-square mismatch score.
    pub const fn mismatch_score(self) -> f64 {
        self.mismatch_score
    }
}

/// The validated result shape returned by a detection run.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectionReport {
    /// Retained candidates, in the order selected by the detector.
    pub candidates: Vec<LoopCandidate>,
    /// Whether search exhausted or reached a pair, work or memory limit.
    pub completion: DetectionCompletion,
    /// Present when no candidate was retained.
    pub empty_reason: Option<EmptyReason>,
    /// Measured search work.
    pub counters: DetectionCounters,
}

/// A typed input, option, cancellation or candidate-validation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectionError {
    /// The source sample rate must be nonzero.
    InvalidSampleRate,
    /// The interleaved channel count must be nonzero.
    InvalidChannelCount,
    /// The sample count is not divisible by the channel count.
    IncompleteFrame {
        /// Number of scalar samples supplied.
        sample_count: usize,
        /// Number of channels expected per frame.
        channel_count: usize,
    },
    /// A frame count cannot be represented by the public coordinate type.
    FrameCountOverflow,
    /// A source sample is NaN or infinite.
    NonFiniteSample {
        /// Index in the interleaved scalar sample slice.
        sample_index: usize,
    },
    /// An option failed its named validation rule.
    InvalidOption(&'static str),
    /// The pair is empty or outside the decoded frame range.
    InvalidLoopPair {
        /// Inclusive first frame.
        start_frame: u64,
        /// Exclusive end frame.
        end_frame: u64,
        /// Number of decoded frames.
        frame_count: u64,
    },
    /// A candidate mismatch score is negative or non-finite.
    InvalidScore,
    /// A composite ranking quality is non-finite or outside `(0, 1]`.
    InvalidQuality,
    /// A bounded result allocation could not be reserved.
    AllocationFailed,
    /// Cancellation was requested.
    Cancelled,
}

impl fmt::Display for DetectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSampleRate => formatter.write_str("sample rate must be nonzero"),
            Self::InvalidChannelCount => formatter.write_str("channel count must be nonzero"),
            Self::IncompleteFrame {
                sample_count,
                channel_count,
            } => write!(
                formatter,
                "{sample_count} samples do not form complete {channel_count}-channel frames"
            ),
            Self::FrameCountOverflow => {
                formatter.write_str("decoded frame count exceeds the supported range")
            }
            Self::NonFiniteSample { sample_index } => {
                write!(formatter, "sample {sample_index} is not finite")
            }
            Self::InvalidOption(name) => write!(formatter, "invalid detection option: {name}"),
            Self::InvalidLoopPair {
                start_frame,
                end_frame,
                frame_count,
            } => write!(
                formatter,
                "invalid loop pair [{start_frame}, {end_frame}) for {frame_count} frames"
            ),
            Self::InvalidScore => {
                formatter.write_str("candidate score must be finite and nonnegative")
            }
            Self::InvalidQuality => {
                formatter.write_str("ranking quality must be finite and in (0, 1]")
            }
            Self::AllocationFailed => {
                formatter.write_str("could not reserve bounded detector result storage")
            }
            Self::Cancelled => formatter.write_str("loop detection was cancelled"),
        }
    }
}

impl std::error::Error for DetectionError {}

/// A cloneable cancellation flag that can be shared with a worker.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    /// Requests cancellation for every clone of this token.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Returns whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Returns a typed error when cancellation has been requested.
    pub fn check_cancelled(&self) -> Result<(), DetectionError> {
        if self.is_cancelled() {
            Err(DetectionError::Cancelled)
        } else {
            Ok(())
        }
    }
}
