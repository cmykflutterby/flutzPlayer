use nes_hardware::TimedAudioEvent;

use crate::{ApuLevels, RenderError};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChannelControl {
    volume: f64,
    muted: bool,
    solo: bool,
}

impl Default for ChannelControl {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            solo: false,
        }
    }
}

impl ChannelControl {
    pub fn new(volume: f64, muted: bool, solo: bool) -> Result<Self, RenderError> {
        if !volume.is_finite() || !(0.0..=2.5).contains(&volume) {
            return Err(RenderError::InvalidVolume);
        }
        Ok(Self {
            volume,
            muted,
            solo,
        })
    }

    /// Level multiplier for this channel when `any_solo` is true for its group.
    pub(crate) fn gain(&self, any_solo: bool) -> f64 {
        if self.muted || (any_solo && !self.solo) {
            0.0
        } else {
            self.volume
        }
    }

    pub(crate) fn solo(&self) -> bool {
        self.solo
    }
}

/// Base 2A03 nonlinear DAC mixer. Gains and isolation act before the nonlinear formula.
/// The output is recomputed only when a level, control or gain changes.
#[derive(Clone, Debug)]
pub struct ApuMixer {
    levels: ApuLevels,
    controls: [ChannelControl; 5],
    pulse_gain: f64,
    tnd_gain: f64,
    output: f64,
}

impl Default for ApuMixer {
    fn default() -> Self {
        Self {
            levels: ApuLevels::default(),
            controls: [ChannelControl::default(); 5],
            pulse_gain: 1.0,
            tnd_gain: 1.0,
            output: 0.0,
        }
    }
}

impl ApuMixer {
    pub fn with_controls(controls: [ChannelControl; 5]) -> Self {
        let mut mixer = Self {
            controls,
            ..Self::default()
        };
        mixer.refresh();
        mixer
    }

    pub fn set_channel_controls(&mut self, controls: [ChannelControl; 5]) {
        self.controls = controls;
        self.refresh();
    }

    pub fn set_mixe_gains(&mut self, pulse: f64, tnd: f64) -> Result<(), RenderError> {
        if !pulse.is_finite() || pulse < 0.0 || !tnd.is_finite() || tnd < 0.0 {
            return Err(RenderError::InvalidMixGain);
        }
        self.pulse_gain = pulse;
        self.tnd_gain = tnd;
        self.refresh();
        Ok(())
    }

    pub fn consume(&mut self, event: &TimedAudioEvent) -> Result<(), RenderError> {
        let before = self.levels;
        self.levels.consume(event)?;
        if self.levels != before {
            self.refresh();
        }
        Ok(())
    }

    pub fn levels(&self) -> ApuLevels {
        self.levels
    }

    pub fn output(&self) -> f64 {
        self.output
    }

    fn refresh(&mut self) {
        let any_solo = self.controls.iter().any(ChannelControl::solo);
        let levels: [f64; 5] = std::array::from_fn(|index| {
            f64::from(self.levels.values()[index]) * self.controls[index].gain(any_solo)
        });
        let pulse = levels[0] + levels[1];
        let tnd = levels[2] / 8227.0 + levels[3] / 12241.0 + levels[4] / 22638.0;
        let pulse = if pulse == 0.0 {
            0.0
        } else {
            95.88 / (8128.0 / pulse + 100.0)
        };
        let tnd = if tnd == 0.0 {
            0.0
        } else {
            159.79 / (1.0 / tnd + 100.0)
        };
        self.output = pulse * self.pulse_gain + tnd * self.tnd_gain;
    }
}
