//! CPU/APU cycle coordination for an NSF machine.

use std::{
    error::Error,
    fmt,
    hash::{Hash, Hasher},
};

use nes_apu::{Apu, ApuCheckpoint, ApuCycleResult, DmcFetchError, RegisterError};
use nes_cpu::{Cpu, CpuCheckpoint, CpuStatus, Registers};
use nes_hardware::{
    AudioEventSink, AudioSinkError, ChannelDescriptor, ClockProfile, CpuAccessKind, CpuBusCycle,
    CpuPins, CpuRead, CpuWrite, DeadlineSchedule, DmcFetchCompletion, MasterTick, OamDmaRequest,
    Region, StateHash,
};
use nes_io::dma::{DmaBusAction, DmaCycle, DmaUnit, DmaUnitCheckpoint};
use nsf_format::NsfFile;

use crate::{
    MemoryCheckpointError, MemoryError, MemorySnapshotError, NsfMemory, NsfMemoryCheckpoint,
    NsfMemorySnapshot, StartupError, StartupProfile,
};

const RETURN_TRAP: u16 = 0x01f0;
const IRQ_TRAP: u16 = 0x01f2;
const RESET_TRAP: u16 = 0x01f6;
const NMI_TRAP: u16 = 0x01f9;
const PLAYER_PROGRAM_BASE: u16 = 0x4100;
const PLAYER_WAIT_LOOP: u16 = PLAYER_PROGRAM_BASE;
const NSF2_NMI_WRAPPER: u16 = PLAYER_PROGRAM_BASE + 0x03;
const NSF2_RESET_LOOP: u16 = PLAYER_WAIT_LOOP;
const NSF2_PLAY_CALL: u16 = PLAYER_PROGRAM_BASE + 0x0d;
const NSF2_PLAY_RETURN: u16 = PLAYER_PROGRAM_BASE + 0x10;
const APU_SNAPSHOT_EVENT_COUNT: usize = 5;

// Player-owned wrapper; its JSR operand is patched to the file's PLAY address.
const NSF2_PLAYER_PROGRAM: [u8; 28] = [
    0x4c, 0x00, 0x41, 0x48, 0x98, 0x48, 0x8a, 0x48, 0xa9, 0x00, 0x8d, 0x00, 0x20, 0x20, 0x1e, 0x41,
    0xa9, 0x80, 0x8d, 0x00, 0x20, 0x68, 0xaa, 0x68, 0xa8, 0x68, 0x40, 0x60,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Nsf2InitStage {
    First,
    Second,
}

#[derive(Debug)]
pub enum MachineError {
    Memory(MemoryError),
    ApuRegister(RegisterError),
    DmcFetch(DmcFetchError),
    EventSink(AudioSinkError),
    SinkOverflow,
    Startup(StartupError),
    Dma(String),
    InvalidSong { index: u8, songs: u8 },
    NoActiveTrack,
    PlayerCallActive,
    NoPlayAddress,
    PlaySuppressed,
}

impl fmt::Display for MachineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::ApuRegister(error) => error.fmt(f),
            Self::DmcFetch(error) => error.fmt(f),
            Self::EventSink(error) => error.fmt(f),
            Self::SinkOverflow => {
                f.write_str("audio event sink returned Full despite reporting sufficient capacity")
            }
            Self::Startup(error) => error.fmt(f),
            Self::Dma(error) => write!(f, "DMA arbitration failed: {error}"),
            Self::InvalidSong { index, songs } => {
                write!(f, "song index {index} is outside the {songs} tracks")
            }
            Self::NoActiveTrack => f.write_str("no NSF track has been started"),
            Self::PlayerCallActive => f.write_str("an NSF routine is already running"),
            Self::NoPlayAddress => f.write_str("the NSF header has no PLAY routine"),
            Self::PlaySuppressed => f.write_str("NSF2 flags suppress PLAY calls"),
        }
    }
}

impl Error for MachineError {}

#[derive(Debug)]
pub enum MachineCheckpointError {
    ProfileMismatch,
    Memory(MemoryCheckpointError),
    EventSink(AudioSinkError),
    SinkOverflow,
}

impl fmt::Display for MachineCheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProfileMismatch => {
                f.write_str("machine checkpoint was created for a different clock profile")
            }
            Self::Memory(error) => error.fmt(f),
            Self::EventSink(error) => error.fmt(f),
            Self::SinkOverflow => {
                f.write_str("audio event sink returned Full despite snapshot capacity")
            }
        }
    }
}

impl Error for MachineCheckpointError {}

/// Plain-data machine state at a CPU instruction boundary, for hosts that store it in their
/// own format. Every part is the component's own snapshot; ROM, configuration and the clock
/// profile come from the file and region the restoring machine was created with.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NsfMachineSnapshot {
    pub cpu: nes_cpu::CpuSnapshot,
    pub apu: nes_apu::ApuSnapshot,
    pub dma: nes_io::dma::DmaUnitSnapshot,
    pub memory: NsfMemorySnapshot,
    pub cpu_cycles: u64,
    pub apu_cycles: u64,
    pub open_bus: u8,
    pub active_call: Option<PlayerRoutine>,
    pub player_vectors: Option<[u16; 3]>,
    pub vector_overlay: bool,
    pub irq_vector: u16,
    pub nsf2_non_returning_init: bool,
    pub nsf2_init_stage: Option<Nsf2InitStage>,
    pub nsf2_init_address: u16,
    pub nsf2_entry_a: u8,
    pub nsf2_entry_x: u8,
    pub nsf2_play_suppressed: bool,
    pub nmi_enabled: bool,
    pub nsf2_play_active: bool,
    pub nsf2_interrupted_call: Option<PlayerRoutine>,
    pub play_address: u16,
    pub play_rate_us: u16,
    pub play_schedule: Option<DeadlineSchedule>,
    pub next_play_deadline: u64,
    pub pending_play: bool,
    pub play_ticks_started: u64,
    pub dropped_play_deadlines: u64,
    pub scheduled_play_calls: u64,
}

