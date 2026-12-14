use nes_render_common::StepSynth;

#[derive(Clone, Debug, Default)]
pub(crate) struct Noise {
    bit: bool,
    volume: u8,
    gate: bool,
    target: f64,
    synth: StepSynth,
}

impl Noise {
    pub fn set_volume(&mut self, volume: u8, phase: usize) {
        self.volume = volume;
        self.update_target(phase);
    }

    pub fn set_gate(&mut self, gate: bool, phase: usize) {
        self.gate = gate;
        self.update_target(phase);
    }

    pub fn set_bit(&mut self, bit: bool, phase: usize) {
        self.bit = bit;
        self.update_target(phase);
    }

    pub fn set_snapshot(&mut self, bit: bool, volume: u8, gate: bool) {
        self.bit = bit;
        self.volume = volume;
        self.gate = gate;
        self.target = self.target();
        self.synth.settle(self.target);
    }

    pub fn sample(&mut self) -> f64 {
        self.synth.next()
    }

    fn target(&self) -> f64 {
        if self.bit && self.gate {
            f64::from(self.volume)
        } else {
            0.0
        }
    }

    fn update_target(&mut self, phase: usize) {
        let target = self.target();
        let delta = target - self.target;
        self.target = target;
        self.synth.add_step(phase as f64, delta);
    }
}
