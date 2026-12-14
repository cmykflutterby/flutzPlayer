//! Shared NES/Famicom hardware contracts.
//!
//! Small plain types every hardware crate, renderer and host agrees on: region clock profiles,
//! master-tick timestamps, CPU/PPU bus accesses, DMA requests, chip and channel identity, the
//! expansion-chip contract, timed audio events and bounded event sinks.

pub mod apu_state;
pub mod bus;
pub mod checkpoint;
pub mod chip;
pub mod clock;
pub mod dma;
pub mod event;
pub mod exec;
pub mod sink;

pub use apu_state::{ApuGeneratorState, Vrc6GeneratorState};
pub use bus::{
    BusRead, CpuAccessKind, CpuBusCycle, CpuPins, CpuRead, CpuWrite, PpuRead, PpuWrite, ResetKind,
};
pub use checkpoint::StateHash;
pub use chip::{
    ChannelDescriptor, ChannelId, ChannelKind, ChipId, ExpansionChip, ExpansionCycleResult,
    PeriodRule,
};
pub use clock::{
    ClockDomain, ClockProfile, DeadlineSchedule, MasterTick, ProfileError, Ratio, Region,
};
pub use dma::{DmcDmaPhase, DmcFetchCompletion, DmcFetchRequest, OamDmaRequest};
pub use event::{
    check_event_window, vrc6, AudioEventPayload, ChannelSnapshot, ChipEvent, EventOrderError,
    ShapeEvent, TimedAudioEvent,
};
pub use exec::{ExecutionBudget, RunReport, StopReason};
pub use sink::{
    AudioEventSink, AudioSinkError, BoundedEventBuffer, NullEventSink, MAX_EVENTS_PER_CPU_CYCLE,
};
