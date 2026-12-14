//! 2A03/2A07 APU hardware model.
//!
//! The host performs the CPU bus access of a cycle first (`cpu_write`, `cpu_read`) and then
//! calls `clock_cpu` once for that cycle. Behavior follows the documented hardware; details
//! the hardware sources leave open follow Mesen 2 (see
//! `design-docs/nsf-imp/nsf-reference-differences.md`).
//!
//! Events: `clock_cpu` publishes every change of its cycle, whether a register write or the
//! clock caused it, stamped with that cycle's tick. Per channel the order is `Shape`, `Period`,
//! `Volume`, `Gate`, `PhaseReset`, `DacLevel`; values are published only when they differ from
//! the last published one, and `PhaseReset` on every sequencer restart. A consumer therefore
//! learns duty, period, volume, gating and restarts without decoding registers.
//!
//! Implemented channels: pulse, triangle, noise and DMC, with frame sequencing and status.

mod dmc;
mod envelope;
mod frame;
mod length;
mod noise;
mod pulse;
mod snapshot;
mod sweep;
mod triangle;

use std::fmt;

use nes_hardware::{
    AudioEventPayload, AudioEventSink, AudioSinkError, BusRead, ChannelDescriptor, ChannelId,
    ChannelKind, ChannelSnapshot, ChipId, ClockProfile, CpuRead, CpuWrite, MasterTick, PeriodRule,
    ResetKind, ShapeEvent, TimedAudioEvent, MAX_EVENTS_PER_CPU_CYCLE,
};

pub use dmc::{DmcFetchError, DmcState};
pub use envelope::EnvelopeState;
pub use frame::FrameState;
pub use length::LengthState;
pub use noise::NoiseState;
pub use pulse::PulseState;
pub use snapshot::{
    ApuSnapshot, DmcSnapshot, EnvelopeSnapshot, FrameSnapshot, LengthSnapshot, NoiseSnapshot,
    PublishedSnapshot, PulseSnapshot, SweepSnapshot, TriangleSnapshot,
};
pub use triangle::TriangleState;

use dmc::Dmc;
use frame::{FrameClock, FrameSequencer};
use noise::Noise;
use pulse::Pulse;
use triangle::Triangle;

/// CPU addresses the APU decodes for writes, except `$4014` and `$4016`.
pub const REGISTERS: std::ops::RangeInclusive<u16> = 0x4000..=0x4017;

const fn channel(index: u8) -> ChannelId {
    ChannelId::new(ChipId::Apu, index)
}

const PULSE_PERIOD: PeriodRule = PeriodRule::Linear {
    cpu_cycles_per_step: 2,
    offset: 1,
    steps_per_cycle: 8,
};

/// The five APU channels in `ChannelId` index order.
pub const CHANNELS: [ChannelDescriptor; 5] = [
    ChannelDescriptor {
        id: channel(0),
        kind: ChannelKind::Pulse,
        name: "Pulse 1",
        dac_bits: 4,
        period_rule: PULSE_PERIOD,
    },
    ChannelDescriptor {
        id: channel(1),
        kind: ChannelKind::Pulse,
        name: "Pulse 2",
        dac_bits: 4,
        period_rule: PULSE_PERIOD,
    },
    ChannelDescriptor {
        id: channel(2),
        kind: ChannelKind::Triangle,
        name: "Triangle",
        dac_bits: 4,
        period_rule: PeriodRule::Linear {
            cpu_cycles_per_step: 1,
            offset: 1,
            steps_per_cycle: 32,
        },
    },
    ChannelDescriptor {
        id: channel(3),
        kind: ChannelKind::Noise,
        name: "Noise",
        dac_bits: 4,
        period_rule: PeriodRule::Unpitched,
    },
    ChannelDescriptor {
        id: channel(4),
        kind: ChannelKind::Dmc,
        name: "DMC",
        dac_bits: 7,
        period_rule: PeriodRule::Unpitched,
    },
];

