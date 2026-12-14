//! Loader for the patched Mesen 2 native core built by `mesen/build-mesen-interop.ps1`.
//! Included with `#[path]`; not a cargo target.
//!
//! The DLL is accepted only when `build-info.json` beside it names both the DLL's SHA-256 and
//! the SHA-256 of the tracked `mesen-interop.patch`, so a core built from an older patch is
//! rejected. Struct layouts mirror `Core/NES/NesTypes.h` at the pinned commit and the patch's
//! `Core/NES/FlutzRecorder.h`; the core reports its record size so a layout drift is caught.
//!
//! The patched core records CPU and APU state at the end of every CPU cycle, on its own
//! emulation thread, into a buffer owned by this loader. Stepping one cycle per call is limited
//! to about 100 cycles per second by the debugger's break loop, so cycles run in batches.
//! A pre-bus APU snapshot also supports comparison with the previous completed cycle's
//! audio events, whose publication includes that cycle's APU clock.
#![allow(dead_code)]

use std::{
    ffi::{c_char, c_void, CString},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use libloading::Library;
use sha2::{Digest, Sha256};

const CPU_TYPE_NES: u8 = 8;
const STEP_CPU_CYCLE: i32 = 3;
const MEMORY_NES_CPU: i32 = 8;
const WAIT: Duration = Duration::from_secs(20);
pub const OPERATION_WRITE: u8 = 1;
pub const OPERATION_READ: u8 = 0;
pub const OPERATION_EXEC_OPERAND: u8 = 3;
const APU_REGISTER_START: u16 = 0x4000;
const APU_REGISTER_END: u16 = 0x4017;

/// `NesCpuState::CycleCount` when the first instruction is about to be fetched.
pub const POWER_ON_CYCLE: u64 = 7;
/// Most CPU cycles one `run` call may record.
pub const BATCH: u32 = 250_000;
/// `MemoryOperationType::ExecOpCode`.
pub const OPERATION_EXEC_OPCODE: u8 = 2;
const MAPPER_ENTRY_CAPACITY: u32 = 200;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuState {
    pub cycle_count: u64,
    pub pc: u16,
    pub sp: u8,
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub ps: u8,
    pub irq_flag: u8,
    pub nmi_flag: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LengthCounterState {
    pub halt: u8,
    pub counter: u8,
    pub reload_value: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnvelopeState {
    pub start_flag: u8,
    pub looped: u8,
    pub constant_volume: u8,
    pub divider: u8,
    pub counter: u8,
    pub volume: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SquareState {
    pub duty: u8,
    pub duty_position: u8,
    pub period: u16,
    pub timer: u16,
    pub sweep_enabled: u8,
    pub sweep_negate: u8,
    pub sweep_period: u8,
    pub sweep_shift: u8,
    pub enabled: u8,
    pub output_volume: u8,
    pub frequency: f64,
    pub length_counter: LengthCounterState,
    pub envelope: EnvelopeState,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TriangleState {
    pub period: u16,
    pub timer: u16,
    pub sequence_position: u8,
    pub enabled: u8,
    pub frequency: f64,
    pub output_volume: u8,
    pub linear_counter: u8,
    pub linear_counter_reload: u8,
    pub linear_reload_flag: u8,
    pub length_counter: LengthCounterState,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NoiseState {
    pub period: u16,
    pub timer: u16,
    pub shift_register: u16,
    pub mode_flag: u8,
    pub enabled: u8,
    pub frequency: f64,
    pub output_volume: u8,
    pub length_counter: LengthCounterState,
    pub envelope: EnvelopeState,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DmcState {
    pub sample_rate: f64,
    pub sample_addr: u16,
    pub next_sample_addr: u16,
    pub sample_length: u16,
    pub looped: u8,
    pub irq_enabled: u8,
    pub period: u16,
    pub timer: u16,
    pub bytes_remaining: u16,
    pub output_volume: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCounterState {
    pub five_step_mode: u8,
    pub sequence_position: u8,
    pub irq_enabled: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ApuState {
    pub square1: SquareState,
    pub square2: SquareState,
    pub triangle: TriangleState,
    pub noise: NoiseState,
    pub dmc: DmcState,
    pub frame_counter: FrameCounterState,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vrc6PulseState {
    pub volume: u8,
    pub duty_cycle: u8,
    pub ignore_duty: u8,
    pub enabled: u8,
    pub frequency: u16,
    pub timer: i32,
    pub step: u8,
    pub frequency_shift: u8,
    pub output: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vrc6SawState {
    pub accumulator_rate: u8,
    pub accumulator: u8,
    pub enabled: u8,
    pub frequency: u16,
    pub timer: i32,
    pub step: u8,
    pub frequency_shift: u8,
    pub output: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vrc6State {
    pub pulse1: Vrc6PulseState,
    pub pulse2: Vrc6PulseState,
    pub saw: Vrc6SawState,
    pub halt_audio: u8,
}

/// One `FlutzCycleRecord`: state at the end of a CPU cycle, after its bus access took effect.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CycleRecord {
    pub cpu: CpuState,
    pub apu: ApuState,
    /// State after the cycle's APU catch-up and before its bus access.
    pub before_bus_apu: ApuState,
    pub vrc6: Vrc6State,
    pub has_vrc6: u8,
    /// Bus address of the cycle.
    pub address: u16,
    /// Value read or written.
    pub value: u8,
    /// `MemoryOperationType`, or `0xFF` when the cycle recorded no CPU bus access.
    pub operation: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct RawMapperStateEntry {
    raw_value: i64,
    value_type: u32,
    address: [u8; 40],
    name: [u8; 40],
    value: [u8; 40],
}

impl Default for RawMapperStateEntry {
    fn default() -> Self {
        Self {
            raw_value: 0,
            value_type: 0,
            address: [0; 40],
            name: [0; 40],
            value: [0; 40],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapperStateValue {
    None,
    String(String),
    Bool(bool),
    Number(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapperStateEntry {
    pub address: String,
    pub name: String,
    pub value: MapperStateValue,
    pub raw_value: i64,
}

fn mapper_text(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn decode_mapper_entry(raw: RawMapperStateEntry) -> Result<MapperStateEntry, Error> {
    let value = match raw.value_type {
        0 => MapperStateValue::None,
        1 => MapperStateValue::String(mapper_text(&raw.value)),
        2 => MapperStateValue::Bool(raw.value[0] != 0),
        3..=5 => MapperStateValue::Number(u64::from_le_bytes(raw.value[..8].try_into()?)),
        value_type => return Err(format!("unknown Mesen mapper entry type {value_type}").into()),
    };
    Ok(MapperStateEntry {
        address: mapper_text(&raw.address),
        name: mapper_text(&raw.name),
        value,
        raw_value: raw.raw_value,
    })
}

/// `TimingInfo` from `Core/Shared/TimingInfo.h`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TimingInfo {
    fps: f64,
    master_clock: u64,
    master_clock_rate: u32,
    frame_count: u32,
    scanline_count: u32,
    first_scanline: i32,
    cycle_count: u32,
}

type Error = Box<dyn std::error::Error>;

pub struct Mesen {
    step: unsafe extern "system" fn(u8, u32, i32),
    paused: unsafe extern "system" fn() -> bool,
    pause: unsafe extern "system" fn(),
    load: unsafe extern "system" fn(*const c_char, *const c_char) -> bool,
    init_debugger: unsafe extern "system" fn(),
    cpu_state: unsafe extern "system" fn(*mut CpuState, u8),
    set_memory: unsafe extern "system" fn(i32, u32, *mut u8, i32),
    mapper_state_entries: unsafe extern "system" fn(*mut RawMapperStateEntry, u32) -> u32,
    mapper_state_entry_size: unsafe extern "system" fn() -> u32,
    set_record_buffer: unsafe extern "system" fn(*mut CycleRecord, u32),
    record_count: unsafe extern "system" fn() -> u32,
    dropped_record_count: unsafe extern "system" fn() -> u32,
    total_cpu_cycles: unsafe extern "system" fn() -> u64,
    configure_wave_capture: unsafe extern "system" fn(),
    wave_record: unsafe extern "system" fn(*const c_char),
    wave_stop: unsafe extern "system" fn(),
    wave_is_recording: unsafe extern "system" fn() -> bool,
    timing: unsafe extern "system" fn(u8) -> TimingInfo,
    stop: unsafe extern "system" fn(),
    records: Vec<CycleRecord>,
    debugging: bool,
    pub dll_sha256: String,
    // Declared last so the library outlives every function pointer above.
    _library: Library,
}

fn sha256(path: &Path) -> Result<String, Error> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn c_path(path: &Path) -> Result<CString, Error> {
    Ok(CString::new(
        path.to_str().ok_or("Mesen requires a UTF-8 path")?,
    )?)
}

impl Mesen {
    /// Loads and initializes the core. `root` is the repository root.
    pub fn open(root: &Path) -> Result<Mesen, Error> {
        let directory = root
            .join("_local")
            .join("tools")
            .join("mesen2")
            .join("2.1.1-interop");
        let dll = directory.join("MesenCore.dll");
        let rebuild = "run crates\\nsf_system\\examples\\mesen\\build-mesen-interop.ps1";
        let info_path = directory.join("build-info.json");
        let info: serde_json::Value = serde_json::from_slice(
            &fs::read(&info_path)
                .map_err(|e| format!("{}: {e}; {rebuild}", info_path.display()))?,
        )?;
        let dll_sha256 = sha256(&dll)?;
        if info["dll_sha256"] != serde_json::json!(dll_sha256) {
            return Err(format!(
                "{} does not match build-info.json; {rebuild}",
                dll.display()
            )
            .into());
        }
        let patch = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("examples")
            .join("mesen")
            .join("mesen-interop.patch");
        if info["patch_sha256"] != serde_json::json!(sha256(&patch)?) {
            return Err(format!("MesenCore.dll was built from another patch; {rebuild}").into());
        }
        let home = root
            .join("_local")
            .join("runtime-tests")
            .join("mesen-state")
            .join("home");
        fs::create_dir_all(&home)?;
        let home = c_path(&home)?;
        // The exported signatures match InteropDLL at the pinned commit. The library is kept
        // loaded for the lifetime of the returned value.
        #[allow(unsafe_code)]
        unsafe {
            let library = Library::new(&dll)?;
            let init: unsafe extern "system" fn() = *library.get(b"InitDll")?;
            let initialize: unsafe extern "system" fn(
                *const c_char,
                *mut c_void,
                *mut c_void,
                bool,
                bool,
                bool,
                bool,
            ) = *library.get(b"InitializeEmu")?;
            let mesen = Mesen {
                step: *library.get(b"Step")?,
                paused: *library.get(b"IsPaused")?,
                pause: *library.get(b"Pause")?,
                load: *library.get(b"LoadRom")?,
                init_debugger: *library.get(b"InitializeDebugger")?,
                cpu_state: *library.get(b"GetCpuState")?,
                set_memory: *library.get(b"SetMemoryValues")?,
                mapper_state_entries: *library.get(b"FlutzGetMapperStateEntries")?,
                mapper_state_entry_size: *library.get(b"FlutzGetMapperStateEntrySize")?,
                set_record_buffer: *library.get(b"FlutzSetRecordBuffer")?,
                record_count: *library.get(b"FlutzGetRecordCount")?,
                dropped_record_count: *library.get(b"FlutzGetDroppedRecordCount")?,
                total_cpu_cycles: *library.get(b"FlutzGetTotalCpuCycles")?,
                configure_wave_capture: *library.get(b"FlutzConfigureWaveCapture")?,
                wave_record: *library.get(b"WaveRecord")?,
                wave_stop: *library.get(b"WaveStop")?,
                wave_is_recording: *library.get(b"WaveIsRecording")?,
                timing: *library.get(b"GetTimingInfo")?,
                stop: *library.get(b"Stop")?,
                // Room for a full batch, the cycle a break leaves unfinished, and the old
                // console's last frame when a ROM is replaced.
                records: vec![CycleRecord::default(); BATCH as usize + 65_536],
                debugging: false,
                dll_sha256,
                _library: library,
            };
            let record_size: unsafe extern "system" fn() -> u32 =
                *mesen._library.get(b"FlutzGetRecordSize")?;
            if record_size() as usize != std::mem::size_of::<CycleRecord>() {
                return Err(format!(
                    "the core's cycle record is {} bytes, the loader's is {}",
                    record_size(),
                    std::mem::size_of::<CycleRecord>()
                )
                .into());
            }
            if (mesen.mapper_state_entry_size)() as usize
                != std::mem::size_of::<RawMapperStateEntry>()
            {
                return Err("Mesen mapper-state entry layout differs from the loader".into());
            }
            init();
            initialize(
                home.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                true,
                true,
                true,
                true,
            );
            Ok(mesen)
        }
    }

    fn cpu(&self) -> CpuState {
        let mut state = CpuState::default();
        #[allow(unsafe_code)]
        unsafe {
            (self.cpu_state)(&mut state, CPU_TYPE_NES);
        }
        state
    }

    fn total_cpu_cycles(&self) -> u64 {
        #[allow(unsafe_code)]
        unsafe {
            (self.total_cpu_cycles)()
        }
    }

    fn is_paused(&self) -> bool {
        #[allow(unsafe_code)]
        unsafe {
            (self.paused)()
        }
    }

    fn wait(&self, what: &str, done: impl Fn(&Mesen) -> bool) -> Result<(), Error> {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            if Instant::now() >= deadline {
                let cpu = self.cpu();
                return Err(format!(
                    "Mesen timed out: {what}; cycle {}, PC=${:04X}, paused={}",
                    cpu.cycle_count,
                    cpu.pc,
                    self.is_paused()
                )
                .into());
            }
            std::thread::yield_now();
        }
        Ok(())
    }

    /// Hands the record buffer to the core and clears its counters. Only while stopped.
    fn reset_records(&mut self) {
        #[allow(unsafe_code)]
        unsafe {
            (self.set_record_buffer)(self.records.as_mut_ptr(), self.records.len() as u32);
        }
    }

    /// Reads the current `NesState.Cartridge.CustomEntries` while the core is stopped.
    pub fn mapper_state_entries(&self) -> Result<Vec<MapperStateEntry>, Error> {
        let mut raw = vec![RawMapperStateEntry::default(); MAPPER_ENTRY_CAPACITY as usize];
        #[allow(unsafe_code)]
        let count = unsafe { (self.mapper_state_entries)(raw.as_mut_ptr(), MAPPER_ENTRY_CAPACITY) }
            as usize;
        if count > raw.len() {
            return Err(format!(
                "Mesen returned {count} mapper-state entries; capacity is {}",
                raw.len()
            )
            .into());
        }
        raw.into_iter()
            .take(count)
            .map(decode_mapper_entry)
            .collect()
    }

    /// Records written since `reset_records`.
    fn recorded(&self) -> Result<&[CycleRecord], Error> {
        #[allow(unsafe_code)]
        let (count, dropped) = unsafe { ((self.record_count)(), (self.dropped_record_count)()) };
        if dropped != 0 || count as usize > self.records.len() {
            return Err(format!("the core dropped {dropped} cycle records").into());
        }
        Ok(&self.records[..count as usize])
    }

    /// Powers the console on with `rom` and stops before the first instruction, with RAM
    /// cleared (Mesen randomizes it by default). Returns the records of Mesen's eight reset
    /// cycles; the last one is the power-on state.
    pub fn power_on(&mut self, rom: &Path) -> Result<Vec<CycleRecord>, Error> {
        let path = c_path(rom)?;
        #[allow(unsafe_code)]
        unsafe {
            if !self.debugging {
                if !(self.load)(path.as_ptr(), std::ptr::null()) {
                    return Err(format!("Mesen failed to load {}", rom.display()).into());
                }
                (self.init_debugger)();
                (self.pause)();
                self.wait("first pause", Mesen::is_paused)?;
                self.debugging = true;
            }
            self.reset_records();
            // Loading while the debugger is paused breaks on the first instruction after reset.
            if !(self.load)(path.as_ptr(), std::ptr::null()) {
                return Err(format!("Mesen failed to load {}", rom.display()).into());
            }
        }
        self.wait("break after power-on", |mesen| {
            mesen.is_paused() && mesen.cpu().cycle_count == POWER_ON_CYCLE
        })?;
        // The replaced console may finish its frame first; the reset cycles are the last eight.
        let recorded = self.recorded()?;
        let reset = recorded
            .len()
            .checked_sub(8)
            .map(|start| recorded[start..].to_vec())
            .filter(|reset| (0..8).all(|i| reset[i].cpu.cycle_count == i as u64))
            .ok_or("Mesen did not record its eight reset cycles")?;
        let mut ram = [0u8; 0x800];
        #[allow(unsafe_code)]
        unsafe {
            (self.set_memory)(MEMORY_NES_CPU, 0, ram.as_mut_ptr(), ram.len() as i32);
        }
        self.reset_records();
        Ok(reset)
    }

    /// CPU clock rate of the loaded console in Hz (1,789,773 NTSC, 1,662,607 PAL).
    pub fn clock_rate(&self) -> u32 {
        #[allow(unsafe_code)]
        unsafe {
            (self.timing)(CPU_TYPE_NES).master_clock_rate
        }
    }

    pub fn configure_wave_capture(&self) {
        #[allow(unsafe_code)]
        unsafe {
            (self.configure_wave_capture)();
        }
    }

    /// Captures `duration_frames` after the first CPU write to the base APU register range.
    /// Returns that write's CPU-cycle offset from the capture start.
    pub fn capture_nsf_wav(
        &mut self,
        rom: &Path,
        duration_frames: u64,
        wav: &Path,
    ) -> Result<u64, Error> {
        self.power_on(rom)?;
        let wav = c_path(wav)?;
        #[allow(unsafe_code)]
        unsafe {
            (self.wave_record)(wav.as_ptr());
        }
        #[allow(unsafe_code)]
        let recording = unsafe { (self.wave_is_recording)() };
        if !recording {
            return Err("Mesen did not start WAV recording".into());
        }

        let capture = (|| {
            let start_cycle = self.cpu().cycle_count;
            let start_total_cycles = self.total_cpu_cycles();
            let clock_rate = self.clock_rate();
            if clock_rate == 0 || duration_frames == 0 {
                return Err("Mesen returned an invalid capture clock or duration".into());
            }

            let mut first_write = None;
            let search_limit = u64::from(clock_rate);
            while first_write.is_none() && self.cpu().cycle_count - start_cycle < search_limit {
                let records = self.run(10_000)?;
                first_write = records
                    .iter()
                    .find(|record| {
                        record.operation == OPERATION_WRITE
                            && (APU_REGISTER_START..=APU_REGISTER_END).contains(&record.address)
                    })
                    .map(|record| record.cpu.cycle_count.saturating_sub(start_cycle));
            }
            let first_write =
                first_write.ok_or("Mesen recorded no base-APU register write in one second")?;

            let audio_cycles = u64::try_from(
                (u128::from(duration_frames) * u128::from(clock_rate))
                    .div_ceil(u128::from(crate::nsfplay::SAMPLE_RATE)),
            )?;
            let target_total_cycles = start_total_cycles
                .checked_add(first_write)
                .and_then(|cycle| cycle.checked_add(audio_cycles))
                .and_then(|cycle| cycle.checked_add(u64::from(clock_rate) / 2))
                .ok_or("Mesen capture cycle count overflow")?;
            self.detach_records();
            while self.total_cpu_cycles() < target_total_cycles {
                let remaining = target_total_cycles - self.total_cpu_cycles();
                self.run_unrecorded(remaining.min(u64::from(BATCH)) as u32)?;
            }
            Ok(first_write)
        })();

        #[allow(unsafe_code)]
        unsafe {
            (self.wave_stop)();
        }
        #[allow(unsafe_code)]
        let recording = unsafe { (self.wave_is_recording)() };
        if recording {
            return Err("Mesen did not stop WAV recording".into());
        }
        capture
    }

    /// Runs up to `BATCH` CPU cycles and returns one record per completed cycle. The core
    /// stops inside the last requested cycle, so that cycle's record arrives with the next
    /// call: the first call after `power_on` returns one record fewer than requested.
    pub fn run(&mut self, cycles: u32) -> Result<&[CycleRecord], Error> {
        if cycles == 0 || cycles > BATCH {
            return Err(format!("a batch is 1 to {BATCH} cycles").into());
        }
        let target = self.cpu().cycle_count + u64::from(cycles);
        self.reset_records();
        #[allow(unsafe_code)]
        unsafe {
            (self.step)(CPU_TYPE_NES, cycles, STEP_CPU_CYCLE);
        }
        self.wait("CPU cycle batch", |mesen| {
            mesen.is_paused() && mesen.cpu().cycle_count >= target
        })?;
        let reached = self.cpu().cycle_count;
        if reached != target {
            return Err(format!("Mesen stopped at cycle {reached}, expected {target}").into());
        }
        self.recorded()
    }

    fn detach_records(&mut self) {
        #[allow(unsafe_code)]
        unsafe {
            (self.set_record_buffer)(std::ptr::null_mut(), 0);
        }
    }

    fn run_unrecorded(&mut self, cycles: u32) -> Result<(), Error> {
        if cycles == 0 || cycles > BATCH {
            return Err(format!("an unrecorded batch is 1 to {BATCH} cycles").into());
        }
        let target = self
            .total_cpu_cycles()
            .checked_add(u64::from(cycles))
            .ok_or("Mesen cumulative cycle count overflow")?;
        while self.total_cpu_cycles() < target {
            let before = self.total_cpu_cycles();
            let remaining = (target - before).min(u64::from(BATCH)) as u32;
            #[allow(unsafe_code)]
            unsafe {
                (self.step)(CPU_TYPE_NES, remaining, STEP_CPU_CYCLE);
            }
            self.wait("unrecorded CPU step start", |mesen| {
                !mesen.is_paused() || mesen.total_cpu_cycles() > before
            })?;
            self.wait("unrecorded CPU step completion", Mesen::is_paused)?;
            if self.total_cpu_cycles() == before {
                let cpu = self.cpu();
                return Err(format!(
                    "Mesen stopped without advancing cycles; cycle {}, PC=${:04X}",
                    cpu.cycle_count, cpu.pc
                )
                .into());
            }
        }
        Ok(())
    }
}
impl Drop for Mesen {
    fn drop(&mut self) {
        #[allow(unsafe_code)]
        unsafe {
            (self.stop)();
        }
    }
}
