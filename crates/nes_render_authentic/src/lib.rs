//! Authentic (stepped) NES audio renderer.

mod chips;
mod filters;
mod levels;
mod mix;
mod render;

pub use filters::{BoardFilter, BoardProfile};
pub use levels::ApuLevels;
pub use mix::{ApuMixer, ChannelControl};
pub use nes_hardware::ApuGeneratorState;
#[cfg(feature = "vrc6")]
pub use nes_render_common::{vrc6_mixe_gain, VRC6_REFERENCE_RMS_CHIP};
pub use nes_render_common::{StepKernel, StepSynth, KERNEL_PHASES, KERNEL_TAPS};
pub use render::AuthenticRenderer;

use nes_hardware::{ChannelId, EventOrderError};

#[derive(Clone, Debug, PartialEq)]
pub enum RenderError {
    UnsupportedChannel(ChannelId),
    UnsupportedEvent(ChannelId),
    InvalidLevel { channel: ChannelId, level: u16 },
    InvalidVolume,
    InvalidMixGain,
    InvalidSampleRate,
    InvalidGeneratorState,
    TimelineOverflow,
    EventOrder(EventOrderError),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedChannel(channel) => write!(f, "unsupported channel {channel}"),
            Self::UnsupportedEvent(channel) => {
                write!(
                    f,
                    "resync accepts only snapshot events at the resync tick ({channel})"
                )
            }
            Self::InvalidLevel { channel, level } => {
                write!(f, "invalid DAC level {level} for {channel}")
            }
            Self::InvalidVolume => f.write_str("volume must be finite and in [0, 2.5]"),
            Self::InvalidMixGain => f.write_str("mixe gains must be finite and non-negative"),
            Self::InvalidSampleRate => f.write_str("sample rate must be nonzero"),
            Self::InvalidGeneratorState => {
                f.write_str("APU generator frequency is not representable as an exact ratio")
            }
            Self::TimelineOverflow => f.write_str("sample timeline exceeds u64"),
            Self::EventOrder(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RenderError {}
