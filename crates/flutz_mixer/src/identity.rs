//! Source-neutral strip identity.
//!
//! The mixer never interprets identity for mixing: gains, smart mix, normalization and effects
//! are keyed by [`StripId`] only. Identity tells hosts what a strip represents. Like MIDI
//! programs, chip channels are identified by number only; hosts derive display names from the
//! source that owns them.

use flutz_core::{SoundFontId, StripId};

/// What a mixer strip represents.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MixerStripIdentity {
    /// A SoundFont-rendered MIDI channel/program stem.
    Midi {
        strip_id: StripId,
        soundfont_id: SoundFontId,
        midi_channel: u8,
        midi_program: u8,
        is_percussion: bool,
    },
    /// One channel of a sound chip. Carries no SoundFont, program, percussion or name data; the
    /// chip's own channel descriptors provide display names.
    ChipChannel {
        strip_id: StripId,
        /// Chip number as defined by the source format (for NSF/FNS, the FNS chip ID).
        chip_id: u8,
        /// Zero-based channel index within the chip.
        channel_index: u8,
    },
}

impl MixerStripIdentity {
    pub fn strip_id(&self) -> StripId {
        match self {
            MixerStripIdentity::Midi { strip_id, .. }
            | MixerStripIdentity::ChipChannel { strip_id, .. } => *strip_id,
        }
    }

    pub fn is_midi(&self) -> bool {
        matches!(self, MixerStripIdentity::Midi { .. })
    }
}