#[derive(Debug)]
pub enum MachineSnapshotError {
    Apu(nes_apu::ApuSnapshotError),
    Memory(MemorySnapshotError),
    ProfileMismatch,
    EventSink(AudioSinkError),
    SinkOverflow,
}

impl fmt::Display for MachineSnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Apu(error) => error.fmt(f),
            Self::Memory(error) => error.fmt(f),
            Self::ProfileMismatch => {
                f.write_str("machine snapshot schedule uses a different clock profile")
            }
            Self::EventSink(error) => error.fmt(f),
            Self::SinkOverflow => {
                f.write_str("audio event sink returned Full despite snapshot capacity")
            }
        }
    }
}

impl Error for MachineSnapshotError {}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NsfMachineCheckpoint {
    profile: ClockProfile,
    cpu: CpuCheckpoint,
    apu: ApuCheckpoint,
    dma: DmaUnitCheckpoint,
    memory: NsfMemoryCheckpoint,
    cpu_cycles: u64,
    apu_cycles: u64,
    open_bus: u8,
    active_call: Option<PlayerRoutine>,
    player_vectors: Option<[u16; 3]>,
    vector_overlay: bool,
    irq_vector: u16,
    nsf2_non_returning_init: bool,
    nsf2_init_stage: Option<Nsf2InitStage>,
    nsf2_init_address: u16,
    nsf2_entry_a: u8,
    nsf2_entry_x: u8,
    nsf2_play_suppressed: bool,
    nmi_enabled: bool,
    nsf2_play_active: bool,
    nsf2_interrupted_call: Option<PlayerRoutine>,
    play_address: u16,
    play_rate_us: u16,
    play_schedule: Option<DeadlineSchedule>,
    next_play_deadline: u64,
    pending_play: bool,
    play_ticks_started: u64,
    dropped_play_deadlines: u64,
    scheduled_play_calls: u64,
}

impl From<MemoryError> for MachineError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl From<RegisterError> for MachineError {
    fn from(error: RegisterError) -> Self {
        Self::ApuRegister(error)
    }
}

impl From<DmcFetchError> for MachineError {
    fn from(error: DmcFetchError) -> Self {
        Self::DmcFetch(error)
    }
}

impl From<AudioSinkError> for MachineError {
    fn from(error: AudioSinkError) -> Self {
        Self::EventSink(error)
    }
}

impl From<StartupError> for MachineError {
    fn from(error: StartupError) -> Self {
        Self::Startup(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerRoutine {
    Init,
    Play,
}

/// Observable result of one attempted CPU cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachineCycle {
    /// Zero-based CPU cycle index.
    pub cpu_cycle: u64,
    /// Master tick at the start of this cycle.
    pub at: MasterTick,
    /// CPU bus operation offered for arbitration, or `None` when the CPU is not requesting
    /// a bus operation or the return-trap fetch was intercepted.
    pub cpu_bus_cycle: Option<CpuBusCycle>,
    /// True when DMA held the CPU on a read cycle.
    pub cpu_halted: bool,
    /// DMA action selected for this cycle, when the CPU had a bus operation.
    pub dma_cycle: Option<DmaCycle>,
    /// Aggregated APU and NSF cartridge IRQ line sampled by the CPU this cycle.
    pub irq: bool,
    /// Player routine returned at the direct-call trap or at the end of NSF2 PLAY in its NMI
    /// wrapper.
    pub call_returned: Option<PlayerRoutine>,
    /// True when a scheduled PLAY routine starts at this instruction boundary, including the
    /// NSF2 NMI wrapper's JSR to PLAY.
    pub play_started: bool,
    /// Number of new play deadlines reached during this cycle.
    pub play_deadlines_reached: u64,
    /// Number of those deadlines dropped because a call was pending or NMI was disabled.
    pub dropped_play_deadlines: u64,
    /// Result published by the APU clock at the end of this cycle.
    pub apu: ApuCycleResult,
}

/// Maximum CPU work permitted in one [`NsfMachine::run_until`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionBudget {
    /// Maximum complete CPU cycles to execute.
    pub max_cpu_cycles: u64,
}

/// Reason a bounded [`NsfMachine::run_until`] call stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Reached,
    BudgetExhausted,
    SinkFull,
}

/// Progress committed by one [`NsfMachine::run_until`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunReport {
    /// Start tick of the first CPU cycle not executed by this call.
    pub reached: MasterTick,
    /// Stop condition reached by the call.
    pub stop: StopReason,
    /// Number of complete CPU cycles executed by this call.
    pub cpu_cycles: u64,
    /// Periodic PLAY deadlines reached during this call.
    /// Periodic PLAY deadlines reached during this call.
    pub play_ticks_started: u64,
    /// PLAY deadlines dropped during this call because a pending call or disabled NMI prevented
    /// another PLAY invocation.
    pub dropped_play_deadlines: u64,
}

/// Owns the NSF memory, CPU and base APU, clocking the APU once per attempted CPU cycle.
pub struct NsfMachine {
    profile: ClockProfile,
    memory: NsfMemory,
    cpu: Cpu,
    apu: Apu,
    dma: DmaUnit,
    cpu_cycles: u64,
    apu_cycles: u64,
    open_bus: u8,
    active_call: Option<PlayerRoutine>,
    player_vectors: Option<[u16; 3]>,
    vector_overlay: bool,
    irq_vector: u16,
    nsf2_non_returning_init: bool,
    nsf2_init_stage: Option<Nsf2InitStage>,
    nsf2_init_address: u16,
    nsf2_entry_a: u8,
    nsf2_entry_x: u8,
    nsf2_play_suppressed: bool,
    nmi_enabled: bool,
    nsf2_play_active: bool,
    nsf2_interrupted_call: Option<PlayerRoutine>,
    play_address: u16,
    play_rate_us: u16,
    play_schedule: Option<DeadlineSchedule>,
    next_play_deadline: u64,
    pending_play: bool,
    play_ticks_started: u64,
    dropped_play_deadlines: u64,
    scheduled_play_calls: u64,
}

