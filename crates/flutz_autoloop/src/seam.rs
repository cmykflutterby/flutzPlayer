//! Static seam measurements used by pair ranking.
//!
//! Two measurement groups feed the composite quality in `ranking.rs`:
//! the detector's own full-resolution context mismatch and join ratio, and
//! seam features (jump, DC, envelope, balance, width) expressed as robust
//! surprise against deterministic natural-transition controls from the same
//! track. Everything is plain arithmetic over the borrowed PCM.

use crate::{CancellationToken, DetectionError, LoopPair, PcmView};

const PASS_ONE_ACTIVITY_RMS_FLOOR: f64 = 1.0e-5;
const PASS_ONE_CONTEXT_SECONDS: f64 = 0.25;
const SEAM_CONTEXT_MS: f64 = 100.0;
const SCORING_SAMPLE_STRIDE: usize = 16;
const CONTROL_COUNT_TRACK: usize = 64;
const CONTROL_COUNT_LOCAL: usize = 16;
const MIN_CONTROLS: usize = 8;
const SEAM_ACTIVITY_FLOOR: f64 = 1.0e-4;
const MAX_SURPRISE: f64 = 10.0;
const ENVELOPE_BIN_MS: f64 = 10.0;
const FRAME_CHECK_STRIDE: usize = 256;
const ROBUST_SIGMA_SCALE: f64 = 1.4826;