/// Events one `cpu_write`, `clock_cpu` or `publish_snapshots` call can publish at most: each
/// pulse channel's six kinds, triangle's three, noise's five and DMC's three.
pub const MAX_EVENTS_PER_CALL: usize = 2 * 6 + 3 + 5 + 3;

const _: () = assert!(MAX_EVENTS_PER_CALL <= MAX_EVENTS_PER_CPU_CYCLE);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterError {
    /// The address is not an APU register.
    NotApuRegister(u16),
    /// The event sink is full. Reserved: the APU publishes a write's events from the
    /// `clock_cpu` call of the same cycle, so `cpu_write` does not return it at present.
    Sink(AudioSinkError),
}

impl fmt::Display for RegisterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegisterError::NotApuRegister(address) => {
                write!(f, "${address:04X} is not an APU register")
            }
            RegisterError::Sink(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RegisterError {}

impl From<AudioSinkError> for RegisterError {
    fn from(error: AudioSinkError) -> RegisterError {
        RegisterError::Sink(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApuCheckpointError {
    ProfileMismatch,
}

impl fmt::Display for ApuCheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProfileMismatch => {
                f.write_str("APU checkpoint was created for a different clock profile")
            }
        }
    }
}

impl std::error::Error for ApuCheckpointError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApuSnapshotError {
    InvalidFrameStep,
}

impl fmt::Display for ApuSnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFrameStep => f.write_str("APU snapshot frame-sequencer step is invalid"),
        }
    }
}

impl std::error::Error for ApuSnapshotError {}

/// Outputs of one APU clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ApuCycleResult {
    /// The APU asserts its IRQ output.
    pub irq: bool,
    /// One sample-byte request for the host's DMA unit.
    pub dmc_fetch_request: Option<nes_hardware::DmcFetchRequest>,
    /// The host must cancel an outstanding DMC DMA and clear its fetch request.
    pub cancel_dmc_dma: bool,
}

/// Opaque, complete APU state captured by [`Apu::checkpoint`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ApuCheckpoint(Apu);

