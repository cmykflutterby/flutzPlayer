//! Cycle-level accuracy probe (frame from plan step 2.5). Rust port of the former Mesen 2 Lua
//! trace tool: runs the `nes_*`/`nsf_*` crates in-process and headless, and writes a per-check
//! report under `_local/runtime-tests/accuracy/<run>/`.
//!
//! Suites and when they arrive:
//! - `fixtures` (now): the fetched test ROMs and reference logs are present and well-formed.
//! - `cpu` (now): CPU test ROM result codes, cycle-stamped bus traces, Mesen 2-derived tables.
//! - `apu` (step 5.10): APU, reset, DMA and transferred CPU test ROMs.
//! - `startup` (step 7.6): startup-profile state and first `INIT`/`PLAY` cycle timing.
//! - `chips` (steps 13.4-18.4): expansion-chip state at every play-tick boundary.
//!
//! The iNES header reading and the PPU status stub the test ROMs poll stay local to this probe.
//!
//! Usage: `cargo run -p nsf_system --example accuracy_trace_probe -- [--suite NAME]... [--run NAME]
//! [--out DIR] [--tests DIR] [--trace-rom PATH] [--list]`. Without `--suite`, every available
//! suite runs and pending suites are reported as skipped. Naming a pending suite exits 3.
//! `--trace-rom` selects a complete trace by its path relative to the test ROM directory.

#[path = "support/apu_harness.rs"]
mod apu_harness;
#[path = "support/cpu_rom.rs"]
mod cpu_rom;
#[path = "support/nsfplay.rs"]
mod nsfplay;
#[path = "support/probe_run.rs"]
mod probe_run;

use nes_hardware::{ClockProfile, CpuAccessKind, CpuBusCycle, NullEventSink, Region};
use nsf_format::parse;
use nsf_system::{NsfMachine, StartupProfile};
use probe_run::ProbeRun;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

struct Suite {
    name: &'static str,
    /// Plan step that makes the suite available; `None` once implemented.
    pending_until: Option<&'static str>,
    about: &'static str,
}

const SUITES: [Suite; 5] = [
    Suite {
        name: "fixtures",
        pending_until: None,
        about: "fetched test ROMs and reference logs are present and well-formed",
    },
    Suite {
        name: "cpu",
        pending_until: None,
        about: "CPU test ROMs, cycle-stamped bus traces, Mesen 2-derived tables",
    },
    Suite {
        name: "apu",
        pending_until: None,
        about: "APU, reset, DMA and transferred CPU test ROMs",
    },
    Suite {
        name: "startup",
        pending_until: None,
        about: "startup-profile state and first INIT/PLAY cycle timing",
    },
    Suite {
        name: "chips",
        pending_until: Some("13.4-18.4"),
        about: "expansion-chip state at play-tick boundaries",
    },
];

/// iNES header fields this probe needs (`NES\x1A` magic, PRG/CHR sizes, mapper number).
struct INes {
    prg_16k: u8,
    chr_8k: u8,
    mapper: u8,
}

fn read_ines(bytes: &[u8]) -> Option<INes> {
    (bytes.len() >= 16 && &bytes[..4] == b"NES\x1A").then(|| INes {
        prg_16k: bytes[4],
        chr_8k: bytes[5],
        mapper: (bytes[6] >> 4) | (bytes[7] & 0xF0),
    })
}

fn files_under(dir: &Path, ext: &str) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("{}: {e}", d.display()))?;
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext)) {
                found.push(p);
            }
        }
    }
    found.sort();
    Ok(found)
}

