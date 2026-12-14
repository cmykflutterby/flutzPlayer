//! Deterministic NSF fixture generator shared by the `nsf_system` probes.
//!
//! Each generated file is a tiny 6502 driver plus a register-write table. The driver replays
//! one row group per play tick: group 0 runs inside `INIT`, group `n + 1` inside `PLAY(n)`.
//! Every file carries its expected NSFPlay `LOG_CPU=1` write log and the expected pitch, level
//! and timing values per case. The generator is an independent oracle: it uses no flutzPlayer
//! crate.

#![allow(dead_code)]

use std::collections::BTreeMap;

pub const NTSC_CPU_HZ: f64 = 236_250_000.0 / 11.0 / 12.0;
pub const PAL_CPU_HZ: f64 = 26_601_712.5 / 16.0;
pub const NTSC_DEFAULT_RATE_US: u16 = 16_639;
pub const PAL_DEFAULT_RATE_US: u16 = 19_997;

const LENGTH_TABLE: [u8; 32] = [
    10, 254, 20, 2, 40, 4, 80, 6, 160, 8, 60, 10, 14, 12, 26, 14, 12, 16, 24, 18, 48, 20, 96, 22,
    192, 24, 72, 26, 16, 28, 32, 30,
];
const NOISE_NTSC: [u16; 16] = [
    4, 8, 16, 32, 64, 96, 128, 160, 202, 254, 380, 508, 762, 1016, 2034, 4068,
];
const NOISE_PAL: [u16; 16] = [
    4, 8, 14, 30, 60, 88, 118, 148, 188, 236, 354, 472, 708, 944, 1890, 3778,
];
const DMC_NTSC: [u16; 16] = [
    428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54,
];
const DMC_PAL: [u16; 16] = [
    398, 354, 316, 298, 276, 236, 210, 198, 176, 148, 132, 118, 98, 78, 66, 50,
];

/// Upper bound on driver CPU cycles per table record (the longest record path in the driver
/// listing is about 100 cycles); keeps every group well inside a play tick.
pub const MAX_CYCLES_PER_RECORD: u32 = 110;

/// Writes NSFPlay logs at `LOG_CPU=1` for a file without expansion chips.
pub fn nsfplay_logs_write(addr: u16) -> bool {
    (0x4000..=0x4013).contains(&addr)
        || addr == 0x4015
        || addr == 0x4017
        || (0x9000..=0x9003).contains(&addr)
        || (0xA000..=0xA002).contains(&addr)
        || (0xB000..=0xB002).contains(&addr)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Ntsc,
    Pal,
    DualNtsc,
    DualPal,
}

impl Region {
    pub fn header_byte(self) -> u8 {
        match self {
            Region::Ntsc => 0,
            Region::Pal => 1,
            Region::DualNtsc => 2,
            Region::DualPal => 3,
        }
    }

    pub fn plays_pal(self) -> bool {
        matches!(self, Region::Pal | Region::DualPal)
    }

    pub fn name(self) -> &'static str {
        match self {
            Region::Ntsc => "ntsc",
            Region::Pal => "pal",
            Region::DualNtsc => "dual-ntsc",
            Region::DualPal => "dual-pal",
        }
    }

    pub fn cpu_hz(self) -> f64 {
        if self.plays_pal() {
            PAL_CPU_HZ
        } else {
            NTSC_CPU_HZ
        }
    }
}

/// Instruction placed before a store so the same write can land on either CPU cycle parity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pre {
    None,
    /// `NOP`, 2 cycles.
    Nop,
    /// `BIT $02`, 3 cycles.
    Bit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Store `value` to `addr`.
    Write { addr: u16, value: u8, pre: Pre },
    /// Load the byte at `addr` and store it to `$4011`, making ROM mapping visible in the log.
    Probe { addr: u16 },
}

