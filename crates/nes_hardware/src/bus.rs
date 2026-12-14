//! CPU and PPU bus access types, pins and open-bus resolution.

use crate::clock::MasterTick;

/// What a CPU bus cycle is doing. Side-effecting devices may react differently to dummy and
/// DMA accesses, so the kind is always delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CpuAccessKind {
    OpcodeFetch,
    Operand,
    Data,
    Stack,
    Vector,
    Dummy,
    DmaRead,
    DmaWrite,
    DmaDummy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CpuRead {
    pub address: u16,
    pub at: MasterTick,
    pub kind: CpuAccessKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CpuWrite {
    pub address: u16,
    pub value: u8,
    pub at: MasterTick,
    pub kind: CpuAccessKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PpuRead {
    pub address: u16,
    pub at: MasterTick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PpuWrite {
    pub address: u16,
    pub value: u8,
    pub at: MasterTick,
}

/// A device's read response. `driven` marks the bits the device actually drives; the rest come
/// from the open-bus latch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BusRead {
    pub value: u8,
    pub driven: u8,
}

impl BusRead {
    /// Nothing driven: the result is the open-bus value.
    pub const OPEN: BusRead = BusRead {
        value: 0,
        driven: 0,
    };

    pub fn full(value: u8) -> BusRead {
        BusRead {
            value,
            driven: 0xFF,
        }
    }

    pub fn partial(value: u8, driven: u8) -> BusRead {
        BusRead { value, driven }
    }

    /// Combines this response with the open-bus latch.
    pub fn resolve(self, open_bus: u8) -> u8 {
        (self.value & self.driven) | (open_bus & !self.driven)
    }

    /// Merges two responses for the same cycle; bits driven by `other` override this one.
    pub fn overlay(self, other: BusRead) -> BusRead {
        BusRead {
            value: (self.value & !other.driven) | (other.value & other.driven),
            driven: self.driven | other.driven,
        }
    }
}

/// CPU input pins, `true` meaning asserted (physical lines are active-low).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CpuPins {
    pub nmi: bool,
    pub irq: bool,
    pub reset: bool,
    /// `false` halts the CPU on read cycles (DMA).
    pub rdy: bool,
}

impl Default for CpuPins {
    fn default() -> CpuPins {
        CpuPins {
            nmi: false,
            irq: false,
            reset: false,
            rdy: true,
        }
    }
}

/// The access a CPU will perform on its next cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CpuBusCycle {
    Read(CpuRead),
    Write(CpuWrite),
}

impl CpuBusCycle {
    pub fn address(&self) -> u16 {
        match self {
            CpuBusCycle::Read(read) => read.address,
            CpuBusCycle::Write(write) => write.address,
        }
    }

    pub fn is_read(&self) -> bool {
        matches!(self, CpuBusCycle::Read(_))
    }
}

/// Reset type delivered to devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResetKind {
    PowerOn,
    Soft,
}
