//! Compare instruction bus cycles against pinned 6502 and NES 6502 SingleStepTests cases.
//! Where Mesen 2 outranks the generated data, the difference is counted as a named exception.

use std::{fs, path::PathBuf};

use nes_cpu::Cpu;
use nes_hardware::{CpuAccessKind, CpuBusCycle, CpuPins, MasterTick};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Clone, Deserialize)]
struct State {
    pc: u16,
    s: u8,
    a: u8,
    x: u8,
    y: u8,
    p: u8,
    ram: Vec<(u16, u8)>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    initial: State,
    #[serde(rename = "final")]
    final_state: State,
    cycles: Vec<(u16, u8, String)>,
}

const FILES: [(&str, &str); 7] = [
    (
        "10",
        "bdb8e4bd7e8ca701b9793143d36b4b05ee8c9f10f55c5cc172b33124b9eec709",
    ),
    (
        "20",
        "89802c388dffbc9f2b978a4a0526d7b358ca91083045c4c802dd70d96bd15f16",
    ),
    (
        "28",
        "f1234782f3766408079047dbdc8dc76f91eacb3b7fc2e496a58188d234982c34",
    ),
    (
        "40",
        "6d94119e50f14fa56dae56f0a00656cc28c69e8368cfb1299d4289bf9fcbc501",
    ),
    (
        "60",
        "c8cfe548d44922d5f242bd86b8fe9fddb2eb10ac647ca07ef30dcd785e3f8f15",
    ),
    (
        "68",
        "20d8fb735f09f2fb3981b479ce2470f95bb37d8634b1d1cabffcaedab5fc3779",
    ),
    (
        "d0",
        "89c32d1502829150ad557e38abfc75c2100d4900b0dc4491b7e3326f1a49ac31",
    ),
];

const NES_FILES: [(&str, &str); 12] = [
    (
        "69",
        "8eb25776eb073dfce637c50d3adc5055d5fee7f687d4cafbcad6ae1eab810def",
    ),
    (
        "e9",
        "c1c437ba5dc753498f6d2522c3cefc7f718ad799036c2c3a36f56a911f015d14",
    ),
    (
        "73",
        "40bae173b589a3a8b2f92dbfb987eb07597a2b322409e60e3d5a0fbbc21e5596",
    ),
    (
        "f3",
        "c6503504e1d602572e653dce6e58bd1c4a017072ae148cf275c64056f7861198",
    ),
    (
        "6b",
        "75cbf1929269dc3a91bbe324058b61d0ce68dba0575252bb23d961d7b91a2012",
    ),
    (
        "93",
        "17b5735e981bcd73163acaa7733b1dd6fced3673ebec4562ddeedaf05167862b",
    ),
    (
        "9b",
        "a9892b940da12aa14c08d3c4c062fb804ca6ae568c4416c3408d00467ed05d14",
    ),
    (
        "9c",
        "7f86ddc3c8cc4dc4a78763a6fc0a73d473192f273c9be934a94f1beafb73afdd",
    ),
    (
        "9e",
        "7399fe1afcd91c5abb584096101fc5ce526198717a8855c6f983f8fdb81dbf23",
    ),
    (
        "9f",
        "1648cce9c71df7d92040dfdeb5e6a27ca2373d7051c45e728d8e350f9b9232e8",
    ),
    (
        "8b",
        "45e8018f5b679b865c1f73502b8dcba29a5904d441aa4822009e20fecc483a32",
    ),
    (
        "ab",
        "506469a77206f564708857d65c56778a4ad1bd00e73bc5f96a297adbfdeaae9d",
    ),
];

fn cycle(cpu: &mut Cpu, memory: &mut [u8], tick: u64) -> Result<(u16, u8, &'static str), String> {
    let access = cpu
        .next_bus_cycle(MasterTick(tick * 12))
        .ok_or_else(|| format!("CPU stopped: {:?}", cpu.status()))?;
    let address = access.address();
    let (value, kind) = match access {
        CpuBusCycle::Read(_) => (memory[usize::from(address)], "read"),
        CpuBusCycle::Write(write) => {
            memory[usize::from(address)] = write.value;
            (write.value, "write")
        }
    };
    cpu.sample_pins(CpuPins::default());
    cpu.complete_bus_cycle(value);
    Ok((address, value, kind))
}

