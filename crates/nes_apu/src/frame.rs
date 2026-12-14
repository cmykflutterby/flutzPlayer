//! Frame sequencer: quarter- and half-frame clocks, the `$4017` write delay and the frame IRQ.
//!
//! Step timing and the write delay follow the NESdev frame counter tables. The short
//! clock-blocking window follows Mesen 2 because the hardware sources leave it open.
//! The IRQ line and the `$4015` read-clear timing follow TriCNES (commit 8979d38): the flag is
//! readable from the first IRQ step, but the IRQ line only follows the flag one CPU cycle
//! later, and a `$4015` read on a get cycle clears both one cycle late.
//! `FrameSequencer::new` models the initial `$4017 = $00` write; the host supplies the
//! documented 9-12 power-on clocks before the first CPU instruction.

use nes_hardware::Region;

/// Diagnostic view of the frame sequencer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FrameState {
    pub five_step_mode: bool,
    pub sequence_position: u8,
    pub irq_enabled: bool,
    pub irq_flag: bool,
}

/// CPU cycles from the start of a sequence to each of its six steps: four-step mode, then
/// five-step mode.
const NTSC_STEPS: [[u32; 6]; 2] = [
    [7457, 14913, 22371, 29828, 29829, 29830],
    [7457, 14913, 22371, 29829, 37281, 37282],
];
const PAL_STEPS: [[u32; 6]; 2] = [
    [8313, 16627, 24939, 33252, 33253, 33254],
    [8313, 16627, 24939, 33253, 41565, 41566],
];

/// What a sequencer step clocks. A half-frame clock includes the quarter-frame clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FrameClock {
    None,
    Quarter,
    Half,
}

const STEP_CLOCKS: [FrameClock; 6] = [
    FrameClock::Quarter,
    FrameClock::Half,
    FrameClock::Quarter,
    FrameClock::None,
    FrameClock::Half,
    FrameClock::None,
];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FrameSequencer {
    steps: [[u32; 6]; 2],
    five_step: bool,
    step: usize,
    /// CPU cycles since the sequence started.
    cycle: u32,
    /// A `$4017` value waiting for its write delay.
    pending: Option<u8>,
    delay: u8,
    irq_inhibit: bool,
    /// CPU cycles during which another quarter- or half-frame clock is suppressed.
    blocked: u8,
    irq_flag: bool,
    irq_line: bool,
    /// The line re-follows the flag after the host has sampled it, so it is applied on the
    /// next cycle unless a clear arrives first.
    irq_line_follow: bool,
    /// Cycles until a delayed `$4015` read-clear takes effect; 0 when none is pending.
    clear_delay: u8,
}

impl FrameSequencer {
    /// Power-on state: as if `$4017 = $00` had just been written.
    pub(crate) fn new(region: Region) -> FrameSequencer {
        FrameSequencer {
            steps: match region {
                Region::Ntsc => NTSC_STEPS,
                Region::Pal => PAL_STEPS,
            },
            five_step: false,
            step: 0,
            cycle: 0,
            pending: Some(0),
            delay: 3,
            irq_inhibit: false,
            blocked: 0,
            irq_flag: false,
            irq_line: false,
            irq_line_follow: false,
            clear_delay: 0,
        }
    }

    pub(crate) fn snapshot(&self) -> crate::FrameSnapshot {
        crate::FrameSnapshot {
            five_step: self.five_step,
            step: self.step as u8,
            cycle: self.cycle,
            pending: self.pending,
            delay: self.delay,
            irq_inhibit: self.irq_inhibit,
            blocked: self.blocked,
            irq_flag: self.irq_flag,
            irq_line: self.irq_line,
            irq_line_follow: self.irq_line_follow,
            clear_delay: self.clear_delay,
        }
    }

    /// Fails when the step index is outside the six-step tables.
    pub(crate) fn restore_snapshot(&mut self, s: &crate::FrameSnapshot) -> bool {
        if usize::from(s.step) >= STEP_CLOCKS.len() {
            return false;
        }
        self.five_step = s.five_step;
        self.step = usize::from(s.step);
        self.cycle = s.cycle;
        self.pending = s.pending;
        self.delay = s.delay;
        self.irq_inhibit = s.irq_inhibit;
        self.blocked = s.blocked;
        self.irq_flag = s.irq_flag;
        self.irq_line = s.irq_line;
        self.irq_line_follow = s.irq_line_follow;
        self.clear_delay = s.clear_delay;
        true
    }

    /// `between_apu_cycles` selects the four-cycle delay; otherwise the delay is three.
    pub(crate) fn write(&mut self, value: u8, between_apu_cycles: bool) {
        self.pending = Some(value);
        self.delay = if between_apu_cycles { 4 } else { 3 };
        self.irq_inhibit = value & 0x40 != 0;
        if self.irq_inhibit {
            self.irq_flag = false;
            self.irq_line = false;
            self.irq_line_follow = false;
        }
    }

    pub(crate) fn reset(&mut self, value: u8, between_apu_cycles: bool) {
        self.step = 0;
        self.cycle = 0;
        self.blocked = 0;
        self.pending = None;
        self.clear_irq();
        self.write(value, between_apu_cycles);
        self.clear_irq();
    }

    /// One CPU cycle. Returns the clock to deliver to the channels.
    pub(crate) fn clock(&mut self) -> FrameClock {
        let mut clock = FrameClock::None;
        self.irq_line |= self.irq_line_follow;
        if self.clear_delay > 0 {
            self.clear_delay -= 1;
            if self.clear_delay == 0 {
                self.clear_irq();
            }
        }
        self.cycle += 1;
        if self.cycle >= self.steps[usize::from(self.five_step)][self.step] {
            if !self.five_step && self.step >= 3 {
                self.irq_flag = true;
                if self.irq_inhibit {
                    if self.step == 5 {
                        self.irq_flag = false;
                    }
                } else if self.step >= 4 {
                    self.irq_line = true;
                }
            }
            if STEP_CLOCKS[self.step] != FrameClock::None && self.blocked == 0 {
                clock = STEP_CLOCKS[self.step];
                self.blocked = 2;
            }
            self.step += 1;
            if self.step == 6 {
                self.step = 0;
                self.cycle = 0;
            }
        }
        if let Some(value) = self.pending {
            self.delay -= 1;
            if self.delay == 0 {
                self.five_step = value & 0x80 != 0;
                self.step = 0;
                self.cycle = 0;
                self.pending = None;
                if self.five_step && self.blocked == 0 {
                    clock = FrameClock::Half;
                    self.blocked = 2;
                }
            }
        }
        self.blocked = self.blocked.saturating_sub(1);
        self.irq_line_follow = self.irq_flag && !self.irq_inhibit;
        clock
    }

    pub(crate) fn irq(&self) -> bool {
        self.irq_line
    }

    pub(crate) fn irq_flag(&self) -> bool {
        self.irq_flag
    }

    pub(crate) fn clear_irq(&mut self) {
        self.irq_flag = false;
        self.irq_line = false;
        self.irq_line_follow = false;
        self.clear_delay = 0;
    }

    /// `$4015` read. On a get cycle the clear lands at the start of the next cycle's clock.
    pub(crate) fn read_clear(&mut self, get_cycle: bool) {
        if get_cycle {
            self.clear_delay = 2;
        } else {
            self.clear_irq();
        }
    }

    pub(crate) fn state(&self) -> FrameState {
        FrameState {
            five_step_mode: self.five_step,
            sequence_position: self.step.min(if self.five_step { 5 } else { 4 }) as u8,
            irq_enabled: !self.irq_inhibit,
            irq_flag: self.irq_flag,
        }
    }
}