/// Values last published for a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct Published {
    duty: u8,
    period: u16,
    volume: u8,
    gate: bool,
    level: u8,
    /// The sequencer restarted and its `PhaseReset` is not published yet.
    phase_reset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct TrianglePublished {
    period: u16,
    gate: bool,
    level: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct NoisePublished {
    period: u16,
    volume: u8,
    gate: bool,
    short_mode: bool,
    level: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct DmcPublished {
    period: u16,
    gate: bool,
    level: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Apu {
    profile: ClockProfile,
    last_frame_register: u8,
    pulses: [Pulse; 2],
    published: [Published; 2],
    triangle: Triangle,
    triangle_published: TrianglePublished,
    noise: Noise,
    noise_published: NoisePublished,
    dmc: Dmc,
    dmc_published: DmcPublished,
    frame: FrameSequencer,
    /// True on the CPU cycles where a `$4017` write takes the longer delay.
    between_apu_cycles: bool,
}

impl Apu {
    /// Creates the documented power-on state without advancing an APU cycle.
    ///
    /// The frame sequencer starts as if `$4017 = $00` were just written; the host clocks it
    /// normally from the first CPU cycle. Power-on cycles before CPU execution belong to the
    /// host, not this reusable hardware model.
    pub fn new(profile: ClockProfile) -> Apu {
        let mut apu = Apu {
            profile,
            last_frame_register: 0,
            pulses: [Pulse::new(true), Pulse::new(false)],
            published: [Published::default(); 2],
            triangle: Triangle::new(),
            triangle_published: TrianglePublished::default(),
            noise: Noise::new(profile.region),
            noise_published: NoisePublished::default(),
            dmc: Dmc::new(profile.region),
            dmc_published: DmcPublished::default(),
            frame: FrameSequencer::new(profile.region),
            between_apu_cycles: true,
        };
        for index in 0..2 {
            apu.mark_published(index);
        }
        apu.mark_triangle_published();
        apu.mark_noise_published();
        apu
    }

    /// Applies a power-on or soft reset without advancing a CPU cycle.
    ///
    /// A soft reset writes `$4015 = $00`, then restarts the frame sequencer as if `$4017 = $00`
    /// were written, preserving the existing five-step mode. The frame-counter write delay and
    /// DMC disable delay continue through `clock_cpu`.
    pub fn reset(&mut self, kind: ResetKind) {
        match kind {
            ResetKind::PowerOn => *self = Self::new(self.profile),
            ResetKind::Soft => {
                self.write_status(0);
                let mode = self.last_frame_register & 0x80;
                self.frame.reset(mode, self.between_apu_cycles);
            }
        }
    }

    /// Captures all channel, sequencer, pending-DMA and event-publication state.
    pub fn checkpoint(&self) -> ApuCheckpoint {
        ApuCheckpoint(self.clone())
    }

    /// Restores a checkpoint created for the same clock profile.
    pub fn restore(&mut self, checkpoint: &ApuCheckpoint) -> Result<(), ApuCheckpointError> {
        if self.profile != checkpoint.0.profile {
            return Err(ApuCheckpointError::ProfileMismatch);
        }
        *self = checkpoint.0.clone();
        Ok(())
    }

    /// Plain-data copy of the complete state; see [`ApuSnapshot`].
    pub fn snapshot(&self) -> ApuSnapshot {
        let pulse = |index: usize| {
            let mut snapshot = self.pulses[index].snapshot();
            let p = self.published[index];
            snapshot.published = PublishedSnapshot {
                duty: p.duty,
                period: p.period,
                volume: p.volume,
                gate: p.gate,
                level: p.level,
                phase_reset: p.phase_reset,
                ..PublishedSnapshot::default()
            };
            snapshot
        };
        let mut triangle = self.triangle.snapshot();
        let t = self.triangle_published;
        triangle.published = PublishedSnapshot {
            period: t.period,
            gate: t.gate,
            level: t.level,
            ..PublishedSnapshot::default()
        };
        let mut noise = self.noise.snapshot();
        let n = self.noise_published;
        noise.published = PublishedSnapshot {
            period: n.period,
            volume: n.volume,
            gate: n.gate,
            short_mode: n.short_mode,
            level: n.level,
            ..PublishedSnapshot::default()
        };
        let mut dmc = self.dmc.snapshot();
        let d = self.dmc_published;
        dmc.published = PublishedSnapshot {
            period: d.period,
            gate: d.gate,
            level: d.level,
            ..PublishedSnapshot::default()
        };
        ApuSnapshot {
            last_frame_register: self.last_frame_register,
            between_apu_cycles: self.between_apu_cycles,
            pulses: [pulse(0), pulse(1)],
            triangle,
            noise,
            dmc,
            frame: self.frame.snapshot(),
        }
    }

    /// Applies a snapshot, keeping this APU's clock profile. Published values are restored
    /// too, so no events are emitted. Fails, leaving the APU unchanged, when the frame
    /// sequencer step is out of range.
    pub fn restore_snapshot(&mut self, snapshot: &ApuSnapshot) -> Result<(), ApuSnapshotError> {
        let mut frame = self.frame.clone();
        if !frame.restore_snapshot(&snapshot.frame) {
            return Err(ApuSnapshotError::InvalidFrameStep);
        }
        self.frame = frame;
        self.last_frame_register = snapshot.last_frame_register;
        self.between_apu_cycles = snapshot.between_apu_cycles;
        for (index, s) in snapshot.pulses.iter().enumerate() {
            self.pulses[index].restore_snapshot(s);
            let p = s.published;
            self.published[index] = Published {
                duty: p.duty,
                period: p.period,
                volume: p.volume,
                gate: p.gate,
                level: p.level,
                phase_reset: p.phase_reset,
            };
        }
        self.triangle = Triangle::from_snapshot(&snapshot.triangle);
        let t = snapshot.triangle.published;
        self.triangle_published = TrianglePublished {
            period: t.period,
            gate: t.gate,
            level: t.level,
        };
        self.noise.restore_snapshot(&snapshot.noise);
        let n = snapshot.noise.published;
        self.noise_published = NoisePublished {
            period: n.period,
            volume: n.volume,
            gate: n.gate,
            short_mode: n.short_mode,
            level: n.level,
        };
        self.dmc.restore_snapshot(&snapshot.dmc);
        let d = snapshot.dmc.published;
        self.dmc_published = DmcPublished {
            period: d.period,
            gate: d.gate,
            level: d.level,
        };
        Ok(())
    }

    /// CPU read. `$4015` drives its status bits except bit 5, which remains open bus.
    pub fn cpu_read(&mut self, access: CpuRead) -> BusRead {
        if access.address == 0x4015 {
            let status = self.status();
            self.frame.read_clear(self.between_apu_cycles);
            BusRead::partial(status, 0xDF)
        } else {
            BusRead::OPEN
        }
    }

    /// Diagnostic read without side effects.
    pub fn cpu_peek(&self, address: u16) -> BusRead {
        if address == 0x4015 {
            BusRead::partial(self.status(), 0xDF)
        } else {
            BusRead::OPEN
        }
    }

    fn status(&self) -> u8 {
        u8::from(self.pulses[0].state().length.counter > 0)
            | (u8::from(self.pulses[1].state().length.counter > 0) << 1)
            | (u8::from(self.triangle.state().length.counter > 0) << 2)
            | (u8::from(self.noise.state().length.counter > 0) << 3)
            | (u8::from(self.dmc.status()) << 4)
            | (u8::from(self.frame.irq_flag()) << 6)
            | (u8::from(self.dmc.irq()) << 7)
    }

    /// CPU write to `$4000-$4013`, `$4015` or `$4017`. The write takes effect now; its events
    /// are published by the `clock_cpu` call of the same cycle, after the clock's own changes
    /// are known, so each channel's events of one cycle keep the fixed order.
    pub fn cpu_write(
        &mut self,
        access: CpuWrite,
        _sink: &mut dyn AudioEventSink,
    ) -> Result<(), RegisterError> {
        match access.address {
            0x4000..=0x4003 => self.write_pulse(0, access.address as u8, access.value),
            0x4004..=0x4007 => self.write_pulse(1, access.address as u8, access.value),
            0x4008..=0x400b => self
                .triangle
                .write((access.address - 0x4008) as u8, access.value),
            0x400c..=0x400f => self
                .noise
                .write((access.address - 0x400c) as u8, access.value),
            0x4010 => self.dmc.write_control(access.value),
            0x4011 => self.dmc.write_output(access.value),
            0x4012 => self.dmc.write_sample_address(access.value),
            0x4013 => self.dmc.write_sample_length(access.value),
            0x4015 => self.write_status(access.value),
            0x4017 => self.write_frame_counter(access.value),
            address => return Err(RegisterError::NotApuRegister(address)),
        }
        Ok(())
    }

    fn write_status(&mut self, value: u8) {
        self.pulses[0].set_enabled(value & 0x01 != 0);
        self.pulses[1].set_enabled(value & 0x02 != 0);
        self.triangle.set_enabled(value & 0x04 != 0);
        self.noise.set_enabled(value & 0x08 != 0);
        self.dmc
            .set_enabled(value & 0x10 != 0, self.between_apu_cycles);
        self.dmc.clear_irq();
    }

    fn write_frame_counter(&mut self, value: u8) {
        self.last_frame_register = value;
        self.frame.write(value, self.between_apu_cycles);
    }

    fn write_pulse(&mut self, index: usize, register: u8, value: u8) {
        self.pulses[index].write(register, value);
        if register & 3 == 3 {
            self.published[index].phase_reset = true;
        }
    }

    /// Advances the APU by one CPU cycle, after that cycle's bus access, and publishes the
    /// cycle's events.
    pub fn clock_cpu(
        &mut self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<ApuCycleResult, AudioSinkError> {
        self.clock_channels();
        let dmc_result = self.dmc.clock_cpu();
        self.between_apu_cycles = !self.between_apu_cycles;
        self.publish_changes(at, sink)?;
        Ok(ApuCycleResult {
            irq: self.irq(),
            dmc_fetch_request: dmc_result.request,
            cancel_dmc_dma: dmc_result.cancel_dma,
        })
    }

    fn clock_channels(&mut self) {
        let clock = self.frame.clock();
        if clock != FrameClock::None {
            for pulse in &mut self.pulses {
                pulse.clock_envelope();
            }
            self.triangle.clock_linear_counter();
            self.noise.clock_envelope();
        }
        if clock == FrameClock::Half {
            for pulse in &mut self.pulses {
                pulse.clock_length();
            }
            for pulse in &mut self.pulses {
                pulse.clock_sweep();
            }
            self.triangle.clock_length();
            self.noise.clock_length();
        }
        for pulse in &mut self.pulses {
            pulse.apply_pending_length();
            pulse.clock_timer();
        }
        self.triangle.apply_pending_length();
        self.triangle.clock_timer();
        self.noise.apply_pending_length();
        self.noise.clock_timer();
    }

    /// Publishes each pulse channel's changed values in the fixed order. A value is recorded
    /// as published only after its push succeeds, so a call that fails on a full sink is
    /// completed by the next call.
    fn publish_changes(
        &mut self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        for (index, pulse) in self.pulses.iter().enumerate() {
            let published = &mut self.published[index];
            let state = pulse.state();
            let mut push =
                |payload| sink.push(TimedAudioEvent::new(at, channel(index as u8), payload));
            if state.duty != published.duty {
                push(AudioEventPayload::Shape(ShapeEvent::Duty(state.duty)))?;
                published.duty = state.duty;
            }
            if state.period != published.period {
                push(AudioEventPayload::Period(u32::from(state.period)))?;
                published.period = state.period;
            }
            if state.volume != published.volume {
                push(AudioEventPayload::Volume(state.volume))?;
                published.volume = state.volume;
            }
            if state.gate != published.gate {
                push(AudioEventPayload::Gate(state.gate))?;
                published.gate = state.gate;
            }
            if published.phase_reset {
                push(AudioEventPayload::PhaseReset)?;
                published.phase_reset = false;
            }
            if state.output != published.level {
                push(AudioEventPayload::DacLevel(u16::from(state.output)))?;
                published.level = state.output;
            }
        }
        let state = self.triangle.state();
        let published = &mut self.triangle_published;
        let mut push = |payload| sink.push(TimedAudioEvent::new(at, channel(2), payload));
        if state.period != published.period {
            push(AudioEventPayload::Period(u32::from(state.period)))?;
            published.period = state.period;
        }
        if state.gate != published.gate {
            push(AudioEventPayload::Gate(state.gate))?;
            published.gate = state.gate;
        }
        if state.output != published.level {
            push(AudioEventPayload::DacLevel(u16::from(state.output)))?;
            published.level = state.output;
        }
        let state = self.noise.state();
        let published = &mut self.noise_published;
        let mut push = |payload| sink.push(TimedAudioEvent::new(at, channel(3), payload));
        if state.short_mode != published.short_mode {
            push(AudioEventPayload::Shape(ShapeEvent::NoiseMode {
                short: state.short_mode,
            }))?;
            published.short_mode = state.short_mode;
        }
        if state.period != published.period {
            push(AudioEventPayload::Period(u32::from(state.period)))?;
            published.period = state.period;
        }
        if state.volume != published.volume {
            push(AudioEventPayload::Volume(state.volume))?;
            published.volume = state.volume;
        }
        if state.gate != published.gate {
            push(AudioEventPayload::Gate(state.gate))?;
            published.gate = state.gate;
        }
        if state.output != published.level {
            push(AudioEventPayload::DacLevel(u16::from(state.output)))?;
            published.level = state.output;
        }
        let state = self.dmc.state();
        let published = &mut self.dmc_published;
        let mut push = |payload| sink.push(TimedAudioEvent::new(at, channel(4), payload));
        if state.period != published.period {
            push(AudioEventPayload::Period(u32::from(state.period)))?;
            published.period = state.period;
        }
        if state.gate != published.gate {
            push(AudioEventPayload::Gate(state.gate))?;
            published.gate = state.gate;
        }
        if state.output != published.level {
            push(AudioEventPayload::DacLevel(u16::from(state.output)))?;
            published.level = state.output;
        }
        Ok(())
    }

    /// Records pulse `index`'s current values as published, keeping a pending `PhaseReset`.
    fn mark_published(&mut self, index: usize) {
        let state = self.pulses[index].state();
        let published = &mut self.published[index];
        published.duty = state.duty;
        published.period = state.period;
        published.volume = state.volume;
        published.gate = state.gate;
        published.level = state.output;
    }

    fn mark_triangle_published(&mut self) {
        let state = self.triangle.state();
        self.triangle_published = TrianglePublished {
            period: state.period,
            gate: state.gate,
            level: state.output,
        };
    }

    fn mark_noise_published(&mut self) {
        let state = self.noise.state();
        self.noise_published = NoisePublished {
            period: state.period,
            volume: state.volume,
            gate: state.gate,
            short_mode: state.short_mode,
            level: state.output,
        };
    }

    fn mark_dmc_published(&mut self) {
        let state = self.dmc.state();
        self.dmc_published = DmcPublished {
            period: state.period,
            gate: state.gate,
            level: state.output,
        };
    }

    /// Publishes one `Snapshot` event per implemented channel at `at`.
    pub fn publish_snapshots(
        &mut self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        for index in 0..self.pulses.len() {
            let state = self.pulses[index].state();
            sink.push(TimedAudioEvent::new(
                at,
                channel(index as u8),
                AudioEventPayload::Snapshot(ChannelSnapshot {
                    dac_level: u16::from(state.output),
                    period: u32::from(state.period),
                    volume: state.volume,
                    gate: state.gate,
                    shape: Some(ShapeEvent::Duty(state.duty)),
                }),
            ))?;
            self.mark_published(index);
        }
        let state = self.triangle.state();
        sink.push(TimedAudioEvent::new(
            at,
            channel(2),
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: u16::from(state.output),
                period: u32::from(state.period),
                volume: state.volume,
                gate: state.gate,
                shape: None,
            }),
        ))?;
        self.mark_triangle_published();
        let state = self.noise.state();
        sink.push(TimedAudioEvent::new(
            at,
            channel(3),
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: u16::from(state.output),
                period: u32::from(state.period),
                volume: state.volume,
                gate: state.gate,
                shape: Some(ShapeEvent::NoiseMode {
                    short: state.short_mode,
                }),
            }),
        ))?;
        self.mark_noise_published();
        let state = self.dmc.state();
        sink.push(TimedAudioEvent::new(
            at,
            channel(4),
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: u16::from(state.output),
                period: u32::from(state.period),
                volume: 0,
                gate: state.gate,
                shape: None,
            }),
        ))?;
        self.mark_dmc_published();
        Ok(())
    }

    /// The APU's IRQ output.
    pub fn irq(&self) -> bool {
        self.frame.irq() || self.dmc.irq()
    }

    /// Diagnostic view of pulse channel `index` (0 or 1).
    pub fn pulse(&self, index: usize) -> Option<PulseState> {
        self.pulses.get(index).map(Pulse::state)
    }

    /// Diagnostic view of the triangle channel.
    pub fn triangle(&self) -> TriangleState {
        self.triangle.state()
    }

    /// Diagnostic view of the noise channel.
    pub fn noise(&self) -> NoiseState {
        self.noise.state()
    }

    /// Diagnostic view of the frame sequencer.
    pub fn frame(&self) -> FrameState {
        self.frame.state()
    }

    /// Diagnostic view of the DMC channel.
    pub fn dmc(&self) -> DmcState {
        self.dmc.state()
    }

    /// Supplies a byte read by the host on the request's DMA get cycle.
    pub fn complete_dmc_fetch(
        &mut self,
        completion: nes_hardware::DmcFetchCompletion,
    ) -> Result<(), DmcFetchError> {
        self.dmc.complete_fetch(completion)
    }

    /// Clears the outstanding fetch after the host cancels its DMA request.
    pub fn cancel_dmc_fetch(&mut self) {
        self.dmc.cancel_fetch();
    }
}
