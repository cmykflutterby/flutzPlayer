//! Per-step stem gains for the Enhanced renderer. Hand-tuning starts here: edit
//! [`ChannelGains::DEFAULT`] or pass custom gains to [`crate::EnhancedRenderer::with_gains`].
//!
//! Each gain is the output amplitude contributed by one DAC step of that channel; a stem sample
//! is `generator_level * gain`. Stems are summed linearly downstream.

/// Linear per-step gains for the four base-APU channel kinds. Both pulse channels share `pulse`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChannelGains {
    pub pulse: f64,
    pub triangle: f64,
    pub noise: f64,
    pub dmc: f64,
}

impl ChannelGains {
    /// Default balance, matched to the console's nonlinear mixer:
    /// 1. Each channel's solo full-scale level under the NESdev nonlinear formulas, divided by its
    ///    step count (pulse and noise at volume 15, triangle at 15, DMC at 127):
    ///    pulse `95.88/(8128/15+100)/15` = 0.0099585,
    ///    triangle `159.79/(8227/15+100)/15` = 0.0164275,
    ///    noise `159.79/(12241/15+100)/15` = 0.0116287,
    ///    DMC `159.79/(22638/127+100)/127` = 0.0045218.
    /// 2. All four scaled by one headroom factor, 0.772877, so every channel at maximum sums to the
    ///    nonlinear mixer's maximum (about 1.0) instead of 1.294.
    ///
    /// Every channel therefore sits about 2.24 dB below its solo Authentic level, keeping the
    /// Authentic channel balance.
    pub const DEFAULT: ChannelGains = ChannelGains {
        pulse: 0.0076967,
        triangle: 0.0126964,
        noise: 0.0089875,
        dmc: 0.0034948,
    };

    /// NESdev's linear mixer approximation. Triangle and noise sit about 3.5 and 5.2 dB lower
    /// relative to pulse than in [`ChannelGains::DEFAULT`].
    pub const NESDEV_LINEAR: ChannelGains = ChannelGains {
        pulse: 0.00752,
        triangle: 0.00851,
        noise: 0.00494,
        dmc: 0.00335,
    };

    pub(crate) fn is_valid(&self) -> bool {
        [self.pulse, self.triangle, self.noise, self.dmc]
            .iter()
            .all(|gain| gain.is_finite() && *gain >= 0.0)
    }
}

impl Default for ChannelGains {
    fn default() -> Self {
        Self::DEFAULT
    }
}
