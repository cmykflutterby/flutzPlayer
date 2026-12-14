use std::f64::consts::TAU;

use crate::RenderError;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoardProfile {
    #[default]
    Famicom,
    Nes001,
    Raw,
}

/// Board output stages, clocked once per reconstructed device sample.
#[derive(Clone, Debug)]
pub struct BoardFilter {
    profile: BoardProfile,
    high_pass: f64,
    low_pass: f64,
    previous_input: f64,
    high_output: f64,
    low_output: f64,
}

impl BoardFilter {
    pub fn new(profile: BoardProfile, sample_rate: u32) -> Result<Self, RenderError> {
        if sample_rate == 0 {
            return Err(RenderError::InvalidSampleRate);
        }
        let dt = 1.0 / f64::from(sample_rate);
        let cutoff = match profile {
            BoardProfile::Famicom => 37.0,
            BoardProfile::Nes001 => 90.0,
            BoardProfile::Raw => 1.0,
        };
        let rc = 1.0 / (TAU * cutoff);
        let low_rc = 1.0 / (TAU * 14_000.0);
        Ok(Self {
            profile,
            high_pass: rc / (rc + dt),
            low_pass: dt / (low_rc + dt),
            previous_input: 0.0,
            high_output: 0.0,
            low_output: 0.0,
        })
    }

    /// Sets the filter state of a steady `input`, so the next sample of that level has no
    /// transient: the high-pass has fully decayed and the low-pass has followed it.
    pub fn settle(&mut self, input: f64) {
        self.previous_input = input;
        self.high_output = 0.0;
        self.low_output = 0.0;
    }

    pub fn process(&mut self, input: f64) -> f64 {
        if self.profile == BoardProfile::Raw {
            return input;
        }
        self.high_output = self.high_pass * (self.high_output + input - self.previous_input);
        self.previous_input = input;
        if self.profile == BoardProfile::Famicom {
            self.high_output
        } else {
            self.low_output += self.low_pass * (self.high_output - self.low_output);
            self.low_output
        }
    }
}
