//! Enhanced base-APU renderer: band-limited pulse/triangle, reconstructed noise and smooth DMC.

#[cfg(feature = "vrc6")]
mod chips;
mod dmc;
mod gains;
mod noise;
mod pan;
mod pulse;
mod stems;
mod triangle;
mod wavetables;

pub use gains::ChannelGains;
pub use nes_hardware::ApuGeneratorState;
#[cfg(feature = "vrc6")]
pub use nes_hardware::Vrc6GeneratorState;
pub use pan::{constant_power_position, PanLayout};
pub use stems::{ChannelBuffer, EnhancedRenderer, SequencerPosition, SequencerPositions};

use nes_hardware::{ChannelId, EventOrderError};

#[derive(Clone, Debug, PartialEq)]
pub enum RenderError {
    UnsupportedChannel(ChannelId),
    InvalidEvent { channel: ChannelId },
    InvalidLevel { channel: ChannelId, level: u16 },
    InvalidVolume { channel: ChannelId, volume: u8 },
    InvalidDuty { channel: ChannelId, duty: u8 },
    InvalidSampleRate,
    InvalidGain,
    InvalidGeneratorState,
    InvalidSequencerPosition,
    TimelineOverflow,
    EventOrder(EventOrderError),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedChannel(channel) => write!(f, "unsupported channel {channel}"),
            Self::InvalidEvent { channel } => {
                write!(f, "unsupported event for channel {channel}")
            }
            Self::InvalidLevel { channel, level } => {
                write!(f, "invalid DAC level {level} for {channel}")
            }
            Self::InvalidVolume { channel, volume } => {
                write!(f, "invalid volume {volume} for {channel}")
            }
            Self::InvalidDuty { channel, duty } => {
                write!(f, "invalid pulse duty {duty} for {channel}")
            }
            Self::InvalidSampleRate => f.write_str("sample rate must be nonzero"),
            Self::InvalidGain => f.write_str("channel gains must be finite and non-negative"),
            Self::InvalidGeneratorState => {
                f.write_str("APU generator frequency is not representable as an exact ratio")
            }
            Self::InvalidSequencerPosition => {
                f.write_str("pulse steps must be 0-7 and the triangle step 0-31")
            }
            Self::TimelineOverflow => f.write_str("sample timeline exceeds u64"),
            Self::EventOrder(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RenderError {}
