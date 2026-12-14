//! Compares VRC6 register-driven state with Mesen's bounded per-cycle VRC6 capture.

#[cfg(not(windows))]
fn main() {
    eprintln!("the Mesen 2 interop core is built for Windows only");
    std::process::exit(1);
}

#[cfg(windows)]
#[path = "support/apu_scenario.rs"]
mod apu_scenario;
#[cfg(windows)]
#[path = "support/mesen.rs"]
mod mesen;
#[cfg(windows)]
#[path = "support/nsf_gen.rs"]
mod nsf_gen;
#[cfg(windows)]
#[path = "support/nsfplay.rs"]
mod nsfplay;

#[cfg(windows)]
mod probe {
    use std::{
        env, fs,
        path::{Path, PathBuf},
    };

    use crate::{
        apu_scenario::{self, Region, Scenario},
        mesen::{self, CycleRecord, Mesen, Vrc6PulseState, Vrc6SawState, Vrc6State, BATCH},
        nsf_gen, nsfplay,
    };
    use nes_expansion_vrc6::Vrc6Audio;
    use nes_hardware::{CpuAccessKind, CpuBusCycle, NullEventSink, Region as NsfRegion};
    use nsf_system::NsfMachine;

    type Error = Box<dyn std::error::Error>;

    fn check_state(
        name: &str,
        cycle: u64,
        ours: &Vrc6Audio,
        theirs: Vrc6State,
        frequency_written: [bool; 3],
    ) -> Result<(), Error> {
        let regs = ours.registers();
        let pulses = ours.pulses();
        let saw = ours.saw();
        let expected = [
            Vrc6PulseState {
                volume: regs.pulses[0].volume,
                duty_cycle: regs.pulses[0].duty,
                ignore_duty: u8::from(regs.pulses[0].ignore_duty),
                enabled: u8::from(regs.pulses[0].enabled),
                frequency: regs.pulses[0].period,
                timer: i32::from(pulses[0].timer()),
                step: pulses[0].step(),
                frequency_shift: regs.frequency_shift,
                output: pulses[0].output(),
            },
            Vrc6PulseState {
                volume: regs.pulses[1].volume,
                duty_cycle: regs.pulses[1].duty,
                ignore_duty: u8::from(regs.pulses[1].ignore_duty),
                enabled: u8::from(regs.pulses[1].enabled),
                frequency: regs.pulses[1].period,
                timer: i32::from(pulses[1].timer()),
                step: pulses[1].step(),
                frequency_shift: regs.frequency_shift,
                output: pulses[1].output(),
            },
        ];
        let expected_saw = Vrc6SawState {
            accumulator_rate: regs.saw.accumulator_rate,
            accumulator: saw.accumulator(),
            enabled: u8::from(regs.saw.enabled),
            frequency: regs.saw.period,
            timer: i32::from(saw.timer()),
            step: saw.step(),
            frequency_shift: regs.frequency_shift,
            output: saw.output(),
        };
        for (index, (mut actual, mut expected)) in
            [(theirs.pulse1, expected[0]), (theirs.pulse2, expected[1])]
                .into_iter()
                .enumerate()
        {
            if !frequency_written[index] {
                actual.frequency = 0;
                expected.frequency = 0;
            }
            if actual != expected {
                return Err(format!(
                    "{name}: pulse {} differs at CPU cycle {cycle}: ours {expected:?}, Mesen {actual:?}",
                    index + 1
                )
                .into());
            }
        }
        let mut actual_saw = theirs.saw;
        let mut expected_saw = expected_saw;
        if !frequency_written[2] {
            actual_saw.frequency = 0;
            expected_saw.frequency = 0;
        }
        if actual_saw != expected_saw {
            return Err(format!(
                "{name}: saw differs at CPU cycle {cycle}: ours {expected_saw:?}, Mesen {:?}",
                actual_saw
            )
            .into());
        }
        if theirs.halt_audio != u8::from(regs.halt_audio) {
            return Err(format!(
                "{name}: audio halt differs at CPU cycle {cycle}: ours {}, Mesen {}",
                regs.halt_audio, theirs.halt_audio
            )
            .into());
        }
        Ok(())
    }

