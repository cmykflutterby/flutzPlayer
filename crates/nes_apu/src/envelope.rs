//! Volume envelope shared by the pulse and noise channels.

/// Diagnostic view of an envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct EnvelopeState {
    pub start: bool,
    pub constant_volume: bool,
    pub divider: u8,
    pub decay_level: u8,
    /// The register's four-bit value: the constant volume, and the divider period.
    pub volume: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub(crate) struct Envelope {
    start: bool,
    constant_volume: bool,
    divider: u8,
    decay_level: u8,
    volume: u8,
}

impl Envelope {
    pub(crate) fn snapshot(&self) -> crate::EnvelopeSnapshot {
        crate::EnvelopeSnapshot {
            start: self.start,
            constant_volume: self.constant_volume,
            divider: self.divider,
            decay_level: self.decay_level,
            volume: self.volume,
        }
    }

    pub(crate) fn from_snapshot(s: &crate::EnvelopeSnapshot) -> Envelope {
        Envelope {
            start: s.start,
            constant_volume: s.constant_volume,
            divider: s.divider,
            decay_level: s.decay_level,
            volume: s.volume,
        }
    }

    /// Bits 4 and 0-3 of the channel's first register.
    pub(crate) fn write(&mut self, value: u8) {
        self.constant_volume = value & 0x10 != 0;
        self.volume = value & 0x0f;
    }

    pub(crate) fn restart(&mut self) {
        self.start = true;
    }

    /// Quarter-frame clock. `looped` is the channel's length-counter halt flag.
    pub(crate) fn clock(&mut self, looped: bool) {
        if self.start {
            self.start = false;
            self.decay_level = 15;
            self.divider = self.volume;
        } else if self.divider == 0 {
            self.divider = self.volume;
            if self.decay_level > 0 {
                self.decay_level -= 1;
            } else if looped {
                self.decay_level = 15;
            }
        } else {
            self.divider -= 1;
        }
    }

    /// Volume before length-counter and sweep gating.
    pub(crate) fn output(&self) -> u8 {
        if self.constant_volume {
            self.volume
        } else {
            self.decay_level
        }
    }

    pub(crate) fn state(&self) -> EnvelopeState {
        EnvelopeState {
            start: self.start,
            constant_volume: self.constant_volume,
            divider: self.divider,
            decay_level: self.decay_level,
            volume: self.volume,
        }
    }
}
