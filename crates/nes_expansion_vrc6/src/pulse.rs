//! VRC6 pulse divider and duty sequencer.

use crate::PulseRegisters;

/// One VRC6 pulse channel's timer, phase and current DAC output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Vrc6Pulse {
    registers: PulseRegisters,
    timer: u16,
    step: u8,
    output: u8,
}

impl Default for Vrc6Pulse {
    fn default() -> Self {
        Self {
            registers: PulseRegisters::default(),
            timer: 1,
            step: 0,
            output: 0,
        }
    }
}

impl Vrc6Pulse {
    pub(crate) fn snapshot(&self) -> crate::Vrc6PulseSnapshot {
        crate::Vrc6PulseSnapshot {
            registers: self.registers,
            timer: self.timer,
            step: self.step,
            output: self.output,
        }
    }

    pub(crate) fn from_snapshot(s: &crate::Vrc6PulseSnapshot) -> Self {
        Self {
            registers: s.registers,
            timer: s.timer,
            step: s.step,
            output: s.output,
        }
    }

    /// Applies current register state. Disabling the channel immediately resets its phase and
    /// silences its DAC, as clearing the channel enable bit does on hardware.
    pub fn set_registers(&mut self, registers: PulseRegisters) {
        self.registers = registers;
        if !registers.enabled {
            self.step = 0;
        }
        self.update_output();
    }

    /// Advances one CPU cycle and returns the resulting 4-bit DAC level.
    pub fn clock(&mut self, frequency_shift: u8) -> u8 {
        if self.registers.enabled {
            self.timer = self.timer.saturating_sub(1);
            if self.timer == 0 {
                self.step = self.step.wrapping_add(1) & 0x0f;
                let period = self.registers.period >> frequency_shift.min(12);
                self.timer = period + 1;
            }
        }
        self.update_output();
        self.output
    }

    /// Current divider countdown.
    pub fn timer(&self) -> u16 {
        self.timer
    }

    /// Current position in the 16-step duty sequence.
    pub fn step(&self) -> u8 {
        self.step
    }

    /// Current 4-bit DAC output.
    pub fn output(&self) -> u8 {
        self.output
    }

    fn update_output(&mut self) {
        self.output = if !self.registers.enabled {
            0
        } else if self.registers.ignore_duty || self.step <= self.registers.duty {
            self.registers.volume
        } else {
            0
        };
    }
}