impl NsfMachine {
    pub fn new(file: &NsfFile<'_>, region: Region) -> Result<Self, MachineError> {
        let profile = ClockProfile::for_region(region);
        Ok(Self {
            profile,
            memory: NsfMemory::load(file)?,
            cpu: Cpu::new(),
            apu: Apu::new(profile),
            dma: make_dma(region, true),
            cpu_cycles: 0,
            apu_cycles: 0,
            open_bus: 0,
            active_call: None,
            player_vectors: None,
            vector_overlay: false,
            irq_vector: IRQ_TRAP,
            nsf2_non_returning_init: false,
            nsf2_init_stage: None,
            nsf2_init_address: 0,
            nsf2_entry_a: 0,
            nsf2_entry_x: 0,
            nsf2_play_suppressed: false,
            nmi_enabled: false,
            nsf2_play_active: false,
            nsf2_interrupted_call: None,
            play_address: 0,
            play_rate_us: 0,
            play_schedule: None,
            next_play_deadline: 1,
            pending_play: false,
            play_ticks_started: 0,
            dropped_play_deadlines: 0,
            scheduled_play_calls: 0,
        })
    }

    pub fn clock_profile(&self) -> ClockProfile {
        self.profile
    }

    pub fn cpu_cycles(&self) -> u64 {
        self.cpu_cycles
    }

    pub fn apu_cycles(&self) -> u64 {
        self.apu_cycles
    }

    pub fn registers(&self) -> Registers {
        self.cpu.registers()
    }

    /// Returns CPU execution state; a jammed CPU can still have devices clocked by the machine.
    pub fn cpu_status(&self) -> CpuStatus {
        self.cpu.status()
    }

    pub fn apu(&self) -> &Apu {
        &self.apu
    }

