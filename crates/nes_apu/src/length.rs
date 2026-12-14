//! Length counter shared by the pulse, triangle and noise channels.

/// Counter load values indexed by the upper five bits of the channel's fourth register.
const LOAD: [u8; 32] = [
    10, 254, 20, 2, 40, 4, 80, 6, 160, 8, 60, 10, 14, 12, 26, 14, 12, 16, 24, 18, 48, 20, 96, 22,
    192, 24, 72, 26, 16, 28, 32, 30,
];

/// Diagnostic view of a length counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LengthState {
    /// The channel's `$4015` enable bit.
    pub enabled: bool,
    pub halt: bool,
    pub counter: u8,
    /// Load value written this CPU cycle and not yet applied; 0 when none is pending.
    pub pending_reload: u8,
}

/// A halt-flag write and a counter load take effect on the next APU clock, after that clock's
/// frame-sequencer step. A load is dropped when that step clocked the counter (Mesen 2; this
/// is what the `len_reload_timing` test ROM checks).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub(crate) struct LengthCounter {
    enabled: bool,
    halt: bool,
    pending_halt: bool,
    counter: u8,
    pending_reload: u8,
    counter_at_load: u8,
}

impl LengthCounter {
    pub(crate) fn snapshot(&self) -> crate::LengthSnapshot {
        crate::LengthSnapshot {
            enabled: self.enabled,
            halt: self.halt,
            pending_halt: self.pending_halt,
            counter: self.counter,
            pending_reload: self.pending_reload,
            counter_at_load: self.counter_at_load,
        }
    }

    pub(crate) fn from_snapshot(s: &crate::LengthSnapshot) -> LengthCounter {
        LengthCounter {
            enabled: s.enabled,
            halt: s.halt,
            pending_halt: s.pending_halt,
            counter: s.counter,
            pending_reload: s.pending_reload,
            counter_at_load: s.counter_at_load,
        }
    }

    pub(crate) fn write_halt(&mut self, halt: bool) {
        self.pending_halt = halt;
    }

    /// `index` is the five-bit load index.
    pub(crate) fn load(&mut self, index: u8) {
        if self.enabled {
            self.pending_reload = LOAD[usize::from(index & 0x1f)];
            self.counter_at_load = self.counter;
        }
    }

    /// Applies the pending load and halt flag. Runs every APU clock after the frame step.
    pub(crate) fn apply_pending(&mut self) {
        if self.pending_reload != 0 {
            if self.counter == self.counter_at_load {
                self.counter = self.pending_reload;
            }
            self.pending_reload = 0;
        }
        self.halt = self.pending_halt;
    }

    /// Half-frame clock.
    pub(crate) fn clock(&mut self) {
        if self.counter > 0 && !self.halt {
            self.counter -= 1;
        }
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.counter = 0;
        }
        self.enabled = enabled;
    }

    pub(crate) fn active(&self) -> bool {
        self.counter > 0
    }

    pub(crate) fn halt(&self) -> bool {
        self.halt
    }

    pub(crate) fn state(&self) -> LengthState {
        LengthState {
            enabled: self.enabled,
            halt: self.halt,
            counter: self.counter,
            pending_reload: self.pending_reload,
        }
    }
}
