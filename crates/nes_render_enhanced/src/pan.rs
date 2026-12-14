//! Default stereo positions for Enhanced stems. Hand-tuning starts here: edit
//! [`PanLayout::SPREAD`].
//!
//! Positions run from -1.0 (left) through 0.0 (centre) to 1.0 (right), one per hardware channel in
//! [`ChannelId`] order, under NSFPlay's linear balance law: left gain `1 - p`, right gain `1 + p`.
//! They are mixer defaults only: stems stay mono and the host's mixer applies them. A host with a
//! sine/cosine (constant-power) pan control converts each position with
//! [`constant_power_position`] to keep the same left/right ratio. Authentic output is mono, so
//! hosts use [`PanLayout::CENTER`] there.

use nes_hardware::{ChannelId, ChipId};

/// One stereo position per channel of every chip, sized by [`ChipId::channel_count`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanLayout {
    pub apu: [f64; 5],
    pub vrc6: [f64; 3],
    pub vrc7: [f64; 6],
    pub fds: [f64; 1],
    pub mmc5: [f64; 3],
    pub n163: [f64; 8],
    pub s5b: [f64; 3],
}

/// NSFPlay pan units: 128 steps from centre to one side.
const S: f64 = 1.0 / 128.0;

impl PanLayout {
    /// Rough equivalent of NSFPlay's mixer "Spread Pan" preset: each value is NSFPlay's offset
    /// from its centre (128) divided by 128. Pairs of like channels sit mirrored left and right;
    /// bass and percussion stay near centre.
    pub const SPREAD: PanLayout = PanLayout {
        // Pulse 1, Pulse 2, Triangle, Noise, DMC.
        apu: [-64.0 * S, 64.0 * S, -10.0 * S, 10.0 * S, -6.0 * S],
        // Pulse 1, Pulse 2, Saw.
        vrc6: [-90.0 * S, 90.0 * S, 10.0 * S],
        // FM 0-5.
        vrc7: [
            -30.0 * S,
            30.0 * S,
            -70.0 * S,
            70.0 * S,
            -90.0 * S,
            90.0 * S,
        ],
        // Wave.
        fds: [8.0 * S],
        // Pulse 1, Pulse 2, PCM.
        mmc5: [-80.0 * S, 80.0 * S, 6.0 * S],
        // Waves 0-7.
        n163: [
            -20.0 * S,
            20.0 * S,
            -40.0 * S,
            40.0 * S,
            -75.0 * S,
            75.0 * S,
            -99.0 * S,
            99.0 * S,
        ],
        // Tones A, B, C.
        s5b: [-70.0 * S, 70.0 * S, 15.0 * S],
    };

    /// Every channel centred.
    pub const CENTER: PanLayout = PanLayout {
        apu: [0.0; 5],
        vrc6: [0.0; 3],
        vrc7: [0.0; 6],
        fds: [0.0; 1],
        mmc5: [0.0; 3],
        n163: [0.0; 8],
        s5b: [0.0; 3],
    };

    /// Position for `channel`, or `None` when its index is outside the chip's channel count.
    pub fn pan(&self, channel: ChannelId) -> Option<f64> {
        self.chip(channel.chip)
            .get(usize::from(channel.index))
            .copied()
    }

    /// All positions for one chip, in channel-index order.
    pub fn chip(&self, chip: ChipId) -> &[f64] {
        match chip {
            ChipId::Apu => &self.apu,
            ChipId::Vrc6 => &self.vrc6,
            ChipId::Vrc7 => &self.vrc7,
            ChipId::Fds => &self.fds,
            ChipId::Mmc5 => &self.mmc5,
            ChipId::N163 => &self.n163,
            ChipId::S5b => &self.s5b,
        }
    }

    /// True when every position is finite and within -1.0..=1.0.
    pub fn is_valid(&self) -> bool {
        ChipId::ALL
            .iter()
            .flat_map(|&chip| self.chip(chip))
            .all(|pan| pan.is_finite() && (-1.0..=1.0).contains(pan))
    }
}

/// Converts a linear-balance position to the position with the same left/right gain ratio under a
/// sine/cosine pan law (left `cos(θ)`, right `sin(θ)`, `θ = π/4 · (q + 1)`). Centre and the hard
/// edges are unchanged. The constant-power result is `sqrt(1 + p²)` quieter than NSFPlay's linear
/// gains (about 1 dB at ±0.5), because constant power keeps loudness level across the field.
pub fn constant_power_position(position: f64) -> f64 {
    let p = position.clamp(-1.0, 1.0);
    (1.0 + p).atan2(1.0 - p) / std::f64::consts::FRAC_PI_4 - 1.0
}

impl Default for PanLayout {
    fn default() -> Self {
        Self::SPREAD
    }
}