    /// Descriptors of the sound channels this machine emulates and publishes events for.
    /// APU channels followed by the channels of every emulated expansion chip.
    pub fn channel_descriptors(&self) -> impl Iterator<Item = &ChannelDescriptor> + '_ {
        let channels: &'static [ChannelDescriptor] = &nes_apu::CHANNELS;
        channels.iter().chain(self.memory.expansion_channels())
    }

    pub fn memory(&self) -> &NsfMemory {
        &self.memory
    }

    /// Applies the no-BIOS startup profile and enters the selected track's INIT routine.
    pub fn start_track(
        &mut self,
        file: &NsfFile<'_>,
        song_index: u8,
        sink: &mut impl AudioEventSink,
    ) -> Result<(), MachineError> {
        if song_index >= file.header().songs {
            return Err(MachineError::InvalidSong {
                index: song_index,
                songs: file.header().songs,
            });
        }
        let mut profile = StartupProfile::new(file, self.profile.region);
        profile.entry.registers.a = song_index;
        let features = file.features();
        let origin = self.cpu_cycles;
        profile.apply_at(file, &mut self.memory, &mut self.apu, sink, origin)?;
        self.cpu_cycles = origin.saturating_add(profile.writes().len() as u64);
        self.apu_cycles = self.cpu_cycles;
        self.dma = make_dma(self.profile.region, self.cpu_cycles.is_multiple_of(2));
        self.open_bus = 0;
        self.nsf2_non_returning_init = features.non_returning_init;
        self.nsf2_init_stage = features.non_returning_init.then_some(Nsf2InitStage::First);
        self.nsf2_init_address = file.header().init_address;
        self.nsf2_entry_a = profile.entry.registers.a;
        self.nsf2_entry_x = profile.entry.registers.x;
        self.nsf2_play_suppressed = features.suppressed_play;
        self.nmi_enabled = false;
        self.nsf2_play_active = false;
        self.nsf2_interrupted_call = None;
        self.vector_overlay = features.irq || features.non_returning_init;
        let irq_vector = if self.vector_overlay {
            let low = self.memory.peek(0xfffe).resolve(self.open_bus);
            let high = self.memory.peek(0xffff).resolve(self.open_bus);
            u16::from_le_bytes([low, high])
        } else {
            IRQ_TRAP
        };
        self.irq_vector = irq_vector;
        self.play_address = file.header().play_address;
        let file_region = match self.profile.region {
            Region::Ntsc => nsf_format::Region::Ntsc,
            Region::Pal => nsf_format::Region::Pal,
        };
        self.play_rate_us = file.header().rates.period_us(file_region);
        self.play_schedule = features.non_returning_init.then(|| {
            DeadlineSchedule::new(
                self.profile.cpu_cycle_start(self.cpu_cycles),
                u32::from(self.play_rate_us),
                self.profile,
            )
        });
        self.next_play_deadline = 1;
        self.pending_play = false;
        self.play_ticks_started = 0;
        self.dropped_play_deadlines = 0;
        self.scheduled_play_calls = 0;
        if features.non_returning_init {
            profile.entry.registers.y = 0x80;
        }
        self.install_player_abi(profile.entry.registers);
        self.active_call = Some(PlayerRoutine::Init);
        Ok(())
    }

    /// Starts PLAY after the current player routine has returned.
    pub fn call_play(&mut self) -> Result<(), MachineError> {
        if self.player_vectors.is_none() {
            return Err(MachineError::NoActiveTrack);
        }
        if !self.is_player_waiting() {
            return Err(MachineError::PlayerCallActive);
        }
        if self.play_address == 0 {
            return Err(MachineError::NoPlayAddress);
        }
        if self.nsf2_play_suppressed {
            return Err(MachineError::PlaySuppressed);
        }
        self.begin_play_call();
        Ok(())
    }

    pub fn play_ticks_started(&self) -> u64 {
        self.play_ticks_started
    }

    /// Compares the state that determines future hardware behavior, ignoring elapsed-time and
    /// diagnostic counters just like [`StateHash`].
    pub fn same_state(&self, other: &Self) -> bool {
        let same_schedule = match (self.play_schedule, other.play_schedule) {
            (Some(left), Some(right)) => {
                let left_cycle = self.profile.cpu_cycle_start(self.cpu_cycles).0;
                let right_cycle = other.profile.cpu_cycle_start(other.cpu_cycles).0;
                left.period_micros == right.period_micros
                    && i128::from(left.deadline(self.next_play_deadline).0) - i128::from(left_cycle)
                        == i128::from(right.deadline(other.next_play_deadline).0)
                            - i128::from(right_cycle)
            }
            (None, None) => true,
            _ => false,
        };
        self.profile == other.profile
            && self.cpu.checkpoint() == other.cpu.checkpoint()
            && self.apu.checkpoint() == other.apu.checkpoint()
            && self.dma.checkpoint() == other.dma.checkpoint()
            && self.memory.checkpoint() == other.memory.checkpoint()
            && self.open_bus == other.open_bus
            && self.active_call == other.active_call
            && self.player_vectors == other.player_vectors
            && self.vector_overlay == other.vector_overlay
            && self.irq_vector == other.irq_vector
            && self.nsf2_non_returning_init == other.nsf2_non_returning_init
            && self.nsf2_init_stage == other.nsf2_init_stage
            && self.nsf2_init_address == other.nsf2_init_address
            && self.nsf2_entry_a == other.nsf2_entry_a
            && self.nsf2_entry_x == other.nsf2_entry_x
            && self.nsf2_play_suppressed == other.nsf2_play_suppressed
            && self.nmi_enabled == other.nmi_enabled
            && self.nsf2_play_active == other.nsf2_play_active
            && self.nsf2_interrupted_call == other.nsf2_interrupted_call
            && self.play_address == other.play_address
            && self.play_rate_us == other.play_rate_us
            && self.pending_play == other.pending_play
            && same_schedule
    }

    pub fn dropped_play_deadlines(&self) -> u64 {
        self.dropped_play_deadlines
    }

    /// Captures every device and scheduler state needed to resume the machine.
    pub fn checkpoint(&self) -> NsfMachineCheckpoint {
        NsfMachineCheckpoint {
            profile: self.profile,
            cpu: self.cpu.checkpoint(),
            apu: self.apu.checkpoint(),
            dma: self.dma.checkpoint(),
            memory: self.memory.checkpoint(),
            cpu_cycles: self.cpu_cycles,
            apu_cycles: self.apu_cycles,
            open_bus: self.open_bus,
            active_call: self.active_call,
            player_vectors: self.player_vectors,
            vector_overlay: self.vector_overlay,
            irq_vector: self.irq_vector,
            nsf2_non_returning_init: self.nsf2_non_returning_init,
            nsf2_init_stage: self.nsf2_init_stage,
            nsf2_init_address: self.nsf2_init_address,
            nsf2_entry_a: self.nsf2_entry_a,
            nsf2_entry_x: self.nsf2_entry_x,
            nsf2_play_suppressed: self.nsf2_play_suppressed,
            nmi_enabled: self.nmi_enabled,
            nsf2_play_active: self.nsf2_play_active,
            nsf2_interrupted_call: self.nsf2_interrupted_call,
            play_address: self.play_address,
            play_rate_us: self.play_rate_us,
            play_schedule: self.play_schedule,
            next_play_deadline: self.next_play_deadline,
            pending_play: self.pending_play,
            play_ticks_started: self.play_ticks_started,
            dropped_play_deadlines: self.dropped_play_deadlines,
            scheduled_play_calls: self.scheduled_play_calls,
        }
    }

    /// Restores a complete machine state and publishes channel snapshots at the restored tick.
    pub fn restore(
        &mut self,
        checkpoint: &NsfMachineCheckpoint,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), MachineCheckpointError> {
        if self.profile != checkpoint.profile {
            return Err(MachineCheckpointError::ProfileMismatch);
        }
        if sink.remaining_capacity() < APU_SNAPSHOT_EVENT_COUNT {
            return Err(MachineCheckpointError::EventSink(AudioSinkError::Full));
        }

        self.memory
            .restore(&checkpoint.memory)
            .map_err(MachineCheckpointError::Memory)?;
        self.apu
            .restore(&checkpoint.apu)
            .map_err(|_| MachineCheckpointError::ProfileMismatch)?;
        self.cpu.restore(&checkpoint.cpu);
        self.dma.restore(&checkpoint.dma);
        self.cpu_cycles = checkpoint.cpu_cycles;
        self.apu_cycles = checkpoint.apu_cycles;
        self.open_bus = checkpoint.open_bus;
        self.active_call = checkpoint.active_call;
        self.player_vectors = checkpoint.player_vectors;
        self.vector_overlay = checkpoint.vector_overlay;
        self.irq_vector = checkpoint.irq_vector;
        self.nsf2_non_returning_init = checkpoint.nsf2_non_returning_init;
        self.nsf2_init_stage = checkpoint.nsf2_init_stage;
        self.nsf2_init_address = checkpoint.nsf2_init_address;
        self.nsf2_entry_a = checkpoint.nsf2_entry_a;
        self.nsf2_entry_x = checkpoint.nsf2_entry_x;
        self.nsf2_play_suppressed = checkpoint.nsf2_play_suppressed;
        self.nmi_enabled = checkpoint.nmi_enabled;
        self.nsf2_play_active = checkpoint.nsf2_play_active;
        self.nsf2_interrupted_call = checkpoint.nsf2_interrupted_call;
        self.play_address = checkpoint.play_address;
        self.play_rate_us = checkpoint.play_rate_us;
        self.play_schedule = checkpoint.play_schedule;
        self.next_play_deadline = checkpoint.next_play_deadline;
        self.pending_play = checkpoint.pending_play;
        self.play_ticks_started = checkpoint.play_ticks_started;
        self.dropped_play_deadlines = checkpoint.dropped_play_deadlines;
        self.scheduled_play_calls = checkpoint.scheduled_play_calls;

        let at = self.profile.cpu_cycle_start(self.cpu_cycles);
        self.apu
            .publish_snapshots(at, sink)
            .map_err(|_| MachineCheckpointError::SinkOverflow)?;
        self.memory
            .publish_snapshots(at, sink)
            .map_err(|_| MachineCheckpointError::SinkOverflow)
    }

    pub fn scheduled_play_calls(&self) -> u64 {
        self.scheduled_play_calls
    }

    /// True when the next CPU cycle fetches an opcode and no OAM DMA is in progress, the
    /// points where [`NsfMachine::snapshot`] succeeds.
    pub fn at_instruction_boundary(&self) -> bool {
        self.cpu.at_instruction_boundary() && self.dma.snapshot().is_some()
    }

    /// The machine state as plain data; `None` away from an instruction boundary.
    pub fn snapshot(&self) -> Option<NsfMachineSnapshot> {
        Some(NsfMachineSnapshot {
            cpu: self.cpu.snapshot()?,
            apu: self.apu.snapshot(),
            dma: self.dma.snapshot()?,
            memory: self.memory.snapshot(),
            cpu_cycles: self.cpu_cycles,
            apu_cycles: self.apu_cycles,
            open_bus: self.open_bus,
            active_call: self.active_call,
            player_vectors: self.player_vectors,
            vector_overlay: self.vector_overlay,
            irq_vector: self.irq_vector,
            nsf2_non_returning_init: self.nsf2_non_returning_init,
            nsf2_init_stage: self.nsf2_init_stage,
            nsf2_init_address: self.nsf2_init_address,
            nsf2_entry_a: self.nsf2_entry_a,
            nsf2_entry_x: self.nsf2_entry_x,
            nsf2_play_suppressed: self.nsf2_play_suppressed,
            nmi_enabled: self.nmi_enabled,
            nsf2_play_active: self.nsf2_play_active,
            nsf2_interrupted_call: self.nsf2_interrupted_call,
            play_address: self.play_address,
            play_rate_us: self.play_rate_us,
            play_schedule: self.play_schedule,
            next_play_deadline: self.next_play_deadline,
            pending_play: self.pending_play,
            play_ticks_started: self.play_ticks_started,
            dropped_play_deadlines: self.dropped_play_deadlines,
            scheduled_play_calls: self.scheduled_play_calls,
        })
    }

    /// Applies a snapshot taken from a machine created for the same file and region, then
    /// publishes channel snapshots at the restored tick like [`NsfMachine::restore`]. On error
    /// the machine must not be used until restored again.
    pub fn restore_snapshot(
        &mut self,
        snapshot: &NsfMachineSnapshot,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), MachineSnapshotError> {
        if snapshot
            .play_schedule
            .is_some_and(|schedule| schedule.profile != self.profile)
        {
            return Err(MachineSnapshotError::ProfileMismatch);
        }
        if sink.remaining_capacity() < APU_SNAPSHOT_EVENT_COUNT {
            return Err(MachineSnapshotError::EventSink(AudioSinkError::Full));
        }
        self.memory
            .restore_snapshot(&snapshot.memory)
            .map_err(MachineSnapshotError::Memory)?;
        self.apu
            .restore_snapshot(&snapshot.apu)
            .map_err(MachineSnapshotError::Apu)?;
        self.cpu.restore_snapshot(&snapshot.cpu);
        self.dma.restore_snapshot(&snapshot.dma);
        self.cpu_cycles = snapshot.cpu_cycles;
        self.apu_cycles = snapshot.apu_cycles;
        self.open_bus = snapshot.open_bus;
        self.active_call = snapshot.active_call;
        self.player_vectors = snapshot.player_vectors;
        self.vector_overlay = snapshot.vector_overlay;
        self.irq_vector = snapshot.irq_vector;
        self.nsf2_non_returning_init = snapshot.nsf2_non_returning_init;
        self.nsf2_init_stage = snapshot.nsf2_init_stage;
        self.nsf2_init_address = snapshot.nsf2_init_address;
        self.nsf2_entry_a = snapshot.nsf2_entry_a;
        self.nsf2_entry_x = snapshot.nsf2_entry_x;
        self.nsf2_play_suppressed = snapshot.nsf2_play_suppressed;
        self.nmi_enabled = snapshot.nmi_enabled;
        self.nsf2_play_active = snapshot.nsf2_play_active;
        self.nsf2_interrupted_call = snapshot.nsf2_interrupted_call;
        self.play_address = snapshot.play_address;
        self.play_rate_us = snapshot.play_rate_us;
        self.play_schedule = snapshot.play_schedule;
        self.next_play_deadline = snapshot.next_play_deadline;
        self.pending_play = snapshot.pending_play;
        self.play_ticks_started = snapshot.play_ticks_started;
        self.dropped_play_deadlines = snapshot.dropped_play_deadlines;
        self.scheduled_play_calls = snapshot.scheduled_play_calls;

        let at = self.profile.cpu_cycle_start(self.cpu_cycles);
        self.apu
            .publish_snapshots(at, sink)
            .map_err(|_| MachineSnapshotError::SinkOverflow)?;
        self.memory
            .publish_snapshots(at, sink)
            .map_err(|_| MachineSnapshotError::SinkOverflow)
    }

    fn begin_play_call(&mut self) {
        let mut registers = self.cpu.registers();
        registers.pc = self.play_address;
        registers.sp = 0xfd;
        self.write_return_address();
        self.cpu = Cpu::from_registers(registers);
        self.active_call = Some(PlayerRoutine::Play);
    }

    fn is_player_waiting(&self) -> bool {
        self.active_call.is_none()
            && self.cpu.status() == CpuStatus::Running
            && self.cpu.registers().pc == PLAYER_WAIT_LOOP
    }

    fn enter_player_wait_loop(&mut self) {
        let mut registers = self.cpu.registers();
        registers.pc = PLAYER_WAIT_LOOP;
        self.cpu = Cpu::from_registers(registers);
    }

    pub fn play_address(&self) -> u16 {
        self.play_address
    }

    pub fn play_rate_us(&self) -> u16 {
        self.play_rate_us
    }

    /// Runs one CPU bus cycle, then clocks the APU and samples CPU pins.
    ///
    /// DMA arbitration runs before the bus operation. A halted CPU read is re-read with
    /// `DmaDummy` access kind; APU clocking still occurs once for that cycle.
    pub fn clock_cpu_cycle(
        &mut self,
        sink: &mut dyn AudioEventSink,
    ) -> Result<MachineCycle, MachineError> {
        if !sink.can_start_cpu_cycle() {
            return Err(AudioSinkError::Full.into());
        }

        let cpu_cycle = self.cpu_cycles;
        let at = self.profile.cpu_cycle_start(cpu_cycle);
        let (play_deadlines_reached, dropped_play_deadlines, nmi_request) =
            self.advance_play_clock(at);
        let mut play_started = false;
        let mut cpu_bus_cycle = self.cpu.next_bus_cycle(at);
        if self.pending_play
            && self.is_player_waiting()
            && self.play_address != 0
            && !self.nsf2_play_suppressed
            && !self.nsf2_non_returning_init
        {
            self.begin_play_call();
            self.pending_play = false;
            self.scheduled_play_calls += 1;
            play_started = true;
            cpu_bus_cycle = self.cpu.next_bus_cycle(at);
        }
        let nmi_play_call_fetch = self.nsf2_non_returning_init
            && matches!(
                cpu_bus_cycle,
                Some(CpuBusCycle::Read(CpuRead {
                    address: NSF2_PLAY_CALL,
                    kind: CpuAccessKind::OpcodeFetch,
                    ..
                }))
            );
        let nmi_play_return_fetch = self.nsf2_play_active
            && matches!(
                cpu_bus_cycle,
                Some(CpuBusCycle::Read(CpuRead {
                    address: NSF2_PLAY_RETURN,
                    kind: CpuAccessKind::OpcodeFetch,
                    ..
                }))
            );
        let return_trap_fetch = !nmi_play_return_fetch
            && matches!(
                cpu_bus_cycle,
                Some(CpuBusCycle::Read(CpuRead {
                    address: RETURN_TRAP,
                    kind: CpuAccessKind::OpcodeFetch,
                    ..
                }))
            );
        let mut call_returned = None;
        let mut cpu_halted = false;
        let mut dma_cycle = None;
        let mut dmc_completion = None;
        let data = if let Some(access) = cpu_bus_cycle {
            let dma = self.dma.next_cycle(access).map_err(MachineError::Dma)?;
            cpu_halted = dma.cpu_halted;
            dma_cycle = Some(dma);
            let data = match dma.action {
                DmaBusAction::Cpu if return_trap_fetch && self.active_call.is_some() => {
                    self.enter_player_wait_loop();
                    call_returned = self.active_call.take();
                    if let Some(routine) = call_returned {
                        self.handle_call_return(routine, at);
                    }
                    cpu_bus_cycle = None;
                    self.open_bus
                }
                DmaBusAction::Cpu => {
                    if nmi_play_call_fetch {
                        self.nsf2_interrupted_call = self.active_call;
                        self.active_call = Some(PlayerRoutine::Play);
                        self.nsf2_play_active = true;
                        self.scheduled_play_calls += 1;
                        play_started = true;
                    } else if nmi_play_return_fetch {
                        call_returned = Some(PlayerRoutine::Play);
                        self.active_call = self.nsf2_interrupted_call.take();
                        self.nsf2_play_active = false;
                    }
                    self.perform_cpu_bus_cycle(access, sink)?
                }
                DmaBusAction::CpuDummyRead { address } => self.read_bus(CpuRead {
                    address,
                    at,
                    kind: CpuAccessKind::DmaDummy,
                }),
                DmaBusAction::OamRead {
                    address,
                    internal_address,
                    read_source,
                } => {
                    let value = self.read_dma_source(address, internal_address, read_source, at);
                    self.dma
                        .complete_oam_read(value)
                        .map_err(MachineError::Dma)?;
                    value
                }
                DmaBusAction::OamWrite { address, value } => {
                    self.write_bus(CpuWrite {
                        address,
                        value,
                        at,
                        kind: CpuAccessKind::DmaWrite,
                    });
                    value
                }
                DmaBusAction::DmcRead {
                    address,
                    internal_address,
                    read_source,
                } => {
                    let value = self.read_dma_source(address, internal_address, read_source, at);
                    dmc_completion = Some(DmcFetchCompletion { address, value, at });
                    value
                }
            };
            if let CpuBusCycle::Write(write) = access {
                if write.address == 0x4014 {
                    self.dma
                        .request_oam(OamDmaRequest { page: write.value })
                        .map_err(|error| MachineError::Dma(error.to_string()))?;
                }
            }
            data
        } else {
            self.open_bus
        };

        let apu = self.apu.clock_cpu(at, sink)?;
        if let Some(completion) = dmc_completion {
            self.apu.complete_dmc_fetch(completion)?;
        }
        let mapper = self.memory.clock_cpu(at, sink)?;
        if apu.cancel_dmc_dma {
            self.apu.cancel_dmc_fetch();
            self.dma.cancel_dmc();
        }
        if let Some(request) = apu.dmc_fetch_request {
            self.dma
                .request_dmc(request)
                .map_err(|error| MachineError::Dma(error.to_string()))?;
        }
        self.apu_cycles += 1;
        let irq = self.apu.irq() || mapper.irq;
        self.cpu.sample_pins(CpuPins {
            nmi: nmi_request,
            irq,
            rdy: !cpu_halted,
            ..CpuPins::default()
        });
        if cpu_bus_cycle.is_some() {
            self.cpu.complete_bus_cycle(data);
        }
        self.cpu_cycles += 1;

        Ok(MachineCycle {
            cpu_cycle,
            at,
            cpu_bus_cycle,
            cpu_halted,
            dma_cycle,
            irq,
            call_returned,
            play_started,
            play_deadlines_reached,
            dropped_play_deadlines,
            apu,
        })
    }

    /// Runs complete CPU cycles whose start ticks are before `end`, stopping at the budget
    /// or before a cycle that the sink cannot accept.
    pub fn run_until(
        &mut self,
        end: MasterTick,
        sink: &mut dyn AudioEventSink,
        budget: ExecutionBudget,
    ) -> Result<RunReport, MachineError> {
        let start_cycles = self.cpu_cycles;
        let start_play_ticks = self.play_ticks_started;
        let start_dropped_deadlines = self.dropped_play_deadlines;
        loop {
            let reached = self.profile.cpu_cycle_start(self.cpu_cycles);
            if reached >= end {
                return Ok(self.run_report(
                    start_cycles,
                    start_play_ticks,
                    start_dropped_deadlines,
                    StopReason::Reached,
                ));
            }
            if self.cpu_cycles - start_cycles >= budget.max_cpu_cycles {
                return Ok(self.run_report(
                    start_cycles,
                    start_play_ticks,
                    start_dropped_deadlines,
                    StopReason::BudgetExhausted,
                ));
            }
            if !sink.can_start_cpu_cycle() {
                return Ok(self.run_report(
                    start_cycles,
                    start_play_ticks,
                    start_dropped_deadlines,
                    StopReason::SinkFull,
                ));
            }
            if let Err(error) = self.clock_cpu_cycle(sink) {
                return match error {
                    MachineError::EventSink(AudioSinkError::Full)
                    | MachineError::ApuRegister(RegisterError::Sink(AudioSinkError::Full)) => {
                        Err(MachineError::SinkOverflow)
                    }
                    error => Err(error),
                };
            }
        }
    }

    fn run_report(
        &self,
        start_cycles: u64,
        start_play_ticks: u64,
        start_dropped_deadlines: u64,
        stop: StopReason,
    ) -> RunReport {
        RunReport {
            reached: self.profile.cpu_cycle_start(self.cpu_cycles),
            stop,
            cpu_cycles: self.cpu_cycles - start_cycles,
            play_ticks_started: self.play_ticks_started - start_play_ticks,
            dropped_play_deadlines: self.dropped_play_deadlines - start_dropped_deadlines,
        }
    }

    fn handle_call_return(&mut self, routine: PlayerRoutine, at: MasterTick) {
        if routine != PlayerRoutine::Init {
            return;
        }
        match self.nsf2_init_stage {
            Some(Nsf2InitStage::First) => {
                self.nsf2_init_stage = Some(Nsf2InitStage::Second);
                self.nmi_enabled = true;
                let mut registers = self.cpu.registers();
                registers.pc = self.nsf2_init_address;
                registers.a = self.nsf2_entry_a;
                registers.x = self.nsf2_entry_x;
                registers.y = 0x81;
                registers.sp = 0xfd;
                self.write_return_address();
                self.cpu = Cpu::from_registers(registers);
                self.active_call = Some(PlayerRoutine::Init);
            }
            Some(Nsf2InitStage::Second) => {
                self.nsf2_init_stage = None;
                let mut registers = self.cpu.registers();
                registers.pc = NSF2_RESET_LOOP;
                self.cpu = Cpu::from_registers(registers);
            }
            None if self.play_schedule.is_none() => {
                self.play_schedule = Some(DeadlineSchedule::new(
                    at,
                    u32::from(self.play_rate_us),
                    self.profile,
                ));
            }
            None => {}
        }
    }

    fn advance_play_clock(&mut self, at: MasterTick) -> (u64, u64, bool) {
        let Some(schedule) = self.play_schedule else {
            return (0, 0, false);
        };
        let mut reached = 0;
        let mut dropped = 0;
        let mut nmi_request = false;
        while schedule.deadline(self.next_play_deadline) <= at {
            reached += 1;
            self.play_ticks_started += 1;
            if self.play_address != 0 && !self.nsf2_play_suppressed {
                if self.nsf2_non_returning_init {
                    if self.nmi_enabled
                        && self.nsf2_init_stage != Some(Nsf2InitStage::First)
                        && !nmi_request
                    {
                        nmi_request = true;
                    } else {
                        dropped += 1;
                        self.dropped_play_deadlines += 1;
                    }
                } else if self.pending_play {
                    dropped += 1;
                    self.dropped_play_deadlines += 1;
                } else {
                    self.pending_play = true;
                }
            }
            self.next_play_deadline += 1;
        }
        (reached, dropped, nmi_request)
    }

    fn install_player_abi(&mut self, registers: Registers) {
        let at = self.profile.cpu_cycle_start(self.cpu_cycles);
        for (address, value) in [
            (IRQ_TRAP, 0xad),
            (IRQ_TRAP + 1, 0x15),
            (IRQ_TRAP + 2, 0x40),
            (IRQ_TRAP + 3, 0x40),
            (RESET_TRAP, 0x4c),
            (RESET_TRAP + 1, RESET_TRAP as u8),
            (RESET_TRAP + 2, (RESET_TRAP >> 8) as u8),
            (NMI_TRAP, 0x40),
        ] {
            self.memory.write(CpuWrite {
                address,
                value,
                at,
                kind: CpuAccessKind::Data,
            });
        }
        let nmi_vector = if self.vector_overlay {
            NSF2_NMI_WRAPPER
        } else {
            NMI_TRAP
        };
        let reset_vector = if self.vector_overlay {
            NSF2_RESET_LOOP
        } else {
            RESET_TRAP
        };
        let irq_vector = if self.vector_overlay {
            self.irq_vector
        } else {
            IRQ_TRAP
        };
        self.player_vectors = Some([nmi_vector, reset_vector, irq_vector]);
        self.write_return_address();
        self.cpu = Cpu::from_registers(registers);
    }

    fn write_return_address(&mut self) {
        let at = self.profile.cpu_cycle_start(self.cpu_cycles);
        self.memory.write(CpuWrite {
            address: 0x01fe,
            value: 0xef,
            at,
            kind: CpuAccessKind::Stack,
        });
        self.memory.write(CpuWrite {
            address: 0x01ff,
            value: 0x01,
            at,
            kind: CpuAccessKind::Stack,
        });
    }

    fn perform_cpu_bus_cycle(
        &mut self,
        access: CpuBusCycle,
        sink: &mut dyn AudioEventSink,
    ) -> Result<u8, MachineError> {
        match access {
            CpuBusCycle::Read(read) => Ok(self.read_bus(read)),
            CpuBusCycle::Write(write) => Ok(self.write_bus_with_sink(write, sink)?),
        }
    }

    fn write_bus_with_sink(
        &mut self,
        access: CpuWrite,
        sink: &mut dyn AudioEventSink,
    ) -> Result<u8, MachineError> {
        match access.address {
            0x4000..=0x4013 | 0x4015 | 0x4017 => self.apu.cpu_write(access, sink)?,
            _ => {
                if self.vector_overlay && matches!(access.address, 0xfffe | 0xffff) {
                    self.write_bus(access);
                } else {
                    self.memory.write_with_sink(access, sink)?;
                    self.open_bus = access.value;
                }
            }
        }
        if self.vector_overlay && access.address == 0x2000 {
            self.nmi_enabled = access.value & 0x80 != 0;
        }
        self.open_bus = access.value;
        Ok(access.value)
    }

    fn write_bus(&mut self, access: CpuWrite) {
        if self.vector_overlay {
            match access.address {
                0xfffe => {
                    self.irq_vector = (self.irq_vector & 0xff00) | u16::from(access.value);
                    self.open_bus = access.value;
                    return;
                }
                0xffff => {
                    self.irq_vector = (self.irq_vector & 0x00ff) | (u16::from(access.value) << 8);
                    self.open_bus = access.value;
                    return;
                }
                _ => {}
            }
        }
        self.memory.write(access);
        self.open_bus = access.value;
    }

    fn read_bus(&mut self, access: CpuRead) -> u8 {
        let response = self
            .player_program_byte(access.address)
            .map(nes_hardware::BusRead::full)
            .or_else(|| {
                self.vector_byte(access.address)
                    .map(nes_hardware::BusRead::full)
            })
            .unwrap_or_else(|| {
                if access.address == 0x4015 {
                    self.apu.cpu_read(access)
                } else {
                    self.memory.read(access)
                }
            });
        let value = response.resolve(self.open_bus);
        self.open_bus = value;
        value
    }

    fn player_program_byte(&self, address: u16) -> Option<u8> {
        let offset = usize::from(address.checked_sub(PLAYER_PROGRAM_BASE)?);
        if !self.vector_overlay {
            return (self.active_call.is_none() && offset <= 2)
                .then(|| NSF2_PLAYER_PROGRAM[offset]);
        }
        let value = *NSF2_PLAYER_PROGRAM.get(offset)?;
        Some(match offset {
            0x0e => self.play_address as u8,
            0x0f => (self.play_address >> 8) as u8,
            _ => value,
        })
    }

    fn vector_byte(&self, address: u16) -> Option<u8> {
        let offset = address.checked_sub(0xfffa)?;
        if offset > 5 {
            return None;
        }
        let vectors = self.player_vectors?;
        let vector = if offset >= 4 && self.vector_overlay {
            self.irq_vector
        } else {
            vectors[usize::from(offset / 2)]
        };
        Some(if offset.is_multiple_of(2) {
            vector as u8
        } else {
            (vector >> 8) as u8
        })
    }

    fn read_dma_source(
        &mut self,
        address: u16,
        internal_address: Option<u16>,
        read_source: bool,
        at: MasterTick,
    ) -> u8 {
        let internal_value = internal_address.map(|address| {
            self.read_bus(CpuRead {
                address,
                at,
                kind: CpuAccessKind::DmaRead,
            })
        });
        let source_value = read_source.then(|| {
            self.read_bus(CpuRead {
                address,
                at,
                kind: CpuAccessKind::DmaRead,
            })
        });
        match internal_address {
            Some(0x4015) => internal_value.expect("$4015 conflict requires an internal read"),
            Some(0x4016 | 0x4017) => {
                source_value.unwrap_or_else(|| internal_value.unwrap_or(self.open_bus))
            }
            _ => source_value.unwrap_or(self.open_bus),
        }
    }
}

