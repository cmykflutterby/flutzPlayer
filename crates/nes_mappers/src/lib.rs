//! NES/Famicom cartridge and NSF mappers.

use std::fmt;

use nes_hardware::{
    AudioEventSink, AudioSinkError, BusRead, CpuRead, CpuWrite, ExpansionChip, MasterTick, PpuRead,
    PpuWrite, ResetKind,
};

pub mod banks;
mod memory;
mod nrom;
mod nsf;
mod registry;
#[cfg(feature = "vrc6")]
mod vrc6;
mod vrc_irq;

pub use memory::CartridgeMemory;
pub use nrom::{Nrom, NromCheckpoint, NromMirroring};
pub use nsf::{NsfCheckpoint, NsfConfig, NsfMapper, NsfMapperSnapshot, NsfSnapshotError};
pub use registry::{create_mapper, supported_mappers, BoardConfig};
#[cfg(feature = "vrc6")]
pub use vrc6::{Vrc6Mapper, Vrc6MapperCheckpoint, Vrc6Variant};
pub use vrc_irq::{VrcIrq, VrcIrqCheckpoint};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MapperId {
    INes { number: u16, submapper: u8 },
    Nsf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mirroring {
    Horizontal,
    Vertical,
    SingleScreenLower,
    SingleScreenUpper,
    FourScreen,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MapperCheckpoint {
    Nrom(NromCheckpoint),
    Nsf(NsfCheckpoint),
    #[cfg(feature = "vrc6")]
    Vrc6(Vrc6MapperCheckpoint),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapperError {
    Unsupported(MapperId),
    InvalidConfig,
    CheckpointMismatch,
}

impl fmt::Display for MapperError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(id) => write!(f, "unsupported mapper {id:?}"),
            Self::InvalidConfig => write!(f, "invalid mapper configuration"),
            Self::CheckpointMismatch => write!(f, "mapper checkpoint does not match mapper"),
        }
    }
}

impl std::error::Error for MapperError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MapperCycleResult {
    pub irq: bool,
}

pub trait Mapper {
    fn id(&self) -> MapperId;
    fn reset(&mut self, kind: ResetKind);
    fn cpu_read(&mut self, mem: &CartridgeMemory, access: CpuRead) -> BusRead;
    fn cpu_peek(&self, mem: &CartridgeMemory, address: u16) -> BusRead;
    fn cpu_write(&mut self, mem: &mut CartridgeMemory, access: CpuWrite);
    fn cpu_write_with_sink(
        &mut self,
        mem: &mut CartridgeMemory,
        access: CpuWrite,
        _sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        self.cpu_write(mem, access);
        Ok(())
    }
    fn ppu_read(&mut self, mem: &CartridgeMemory, access: PpuRead) -> BusRead;
    fn ppu_write(&mut self, mem: &mut CartridgeMemory, access: PpuWrite);
    fn mirroring(&self) -> Mirroring;
    fn clock_cpu(
        &mut self,
        _at: MasterTick,
        _sink: &mut dyn AudioEventSink,
    ) -> Result<MapperCycleResult, AudioSinkError> {
        Ok(MapperCycleResult::default())
    }
    fn expansion_audio(&mut self) -> Option<&mut dyn ExpansionChip> {
        None
    }
    fn checkpoint(&self) -> MapperCheckpoint;
    fn restore(&mut self, checkpoint: &MapperCheckpoint) -> Result<(), MapperError>;
}
