//! NSF CPU memory layout and explicit reports for unimplemented expansion hardware.

use std::{error::Error, fmt};

use nes_hardware::{
    AudioEventSink, AudioSinkError, BusRead, ChannelDescriptor, ChipId, CpuRead, CpuWrite,
    MasterTick,
};
use nes_io::CpuBusDevice;
use nes_mappers::{CartridgeMemory, Mapper, MapperCycleResult, NsfConfig, NsfMapper};
use nsf_format::NsfFile;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AddressRange {
    pub start: u16,
    pub end: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SidestepEntry {
    pub chip: ChipId,
    pub ranges: &'static [AddressRange],
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SidestepReport {
    /// One entry for each requested expansion chip not yet integrated into the machine.
    pub chips: Vec<SidestepEntry>,
    /// Requested expansion bits that have no ChipId in the shared hardware contract.
    pub unknown_expansion_bits: u8,
    /// Unknown mandatory metadata is retained by nsf_format and remains visible here.
    pub unknown_mandatory_chunks: Vec<[u8; 4]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryError {
    InvalidProgramLayout,
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidProgramLayout => {
                f.write_str("NSF program does not fit its CPU memory layout")
            }
        }
    }
}

impl Error for MemoryError {}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NsfMemoryCheckpoint {
    ram: [u8; 0x800],
    mapper_memory: CartridgeMemory,
    mapper: nes_mappers::MapperCheckpoint,
    sidesteps: SidestepReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryCheckpointError {
    MapperMismatch,
}

impl fmt::Display for MemoryCheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MapperMismatch => {
                f.write_str("NSF memory checkpoint mapper configuration differs")
            }
        }
    }
}

impl Error for MemoryCheckpointError {}

/// Plain-data copy of the writable NSF memory and mapper state. ROM contents and the mapper
/// configuration come from the file and are not part of it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NsfMemorySnapshot {
    pub ram: [u8; 0x800],
    pub prg_ram: Vec<u8>,
    pub chr_ram: Vec<u8>,
    pub nametable_ram: Vec<u8>,
    pub mapper: nes_mappers::NsfMapperSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySnapshotError {
    /// A RAM area's size differs from the one the loaded file creates.
    SizeMismatch,
    Mapper(nes_mappers::NsfSnapshotError),
}

impl fmt::Display for MemorySnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SizeMismatch => f.write_str("NSF memory snapshot RAM sizes differ"),
            Self::Mapper(error) => error.fmt(f),
        }
    }
}

impl Error for MemorySnapshotError {}

const VRC6: &[AddressRange] = &[
    AddressRange {
        start: 0x9000,
        end: 0x9003,
    },
    AddressRange {
        start: 0xa000,
        end: 0xa002,
    },
    AddressRange {
        start: 0xb000,
        end: 0xb002,
    },
];
const VRC7: &[AddressRange] = &[
    AddressRange {
        start: 0x9010,
        end: 0x9010,
    },
    AddressRange {
        start: 0x9030,
        end: 0x9030,
    },
];
const FDS: &[AddressRange] = &[AddressRange {
    start: 0x4020,
    end: 0x4092,
}];
const MMC5: &[AddressRange] = &[
    AddressRange {
        start: 0x5000,
        end: 0x5015,
    },
    AddressRange {
        start: 0x5205,
        end: 0x5206,
    },
    AddressRange {
        start: 0x5c00,
        end: 0x5ff5,
    },
];
const N163: &[AddressRange] = &[
    AddressRange {
        start: 0x4800,
        end: 0x4800,
    },
    AddressRange {
        start: 0xf800,
        end: 0xf800,
    },
];
const S5B: &[AddressRange] = &[
    AddressRange {
        start: 0xc000,
        end: 0xc000,
    },
    AddressRange {
        start: 0xe000,
        end: 0xe000,
    },
];