/// Final state under the Mesen 2 model for opcodes whose generated A, X, N and Z results
/// Mesen outranks. Every other field keeps the generated value.
fn mesen_final(model: &str, opcode: &str, case: &Case) -> Result<Option<State>, String> {
    let operand = case.cycles.get(1).ok_or("case has no operand")?.1;
    let mut state = case.final_state.clone();
    let result = match (model, opcode) {
        ("nes6502", "8b") => (case.initial.a | 0xee) & case.initial.x & operand,
        ("nes6502", "ab") => {
            state.x = operand;
            operand
        }
        _ => return Ok(None),
    };
    state.a = result;
    state.p = (case.initial.p & !0x82) | (result & 0x80) | (u8::from(result == 0) << 1);
    Ok(Some(state))
}

fn check(case: &Case, memory: &mut [u8], final_state: &State) -> Result<(), String> {
    let initial = &case.initial;
    memory.fill(0);
    let setup = [
        0xa2,
        initial.s.wrapping_sub(1),
        0x9a,
        0xa0,
        initial.y,
        0xa9,
        initial.a,
        0xa2,
        initial.x,
        0x28,
        0x4c,
        initial.pc as u8,
        (initial.pc >> 8) as u8,
    ];
    memory[0x200..0x200 + setup.len()].copy_from_slice(&setup);
    memory[0xfffc] = 0;
    memory[0xfffd] = 2;
    memory[0x100 | usize::from(initial.s)] = initial.p;
    let mut cpu = Cpu::new();
    let mut tick = 0;
    let mut fetches = 0;
    loop {
        let access = cpu
            .next_bus_cycle(MasterTick(tick * 12))
            .ok_or("CPU stopped during setup")?;
        if matches!(access, CpuBusCycle::Read(r) if r.kind == CpuAccessKind::OpcodeFetch) {
            if fetches == 7 {
                break;
            }
            fetches += 1;
        }
        cycle(&mut cpu, memory, tick)?;
        tick += 1;
        if tick > 40 {
            return Err("setup exceeded cycle budget".into());
        }
    }
    let r = cpu.registers();
    if (r.pc, r.sp, r.a, r.x, r.y, r.p & 0xcf)
        != (
            initial.pc,
            initial.s,
            initial.a,
            initial.x,
            initial.y,
            initial.p & 0xcf,
        )
    {
        return Err(format!("initial register setup failed: {r:?}"));
    }
    memory.fill(0);
    for &(address, value) in &initial.ram {
        memory[usize::from(address)] = value;
    }
    for (index, (address, value, kind)) in case.cycles.iter().enumerate() {
        let actual = cycle(&mut cpu, memory, tick + index as u64)?;
        if actual != (*address, *value, kind.as_str()) {
            return Err(format!(
                "cycle {index}: expected {address:04X} {value:02X} {kind}, got {actual:04X?}"
            ));
        }
    }
    if !matches!(
        cpu.next_bus_cycle(MasterTick((tick + case.cycles.len() as u64) * 12)),
        Some(CpuBusCycle::Read(read)) if read.kind == CpuAccessKind::OpcodeFetch
    ) {
        return Err("instruction did not finish at the expected cycle".into());
    }
    let r = cpu.registers();
    let actual = (r.pc, r.sp, r.a, r.x, r.y, r.p & 0xcf);
    let expected = (
        final_state.pc,
        final_state.s,
        final_state.a,
        final_state.x,
        final_state.y,
        final_state.p & 0xcf,
    );
    if actual != expected {
        return Err(format!(
            "final registers (PC, SP, A, X, Y, P & $CF): expected {expected:02X?}, got {actual:02X?}"
        ));
    }
    for &(address, value) in &final_state.ram {
        if memory[usize::from(address)] != value {
            return Err(format!("final memory ${address:04X} differs"));
        }
    }
    Ok(())
}

