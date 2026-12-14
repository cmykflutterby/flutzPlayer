//! Noise channel: timer, 15-bit shift register, envelope and length counter.

use nes_hardware::Region;

use crate::envelope::{Envelope, EnvelopeState};
use crate::length::{LengthCounter, LengthState};

const NTSC_PERIODS: [u16; 16] = [
    4, 8, 16, 32, 64, 96, 128, 160, 202, 254, 380, 508, 762, 1016, 2034, 4068,
];
const PAL_PERIODS: [u16; 16] = [
    4, 8, 14, 30, 60, 88, 118, 148, 188, 236, 354, 472, 708, 944, 1890, 3778,
];

/// Diagnostic view of the noise channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct NoiseState {
    /// Timer reload value in Mesen's units (region table value minus one).
    pub period: u16,
    /// Current 15-bit noise shift-register state.
    pub shift_register: u16,
    pub short_mode: bool,
    pub output: u8,
    /// Envelope output before length and shift-register gating.
    pub volume: u8,
    /// True while the length counter is nonzero.
    pub gate: bool,
    pub length: LengthState,
    pub envelope: EnvelopeState,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Noise {
    region: Region,
    period: u16,
    timer: u16,
    shift_register: u16,
    short_mode: bool,
    envelope: Envelope,
    length: LengthCounter,
}

impl Noise {
    pub(crate) fn new(region: Region) -> Noise {
        Noise {
            region,
            period: period_table(region)[0] - 1,
            timer: 0,
            shift_register: 0,
            short_mode: false,
            envelope: Envelope::default(),
            length: LengthCounter::default(),
        }
    }

    /// Channel state without the published values, which the APU keeps.
    pub(crate) fn snapshot(&self) -> crate::NoiseSnapshot {
        crate::NoiseSnapshot {
            period: self.period,
            timer: self.timer,
            shift_register: self.shift_register,
            short_mode: self.short_mode,
            envelope: self.envelope.snapshot(),
            length: self.length.snapshot(),
            published: Default::default(),
        }
    }

    pub(crate) fn restore_snapshot(&mut self, s: &crate::NoiseSnapshot) {
        self.period = s.period;
        self.timer = s.timer;
        self.shift_register = s.shift_register;
        self.short_mode = s.short_mode;
        self.envelope = Envelope::from_snapshot(&s.envelope);
        self.length = LengthCounter::from_snapshot(&s.length);
    }

    /// Writes register `index` (0-3) of the channel.
    pub(crate) fn write(&mut self, index: u8, value: u8) {
        match index & 3 {
            0 => {
                self.length.write_halt(value & 0x20 != 0);
                self.envelope.write(value);
            }
            2 => {
                self.period = period_table(self.region)[usize::from(value & 0x0f)] - 1;
                self.short_mode = value & 0x80 != 0;
            }
            3 => {
                self.length.load(value >> 3);
                self.envelope.restart();
            }
            _ => {}
        }
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.length.set_enabled(enabled);
    }

    pub(crate) fn clock_envelope(&mut self) {
        self.envelope.clock(self.length.halt());
    }

    pub(crate) fn clock_length(&mut self) {
        self.length.clock();
    }

    pub(crate) fn apply_pending_length(&mut self) {
        self.length.apply_pending();
    }

    /// One CPU cycle of the timer.
    pub(crate) fn clock_timer(&mut self) {
        if self.timer == 0 {
            self.timer = self.period;
            self.clock_shift_register();
        } else {
            self.timer -= 1;
        }
    }

    fn clock_shift_register(&mut self) {
        if self.shift_register == 0 {
            self.shift_register = 0x4000;
            return;
        }
        let tap = if self.short_mode { 6 } else { 1 };
        let feedback = (self.shift_register ^ (self.shift_register >> tap)) & 1;
        self.shift_register = (self.shift_register >> 1) | (feedback << 14);
    }

    pub(crate) fn output(&self) -> u8 {
        if self.gate() && self.shift_register & 1 == 0 {
            self.envelope.output()
        } else {
            0
        }
    }

    pub(crate) fn volume(&self) -> u8 {
        self.envelope.output()
    }

    pub(crate) fn gate(&self) -> bool {
        self.length.active()
    }

    pub(crate) fn state(&self) -> NoiseState {
        NoiseState {
            period: self.period,
            shift_register: self.shift_register,
            short_mode: self.short_mode,
            output: self.output(),
            volume: self.volume(),
            gate: self.gate(),
            length: self.length.state(),
            envelope: self.envelope.state(),
        }
    }
}

fn period_table(region: Region) -> &'static [u16; 16] {
    match region {
        Region::Ntsc => &NTSC_PERIODS,
        Region::Pal => &PAL_PERIODS,
    }
}