    fn apply_record(
        name: &str,
        record: &CycleRecord,
        audio: &mut Vrc6Audio,
        checked: &mut u64,
        writes: &mut u64,
        frequency_written: &mut [u8; 3],
    ) -> Result<(), Error> {
        audio.clock_cpu_cycle();
        if record.operation == mesen::OPERATION_WRITE
            && matches!(
                record.address,
                0x9000..=0x9003 | 0xa000..=0xa002 | 0xb000..=0xb002
            )
        {
            audio.write_register(record.address, record.value);
            *writes += 1;
            match record.address {
                0x9001 => frequency_written[0] |= 1,
                0x9002 => frequency_written[0] |= 2,
                0xa001 => frequency_written[1] |= 1,
                0xa002 => frequency_written[1] |= 2,
                0xb001 => frequency_written[2] |= 1,
                0xb002 => frequency_written[2] |= 2,
                _ => {}
            }
        }
        if record.has_vrc6 == 0 {
            return Err(format!(
                "{name}: Mesen did not capture VRC6 state at CPU cycle {}",
                record.cpu.cycle_count
            )
            .into());
        }
        check_state(
            name,
            record.cpu.cycle_count,
            audio,
            record.vrc6,
            frequency_written.map(|written| written == 3),
        )?;
        *checked += 1;
        Ok(())
    }

    fn compare_scenario(
        mesen: &mut Mesen,
        name: &str,
        bytes: &[u8],
        scenario: &Scenario,
        extension: &str,
        out: &PathBuf,
    ) -> Result<(u64, u64), Error> {
        let path = out.join(format!("{name}.{extension}"));
        fs::write(&path, bytes)?;
        let reset = mesen.power_on(&path)?;
        let mut audio = Vrc6Audio::default();
        let (mut checked, mut writes) = (0, 0);
        let mut frequency_written = [0u8; 3];
        for record in &reset {
            apply_record(
                name,
                record,
                &mut audio,
                &mut checked,
                &mut writes,
                &mut frequency_written,
            )?;
        }

        let mut remaining = scenario.program_cycles();
        while remaining != 0 {
            let batch = remaining.min(u64::from(BATCH)) as u32;
            let records = mesen.run(batch)?;
            let count = records.len() as u64;
            for record in records {
                apply_record(
                    name,
                    record,
                    &mut audio,
                    &mut checked,
                    &mut writes,
                    &mut frequency_written,
                )?;
            }
            if count == 0 {
                return Err(format!("{name}: Mesen produced no cycle records").into());
            }
            remaining = remaining.saturating_sub(count);
        }
        Ok((checked, writes))
    }

    fn is_vrc6_write(address: u16) -> bool {
        matches!(
            address,
            0x9000..=0x9003 | 0xa000..=0xa002 | 0xb000..=0xb002
        )
    }

    fn print_play_trace(
        name: &str,
        cycle: u64,
        registers: (u16, u8, u8, u8, u8, u8),
        writes: &[(u64, u16, u8)],
        memory_accesses: &[(u64, u16, u8, bool)],
    ) {
        println!(
            "{name}: PLAY entry near cycle {cycle}: PC=${:04X} A=${:02X} X=${:02X} Y=${:02X} SP=${:02X} P=${:02X}",
            registers.0, registers.1, registers.2, registers.3, registers.4, registers.5
        );
        for (cycle, address, value) in writes {
            println!("  cycle {cycle}: ${address:04X} <- ${value:02X}");
        }
        for (cycle, address, value, write) in memory_accesses.iter().take(12) {
            println!(
                "  cycle {cycle}: {} ${address:04X} ${value:02X}",
                if *write { "write" } else { "read " }
            );
        }
    }

