//! Check that every byte value has an explicit CPU decode outcome through the public API.

use nes_cpu::{Cpu, CpuStatus};
use nes_hardware::{CpuAccessKind, CpuBusCycle, CpuPins, MasterTick};

const JAM_OPCODES: [u8; 12] = [
    0x02, 0x12, 0x22, 0x32, 0x42, 0x52, 0x62, 0x72, 0x92, 0xb2, 0xd2, 0xf2,
];

fn cycle(cpu: &mut Cpu, memory: &mut [u8], tick: u64) -> Result<(), String> {
    let access = cpu
        .next_bus_cycle(MasterTick(tick * 12))
        .ok_or_else(|| format!("no bus cycle at CPU cycle {tick}: {:?}", cpu.status()))?;
    let address = usize::from(access.address());
    let data = match access {
        CpuBusCycle::Read(_) => memory[address],
        CpuBusCycle::Write(write) => {
            memory[address] = write.value;
            write.value
        }
    };
    cpu.sample_pins(CpuPins::default());
    cpu.complete_bus_cycle(data);
    Ok(())
}

fn outcome(opcode: u8) -> Result<CpuStatus, String> {
    let mut memory = vec![0; 65536];
    memory[0xfffc] = 0x00;
    memory[0xfffd] = 0x80;
    memory[0x8000] = opcode;
    let mut cpu = Cpu::new();
    for tick in 0..7 {
        cycle(&mut cpu, &mut memory, tick)?;
    }
    for tick in 7..23 {
        if cpu.status() != CpuStatus::Running {
            return Ok(cpu.status());
        }
        if tick > 7
            && matches!(
                cpu.next_bus_cycle(MasterTick(tick * 12)),
                Some(CpuBusCycle::Read(read)) if read.kind == CpuAccessKind::OpcodeFetch
            )
        {
            return Ok(CpuStatus::Running);
        }
        cycle(&mut cpu, &mut memory, tick)?;
    }
    Err(format!(
        "opcode ${opcode:02X} did not complete within 16 cycles"
    ))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (mut running, mut jammed, mut unsupported) = (0usize, 0usize, 0usize);
    for opcode in u8::MIN..=u8::MAX {
        let actual = outcome(opcode)?;
        let expected = if JAM_OPCODES.contains(&opcode) {
            CpuStatus::Jammed
        } else {
            CpuStatus::Running
        };
        if actual != expected {
            return Err(
                format!("opcode ${opcode:02X}: expected {expected:?}, got {actual:?}").into(),
            );
        }
        match actual {
            CpuStatus::Running => running += 1,
            CpuStatus::Jammed => jammed += 1,
            CpuStatus::UnsupportedOpcode { .. } => unsupported += 1,
            CpuStatus::ResetHeld => unreachable!("reset was released"),
        }
    }
    if (running, jammed, unsupported) != (244, 12, 0) {
        return Err(format!(
            "expected 244 executable, 12 JAM and 0 unsupported; got {running}, {jammed}, {unsupported}"
        )
        .into());
    }
    println!(
        "PASS: all 256 opcode bytes classified; {running} execute, {jammed} JAM, {unsupported} unsupported"
    );
    Ok(())
}
