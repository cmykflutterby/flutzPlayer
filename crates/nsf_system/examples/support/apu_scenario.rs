//! Turns an `nsf_gen` song into an NROM `.nes` program so the same register writes run on the
//! Mesen 2 core and on our hardware crates from power-on. Included with `#[path]`; not a cargo
//! target.
//!
//! Program: `SEI`, `CLD`, `LDX #$FF`, `TXS`, the song's init writes, then one block per play
//! tick. A block performs the tick's writes and then waits, so every block lasts exactly one
//! region frame of CPU cycles. After the last block the program spins on `JMP *`.
#![allow(dead_code)]

use crate::nsf_gen::{dmc_sample_byte, Layout, Op, Pre, Spec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Ntsc,
    Pal,
}

impl Region {
    pub fn name(self) -> &'static str {
        match self {
            Region::Ntsc => "ntsc",
            Region::Pal => "pal",
        }
    }

    /// CPU cycles per tick block.
    pub fn tick_cycles(self) -> u32 {
        match self {
            Region::Ntsc => 29_781,
            Region::Pal => 33_248,
        }
    }

    /// NES 2.0 header byte 12.
    fn timing_byte(self) -> u8 {
        match self {
            Region::Ntsc => 0,
            Region::Pal => 1,
        }
    }
}

pub struct ScenarioCase {
    pub label: String,
    pub first_tick: usize,
    pub ticks: usize,
}

pub struct Scenario {
    pub family: &'static str,
    pub name: String,
    pub region: Region,
    /// Complete `.nes` file.
    pub rom: Vec<u8>,
    /// Address of the first instruction of each tick block.
    pub tick_heads: Vec<u16>,
    /// Address of the final `JMP *`.
    pub end: u16,
    /// CPU cycles from the first instruction to the first tick block.
    pub init_cycles: u32,
    pub cases: Vec<ScenarioCase>,
    /// Extra DMA cycles after the CPU program's ordinary tick schedule.
    pub extra_cycles: u64,
    /// Expected OAM source page for DMA scenarios.
    pub expected_oam_page: Option<u8>,
    /// Expected number of `$4014` writes for DMA scenarios.
    pub expected_oam_requests: Option<u64>,
}

impl Scenario {
    /// CPU cycles from the first instruction to the end of the last tick block.
    pub fn program_cycles(&self) -> u64 {
        u64::from(self.init_cycles)
            + self.tick_heads.len() as u64 * u64::from(self.region.tick_cycles())
            + self.extra_cycles
    }
}

const PRG_BASE: u16 = 0x8000;
const PRG_LEN: usize = 0x8000;
const RTI_STUB: u16 = PRG_BASE + 7;
const RESET: u16 = PRG_BASE + 8;
const SAMPLES: u16 = 0xC000;
/// Shortest wait the delay call can produce: `T(1, 1)`.
const MIN_DELAY: u32 = 24;

/// CPU cycles of `LDX #a`, `LDY #b`, `JSR delay` and the routine, where `b = 0` means 256.
fn delay_cycles(a: u32, b: u32) -> u32 {
    5 * b + 1284 * a - 1265
}

/// Emits code that takes exactly `cycles` CPU cycles and touches no memory outside the stack.
fn emit_delay(code: &mut Vec<u8>, cycles: u32, base: u16) -> Result<(), String> {
    let (a, b, rest) = (1..=255u32)
        .rev()
        .flat_map(|a| (1..=256u32).rev().map(move |b| (a, b)))
        .filter_map(|(a, b)| {
            let rest = cycles.checked_sub(delay_cycles(a, b))?;
            (rest != 1 && rest <= 12).then_some((a, b, rest))
        })
        .next()
        .ok_or_else(|| format!("no delay sequence for {cycles} cycles"))?;
    code.extend_from_slice(&[0xA2, a as u8, 0xA0, b as u8, 0x20]);
    code.extend_from_slice(&base.to_le_bytes());
    let mut rest = rest;
    if rest % 2 == 1 {
        // `JMP` to the next instruction: 3 cycles.
        let next = base + code.len() as u16 + 3;
        code.push(0x4C);
        code.extend_from_slice(&next.to_le_bytes());
        rest -= 3;
    }
    code.extend(std::iter::repeat_n(0xEA, (rest / 2) as usize));
    Ok(())
}