    fn trace_nsf(mesen: &mut Mesen, path: &Path) -> Result<(), Error> {
        let bytes = fs::read(path)?;
        let header = nsfplay::NsfHeader::read(&bytes)?;
        let init_address = u16::from_le_bytes([bytes[0x0a], bytes[0x0b]]);
        let play_address = u16::from_le_bytes([bytes[0x0c], bytes[0x0d]]);
        let song_index = u8::try_from(header.start - 1)?;
        let region = if header.plays_pal() {
            NsfRegion::Pal
        } else {
            NsfRegion::Ntsc
        };
        let clock_rate: u32 = match region {
            NsfRegion::Pal => 1_662_607,
            NsfRegion::Ntsc => 1_789_773,
        };
        let max_cycles = u64::from(clock_rate) * 2;

        let file = nsf_format::parse(&bytes)?;
        let mut machine = NsfMachine::new(&file, region)?;
        let mut sink = NullEventSink;
        machine.start_track(&file, song_index, &mut sink)?;
        let machine_init_registers = machine.registers();
        let (mut play_count, mut machine_entry, mut machine_cycle) = (0, None, 0);
        let mut machine_writes = Vec::new();
        let mut machine_memory = Vec::new();
        let mut machine_opcodes = Vec::new();
        let mut machine_rom_reads = Vec::new();
        let mut machine_bank_writes = Vec::new();
        let mut machine_banks = None;
        let mut machine_init_ram_writes = Vec::new();
        let mut last_machine_opcode = 0;
        let mut machine_init_write_context = Vec::new();
        while machine.cpu_cycles() < max_cycles {
            let cycle = machine.clock_cpu_cycle(&mut sink)?;
            let cycle_number = machine.cpu_cycles().saturating_sub(1);
            if let Some(CpuBusCycle::Read(read)) = cycle.cpu_bus_cycle {
                if read.kind == CpuAccessKind::OpcodeFetch {
                    last_machine_opcode = read.address;
                }
            }
            if let Some(CpuBusCycle::Write(write)) = cycle.cpu_bus_cycle {
                if (0x5ff8..=0x5fff).contains(&write.address) {
                    machine_bank_writes.push((cycle_number, write.address, write.value));
                }
                if play_count == 0 && (0x7e00..=0x7e03).contains(&write.address) {
                    machine_init_ram_writes.push((cycle_number, write.address, write.value));
                    if write.address == 0x7e00 {
                        let registers = machine.registers();
                        machine_init_write_context.push((
                            cycle_number,
                            write.value,
                            last_machine_opcode,
                            registers.a,
                            registers.x,
                            registers.y,
                            registers.sp,
                            registers.p,
                        ));
                    }
                }
            }
            if cycle.play_started {
                play_count += 1;
                if play_count == 1 {
                    let registers = machine.registers();
                    machine_entry = Some((
                        registers.pc,
                        registers.a,
                        registers.x,
                        registers.y,
                        registers.sp,
                        registers.p,
                    ));
                    machine_cycle = cycle_number;
                    machine_banks = Some(
                        (0..8)
                            .map(|slot| machine.memory().peek(0x5ff8 + slot).value)
                            .collect::<Vec<_>>(),
                    );
                } else {
                    break;
                }
            }
            if play_count == 1 {
                if let Some(CpuBusCycle::Read(read)) = cycle.cpu_bus_cycle {
                    if read.kind == CpuAccessKind::OpcodeFetch && machine_opcodes.len() < 40 {
                        let registers = machine.registers();
                        machine_opcodes.push((
                            cycle_number,
                            read.address,
                            machine.memory().peek(read.address).value,
                            registers.a,
                            registers.x,
                            registers.y,
                            registers.sp,
                            registers.p,
                        ));
                    }
                }
                match cycle.cpu_bus_cycle {
                    Some(CpuBusCycle::Write(write)) => {
                        if is_vrc6_write(write.address) {
                            machine_writes.push((cycle_number, write.address, write.value));
                        }
                        if machine_memory.len() < 40 && (0x6000..=0x7fff).contains(&write.address) {
                            machine_memory.push((cycle_number, write.address, write.value, true));
                        }
                    }
                    Some(CpuBusCycle::Read(read))
                        if machine_memory.len() < 40
                            && matches!(
                                read.kind,
                                CpuAccessKind::Data | CpuAccessKind::Operand
                            )
                            && (0x6000..=0x7fff).contains(&read.address) =>
                    {
                        machine_memory.push((
                            cycle_number,
                            read.address,
                            machine.memory().peek(read.address).value,
                            false,
                        ));
                    }
                    Some(CpuBusCycle::Read(read))
                        if read.address >= 0x8000
                            && machine_rom_reads.len() < 100
                            && matches!(
                                read.kind,
                                CpuAccessKind::Data | CpuAccessKind::Operand
                            ) =>
                    {
                        machine_rom_reads.push((
                            cycle_number,
                            read.address,
                            machine.memory().peek(read.address).value,
                        ));
                    }
                    _ => {}
                }
            }
        }
        let machine_entry =
            machine_entry.ok_or("NsfMachine did not start PLAY within two seconds")?;

        mesen.power_on(path)?;
        let (mut mesen_play_count, mut mesen_entry, mut mesen_cycle) = (0, None, 0);
        let mut mesen_init_entry = None;
        let mut mesen_writes = Vec::new();
        let mut mesen_memory = Vec::new();
        let mut mesen_opcodes = Vec::new();
        let mut mesen_rom_reads = Vec::new();
        let mut mesen_bank_writes = Vec::new();
        let mut mesen_init_ram_writes = Vec::new();
        let mut last_mesen_opcode = 0;
        let mut mesen_init_write_context = Vec::new();
        let mut remaining = max_cycles;
        const MESEN_BIOS_PLAY_JSR: u16 = 0x4113;
        while remaining != 0 && mesen_play_count < 2 {
            let batch = remaining.min(u64::from(BATCH)) as u32;
            let records = mesen.run(batch)?;
            let count = records.len() as u64;
            for record in records {
                let previous_opcode = last_mesen_opcode;
                if record.operation == mesen::OPERATION_EXEC_OPCODE {
                    last_mesen_opcode = record.address;
                }
                if mesen_init_entry.is_none()
                    && record.operation == mesen::OPERATION_EXEC_OPCODE
                    && record.address == init_address
                {
                    mesen_init_entry = Some(record.cpu);
                }
                if mesen_play_count == 0
                    && record.operation == mesen::OPERATION_WRITE
                    && (0x7e00..=0x7e03).contains(&record.address)
                {
                    mesen_init_ram_writes.push((
                        record.cpu.cycle_count,
                        record.address,
                        record.value,
                    ));
                    if record.address == 0x7e00 {
                        mesen_init_write_context.push((
                            record.cpu.cycle_count,
                            record.value,
                            last_mesen_opcode,
                            record.cpu.a,
                            record.cpu.x,
                            record.cpu.y,
                            record.cpu.sp,
                            record.cpu.ps,
                        ));
                    }
                }
                if record.operation == mesen::OPERATION_EXEC_OPCODE
                    && record.address == play_address
                    && previous_opcode == MESEN_BIOS_PLAY_JSR
                {
                    mesen_play_count += 1;
                    if mesen_play_count == 1 {
                        mesen_entry = Some((
                            record.cpu.pc,
                            record.cpu.a,
                            record.cpu.x,
                            record.cpu.y,
                            record.cpu.sp,
                            record.cpu.ps,
                        ));
                        mesen_cycle = record.cpu.cycle_count;
                    } else {
                        break;
                    }
                }
                if mesen_play_count == 1
                    && record.operation == mesen::OPERATION_WRITE
                    && is_vrc6_write(record.address)
                {
                    mesen_writes.push((record.cpu.cycle_count, record.address, record.value));
                }
                if mesen_memory.len() < 40
                    && mesen_play_count == 1
                    && (0x6000..=0x7fff).contains(&record.address)
                    && matches!(
                        record.operation,
                        mesen::OPERATION_READ
                            | mesen::OPERATION_WRITE
                            | mesen::OPERATION_EXEC_OPERAND
                    )
                {
                    mesen_memory.push((
                        record.cpu.cycle_count,
                        record.address,
                        record.value,
                        record.operation == mesen::OPERATION_WRITE,
                    ));
                }
                if record.operation == mesen::OPERATION_WRITE
                    && (0x5ff8..=0x5fff).contains(&record.address)
                {
                    mesen_bank_writes.push((record.cpu.cycle_count, record.address, record.value));
                }
                if mesen_play_count == 1
                    && record.operation == mesen::OPERATION_EXEC_OPCODE
                    && mesen_opcodes.len() < 40
                {
                    mesen_opcodes.push((
                        record.cpu.cycle_count,
                        record.address,
                        record.value,
                        record.cpu.a,
                        record.cpu.x,
                        record.cpu.y,
                        record.cpu.sp,
                        record.cpu.ps,
                    ));
                }
                if mesen_play_count == 1
                    && record.address >= 0x8000
                    && matches!(
                        record.operation,
                        mesen::OPERATION_READ | mesen::OPERATION_EXEC_OPERAND
                    )
                    && mesen_rom_reads.len() < 100
                {
                    mesen_rom_reads.push((record.cpu.cycle_count, record.address, record.value));
                }
            }
            if count == 0 {
                return Err("Mesen produced no cycle records while tracing NSF".into());
            }
            remaining = remaining.saturating_sub(count);
        }
        let mesen_entry = mesen_entry.ok_or("Mesen did not start PLAY within two seconds")?;

        println!(
            "NSF: {}, song {}, PLAY address ${play_address:04X}; NSFPlay reference period {} us",
            path.display(),
            header.start,
            header.play_period_us()
        );
        println!(
            "INIT address ${init_address:04X}; NsfMachine INIT entry: PC=${:04X} A=${:02X} X=${:02X} Y=${:02X} SP=${:02X} P=${:02X}",
            machine_init_registers.pc,
            machine_init_registers.a,
            machine_init_registers.x,
            machine_init_registers.y,
            machine_init_registers.sp,
            machine_init_registers.p
        );
        if let Some(registers) = mesen_init_entry {
            println!(
                "Mesen INIT entry: PC=${:04X} A=${:02X} X=${:02X} Y=${:02X} SP=${:02X} P=${:02X}",
                registers.pc, registers.a, registers.x, registers.y, registers.sp, registers.ps
            );
        }
        println!("NsfMachine INIT writes to $7E00-$7E03: {machine_init_ram_writes:?}");
        println!("Mesen INIT writes to $7E00-$7E03: {mesen_init_ram_writes:?}");
        println!("NsfMachine INIT $7E00 write context: {machine_init_write_context:?}");
        println!("Mesen INIT $7E00 write context: {mesen_init_write_context:?}");
        println!(
            "Header banks: {}; NsfMachine banks at first PLAY: {}",
            bytes[0x70..0x78]
                .iter()
                .map(|bank| format!("{bank:02X}"))
                .collect::<Vec<_>>()
                .join(" "),
            machine_banks
                .unwrap_or_default()
                .iter()
                .map(|bank| format!("{bank:02X}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        println!("NsfMachine CPU bank writes: {machine_bank_writes:?}");
        println!("Mesen CPU bank writes: {mesen_bank_writes:?}");
        print_play_trace(
            "NsfMachine",
            machine_cycle,
            machine_entry,
            &machine_writes,
            &machine_memory,
        );
        print_play_trace(
            "Mesen",
            mesen_cycle,
            mesen_entry,
            &mesen_writes,
            &mesen_memory,
        );
        if let Some((index, (ours, theirs))) = machine_opcodes
            .iter()
            .zip(&mesen_opcodes)
            .enumerate()
            .find(|(_, (ours, theirs))| ours.1 != theirs.1 || ours.2 != theirs.2)
        {
            println!(
                "First PLAY instruction-path difference at opcode {index}: NsfMachine ${:04X}/${:02X}, Mesen ${:04X}/${:02X}",
                ours.1, ours.2, theirs.1, theirs.2
            );
        } else {
            println!(
                "First {} PLAY opcode fetches match",
                machine_opcodes.len().min(mesen_opcodes.len())
            );
        }
        if let Some((index, (ours, theirs))) = machine_rom_reads
            .iter()
            .zip(&mesen_rom_reads)
            .enumerate()
            .find(|(_, (ours, theirs))| ours.1 != theirs.1 || ours.2 != theirs.2)
        {
            println!(
                "First PLAY PRG-data read difference at read {index}: NsfMachine cycle {} ${:04X}=${:02X}, Mesen cycle {} ${:04X}=${:02X}",
                ours.0, ours.1, ours.2, theirs.0, theirs.1, theirs.2
            );
            for offset in index.saturating_sub(3)..(index + 2).min(machine_rom_reads.len()) {
                if let Some((left, right)) = machine_rom_reads
                    .get(offset)
                    .zip(mesen_rom_reads.get(offset))
                {
                    println!(
                        "  PRG read {offset}: NsfMachine ${:04X}=${:02X}, Mesen ${:04X}=${:02X}",
                        left.1, left.2, right.1, right.2
                    );
                }
            }
        } else {
            println!(
                "First {} PLAY PRG-data reads match",
                machine_rom_reads.len().min(mesen_rom_reads.len())
            );
        }
        if let Some((index, (ours, theirs))) = machine_memory
            .iter()
            .zip(&mesen_memory)
            .enumerate()
            .find(|(_, (ours, theirs))| {
                ours.1 != theirs.1 || ours.2 != theirs.2 || ours.3 != theirs.3
            })
        {
            println!(
                "First PLAY work-RAM access difference at access {index}: NsfMachine {} ${:04X}=${:02X}, Mesen {} ${:04X}=${:02X}",
                if ours.3 { "write" } else { "read" },
                ours.1,
                ours.2,
                if theirs.3 { "write" } else { "read" },
                theirs.1,
                theirs.2
            );
        } else {
            println!(
                "First {} PLAY work-RAM accesses match",
                machine_memory.len().min(mesen_memory.len())
            );
        }
        println!(
            "Mesen/NsfMachine first PLAY entry delta: {} CPU cycles",
            mesen_cycle.abs_diff(machine_cycle)
        );
        Ok(())
    }

    pub fn run() -> Result<(), Error> {
        let mut selected = None;
        let mut trace_file = None;
        let mut forms = vec!["nsf", "cart"];
        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--case" => selected = Some(args.next().ok_or("--case needs a name")?),
                "--trace-nsf" => {
                    trace_file = Some(PathBuf::from(
                        args.next().ok_or("--trace-nsf needs a path")?,
                    ))
                }
                "--form" => {
                    forms = match args.next().as_deref() {
                        Some("nsf") => vec!["nsf"],
                        Some("cart") => vec!["cart"],
                        Some("both") => vec!["nsf", "cart"],
                        _ => return Err("--form needs nsf, cart, or both".into()),
                    }
                }
                other => return Err(format!("unknown argument {other}").into()),
            }
        }

        let root = nsfplay::repo_root();
        let out = root.join("_local").join("runtime-tests").join("mesen-vrc6");
        fs::create_dir_all(&out)?;
        let mut mesen = Mesen::open(&root)?;
        mesen.configure_wave_capture();
        println!("MesenCore.dll SHA-256 {}", mesen.dll_sha256);
        if let Some(path) = trace_file {
            return trace_nsf(&mut mesen, &path);
        }
        let mut scenario_count = 0;
        let mut cycle_count = 0;
        let mut write_count = 0;

        for spec in nsf_gen::family("vrc6") {
            if selected.as_ref().is_some_and(|name| name != &spec.name) {
                continue;
            }
            let scenario = apu_scenario::build_vrc6_mapper24(&spec, Region::Ntsc)?;
            let generated = nsf_gen::generate(spec)?;
            for form in &forms {
                let (bytes, extension) = match *form {
                    "nsf" => (generated.bytes.as_slice(), "nsf"),
                    "cart" => (scenario.rom.as_slice(), "nes"),
                    _ => unreachable!("CLI validates forms"),
                };
                let (cycles, writes) = compare_scenario(
                    &mut mesen,
                    &format!("{}-{form}", generated.name),
                    bytes,
                    &scenario,
                    extension,
                    &out,
                )?;
                println!(
                    "MATCH {} {form}: {cycles} CPU cycles, {writes} VRC6 register writes",
                    generated.name
                );
                cycle_count += cycles;
                write_count += writes;
                scenario_count += 1;
            }
        }
        if scenario_count == 0 {
            return Err("no VRC6 scenarios selected".into());
        }
        println!(
            "PASS: {scenario_count} VRC6 scenario forms, {cycle_count} cycle states, {write_count} writes"
        );
        Ok(())
    }
}

#[cfg(windows)]
fn main() {
    if let Err(error) = probe::run() {
        eprintln!("FAIL: {error}");
        std::process::exit(1);
    }
}