fn suite_fixtures(run: &mut ProbeRun, tests: &Path) {
    let roms = match files_under(&tests.join("tr"), "nes") {
        Ok(roms) => roms,
        Err(error) => {
            run.fail("fixtures/test-roms", error);
            return;
        }
    };
    if roms.is_empty() {
        run.fail(
            "fixtures/test-roms",
            format!(
                "no .nes files under {} (run build-init.ps1)",
                tests.join("tr").display()
            ),
        );
    } else {
        let mut by_mapper = std::collections::BTreeMap::<u8, usize>::new();
        let mut bad = Vec::new();
        let mut list = Vec::new();
        for rom in &roms {
            let rel = rom
                .strip_prefix(tests)
                .unwrap_or(rom)
                .to_string_lossy()
                .replace('\\', "/");
            match std::fs::read(rom).ok().as_deref().and_then(read_ines) {
                Some(h) => {
                    *by_mapper.entry(h.mapper).or_default() += 1;
                    list.push(serde_json::json!({ "rom": rel, "mapper": h.mapper, "prg_16k": h.prg_16k, "chr_8k": h.chr_8k }));
                }
                None => bad.push(rel),
            }
        }
        run.set("test_roms", serde_json::json!(list));
        let mappers = by_mapper
            .iter()
            .map(|(m, n)| format!("mapper {m}: {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        if bad.is_empty() {
            run.pass(
                "fixtures/test-roms",
                format!("{} iNES files ({mappers})", roms.len()),
            );
        } else {
            run.fail(
                "fixtures/test-roms",
                format!("not iNES: {}", bad.join(", ")),
            );
        }
    }
    let log = tests.join("qm").join("nestest.log");
    match std::fs::read_to_string(&log) {
        Ok(text) => {
            let lines = text.lines().filter(|l| !l.trim().is_empty()).count();
            let first = text.lines().next().unwrap_or("");
            if first.starts_with("C000") && first.contains("CYC:") {
                run.pass(
                    "fixtures/nestest-log",
                    format!("{lines} trace lines, starts at C000 with cycle counts"),
                );
            } else {
                run.fail(
                    "fixtures/nestest-log",
                    format!("unexpected first line `{first}`"),
                );
            }
        }
        Err(e) => run.fail("fixtures/nestest-log", format!("{}: {e}", log.display())),
    }
}

struct MesenVectorCase {
    edge_cycle: usize,
    first_vector: u16,
}

fn vector_for_case(edge_cycle: usize, brk: bool) -> Result<u16, String> {
    use nes_cpu::Cpu;
    use nes_hardware::{CpuBusCycle, CpuPins, MasterTick};

    let start = 0x0400u16;
    let mut memory = vec![0u8; 65536];
    memory[usize::from(start)..usize::from(start) + 3].copy_from_slice(if brk {
        &[0x00, 0xea, 0xea]
    } else {
        &[0x58, 0xea, 0xea]
    });
    memory[0xfffc..=0xfffd].copy_from_slice(&start.to_le_bytes());
    memory[0xfffa..=0xfffb].copy_from_slice(&0x9000u16.to_le_bytes());
    memory[0xfffe..=0xffff].copy_from_slice(&0xa000u16.to_le_bytes());
    let mut cpu = Cpu::new();
    let mut cycle = 0u64;
    let mut first_vector = None;
    let drive_cycle = |cpu: &mut Cpu,
                       memory: &mut [u8],
                       cycle: u64,
                       nmi: bool,
                       irq: bool,
                       first_vector: &mut Option<u16>|
     -> Result<(), String> {
        let access = cpu
            .next_bus_cycle(MasterTick(cycle * 12))
            .ok_or_else(|| format!("CPU stopped: {:?}", cpu.status()))?;
        if matches!(access, CpuBusCycle::Read(_))
            && matches!(access.address(), 0xfffa | 0xfffe)
            && first_vector.is_none()
        {
            *first_vector = Some(access.address());
        }
        let data = match access {
            CpuBusCycle::Read(read) => memory[usize::from(read.address)],
            CpuBusCycle::Write(write) => {
                memory[usize::from(write.address)] = write.value;
                write.value
            }
        };
        cpu.sample_pins(CpuPins {
            nmi,
            irq,
            ..CpuPins::default()
        });
        cpu.complete_bus_cycle(data);
        Ok(())
    };

    for _ in 0..7 {
        drive_cycle(
            &mut cpu,
            &mut memory,
            cycle,
            false,
            false,
            &mut first_vector,
        )?;
        cycle += 1;
    }

    if brk {
        for operation in 0..7 {
            drive_cycle(
                &mut cpu,
                &mut memory,
                cycle,
                operation == edge_cycle,
                false,
                &mut first_vector,
            )?;
            cycle += 1;
        }
    } else {
        for _ in 0..4 {
            drive_cycle(&mut cpu, &mut memory, cycle, false, true, &mut first_vector)?;
            cycle += 1;
        }
        for operation in 0..7 {
            drive_cycle(
                &mut cpu,
                &mut memory,
                cycle,
                operation == edge_cycle,
                true,
                &mut first_vector,
            )?;
            cycle += 1;
        }
    }

    first_vector.ok_or_else(|| format!("no interrupt vector read for edge {edge_cycle}"))
}

fn check_mesen_interrupt_fixtures(run: &mut ProbeRun) {
    let fixtures: serde_json::Value =
        match serde_json::from_str(include_str!("data/mesen2_cpu_interrupts.json")) {
            Ok(fixtures) => fixtures,
            Err(error) => {
                run.fail("cpu/mesen2-interrupt-vectors", error.to_string());
                return;
            }
        };
    if fixtures["source_commit"].as_str() != Some("137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1")
        || fixtures["core_sha256"].as_str()
            != Some("65f69a7bdb25c35fdca77c9c73e71ef3e8ec233380204d94cfc0179933048c74")
        || fixtures["reference"].as_str() != Some("Mesen 2.1.1 native core")
    {
        run.fail(
            "cpu/mesen2-interrupt-vectors",
            "fixture provenance does not match the pinned Mesen reference",
        );
        return;
    }
    let mut compared = 0usize;
    for (brk, key) in [(true, "nmi_during_brk"), (false, "nmi_during_irq")] {
        let Some(cases) = fixtures[key].as_array() else {
            run.fail(
                "cpu/mesen2-interrupt-vectors",
                format!("fixture table `{key}` is not an array"),
            );
            return;
        };
        for value in cases {
            let case = match (value["edge_cycle"].as_u64(), value["first_vector"].as_u64()) {
                (Some(edge_cycle), Some(first_vector)) if first_vector <= u16::MAX as u64 => {
                    MesenVectorCase {
                        edge_cycle: edge_cycle as usize,
                        first_vector: first_vector as u16,
                    }
                }
                _ => {
                    run.fail(
                        "cpu/mesen2-interrupt-vectors",
                        format!("invalid fixture row in `{key}`: {value}"),
                    );
                    return;
                }
            };
            match vector_for_case(case.edge_cycle, brk) {
                Ok(actual) if actual == case.first_vector => compared += 1,
                Ok(actual) => {
                    run.fail(
                        "cpu/mesen2-interrupt-vectors",
                        format!(
                            "{} edge {}: Mesen ${:04X}, CPU ${actual:04X}",
                            if brk { "BRK" } else { "IRQ" },
                            case.edge_cycle + 1,
                            case.first_vector
                        ),
                    );
                    return;
                }
                Err(error) => {
                    run.fail("cpu/mesen2-interrupt-vectors", error);
                    return;
                }
            }
        }
    }
    run.pass(
        "cpu/mesen2-interrupt-vectors",
        format!(
            "{compared} first-vector observations match {} ({})",
            fixtures["reference"].as_str().unwrap_or("unknown"),
            fixtures["source_commit"].as_str().unwrap_or("unknown")
        ),
    );
}

/// CPU ROMs that require the APU or DMA are run on the same hardware harness as the APU suite.
const PHASE5_ROMS: [(&str, &str); 7] = [
    ("instr_misc", "04-dummy_reads_apu.nes"),
    ("instr_timing", "1-instr_timing.nes"),
    ("instr_timing", "2-branch_timing.nes"),
    ("cpu_interrupts_v2", "1-cli_latency.nes"),
    ("cpu_interrupts_v2", "3-nmi_and_irq.nes"),
    ("cpu_interrupts_v2", "4-irq_and_dma.nes"),
    ("cpu_interrupts_v2", "5-branch_delays_irq.nes"),
];

const APU_ROM_CASES: [(&str, &str, bool); 16] = [
    ("apu_test/rom_singles", "1-len_ctr.nes", false),
    ("apu_test/rom_singles", "2-len_table.nes", false),
    ("apu_test/rom_singles", "3-irq_flag.nes", false),
    ("apu_test/rom_singles", "4-jitter.nes", false),
    ("apu_test/rom_singles", "5-len_timing.nes", false),
    ("apu_test/rom_singles", "6-irq_flag_timing.nes", false),
    ("apu_test/rom_singles", "7-dmc_basics.nes", false),
    ("apu_test/rom_singles", "8-dmc_rates.nes", false),
    ("apu_reset", "4015_cleared.nes", true),
    ("apu_reset", "4017_timing.nes", true),
    ("apu_reset", "4017_written.nes", true),
    ("apu_reset", "irq_flag_cleared.nes", true),
    ("apu_reset", "len_ctrs_enabled.nes", true),
    ("apu_reset", "works_immediately.nes", true),
    ("sprdma_and_dmc_dma", "sprdma_and_dmc_dma.nes", false),
    ("sprdma_and_dmc_dma", "sprdma_and_dmc_dma_512.nes", false),
];

const CPU_HZ: u64 = 1_789_773;
const MAX_ROM_CYCLES: u64 = CPU_HZ * 60;

fn run_apu_rom(path: &Path, require_soft_reset: bool) -> Result<(u64, u64), String> {
    let rom = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut machine = apu_harness::ApuMachine::new(&rom, ClockProfile::ntsc())?;
    for _ in 0..MAX_ROM_CYCLES {
        machine.begin_cycle()?;
        machine.end_cycle()?;
        machine.drain_events(|_| {});
        if let Some((status, message)) = machine.test_result() {
            match status {
                0 => {
                    if require_soft_reset && machine.soft_reset_count() == 0 {
                        return Err("ROM reported success without requesting a soft reset".into());
                    }
                    return Ok((machine.cycle(), machine.soft_reset_count()));
                }
                1..=0x7f => {
                    return Err(format!(
                        "{} status ${status:02X} after {} soft resets: {message}",
                        path.display(),
                        machine.soft_reset_count()
                    ));
                }
                _ => {}
            }
        }
    }
    let registers = machine.registers();
    let frame = machine.with_apu(|apu| apu.frame());
    Err(format!(
        "{} timed out after 60 emulated seconds and {} soft resets at PC ${:04X} (APU frame: {frame:?})",
        path.display(),
        machine.soft_reset_count(),
        registers.pc
    ))
}

fn suite_apu(run: &mut ProbeRun, tests: &Path) {
    run.set(
        "apu_test_roms",
        serde_json::json!(APU_ROM_CASES.len() + PHASE5_ROMS.len()),
    );
    run.set(
        "ppu_stub",
        serde_json::json!(
            "vblank at scanline 241 dot 1; cleared at pre-render dot 1; TriCNES timing: dots at master offsets 0/4/8, NMI sampled after dot A, $2002 read suppresses vblank set during dots A-B, 2-dot power-on lead; OAMADDR/OAMDATA stored; no rendering"
        ),
    );
    for (directory, file, require_soft_reset) in APU_ROM_CASES {
        let relative = format!("{directory}/{file}");
        let path = tests.join("tr").join(directory).join(file);
        match run_apu_rom(&path, require_soft_reset) {
            Ok((cycles, soft_resets)) => run.pass(
                format!("apu/rom/{relative}"),
                format!("status $00 after {cycles} CPU cycles; {soft_resets} soft resets"),
            ),
            Err(error) => run.fail(format!("apu/rom/{relative}"), error),
        }
    }
    for (group, file) in PHASE5_ROMS {
        let relative = format!("{group}/rom_singles/{file}");
        let path = tests.join("tr").join(&relative);
        match run_apu_rom(&path, false) {
            Ok((cycles, soft_resets)) => run.pass(
                format!("apu/rom/{relative}"),
                format!(
                    "status $00 after {cycles} CPU cycles; APU/DMA harness; {soft_resets} soft resets"
                ),
            ),
            Err(error) => run.fail(format!("apu/rom/{relative}"), error),
        }
    }
}

fn suite_cpu(run: &mut ProbeRun, tests: &Path, trace_rom: Option<&str>) {
    let trace_rom = trace_rom.map(|path| path.replace('\\', "/"));
    let test_sets = [
        ("instr_test-v5", "rom_singles", 16),
        ("instr_misc", "rom_singles", 4),
        ("instr_timing", "rom_singles", 2),
        ("cpu_interrupts_v2", "rom_singles", 5),
    ];
    let mut selected_trace_found = trace_rom.is_none();
    for (group, subdir, expected_count) in test_sets {
        let base = tests.join("tr").join(group).join(subdir);
        let mut roms = match files_under(&base, "nes") {
            Ok(roms) => roms,
            Err(error) => {
                run.fail(format!("cpu/roms/{group}"), error);
                continue;
            }
        };
        if roms.len() != expected_count {
            run.fail(
                format!("cpu/roms/{group}"),
                format!("found {} ROMs, expected {expected_count}", roms.len()),
            );
        }
        roms.sort();
        for path in roms {
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            let needs_apu_hardware = PHASE5_ROMS
                .iter()
                .any(|(rom_group, rom)| *rom_group == group && file == *rom);
            let relative = path
                .strip_prefix(tests.join("tr"))
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let full_trace = trace_rom
                .as_deref()
                .is_some_and(|requested| requested == relative);
            selected_trace_found |= full_trace;
            let trace_path = run
                .dir
                .join("traces")
                .join(format!("{}.tsv", relative.replace('/', "__")));
            if needs_apu_hardware && full_trace {
                run.fail(
                    format!("cpu/trace/{relative}"),
                    "complete cycle tracing is not available from the APU/DMA harness",
                );
                continue;
            }
            if needs_apu_hardware {
                match run_apu_rom(&path, false) {
                    Ok((cycles, soft_resets)) => run.pass(
                        format!("cpu/rom/{relative}"),
                        format!(
                            "status $00 after {cycles} CPU cycles; APU/DMA harness; {soft_resets} soft resets"
                        ),
                    ),
                    Err(error) => run.fail(format!("cpu/rom/{relative}"), error),
                }
                continue;
            }
            match cpu_rom::run_nrom(&path, trace_path.clone(), full_trace) {
                Ok(result) if result.status == 0 => run.pass(
                    format!("cpu/rom/{relative}"),
                    format!(
                        "status $00 after {} CPU cycles; {} trace records at {}{}",
                        result.cycles,
                        result.trace_records,
                        trace_path.display(),
                        if result.trace_complete {
                            " (complete)"
                        } else {
                            " (bounded head/tail)"
                        }
                    ),
                ),
                Ok(result) => run.fail(
                    format!("cpu/rom/{relative}"),
                    format!("unexpected result status ${:02X}", result.status),
                ),
                Err(error) => run.fail(format!("cpu/rom/{relative}"), error),
            }
        }
    }
    if let Some(requested) = trace_rom {
        if !selected_trace_found {
            run.fail(
                "cpu/trace-selection",
                format!("--trace-rom did not match a runnable ROM under tests/tr: {requested}"),
            );
        }
    }
    check_mesen_interrupt_fixtures(run);
}

fn suite_startup(run: &mut ProbeRun, root: &Path) {
    let examples = root.join("_local").join("nsf-examples");
    let mut files = match files_under(&examples, "nsf") {
        Ok(files) => files,
        Err(error) => {
            run.fail("startup/examples", error);
            return;
        }
    };
    if files.is_empty() {
        run.fail(
            "startup/examples",
            format!("no NSF files under {}", examples.display()),
        );
        return;
    }

    let mut dumps = Vec::new();
    for path in files.drain(..) {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                run.fail(format!("startup/{name}"), error.to_string());
                continue;
            }
        };
        let file = match parse(&bytes) {
            Ok(file) => file,
            Err(error) => {
                run.fail(format!("startup/{name}"), error.to_string());
                continue;
            }
        };
        if file.header().region_byte & 3 != 0 {
            run.fail(
                format!("startup/{name}"),
                "fixture is not an NTSC example as required by the fixture matrix",
            );
            continue;
        }

        let mut profile = StartupProfile::new(&file, Region::Ntsc);
        let song = file.header().starting_song;
        profile.entry.registers.a = song;
        let mut machine = match NsfMachine::new(&file, Region::Ntsc) {
            Ok(machine) => machine,
            Err(error) => {
                run.fail(format!("startup/{name}"), error.to_string());
                continue;
            }
        };
        let mut sink = NullEventSink;
        if let Err(error) = machine.start_track(&file, song, &mut sink) {
            run.fail(format!("startup/{name}"), error.to_string());
            continue;
        }
        if machine.registers() != profile.entry.registers {
            run.fail(
                format!("startup/{name}"),
                format!(
                    "entry registers {:?}, expected {:?}",
                    machine.registers(),
                    profile.entry.registers
                ),
            );
            continue;
        }

        let ram: Vec<u8> = (0..0x800)
            .map(|address| machine.memory().peek(address).resolve(0))
            .collect();
        let first_init = match machine.clock_cpu_cycle(&mut sink) {
            Ok(cycle) => cycle,
            Err(error) => {
                run.fail(format!("startup/{name}"), error.to_string());
                continue;
            }
        };
        let init_fetch = matches!(
            first_init.cpu_bus_cycle,
            Some(CpuBusCycle::Read(read))
                if read.address == file.header().init_address
                    && read.kind == CpuAccessKind::OpcodeFetch
        );
        if !init_fetch {
            run.fail(
                format!("startup/{name}"),
                format!(
                    "first CPU bus cycle {:?} did not fetch INIT at ${:04X}",
                    first_init.cpu_bus_cycle,
                    file.header().init_address
                ),
            );
            continue;
        }

        let mut init_return_at = None;
        let mut first_play = None;
        for _ in 0..6_000_000 {
            let cycle = match machine.clock_cpu_cycle(&mut sink) {
                Ok(cycle) => cycle,
                Err(error) => {
                    run.fail(format!("startup/{name}"), error.to_string());
                    break;
                }
            };
            if cycle.call_returned == Some(nsf_system::PlayerRoutine::Init) {
                init_return_at = Some(cycle.at.0);
            }
            if cycle.play_started {
                let play_fetch = matches!(
                    cycle.cpu_bus_cycle,
                    Some(CpuBusCycle::Read(read))
                        if read.address == file.header().play_address
                            && read.kind == CpuAccessKind::OpcodeFetch
                );
                if play_fetch {
                    first_play = Some((cycle.cpu_cycle, cycle.at.0));
                }
                break;
            }
        }
        let Some((play_cycle, play_at)) = first_play else {
            run.fail(
                format!("startup/{name}"),
                "no PLAY opcode fetch was observed within the 6,000,000-cycle bound",
            );
            continue;
        };

        let writes: Vec<_> = profile
            .writes()
            .iter()
            .map(|write| {
                serde_json::json!({
                    "cpu_cycle": write.cpu_cycle,
                    "address": format!("{:04X}", write.access.address),
                    "value": format!("{:02X}", write.access.value),
                    "master_tick": write.access.at.0,
                })
            })
            .collect();
        let pulse = machine.apu().pulse(0);
        let startup_dump = serde_json::json!({
            "file": name,
            "song_index": song,
            "region": format!("{:?}", profile.region),
            "clock": {
                "master_hz": {
                    "num": profile.clock.master_hz.num(),
                    "den": profile.clock.master_hz.den(),
                },
                "cpu_divisor": profile.clock.cpu_divisor,
                "apu_cpu_cycles": profile.clock.apu_cpu_cycles,
            },
            "profile_writes": writes,
            "deferred_fds_writes": profile.deferred_fds_writes.map(|deferred| {
                deferred.iter().map(|write| {
                    serde_json::json!({
                        "address": format!("{:04X}", write.address),
                        "value": format!("{:02X}", write.value),
                    })
                }).collect::<Vec<_>>()
            }),
            "observed_state": {
                "cpu_registers": {
                    "pc": format!("{:04X}", machine.registers().pc),
                    "a": machine.registers().a,
                    "x": machine.registers().x,
                    "y": machine.registers().y,
                    "sp": machine.registers().sp,
                    "p": format!("{:02X}", machine.registers().p),
                },
                "ram_zero": ram.iter().all(|&value| value == 0),
                "ram_fnv1a64": format!("{:016x}", nsfplay::fnv1a(0, &ram)),
                "apu": {
                    "pulse1": format!("{pulse:?}"),
                    "pulse2": format!("{:?}", machine.apu().pulse(1)),
                    "triangle": format!("{:?}", machine.apu().triangle()),
                    "noise": format!("{:?}", machine.apu().noise()),
                    "dmc": format!("{:?}", machine.apu().dmc()),
                    "frame": format!("{:?}", machine.apu().frame()),
                },
            },
            "first_init": {
                "cpu_cycle": first_init.cpu_cycle,
                "master_tick": first_init.at.0,
                "bus_address": format!("{:04X}", file.header().init_address),
            },
            "init_return_master_tick": init_return_at,
            "first_play": {
                "cpu_cycle": play_cycle,
                "master_tick": play_at,
                "bus_address": format!("{:04X}", file.header().play_address),
            },
        });
        dumps.push(startup_dump);
        run.pass(
            format!("startup/{name}"),
            format!(
                "{} startup writes; INIT at cycle {}, first PLAY at cycle {} (tick {})",
                profile.writes().len(),
                first_init.cpu_cycle,
                play_cycle,
                play_at
            ),
        );
    }
    run.set("startup_profiles", serde_json::Value::Array(dumps));
}

