//! VRC6 saw divider and accumulator sequencer.

use crate::SawRegisters;

/// VRC6 saw channel's timer, 14-step sequence, accumulator and DAC output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Vrc6Saw {
    registers: SawRegisters,
    timer: u16,
    step: u8,
    accumulator: u8,
    output: u8,
}

impl Default for Vrc6Saw {
    fn default() -> Self {
        Self {
            registers: SawRegisters::default(),
            timer: 1,
            step: 0,
            accumulator: 0,
            output: 0,
        }
    }
}

impl Vrc6Saw {
    pub(crate) fn snapshot(&self) -> crate::Vrc6SawSnapshot {
        crate::Vrc6SawSnapshot {
            registers: self.registers,
            timer: self.timer,
            step: self.step,
            accumulator: self.accumulator,
            output: self.output,
        }
    }

    pub(crate) fn from_snapshot(s: &crate::Vrc6SawSnapshot) -> Self {
        Self {
            registers: s.registers,
            timer: s.timer,
            step: s.step,
            accumulator: s.accumulator,
            output: s.output,
        }
    }

    /// Applies current register state. Clearing enable immediately clears the accumulator and
    /// sequence phase, but preserves the frequency divider.
    pub fn set_registers(&mut self, registers: SawRegisters) {
        self.registers = registers;
        if !registers.enabled {
            self.step = 0;
            self.accumulator = 0;
        }
        self.update_output();
    }

    /// Advances one CPU cycle and returns the resulting 5-bit DAC level.
    pub fn clock(&mut self, frequency_shift: u8) -> u8 {
        if self.registers.enabled {
            self.timer = self.timer.saturating_sub(1);
            if self.timer == 0 {
                self.step = (self.step + 1) % 14;
                let period = self.registers.period >> frequency_shift.min(12);
                self.timer = period + 1;
                if self.step == 0 {
                    self.accumulator = 0;
                } else if self.step.is_multiple_of(2) {
                    self.accumulator = self
                        .accumulator
                        .wrapping_add(self.registers.accumulator_rate);
                }
            }
        }
        self.update_output();
        self.output
    }

    /// Current divider countdown.
    pub fn timer(&self) -> u16 {
        self.timer
    }

    /// Current position in the 14-step sequence.
    pub fn step(&self) -> u8 {
        self.step
    }

    /// Current 8-bit accumulator.
    pub fn accumulator(&self) -> u8 {
        self.accumulator
    }

    /// Current 5-bit DAC output.
    pub fn output(&self) -> u8 {
        self.output
    }

    fn update_output(&mut self) {
        self.output = if self.registers.enabled {
            self.accumulator >> 3
        } else {
            0
        };
    }
}