/// Emits one op and returns its CPU cycles.
fn emit_op(code: &mut Vec<u8>, op: &Op) -> u32 {
    match *op {
        Op::Write { addr, value, pre } => {
            let pre_cycles = match pre {
                Pre::None => 0,
                Pre::Nop => {
                    code.push(0xEA);
                    2
                }
                Pre::Bit => {
                    code.extend_from_slice(&[0x24, 0x02]);
                    3
                }
            };
            code.extend_from_slice(&[0xA9, value, 0x8D]);
            code.extend_from_slice(&addr.to_le_bytes());
            pre_cycles + 6
        }
        Op::Probe { addr } => {
            code.push(0xAD);
            code.extend_from_slice(&addr.to_le_bytes());
            code.extend_from_slice(&[0x8D, 0x11, 0x40]);
            8
        }
    }
}

pub fn build(spec: &Spec, region: Region) -> Result<Scenario, String> {
    build_with_mapper(spec, region, PRG_BASE, 0)
}

pub fn build_vrc6_mapper24(spec: &Spec, region: Region) -> Result<Scenario, String> {
    if spec.chips & 1 == 0 {
        return Err(format!("{}: NSF does not enable VRC6", spec.name));
    }
    build_with_mapper(spec, region, 0xE000, 24)
}

fn build_with_mapper(
    spec: &Spec,
    region: Region,
    program_base: u16,
    mapper_id: u16,
) -> Result<Scenario, String> {
    let dmc_samples = match spec.layout {
        Layout::Flat { dmc_samples } => dmc_samples,
        Layout::Banked { .. } => return Err(format!("{}: banked songs need a mapper", spec.name)),
    };
    // Delay routine: `DEY`, `BNE -3`, `DEX`, `BNE -6`, `RTS`; then the interrupt stub `RTI`.
    let mut code = vec![0x88, 0xD0, 0xFD, 0xCA, 0xD0, 0xFA, 0x60, 0x40];
    code.extend_from_slice(&[0x78, 0xD8, 0xA2, 0xFF, 0x9A]);
    let mut init_cycles = 8;
    for op in &spec.song.init {
        init_cycles += emit_op(&mut code, op);
    }
    let mut tick_heads = Vec::with_capacity(spec.song.ticks.len());
    for (index, tick) in spec.song.ticks.iter().enumerate() {
        tick_heads.push(program_base + code.len() as u16);
        let used: u32 = tick.iter().map(|op| emit_op(&mut code, op)).sum();
        let wait = region
            .tick_cycles()
            .checked_sub(used)
            .filter(|wait| *wait >= MIN_DELAY)
            .ok_or_else(|| format!("{}: tick {index} writes too much", spec.name))?;
        emit_delay(&mut code, wait, program_base)?;
    }
    let end = program_base + code.len() as u16;
    code.push(0x4C);
    code.extend_from_slice(&end.to_le_bytes());

    let limit = if dmc_samples {
        usize::from(SAMPLES - PRG_BASE)
    } else if mapper_id == 24 {
        0x2000 - 6
    } else {
        PRG_LEN - 6
    };
    if code.len() > limit {
        return Err(format!(
            "{}: program is {} bytes, limit {limit}",
            spec.name,
            code.len()
        ));
    }
    let mut prg = vec![0u8; PRG_LEN];
    if dmc_samples {
        for address in SAMPLES..=0xFFFF {
            prg[usize::from(address - PRG_BASE)] = dmc_sample_byte(address);
        }
    }
    let program_offset = usize::from(program_base - PRG_BASE);
    prg[program_offset..program_offset + code.len()].copy_from_slice(&code);
    let rti_stub = program_base + 7;
    let reset = program_base + 8;
    for (offset, vector) in [(0x7FFA, rti_stub), (0x7FFC, reset), (0x7FFE, rti_stub)] {
        prg[offset..offset + 2].copy_from_slice(&vector.to_le_bytes());
    }

    // NES 2.0: 32 KB PRG ROM, 8 KB CHR RAM, region timing in byte 12.
    let mut rom = vec![
        b'N',
        b'E',
        b'S',
        0x1A,
        2,
        0,
        ((mapper_id & 0x0F) << 4) as u8,
        0x08 | (mapper_id as u8 & 0xF0),
        0,
        0,
        0,
        7,
        region.timing_byte(),
        0,
        0,
        0,
    ];
    rom.extend_from_slice(&prg);
    Ok(Scenario {
        family: spec.family,
        name: spec.name.clone(),
        region,
        rom,
        tick_heads,
        end,
        init_cycles,
        cases: spec
            .song
            .cases
            .iter()
            .map(|case| ScenarioCase {
                label: case.label.clone(),
                first_tick: case.first_play_tick,
                ticks: case.play_ticks,
            })
            .collect(),
        extra_cycles: 0,
        expected_oam_page: None,
        expected_oam_requests: None,
    })
}

