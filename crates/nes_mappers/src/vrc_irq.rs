//! Shared IRQ counter used by Konami VRC mapper boards.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VrcIrq {
    latch: u8,
    counter: u8,
    prescaler: i16,
    cycle_mode: bool,
    enabled: bool,
    enabled_after_ack: bool,
    irq: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VrcIrqCheckpoint(VrcIrq);

impl VrcIrq {
    pub fn new() -> Self {
        Self {
            latch: 0,
            counter: 0,
            prescaler: 341,
            cycle_mode: false,
            enabled: false,
            enabled_after_ack: false,
            irq: false,
        }
    }

    pub fn latch(&self) -> u8 {
        self.latch
    }

    pub fn counter(&self) -> u8 {
        self.counter
    }

    pub fn irq(&self) -> bool {
        self.irq
    }

    pub fn write_latch(&mut self, value: u8) {
        self.latch = value;
    }

    pub fn write_control(&mut self, value: u8) {
        self.cycle_mode = value & 0x04 != 0;
        self.enabled = value & 0x02 != 0;
        self.enabled_after_ack = value & 0x01 != 0;
        self.irq = false;
        self.prescaler = 341;
        if self.enabled {
            self.counter = self.latch;
        }
    }

    pub fn acknowledge(&mut self) {
        self.irq = false;
        self.enabled = self.enabled_after_ack;
    }

    pub fn clock_cpu_cycle(&mut self) -> bool {
        if !self.enabled {
            return self.irq;
        }

        let tick_counter = if self.cycle_mode {
            true
        } else {
            self.prescaler -= 3;
            if self.prescaler <= 0 {
                self.prescaler += 341;
                true
            } else {
                false
            }
        };

        if tick_counter {
            if self.counter == u8::MAX {
                self.counter = self.latch;
                self.irq = true;
            } else {
                self.counter += 1;
            }
        }
        self.irq
    }

    pub fn checkpoint(&self) -> VrcIrqCheckpoint {
        VrcIrqCheckpoint(*self)
    }

    pub fn restore(&mut self, checkpoint: VrcIrqCheckpoint) {
        *self = checkpoint.0;
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

impl Default for VrcIrq {
    fn default() -> Self {
        Self::new()
    }
}
