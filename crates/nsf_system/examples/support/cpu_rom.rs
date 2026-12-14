//! NROM-only CPU test harness shared by accuracy-trace CPU suite.

use std::{
    collections::VecDeque,
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use nes_cpu::{Cpu, CpuStatus};
use nes_hardware::{CpuAccessKind, CpuBusCycle, CpuPins, MasterTick};

const CPU_HZ: u64 = 1_789_773;
const TRACE_HEAD: usize = 128;
const TRACE_TAIL: usize = 512;

pub struct RomResult {
    pub cycles: u64,
    pub status: u8,
    pub trace_records: u64,
    pub trace_complete: bool,
}

struct Trace {
    path: PathBuf,
    full: bool,
    writer: Option<BufWriter<fs::File>>,
    head: Vec<String>,
    tail: VecDeque<String>,
    records: u64,
}

impl Trace {
    fn new(path: PathBuf, full: bool) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let writer = if full {
            let mut writer = BufWriter::new(
                fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?,
            );
            writeln!(
                writer,
                "cpu_cycle\tmaster_tick\tpc\ta\tx\ty\tp\tsp\taddress\trw\tkind\tvalue"
            )
            .map_err(|e| format!("{}: {e}", path.display()))?;
            Some(writer)
        } else {
            None
        };
        Ok(Self {
            path,
            full,
            writer,
            head: Vec::new(),
            tail: VecDeque::new(),
            records: 0,
        })
    }

    fn record(&mut self, line: String) -> Result<(), String> {
        self.records += 1;
        if let Some(writer) = &mut self.writer {
            writeln!(writer, "{line}").map_err(|e| format!("{}: {e}", self.path.display()))?;
        } else if self.head.len() < TRACE_HEAD {
            self.head.push(line);
        } else {
            if self.tail.len() == TRACE_TAIL {
                self.tail.pop_front();
            }
            self.tail.push_back(line);
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(u64, bool), String> {
        if let Some(mut writer) = self.writer.take() {
            writer
                .flush()
                .map_err(|e| format!("{}: {e}", self.path.display()))?;
        } else {
            let mut writer = BufWriter::new(
                fs::File::create(&self.path)
                    .map_err(|e| format!("{}: {e}", self.path.display()))?,
            );
            writeln!(
                writer,
                "# bounded trace: first {TRACE_HEAD} and last {TRACE_TAIL} bus cycles"
            )
            .and_then(|_| {
                writeln!(
                    writer,
                    "cpu_cycle\tmaster_tick\tpc\ta\tx\ty\tp\tsp\taddress\trw\tkind\tvalue"
                )
            })
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
            for line in self.head {
                writeln!(writer, "{line}").map_err(|e| format!("{}: {e}", self.path.display()))?;
            }
            let omitted = self
                .records
                .saturating_sub((TRACE_HEAD + self.tail.len()) as u64);
            if omitted > 0 {
                writeln!(writer, "# {omitted} middle cycles omitted")
                    .map_err(|e| format!("{}: {e}", self.path.display()))?;
            }
            for line in self.tail {
                writeln!(writer, "{line}").map_err(|e| format!("{}: {e}", self.path.display()))?;
            }
            writer
                .flush()
                .map_err(|e| format!("{}: {e}", self.path.display()))?;
        }
        Ok((self.records, self.full))
    }
}

fn access_name(kind: CpuAccessKind) -> &'static str {
    match kind {
        CpuAccessKind::OpcodeFetch => "opcode",
        CpuAccessKind::Operand => "operand",
        CpuAccessKind::Data => "data",
        CpuAccessKind::Stack => "stack",
        CpuAccessKind::Vector => "vector",
        CpuAccessKind::Dummy => "dummy",
        CpuAccessKind::DmaRead => "dma-read",
        CpuAccessKind::DmaWrite => "dma-write",
        CpuAccessKind::DmaDummy => "dma-dummy",
    }
}

pub fn run_nrom(path: &Path, trace_path: PathBuf, full_trace: bool) -> Result<RomResult, String> {
    let mut trace = Trace::new(trace_path, full_trace)?;
    let result = run_nrom_inner(path, &mut trace);
    let trace_result = trace.finish();
    match (result, trace_result) {
        (Ok((cycles, status)), Ok((trace_records, trace_complete))) => Ok(RomResult {
            cycles,
            status,
            trace_records,
            trace_complete,
        }),
        (Err(error), _) => Err(error),
        (_, Err(error)) => Err(error),
    }
}

fn run_nrom_inner(path: &Path, trace: &mut Trace) -> Result<(u64, u8), String> {
    let rom = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if rom.len() < 16
        || &rom[..4] != b"NES\x1a"
        || rom[6] & 0xf4 != 0
        || rom[7] & 0xf0 != 0
        || rom[6] & 0x04 != 0
    {
        return Err(format!(
            "{} is not mapper-0 iNES without a trainer",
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
    for cycle in 0..CPU_HZ * 60 {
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
        let registers = cpu.registers();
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
        let (rw, kind) = match access {
            CpuBusCycle::Read(read) => ("R", access_name(read.kind)),
            CpuBusCycle::Write(write) => ("W", access_name(write.kind)),
        };
        trace.record(format!(
            "{cycle}\t{}\t{:04X}\t{:02X}\t{:02X}\t{:02X}\t{:02X}\t{:02X}\t{:04X}\t{rw}\t{kind}\t{data:02X}",
            cycle * 12,
            registers.pc,
            registers.a,
            registers.x,
            registers.y,
            registers.p,
            registers.sp,
            address
        ))?;

        if prg_ram[1..4] == [0xde, 0xb0, 0x61] {
            match prg_ram[0] {
                0x00 => return Ok((cycle + 1, 0)),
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
