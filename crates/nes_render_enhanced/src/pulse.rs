use nes_hardware::{ClockProfile, MasterTick};

use crate::wavetables::{harmonic_limit, pulse_table};

/// APU duty settings 0-3 as sixteenths of a period: 12.5%, 25%, 50% and 75%.
const DUTY_SIXTEENTHS: [u8; 4] = [2, 4, 8, 12];

#[derive(Clone, Debug)]
pub(crate) struct Pulse {
    period: u32,
    volume: u8,
    duty: u8,
    gate: bool,
    phase: f64,
    phase_at: MasterTick,
}

impl Default for Pulse {
    fn default() -> Self {
        Self {
            period: 0,
            volume: 0,
            duty: 0,
            gate: false,
            phase: 0.0,
            phase_at: MasterTick::ZERO,
        }
    }
}

impl Pulse {
    pub fn set_period(&mut self, period: u32, at: MasterTick, clock: ClockProfile) {
        self.phase = self.phase_at(at, clock);
        self.phase_at = at;
        self.period = period;
    }

    pub fn set_phase_reset(&mut self, at: MasterTick) {
        self.phase = 0.0;
        self.phase_at = at;
    }

    pub fn set_volume(&mut self, volume: u8) {
        self.volume = volume;
    }

    pub fn set_duty(&mut self, duty: u8) {
        self.duty = duty;
    }

    pub fn set_gate(&mut self, gate: bool) {
        self.gate = gate;
    }

    pub fn set_snapshot(&mut self, period: u32, volume: u8, gate: bool, duty: u8, at: MasterTick) {
        self.period = period;
        self.volume = volume;
        self.gate = gate;
        self.duty = duty;
        self.phase = 0.0;
        self.phase_at = at;
    }

    /// Hardware step `n` is `(8 - n) % 8` steps after a phase reset; a step lasts
    /// `2 * (period + 1)` CPU cycles.
    pub fn set_sequencer(&mut self, step: u8, step_cycles: u32, at: MasterTick) {
        let steps_since_reset = f64::from((8 - step % 8) % 8);
        let step_length = 2.0 * (f64::from(self.period) + 1.0);
        let fraction = (f64::from(step_cycles) / step_length).min(1.0 - f64::EPSILON);
        self.phase = (steps_since_reset + fraction) / 8.0;
        self.phase_at = at;
    }

    pub fn sample(&self, at: MasterTick, clock: ClockProfile, sample_rate: u32) -> f64 {
        if !self.gate || self.volume == 0 {
            return 0.0;
        }

        let phase = self.phase_at(at, clock);
        let duty = DUTY_SIXTEENTHS[usize::from(self.duty)];
        let start = if self.duty == 3 { 0.375 } else { 0.125 };
        let harmonics = harmonic_limit(clock, sample_rate, 16, self.period);
        let centre = start + f64::from(duty) / 32.0;
        pulse_table(duty, harmonics).sample(phase - centre) * f64::from(self.volume)
    }

    fn phase_at(&self, at: MasterTick, clock: ClockProfile) -> f64 {
        let elapsed = at.0.saturating_sub(self.phase_at.0) as f64;
        let period_ticks = f64::from(clock.cpu_divisor) * 16.0 * (f64::from(self.period) + 1.0);
        (self.phase + elapsed / period_ticks).fract()
    }
}
