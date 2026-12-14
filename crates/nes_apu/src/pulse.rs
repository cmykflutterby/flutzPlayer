//! Pulse channel: timer, eight-step duty sequencer, envelope, sweep and length counter.

use crate::envelope::{Envelope, EnvelopeState};
use crate::length::{LengthCounter, LengthState};
use crate::sweep::Sweep;

/// Sequencer output per duty setting. The sequencer steps downwards through each row.
const DUTY: [[u8; 8]; 4] = [
    [0, 0, 0, 0, 0, 0, 0, 1],
    [0, 0, 0, 0, 0, 0, 1, 1],
    [0, 0, 0, 0, 1, 1, 1, 1],
    [1, 1, 1, 1, 1, 1, 0, 0],
];

/// Diagnostic view of a pulse channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PulseState {
    pub duty: u8,
    pub sequence_position: u8,
    /// CPU cycles elapsed since the sequencer entered `sequence_position`; a step lasts
    /// `2 * (period + 1)` CPU cycles.
    pub step_cycles: u16,
    /// The eleven-bit timer period.
    pub period: u16,
    pub sweep_enabled: bool,
    pub sweep_negate: bool,
    /// Sweep divider reload value: the register's period plus one, 0 before the first write.
    pub sweep_divider_period: u8,
    pub sweep_shift: u8,
    /// Four-bit DAC level after every gate.
    pub output: u8,
    /// Envelope output (constant volume or decay level) before gating.
    pub volume: u8,
    /// True while the length counter and sweep unit let the channel sound.
    pub gate: bool,
    pub length: LengthState,
    pub envelope: EnvelopeState,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Pulse {
    /// Pulse 1 negates the sweep change in ones' complement.
    ones_complement: bool,
    duty: u8,
    sequence_position: u8,
    period: u16,
    /// Timer reload in CPU cycles minus one. It is 0 until the first period write, so the
    /// sequencer steps every CPU cycle until then (Mesen 2 power-on state).
    timer_reload: u16,
    timer: u16,
    envelope: Envelope,
    length: LengthCounter,
    sweep: Sweep,
}

impl Pulse {
    pub(crate) fn new(ones_complement: bool) -> Pulse {
        Pulse {
            ones_complement,
            duty: 0,
            sequence_position: 0,
            period: 0,
            timer_reload: 0,
            timer: 0,
            envelope: Envelope::default(),
            length: LengthCounter::default(),
            sweep: Sweep::default(),
        }
    }

    /// Channel state without the published values, which the APU keeps.
    pub(crate) fn snapshot(&self) -> crate::PulseSnapshot {
        crate::PulseSnapshot {
            duty: self.duty,
            sequence_position: self.sequence_position,
            period: self.period,
            timer_reload: self.timer_reload,
            timer: self.timer,
            envelope: self.envelope.snapshot(),
            length: self.length.snapshot(),
            sweep: self.sweep.snapshot(),
            published: Default::default(),
        }
    }

    pub(crate) fn restore_snapshot(&mut self, s: &crate::PulseSnapshot) {
        self.duty = s.duty;
        self.sequence_position = s.sequence_position;
        self.period = s.period;
        self.timer_reload = s.timer_reload;
        self.timer = s.timer;
        self.envelope = Envelope::from_snapshot(&s.envelope);
        self.length = LengthCounter::from_snapshot(&s.length);
        self.sweep = Sweep::from_snapshot(&s.sweep);
    }

    fn set_period(&mut self, period: u16) {
        self.period = period;
        self.timer_reload = period * 2 + 1;
        self.sweep.update_target(period, self.ones_complement);
    }

    /// Writes register `index` (0-3) of the channel.
    pub(crate) fn write(&mut self, index: u8, value: u8) {
        match index & 3 {
            0 => {
                self.length.write_halt(value & 0x20 != 0);
                self.envelope.write(value);
                self.duty = value >> 6;
            }
            1 => self.sweep.write(value, self.period, self.ones_complement),
            2 => self.set_period((self.period & 0x0700) | u16::from(value)),
            _ => {
                self.length.load(value >> 3);
                self.set_period((self.period & 0x00ff) | (u16::from(value & 0x07) << 8));
                self.sequence_position = 0;
                self.envelope.restart();
            }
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

    pub(crate) fn clock_sweep(&mut self) {
        if let Some(period) = self.sweep.clock(self.period) {
            self.set_period(period);
        }
    }

    pub(crate) fn apply_pending_length(&mut self) {
        self.length.apply_pending();
    }

    /// One CPU cycle of the timer.
    pub(crate) fn clock_timer(&mut self) {
        if self.timer == 0 {
            self.timer = self.timer_reload;
            self.sequence_position = self.sequence_position.wrapping_sub(1) & 7;
        } else {
            self.timer -= 1;
        }
    }

    /// DAC level: the envelope volume, gated by the sequencer, the sweep unit and the length
    /// counter. The gates are combinational, so a change in any of them shows at once.
    pub(crate) fn output(&self) -> u8 {
        if self.gate() {
            DUTY[usize::from(self.duty)][usize::from(self.sequence_position)]
                * self.envelope.output()
        } else {
            0
        }
    }

    /// Envelope volume before gating.
    pub(crate) fn volume(&self) -> u8 {
        self.envelope.output()
    }

    /// True while the length counter and sweep unit let the channel sound.
    pub(crate) fn gate(&self) -> bool {
        self.length.active() && !self.sweep.mutes(self.period)
    }

    pub(crate) fn state(&self) -> PulseState {
        PulseState {
            duty: self.duty,
            sequence_position: self.sequence_position,
            step_cycles: self.timer_reload.saturating_sub(self.timer),
            period: self.period,
            sweep_enabled: self.sweep.enabled,
            sweep_negate: self.sweep.negate,
            sweep_divider_period: self.sweep.divider_period,
            sweep_shift: self.sweep.shift,
            output: self.output(),
            volume: self.volume(),
            gate: self.gate(),
            length: self.length.state(),
            envelope: self.envelope.state(),
        }
    }
}
