use nes_hardware::{ClockProfile, MasterTick};

use crate::wavetables::{harmonic_limit, triangle_table};

#[derive(Clone, Debug)]
pub(crate) struct Triangle {
    period: u32,
    level: u8,
    direction: i8,
    gate: bool,
    phase: f64,
    phase_at: MasterTick,
}

impl Default for Triangle {
    fn default() -> Self {
        Self {
            period: 0,
            level: 0,
            direction: 1,
            gate: false,
            phase: 16.0,
            phase_at: MasterTick::ZERO,
        }
    }
}

impl Triangle {
    pub fn set_period(&mut self, period: u32, at: MasterTick, clock: ClockProfile) {
        self.phase = self.phase_at(at, clock);
        self.phase_at = at;
        self.period = period;
    }

    pub fn set_gate(&mut self, gate: bool, at: MasterTick, clock: ClockProfile) {
        self.phase = self.phase_at(at, clock);
        self.phase_at = at;
        self.gate = gate;
    }

    pub fn set_level(&mut self, level: u8, at: MasterTick, clock: ClockProfile) {
        if level > self.level {
            self.direction = 1;
            self.phase = 16.0 + f64::from(level);
        } else if level < self.level {
            self.direction = -1;
            self.phase = 15.0 - f64::from(level);
        } else {
            self.phase = self.phase_at(at, clock);
        }
        self.level = level;
        self.phase_at = at;
    }

    pub fn set_snapshot(&mut self, period: u32, level: u8, gate: bool, at: MasterTick) {
        self.period = period;
        self.level = level;
        self.gate = gate;
        self.direction = if level == 0 { 1 } else { -1 };
        self.phase = if self.direction > 0 {
            16.0 + f64::from(level)
        } else {
            15.0 - f64::from(level)
        };
        self.phase_at = at;
    }

    /// The phase is the hardware sequence step plus progress through it; a step lasts
    /// `period + 1` CPU cycles. The level follows the 32-step sequence.
    pub fn set_sequencer(&mut self, step: u8, step_cycles: u32, at: MasterTick) {
        let step = step % 32;
        let fraction = if self.gate {
            (f64::from(step_cycles) / (f64::from(self.period) + 1.0)).min(1.0 - f64::EPSILON)
        } else {
            0.0
        };
        self.phase = f64::from(step) + fraction;
        self.phase_at = at;
        if step < 16 {
            self.direction = -1;
            self.level = 15 - step;
        } else {
            self.direction = 1;
            self.level = step - 16;
        }
    }

    pub fn sample(&self, at: MasterTick, clock: ClockProfile, sample_rate: u32) -> f64 {
        if !self.gate {
            return f64::from(self.level);
        }
        let phase = self.phase_at(at, clock).rem_euclid(32.0);
        let harmonics = harmonic_limit(clock, sample_rate, 32, self.period).min(127);
        triangle_table(harmonics.div_ceil(2)).sample((phase + 0.5) / 32.0)
    }

    fn phase_at(&self, at: MasterTick, clock: ClockProfile) -> f64 {
        if !self.gate {
            return self.phase;
        }
        let elapsed = at.0.saturating_sub(self.phase_at.0) as f64;
        let step_ticks = f64::from(clock.cpu_divisor) * (f64::from(self.period) + 1.0);
        self.phase + elapsed / step_ticks
    }
}
