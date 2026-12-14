//! Declarative, timed no-BIOS startup profile for each supported CPU region.

use std::{error::Error, fmt};

use nes_apu::{Apu, RegisterError};
use nes_cpu::Registers;
use nes_hardware::{
    AudioEventSink, AudioSinkError, ClockProfile, CpuAccessKind, CpuWrite, MasterTick, Region,
    ResetKind,
};
use nsf_format::NsfFile;

use crate::{MemoryError, NsfMemory};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileWrite {
    pub cpu_cycle: u64,
    pub access: CpuWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeferredWrite {
    pub address: u16,
    pub value: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuEntryRegisters {
    pub registers: Registers,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupProfile {
    pub region: Region,
    pub clock: ClockProfile,
    pub entry: CpuEntryRegisters,
    writes: Vec<ProfileWrite>,
    /// The FDS initialization sequence is data-only until expansion-chip Phase 15.
    pub deferred_fds_writes: Option<[DeferredWrite; 4]>,
}

#[derive(Debug)]
pub enum StartupError {
    Memory(MemoryError),
    ApuRegister(RegisterError),
    EventSink(AudioSinkError),
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::ApuRegister(error) => error.fmt(f),
            Self::EventSink(error) => error.fmt(f),
        }
    }
}

impl Error for StartupError {}

impl From<MemoryError> for StartupError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl From<RegisterError> for StartupError {
    fn from(error: RegisterError) -> Self {
        Self::ApuRegister(error)
    }
}

impl From<AudioSinkError> for StartupError {
    fn from(error: AudioSinkError) -> Self {
        Self::EventSink(error)
    }
}

impl StartupProfile {
    pub fn new(file: &NsfFile<'_>, region: Region) -> Self {
        let clock = ClockProfile::for_region(region);
        let header = file.header();
        let mut writes = Vec::new();
        for address in 0x4000..=0x4013 {
            push_write(&mut writes, clock, address, 0);
        }
        push_write(&mut writes, clock, 0x4015, 0x00);
        push_write(&mut writes, clock, 0x4015, 0x0f);
        push_write(&mut writes, clock, 0x4017, 0x40);

        if file.features().banked {
            for (slot, &bank) in header.banks.unwrap_or([0; 8]).iter().enumerate() {
                push_write(&mut writes, clock, 0x5ff8 + slot as u16, bank);
            }
            if header.expansion_bits & (1 << 2) != 0 {
                push_write(
                    &mut writes,
                    clock,
                    0x5ff6,
                    header.banks.unwrap_or([0; 8])[6],
                );
                push_write(
                    &mut writes,
                    clock,
                    0x5ff7,
                    header.banks.unwrap_or([0; 8])[7],
                );
            }
        }

        let deferred_fds_writes = (header.expansion_bits & (1 << 2) != 0).then_some([
            DeferredWrite {
                address: 0x4023,
                value: 0x00,
            },
            DeferredWrite {
                address: 0x4023,
                value: 0x83,
            },
            DeferredWrite {
                address: 0x4080,
                value: 0x80,
            },
            DeferredWrite {
                address: 0x408a,
                value: 0xe8,
            },
        ]);
        Self {
            region,
            clock,
            entry: CpuEntryRegisters {
                registers: Registers {
                    pc: header.init_address,
                    a: header.starting_song,
                    x: u8::from(region == Region::Pal),
                    y: 0,
                    sp: 0xfd,
                    p: 0x26,
                },
            },
            writes,
            deferred_fds_writes,
        }
    }

    pub fn writes(&self) -> &[ProfileWrite] {
        &self.writes
    }

    /// Reinitialize memory and the base APU, then replay each startup bus write at its
    /// declared CPU-cycle boundary. This is also the full per-track reinitialization path.
    pub fn apply(
        &self,
        file: &NsfFile<'_>,
        memory: &mut NsfMemory,
        apu: &mut Apu,
        sink: &mut impl AudioEventSink,
    ) -> Result<(), StartupError> {
        self.apply_at(file, memory, apu, sink, 0)
    }

    /// Reinitialize memory and the base APU at a later CPU-cycle boundary.
    pub fn apply_at(
        &self,
        file: &NsfFile<'_>,
        memory: &mut NsfMemory,
        apu: &mut Apu,
        sink: &mut impl AudioEventSink,
        origin_cpu_cycle: u64,
    ) -> Result<(), StartupError> {
        memory.reload(file)?;
        apu.reset(ResetKind::PowerOn);
        memory.publish_snapshots(self.clock.cpu_cycle_start(origin_cpu_cycle), sink)?;
        for write in &self.writes {
            let access = CpuWrite {
                at: self
                    .clock
                    .cpu_cycle_start(origin_cpu_cycle.saturating_add(write.cpu_cycle)),
                ..write.access
            };
            match access.address {
                0x4000..=0x4013 | 0x4015 | 0x4017 => apu.cpu_write(access, sink)?,
                _ => memory.write_with_sink(access, sink)?,
            }
            apu.clock_cpu(access.at, sink)?;
            memory.clock_cpu(access.at, sink)?;
        }
        Ok(())
    }
}

fn push_write(writes: &mut Vec<ProfileWrite>, clock: ClockProfile, address: u16, value: u8) {
    let cpu_cycle = writes.len() as u64;
    writes.push(ProfileWrite {
        cpu_cycle,
        access: CpuWrite {
            address,
            value,
            at: MasterTick(cpu_cycle * u64::from(clock.cpu_divisor)),
            kind: CpuAccessKind::Data,
        },
    });
}
