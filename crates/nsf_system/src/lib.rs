//! NSF machine: startup, scheduling and clock coordination.

/// The file model [`NsfMachine`] loads from, re-exported so callers parse with the same crate.
pub use nsf_format;

mod machine;
mod memory;
mod startup;

pub use machine::{
    ExecutionBudget, MachineCheckpointError, MachineCycle, MachineError, MachineSnapshotError,
    Nsf2InitStage, NsfMachine, NsfMachineCheckpoint, NsfMachineSnapshot, PlayerRoutine, RunReport,
    StopReason,
};
pub use memory::{
    AddressRange, MemoryCheckpointError, MemoryError, MemorySnapshotError, NsfMemory,
    NsfMemoryCheckpoint, NsfMemorySnapshot, SidestepEntry, SidestepReport,
};
pub use startup::{CpuEntryRegisters, DeferredWrite, ProfileWrite, StartupError, StartupProfile};

/// Component snapshot types that make up an [`NsfMachineSnapshot`], re-exported so callers
/// can read and build snapshots without depending on each component crate.
pub mod snapshot {
    pub use nes_apu::{
        ApuSnapshot, DmcSnapshot, EnvelopeSnapshot, FrameSnapshot, LengthSnapshot, NoiseSnapshot,
        PublishedSnapshot, PulseSnapshot, SweepSnapshot, TriangleSnapshot,
    };
    pub use nes_cpu::{CpuSnapshot, Registers};
    #[cfg(feature = "vrc6")]
    pub use nes_expansion_vrc6::{
        PulseRegisters, SawRegisters, Vrc6AudioSnapshot, Vrc6PublishedSnapshot, Vrc6PulseSnapshot,
        Vrc6Registers, Vrc6SawSnapshot,
    };
    pub use nes_hardware::{CpuPins, DeadlineSchedule, DmcDmaPhase, DmcFetchRequest};
    pub use nes_io::dma::DmaUnitSnapshot;
    pub use nes_mappers::NsfMapperSnapshot;
}
