//! NROM (iNES mapper 0).

use nes_hardware::{BusRead, CpuRead, CpuWrite, PpuRead, PpuWrite, ResetKind};

use crate::{banks, CartridgeMemory, Mapper, MapperCheckpoint, MapperError, MapperId, Mirroring};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NromMirroring {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NromCheckpoint {
    pub mirroring: NromMirroring,
}

#[derive(Debug, Clone)]
pub struct Nrom {
    mirroring: NromMirroring,
}

impl Nrom {
    pub fn new(mirroring: NromMirroring) -> Self {
        Self { mirroring }
    }

    pub fn checkpoint_state(&self) -> NromCheckpoint {
        NromCheckpoint {
            mirroring: self.mirroring,
        }
    }

    pub fn restore_state(&mut self, checkpoint: &NromCheckpoint) {
        self.mirroring = checkpoint.mirroring;
    }
}

impl Mapper for Nrom {
    fn id(&self) -> MapperId {
        MapperId::INes {
            number: 0,
            submapper: 0,
        }
    }

    fn reset(&mut self, _kind: ResetKind) {}

    fn cpu_read(&mut self, mem: &CartridgeMemory, access: CpuRead) -> BusRead {
        if (0x6000..=0x7fff).contains(&access.address) {
            let offset = usize::from(access.address - 0x6000);
            return mem
                .prg_ram
                .get(offset)
                .copied()
                .map_or(BusRead::OPEN, BusRead::full);
        }
        if access.address >= 0x8000 {
            let offset = usize::from(access.address - 0x8000);
            if mem.prg_rom.len() == 0x4000 {
                return banks::read_bank(&mem.prg_rom, 0, 0x4000, offset % 0x4000);
            }
            return banks::read_bank(&mem.prg_rom, 0, 0x8000, offset);
        }
        BusRead::OPEN
    }

    fn cpu_peek(&self, mem: &CartridgeMemory, address: u16) -> BusRead {
        if (0x6000..=0x7fff).contains(&address) {
            return mem
                .prg_ram
                .get(usize::from(address - 0x6000))
                .copied()
                .map_or(BusRead::OPEN, BusRead::full);
        }
        if address >= 0x8000 {
            let offset = usize::from(address - 0x8000);
            if mem.prg_rom.len() == 0x4000 {
                return banks::read_bank(&mem.prg_rom, 0, 0x4000, offset % 0x4000);
            }
            return banks::read_bank(&mem.prg_rom, 0, 0x8000, offset);
        }
        BusRead::OPEN
    }

    fn cpu_write(&mut self, mem: &mut CartridgeMemory, access: CpuWrite) {
        if (0x6000..=0x7fff).contains(&access.address) {
            if let Some(byte) = mem.prg_ram.get_mut(usize::from(access.address - 0x6000)) {
                *byte = access.value;
            }
        }
    }

    fn ppu_read(&mut self, mem: &CartridgeMemory, access: PpuRead) -> BusRead {
        if access.address >= 0x2000 {
            return BusRead::OPEN;
        }
        let chr = if mem.chr_rom.is_empty() {
            &mem.chr_ram
        } else {
            &mem.chr_rom
        };
        chr.get(usize::from(access.address))
            .copied()
            .map_or(BusRead::OPEN, BusRead::full)
    }

    fn ppu_write(&mut self, mem: &mut CartridgeMemory, access: PpuWrite) {
        if mem.chr_rom.is_empty() {
            if let Some(byte) = mem.chr_ram.get_mut(usize::from(access.address)) {
                *byte = access.value;
            }
        }
    }

    fn mirroring(&self) -> Mirroring {
        match self.mirroring {
            NromMirroring::Horizontal => Mirroring::Horizontal,
            NromMirroring::Vertical => Mirroring::Vertical,
        }
    }

    fn checkpoint(&self) -> MapperCheckpoint {
        MapperCheckpoint::Nrom(self.checkpoint_state())
    }

    fn restore(&mut self, checkpoint: &MapperCheckpoint) -> Result<(), MapperError> {
        match checkpoint {
            MapperCheckpoint::Nrom(state) => {
                self.restore_state(state);
                Ok(())
            }
            _ => Err(MapperError::CheckpointMismatch),
        }
    }
}
