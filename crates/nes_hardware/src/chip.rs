//! Chip and channel identity, channel descriptors and the expansion-chip contract.

use std::fmt;
use std::ops::RangeInclusive;

use crate::bus::{BusRead, CpuRead, CpuWrite, ResetKind};
use crate::clock::{ClockProfile, MasterTick};
use crate::sink::{AudioEventSink, AudioSinkError};

/// Sound chip identity. Values match the FNS chip IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ChipId {
    Apu = 0,
    Vrc6 = 1,
    Vrc7 = 2,
    Fds = 3,
    Mmc5 = 4,
    N163 = 5,
    S5b = 6,
}

impl ChipId {
    pub const ALL: [ChipId; 7] = [
        ChipId::Apu,
        ChipId::Vrc6,
        ChipId::Vrc7,
        ChipId::Fds,
        ChipId::Mmc5,
        ChipId::N163,
        ChipId::S5b,
    ];

    pub fn from_u8(value: u8) -> Option<ChipId> {
        ChipId::ALL.get(usize::from(value)).copied()
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Number of channels the chip exposes (Section 3.1 of the contracts).
    pub fn channel_count(self) -> u8 {
        match self {
            ChipId::Apu => 5,
            ChipId::Vrc6 => 3,
            ChipId::Vrc7 => 6,
            ChipId::Fds => 1,
            ChipId::Mmc5 => 3,
            ChipId::N163 => 8,
            ChipId::S5b => 3,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ChipId::Apu => "APU",
            ChipId::Vrc6 => "VRC6",
            ChipId::Vrc7 => "VRC7",
            ChipId::Fds => "FDS",
            ChipId::Mmc5 => "MMC5",
            ChipId::N163 => "N163",
            ChipId::S5b => "5B",
        }
    }
}

impl fmt::Display for ChipId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One channel of one chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChannelId {
    pub chip: ChipId,
    pub index: u8,
}

impl ChannelId {
    pub const fn new(chip: ChipId, index: u8) -> ChannelId {
        ChannelId { chip, index }
    }

    pub fn is_valid(self) -> bool {
        self.index < self.chip.channel_count()
    }
}

impl fmt::Display for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.chip, self.index)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ChannelKind {
    Pulse,
    Triangle,
    Noise,
    Dmc,
    Sawtooth,
    Fm,
    Wave,
    Pcm,
    Tone,
}

/// How a channel's `Period` event value maps to pitch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PeriodRule {
    /// `frequency = cpu_hz / (cpu_cycles_per_step * (period + offset) * steps_per_cycle)`.
    Linear {
        cpu_cycles_per_step: u32,
        offset: u32,
        steps_per_cycle: u32,
    },
    /// Pitch derives from chip-specific state (for example VRC7 F-number/block); chip events
    /// carry the details.
    ChipSpecific,
    /// The channel has no meaningful pitch.
    Unpitched,
}

impl PeriodRule {
    /// Output waveform frequency for `period`, when defined. Pitch metadata only, never timing.
    pub fn frequency_hz(&self, profile: &ClockProfile, period: u32) -> Option<f64> {
        match *self {
            PeriodRule::Linear {
                cpu_cycles_per_step,
                offset,
                steps_per_cycle,
            } => {
                let cpu = profile.cpu_hz();
                let cycles = f64::from(cpu_cycles_per_step)
                    * (f64::from(period) + f64::from(offset))
                    * f64::from(steps_per_cycle);
                if cycles <= 0.0 {
                    return None;
                }
                Some(cpu.num() as f64 / cpu.den() as f64 / cycles)
            }
            PeriodRule::ChipSpecific | PeriodRule::Unpitched => None,
        }
    }
}

/// Static facts about one channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChannelDescriptor {
    pub id: ChannelId,
    pub kind: ChannelKind,
    pub name: &'static str,
    /// Native DAC resolution in bits.
    pub dac_bits: u8,
    pub period_rule: PeriodRule,
}

impl ChannelDescriptor {
    /// Largest native DAC level.
    pub fn dac_max(&self) -> u16 {
        if self.dac_bits >= 16 {
            u16::MAX
        } else {
            (1u16 << self.dac_bits) - 1
        }
    }
}

/// Per-CPU-cycle outputs of an expansion chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ExpansionCycleResult {
    /// The chip asserts its IRQ output this cycle.
    pub irq: bool,
}

/// Contract every `nes_expansion_*` chip implements so a cartridge mapper or an NSF host can
/// own it. Methods take `&mut dyn AudioEventSink` to keep the trait object-safe.
pub trait ExpansionChip {
    fn chip_id(&self) -> ChipId;
    fn channels(&self) -> &[ChannelDescriptor];
    /// CPU address ranges the chip decodes in its default (NSF) layout.
    fn register_ranges(&self) -> &[RangeInclusive<u16>];
    /// Upper bound on events emitted by one write or one clock.
    fn max_events_per_cycle(&self) -> usize;

    fn reset(&mut self, kind: ResetKind);
    fn cpu_read(&mut self, access: CpuRead) -> BusRead;
    fn cpu_peek(&self, address: u16) -> BusRead;
    fn cpu_write(
        &mut self,
        access: CpuWrite,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError>;
    fn clock_cpu(
        &mut self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<ExpansionCycleResult, AudioSinkError>;
    /// Publishes one `Snapshot` event per channel at `at`.
    fn publish_snapshots(
        &self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError>;
}
