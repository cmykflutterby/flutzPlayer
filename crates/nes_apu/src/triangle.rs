//! Triangle channel: timer, 32-step sequence, linear counter and length counter.

use crate::length::{LengthCounter, LengthState};

/// Triangle DAC level at each sequencer position.
const SEQUENCE: [u8; 32] = [
    15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
    13, 14, 15,
];

/// Diagnostic view of the triangle channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TriangleState {
    /// The eleven-bit timer period.
    pub period: u16,
    /// Current position in the 32-step sequence.
    pub sequence_position: u8,
    /// CPU cycles elapsed since the timer last reloaded; a sequence step lasts `period + 1`
    /// CPU cycles while gated.
    pub step_cycles: u16,
    /// Four-bit DAC level; it remains at the current sequence value while gated.
    pub output: u8,
    /// The triangle has no volume control; snapshots report its fixed DAC value of 15.
    pub volume: u8,
    /// True while both counters allow the sequencer to advance.
    pub gate: bool,
    pub linear_counter: u8,
    pub linear_counter_reload: u8,
    pub linear_reload_flag: bool,
    pub linear_control: bool,
    pub length: LengthState,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub(crate) struct Triangle {
    period: u16,
    timer: u16,
    sequence_position: u8,
    linear_counter: u8,
    linear_counter_reload: u8,
    linear_reload_flag: bool,
    linear_control: bool,
    length: LengthCounter,
}

impl Triangle {
    pub(crate) fn new() -> Triangle {
        Triangle::default()
    }

    /// Channel state without the published values, which the APU keeps.
    pub(crate) fn snapshot(&self) -> crate::TriangleSnapshot {
        crate::TriangleSnapshot {
            period: self.period,
            timer: self.timer,
            sequence_position: self.sequence_position,
            linear_counter: self.linear_counter,
            linear_counter_reload: self.linear_counter_reload,
            linear_reload_flag: self.linear_reload_flag,
            linear_control: self.linear_control,
            length: self.length.snapshot(),
            published: Default::default(),
        }
    }

    pub(crate) fn from_snapshot(s: &crate::TriangleSnapshot) -> Triangle {
        Triangle {
            period: s.period,
            timer: s.timer,
            sequence_position: s.sequence_position,
            linear_counter: s.linear_counter,
            linear_counter_reload: s.linear_counter_reload,
            linear_reload_flag: s.linear_reload_flag,
            linear_control: s.linear_control,
            length: LengthCounter::from_snapshot(&s.length),
        }
    }

    /// Writes register `index` (0-3) of the channel.
    pub(crate) fn write(&mut self, index: u8, value: u8) {
        match index & 3 {
            0 => {
                self.linear_control = value & 0x80 != 0;
                self.linear_counter_reload = value & 0x7f;
                self.length.write_halt(self.linear_control);
            }
            2 => self.set_period((self.period & 0x0700) | u16::from(value)),
            3 => {
                self.length.load(value >> 3);
                self.set_period((self.period & 0x00ff) | (u16::from(value & 0x07) << 8));
                self.linear_reload_flag = true;
            }
            _ => {}
        }
    }

    fn set_period(&mut self, period: u16) {
        self.period = period;
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.length.set_enabled(enabled);
    }

    pub(crate) fn clock_linear_counter(&mut self) {
        if self.linear_reload_flag {
            self.linear_counter = self.linear_counter_reload;
        } else if self.linear_counter > 0 {
            self.linear_counter -= 1;
        }
        if !self.linear_control {
            self.linear_reload_flag = false;
        }
    }

    pub(crate) fn clock_length(&mut self) {
        self.length.clock();
    }

    pub(crate) fn apply_pending_length(&mut self) {
        self.length.apply_pending();
    }

    /// One CPU cycle of the timer. The DAC holds its sequence value while the counters stop
    /// phase advancement.
    pub(crate) fn clock_timer(&mut self) {
        if self.timer == 0 {
            self.timer = self.period;
            if self.gate() {
                self.sequence_position = self.sequence_position.wrapping_add(1) & 0x1f;
            }
        } else {
            self.timer -= 1;
        }
    }

    pub(crate) fn output(&self) -> u8 {
        SEQUENCE[usize::from(self.sequence_position)]
    }

    pub(crate) fn gate(&self) -> bool {
        self.linear_counter > 0 && self.length.active()
    }

    pub(crate) fn state(&self) -> TriangleState {
        TriangleState {
            period: self.period,
            sequence_position: self.sequence_position,
            step_cycles: self.period.saturating_sub(self.timer),
            output: self.output(),
            volume: 15,
            gate: self.gate(),
            linear_counter: self.linear_counter,
            linear_counter_reload: self.linear_counter_reload,
            linear_reload_flag: self.linear_reload_flag,
            linear_control: self.linear_control,
            length: self.length.state(),
        }
    }
}