pub struct NsfMemory {
    ram: [u8; 0x800],
    mapper_memory: CartridgeMemory,
    mapper: NsfMapper,
    sidesteps: SidestepReport,
}

impl NsfMemory {
    pub fn load(file: &NsfFile<'_>) -> Result<Self, MemoryError> {
        let header = file.header();
        let program = file.program();
        let features = file.features();
        let fds_audio = header.expansion_bits & (1 << 2) != 0;
        let mapper_memory = if features.banked {
            if fds_audio {
                CartridgeMemory::nsf_fds_banked(program, header.load_address)
            } else {
                let offset = usize::from(header.load_address & 0x0fff);
                let image_size = offset
                    .checked_add(program.len())
                    .ok_or(MemoryError::InvalidProgramLayout)?;
                let image_size = image_size.div_ceil(0x1000).max(1) * 0x1000;
                let mut image = vec![0; image_size];
                image[offset..offset + program.len()].copy_from_slice(program);
                Some(CartridgeMemory::new(image, Vec::new(), 0))
            }
        } else {
            CartridgeMemory::nsf_non_banked(program, header.load_address)
        }
        .ok_or(MemoryError::InvalidProgramLayout)?;
        let config = NsfConfig {
            load_address: header.load_address,
            bank_init: header.banks.unwrap_or([0; 8]),
            banked: features.banked,
            fds_audio,
            irq_enabled: features.irq,
            vrc6_enabled: cfg!(feature = "vrc6") && header.expansion_bits & 0x01 != 0,
        };
        let chips = [
            (ChipId::Vrc6, 0, VRC6),
            (ChipId::Vrc7, 1, VRC7),
            (ChipId::Fds, 2, FDS),
            (ChipId::Mmc5, 3, MMC5),
            (ChipId::N163, 4, N163),
            (ChipId::S5b, 5, S5B),
        ];
        let sidesteps = SidestepReport {
            chips: chips
                .into_iter()
                .filter(|(chip, bit, _)| {
                    header.expansion_bits & (1 << bit) != 0
                        && !(*chip == ChipId::Vrc6 && config.vrc6_enabled)
                })
                .map(|(chip, _, ranges)| SidestepEntry { chip, ranges })
                .collect(),
            unknown_expansion_bits: header.expansion_bits & 0xc0,
            unknown_mandatory_chunks: file
                .unknown_chunks()
                .iter()
                .filter(|chunk| chunk.mandatory)
                .map(|chunk| chunk.id)
                .collect(),
        };
        Ok(Self {
            ram: [0; 0x800],
            mapper_memory,
            mapper: NsfMapper::new(config),
            sidesteps,
        })
    }

    /// Rebuild all RAM, PRG backing and bank registers from a file for a track change.
    pub fn reload(&mut self, file: &NsfFile<'_>) -> Result<(), MemoryError> {
        *self = Self::load(file)?;
        Ok(())
    }

    pub fn read(&mut self, access: CpuRead) -> BusRead {
        match access.address {
            0x0000..=0x1fff => BusRead::full(self.ram[usize::from(access.address & 0x07ff)]),
            0x401b..=0x401d => self.mapper.cpu_read(&self.mapper_memory, access),
            0x5ff6..=0xffff => self.mapper.cpu_read(&self.mapper_memory, access),
            _ => BusRead::OPEN,
        }
    }

    pub fn peek(&self, address: u16) -> BusRead {
        match address {
            0x0000..=0x1fff => BusRead::full(self.ram[usize::from(address & 0x07ff)]),
            0x401b..=0x401d => self.mapper.cpu_peek(&self.mapper_memory, address),
            0x5ff6..=0xffff => self.mapper.cpu_peek(&self.mapper_memory, address),
            _ => BusRead::OPEN,
        }
    }

    pub fn write(&mut self, access: CpuWrite) {
        match access.address {
            0x0000..=0x1fff => {
                self.ram[usize::from(access.address & 0x07ff)] = access.value;
            }
            _ => self.mapper.cpu_write(&mut self.mapper_memory, access),
        }
    }

