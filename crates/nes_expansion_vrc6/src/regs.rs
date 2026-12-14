//! VRC6 sound register decoding.

/// Register-programmed state for one VRC6 pulse channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PulseRegisters {
    pub volume: u8,
    pub duty: u8,
    pub ignore_duty: bool,
    pub period: u16,
    pub enabled: bool,
}

/// Register-programmed state for the VRC6 saw channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SawRegisters {
    pub accumulator_rate: u8,
    pub period: u16,
    pub enabled: bool,
}

/// Decoded VRC6 audio registers. Timers, sequencers and DAC output are owned by the channel
/// state machines, not by this register file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Vrc6Registers {
    pub pulses: [PulseRegisters; 2],
    pub saw: SawRegisters,
    /// Divider period right shift selected by `$9003`: 0, 4, or 8.
    pub frequency_shift: u8,
    pub halt_audio: bool,
}

impl Vrc6Registers {
    /// Applies a write to one of the nine VRC6 audio registers.
    ///
    /// Returns `true` when the address is decoded. Mapper register mirroring is handled by the
    /// mapper adapter, leaving this audio device with canonical NSF register addresses.
    pub fn write_register(&mut self, address: u16, value: u8) -> bool {
        match address {
            0x9000 | 0xa000 => {
                let pulse = if address == 0x9000 { 0 } else { 1 };
                self.pulses[pulse].volume = value & 0x0f;
                self.pulses[pulse].duty = (value >> 4) & 0x07;
                self.pulses[pulse].ignore_duty = value & 0x80 != 0;
            }
            0x9001 | 0xa001 => {
                let pulse = if address == 0x9001 { 0 } else { 1 };
                self.pulses[pulse].period = (self.pulses[pulse].period & 0x0f00) | u16::from(value);
            }
            0x9002 | 0xa002 => {
                let pulse = if address == 0x9002 { 0 } else { 1 };
                self.pulses[pulse].period =
                    (self.pulses[pulse].period & 0x00ff) | (u16::from(value & 0x0f) << 8);
                self.pulses[pulse].enabled = value & 0x80 != 0;
            }
            0x9003 => {
                self.frequency_shift = if value & 0x04 != 0 {
                    8
                } else if value & 0x02 != 0 {
                    4
                } else {
                    0
                };
                self.halt_audio = value & 0x01 != 0;
            }
            0xb000 => self.saw.accumulator_rate = value & 0x3f,
            0xb001 => {
                self.saw.period = (self.saw.period & 0x0f00) | u16::from(value);
            }
            0xb002 => {
                self.saw.period = (self.saw.period & 0x00ff) | (u16::from(value & 0x0f) << 8);
                self.saw.enabled = value & 0x80 != 0;
            }
            _ => return false,
        }
        true
    }

    /// The VRC6 audio registers are write-only. `None` means the caller must preserve open bus.
    pub fn read_register(&self, _address: u16) -> Option<u8> {
        None
    }
}