fn check_nes_coverage(opcode: &str, cases: &[Case]) -> Result<(), String> {
    if matches!(opcode, "69" | "e9" | "73" | "f3" | "6b") {
        let decimal = cases
            .iter()
            .filter(|case| case.initial.p & 0x08 != 0)
            .count();
        if decimal == 0 || decimal == cases.len() {
            return Err(format!("${opcode}: missing decimal-flag coverage"));
        }
        println!(
            "PASS ${opcode}: {decimal} decimal-set and {} decimal-clear cases",
            cases.len() - decimal
        );
    } else if matches!(opcode, "93" | "9b" | "9c" | "9e" | "9f") {
        let low_cycle = if opcode == "93" { 2 } else { 1 };
        let mut crossing = 0;
        let mut corrupted = 0;
        for case in cases {
            let low = case
                .cycles
                .get(low_cycle)
                .ok_or("missing address low byte")?
                .1;
            let high = case
                .cycles
                .get(low_cycle + 1)
                .ok_or("missing address high byte")?
                .1;
            let index = if opcode == "9c" {
                case.initial.x
            } else {
                case.initial.y
            };
            if u16::from(low) + u16::from(index) > 0xff {
                crossing += 1;
                let effective = u16::from_le_bytes([low, high]).wrapping_add(u16::from(index));
                let write = case.cycles.last().ok_or("missing final write")?;
                if write.2 != "write" {
                    return Err(format!("${opcode}: final cycle is not a write"));
                }
                if write.0 != effective {
                    corrupted += 1;
                }
            }
        }
        if crossing == 0 || crossing == cases.len() || corrupted == 0 {
            return Err(format!("${opcode}: missing indexed-store edge cases"));
        }
        println!(
            "PASS ${opcode}: {crossing} page crossings, {corrupted} corrupted write addresses"
        );
    } else if opcode == "8b" {
        let constant = cases
            .iter()
            .filter(|case| {
                let masked = case.initial.x & case.cycles[1].1;
                (case.initial.a | 0xee) & masked != case.initial.a & masked
            })
            .count();
        if constant == 0 || constant == cases.len() {
            return Err("ANE cases do not isolate the $EE constant".into());
        }
        println!("PASS $8b: {constant} cases where the $EE constant changes the result");
    } else if opcode == "ab" {
        let varied_a = cases.iter().filter(|case| case.initial.a != 0xff).count();
        if varied_a == 0 || varied_a == cases.len() {
            return Err("LXA cases lack variation in the initial accumulator".into());
        }
        println!("PASS $ab: {varied_a} cases with initial A != $FF");
    } else {
        return Err(format!("${opcode}: no NES-specific coverage check"));
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(option) = std::env::args().nth(1) {
        return Err(format!("unexpected argument {option}").into());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .ok_or("crate is not under workspace crates")?
        .join("_local")
        .join("nsf-tests")
        .join("processor-tests");
    let mut memory = vec![0; 65536];
    let files = FILES
        .into_iter()
        .map(|(opcode, hash)| ("6502", opcode, hash))
        .chain(
            NES_FILES
                .into_iter()
                .map(|(opcode, hash)| ("nes6502", opcode, hash)),
        );
    let mut total = 0;
    for (model, opcode, expected_hash) in files {
        let path = root.join(format!("{model}-{opcode}.json"));
        let bytes = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let hash = format!("{:x}", Sha256::digest(&bytes));
        if hash != expected_hash {
            return Err(format!("{} SHA-256 mismatch: {hash}", path.display()).into());
        }
        let cases: Vec<Case> = serde_json::from_slice(&bytes)?;
        if cases.len() != 10_000 {
            return Err(format!(
                "{} contains {} cases, expected 10000",
                path.display(),
                cases.len()
            )
            .into());
        }
        let mut model_exceptions = None;
        for case in &cases {
            let reference = mesen_final(model, opcode, case)?;
            if let Some(reference) = &reference {
                let generated = &case.final_state;
                *model_exceptions.get_or_insert(0usize) += usize::from(
                    (reference.a, reference.x, reference.p & 0x82)
                        != (generated.a, generated.x, generated.p & 0x82),
                );
            }
            let expected = reference.as_ref().unwrap_or(&case.final_state);
            check(case, &mut memory, expected)
                .map_err(|error| format!("{}: {error}", case.name))?;
        }
        match model_exceptions {
            Some(0) => println!(
                "PASS {model} ${opcode}: generated A, X, N and Z match the Mesen 2 model in every case"
            ),
            Some(count) => println!(
                "EXCEPTION {model} ${opcode}: {count} cases where the generated A, X, N or Z differs from the Mesen 2 model; all other fields strict"
            ),
            None => {}
        }
        if model == "nes6502" {
            check_nes_coverage(opcode, &cases)?;
        }

        if opcode == "10" || opcode == "d0" {
            let forward = cases
                .iter()
                .filter(|case| case.cycles.len() == 4 && case.cycles[1].1 < 0x80)
                .count();
            let backward = cases
                .iter()
                .filter(|case| case.cycles.len() == 4 && case.cycles[1].1 >= 0x80)
                .count();
            if forward == 0 || backward == 0 {
                return Err("branch cases lack forward or backward page crossings".into());
            }
            println!("PASS ${opcode}: {forward} forward and {backward} backward page crossings");
        }
        println!(
            "PASS {model} ${opcode}: {} independent register and bus cases",
            cases.len()
        );
        total += cases.len();
    }
    println!("PASS: {total} cases");
    Ok(())
}
