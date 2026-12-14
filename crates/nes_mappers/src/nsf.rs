//! NSF memory mapper, including 4 KiB PRG banking.

#[cfg(feature = "vrc6")]
use nes_expansion_vrc6::{Vrc6Audio, Vrc6Checkpoint};
use nes_hardware::{
    AudioEventSink, AudioSinkError, BusRead, ChannelDescriptor, CpuRead, CpuWrite, ExpansionChip,
    MasterTick, PpuRead, PpuWrite, ResetKind,
};

use crate::{
    banks, CartridgeMemory, Mapper, MapperCheckpoint, MapperCycleResult, MapperError, MapperId,
    Mirroring,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NsfConfig {
    pub load_address: u16,
    pub bank_init: [u8; 8],
    pub banked: bool,
    /// Banked FDS images use `CartridgeMemory::nsf_fds_banked` for shared writable banks.
    pub fds_audio: bool,
    /// NSF2 files with IRQ support expose the timer at $401B-$401D.
    pub irq_enabled: bool,
    /// The NSF header requests VRC6 and the host enabled VRC6 support.
    pub vrc6_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NsfCheckpoint {
    config: NsfConfig,
    banks: [u8; 8],
    fds_ram_banks: [u8; 2],
    irq_timer: Nsf2IrqTimer,
    #[cfg(feature = "vrc6")]
    vrc6_audio: Option<Vrc6Checkpoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Nsf2IrqTimer {
    reload: u16,
    count: u32,
    active: bool,
    irq: bool,
}

/// Plain-data NSF mapper state; the configuration comes from the NSF header and is not part
/// of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NsfMapperSnapshot {
    pub banks: [u8; 8],
    pub fds_ram_banks: [u8; 2],
    pub irq_reload: u16,
    pub irq_count: u32,
    pub irq_active: bool,
    pub irq_pending: bool,
    #[cfg(feature = "vrc6")]
    pub vrc6_audio: Option<nes_expansion_vrc6::Vrc6AudioSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NsfSnapshotError {
    /// The snapshot's expansion audio does not match the mapper's configuration.
    ExpansionMismatch,
}

impl std::fmt::Display for NsfSnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NSF mapper snapshot expansion audio does not match the configuration")
    }
}

impl std::error::Error for NsfSnapshotError {}

impl Nsf2IrqTimer {
    fn new() -> Self {
        Self {
            reload: u16::MAX,
            count: u32::from(u16::MAX),
            active: false,
            irq: false,
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn read(&mut self, address: u16, acknowledge: bool) -> Option<u8> {
        match address {
            0x401b => Some(self.reload as u8),
            0x401c => Some((self.reload >> 8) as u8),
            0x401d => {
                let status = (u8::from(self.irq) << 7) | u8::from(self.active);
                if acknowledge {
                    self.irq = false;
                }
                Some(status)
            }
            _ => None,
        }
    }

    fn write(&mut self, address: u16, value: u8) {
        match address {
            0x401b => self.reload = (self.reload & 0xff00) | u16::from(value),
            0x401c => self.reload = (self.reload & 0x00ff) | (u16::from(value) << 8),
            0x401d => {
                if !self.active {
                    self.count = u32::from(self.reload);
                }
                self.active = value & 1 != 0;
            }
            _ => {}
        }
    }

    fn clock_cpu_cycle(&mut self) {
        if !self.active {
            self.count = u32::from(self.reload);
        } else if self.count == 0 {
            self.irq = true;
            self.count = u32::from(self.reload);
        } else {
            self.count -= 1;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NsfMapper {
    config: NsfConfig,
    banks: [u8; 8],
    fds_ram_banks: [u8; 2],
    irq_timer: Nsf2IrqTimer,
    #[cfg(feature = "vrc6")]
    vrc6_audio: Option<Vrc6Audio>,
}

impl NsfMapper {
    pub fn new(config: NsfConfig) -> Self {
        #[cfg(feature = "vrc6")]
        let vrc6_audio = config.vrc6_enabled.then(Vrc6Audio::default);
        Self {
            banks: config.bank_init,
            fds_ram_banks: [config.bank_init[6], config.bank_init[7]],
            irq_timer: Nsf2IrqTimer::new(),
            #[cfg(feature = "vrc6")]
            vrc6_audio,
            config,
        }
    }

    /// Channels of the expansion chips this NSF routes to emulated audio.
    pub fn expansion_channels(&self) -> &[ChannelDescriptor] {
        #[cfg(feature = "vrc6")]
        if let Some(audio) = &self.vrc6_audio {
            return audio.channels();
        }
        &[]
    }

    /// Plain-data copy of the banking, IRQ timer and expansion audio state.
    pub fn snapshot(&self) -> NsfMapperSnapshot {
        NsfMapperSnapshot {
            banks: self.banks,
            fds_ram_banks: self.fds_ram_banks,
            irq_reload: self.irq_timer.reload,
            irq_count: self.irq_timer.count,
            irq_active: self.irq_timer.active,
            irq_pending: self.irq_timer.irq,
            #[cfg(feature = "vrc6")]
            vrc6_audio: self.vrc6_audio.as_ref().map(Vrc6Audio::snapshot),
        }
    }

    /// Applies a snapshot taken from a mapper with the same configuration.
    pub fn restore_snapshot(
        &mut self,
        snapshot: &NsfMapperSnapshot,
    ) -> Result<(), NsfSnapshotError> {
        #[cfg(feature = "vrc6")]
        match (&mut self.vrc6_audio, &snapshot.vrc6_audio) {
            (Some(audio), Some(state)) => audio.restore_snapshot(state),
            (None, None) => {}
            _ => return Err(NsfSnapshotError::ExpansionMismatch),
        }
        self.banks = snapshot.banks;
        self.fds_ram_banks = snapshot.fds_ram_banks;
        self.irq_timer = Nsf2IrqTimer {
            reload: snapshot.irq_reload,
            count: snapshot.irq_count,
            active: snapshot.irq_active,
            irq: snapshot.irq_pending,
        };
        Ok(())
    }

    #[cfg(feature = "vrc6")]
    fn is_vrc6_audio_address(&self, address: u16) -> bool {
        self.config.vrc6_enabled
            && matches!(
                address,
                0x9000..=0x9003 | 0xa000..=0xa002 | 0xb000..=0xb002
            )
    }

    fn prg_read(&self, mem: &CartridgeMemory, address: u16) -> BusRead {
        if !(0x8000..=0xffff).contains(&address) {
            return BusRead::OPEN;
        }
        let window = usize::from((address - 0x8000) / 0x1000);
        let offset = usize::from(address & 0x0fff);
        if self.config.banked {
            banks::read_bank(
                if self.config.fds_audio {
                    &mem.prg_ram
                } else {
                    &mem.prg_rom
                },
                usize::from(self.banks[window]),
                0x1000,
                offset,
            )
        } else {
            let index = usize::from(address - 0x8000);
            mem.prg_rom
                .get(index)
                .copied()
                .map_or(BusRead::OPEN, BusRead::full)
        }
    }

    fn ram_index(&self, address: u16) -> usize {
        let offset = usize::from(address - 0x6000);
        if self.config.fds_audio && self.config.banked {
            let slot = offset / 0x1000;
            usize::from(self.fds_ram_banks[slot]) * 0x1000 + offset % 0x1000
        } else {
            offset
        }
    }
}

impl Mapper for NsfMapper {
    fn id(&self) -> MapperId {
        MapperId::Nsf
    }

    fn reset(&mut self, _kind: ResetKind) {
        self.banks = self.config.bank_init;
        self.fds_ram_banks = [self.config.bank_init[6], self.config.bank_init[7]];
        self.irq_timer.reset();
        #[cfg(feature = "vrc6")]
        if let Some(audio) = &mut self.vrc6_audio {
            audio.reset(_kind);
        }
    }

    fn cpu_read(&mut self, mem: &CartridgeMemory, access: CpuRead) -> BusRead {
        if self.config.irq_enabled && (0x401b..=0x401d).contains(&access.address) {
            return self
                .irq_timer
                .read(access.address, true)
                .map_or(BusRead::OPEN, BusRead::full);
        }
        if (0x5ff8..=0x5fff).contains(&access.address) && self.config.banked {
            return BusRead::full(self.banks[usize::from(access.address - 0x5ff8)]);
        }
        if self.config.fds_audio
            && self.config.banked
            && (0x5ff6..=0x5ff7).contains(&access.address)
        {
            return BusRead::full(self.fds_ram_banks[usize::from(access.address - 0x5ff6)]);
        }
        if (0x6000..=0x7fff).contains(&access.address) {
            let index = self.ram_index(access.address);
            return mem
                .prg_ram
                .get(index)
                .copied()
                .map_or(BusRead::OPEN, BusRead::full);
        }
        self.prg_read(mem, access.address)
    }

    fn cpu_peek(&self, mem: &CartridgeMemory, address: u16) -> BusRead {
        if self.config.irq_enabled && (0x401b..=0x401d).contains(&address) {
            let mut timer = self.irq_timer;
            return timer
                .read(address, false)
                .map_or(BusRead::OPEN, BusRead::full);
        }
        if (0x5ff8..=0x5fff).contains(&address) && self.config.banked {
            return BusRead::full(self.banks[usize::from(address - 0x5ff8)]);
        }
        if self.config.fds_audio && self.config.banked && (0x5ff6..=0x5ff7).contains(&address) {
            return BusRead::full(self.fds_ram_banks[usize::from(address - 0x5ff6)]);
        }
        if (0x6000..=0x7fff).contains(&address) {
            return mem
                .prg_ram
                .get(self.ram_index(address))
                .copied()
                .map_or(BusRead::OPEN, BusRead::full);
        }
        self.prg_read(mem, address)
    }

    fn cpu_write(&mut self, mem: &mut CartridgeMemory, access: CpuWrite) {
        #[cfg(feature = "vrc6")]
        if self.is_vrc6_audio_address(access.address) {
            if let Some(audio) = &mut self.vrc6_audio {
                audio.write_register(access.address, access.value);
            }
            return;
        }

        if self.config.irq_enabled && (0x401b..=0x401d).contains(&access.address) {
            self.irq_timer.write(access.address, access.value);
        } else if self.config.banked && (0x5ff8..=0x5fff).contains(&access.address) {
            self.banks[usize::from(access.address - 0x5ff8)] = access.value;
        } else if self.config.fds_audio
            && self.config.banked
            && (0x5ff6..=0x5ff7).contains(&access.address)
        {
            self.fds_ram_banks[usize::from(access.address - 0x5ff6)] = access.value;
        } else if (0x6000..=0x7fff).contains(&access.address) {
            let index = self.ram_index(access.address);
            if let Some(byte) = mem.prg_ram.get_mut(index) {
                *byte = access.value;
            }
        } else if self.config.fds_audio && (0x8000..=0xdfff).contains(&access.address) {
            let index = if self.config.banked {
                let slot = usize::from((access.address - 0x8000) / 0x1000);
                usize::from(self.banks[slot]) * 0x1000 + usize::from(access.address & 0x0fff)
            } else {
                usize::from(access.address - 0x8000)
            };
            let backing = if self.config.banked {
                &mut mem.prg_ram
            } else {
                &mut mem.prg_rom
            };
            if let Some(byte) = backing.get_mut(index) {
                *byte = access.value;
            }
        }
    }

    fn cpu_write_with_sink(
        &mut self,
        mem: &mut CartridgeMemory,
        access: CpuWrite,
        _sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        #[cfg(feature = "vrc6")]
        if self.is_vrc6_audio_address(access.address) {
            if let Some(audio) = &mut self.vrc6_audio {
                audio.cpu_write(access, _sink)?;
            }
        } else {
            self.cpu_write(mem, access);
        }
        #[cfg(not(feature = "vrc6"))]
        self.cpu_write(mem, access);
        Ok(())
    }

    fn ppu_read(&mut self, _mem: &CartridgeMemory, _access: PpuRead) -> BusRead {
        BusRead::OPEN
    }

    fn ppu_write(&mut self, _mem: &mut CartridgeMemory, _access: PpuWrite) {}

    fn mirroring(&self) -> Mirroring {
        Mirroring::Horizontal
    }

    fn clock_cpu(
        &mut self,
        _at: MasterTick,
        _sink: &mut dyn AudioEventSink,
    ) -> Result<MapperCycleResult, AudioSinkError> {
        if self.config.irq_enabled {
            self.irq_timer.clock_cpu_cycle();
        }
        #[cfg(feature = "vrc6")]
        let vrc6_irq = self
            .vrc6_audio
            .as_mut()
            .map(|audio| audio.clock_cpu(_at, _sink))
            .transpose()?
            .is_some_and(|result| result.irq);
        #[cfg(not(feature = "vrc6"))]
        let vrc6_irq = false;
        Ok(MapperCycleResult {
            irq: (self.config.irq_enabled && self.irq_timer.irq) || vrc6_irq,
        })
    }

    fn expansion_audio(&mut self) -> Option<&mut dyn ExpansionChip> {
        #[cfg(feature = "vrc6")]
        {
            return self
                .vrc6_audio
                .as_mut()
                .map(|audio| audio as &mut dyn ExpansionChip);
        }
        #[cfg(not(feature = "vrc6"))]
        None
    }

    fn checkpoint(&self) -> MapperCheckpoint {
        MapperCheckpoint::Nsf(NsfCheckpoint {
            config: self.config.clone(),
            banks: self.banks,
            fds_ram_banks: self.fds_ram_banks,
            irq_timer: self.irq_timer,
            #[cfg(feature = "vrc6")]
            vrc6_audio: self.vrc6_audio.map(|audio| audio.checkpoint()),
        })
    }

    fn restore(&mut self, checkpoint: &MapperCheckpoint) -> Result<(), MapperError> {
        match checkpoint {
            MapperCheckpoint::Nsf(state) => {
                if state.config != self.config {
                    return Err(MapperError::CheckpointMismatch);
                }
                self.banks = state.banks;
                self.fds_ram_banks = state.fds_ram_banks;
                self.irq_timer = state.irq_timer;
                #[cfg(feature = "vrc6")]
                match (&mut self.vrc6_audio, &state.vrc6_audio) {
                    (Some(audio), Some(checkpoint)) => audio.restore(checkpoint),
                    (None, None) => {}
                    _ => return Err(MapperError::CheckpointMismatch),
                }
                Ok(())
            }
            _ => Err(MapperError::CheckpointMismatch),
        }
    }
}
