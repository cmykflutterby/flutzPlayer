//! Run the NROM CPU instruction test ROMs through the public CPU API.

use nes_cpu::{Cpu, CpuStatus};
use nes_hardware::{CpuBusCycle, CpuPins, MasterTick};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

const CPU_HZ: u64 = 1_789_773;

fn check_reset_protocol(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let program = [
        0xad, 0x04, 0x60, 0xd0, 0x21, 0xa9, 0x80, 0x8d, 0x00, 0x60, 0xa9, 0xde, 0x8d, 0x01, 0x60,
        0xa9, 0xb0, 0x8d, 0x02, 0x60, 0xa9, 0x61, 0x8d, 0x03, 0x60, 0xa9, 0x01, 0x8d, 0x04, 0x60,
        0xa9, 0x81, 0x8d, 0x00, 0x60, 0x4c, 0x23, 0x80, 0xa9, 0x00, 0x8d, 0x00, 0x60, 0x4c, 0x2b,
        0x80,
    ];
    let mut rom = vec![0; 16 + 0x4000];
    rom[..4].copy_from_slice(b"NES\x1a");
    rom[4] = 1;
    rom[16..16 + program.len()].copy_from_slice(&program);
    rom[16 + 0x3ffc] = 0;
    rom[16 + 0x3ffd] = 0x80;
    let directory = root.join("_local").join("runtime-tests").join("cpu");
    fs::create_dir_all(&directory)?;
    let path = directory.join("reset-protocol.nes");
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => file.write_all(&rom)?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if fs::read(&path)? != rom {
                return Err(format!("existing fixture differs: {}", path.display()).into());
            }
        }
        Err(error) => return Err(error.into()),
    }
    let cycles = run_rom(&path)?;
    if cycles < CPU_HZ / 10 {
        return Err(format!("reset protocol finished too early at cycle {cycles}").into());
    }
    println!("PASS: generated reset-request ROM completed in {cycles} CPU cycles");
    Ok(())
}