fn main() -> ExitCode {
    let root = nsfplay::repo_root();
    let mut tests = root.join("_local").join("nsf-tests");
    let (mut out, mut run_name, mut trace_rom, mut wanted) =
        (None, None, None, Vec::<String>::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} needs a value"))
        };
        match arg.as_str() {
            "--suite" => wanted.push(value("--suite")),
            "--run" => run_name = Some(value("--run")),
            "--out" => out = Some(PathBuf::from(value("--out"))),
            "--tests" => tests = PathBuf::from(value("--tests")),
            "--trace-rom" => trace_rom = Some(value("--trace-rom")),
            "--list" => {
                for s in &SUITES {
                    println!(
                        "{:<9} {:<18} {}",
                        s.name,
                        s.pending_until
                            .map_or("available".into(), |p| format!("pending ({p})")),
                        s.about
                    );
                }
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument {other}");
                return ExitCode::from(2);
            }
        }
    }
    for w in &wanted {
        match SUITES.iter().find(|s| s.name == w) {
            None => {
                eprintln!("unknown suite {w} (see --list)");
                return ExitCode::from(2);
            }
            Some(Suite {
                pending_until: Some(step),
                ..
            }) => {
                eprintln!("suite {w} is not implemented yet; it arrives in plan step {step}");
                return ExitCode::from(3);
            }
            Some(_) => {}
        }
    }

    let mut run = match ProbeRun::start("accuracy", &root, out, run_name) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("FAIL: {e}");
            return ExitCode::from(2);
        }
    };
    println!("accuracy run {}", run.name);
    run.set("tests_dir", serde_json::json!(tests.display().to_string()));
    let mut suites = Vec::new();
    for s in &SUITES {
        let selected = if wanted.is_empty() {
            true
        } else {
            wanted.iter().any(|w| w == s.name)
        };
        if !selected {
            continue;
        }
        suites.push(serde_json::json!({ "suite": s.name, "pending_until": s.pending_until }));
        match (s.name, s.pending_until) {
            (_, Some(step)) => run.skip(
                format!("{}/*", s.name),
                format!("arrives in plan step {step}"),
            ),
            ("fixtures", None) => suite_fixtures(&mut run, &tests),
            ("cpu", None) => suite_cpu(&mut run, &tests, trace_rom.as_deref()),
            ("apu", None) => suite_apu(&mut run, &tests),
            ("startup", None) => suite_startup(&mut run, &root),
            (name, None) => unreachable!("suite {name} has no runner"),
        }
    }
    run.set("suites", serde_json::json!(suites));
    run.finish()
}