    pub fn write_with_sink(
        &mut self,
        access: CpuWrite,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        match access.address {
            0x0000..=0x1fff => {
                self.ram[usize::from(access.address & 0x07ff)] = access.value;
                Ok(())
            }
            _ => self
                .mapper
                .cpu_write_with_sink(&mut self.mapper_memory, access, sink),
        }
    }

    pub fn clock_cpu(
        &mut self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<MapperCycleResult, AudioSinkError> {
        self.mapper.clock_cpu(at, sink)
    }

    pub fn publish_snapshots(
        &mut self,
        _at: MasterTick,
        _sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        #[cfg(feature = "vrc6")]
        if let Some(audio) = self.mapper.expansion_audio() {
            audio.publish_snapshots(_at, _sink)?;
        }
        Ok(())
    }

    pub fn sidestep_report(&self) -> &SidestepReport {
        &self.sidesteps
    }

    /// Channels of the emulated expansion chips, in chip order.
    pub fn expansion_channels(&self) -> &[ChannelDescriptor] {
        self.mapper.expansion_channels()
    }

    pub fn checkpoint(&self) -> NsfMemoryCheckpoint {
        NsfMemoryCheckpoint {
            ram: self.ram,
            mapper_memory: self.mapper_memory.clone(),
            mapper: self.mapper.checkpoint(),
            sidesteps: self.sidesteps.clone(),
        }
    }

    pub fn restore(
        &mut self,
        checkpoint: &NsfMemoryCheckpoint,
    ) -> Result<(), MemoryCheckpointError> {
        self.mapper
            .restore(&checkpoint.mapper)
            .map_err(|_| MemoryCheckpointError::MapperMismatch)?;
        self.ram = checkpoint.ram;
        self.mapper_memory.clone_from(&checkpoint.mapper_memory);
        self.sidesteps.clone_from(&checkpoint.sidesteps);
        Ok(())
    }

    pub fn snapshot(&self) -> NsfMemorySnapshot {
        NsfMemorySnapshot {
            ram: self.ram,
            prg_ram: self.mapper_memory.prg_ram.clone(),
            chr_ram: self.mapper_memory.chr_ram.clone(),
            nametable_ram: self.mapper_memory.nametable_ram.clone(),
            mapper: self.mapper.snapshot(),
        }
    }

    /// Applies a snapshot taken from memory loaded from the same file. Fails, leaving the
    /// memory unchanged, when RAM sizes or expansion audio differ.
    pub fn restore_snapshot(
        &mut self,
        snapshot: &NsfMemorySnapshot,
    ) -> Result<(), MemorySnapshotError> {
        let memory = &self.mapper_memory;
        if memory.prg_ram.len() != snapshot.prg_ram.len()
            || memory.chr_ram.len() != snapshot.chr_ram.len()
            || memory.nametable_ram.len() != snapshot.nametable_ram.len()
        {
            return Err(MemorySnapshotError::SizeMismatch);
        }
        self.mapper
            .restore_snapshot(&snapshot.mapper)
            .map_err(MemorySnapshotError::Mapper)?;
        self.ram = snapshot.ram;
        self.mapper_memory
            .prg_ram
            .copy_from_slice(&snapshot.prg_ram);
        self.mapper_memory
            .chr_ram
            .copy_from_slice(&snapshot.chr_ram);
        self.mapper_memory
            .nametable_ram
            .copy_from_slice(&snapshot.nametable_ram);
        Ok(())
    }
}

impl CpuBusDevice for NsfMemory {
    fn read(&mut self, access: CpuRead) -> BusRead {
        NsfMemory::read(self, access)
    }

    fn peek(&self, address: u16) -> BusRead {
        NsfMemory::peek(self, address)
    }

    fn write(&mut self, access: CpuWrite) {
        NsfMemory::write(self, access)
    }
}
