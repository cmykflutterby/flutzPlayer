//! VRC6 mapper 24/26 cartridge banking and expansion audio.

use nes_expansion_vrc6::{Vrc6Audio, Vrc6Checkpoint};
use nes_hardware::{
    AudioEventSink, AudioSinkError, BusRead, CpuRead, CpuWrite, ExpansionChip, MasterTick, PpuRead,
    PpuWrite, ResetKind,
};

use crate::{
    banks, CartridgeMemory, Mapper, MapperCheckpoint, MapperCycleResult, MapperError, MapperId,
    Mirroring, VrcIrq, VrcIrqCheckpoint,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Vrc6Variant {
    Mapper24,
    Mapper26,
}

impl Vrc6Variant {
    fn mapper_number(self) -> u16 {
        match self {
            Self::Mapper24 => 24,
            Self::Mapper26 => 26,
        }
    }

    fn canonical_address(self, address: u16) -> u16 {
        if self == Self::Mapper26 {
            (address & !0x0003) | ((address & 1) << 1) | ((address & 2) >> 1)
        } else {
            address
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Vrc6MapperCheckpoint {
    variant: Vrc6Variant,
    prg_16k: u8,
    prg_8k: u8,
    chr_1k: [u8; 8],
    ppu_control: u8,
    irq: VrcIrqCheckpoint,
    audio: Vrc6Checkpoint,
}

#[derive(Debug, Clone)]
pub struct Vrc6Mapper {
    variant: Vrc6Variant,
    prg_16k: u8,
    prg_8k: u8,
    chr_1k: [u8; 8],
    ppu_control: u8,
    irq: VrcIrq,
    audio: Vrc6Audio,
}

impl Vrc6Mapper {
    pub fn new(variant: Vrc6Variant) -> Self {
        Self {
            variant,
            prg_16k: 0,
            prg_8k: 0,
            chr_1k: [0; 8],
            ppu_control: 0,
            irq: VrcIrq::new(),
            audio: Vrc6Audio::default(),
        }
    }

    fn cpu_read_inner(&self, mem: &CartridgeMemory, address: u16) -> BusRead {
        match address {
            0x6000..=0x7fff => {
                if self.ppu_control & 0x80 == 0 {
                    return BusRead::OPEN;
                }
                mem.prg_ram
                    .get(usize::from(address - 0x6000))
                    .copied()
                    .map_or(BusRead::OPEN, BusRead::full)
            }
            0x8000..=0xbfff => banks::read_bank(
                &mem.prg_rom,
                usize::from(self.prg_16k),
                0x4000,
                usize::from(address - 0x8000),
            ),
            0xc000..=0xdfff => banks::read_bank(
                &mem.prg_rom,
                usize::from(self.prg_8k),
                0x2000,
                usize::from(address - 0xc000),
            ),
            0xe000..=0xffff => {
                let last_bank = mem.prg_rom.len().div_ceil(0x2000).saturating_sub(1);
                banks::read_bank(
                    &mem.prg_rom,
                    last_bank,
                    0x2000,
                    usize::from(address - 0xe000),
                )
            }
            _ => BusRead::OPEN,
        }
    }

    fn ppu_read_inner(&self, mem: &CartridgeMemory, address: u16) -> BusRead {
        if address >= 0x2000 {
            return BusRead::OPEN;
        }
        let chr = if mem.chr_rom.is_empty() {
            &mem.chr_ram
        } else {
            &mem.chr_rom
        };
        let slot = usize::from(address / 0x0400);
        let offset = usize::from(address & 0x03ff);
        banks::read_bank(chr, usize::from(self.chr_1k[slot]), 0x0400, offset)
    }

    fn write_register(&mut self, mem: &mut CartridgeMemory, address: u16, value: u8) {
        match address {
            0x8000..=0x8003 => self.prg_16k = value & 0x0f,
            0xc000..=0xc003 => self.prg_8k = value & 0x1f,
            0x9000..=0x9002 | 0xa000..=0xa002 | 0xb000..=0xb002 => {
                self.audio.write_register(address, value);
            }
            0xb003 => self.ppu_control = value,
            0xd000..=0xd003 => {
                let index = usize::from(address - 0xd000);
                self.chr_1k[index] = value;
            }
            0xe000..=0xe003 => {
                let index = 4 + usize::from(address - 0xe000);
                self.chr_1k[index] = value;
            }
            0xf000..=0xf003 => match address & 0x0003 {
                0 => self.irq.write_latch(value),
                1 => self.irq.write_control(value),
                2 => self.irq.acknowledge(),
                _ => {}
            },
            _ => {}
        }

        if (0x6000..=0x7fff).contains(&address) && self.ppu_control & 0x80 != 0 {
            if let Some(byte) = mem.prg_ram.get_mut(usize::from(address - 0x6000)) {
                *byte = value;
            }
        }
    }

    fn mirroring_from_control(&self) -> Mirroring {
        let mode = self.ppu_control & 0x0f;
        match mode {
            0x00 => Mirroring::Vertical,
            0x04 => Mirroring::Horizontal,
            0x08 => Mirroring::SingleScreenLower,
            0x0c => Mirroring::SingleScreenUpper,
            0x01 | 0x05 | 0x09 | 0x0d => Mirroring::FourScreen,
            0x02 | 0x0a | 0x03 | 0x0b => Mirroring::Vertical,
            _ => Mirroring::Horizontal,
        }
    }

    fn checkpoint_state(&self) -> Vrc6MapperCheckpoint {
        Vrc6MapperCheckpoint {
            variant: self.variant,
            prg_16k: self.prg_16k,
            prg_8k: self.prg_8k,
            chr_1k: self.chr_1k,
            ppu_control: self.ppu_control,
            irq: self.irq.checkpoint(),
            audio: self.audio.checkpoint(),
        }
    }

    fn restore_state(&mut self, checkpoint: &Vrc6MapperCheckpoint) -> Result<(), MapperError> {
        if checkpoint.variant != self.variant {
            return Err(MapperError::CheckpointMismatch);
        }
        self.prg_16k = checkpoint.prg_16k;
        self.prg_8k = checkpoint.prg_8k;
        self.chr_1k = checkpoint.chr_1k;
        self.ppu_control = checkpoint.ppu_control;
        self.irq.restore(checkpoint.irq);
        self.audio.restore(&checkpoint.audio);
        Ok(())
    }
}

impl Mapper for Vrc6Mapper {
    fn id(&self) -> MapperId {
        MapperId::INes {
            number: self.variant.mapper_number(),
            submapper: 0,
        }
    }

    fn reset(&mut self, kind: ResetKind) {
        self.prg_16k = 0;
        self.prg_8k = 0;
        self.chr_1k = [0; 8];
        self.ppu_control = 0;
        self.irq.reset();
        self.audio.reset(kind);
    }

    fn cpu_read(&mut self, mem: &CartridgeMemory, access: CpuRead) -> BusRead {
        self.cpu_read_inner(mem, access.address)
    }

    fn cpu_peek(&self, mem: &CartridgeMemory, address: u16) -> BusRead {
        self.cpu_read_inner(mem, address)
    }

    fn cpu_write(&mut self, mem: &mut CartridgeMemory, access: CpuWrite) {
        let address = self.variant.canonical_address(access.address) & 0xf003;
        if (0x6000..=0x7fff).contains(&access.address) {
            self.write_register(mem, access.address, access.value);
        } else {
            self.write_register(mem, address, access.value);
        }
    }

    fn cpu_write_with_sink(
        &mut self,
        mem: &mut CartridgeMemory,
        access: CpuWrite,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        let address = self.variant.canonical_address(access.address) & 0xf003;
        if matches!(address, 0x9000..=0x9002 | 0xa000..=0xa002 | 0xb000..=0xb002) {
            self.audio.cpu_write(CpuWrite { address, ..access }, sink)?;
        } else if (0x6000..=0x7fff).contains(&access.address) {
            self.write_register(mem, access.address, access.value);
        } else {
            self.write_register(mem, address, access.value);
        }
        Ok(())
    }

    fn ppu_read(&mut self, mem: &CartridgeMemory, access: PpuRead) -> BusRead {
        self.ppu_read_inner(mem, access.address)
    }

    fn ppu_write(&mut self, mem: &mut CartridgeMemory, access: PpuWrite) {
        if access.address < 0x2000 && mem.chr_rom.is_empty() {
            let slot = usize::from(access.address / 0x0400);
            let offset = usize::from(access.address & 0x03ff);
            if let Some(byte) = mem
                .chr_ram
                .get_mut(usize::from(self.chr_1k[slot]) * 0x0400 + offset)
            {
                *byte = access.value;
            }
        }
    }

    fn mirroring(&self) -> Mirroring {
        self.mirroring_from_control()
    }

    fn clock_cpu(
        &mut self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<MapperCycleResult, AudioSinkError> {
        self.audio.clock_cpu(at, sink)?;
        Ok(MapperCycleResult {
            irq: self.irq.clock_cpu_cycle(),
        })
    }

    fn expansion_audio(&mut self) -> Option<&mut dyn ExpansionChip> {
        Some(&mut self.audio)
    }

    fn checkpoint(&self) -> MapperCheckpoint {
        MapperCheckpoint::Vrc6(self.checkpoint_state())
    }

    fn restore(&mut self, checkpoint: &MapperCheckpoint) -> Result<(), MapperError> {
        match checkpoint {
            MapperCheckpoint::Vrc6(state) => self.restore_state(state),
            _ => Err(MapperError::CheckpointMismatch),
        }
    }
}
