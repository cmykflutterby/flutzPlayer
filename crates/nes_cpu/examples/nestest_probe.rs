//! Compare instruction boundaries with the pinned nestest trace.

use std::{env, fs, path::PathBuf};

use nes_cpu::{Cpu, CpuStatus};
use nes_hardware::{CpuAccessKind, CpuBusCycle, CpuPins, MasterTick};

fn field<'a>(line: &'a str, label: &str) -> Result<&'a str, String> {
    line.split_once(label)
        .and_then(|(_, value)| value.split_whitespace().next())
        .ok_or_else(|| format!("missing {label} in trace: {line}"))
}

fn hex(line: &str, label: &str) -> Result<u8, String> {
    u8::from_str_radix(field(line, label)?, 16).map_err(|e| format!("bad {label}: {e}"))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or("crate is not under workspace crates")?
        .to_owned();
    let tests = root.join("_local").join("nsf-tests");
    let rom = fs::read(tests.join("tr").join("other").join("nestest.nes"))?;
    if rom.len() < 16 + 0x4000
        || &rom[..4] != b"NES\x1a"
        || rom[4] != 1
        || rom[6] & 0xf4 != 0
        || rom[7] & 0xf0 != 0
    {
        return Err("nestest fixture is not the expected mapper-0 16 KiB iNES ROM".into());
    }
    let text = fs::read_to_string(tests.join("qm").join("nestest.log"))?;
    let mut lines = text.lines();
    let mut memory = vec![0u8; 65536];
    memory[0x8000..0xc000].copy_from_slice(&rom[16..16 + 0x4000]);
    memory[0xc000..0x10000].copy_from_slice(&rom[16..16 + 0x4000]);
    memory[0xfffc] = 0x00;
    memory[0xfffd] = 0xc0;
    let mut cpu = Cpu::new();
    let mut cycle = 0u64;
    let mut count = 0usize;
    loop {
        let Some(access) = cpu.next_bus_cycle(MasterTick(cycle * 12)) else {
            return Err(format!(
                "CPU stopped after {count} trace lines, cycle {cycle}: {:?}",
                cpu.status()
            )
            .into());
        };
        if cpu.status() == CpuStatus::Jammed {
            return Err(format!("CPU jammed after {count} trace lines").into());
        }
        if matches!(access, CpuBusCycle::Read(r) if r.kind == CpuAccessKind::OpcodeFetch) {
            let Some(line) = lines.next() else {
                println!("PASS: {count} nestest instruction boundaries and cycle counts");
                return Ok(());
            };
            let pc = u16::from_str_radix(&line[..4], 16)?;
            let expected = (
                pc,
                hex(line, "A:")?,
                hex(line, "X:")?,
                hex(line, "Y:")?,
                hex(line, "P:")?,
                hex(line, "SP:")?,
                field(line, "CYC:")?.parse::<u64>()?,
            );
            let r = cpu.registers();
            let actual = (r.pc, r.a, r.x, r.y, r.p, r.sp, cycle);
            if actual != expected {
                return Err(format!(
                    "nestest line {}: expected {expected:02X?}, actual {actual:02X?}\n{line}",
                    count + 1
                )
                .into());
            }
            count += 1;
        }
        let address = usize::from(access.address());
        let mapped = if address < 0x2000 {
            address & 0x7ff
        } else {
            address
        };
        let data = match access {
            CpuBusCycle::Read(_) => memory[mapped],
            CpuBusCycle::Write(write) => {
                if mapped < 0x8000 {
                    memory[mapped] = write.value;
                }
                write.value
            }
        };
        cpu.sample_pins(CpuPins::default());
        cpu.complete_bus_cycle(data);
        cycle += 1;
        if cycle > 1_000_000 {
            return Err("nestest exceeded 1,000,000 CPU cycles".into());
        }
    }
}