/// Feature order: jump, DC, envelope, balance, width.
pub(crate) const FEATURE_COUNT: usize = 5;
/// Envelope, balance and width penalize change in either direction.
const FIRST_TWO_SIDED_FEATURE: usize = 2;
/// Balance and width need at least two channels.
const FIRST_STEREO_FEATURE: usize = 3;
const FEATURE_SPREAD_FLOORS: [f64; FEATURE_COUNT] = [0.01, 0.01, 0.25, 0.25, 0.25];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Availability {
    Available,
    /// Near-silent seam; counts as a neutral zero.
    Inactive,
    /// Context-, control- or channel-limited; dropped and reweighted.
    Unavailable,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Feature {
    pub(crate) surprise: f64,
    pub(crate) availability: Availability,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Measurement {
    pub(crate) join_ratio: f64,
    pub(crate) mismatch: Option<f64>,
    pub(crate) features: [Feature; FEATURE_COUNT],
}

#[derive(Debug, Clone, Copy)]
struct RawSeam {
    values: [f64; FEATURE_COUNT],
    rms_head: f64,
    rms_tail: f64,
    active: bool,
    context_frames: usize,
}

#[derive(Debug, Clone, Copy)]
struct PassOne {
    normalized_mismatch: f64,
    reference_rms: f64,
}

pub(crate) fn seam_context_frames(sample_rate: u32) -> usize {
    (f64::from(sample_rate) * SEAM_CONTEXT_MS / 1000.0)
        .ceil()
        .max(1.0) as usize
}

pub(crate) fn pass_one_context_frames(sample_rate: u32) -> u64 {
    ((PASS_ONE_CONTEXT_SECONDS * f64::from(sample_rate)).ceil() as u64).max(1)
}

/// Measures one pair. The pair must lie within `pcm`.
pub(crate) fn measure(
    pcm: PcmView<'_>,
    pair: LoopPair,
    seam_context: usize,
    pass_one_context: u64,
    cancellation: &CancellationToken,
) -> Result<Measurement, DetectionError> {
    cancellation.check_cancelled()?;
    let start = pair.start_frame();
    let end = pair.end_frame();
    let fitted = pass_one_context.min((pcm.frame_count() - end).max(start));
    let measured = if fitted > 0 {
        pass_one_mismatch(pcm, start, end, fitted)
    } else {
        None
    };
    let controls = control_pairs(pcm, pair, seam_context);
    let (features, raw) = score_features(pcm, pair, &controls, seam_context, cancellation)?;
    let reference_rms = measured.map_or_else(
        || raw.rms_head.max(raw.rms_tail),
        |score| score.reference_rms,
    );
    let join_ratio = join_ratio(pcm, start, end, reference_rms);
    let mismatch = measured.map(|score| score.normalized_mismatch);
    if !join_ratio.is_finite() || mismatch.is_some_and(|value| !value.is_finite()) {
        return Err(DetectionError::InvalidScore);
    }
    Ok(Measurement {
        join_ratio,
        mismatch,
        features,
    })
}

/// Normalized mean-square context mismatch, matching the detector's
/// full-resolution refinement score: forward context when it fits,
/// backward context ending at the endpoints otherwise.
fn pass_one_mismatch(pcm: PcmView<'_>, start: u64, end: u64, context: u64) -> Option<PassOne> {
    let channels = pcm.channels();
    let samples = pcm.samples();
    let backward_context = end + context > pcm.frame_count();
    let (first, second) = if backward_context {
        if start < context {
            return None;
        }
        (start - context, end - context)
    } else {
        (start, end)
    };
    let frames = context as usize;
    let first = first as usize * channels;
    let second = second as usize * channels;
    let mut mismatch_energy = 0.0;
    let mut signal_energy = 0.0;
    for channel in 0..channels {
        for tap in 0..frames {
            let a = f64::from(samples[first + tap * channels + channel]);
            let b = f64::from(samples[second + tap * channels + channel]);
            let difference = a - b;
            mismatch_energy += difference * difference;
            signal_energy += 0.5 * (a * a + b * b);
        }
    }
    let comparisons = (frames * channels) as f64;
    let floor = PASS_ONE_ACTIVITY_RMS_FLOOR * PASS_ONE_ACTIVITY_RMS_FLOOR * comparisons;
    Some(PassOne {
        normalized_mismatch: mismatch_energy / signal_energy.max(floor),
        reference_rms: (signal_energy / comparisons).sqrt(),
    })
}

/// RMS of the actual join `x[end-1] -> x[start]` divided by the context RMS.
fn join_ratio(pcm: PcmView<'_>, start: u64, end: u64, reference_rms: f64) -> f64 {
    let channels = pcm.channels();
    let samples = pcm.samples();
    let before = (end as usize - 1) * channels;
    let after = start as usize * channels;
    let mut energy = 0.0;
    for channel in 0..channels {
        let difference = f64::from(samples[before + channel]) - f64::from(samples[after + channel]);
        energy += difference * difference;
    }
    (energy / channels as f64).sqrt() / reference_rms.max(PASS_ONE_ACTIVITY_RMS_FLOOR)
}

/// Deterministic track-wide and seam-local natural transitions of the same
/// length, all with two-sided context and away from the candidate endpoints.
fn control_pairs(pcm: PcmView<'_>, pair: LoopPair, context: usize) -> Vec<LoopPair> {
    let frames = pcm.frame_count();
    let length = pair.end_frame() - pair.start_frame();
    let context = context.min((length / 2) as usize) as u64;
    if context < 2 || frames < length.saturating_add(2 * context) {
        return Vec::new();
    }
    let first = context;
    let last = frames - length - context;
    if last <= first {
        return Vec::new();
    }

    let mut result = Vec::with_capacity(CONTROL_COUNT_TRACK + CONTROL_COUNT_LOCAL);
    let seam_left = pair.start_frame().saturating_sub(context + 1);
    let seam_right = pair.start_frame().saturating_add(context + 1);
    let local_first = seam_right;
    let local_last = pair
        .start_frame()
        .saturating_add(length.saturating_sub(context + 1));
    let mut global_ranges = [(0_u64, 0_u64); 2];
    let mut range_count = 0;
    if first < seam_left {
        global_ranges[range_count] = (first, seam_left);
        range_count += 1;
    }
    let after_local = local_last.saturating_add(1);
    if after_local <= last {
        global_ranges[range_count] = (after_local, last);
        range_count += 1;
    }
    let global_ranges = &global_ranges[..range_count];
    let global_span = global_ranges
        .iter()
        .map(|(range_start, range_end)| range_end - range_start + 1)
        .sum::<u64>();
    for k in 0..CONTROL_COUNT_TRACK {
        let mut position = (((2 * k + 1) as u128 * u128::from(global_span))
            / (2 * CONTROL_COUNT_TRACK) as u128) as u64;
        let mut start = first;
        for &(range_start, range_end) in global_ranges {
            let range_length = range_end - range_start + 1;
            if position < range_length {
                start = range_start + position;
                break;
            }
            position -= range_length;
        }
        push_control(&mut result, start, length, frames, context, pair);
    }
    if local_last > local_first {
        for k in 0..CONTROL_COUNT_LOCAL {
            let start = local_first
                + (((2 * k + 1) as u128 * u128::from(local_last - local_first + 1))
                    / (2 * CONTROL_COUNT_LOCAL) as u128) as u64;
            push_control(&mut result, start, length, frames, context, pair);
        }
    }
    result
}

fn push_control(
    result: &mut Vec<LoopPair>,
    start: u64,
    length: u64,
    frames: u64,
    context: u64,
    candidate: LoopPair,
) {
    let Some(end) = start.checked_add(length) else {
        return;
    };
    if start < context || end.saturating_add(context) > frames {
        return;
    }
    let near_start = start.abs_diff(candidate.start_frame()) <= context;
    let near_end = end.abs_diff(candidate.end_frame()) <= context;
    if near_start || near_end || result.iter().any(|known| known.start_frame() == start) {
        return;
    }
    if let Ok(pair) = LoopPair::try_new(start, end, frames) {
        result.push(pair);
    }
}

/// Scores the candidate's features as robust surprise against the controls.
fn score_features(
    pcm: PcmView<'_>,
    pair: LoopPair,
    controls: &[LoopPair],
    requested_context: usize,
    cancellation: &CancellationToken,
) -> Result<([Feature; FEATURE_COUNT], RawSeam), DetectionError> {
    let raw = measure_raw(pcm, pair, requested_context, cancellation)?;
    let mut control_values: [Vec<f64>; FEATURE_COUNT] =
        std::array::from_fn(|_| Vec::with_capacity(controls.len()));
    for control in controls {
        cancellation.check_cancelled()?;
        let metrics = measure_raw(pcm, *control, requested_context, cancellation)?;
        if metrics.active {
            for (values, value) in control_values.iter_mut().zip(metrics.values) {
                values.push(value);
            }
        }
    }
    let mut features = [Feature {
        surprise: 0.0,
        availability: Availability::Available,
    }; FEATURE_COUNT];
    let mut deviations = Vec::with_capacity(controls.len());
    for (index, feature) in features.iter_mut().enumerate() {
        let unavailable = |availability| Feature {
            surprise: 0.0,
            availability,
        };
        *feature = if raw.context_frames == 0 || (raw.context_frames < 2 && index > 0) {
            unavailable(Availability::Unavailable)
        } else if !raw.active {
            unavailable(Availability::Inactive)
        } else if (index >= FIRST_STEREO_FEATURE && pcm.channels() < 2)
            || control_values[index].len() < MIN_CONTROLS
        {
            unavailable(Availability::Unavailable)
        } else {
            let (center, spread) =
                robust_location_scale(&mut control_values[index], &mut deviations);
            let deviation = (raw.values[index] - center) / spread.max(FEATURE_SPREAD_FLOORS[index]);
            let surprise = if index >= FIRST_TWO_SIDED_FEATURE {
                deviation.abs()
            } else {
                deviation.max(0.0)
            };
            Feature {
                surprise: surprise.min(MAX_SURPRISE),
                availability: Availability::Available,
            }
        };
        if !feature.surprise.is_finite() {
            return Err(DetectionError::InvalidScore);
        }
    }
    Ok((features, raw))
}

/// Measures the raw seam features at the scoring stride without control
/// normalization.
fn measure_raw(
    pcm: PcmView<'_>,
    pair: LoopPair,
    requested_context: usize,
    cancellation: &CancellationToken,
) -> Result<RawSeam, DetectionError> {
    cancellation.check_cancelled()?;
    let channels = pcm.channels();
    let samples = pcm.samples();
    let start = pair.start_frame() as usize;
    let end = pair.end_frame() as usize;
    let length = end - start;
    let context = requested_context.min(length / 2);
    if context == 0 {
        return Ok(RawSeam {
            values: [0.0; FEATURE_COUNT],
            rms_head: 0.0,
            rms_tail: 0.0,
            active: false,
            context_frames: 0,
        });
    }
    let tail_start = end - context;
    let stride = SCORING_SAMPLE_STRIDE;
    let bin_frames =
        ((f64::from(pcm.sample_rate()) * ENVELOPE_BIN_MS / 1000.0).ceil() as usize).max(1);
    let bin_count = context.div_ceil(bin_frames);
    let mut head_bins = vec![0.0; bin_count];
    let mut tail_bins = vec![0.0; bin_count];
    let mut bin_taps = vec![0usize; bin_count];
    for offset in (0..context).step_by(stride) {
        bin_taps[offset / bin_frames] += 1;
    }
    let taps = bin_taps.iter().sum::<usize>();

    let mut rms_head = vec![0.0; channels];
    let mut rms_tail = vec![0.0; channels];
    let mut head_mean = vec![0.0; channels];
    let mut tail_mean = vec![0.0; channels];
    // Sum of x[c-1] * x[c] for adjacent channels, indexed by the higher channel.
    let mut head_cross = vec![0.0; channels];
    let mut tail_cross = vec![0.0; channels];
    let mut activity_peak: f64 = 0.0;

    for channel in 0..channels {
        cancellation.check_cancelled()?;
        let mut head_energy = 0.0;
        let mut tail_energy = 0.0;
        for offset in (0..context).step_by(stride) {
            if offset % FRAME_CHECK_STRIDE == 0 {
                cancellation.check_cancelled()?;
            }
            let head = f64::from(samples[(start + offset) * channels + channel]);
            let tail = f64::from(samples[(tail_start + offset) * channels + channel]);
            head_energy += head * head;
            tail_energy += tail * tail;
            head_bins[offset / bin_frames] += head * head;
            tail_bins[offset / bin_frames] += tail * tail;
            head_mean[channel] += head;
            tail_mean[channel] += tail;
        }
        rms_head[channel] = (head_energy / taps as f64).sqrt();
        rms_tail[channel] = (tail_energy / taps as f64).sqrt();
        head_mean[channel] /= taps as f64;
        tail_mean[channel] /= taps as f64;
        let mut head_variance = 0.0;
        let mut tail_variance = 0.0;
        for offset in (0..context).step_by(stride) {
            if offset % FRAME_CHECK_STRIDE == 0 {
                cancellation.check_cancelled()?;
            }
            let head_sample = f64::from(samples[(start + offset) * channels + channel]);
            let tail_sample = f64::from(samples[(tail_start + offset) * channels + channel]);
            let head = head_sample - head_mean[channel];
            let tail = tail_sample - tail_mean[channel];
            head_variance += head * head;
            tail_variance += tail * tail;
            if channel > 0 {
                head_cross[channel] +=
                    head_sample * f64::from(samples[(start + offset) * channels + channel - 1]);
                tail_cross[channel] += tail_sample
                    * f64::from(samples[(tail_start + offset) * channels + channel - 1]);
            }
        }
        activity_peak = activity_peak.max((head_variance / taps as f64).sqrt());
        activity_peak = activity_peak.max((tail_variance / taps as f64).sqrt());
    }

    let active = activity_peak > SEAM_ACTIVITY_FLOOR;
    let mut jump = 0.0_f64;
    let mut dc = 0.0_f64;
    if active {
        for channel in 0..channels {
            let local_rms = rms_head[channel]
                .max(rms_tail[channel])
                .max(SEAM_ACTIVITY_FLOOR);
            jump = jump.max(
                (f64::from(samples[start * channels + channel])
                    - f64::from(samples[(end - 1) * channels + channel]))
                .abs()
                    / local_rms,
            );
            dc = dc.max((head_mean[channel] - tail_mean[channel]).abs() / local_rms);
        }
    }

    let envelope_change_db = if active {
        let mut total = 0.0;
        let mut bins = 0usize;
        for bin_index in 0..bin_count {
            let denominator = (bin_taps[bin_index] * channels) as f64;
            if denominator == 0.0 {
                continue;
            }
            let head_rms = (head_bins[bin_index] / denominator).sqrt();
            let tail_rms = (tail_bins[bin_index] / denominator).sqrt();
            total += abs_db_ratio(head_rms, tail_rms);
            bins += 1;
        }
        total / bins.max(1) as f64
    } else {
        0.0
    };

    let (balance_change_db, width_change_db) = if active && channels >= 2 {
        let floor = SEAM_ACTIVITY_FLOOR * SEAM_ACTIVITY_FLOOR;
        let head_energy: Vec<f64> = rms_head.iter().map(|rms| rms * rms).collect();
        let tail_energy: Vec<f64> = rms_tail.iter().map(|rms| rms * rms).collect();
        let head_total = head_energy.iter().sum::<f64>() / channels as f64;
        let tail_total = tail_energy.iter().sum::<f64>() / channels as f64;
        let mut balance: f64 = 0.0;
        for channel in 0..channels {
            let head_share = power_db(head_energy[channel], head_total, floor);
            let tail_share = power_db(tail_energy[channel], tail_total, floor);
            balance = balance.max((head_share - tail_share).abs());
        }
        let mut width: f64 = 0.0;
        for channel in 1..channels {
            let side_mid = |energy: &[f64], cross: f64| {
                let sum = energy[channel - 1] + energy[channel];
                let cross = 2.0 * cross / taps as f64;
                power_db(sum - cross, sum + cross, floor)
            };
            let head_width = side_mid(&head_energy, head_cross[channel]);
            let tail_width = side_mid(&tail_energy, tail_cross[channel]);
            width = width.max((head_width - tail_width).abs());
        }
        (balance, width)
    } else {
        (0.0, 0.0)
    };

    let values = [
        jump,
        dc,
        envelope_change_db,
        balance_change_db,
        width_change_db,
    ];
    let rms_head_all = mean_rms(&rms_head);
    let rms_tail_all = mean_rms(&rms_tail);
    if values
        .iter()
        .chain([&rms_head_all, &rms_tail_all])
        .any(|value| !value.is_finite())
    {
        return Err(DetectionError::InvalidScore);
    }
    Ok(RawSeam {
        values,
        rms_head: rms_head_all,
        rms_tail: rms_tail_all,
        active,
        context_frames: context,
    })
}

fn mean_rms(values: &[f64]) -> f64 {
    (values.iter().map(|value| value * value).sum::<f64>() / values.len() as f64).sqrt()
}

fn abs_db_ratio(a: f64, b: f64) -> f64 {
    let a = a.max(SEAM_ACTIVITY_FLOOR);
    let b = b.max(SEAM_ACTIVITY_FLOOR);
    (20.0 * (a / b).log10()).abs()
}

/// Signed power ratio in dB with both operands floored.
fn power_db(a: f64, b: f64, floor: f64) -> f64 {
    10.0 * (a.max(floor) / b.max(floor)).log10()
}

/// Median and MAD-based sigma; `scratch` is reused across features.
fn robust_location_scale(values: &mut [f64], scratch: &mut Vec<f64>) -> (f64, f64) {
    values.sort_by(f64::total_cmp);
    let center = median_sorted(values);
    scratch.clear();
    scratch.extend(values.iter().map(|value| (value - center).abs()));
    scratch.sort_by(f64::total_cmp);
    (center, ROBUST_SIGMA_SCALE * median_sorted(scratch))
}

fn median_sorted(values: &[f64]) -> f64 {
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) * 0.5
    } else {
        values[middle]
    }
}