/// Builds the four `$4014` timing-offset programs used by the DMA comparison family.
pub fn build_oam_family(region: Region) -> Result<Vec<Scenario>, String> {
    [
        ("oam-sta-offset-1", OamProgram::Sta, 0x02),
        ("oam-sta-offset-0", OamProgram::StaBit, 0x02),
        ("oam-stx-offset-3", OamProgram::Stx, 0x03),
        ("oam-inc-offset-2", OamProgram::Inc, 0x41),
    ]
    .into_iter()
    .map(|(name, program, page)| build_oam_scenario(region, name, program, page))
    .collect()
}

#[derive(Clone, Copy)]
enum OamProgram {
    Sta,
    StaBit,
    Stx,
    Inc,
}

fn build_oam_scenario(
    region: Region,
    name: &str,
    program: OamProgram,
    expected_page: u8,
) -> Result<Scenario, String> {
    let mut code = vec![0x88, 0xD0, 0xFD, 0xCA, 0xD0, 0xFA, 0x60, 0x40];
    code.extend_from_slice(&[0x78, 0xD8, 0xA2, 0xFF, 0x9A]);
    let tick_head = PRG_BASE + code.len() as u16;
    let used = match program {
        OamProgram::Sta => {
            code.extend_from_slice(&[0xA9, 0x02, 0x8D, 0x14, 0x40]);
            6
        }
        OamProgram::StaBit => {
            let next = PRG_BASE + code.len() as u16 + 3;
            code.extend_from_slice(&[0x4C, next as u8, (next >> 8) as u8]);
            code.extend_from_slice(&[0xA9, 0x02, 0x8D, 0x14, 0x40]);
            9
        }
        OamProgram::Stx => {
            code.extend_from_slice(&[0xA2, 0x03, 0xEA, 0x8E, 0x14, 0x40]);
            8
        }
        OamProgram::Inc => {
            let next = PRG_BASE + code.len() as u16 + 2 + 3;
            code.extend_from_slice(&[0xA9, 0x01, 0x4C, next as u8, (next >> 8) as u8]);
            code.extend_from_slice(&[0xEE, 0x14, 0x40]);
            11
        }
    };
    emit_delay(
        &mut code,
        region
            .tick_cycles()
            .checked_sub(used)
            .filter(|wait| *wait >= MIN_DELAY)
            .ok_or_else(|| format!("{name}: OAM instructions exceed a tick"))?,
        PRG_BASE,
    )?;
    let end = PRG_BASE + code.len() as u16;
    code.extend_from_slice(&[0x4C, end as u8, (end >> 8) as u8]);
    if code.len() > PRG_LEN - 6 {
        return Err(format!(
            "{name}: program is {} bytes, limit {}",
            code.len(),
            PRG_LEN - 6
        ));
    }

    let mut prg = vec![0u8; PRG_LEN];
    prg[..code.len()].copy_from_slice(&code);
    for (offset, vector) in [(0x7FFA, RTI_STUB), (0x7FFC, RESET), (0x7FFE, RTI_STUB)] {
        prg[offset..offset + 2].copy_from_slice(&vector.to_le_bytes());
    }
    let mut rom = vec![
        b'N',
        b'E',
        b'S',
        0x1A,
        2,
        0,
        0,
        0x08,
        0,
        0,
        0,
        7,
        region.timing_byte(),
        0,
        0,
        0,
    ];
    rom.extend_from_slice(&prg);
    Ok(Scenario {
        family: "oam",
        name: name.into(),
        region,
        rom,
        tick_heads: vec![tick_head],
        end,
        init_cycles: 8,
        cases: vec![ScenarioCase {
            label: format!(
                "$4014 write on CPU-cycle offset {}",
                name.rsplit_once('-').map_or("", |(_, suffix)| suffix)
            ),
            first_tick: 0,
            ticks: 1,
        }],
        extra_cycles: 514,
        expected_oam_page: Some(expected_page),
        expected_oam_requests: Some(if matches!(program, OamProgram::Inc) {
            2
        } else {
            1
        }),
    })
}