fn run_rom(path: &Path) -> Result<u64, String> {
    let rom = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if rom.len() < 16 || &rom[..4] != b"NES\x1a" || rom[6] & 0xf4 != 0 || rom[7] & 0xf0 != 0 {
        return Err(format!(
            "{} is not a mapper-0 iNES ROM without a trainer",
            path.display()
        ));
    }
    let prg_len = usize::from(rom[4]) * 0x4000;
    if !matches!(prg_len, 0x4000 | 0x8000) || rom.len() < 16 + prg_len {
        return Err(format!("{} has an invalid NROM PRG size", path.display()));
    }
    let mut ram = vec![0u8; 0x800];
    let mut prg_ram = vec![0u8; 0x2000];
    let prg = &rom[16..16 + prg_len];
    let mut cpu = Cpu::new();
    let mut open_bus = 0u8;
    let mut ppu_control = 0u8;
    let mut ppu_status = false;
    let mut previous_frame = 0u64;
    let mut reset_requested_at = None;
    let mut reset_sent = false;
    for cycle in 0..(CPU_HZ * 60) {
        let frame = cycle * 2 / 59_561;
        if frame != previous_frame {
            ppu_status = true;
            previous_frame = frame;
        }
        if cpu.status() == CpuStatus::ResetHeld {
            cpu.sample_pins(CpuPins {
                nmi: ppu_control & 0x80 != 0 && ppu_status,
                ..CpuPins::default()
            });
            continue;
        }
        let access = cpu.next_bus_cycle(MasterTick(cycle * 12)).ok_or_else(|| {
            format!(
                "{} stopped at cycle {cycle}: {:?}",
                path.display(),
                cpu.status()
            )
        })?;
        if cpu.status() == CpuStatus::Jammed {
            return Err(format!("{} jammed at cycle {cycle}", path.display()));
        }
        let address = access.address();
        let data = match access {
            CpuBusCycle::Read(_) => {
                let result = match address {
                    0x0000..=0x1fff => ram[usize::from(address) & 0x7ff],
                    0x2000..=0x3fff if address & 7 == 2 => {
                        let value = (open_bus & 0x7f) | if ppu_status { 0x80 } else { 0 };
                        ppu_status = false;
                        value
                    }
                    0x6000..=0x7fff => prg_ram[usize::from(address - 0x6000)],
                    0x8000..=0xffff => prg[usize::from(address - 0x8000) % prg_len],
                    _ => open_bus,
                };
                open_bus = result;
                result
            }
            CpuBusCycle::Write(write) => {
                match address {
                    0x0000..=0x1fff => ram[usize::from(address) & 0x7ff] = write.value,
                    0x2000..=0x3fff if address & 7 == 0 => ppu_control = write.value,
                    0x6000..=0x7fff => prg_ram[usize::from(address - 0x6000)] = write.value,
                    _ => {}
                }
                open_bus = write.value;
                write.value
            }
        };
        if prg_ram[1..4] == [0xde, 0xb0, 0x61] {
            match prg_ram[0] {
                0x00 => return Ok(cycle + 1),
                0x01..=0x7f => {
                    let text = prg_ram[4..].split(|&b| b == 0).next().unwrap_or(&[]);
                    return Err(format!(
                        "{} status ${:02X}: {}",
                        path.display(),
                        prg_ram[0],
                        String::from_utf8_lossy(text)
                    ));
                }
                0x81 if !reset_sent => {
                    reset_requested_at.get_or_insert(cycle);
                }
                _ => {}
            }
        }
        let reset = reset_requested_at.is_some_and(|at| cycle >= at + CPU_HZ / 10) && !reset_sent;
        if reset {
            reset_sent = true;
        }
        cpu.sample_pins(CpuPins {
            reset,
            nmi: ppu_control & 0x80 != 0 && ppu_status,
            ..CpuPins::default()
        });
        cpu.complete_bus_cycle(data);
    }
    Err(format!(
        "{} timed out after 60 emulated seconds",
        path.display()
    ))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or("crate is not under workspace crates")?
        .to_owned();
    let suite = env::args().nth(1);
    if suite.as_deref() == Some("--reset-protocol") {
        return check_reset_protocol(&root);
    }
    let (suite_dir, expected) = match suite.as_deref() {
        None => ("instr_test-v5", 16),
        Some("--misc") => ("instr_misc", 3),
        Some("--nmi-brk") => ("cpu_interrupts_v2", 1),
        Some(other) => return Err(format!("unknown option {other}").into()),
    };
    let singles = root
        .join("_local")
        .join("nsf-tests")
        .join("tr")
        .join(suite_dir)
        .join("rom_singles");
    let mut roms = fs::read_dir(singles)?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()?;
    roms.retain(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("nes")));
    roms.sort();
    if suite.as_deref() == Some("--misc") {
        // The APU-dependent ROM runs in nsf_system's full-machine accuracy suite.
        roms.retain(|path| {
            path.file_name()
                .is_some_and(|name| name != "04-dummy_reads_apu.nes")
        });
    } else if suite.as_deref() == Some("--nmi-brk") {
        roms.retain(|path| {
            path.file_name()
                .is_some_and(|name| name == "2-nmi_and_brk.nes")
        });
    }
    if roms.len() != expected {
        return Err(format!("expected {expected} {suite_dir} ROMs, found {}", roms.len()).into());
    }
    let mut failures = Vec::new();
    for path in roms {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        match run_rom(&path) {
            Ok(cycles) => println!("PASS {name}: {cycles} CPU cycles"),
            Err(error) => {
                eprintln!("FAIL {name}: {error}");
                failures.push(name.into_owned());
            }
        }
    }
    if failures.is_empty() {
        println!("PASS: all {expected} {suite_dir} ROMs");
        Ok(())
    } else {
        Err(format!(
            "{} instruction ROMs failed: {}",
            failures.len(),
            failures.join(", ")
        )
        .into())
    }
}
