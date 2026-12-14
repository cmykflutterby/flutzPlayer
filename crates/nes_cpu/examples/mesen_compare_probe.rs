//! Compare nestest instruction boundaries against a separate Mesen 2.1.1 process.
//!
//! `--bus-count N` compares each bus cycle and fails on every mismatch, except the named
//! exception `cpu-dummy-reads-mesen`: on four dummy-read cycles our CPU follows the documented
//! 6502 addresses and Mesen re-reads the PC. Those cycles are counted and printed.
//! `--nmi-brk` compares NMI edges during each BRK bus cycle.
//! `--irq-cli-sei` compares delayed IRQ polling across CLI and SEI.
//! `--irq-branch` compares IRQ polling during taken branches.
//! `--nmi-irq` compares NMI edges during IRQ entry.
//! `--arithmetic-stores` compares decimal-disabled arithmetic, LXA and unofficial stores.
//! `--ane` compares `$8B` (ANE) over 64 A, X and operand combinations.

#[cfg(not(windows))]
fn main() {
    eprintln!("Mesen 2.1.1 comparison currently requires its Windows native release");
    std::process::exit(1);
}

#[cfg(windows)]
mod windows {
    use std::{
        env,
        ffi::{c_void, CString},
        fs,
        io::{BufWriter, Write},
        path::{Path, PathBuf},
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use libloading::Library;
    use nes_cpu::Cpu;
    use nes_hardware::{CpuAccessKind, CpuBusCycle, CpuPins, MasterTick};
    use sha2::{Digest, Sha256};

    const NES: u8 = 8;
    const DEFAULT_STEPS: usize = 512;
    const ANE_A: [u8; 4] = [0x00, 0x5a, 0xa5, 0xff];
    const ANE_X: [u8; 4] = [0x00, 0x0f, 0xf0, 0xff];
    const ANE_OPERAND: [u8; 4] = [0x00, 0x11, 0xee, 0xff];

    /// `LDA #a; LDX #x; ANE #operand` for every combination, in program order.
    fn ane_cases() -> impl Iterator<Item = (u8, u8, u8)> {
        ANE_A.into_iter().flat_map(|a| {
            ANE_X
                .into_iter()
                .flat_map(move |x| ANE_OPERAND.into_iter().map(move |operand| (a, x, operand)))
        })
    }

    #[derive(Clone, Copy)]
    enum CpuScenario {
        BrkNmi(usize),
        CliSeiIrq,
        IrqNmi(usize),
        BranchIrq { crossing: bool },
        ArithmeticStores,
        Ane,
    }

    impl CpuScenario {
        fn start(self) -> u16 {
            match self {
                Self::BranchIrq { crossing: true } => 0x04fb,
                _ => 0x0400,
            }
        }

        fn initialize_ram(self, ram: &mut [u8]) {
            let start = usize::from(self.start());
            match self {
                Self::BrkNmi(_) => ram[start..start + 2].copy_from_slice(&[0x00, 0xea]),
                Self::CliSeiIrq => {
                    ram[start..start + 3].copy_from_slice(&[0x58, 0x78, 0xea]);
                }
                Self::IrqNmi(_) => {
                    ram[start..start + 3].copy_from_slice(&[0x58, 0xea, 0xea]);
                }
                Self::BranchIrq { crossing } => {
                    ram[start..start + 5].copy_from_slice(&[
                        0x58,
                        0xea,
                        0xd0,
                        u8::from(crossing),
                        0xea,
                    ]);
                    if crossing {
                        ram[0x500] = 0xea;
                    }
                }
                Self::ArithmeticStores => {
                    let program = [
                        0xf8, // SED
                        0x38, // SEC
                        0xa9, 0x45, // LDA #$45
                        0x69, 0x55, // ADC #$55
                        0xe9, 0x01, // SBC #$01
                        0xa2, 0x06, // LDX #$06
                        0xa0, 0x05, // LDY #$05
                        0x73, 0x22, // RRA ($22),Y
                        0xf3, 0x22, // ISC ($22),Y
                        0x6b, 0xff, // ARR #$FF
                        0xa9, 0xff, // LDA #$FF
                        0x93, 0x20, // AHX ($20),Y
                        0x9b, 0xff, 0x0a, // TAS $0AFF,Y
                        0x9c, 0xff, 0x0a, // SHY $0AFF,X
                        0x9e, 0xff, 0x0a, // SHX $0AFF,Y
                        0x9f, 0xff, 0x0a, // AHX $0AFF,Y
                        0xa9, 0x07, // LDA #$07
                        0xab, 0x1d, // LXA #$1D
                        0xea, // NOP
                    ];
                    ram[start..start + program.len()].copy_from_slice(&program);
                    ram[0x0105] = 0xa5;
                    ram[0x0204] = 0xa5;
                    ram[0x20..=0x23].copy_from_slice(&[0xff, 0x0a, 0xff, 0x05]);
                    ram[0x0604] = 0x81;
                }
                Self::Ane => {
                    let mut at = start;
                    for (a, x, operand) in ane_cases() {
                        ram[at..at + 6].copy_from_slice(&[0xa9, a, 0xa2, x, 0x8b, operand]);
                        at += 6;
                    }
                    ram[at] = 0xea;
                }
            }
        }

        /// Instruction fetches whose registers are compared with Mesen.
        fn boundaries(self) -> Option<usize> {
            match self {
                Self::ArithmeticStores => Some(19),
                Self::Ane => Some(64 * 3 + 1),
                _ => None,
            }
        }

        fn irq(self, cycle: usize) -> bool {
            match self {
                Self::CliSeiIrq | Self::IrqNmi(_) => true,
                Self::BranchIrq { .. } => cycle >= 6,
                Self::BrkNmi(_) | Self::ArithmeticStores | Self::Ane => false,
            }
        }

        fn nmi(self, cycle: usize) -> bool {
            match self {
                Self::BrkNmi(edge) => cycle == edge,
                Self::IrqNmi(edge) => cycle == 4 + edge,
                _ => false,
            }
        }

        fn nmi_entry(self) -> Option<(usize, usize)> {
            match self {
                Self::BrkNmi(edge) => Some((edge, 0)),
                Self::IrqNmi(edge) => Some((edge, 4)),
                _ => None,
            }
        }
    }

    fn ram_hash(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        })
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    struct MesenCpuState {
        cycle_count: u64,
        pc: u16,
        sp: u8,
        a: u8,
        x: u8,
        y: u8,
        ps: u8,
        irq_flag: u8,
        nmi_flag: bool,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct MemoryOperation {
        address: u32,
        value: i32,
        kind: i32,
        memory_type: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct InstructionProgress {
        start_cycle: u64,
        current_cycle: u64,
        opcode: u32,
        last: MemoryOperation,
    }

    struct MesenStop(unsafe extern "system" fn());

    impl Drop for MesenStop {
        fn drop(&mut self) {
            #[allow(unsafe_code)]
            unsafe {
                (self.0)();
            }
        }
    }

    fn root() -> Result<PathBuf, Box<dyn std::error::Error>> {
        Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or("crate is not under workspace crates")?
            .to_owned())
    }

    fn c_path(path: &Path) -> Result<CString, Box<dyn std::error::Error>> {
        Ok(CString::new(
            path.to_str().ok_or("Mesen requires a UTF-8 path")?,
        )?)
    }

    fn verify_sha256(path: &Path, expected: &str) -> Result<(), Box<dyn std::error::Error>> {
        let actual = format!("{:x}", Sha256::digest(fs::read(path)?));
        if actual != expected {
            return Err(format!("{} SHA-256 mismatch: {actual}", path.display()).into());
        }
        Ok(())
    }

    fn worker(
        root: &Path,
        trace: &Path,
        steps: usize,
        bus_cycles: bool,
        scenario: Option<CpuScenario>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let directory = root
            .join("_local")
            .join("runtime-tests")
            .join("mesen2")
            .join("bootstrap-2.1.1");
        let rom = root
            .join("_local")
            .join("nsf-tests")
            .join("tr")
            .join("other")
            .join("nestest.nes");
        verify_sha256(
            &directory.join("MesenCore.dll"),
            "65f69a7bdb25c35fdca77c9c73e71ef3e8ec233380204d94cfc0179933048c74",
        )?;
        verify_sha256(
            &rom,
            "f67d55fd6b3cf0bad1cc85f1df0d739c65b53e79cecb7fea8f77ec0eadab0004",
        )?;
        let home_path = c_path(&directory)?;
        let rom_path = c_path(&rom)?;
        let mut output = BufWriter::new(fs::File::create(trace)?);
        // The library stays loaded until its emulation thread has been stopped.
        #[allow(unsafe_code)]
        unsafe {
            let lib = Library::new(directory.join("MesenCore.dll"))?;
            let init: libloading::Symbol<unsafe extern "system" fn()> = lib.get(b"InitDll")?;
            let initialize: libloading::Symbol<
                unsafe extern "system" fn(
                    *const i8,
                    *mut c_void,
                    *mut c_void,
                    bool,
                    bool,
                    bool,
                    bool,
                ),
            > = lib.get(b"InitializeEmu")?;
            let load: libloading::Symbol<unsafe extern "system" fn(*const i8, *const i8) -> bool> =
                lib.get(b"LoadRom")?;
            let init_debugger: libloading::Symbol<unsafe extern "system" fn()> =
                lib.get(b"InitializeDebugger")?;
            let pause: libloading::Symbol<unsafe extern "system" fn()> = lib.get(b"Pause")?;
            let paused: libloading::Symbol<unsafe extern "system" fn() -> bool> =
                lib.get(b"IsPaused")?;
            let step: libloading::Symbol<unsafe extern "system" fn(u8, u32, i32)> =
                lib.get(b"Step")?;
            let get_state: libloading::Symbol<unsafe extern "system" fn(*mut MesenCpuState, u8)> =
                lib.get(b"GetCpuState")?;
            let set_state: libloading::Symbol<unsafe extern "system" fn(*mut MesenCpuState, u8)> =
                lib.get(b"SetCpuState")?;
            let get_memory: libloading::Symbol<unsafe extern "system" fn(i32, u32, u32, *mut u8)> =
                lib.get(b"GetMemoryValues")?;
            let set_memory: libloading::Symbol<unsafe extern "system" fn(i32, u32, *mut u8, i32)> =
                lib.get(b"SetMemoryValues")?;
            let progress: libloading::Symbol<unsafe extern "system" fn(u8) -> InstructionProgress> =
                lib.get(b"GetInstructionProgress")?;
            let stop: libloading::Symbol<unsafe extern "system" fn()> = lib.get(b"Stop")?;

            init();
            initialize(
                home_path.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                true,
                true,
                true,
                true,
            );
            let _stop = MesenStop(*stop);
            if !load(rom_path.as_ptr(), std::ptr::null()) {
                return Err(format!("Mesen failed to load {}", rom.display()).into());
            }
            init_debugger();
            pause();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !paused() {
                if Instant::now() >= deadline {
                    return Err("Mesen did not pause".into());
                }
                thread::sleep(Duration::from_millis(1));
            }
            let mut state = MesenCpuState::default();
            get_state(&mut state, NES);
            state.pc = scenario.map_or(0xc000, CpuScenario::start);
            state.a = 0;
            state.x = 0;
            state.y = 0;
            state.ps = 0x24;
            state.sp = 0xfd;
            state.irq_flag = 0;
            state.nmi_flag = false;
            set_state(&mut state, NES);
            let mut ram = [0u8; 0x800];
            if let Some(case) = scenario {
                case.initialize_ram(&mut ram);
            }
            set_memory(8, 0, ram.as_mut_ptr(), ram.len() as i32);
            if scenario.is_some_and(|case| case.nmi_entry().is_some()) {
                let mut nops = [0xea; 16];
                set_memory(8, 0xc5af, nops.as_mut_ptr(), nops.len() as i32);
                set_memory(8, 0xc5f4, nops.as_mut_ptr(), nops.len() as i32);
            }
            let start = state.cycle_count;
            for index in 0..steps {
                if !bus_cycles {
                    get_memory(8, 0, 0x7ff, ram.as_mut_ptr());
                    writeln!(
                        output,
                        "{index} {} {} {} {} {} {} {} {}",
                        state.pc,
                        state.a,
                        state.x,
                        state.y,
                        state.ps,
                        state.sp,
                        state.cycle_count - start,
                        ram_hash(&ram)
                    )?;
                }
                let previous = state.cycle_count;
                step(NES, 1, if bus_cycles { 3 } else { 0 });
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    if paused() {
                        get_state(&mut state, NES);
                        if state.cycle_count > previous {
                            break;
                        }
                    }
                    if Instant::now() >= deadline {
                        return Err(format!("Mesen step {index} timed out").into());
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                if bus_cycles {
                    let operation = progress(NES).last;
                    write!(
                        output,
                        "{index} {} {} {} {} {}",
                        operation.address,
                        operation.value,
                        operation.kind,
                        operation.memory_type,
                        state.cycle_count - start
                    )?;
                    if scenario.is_some() {
                        write!(
                            output,
                            " {} {} {} {} {} {}",
                            state.pc, state.a, state.x, state.y, state.ps, state.sp
                        )?;
                    }
                    writeln!(output)?;
                }
                if let Some(case) = scenario {
                    state.nmi_flag = case.nmi(index);
                    state.irq_flag = u8::from(case.irq(index));
                    set_state(&mut state, NES);
                }
            }
            output.flush()?;
        }
        Ok(())
    }

    fn compare(
        root: &Path,
        steps: usize,
        bus_cycles: bool,
        scenario: Option<CpuScenario>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let label = match scenario {
            Some(CpuScenario::BrkNmi(edge)) => format!("nmi-brk-cycle-{edge}"),
            Some(CpuScenario::CliSeiIrq) => "irq-cli-sei".to_owned(),
            Some(CpuScenario::IrqNmi(edge)) => format!("nmi-irq-cycle-{edge}"),
            Some(CpuScenario::BranchIrq { crossing }) => {
                format!("irq-branch-crossing-{crossing}")
            }
            Some(CpuScenario::ArithmeticStores) => "arithmetic-stores".to_owned(),
            Some(CpuScenario::Ane) => "ane".to_owned(),
            None if bus_cycles => "bus".to_owned(),
            None => "instruction".to_owned(),
        };
        let trace = root
            .join("_local")
            .join("runtime-tests")
            .join("mesen2")
            .join(format!("nestest-{}-{}.trace", label, std::process::id()));
        let mut command = Command::new(env::current_exe()?);
        command
            .arg(if let Some(case) = scenario {
                match case {
                    CpuScenario::BrkNmi(_) => "--worker-nmi",
                    CpuScenario::CliSeiIrq => "--worker-irq",
                    CpuScenario::IrqNmi(_) => "--worker-nmi-irq",
                    CpuScenario::BranchIrq { .. } => "--worker-irq-branch",
                    CpuScenario::ArithmeticStores => "--worker-arithmetic-stores",
                    CpuScenario::Ane => "--worker-ane",
                }
            } else if bus_cycles {
                "--worker-bus"
            } else {
                "--worker"
            })
            .arg(&trace)
            .arg(steps.to_string());
        if let Some(CpuScenario::BrkNmi(edge) | CpuScenario::IrqNmi(edge)) = scenario {
            command.arg(edge.to_string());
        }
        if let Some(CpuScenario::BranchIrq { crossing }) = scenario {
            command.arg(crossing.to_string());
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(300);
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                child.kill()?;
                child.wait()?;
                return Err("Mesen comparison worker timed out".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(format!(
                "Mesen worker failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        if bus_cycles {
            compare_bus_trace(root, &trace, steps, scenario)
        } else {
            compare_trace(root, &trace, steps)
        }
    }

    fn compare_bus_trace(
        root: &Path,
        trace: &Path,
        required: usize,
        scenario: Option<CpuScenario>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let rom_path = root
            .join("_local")
            .join("nsf-tests")
            .join("tr")
            .join("other")
            .join("nestest.nes");
        verify_sha256(
            &rom_path,
            "f67d55fd6b3cf0bad1cc85f1df0d739c65b53e79cecb7fea8f77ec0eadab0004",
        )?;
        let rom = fs::read(rom_path)?;
        let mut memory = vec![0u8; 65536];
        memory[0x8000..0xc000].copy_from_slice(&rom[16..16 + 0x4000]);
        memory[0xc000..].copy_from_slice(&rom[16..16 + 0x4000]);
        let start = scenario.map_or(0xc000, CpuScenario::start);
        memory[0xfffc..=0xfffd].copy_from_slice(&start.to_le_bytes());
        if let Some(case) = scenario {
            case.initialize_ram(&mut memory);
            if case.nmi_entry().is_some() {
                for address in [0x85af, 0x85f4, 0xc5af, 0xc5f4] {
                    memory[address..address + 16].fill(0xea);
                }
            }
        }
        let mut cpu = Cpu::new();
        let text = fs::read_to_string(trace)?;
        let mut states = text.lines();
        let mut opcode = 0u8;
        let mut instruction_pc = 0u16;
        let mut instruction_cycle = 0usize;
        // Stack, RTS and branch cycles of the named exception `cpu-dummy-reads-mesen`.
        let mut dummy_exceptions = [0usize; 3];
        let mut boundaries = 0usize;
        for cycle in 0..required + 7 {
            let access = cpu
                .next_bus_cycle(MasterTick(cycle as u64 * 12))
                .ok_or("CPU stopped")?;
            let address = usize::from(access.address());
            let mapped = if address < 0x2000 {
                address & 0x7ff
            } else {
                address
            };
            if cycle >= 7 && (0x2000..0x8000).contains(&address) {
                return Err(format!(
                    "comparison reached unsupported device address ${address:04X} at cycle {}",
                    cycle - 7
                )
                .into());
            }
            let (value, write) = match access {
                CpuBusCycle::Read(_) => (memory[mapped], false),
                CpuBusCycle::Write(w) => {
                    if mapped < 0x8000 {
                        memory[mapped] = w.value;
                    }
                    (w.value, true)
                }
            };
            if cycle >= 7 {
                let instruction_fetch =
                    matches!(access, CpuBusCycle::Read(r) if r.kind == CpuAccessKind::OpcodeFetch);
                if instruction_fetch {
                    opcode = value;
                    instruction_pc = access.address();
                    instruction_cycle = 0;
                }
                let expected: Vec<i64> = states
                    .next()
                    .ok_or("Mesen bus trace is truncated")?
                    .split_whitespace()
                    .map(str::parse)
                    .collect::<Result<_, _>>()?;
                let expected_len = if scenario.is_some() { 12 } else { 6 };
                if expected.len() != expected_len {
                    return Err(format!("invalid Mesen bus record at cycle {}", cycle - 7).into());
                }
                let expected_write = match expected[3] {
                    0 | 2 | 3 | 6 => false,
                    1 | 7 => true,
                    kind => {
                        return Err(format!(
                            "unsupported Mesen bus operation {kind} at cycle {}",
                            cycle - 7
                        )
                        .into())
                    }
                };
                let actual = [
                    (cycle - 7) as i64,
                    address as i64,
                    i64::from(value),
                    i64::from(write),
                    8,
                    (cycle - 6) as i64,
                ];
                let reference = [
                    expected[0],
                    expected[1],
                    expected[2],
                    i64::from(expected_write),
                    expected[4],
                    expected[5],
                ];
                if actual != reference {
                    let branch = opcode & 0x1f == 0x10;
                    let mesen_pc =
                        instruction_pc.wrapping_add(if opcode == 0x20 || branch { 2 } else { 1 });
                    let sp = cpu.registers().sp;
                    // The documented address of the cycle, if this is one of the four.
                    let documented = match (opcode, instruction_cycle, access) {
                        (0x20 | 0x28 | 0x40 | 0x60 | 0x68, 2, CpuBusCycle::Read(r))
                            if r.kind == CpuAccessKind::Stack
                                && r.address == 0x100 | u16::from(sp) =>
                        {
                            Some(0)
                        }
                        (0x60, 5, CpuBusCycle::Read(r))
                            if r.kind == CpuAccessKind::Dummy
                                && r.address
                                    == u16::from_le_bytes([
                                        memory[0x100 | usize::from(sp.wrapping_sub(1))],
                                        memory[0x100 | usize::from(sp)],
                                    ]) =>
                        {
                            Some(1)
                        }
                        (_, 3, CpuBusCycle::Read(r))
                            if branch
                                && r.kind == CpuAccessKind::Dummy
                                && r.address != mesen_pc
                                && r.address & 0xff00 == mesen_pc & 0xff00 =>
                        {
                            Some(2)
                        }
                        _ => None,
                    };
                    let pc_index = if mesen_pc < 0x2000 {
                        usize::from(mesen_pc & 0x7ff)
                    } else {
                        usize::from(mesen_pc)
                    };
                    let mesen_reads_pc = expected[3] == 6
                        && expected[1] == i64::from(mesen_pc)
                        && expected[2] == i64::from(memory[pc_index])
                        && expected[0] == actual[0]
                        && expected[4..6] == actual[4..];
                    match documented {
                        Some(kind) if mesen_reads_pc => dummy_exceptions[kind] += 1,
                        _ => {
                            return Err(format!(
                                "bus cycle {}: Mesen {reference:?}, CPU {actual:?}; trace {}",
                                cycle - 7,
                                trace.display()
                            )
                            .into())
                        }
                    }
                }
                if matches!(scenario, Some(CpuScenario::ArithmeticStores)) {
                    let store = match cycle - 7 {
                        39 => Some((0x93, 0x0204, 0x02)),
                        44 => Some((0x9b, 0x0204, 0x02)),
                        49 => Some((0x9c, 0x0105, 0x01)),
                        54 => Some((0x9e, 0x0204, 0x02)),
                        59 => Some((0x9f, 0x0204, 0x02)),
                        _ => None,
                    };
                    if let Some((expected_opcode, expected_address, expected_value)) = store {
                        if (opcode, address, value, write)
                            != (expected_opcode, expected_address, expected_value, true)
                        {
                            return Err(format!(
                                "indexed store ${expected_opcode:02X} did not write ${expected_value:02X} to ${expected_address:04X}"
                            )
                            .into());
                        }
                    }
                    if cycle - 7 == 64 {
                        let r = cpu.registers();
                        if (r.pc, r.a, r.x, r.y, r.sp, r.p & 0xcf)
                            != (0x0426, 0x1d, 0x1d, 0x05, 0x06, 0x4d)
                            || memory[0x0604] != 0xc1
                            || memory[0x0105] != 0x01
                            || memory[0x0204] != 0x02
                        {
                            return Err("arithmetic/store final state did not match".into());
                        }
                    }
                }
                if let Some((edge, prefix)) = scenario.and_then(CpuScenario::nmi_entry) {
                    if cycle - 7 == prefix + 5 {
                        let vector = if edge < 4 { 0xfffa } else { 0xfffe };
                        if address != vector {
                            return Err(format!(
                                "NMI edge {edge}, entry prefix {prefix}: expected vector read ${vector:04X}, got ${address:04X}"
                            )
                            .into());
                        }
                    }
                    if edge >= 4
                        && cycle - 7 == prefix + 16
                        && (address != 0xc5af || memory[0x1f8..=0x1fa] != [0x24, 0xf5, 0xc5])
                    {
                        return Err(
                            "late NMI was not delivered after the first handler instruction".into(),
                        );
                    }
                }
                let first_handler_fetch = scenario
                    .and_then(CpuScenario::nmi_entry)
                    .is_some_and(|(_, prefix)| cycle - 7 == prefix + 7);
                let boundary_fetch =
                    scenario.and_then(CpuScenario::boundaries).is_some() && instruction_fetch;
                if boundary_fetch {
                    boundaries += 1;
                }
                if matches!(scenario, Some(CpuScenario::Ane))
                    && boundary_fetch
                    && cycle > 7
                    && (cycle - 7) % 6 == 0
                {
                    let (a, x, operand) = ane_cases()
                        .nth((cycle - 7) / 6 - 1)
                        .ok_or("ANE boundary outside the case table")?;
                    let result = (a | 0xee) & x & operand;
                    let r = cpu.registers();
                    if (r.a, r.x, r.p & 0x82)
                        != (result, x, (result & 0x80) | (u8::from(result == 0) << 1))
                    {
                        return Err(format!(
                            "ANE A=${a:02X} X=${x:02X} #${operand:02X}: expected A=${result:02X}, got {r:02X?}"
                        )
                        .into());
                    }
                }
                if scenario.is_some()
                    && (cycle - 7 == required - 1 || first_handler_fetch || boundary_fetch)
                {
                    let expected_stack = match scenario {
                        Some(CpuScenario::CliSeiIrq) => Some([0x24, 0x02, 0x04]),
                        Some(CpuScenario::IrqNmi(_)) => Some([0x20, 0x02, 0x04]),
                        Some(CpuScenario::BranchIrq { crossing: false }) => {
                            Some([0x20, 0x05, 0x04])
                        }
                        Some(CpuScenario::BranchIrq { crossing: true }) => Some([0x20, 0x00, 0x05]),
                        _ => None,
                    };
                    if let Some(stack) = expected_stack {
                        if memory[0x1fb..=0x1fd] != stack {
                            return Err("IRQ stacked incorrect status or return address".into());
                        }
                    }
                    let registers = cpu.registers();
                    let actual_registers = [
                        i64::from(registers.pc),
                        i64::from(registers.a),
                        i64::from(registers.x),
                        i64::from(registers.y),
                        i64::from(registers.p | 0x20),
                        i64::from(registers.sp),
                    ];
                    let mut reference_registers = expected[6..12].to_vec();
                    reference_registers[4] |= 0x20;
                    if reference_registers != actual_registers {
                        return Err(format!(
                                "Mesen registers {reference_registers:?}, CPU {actual_registers:?}; trace {}",
                                trace.display()
                            )
                            .into());
                    }
                }
                instruction_cycle += 1;
            }
            cpu.sample_pins(CpuPins {
                nmi: cycle >= 7 && scenario.is_some_and(|case| case.nmi(cycle - 7)),
                irq: cycle >= 7 && scenario.is_some_and(|case| case.irq(cycle - 7)),
                ..CpuPins::default()
            });
            cpu.complete_bus_cycle(value);
        }
        if states.next().is_some() {
            return Err("Mesen bus trace has extra records".into());
        }
        if let Some(expected) = scenario.and_then(CpuScenario::boundaries) {
            if boundaries != expected {
                return Err(format!(
                    "expected {expected} instruction boundaries, got {boundaries}"
                )
                .into());
            }
            println!("PASS: {boundaries} instruction-boundary registers match Mesen");
        }
        if dummy_exceptions != [0; 3] {
            let [stack, rts, branch] = dummy_exceptions;
            println!(
                "EXCEPTION cpu-dummy-reads-mesen: {stack} stack, {rts} RTS and {branch} branch dummy reads use the documented 6502 address where Mesen re-reads the PC"
            );
        }
        println!("PASS: {required} bus cycles match Mesen 2.1.1");
        Ok(())
    }

    fn compare_trace(
        root: &Path,
        trace: &Path,
        required: usize,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let text = fs::read_to_string(trace)?;
        let mut states = text.lines();
        let rom_path = root
            .join("_local")
            .join("nsf-tests")
            .join("tr")
            .join("other")
            .join("nestest.nes");
        verify_sha256(
            &rom_path,
            "f67d55fd6b3cf0bad1cc85f1df0d739c65b53e79cecb7fea8f77ec0eadab0004",
        )?;
        let rom = fs::read(rom_path)?;
        if rom.len() < 16 + 0x4000 || &rom[..4] != b"NES\x1a" || rom[4] != 1 {
            return Err("unexpected nestest ROM".into());
        }
        let mut memory = vec![0u8; 65536];
        memory[0x8000..0xc000].copy_from_slice(&rom[16..16 + 0x4000]);
        memory[0xc000..].copy_from_slice(&rom[16..16 + 0x4000]);
        memory[0xfffc] = 0x00;
        memory[0xfffd] = 0xc0;
        let mut cpu = Cpu::new();
        let mut cycle = 0u64;
        let mut count = 0;
        loop {
            let access = cpu
                .next_bus_cycle(MasterTick(cycle * 12))
                .ok_or("CPU stopped")?;
            if matches!(access, CpuBusCycle::Read(r) if r.kind == CpuAccessKind::OpcodeFetch) {
                let Some(line) = states.next() else {
                    if count != required {
                        return Err(
                            format!("Mesen returned {count} states, expected {required}").into(),
                        );
                    }
                    println!(
                        "PASS: {count} instruction boundaries and RAM hashes match Mesen 2.1.1"
                    );
                    return Ok(());
                };
                let mut expected: Vec<u64> = line
                    .split_whitespace()
                    .map(str::parse)
                    .collect::<Result<_, _>>()?;
                if expected.len() != 9 {
                    return Err(format!("invalid Mesen state at instruction {count}").into());
                }
                // Bit 5 is not a physical flag; Mesen stores it differently after PLP.
                expected[5] |= 0x20;
                let r = cpu.registers();
                let actual = [
                    count as u64,
                    r.pc.into(),
                    r.a.into(),
                    r.x.into(),
                    r.y.into(),
                    r.p.into(),
                    r.sp.into(),
                    cycle - 7,
                    ram_hash(&memory[..0x800]),
                ];
                if expected != actual {
                    return Err(format!(
                        "instruction {count}: Mesen {expected:?}, CPU {actual:?}; trace {}",
                        trace.display()
                    )
                    .into());
                }
                count += 1;
            }
            let address = usize::from(access.address());
            let address = if address < 0x2000 {
                address & 0x7ff
            } else {
                address
            };
            let data = match access {
                CpuBusCycle::Read(_) => memory[address],
                CpuBusCycle::Write(write) => {
                    if address < 0x8000 {
                        memory[address] = write.value;
                    }
                    write.value
                }
            };
            cpu.sample_pins(CpuPins::default());
            cpu.complete_bus_cycle(data);
            cycle += 1;
            if cycle > 100_000 {
                return Err("CPU comparison exceeded cycle limit".into());
            }
        }
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let root = root()?;
        match env::args().nth(1).as_deref() {
            Some("--worker")
            | Some("--worker-bus")
            | Some("--worker-nmi")
            | Some("--worker-irq")
            | Some("--worker-nmi-irq")
            | Some("--worker-irq-branch")
            | Some("--worker-arithmetic-stores")
            | Some("--worker-ane") => {
                let trace = env::args_os().nth(2).ok_or("missing worker trace path")?;
                let steps = env::args().nth(3).ok_or("missing step count")?.parse()?;
                let scenario = match env::args().nth(1).as_deref() {
                    Some("--worker-nmi") => Some(CpuScenario::BrkNmi(
                        env::args().nth(4).ok_or("missing NMI cycle")?.parse()?,
                    )),
                    Some("--worker-irq") => Some(CpuScenario::CliSeiIrq),
                    Some("--worker-nmi-irq") => Some(CpuScenario::IrqNmi(
                        env::args().nth(4).ok_or("missing NMI cycle")?.parse()?,
                    )),
                    Some("--worker-irq-branch") => Some(CpuScenario::BranchIrq {
                        crossing: env::args()
                            .nth(4)
                            .ok_or("missing branch crossing flag")?
                            .parse()?,
                    }),
                    Some("--worker-arithmetic-stores") => Some(CpuScenario::ArithmeticStores),
                    Some("--worker-ane") => Some(CpuScenario::Ane),
                    _ => None,
                };
                worker(
                    &root,
                    Path::new(&trace),
                    steps,
                    env::args().nth(1).as_deref() != Some("--worker"),
                    scenario,
                )
            }
            Some("--compare-trace") => {
                let trace = env::args_os().nth(2).ok_or("missing trace path")?;
                let count = env::args()
                    .nth(3)
                    .ok_or("missing required trace count")?
                    .parse()?;
                compare_trace(&root, Path::new(&trace), count)
            }
            Some("--compare-bus-trace") => {
                let trace = env::args_os().nth(2).ok_or("missing trace path")?;
                let count = env::args()
                    .nth(3)
                    .ok_or("missing required cycle count")?
                    .parse()?;
                compare_bus_trace(&root, Path::new(&trace), count, None)
            }
            Some("--count") => {
                let steps = env::args().nth(2).ok_or("missing step count")?.parse()?;
                if steps == 0 || steps > 8_991 {
                    return Err("step count must be between 1 and 8991".into());
                }
                compare(&root, steps, false, None)
            }
            Some("--bus-count") => {
                let steps = env::args().nth(2).ok_or("missing cycle count")?.parse()?;
                if steps == 0 || steps > 100_000 {
                    return Err("cycle count must be between 1 and 100000".into());
                }
                compare(&root, steps, true, None)
            }
            Some("--nmi-brk") => {
                for edge in 0..7 {
                    println!("Comparing NMI edge during BRK cycle {}", edge + 1);
                    compare(&root, 17, true, Some(CpuScenario::BrkNmi(edge)))?;
                }
                Ok(())
            }
            Some("--irq-cli-sei") => compare(&root, 12, true, Some(CpuScenario::CliSeiIrq)),
            Some("--nmi-irq") => {
                for edge in 0..7 {
                    println!("Comparing NMI edge during IRQ cycle {}", edge + 1);
                    compare(&root, 21, true, Some(CpuScenario::IrqNmi(edge)))?;
                }
                Ok(())
            }
            Some("--irq-branch") => {
                for crossing in [false, true] {
                    println!("Comparing taken branch IRQ, page crossing: {crossing}");
                    compare(
                        &root,
                        if crossing { 16 } else { 17 },
                        true,
                        Some(CpuScenario::BranchIrq { crossing }),
                    )?;
                }
                Ok(())
            }
            Some("--arithmetic-stores") => {
                compare(&root, 65, true, Some(CpuScenario::ArithmeticStores))?;
                println!("PASS: decimal-disabled results, LXA and all five page-crossing stores");
                Ok(())
            }
            Some("--ane") => {
                compare(&root, 64 * 6 + 1, true, Some(CpuScenario::Ane))?;
                println!("PASS: 64 ANE cases (A, X and operand combinations) match Mesen 2.1.1");
                Ok(())
            }
            None => compare(&root, DEFAULT_STEPS, false, None),
            Some(option) => Err(format!("unknown option {option}").into()),
        }
    }
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    windows::run()
}
