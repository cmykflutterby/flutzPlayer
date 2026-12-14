use nes_hardware::{ClockProfile, MasterTick};

#[derive(Clone, Debug)]
pub(crate) struct Dmc {
    start_level: f64,
    target_level: f64,
    start_at: MasterTick,
    duration_ticks: u64,
}

impl Default for Dmc {
    fn default() -> Self {
        Self {
            start_level: 0.0,
            target_level: 0.0,
            start_at: MasterTick::ZERO,
            duration_ticks: 1,
        }
    }
}

impl Dmc {
    pub fn set_period(&mut self, period: u32, at: MasterTick, clock: ClockProfile) {
        self.start_level = self.value_at(at);
        self.target_level = self.start_level;
        self.start_at = at;
        self.duration_ticks = u64::from(clock.cpu_divisor) * (u64::from(period).saturating_add(1));
    }

    pub fn set_level(&mut self, level: u8, at: MasterTick) {
        self.start_level = self.value_at(at);
        self.target_level = f64::from(level);
        self.start_at = at;
    }

    pub fn set_snapshot(&mut self, level: u8, period: u32, at: MasterTick, clock: ClockProfile) {
        self.start_level = f64::from(level);
        self.target_level = self.start_level;
        self.start_at = at;
        self.duration_ticks = u64::from(clock.cpu_divisor) * (u64::from(period).saturating_add(1));
    }

    pub fn sample(&self, at: MasterTick) -> f64 {
        self.value_at(at)
    }

    fn value_at(&self, at: MasterTick) -> f64 {
        let elapsed = at.0.saturating_sub(self.start_at.0);
        let fraction = (elapsed as f64 / self.duration_ticks as f64).clamp(0.0, 1.0);
        self.start_level + (self.target_level - self.start_level) * fraction
    }
}