impl StateHash for NsfMachine {
    fn state_hash<H: Hasher>(&self, state: &mut H) {
        self.profile.hash(state);
        self.cpu.checkpoint().hash(state);
        self.apu.checkpoint().hash(state);
        self.dma.checkpoint().hash(state);
        self.memory.checkpoint().hash(state);
        self.open_bus.hash(state);
        self.active_call.hash(state);
        self.player_vectors.hash(state);
        self.vector_overlay.hash(state);
        self.irq_vector.hash(state);
        self.nsf2_non_returning_init.hash(state);
        self.nsf2_init_stage.hash(state);
        self.nsf2_init_address.hash(state);
        self.nsf2_entry_a.hash(state);
        self.nsf2_entry_x.hash(state);
        self.nsf2_play_suppressed.hash(state);
        self.nmi_enabled.hash(state);
        self.nsf2_play_active.hash(state);
        self.nsf2_interrupted_call.hash(state);
        self.play_address.hash(state);
        self.play_rate_us.hash(state);
        self.pending_play.hash(state);

        match self.play_schedule {
            Some(schedule) => {
                true.hash(state);
                schedule.period_micros.hash(state);
                let next_cycle = self.profile.cpu_cycle_start(self.cpu_cycles).0;
                let next_deadline = schedule.deadline(self.next_play_deadline).0;
                (i128::from(next_deadline) - i128::from(next_cycle)).hash(state);
            }
            None => false.hash(state),
        }
    }
}

fn make_dma(region: Region, first_cycle_is_get: bool) -> DmaUnit {
    let mut dma = DmaUnit::new(first_cycle_is_get);
    dma.set_dmc_halt_on_opcode(region == Region::Pal);
    dma
}