pub fn w(addr: u16, value: u8) -> Op {
    Op::Write {
        addr,
        value,
        pre: Pre::None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stub {
    Write { addr: u16, pre: Pre },
    Probe { addr: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Pulse1,
    Pulse2,
    Triangle,
    Noise,
    Dmc,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Channel::Pulse1 => "pulse1",
            Channel::Pulse2 => "pulse2",
            Channel::Triangle => "triangle",
            Channel::Noise => "noise",
            Channel::Dmc => "dmc",
        }
    }
}

pub struct Case {
    pub label: String,
    pub focus: Vec<Channel>,
    pub first_play_tick: usize,
    pub play_ticks: usize,
    /// APU register shadow after the case's last write tick.
    regs: [u8; 0x18],
}

#[derive(Clone, Debug)]
pub enum Layout {
    /// Unbanked, load `$8000`. With `dmc_samples` the image fills `$8000-$FFFF` and holds
    /// sample data from `$C000`.
    Flat { dmc_samples: bool },
    /// Banked: `banks` 4 KB banks. Bytes `$000-$7FF` of each bank hold a per-bank pattern;
    /// bytes `$800-$FFF` hold an identical copy of the driver and table, which runs from
    /// `$F800` so every slot can be switched.
    Banked {
        load: u16,
        banks: u8,
        init_banks: [u8; 8],
    },
}

pub struct Song {
    pub init: Vec<Op>,
    pub ticks: Vec<Vec<Op>>,
    pub cases: Vec<Case>,
    regs: [u8; 0x18],
}

impl Song {
    pub fn new(init: Vec<Op>) -> Self {
        let mut song = Song {
            init: Vec::new(),
            ticks: Vec::new(),
            cases: Vec::new(),
            regs: [0; 0x18],
        };
        for op in &init {
            song.shadow(op);
        }
        song.init = init;
        song
    }

    fn shadow(&mut self, op: &Op) {
        if let Op::Write { addr, value, .. } = *op {
            if (0x4000..0x4018).contains(&addr) {
                self.regs[usize::from(addr - 0x4000)] = value;
            }
        }
    }

    /// Adds a case. Each `(writes, hold)` step writes in one play tick and lasts `hold` play
    /// ticks in total (`hold >= 1`).
    pub fn case(
        &mut self,
        label: impl Into<String>,
        focus: &[Channel],
        steps: Vec<(Vec<Op>, usize)>,
    ) {
        let first = self.ticks.len();
        for (writes, hold) in steps {
            assert!(hold >= 1, "hold must be at least one play tick");
            for op in &writes {
                self.shadow(op);
            }
            self.ticks.push(writes);
            for _ in 1..hold {
                self.ticks.push(Vec::new());
            }
        }
        self.cases.push(Case {
            label: label.into(),
            focus: focus.to_vec(),
            first_play_tick: first,
            play_ticks: self.ticks.len() - first,
            regs: self.regs,
        });
    }
}

pub struct Spec {
    pub family: &'static str,
    pub name: String,
    pub title: String,
    pub region: Region,
    pub rate_ntsc_us: u16,
    pub rate_pal_us: u16,
    /// NSF byte `$7A` expansion-chip flags before the two region bits are applied.
    pub chips: u8,
    pub layout: Layout,
    pub song: Song,
}

pub struct Generated {
    pub family: &'static str,
    pub name: String,
    pub bytes: Vec<u8>,
    pub expect: serde_json::Value,
    /// Expected `LOG_CPU=1` writes: index 0 is `INIT`, index `n + 1` is `PLAY(n)`.
    pub expected_groups: Vec<Vec<(u16, u8)>>,
    pub played_as_pal: bool,
    pub play_period_us: u32,
    pub play_ticks: usize,
    pub min_render_ms: u32,
    pub max_records_per_group: usize,
}

// ---------------------------------------------------------------------------------------------
// Assembler

enum Fix {
    Abs(&'static str, u16),
    Lo(&'static str),
    Hi(&'static str),
    Rel(&'static str),
}

struct Asm {
    base: u16,
    bytes: Vec<u8>,
    labels: BTreeMap<&'static str, u16>,
    fixups: Vec<(usize, Fix)>,
}

impl Asm {
    fn new(base: u16) -> Self {
        Asm {
            base,
            bytes: Vec::new(),
            labels: BTreeMap::new(),
            fixups: Vec::new(),
        }
    }
    fn pc(&self) -> u16 {
        self.base + self.bytes.len() as u16
    }
    fn label(&mut self, name: &'static str) {
        let pc = self.pc();
        assert!(
            self.labels.insert(name, pc).is_none(),
            "duplicate label {name}"
        );
    }
    fn b(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }
    fn abs(&mut self, opcode: u8, label: &'static str, add: u16) {
        self.bytes.push(opcode);
        self.fixups.push((self.bytes.len(), Fix::Abs(label, add)));
        self.bytes.extend_from_slice(&[0, 0]);
    }
    fn imm_lo(&mut self, opcode: u8, label: &'static str) {
        self.bytes.push(opcode);
        self.fixups.push((self.bytes.len(), Fix::Lo(label)));
        self.bytes.push(0);
    }
    fn imm_hi(&mut self, opcode: u8, label: &'static str) {
        self.bytes.push(opcode);
        self.fixups.push((self.bytes.len(), Fix::Hi(label)));
        self.bytes.push(0);
    }
    fn branch(&mut self, opcode: u8, label: &'static str) {
        self.bytes.push(opcode);
        self.fixups.push((self.bytes.len(), Fix::Rel(label)));
        self.bytes.push(0);
    }
    fn word(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }
    fn finish(mut self) -> (Vec<u8>, BTreeMap<&'static str, u16>) {
        let labels = self.labels.clone();
        let get = |l: &str| {
            *labels
                .get(l)
                .unwrap_or_else(|| panic!("undefined label {l}"))
        };
        for (pos, fix) in std::mem::take(&mut self.fixups) {
            match fix {
                Fix::Abs(l, add) => {
                    let v = get(l) + add;
                    self.bytes[pos..pos + 2].copy_from_slice(&v.to_le_bytes());
                }
                Fix::Lo(l) => self.bytes[pos] = get(l) as u8,
                Fix::Hi(l) => self.bytes[pos] = (get(l) >> 8) as u8,
                Fix::Rel(l) => {
                    let from = i32::from(self.base) + pos as i32 + 1;
                    let delta = i32::from(get(l)) - from;
                    assert!((-128..=127).contains(&delta), "branch to {l} out of range");
                    self.bytes[pos] = delta as i8 as u8;
                }
            }
        }
        (self.bytes, labels)
    }
}

pub const END_OF_TICK: u8 = 0xFF;
pub const END_OF_SONG: u8 = 0xFE;
pub const ZP_PTR: u8 = 0x00;
pub const ZP_VECTOR: u8 = 0x02;

struct Driver {
    bytes: Vec<u8>,
    init: u16,
    play: u16,
    irq: u16,
}

fn stub_index(op: &Op, stubs: &mut Vec<Stub>) -> u8 {
    let stub = match *op {
        Op::Write { addr, pre, .. } => Stub::Write { addr, pre },
        Op::Probe { addr } => Stub::Probe { addr },
    };
    let i = stubs.iter().position(|s| *s == stub).unwrap_or_else(|| {
        stubs.push(stub);
        stubs.len() - 1
    });
    assert!(i < 0x7E, "too many distinct stubs");
    i as u8
}

/// Assembles driver, stubs, stub table and record table at `base`.
///
/// Records are `[stub index, value]`. Each stub is `STA abs` (optionally preceded by `NOP` or
/// `BIT zp`) or `LDA abs; STA $4011`, followed by `JMP next`. Absolute stores avoid the dummy
/// reads of indexed addressing modes.
fn assemble(base: u16, song: &Song) -> Driver {
    let mut stubs: Vec<Stub> = Vec::new();
    let mut table = Vec::new();
    for group in std::iter::once(&song.init).chain(song.ticks.iter()) {
        for op in group {
            let index = stub_index(op, &mut stubs);
            let value = match *op {
                Op::Write { value, .. } => value,
                Op::Probe { .. } => 0,
            };
            table.extend_from_slice(&[index, value]);
        }
        table.push(END_OF_TICK);
    }
    table.push(END_OF_SONG);

    let mut a = Asm::new(base);
    a.label("init");
    a.b(&[0x78, 0xD8]); // SEI, CLD
    a.imm_lo(0xA9, "table");
    a.b(&[0x85, ZP_PTR]);
    a.imm_hi(0xA9, "table");
    a.b(&[0x85, ZP_PTR + 1]);
    a.abs(0x4C, "next", 0);
    a.label("play");
    a.b(&[0x78, 0xD8]);
    a.label("next");
    a.abs(0x20, "get", 0);
    a.b(&[0xC9, END_OF_TICK]);
    a.branch(0xF0, "done");
    a.b(&[0xC9, END_OF_SONG]);
    a.branch(0xF0, "end");
    a.b(&[0x0A, 0xAA]); // ASL A, TAX
    a.abs(0xBD, "stubtab", 0);
    a.b(&[0x85, ZP_VECTOR]);
    a.abs(0xBD, "stubtab", 1);
    a.b(&[0x85, ZP_VECTOR + 1]);
    a.abs(0x20, "get", 0);
    a.b(&[0x6C, ZP_VECTOR, 0x00]); // JMP ($0002)
    a.label("done");
    a.b(&[0x60]);
    a.label("end"); // un-read the end marker so later PLAY calls stop here again
    a.b(&[0xA5, ZP_PTR]);
    a.branch(0xD0, "end_lo");
    a.b(&[0xC6, ZP_PTR + 1]);
    a.label("end_lo");
    a.b(&[0xC6, ZP_PTR, 0x60]);
    a.label("get");
    a.b(&[0xA0, 0x00, 0xB1, ZP_PTR, 0xE6, ZP_PTR]);
    a.branch(0xD0, "get_done");
    a.b(&[0xE6, ZP_PTR + 1]);
    a.label("get_done");
    a.b(&[0x60]);
    a.label("irq");
    a.b(&[0x40]);

    let mut stub_addrs = Vec::new();
    for stub in &stubs {
        stub_addrs.push(a.pc());
        match *stub {
            Stub::Write { addr, pre } => {
                match pre {
                    Pre::None => {}
                    Pre::Nop => a.b(&[0xEA]),
                    Pre::Bit => a.b(&[0x24, ZP_VECTOR]),
                }
                a.b(&[0x8D]);
                a.word(addr);
            }
            Stub::Probe { addr } => {
                a.b(&[0xAD]);
                a.word(addr);
                a.b(&[0x8D, 0x11, 0x40]);
            }
        }
        a.abs(0x4C, "next", 0);
    }
    a.label("stubtab");
    for addr in stub_addrs {
        a.word(addr);
    }
    a.label("table");
    a.b(&table);
    let (bytes, labels) = a.finish();
    Driver {
        bytes,
        init: labels["init"],
        play: labels["play"],
        irq: labels["irq"],
    }
}

fn bank_pattern(bank: u8, offset: u16) -> u8 {
    (u16::from(bank)
        .wrapping_mul(29)
        .wrapping_add(offset.wrapping_mul(7))
        .wrapping_add(0x11)
        & 0xFF) as u8
}

pub fn dmc_sample_byte(addr: u16) -> u8 {
    let i = u32::from(addr - 0xC000);
    ((i * 37 + 11) ^ (i >> 3)) as u8
}

/// The CPU-visible `$8000-$FFFF` contents and bank state, used to compute expected probe reads.
enum Rom {
    Flat {
        data: Vec<u8>,
    },
    Banked {
        banks: Vec<[u8; 0x1000]>,
        slots: [u8; 8],
    },
}

impl Rom {
    fn read(&self, addr: u16) -> Option<u8> {
        let offset = usize::from(addr.checked_sub(0x8000)?);
        match self {
            Rom::Flat { data } => data.get(offset).copied(),
            Rom::Banked { banks, slots } => {
                let slot = offset >> 12;
                banks
                    .get(usize::from(slots[slot]))?
                    .get(offset & 0x0FFF)
                    .copied()
            }
        }
    }
}

fn hex(v: u32, width: usize) -> String {
    format!("${v:0width$X}")
}

pub fn generate(spec: Spec) -> Result<Generated, String> {
    let (driver_base, load) = match spec.layout {
        Layout::Flat { .. } => (0x8000u16, 0x8000u16),
        Layout::Banked { load, .. } => (0xF800u16, load),
    };
    let driver = assemble(driver_base, &spec.song);

    let mut bankswitch = [0u8; 8];
    let (data, mut rom) = match &spec.layout {
        Layout::Flat { dmc_samples } => {
            let mut image = driver.bytes.clone();
            if *dmc_samples {
                if image.len() > 0x4000 {
                    return Err(format!(
                        "{}: driver and table overlap DMC samples at $C000",
                        spec.name
                    ));
                }
                image.resize(0x8000, 0);
                for addr in 0xC000u16..=0xFFF9 {
                    image[usize::from(addr - 0x8000)] = dmc_sample_byte(addr);
                }
                for v in 0..3 {
                    let at = 0x7FFA + v * 2;
                    image[at..at + 2].copy_from_slice(&driver.irq.to_le_bytes());
                }
            } else if image.len() > 0x8000 {
                return Err(format!("{}: image exceeds 32 KB", spec.name));
            }
            (image.clone(), Rom::Flat { data: image })
        }
        Layout::Banked {
            load,
            banks,
            init_banks,
        } => {
            if driver.bytes.len() > 0x800 {
                return Err(format!(
                    "{}: driver and table exceed 2 KB ({} bytes)",
                    spec.name,
                    driver.bytes.len()
                ));
            }
            if init_banks.iter().all(|&b| b == 0) || init_banks.iter().any(|&b| b >= *banks) {
                return Err(format!("{}: invalid initial bank table", spec.name));
            }
            bankswitch = *init_banks;
            let pad = usize::from(load & 0x0FFF);
            let mut logical = Vec::new();
            for bank in 0..*banks {
                let mut b = [0u8; 0x1000];
                for off in 0..0x800u16 {
                    b[usize::from(off)] = bank_pattern(bank, off);
                }
                b[0x800..0x800 + driver.bytes.len()].copy_from_slice(&driver.bytes);
                if bank == 0 {
                    b[..pad].fill(0);
                }
                logical.push(b);
            }
            let mut file_data: Vec<u8> = logical.iter().flat_map(|b| b.iter().copied()).collect();
            file_data.drain(..pad);
            (
                file_data,
                Rom::Banked {
                    banks: logical,
                    slots: *init_banks,
                },
            )
        }
    };

    // Expected NSFPlay log groups.
    let mut groups = Vec::new();
    let mut max_records = 0usize;
    for group in std::iter::once(&spec.song.init).chain(spec.song.ticks.iter()) {
        max_records = max_records.max(group.len());
        let mut out = Vec::new();
        for op in group {
            match *op {
                Op::Write { addr, value, .. } => {
                    if let (Rom::Banked { slots, .. }, 0x5FF8..=0x5FFF) = (&mut rom, addr) {
                        slots[usize::from(addr - 0x5FF8)] = value;
                    }
                    if nsfplay_logs_write(addr) {
                        out.push((addr, value));
                    }
                }
                Op::Probe { addr } => {
                    let value = match addr {
                        // The frame fixture enables pulse 1 and keeps its length counter active.
                        0x4015 => 0x01,
                        _ => rom.read(addr).ok_or_else(|| {
                            format!(
                                "{}: probe at ${addr:04X} is not a modeled ROM read",
                                spec.name
                            )
                        })?,
                    };
                    out.push((0x4011, value));
                }
            }
        }
        groups.push(out);
    }

    let pal = spec.region.plays_pal();
    let rate_header = if pal {
        spec.rate_pal_us
    } else {
        spec.rate_ntsc_us
    };
    let play_period_us = u32::from(match (rate_header, pal) {
        (0, false) => NTSC_DEFAULT_RATE_US,
        (0, true) => PAL_DEFAULT_RATE_US,
        (r, _) => r,
    });
    let cpu_hz = spec.region.cpu_hz();
    let cycles_per_tick = f64::from(play_period_us) * cpu_hz / 1_000_000.0;
    let budget = u64::from(MAX_CYCLES_PER_RECORD) * max_records as u64 + 200;
    if budget as f64 > cycles_per_tick * 0.5 {
        return Err(format!(
            "{}: a group of {max_records} records may exceed half a play tick",
            spec.name
        ));
    }

    let mut header = vec![0u8; 0x80];
    header[..5].copy_from_slice(b"NESM\x1A");
    header[5] = 1;
    header[6] = 1;
    header[7] = 1;
    header[0x08..0x0A].copy_from_slice(&load.to_le_bytes());
    header[0x0A..0x0C].copy_from_slice(&driver.init.to_le_bytes());
    header[0x0C..0x0E].copy_from_slice(&driver.play.to_le_bytes());
    let put = |h: &mut Vec<u8>, at: usize, s: &str| {
        let b = s.as_bytes();
        let n = b.len().min(31);
        h[at..at + n].copy_from_slice(&b[..n]);
    };
    put(&mut header, 0x0E, &spec.title);
    put(&mut header, 0x2E, "flutzPlayer nsf_gen");
    put(&mut header, 0x4E, "generated test fixture");
    header[0x6E..0x70].copy_from_slice(&spec.rate_ntsc_us.to_le_bytes());
    header[0x70..0x78].copy_from_slice(&bankswitch);
    header[0x78..0x7A].copy_from_slice(&spec.rate_pal_us.to_le_bytes());
    header[0x7A] = spec.region.header_byte();
    header[0x7B] = spec.chips;
    let mut bytes = header;
    bytes.extend_from_slice(&data);

    let play_ticks = spec.song.ticks.len();
    let min_render_ms = ((play_ticks as u64 + 4) * u64::from(play_period_us)).div_ceil(1000) as u32;

    let cases: Vec<serde_json::Value> = spec
        .song
        .cases
        .iter()
        .map(|c| {
            let mut expect = serde_json::Map::new();
            for ch in &c.focus {
                expect.insert(ch.name().into(), channel_expect(*ch, &c.regs, spec.region));
            }
            serde_json::json!({
                "label": c.label,
                "first_play_tick": c.first_play_tick,
                "play_ticks": c.play_ticks,
                "expect": expect,
            })
        })
        .collect();
    let groups_json = |g: &Vec<(u16, u8)>| -> serde_json::Value {
        g.iter().map(|(a, v)| serde_json::json!([a, v])).collect()
    };
    let expect = serde_json::json!({
        "generator": "nsf_gen 1",
        "family": spec.family,
        "name": spec.name,
        "file": format!("{}.nsf", spec.name),
        "header": {
            "version": 1,
            "songs": 1,
            "start_song": 1,
            "load": hex(u32::from(load), 4),
            "init": hex(u32::from(driver.init), 4),
            "play": hex(u32::from(driver.play), 4),
            "rate_ntsc_us": spec.rate_ntsc_us,
            "rate_pal_us": spec.rate_pal_us,
            "region_byte": spec.region.header_byte(),
            "bankswitch": if bankswitch.iter().any(|&b| b != 0) { serde_json::json!(bankswitch) } else { serde_json::Value::Null },
            "chips": spec.chips,
            "data_bytes": data.len(),
        },
        "timing": {
            "region": spec.region.name(),
            "played_as": if pal { "pal" } else { "ntsc" },
            "cpu_hz": cpu_hz,
            "play_period_us": play_period_us,
            "cpu_cycles_per_play_tick": cycles_per_tick,
        },
        "log": {
            "filter": "NSFPlay LOG_CPU=1 writes: APU $4000-$4013/$4015/$4017 and VRC6 $9000-$9003/$A000-$A002/$B000-$B002; [address, value]",
            "init_writes": groups_json(&groups[0]),
            "play_tick_writes": groups[1..].iter().map(groups_json).collect::<Vec<_>>(),
            "after_last_play_tick": "no writes",
        },
        "play_ticks": play_ticks,
        "min_render_ms": min_render_ms,
        "cases": cases,
    });

    Ok(Generated {
        family: spec.family,
        name: spec.name,
        bytes,
        expect,
        expected_groups: groups,
        played_as_pal: pal,
        play_period_us,
        play_ticks,
        min_render_ms,
        max_records_per_group: max_records,
    })
}

fn channel_expect(ch: Channel, regs: &[u8; 0x18], region: Region) -> serde_json::Value {
    let cpu = region.cpu_hz();
    let pal = region.plays_pal();
    let enabled_bit = |bit: u8| regs[0x15] & (1 << bit) != 0;
    match ch {
        Channel::Pulse1 | Channel::Pulse2 => {
            let (base, bit) = if ch == Channel::Pulse1 {
                (0, 0)
            } else {
                (4, 1)
            };
            let r0 = regs[base];
            let r1 = regs[base + 1];
            let timer = u16::from(regs[base + 2]) | (u16::from(regs[base + 3] & 7) << 8);
            let negate = r1 & 0x08 != 0;
            let shift = r1 & 7;
            let muted_by_sweep = timer < 8 || (!negate && timer + (timer >> shift) > 0x7FF);
            serde_json::json!({
                "enabled": enabled_bit(bit),
                "duty": r0 >> 6,
                "length_halt_envelope_loop": r0 & 0x20 != 0,
                "constant_volume": r0 & 0x10 != 0,
                "volume_or_envelope_period": r0 & 0x0F,
                "sweep": { "enabled": r1 & 0x80 != 0, "period": (r1 >> 4) & 7, "negate": negate, "shift": shift },
                "timer_period": timer,
                "frequency_hz": cpu / (16.0 * (f64::from(timer) + 1.0)),
                "muted_by_sweep": muted_by_sweep,
                "length_counter_load": LENGTH_TABLE[usize::from(regs[base + 3] >> 3)],
            })
        }
        Channel::Triangle => {
            let timer = u16::from(regs[0x0A]) | (u16::from(regs[0x0B] & 7) << 8);
            serde_json::json!({
                "enabled": enabled_bit(2),
                "control": regs[0x08] & 0x80 != 0,
                "linear_reload": regs[0x08] & 0x7F,
                "timer_period": timer,
                "frequency_hz": cpu / (32.0 * (f64::from(timer) + 1.0)),
                "length_counter_load": LENGTH_TABLE[usize::from(regs[0x0B] >> 3)],
            })
        }
        Channel::Noise => {
            let index = usize::from(regs[0x0E] & 0x0F);
            let period = if pal {
                NOISE_PAL[index]
            } else {
                NOISE_NTSC[index]
            };
            serde_json::json!({
                "enabled": enabled_bit(3),
                "length_halt_envelope_loop": regs[0x0C] & 0x20 != 0,
                "constant_volume": regs[0x0C] & 0x10 != 0,
                "volume_or_envelope_period": regs[0x0C] & 0x0F,
                "short_mode": regs[0x0E] & 0x80 != 0,
                "period_index": index,
                "period_cpu_cycles": period,
                "length_counter_load": LENGTH_TABLE[usize::from(regs[0x0F] >> 3)],
            })
        }
        Channel::Dmc => {
            let index = usize::from(regs[0x10] & 0x0F);
            let rate = if pal { DMC_PAL[index] } else { DMC_NTSC[index] };
            serde_json::json!({
                "enabled": enabled_bit(4),
                "irq": regs[0x10] & 0x80 != 0,
                "loop": regs[0x10] & 0x40 != 0,
                "rate_index": index,
                "rate_cpu_cycles_per_bit": rate,
                "sample_rate_hz": cpu / f64::from(rate),
                "last_direct_load": regs[0x11] & 0x7F,
                "sample_address": hex(0xC000 + u32::from(regs[0x12]) * 64, 4),
                "sample_length_bytes": u32::from(regs[0x13]) * 16 + 1,
            })
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Families (fixture matrix Section 7)

pub const FAMILIES: [&str; 8] = [
    "pulse", "triangle", "noise", "dmc", "frame", "banking", "region", "vrc6",
];

fn base_init() -> Vec<Op> {
    vec![w(0x4015, 0x0F), w(0x4017, 0x40)]
}

fn flat(family: &'static str, name: &str, song: Song) -> Spec {
    Spec {
        family,
        name: name.into(),
        title: name.into(),
        region: Region::Ntsc,
        rate_ntsc_us: NTSC_DEFAULT_RATE_US,
        rate_pal_us: PAL_DEFAULT_RATE_US,
        chips: 0,
        layout: Layout::Flat { dmc_samples: false },
        song,
    }
}

pub fn family(name: &str) -> Vec<Spec> {
    match name {
        "pulse" => pulse_family(),
        "triangle" => triangle_family(),
        "noise" => noise_family(),
        "dmc" => dmc_family(),
        "frame" => frame_family(),
        "banking" => banking_family(),
        "region" => region_family(),
        "vrc6" => vrc6_family(),
        _ => panic!("unknown family {name}"),
    }
}

fn flag(set: bool, bits: u8) -> u8 {
    if set {
        bits
    } else {
        0
    }
}

fn pulse_family() -> Vec<Spec> {
    let mut out = Vec::new();
    for (ch, chan) in [(1u16, Channel::Pulse1), (2, Channel::Pulse2)] {
        let b = 0x4000 + (ch - 1) * 4;
        let others_only = if ch == 1 { 0x0E } else { 0x0D };

        let mut s = Song::new(base_init());
        for duty in 0..4u8 {
            for period in [8u16, 0x7F, 0x200, 0x7FF] {
                for vol in [0u8, 8, 15] {
                    s.case(
                        format!("duty {duty} timer period {period:#05X} constant volume {vol}"),
                        &[chan],
                        vec![(
                            vec![
                                w(b, (duty << 6) | 0x30 | vol),
                                w(b + 1, 0x08),
                                w(b + 2, period as u8),
                                w(b + 3, (period >> 8) as u8 | 0x08),
                            ],
                            6,
                        )],
                    );
                }
            }
        }
        out.push(flat("pulse", &format!("pulse{ch}_tone"), s));

        let mut s = Song::new(base_init());
        for looped in [false, true] {
            for period in [0u8, 3, 15] {
                s.case(
                    format!("envelope period {period} loop {looped}"),
                    &[chan],
                    vec![(
                        vec![
                            w(b, 0x80 | flag(looped, 0x20) | period),
                            w(b + 1, 0x08),
                            w(b + 2, 0xFD),
                            w(b + 3, 0x08),
                        ],
                        70,
                    )],
                );
            }
        }
        out.push(flat("pulse", &format!("pulse{ch}_envelope"), s));

        let mut s = Song::new(base_init());
        for negate in [false, true] {
            for shift in [1u8, 7] {
                for sweep_period in [0u8, 7] {
                    s.case(
                        format!("sweep period {sweep_period} shift {shift} negate {negate}"),
                        &[chan],
                        vec![(
                            vec![
                                w(b, 0xBF),
                                w(
                                    b + 1,
                                    0x80 | (sweep_period << 4) | flag(negate, 0x08) | shift,
                                ),
                                w(b + 2, 0x00),
                                w(b + 3, 0x09),
                            ],
                            40,
                        )],
                    );
                }
            }
        }
        s.case(
            "muted: timer period 7",
            &[chan],
            vec![(
                vec![w(b, 0xBF), w(b + 1, 0x08), w(b + 2, 0x07), w(b + 3, 0x08)],
                20,
            )],
        );
        s.case(
            "muted: sweep target overflow with sweep disabled",
            &[chan],
            vec![(
                vec![w(b, 0xBF), w(b + 1, 0x01), w(b + 2, 0xF0), w(b + 3, 0x0F)],
                20,
            )],
        );
        s.case(
            "not muted: same timer period with negate",
            &[chan],
            vec![(
                vec![w(b, 0xBF), w(b + 1, 0x09), w(b + 2, 0xF0), w(b + 3, 0x0F)],
                20,
            )],
        );
        out.push(flat("pulse", &format!("pulse{ch}_sweep"), s));

        let mut s = Song::new(base_init());
        for index in [3u8, 0, 2, 1] {
            s.case(
                format!(
                    "length index {index} ({} half frames)",
                    LENGTH_TABLE[usize::from(index)]
                ),
                &[chan],
                vec![(
                    vec![
                        w(b, 0x9F),
                        w(b + 1, 0x08),
                        w(b + 2, 0x80),
                        w(b + 3, (index << 3) | 0x01),
                    ],
                    30,
                )],
            );
        }
        s.case(
            "channel disabled through $4015 mid-note, then re-enabled",
            &[chan],
            vec![
                (
                    vec![w(b, 0x9F), w(b + 1, 0x08), w(b + 2, 0x80), w(b + 3, 0x09)],
                    10,
                ),
                (vec![w(0x4015, others_only)], 10),
                (vec![w(0x4015, 0x0F)], 10),
            ],
        );
        out.push(flat("pulse", &format!("pulse{ch}_length"), s));
    }
    out
}

fn triangle_family() -> Vec<Spec> {
    let t = Channel::Triangle;
    let mut tone = Song::new(base_init());
    for period in [0u16, 1, 2, 0x100, 0x7FF] {
        tone.case(
            format!("timer period {period:#05X}"),
            &[t],
            vec![(
                vec![
                    w(0x4008, 0xFF),
                    w(0x400A, period as u8),
                    w(0x400B, (period >> 8) as u8 | 0x08),
                ],
                10,
            )],
        );
    }

    let mut linear = Song::new(base_init());
    for reload in [1u8, 10, 0x7F] {
        linear.case(
            format!("linear reload {reload}, control clear"),
            &[t],
            vec![(
                vec![w(0x4008, reload), w(0x400A, 0x80), w(0x400B, 0x08)],
                30,
            )],
        );
    }
    linear.case(
        "control set (halt) with reload 10",
        &[t],
        vec![(
            vec![w(0x4008, 0x80 | 10), w(0x400A, 0x80), w(0x400B, 0x08)],
            30,
        )],
    );
    linear.case(
        "control set then cleared",
        &[t],
        vec![
            (vec![w(0x4008, 0x85), w(0x400A, 0x80), w(0x400B, 0x08)], 10),
            (vec![w(0x4008, 0x05)], 20),
        ],
    );
    linear.case(
        "length counter with control clear, length index 3",
        &[t],
        vec![(vec![w(0x4008, 0x7F), w(0x400A, 0x80), w(0x400B, 0x18)], 20)],
    );
    vec![
        flat("triangle", "triangle_tone", tone),
        flat("triangle", "triangle_linear", linear),
    ]
}

fn noise_family() -> Vec<Spec> {
    let n = Channel::Noise;
    let mut tone = Song::new(base_init());
    for short in [false, true] {
        for index in 0..16u8 {
            tone.case(
                format!("period index {index} short mode {short}"),
                &[n],
                vec![(
                    vec![
                        w(0x400C, 0x3F),
                        w(0x400E, flag(short, 0x80) | index),
                        w(0x400F, 0x08),
                    ],
                    6,
                )],
            );
        }
    }
    let mut env = Song::new(base_init());
    for looped in [false, true] {
        for period in [0u8, 7, 15] {
            env.case(
                format!("envelope period {period} loop {looped}"),
                &[n],
                vec![(
                    vec![
                        w(0x400C, flag(looped, 0x20) | period),
                        w(0x400E, 0x04),
                        w(0x400F, 0x08),
                    ],
                    70,
                )],
            );
        }
    }
    vec![
        flat("noise", "noise_tone", tone),
        flat("noise", "noise_envelope", env),
    ]
}

fn dmc_spec(name: &str, song: Song) -> Spec {
    let mut spec = flat("dmc", name, song);
    spec.layout = Layout::Flat { dmc_samples: true };
    spec
}

fn dmc_start(r10: u8, r12: u8, r13: u8) -> Vec<Op> {
    vec![
        w(0x4010, r10),
        w(0x4012, r12),
        w(0x4013, r13),
        w(0x4015, 0x0F),
        w(0x4015, 0x1F),
    ]
}

fn dmc_family() -> Vec<Spec> {
    let d = Channel::Dmc;

    let mut rates = Song::new(base_init());
    for rate in 0..16u8 {
        rates.case(
            format!("rate index {rate}, 65-byte sample at $C000"),
            &[d],
            vec![(dmc_start(rate, 0x00, 0x04), 10)],
        );
    }

    let mut loop_irq = Song::new(base_init());
    for rate in [0u8, 15] {
        for looped in [false, true] {
            for irq in [false, true] {
                let r10 = flag(irq, 0x80) | flag(looped, 0x40) | rate;
                loop_irq.case(
                    format!("rate {rate} loop {looped} irq {irq}, 17-byte sample"),
                    &[d],
                    vec![
                        (dmc_start(r10, 0x00, 0x01), 12),
                        (vec![w(0x4015, 0x0F), w(0x4010, 0x00)], 2),
                    ],
                );
            }
        }
    }

    let mut direct = Song::new(base_init());
    for value in [0x00u8, 0x20, 0x40, 0x7F, 0xFF] {
        direct.case(
            format!("direct load {value:#04X}"),
            &[d],
            vec![(vec![w(0x4011, value)], 4)],
        );
    }
    direct.case(
        "direct load during sample playback",
        &[d],
        vec![
            (dmc_start(0x0F, 0x00, 0x10), 3),
            (vec![w(0x4011, 0x7F)], 6),
            (vec![w(0x4011, 0x00)], 6),
        ],
    );

    let mut address = Song::new(base_init());
    address.case(
        "sample at $C000, 65 bytes",
        &[d],
        vec![(dmc_start(0x0F, 0x00, 0x04), 8)],
    );
    address.case(
        "sample at $FFC0, 65 bytes (wraps to $8000)",
        &[d],
        vec![(dmc_start(0x0F, 0xFF, 0x04), 8)],
    );
    address.case(
        "sample at $FFC0, 257 bytes (wraps to $8000)",
        &[d],
        vec![(dmc_start(0x0F, 0xFF, 0x10), 8)],
    );

    vec![
        dmc_spec("dmc_rates", rates),
        dmc_spec("dmc_loop_irq", loop_irq),
        dmc_spec("dmc_direct", direct),
        dmc_spec("dmc_address", address),
    ]
}

fn frame_family() -> Vec<Spec> {
    let mut s = Song::new(base_init());
    for value in [0x00u8, 0x80, 0x40, 0xC0] {
        for (pre, parity) in [(Pre::Nop, "A"), (Pre::Bit, "B")] {
            s.case(
                format!("$4017 = {value:#04X}, cycle parity {parity}"),
                &[Channel::Pulse1],
                vec![
                    (
                        vec![
                            Op::Write {
                                addr: 0x4017,
                                value,
                                pre,
                            },
                            w(0x4000, 0x83),
                            w(0x4001, 0x08),
                            w(0x4002, 0xFD),
                            w(0x4003, 0x08),
                        ],
                        1,
                    ),
                    (vec![Op::Probe { addr: 0x4015 }], 1),
                    (vec![Op::Probe { addr: 0x4015 }], 1),
                    (vec![Op::Probe { addr: 0x4015 }], 17),
                ],
            );
        }
    }
    vec![flat("frame", "frame_modes", s)]
}

const BANK_COUNT: u8 = 10;
const BANK_INIT: [u8; 8] = [5, 9, 1, 7, 3, 8, 0, 6];

fn probe_all() -> Vec<Op> {
    let mut ops = Vec::new();
    for slot in 0..8u16 {
        for offset in [0x010u16, 0x7F0] {
            ops.push(Op::Probe {
                addr: 0x8000 + slot * 0x1000 + offset,
            });
        }
    }
    ops
}

fn banking_family() -> Vec<Spec> {
    let mut out = Vec::new();
    for (name, load) in [("banking_aligned", 0x8000u16), ("banking_offset", 0x8123)] {
        let mut s = Song::new(probe_all());
        let mut slots = BANK_INIT;
        for slot in 0..8u8 {
            let bank = (slots[usize::from(slot)] + 3 + slot) % BANK_COUNT;
            slots[usize::from(slot)] = bank;
            let mut ops = vec![w(0x5FF8 + u16::from(slot), bank)];
            ops.extend(probe_all());
            s.case(
                format!("slot {slot} (${:X}000) to bank {bank}", 8 + slot),
                &[],
                vec![(ops, 2)],
            );
        }
        let mut ops: Vec<Op> = (0..8u8)
            .map(|slot| w(0x5FF8 + u16::from(slot), slot))
            .collect();
        ops.extend(probe_all());
        s.case("identity mapping 0-7", &[], vec![(ops, 2)]);
        let mut ops: Vec<Op> = (0..8u8)
            .map(|slot| w(0x5FF8 + u16::from(slot), 9 - slot))
            .collect();
        ops.extend(probe_all());
        s.case("reversed mapping 9-2", &[], vec![(ops, 2)]);
        out.push(Spec {
            family: "banking",
            name: name.into(),
            title: name.into(),
            region: Region::Ntsc,
            rate_ntsc_us: NTSC_DEFAULT_RATE_US,
            rate_pal_us: PAL_DEFAULT_RATE_US,
            chips: 0,
            layout: Layout::Banked {
                load,
                banks: BANK_COUNT,
                init_banks: BANK_INIT,
            },
            song: s,
        });
    }
    out
}

fn region_song() -> Song {
    let mut s = Song::new(vec![
        w(0x4015, 0x0F),
        w(0x4017, 0x40),
        w(0x4008, 0xFF),
        w(0x400A, 0xA0),
        w(0x400B, 0x0A),
    ]);
    for period in [0x1ABu16, 0x17C, 0x152, 0x140] {
        s.case(
            format!("pulse 1 timer period {period:#05X} over triangle $2A0"),
            &[Channel::Pulse1, Channel::Triangle],
            vec![(
                vec![
                    w(0x4000, 0xB8),
                    w(0x4001, 0x08),
                    w(0x4002, period as u8),
                    w(0x4003, (period >> 8) as u8 | 0x08),
                ],
                8,
            )],
        );
    }
    s
}

fn region_family() -> Vec<Spec> {
    let cases: [(&str, Region, u16, u16); 8] = [
        ("region_ntsc", Region::Ntsc, 16_639, 19_997),
        ("region_pal", Region::Pal, 16_639, 19_997),
        ("region_dual_ntsc", Region::DualNtsc, 16_639, 19_997),
        ("region_dual_pal", Region::DualPal, 16_639, 19_997),
        ("region_ntsc_rate0", Region::Ntsc, 0, 0),
        ("region_pal_rate0", Region::Pal, 0, 0),
        ("region_ntsc_8000", Region::Ntsc, 8_000, 19_997),
        ("region_pal_8000", Region::Pal, 16_639, 8_000),
    ];
    cases
        .into_iter()
        .map(|(name, region, ntsc, pal)| Spec {
            family: "region",
            name: name.into(),
            title: name.into(),
            region,
            rate_ntsc_us: ntsc,
            rate_pal_us: pal,
            chips: 0,
            layout: Layout::Flat { dmc_samples: false },
            song: region_song(),
        })
        .collect()
}

fn vrc6_spec(name: &str, song: Song) -> Spec {
    Spec {
        family: "vrc6",
        name: name.into(),
        title: name.into(),
        region: Region::Ntsc,
        rate_ntsc_us: NTSC_DEFAULT_RATE_US,
        rate_pal_us: PAL_DEFAULT_RATE_US,
        chips: 1,
        layout: Layout::Flat { dmc_samples: false },
        song,
    }
}

fn vrc6_pulse_ops(
    base: u16,
    duty: u8,
    volume: u8,
    period: u16,
    ignore_duty: bool,
    enabled: bool,
) -> Vec<Op> {
    let control = (volume & 0x0F) | ((duty & 0x07) << 4) | if ignore_duty { 0x80 } else { 0 };
    let high = ((period >> 8) as u8 & 0x0F) | if enabled { 0x80 } else { 0 };
    vec![
        w(base, control),
        w(base + 1, period as u8),
        w(base + 2, high),
    ]
}

fn vrc6_saw_ops(rate: u8, period: u16, enabled: bool) -> Vec<Op> {
    let high = ((period >> 8) as u8 & 0x0F) | if enabled { 0x80 } else { 0 };
    vec![
        w(0xB000, rate & 0x3F),
        w(0xB001, period as u8),
        w(0xB002, high),
    ]
}

fn vrc6_family() -> Vec<Spec> {
    const PULSES: [(u16, &str); 2] = [(0x9000, "pulse 1"), (0xA000, "pulse 2")];
    let mut out = Vec::new();

    let mut song = Song::new(vec![w(0x9003, 0)]);
    for (base, pulse_name) in PULSES {
        for duty in 0..=7 {
            for volume in [0, 8, 15] {
                song.case(
                    format!("{pulse_name}: duty {duty}, volume {volume}, period $0FD"),
                    &[],
                    vec![(vrc6_pulse_ops(base, duty, volume, 0x0FD, false, true), 8)],
                );
            }
        }
    }
    out.push(vrc6_spec("v6-pulse-duty", song));

    let mut song = Song::new(vec![w(0x9003, 0)]);
    for (base, pulse_name) in PULSES {
        for period in [0, 1, 2, 0x0FD, 0x800, 0xFFF] {
            song.case(
                format!("{pulse_name}: duty 7, volume 15, period {period:#05X}"),
                &[],
                vec![(vrc6_pulse_ops(base, 7, 15, period, false, true), 8)],
            );
        }
    }
    out.push(vrc6_spec("v6-pulse-period", song));

    let mut song = Song::new(vec![w(0x9003, 0)]);
    for (base, pulse_name) in PULSES {
        for volume in [0, 15] {
            song.case(
                format!("{pulse_name}: ignore duty, volume {volume}"),
                &[],
                vec![(vrc6_pulse_ops(base, 7, volume, 0x0FD, true, true), 8)],
            );
        }
    }
    out.push(vrc6_spec("v6-pulse-mode", song));

    let mut song = Song::new(
        [
            vec![w(0x9003, 0)],
            vrc6_pulse_ops(0x9000, 7, 15, 0x0FD, false, true),
            vrc6_pulse_ops(0xA000, 7, 15, 0x0FD, false, true),
        ]
        .concat(),
    );
    for (base, pulse_name) in PULSES {
        song.case(
            format!("{pulse_name}: disabled for one tick, then enabled"),
            &[],
            vec![(vec![w(base + 2, 0)], 1), (vec![w(base + 2, 0x80)], 8)],
        );
    }
    out.push(vrc6_spec("v6-pulse-enable", song));

    let mut song = Song::new(vec![w(0x9003, 0)]);
    for rate in [0, 0x08, 0x15, 0x2A, 0x2B, 0x3F] {
        song.case(
            format!("saw rate {rate:#04X}, period $0FD"),
            &[],
            vec![(vrc6_saw_ops(rate, 0x0FD, true), 8)],
        );
    }
    out.push(vrc6_spec("v6-saw-rate", song));

    let mut song = Song::new(vec![w(0x9003, 0)]);
    for period in [0, 1, 2, 0x0FD, 0xFFF] {
        song.case(
            format!("saw rate $2A, period {period:#05X}"),
            &[],
            vec![(vrc6_saw_ops(0x2A, period, true), 8)],
        );
    }
    out.push(vrc6_spec("v6-saw-period", song));

    let mut song = Song::new(vec![w(0x9003, 0)]);
    song.init.extend(vrc6_saw_ops(0x2A, 0x0FD, true));
    song.case(
        "saw disabled for one tick, then enabled",
        &[],
        vec![(vec![w(0xB002, 0)], 1), (vec![w(0xB002, 0x80)], 8)],
    );
    out.push(vrc6_spec("v6-saw-enable", song));

    let mut song = Song::new(
        [
            vec![w(0x9003, 0)],
            vrc6_pulse_ops(0x9000, 7, 15, 0x0FD, false, true),
            vrc6_pulse_ops(0xA000, 7, 15, 0x0FD, false, true),
            vrc6_saw_ops(0x2A, 0x0FD, true),
        ]
        .concat(),
    );
    for value in [0, 1, 2, 4, 6] {
        song.case(
            format!("$9003 = {value:#04X}"),
            &[],
            vec![(vec![w(0x9003, value)], 8)],
        );
    }
    out.push(vrc6_spec("v6-freq-ctrl", song));

    let mut song = Song::new(
        [
            vec![w(0x9003, 0)],
            vrc6_pulse_ops(0x9000, 7, 15, 0x0FD, false, true),
        ]
        .concat(),
    );
    song.case("reference tone", &[], vec![(Vec::new(), 120)]);
    out.push(vrc6_spec("v6-ref", song));

    let mut init = vec![
        w(0x4015, 0x0F),
        w(0x4017, 0x40),
        w(0x4000, 0xBF),
        w(0x4001, 0x08),
        w(0x4002, 0xFF),
        w(0x4003, 0x0F),
        w(0x4004, 0xBF),
        w(0x4005, 0x08),
        w(0x4006, 0xFF),
        w(0x4007, 0x0F),
        w(0x4008, 0xFF),
        w(0x400A, 0x01),
        w(0x400B, 0xF8),
        w(0x400C, 0x3F),
        w(0x400E, 0x00),
        w(0x400F, 0xF8),
        w(0x4011, 0x7F),
        w(0x9003, 0),
    ];
    init.extend(vrc6_pulse_ops(0x9000, 7, 15, 0xFFF, false, true));
    init.extend(vrc6_pulse_ops(0xA000, 7, 15, 0xFFF, false, true));
    init.extend(vrc6_saw_ops(0x2A, 0x010, true));
    let mut song = Song::new(init);
    song.case(
        "all channels stressed for throughput",
        &[],
        vec![(Vec::new(), 600)],
    );
    out.push(vrc6_spec("v6-stress", song));

    out
}

// ---------------------------------------------------------------------------------------------
// Independent decode of a generated file, used to prove the bytes encode the expected log.

/// Decodes a generated NSF by following the driver's table semantics through its stub table,
/// returning the `LOG_CPU=1` write groups it would produce (index 0 = `INIT`).
pub fn decode_groups(bytes: &[u8]) -> Result<Vec<Vec<(u16, u8)>>, String> {
    if bytes.len() < 0x80 || &bytes[..5] != b"NESM\x1A" {
        return Err("not an NSF".into());
    }
    let load = u16::from_le_bytes([bytes[0x08], bytes[0x09]]);
    let init = u16::from_le_bytes([bytes[0x0A], bytes[0x0B]]);
    let mut slots = [0u8; 8];
    slots.copy_from_slice(&bytes[0x70..0x78]);
    let banked = slots.iter().any(|&b| b != 0);
    if !banked {
        for (i, s) in slots.iter_mut().enumerate() {
            *s = i as u8;
        }
    }
    let data = &bytes[0x80..];
    let pad = usize::from(load & 0x0FFF)
        + if banked {
            0
        } else {
            usize::from(load & 0xF000) - 0x8000
        };
    let read = |slots: &[u8; 8], addr: u16| -> u8 {
        let Some(address_offset) = addr.checked_sub(0x8000) else {
            return 0;
        };
        let slot = usize::from(address_offset >> 12);
        let offset = usize::from(slots[slot]) * 0x1000 + usize::from(addr & 0x0FFF);
        offset
            .checked_sub(pad)
            .and_then(|o| data.get(o).copied())
            .unwrap_or(0)
    };
    let read16 =
        |slots: &[u8; 8], addr: u16| u16::from_le_bytes([read(slots, addr), read(slots, addr + 1)]);

    // init: SEI CLD LDA #lo STA ptr LDA #hi STA ptr+1 JMP next
    let s = &slots;
    if read(s, init) != 0x78
        || read(s, init + 2) != 0xA9
        || read(s, init + 6) != 0xA9
        || read(s, init + 10) != 0x4C
    {
        return Err("unexpected init routine".into());
    }
    let mut ptr = u16::from_le_bytes([read(s, init + 3), read(s, init + 7)]);
    let next = read16(s, init + 11);
    // next: JSR get (3), CMP # (2), BEQ (2), CMP # (2), BEQ (2), ASL (1), TAX (1), LDA stubtab,X
    if read(s, next + 13) != 0xBD {
        return Err("unexpected dispatch routine".into());
    }
    let stubtab = read16(s, next + 14);

    let mut groups = vec![Vec::new()];
    let mut cur = slots;
    loop {
        let op = read(&cur, ptr);
        ptr += 1;
        match op {
            END_OF_TICK => groups.push(Vec::new()),
            END_OF_SONG => break,
            index => {
                let value = read(&cur, ptr);
                ptr += 1;
                let mut at = read16(&cur, stubtab + u16::from(index) * 2);
                match read(&cur, at) {
                    0xEA => at += 1,
                    0x24 => at += 2,
                    _ => {}
                }
                let out = groups.last_mut().expect("group");
                match read(&cur, at) {
                    0x8D => {
                        let addr = read16(&cur, at + 1);
                        if banked && (0x5FF8..=0x5FFF).contains(&addr) {
                            cur[usize::from(addr - 0x5FF8)] = value;
                        }
                        if nsfplay_logs_write(addr) {
                            out.push((addr, value));
                        }
                    }
                    0xAD => {
                        let src = read16(&cur, at + 1);
                        let value = if src == 0x4015 { 0x01 } else { read(&cur, src) };
                        out.push((0x4011, value));
                    }
                    other => {
                        return Err(format!("unexpected stub opcode {other:#04X} at {at:#06X}"));
                    }
                }
            }
        }
        if groups.len() > 100_000 {
            return Err("runaway table".into());
        }
    }
    // The last END_OF_TICK opens a group that is never played.
    groups.pop();
    Ok(groups)
}
