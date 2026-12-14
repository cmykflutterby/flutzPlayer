//! Strip meter level for Enhanced mode: the share of a channel's full output it is producing.
//!
//! The level is read over the last 40–80 ms, so a full-volume note reads its whole DAC range
//! whatever the host's callback size. Periodic channels use the stem's swing (peak-to-peak),
//! which ignores DC: a halted triangle or an idle DMC holds its last level, which the board
//! filters remove, so it reads 0. The engine reads noise from the window mean instead (see
//! `WindowLevels`).

/// Shortest span a reading covers. It holds a full cycle of the lowest VRC6 saw (about 31 Hz)
/// and half a cycle of the lowest triangle (about 27 Hz).
const WINDOW_SECONDS_DIVISOR: u32 = 25;

#[derive(Clone, Copy)]
struct Stats {
    low: f32,
    high: f32,
    sum: f64,
    sum_sq: f64,
    count: usize,
}

impl Stats {
    const EMPTY: Self = Self {
        low: f32::MAX,
        high: f32::MIN,
        sum: 0.0,
        sum_sq: 0.0,
        count: 0,
    };

    fn add(&mut self, samples: &[f32]) {
        for &sample in samples {
            self.low = self.low.min(sample);
            self.high = self.high.max(sample);
            self.sum += f64::from(sample);
            self.sum_sq += f64::from(sample) * f64::from(sample);
        }
        self.count += samples.len();
    }

    fn merged(self, other: Self) -> Self {
        Self {
            low: self.low.min(other.low),
            high: self.high.max(other.high),
            sum: self.sum + other.sum,
            sum_sq: self.sum_sq + other.sum_sq,
            count: self.count + other.count,
        }
    }
}

/// Swing of one strip's stem over a sliding window that does not depend on block size.
#[derive(Clone)]
pub(crate) struct SwingMeter {
    window_frames: usize,
    previous: Stats,
    current: Stats,
}

impl SwingMeter {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self {
            window_frames: (sample_rate / WINDOW_SECONDS_DIVISOR).max(1) as usize,
            previous: Stats::EMPTY,
            current: Stats::EMPTY,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.previous = Stats::EMPTY;
        self.current = Stats::EMPTY;
    }

    /// Adds a block of mono stem samples and returns the recent window's peak-to-peak swing,
    /// AC RMS (DC removed) and mean.
    pub(crate) fn observe(&mut self, samples: &[f32]) -> WindowLevels {
        self.current.add(samples);
        let window = self.previous.merged(self.current);
        if self.current.count >= self.window_frames {
            self.previous = self.current;
            self.current = Stats::EMPTY;
        }
        if window.count == 0 {
            return WindowLevels::default();
        }
        let count = window.count as f64;
        let mean = window.sum / count;
        let variance = (window.sum_sq / count - mean * mean).max(0.0);
        WindowLevels {
            swing: window.high - window.low,
            ac_rms: variance.sqrt() as f32,
            mean: mean as f32,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct WindowLevels {
    pub(crate) swing: f32,
    pub(crate) ac_rms: f32,
    pub(crate) mean: f32,
}
