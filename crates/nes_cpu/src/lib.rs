//! Cycle-level 2A03/2A07 CPU. All 256 opcode bytes execute or JAM.
//!
//! The host supplies the timestamp for each bus cycle and samples pins even on a stalled
//! read. While reset is asserted, the host keeps clocking devices and sampling pins without
//! calling `complete_bus_cycle`.

use nes_hardware::{CpuAccessKind, CpuBusCycle, CpuPins, CpuRead, CpuWrite, MasterTick};

const CARRY: u8 = 0x01;
const ZERO: u8 = 0x02;
const INTERRUPT: u8 = 0x04;
const DECIMAL: u8 = 0x08;
const UNUSED: u8 = 0x20;
const OVERFLOW: u8 = 0x40;
const NEGATIVE: u8 = 0x80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Registers {
    pub pc: u16,
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub sp: u8,
    pub p: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuStatus {
    Running,
    Jammed,
    /// Reset is asserted and the CPU bus is high-impedance.
    ResetHeld,
    /// Kept for API stability; every opcode byte is decoded, so this is never reported.
    UnsupportedOpcode {
        address: u16,
        opcode: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Operation {
    Ora,
    And,
    Eor,
    Adc,
    Sbc,
    Lda,
    Ldx,
    Ldy,
    Cmp,
    Cpx,
    Cpy,
    Bit,
    Sta,
    Stx,
    Sty,
    Asl,
    Lsr,
    Rol,
    Ror,
    Inc,
    Dec,
    Nop,
    Clc,
    Sec,
    Cli,
    Sei,
    Clv,
    Cld,
    Sed,
    Tax,
    Tay,
    Txa,
    Tya,
    Tsx,
    Txs,
    Inx,
    Iny,
    Dex,
    Dey,
    Bpl,
    Bmi,
    Bvc,
    Bvs,
    Bcc,
    Bcs,
    Bne,
    Beq,
    Jmp,
    Jsr,
    Rts,
    Rti,
    Brk,
    Pha,
    Php,
    Pla,
    Plp,
    Jam,
    Slo,
    Rla,
    Sre,
    Rra,
    Dcp,
    Isc,
    Lax,
    Sax,
    Anc,
    Alr,
    Arr,
    Axs,
    Lxa,
    Ane,
    Las,
    Shy,
    Shx,
    Ahx,
    Tas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Mode {
    Implied,
    Accumulator,
    Immediate,
    ZeroPage,
    ZeroPageX,
    ZeroPageY,
    Absolute,
    AbsoluteX,
    AbsoluteY,
    IndirectX,
    IndirectY,
    Relative,
    Indirect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Instruction {
    op: Operation,
    mode: Mode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Stage {
    ResetHeld,
    Reset(u8),
    Fetch,
    Implied,
    Immediate,
    ZeroPage,
    ZeroPageIndex,
    PointerLow,
    PointerHigh,
    AbsoluteLow,
    AbsoluteHigh,
    IndexedRead,
    Read,
    Write,
    ModifyOld,
    ModifyNew,
    BranchOffset,
    BranchDummy,
    BranchPage,
    JumpIndirectLow,
    JumpIndirectHigh,
    JsrStackDummy,
    JsrPushHigh,
    JsrPushLow,
    JsrTargetHigh,
    StackDummy,
    StackPullDummy,
    StackPush,
    StackPull,
    ReturnLow,
    ReturnHigh,
    RtsFinal,
    InterruptDummy,
    InterruptSecond,
    InterruptPushHigh,
    InterruptPushLow,
    InterruptPushStatus,
    InterruptVectorLow,
    InterruptVectorHigh,
    Jam,
}

/// Complete in-memory state, including in-progress bus-cycle and sampled-pin state.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CpuCheckpoint {
    registers: Registers,
    stage: Stage,
    instruction: Instruction,
    low: u8,
    address: u16,
    provisional: u16,
    value: u8,
    pins: CpuPins,
    pending_nmi: bool,
    nmi_poll: bool,
    irq_poll: bool,
    branch_interrupt: bool,
    indexed_stalled: bool,
    interrupt_brk: bool,
    vector: u16,
}

/// Plain-data CPU state at an instruction boundary, where the next bus cycle is an opcode
/// fetch. The fetch decodes a new instruction, so no in-progress instruction state is held;
/// the remaining operand latches are kept so a restore matches the original bit for bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CpuSnapshot {
    pub registers: Registers,
    pub low: u8,
    pub address: u16,
    pub provisional: u16,
    pub value: u8,
    pub pins: CpuPins,
    pub pending_nmi: bool,
    pub nmi_poll: bool,
    pub irq_poll: bool,
    pub branch_interrupt: bool,
    pub indexed_stalled: bool,
    pub interrupt_brk: bool,
    pub vector: u16,
}

pub struct Cpu {
    state: CpuCheckpoint,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// Starts the seven-cycle power-on reset sequence.
    pub fn new() -> Self {
        Self {
            state: CpuCheckpoint {
                registers: Registers {
                    pc: 0,
                    a: 0,
                    x: 0,
                    y: 0,
                    sp: 0,
                    p: UNUSED | INTERRUPT,
                },
                stage: Stage::Reset(0),
                instruction: Instruction {
                    op: Operation::Nop,
                    mode: Mode::Implied,
                },
                low: 0,
                address: 0,
                provisional: 0,
                value: 0,
                pins: CpuPins::default(),
                pending_nmi: false,
                nmi_poll: false,
                irq_poll: false,
                branch_interrupt: false,
                indexed_stalled: false,
                interrupt_brk: false,
                vector: 0xfffe,
            },
        }
    }

    /// Starts instruction execution directly from a supplied register state.
    pub fn from_registers(registers: Registers) -> Self {
        Self {
            state: CpuCheckpoint {
                registers,
                stage: Stage::Fetch,
                instruction: Instruction {
                    op: Operation::Nop,
                    mode: Mode::Implied,
                },
                low: 0,
                address: 0,
                provisional: 0,
                value: 0,
                pins: CpuPins::default(),
                pending_nmi: false,
                nmi_poll: false,
                irq_poll: false,
                branch_interrupt: false,
                indexed_stalled: false,
                interrupt_brk: false,
                vector: 0xfffe,
            },
        }
    }

    pub fn registers(&self) -> Registers {
        self.state.registers
    }

    pub fn status(&self) -> CpuStatus {
        match self.state.stage {
            Stage::Jam => CpuStatus::Jammed,
            Stage::ResetHeld => CpuStatus::ResetHeld,
            _ => CpuStatus::Running,
        }
    }

    pub fn checkpoint(&self) -> CpuCheckpoint {
        self.state.clone()
    }

    pub fn restore(&mut self, checkpoint: &CpuCheckpoint) {
        self.state = checkpoint.clone();
    }

    /// True when the next bus cycle is an opcode fetch.
    pub fn at_instruction_boundary(&self) -> bool {
        self.state.stage == Stage::Fetch
    }

    /// The state at an instruction boundary; `None` mid-instruction, during reset, or jammed.
    pub fn snapshot(&self) -> Option<CpuSnapshot> {
        let s = &self.state;
        self.at_instruction_boundary().then_some(CpuSnapshot {
            registers: s.registers,
            low: s.low,
            address: s.address,
            provisional: s.provisional,
            value: s.value,
            pins: s.pins,
            pending_nmi: s.pending_nmi,
            nmi_poll: s.nmi_poll,
            irq_poll: s.irq_poll,
            branch_interrupt: s.branch_interrupt,
            indexed_stalled: s.indexed_stalled,
            interrupt_brk: s.interrupt_brk,
            vector: s.vector,
        })
    }

    /// Resumes at the instruction boundary described by `snapshot`. The previously decoded
    /// instruction is reset to a fixed value; the next opcode fetch replaces it unread.
    pub fn restore_snapshot(&mut self, snapshot: &CpuSnapshot) {
        self.state = CpuCheckpoint {
            registers: snapshot.registers,
            stage: Stage::Fetch,
            instruction: Instruction {
                op: Operation::Nop,
                mode: Mode::Implied,
            },
            low: snapshot.low,
            address: snapshot.address,
            provisional: snapshot.provisional,
            value: snapshot.value,
            pins: snapshot.pins,
            pending_nmi: snapshot.pending_nmi,
            nmi_poll: snapshot.nmi_poll,
            irq_poll: snapshot.irq_poll,
            branch_interrupt: snapshot.branch_interrupt,
            indexed_stalled: snapshot.indexed_stalled,
            interrupt_brk: snapshot.interrupt_brk,
            vector: snapshot.vector,
        };
    }

    /// Sample pins after every attempted cycle, including stalled reads.
    ///
    /// While reset is held, no bus cycle is emitted; the host must continue sampling
    /// pins so that releasing reset starts the reset sequence.
    pub fn sample_pins(&mut self, pins: CpuPins) {
        if pins.reset {
            self.state.pending_nmi = false;
            self.state.nmi_poll = false;
            self.state.irq_poll = false;
            self.state.stage = Stage::ResetHeld;
            self.state.pins = pins;
            return;
        }
        if self.state.stage == Stage::ResetHeld {
            self.start_reset();
            self.state.pins = pins;
            return;
        }
        self.state.nmi_poll = self.state.pending_nmi;
        self.state.irq_poll = self.state.pins.irq && self.state.registers.p & INTERRUPT == 0;
        if !pins.rdy && self.state.stage == Stage::IndexedRead {
            self.state.indexed_stalled = true;
        }
        if pins.nmi && !self.state.pins.nmi {
            self.state.pending_nmi = true;
        }
        self.state.pins = pins;
    }

    /// Returns `None` while reset holds the bus high-impedance.
    pub fn next_bus_cycle(&self, at: MasterTick) -> Option<CpuBusCycle> {
        let s = &self.state;
        let r = s.registers;
        let read = |address, kind| Some(CpuBusCycle::Read(CpuRead { address, at, kind }));
        let write = |address, value, kind| {
            Some(CpuBusCycle::Write(CpuWrite {
                address,
                value,
                at,
                kind,
            }))
        };
        match s.stage {
            Stage::ResetHeld => None,
            Stage::Reset(0 | 1) => read(r.pc, CpuAccessKind::Dummy),
            Stage::Reset(2..=4) => read(0x100 | u16::from(r.sp), CpuAccessKind::Stack),
            Stage::Reset(5) => read(0xfffc, CpuAccessKind::Vector),
            Stage::Reset(6) => read(0xfffd, CpuAccessKind::Vector),
            Stage::Reset(_) => unreachable!("reset sequence has seven cycles"),
            Stage::Fetch => read(r.pc, CpuAccessKind::OpcodeFetch),
            Stage::Jam | Stage::StackDummy | Stage::InterruptDummy | Stage::InterruptSecond => {
                read(r.pc, CpuAccessKind::Dummy)
            }
            // Documented 6502 dummy cycles: the stack before a push or pull, the branch
            // target with the old high byte, and the pulled return address.
            Stage::JsrStackDummy | Stage::StackPullDummy => {
                read(0x100 | u16::from(r.sp), CpuAccessKind::Stack)
            }
            Stage::BranchPage => read(s.provisional, CpuAccessKind::Dummy),
            Stage::RtsFinal => read(s.address, CpuAccessKind::Dummy),
            Stage::Implied | Stage::BranchDummy => read(r.pc, CpuAccessKind::Dummy),
            Stage::Immediate
            | Stage::ZeroPage
            | Stage::AbsoluteLow
            | Stage::AbsoluteHigh
            | Stage::BranchOffset => read(r.pc, CpuAccessKind::Operand),
            Stage::ZeroPageIndex => read(u16::from(s.low), CpuAccessKind::Dummy),
            Stage::PointerLow => read(u16::from(s.low), CpuAccessKind::Data),
            Stage::PointerHigh => read(u16::from(s.low.wrapping_add(1)), CpuAccessKind::Data),
            Stage::IndexedRead => read(
                s.provisional,
                if s.provisional == s.address && is_read(s.instruction.op) {
                    CpuAccessKind::Data
                } else {
                    CpuAccessKind::Dummy
                },
            ),
            Stage::Read => read(s.address, CpuAccessKind::Data),
            Stage::Write => {
                let value = self.store_value();
                let address = if matches!(
                    s.instruction.op,
                    Operation::Shy | Operation::Shx | Operation::Ahx | Operation::Tas
                ) && s.address != s.provisional
                {
                    let high = (s.address >> 8) as u8 & self.store_register();
                    u16::from(high) << 8 | (s.address & 0x00ff)
                } else {
                    s.address
                };
                write(address, value, CpuAccessKind::Data)
            }
            Stage::ModifyOld => write(s.address, s.value, CpuAccessKind::Dummy),
            Stage::ModifyNew => write(s.address, self.modified_value(), CpuAccessKind::Data),
            Stage::JumpIndirectLow => read(s.address, CpuAccessKind::Data),
            Stage::JumpIndirectHigh => read(
                (s.address & 0xff00) | u16::from((s.address as u8).wrapping_add(1)),
                CpuAccessKind::Data,
            ),
            Stage::JsrPushHigh | Stage::InterruptPushHigh => write(
                0x100 | u16::from(r.sp),
                (r.pc >> 8) as u8,
                CpuAccessKind::Stack,
            ),
            Stage::JsrPushLow | Stage::InterruptPushLow => {
                write(0x100 | u16::from(r.sp), r.pc as u8, CpuAccessKind::Stack)
            }
            Stage::JsrTargetHigh => read(r.pc, CpuAccessKind::Operand),
            Stage::StackPush => write(
                0x100 | u16::from(r.sp),
                match s.instruction.op {
                    Operation::Pha => r.a,
                    Operation::Php => r.p | 0x30,
                    _ => unreachable!("only push instructions use StackPush"),
                },
                CpuAccessKind::Stack,
            ),
            // S was incremented at the end of the previous cycle.
            Stage::StackPull | Stage::ReturnLow | Stage::ReturnHigh => {
                read(0x100 | u16::from(r.sp), CpuAccessKind::Stack)
            }
            Stage::InterruptPushStatus => write(
                0x100 | u16::from(r.sp),
                (r.p | UNUSED) | if s.interrupt_brk { 0x10 } else { 0 },
                CpuAccessKind::Stack,
            ),
            Stage::InterruptVectorLow => read(s.vector, CpuAccessKind::Vector),
            Stage::InterruptVectorHigh => read(s.vector.wrapping_add(1), CpuAccessKind::Vector),
        }
    }

    /// Commit the last emitted bus cycle. RDY holds read cycles but never holds writes.
    pub fn complete_bus_cycle(&mut self, data: u8) {
        let Some(cycle) = self.next_bus_cycle(MasterTick::ZERO) else {
            return;
        };
        if cycle.is_read() && !self.state.pins.rdy {
            return;
        }
        self.advance(data);
    }

    fn start_reset(&mut self) {
        self.state.pending_nmi = false;
        self.state.stage = Stage::Reset(0);
    }

    fn finish(&mut self) {
        self.finish_polled(self.state.nmi_poll || self.state.irq_poll);
    }

    fn finish_polled(&mut self, interrupt: bool) {
        self.state.stage = if interrupt {
            self.state.interrupt_brk = false;
            self.state.vector = 0xfffe;
            Stage::InterruptDummy
        } else {
            Stage::Fetch
        };
    }

    fn advance(&mut self, data: u8) {
        use Stage::*;
        match self.state.stage {
            Reset(step) => match step {
                0 | 1 => self.state.stage = Reset(step + 1),
                2..=4 => {
                    self.state.registers.sp = self.state.registers.sp.wrapping_sub(1);
                    self.state.stage = Reset(step + 1);
                }
                5 => {
                    self.state.low = data;
                    self.state.stage = Reset(6);
                }
                6 => {
                    self.state.registers.pc = u16::from_le_bytes([self.state.low, data]);
                    self.state.registers.p |= INTERRUPT;
                    self.finish();
                }
                _ => unreachable!("reset sequence has seven cycles"),
            },
            Fetch => {
                self.state.registers.pc = self.state.registers.pc.wrapping_add(1);
                let instruction = decode(data);
                self.state.instruction = instruction;
                self.state.indexed_stalled = false;
                self.state.stage = match instruction.mode {
                    Mode::Implied | Mode::Accumulator => match instruction.op {
                        Operation::Jsr => AbsoluteLow,
                        Operation::Rts
                        | Operation::Rti
                        | Operation::Pha
                        | Operation::Php
                        | Operation::Pla
                        | Operation::Plp => StackDummy,
                        Operation::Brk => {
                            self.state.interrupt_brk = true;
                            self.state.vector = 0xfffe;
                            InterruptSecond
                        }
                        Operation::Jam => Jam,
                        _ => Implied,
                    },
                    Mode::Immediate => Immediate,
                    Mode::ZeroPage
                    | Mode::ZeroPageX
                    | Mode::ZeroPageY
                    | Mode::IndirectX
                    | Mode::IndirectY => ZeroPage,
                    Mode::Absolute | Mode::AbsoluteX | Mode::AbsoluteY | Mode::Indirect => {
                        AbsoluteLow
                    }
                    Mode::Relative => BranchOffset,
                };
            }
            Implied => {
                self.implied();
                self.finish();
            }
            Immediate => {
                self.state.registers.pc = self.state.registers.pc.wrapping_add(1);
                self.read_value(data);
                self.finish();
            }
            ZeroPage => {
                self.state.registers.pc = self.state.registers.pc.wrapping_add(1);
                self.state.low = data;
                self.state.stage = match self.state.instruction.mode {
                    Mode::ZeroPage => {
                        self.state.address = u16::from(data);
                        self.memory_stage()
                    }
                    Mode::IndirectY => PointerLow,
                    _ => ZeroPageIndex,
                };
            }
            ZeroPageIndex => {
                let index = match self.state.instruction.mode {
                    Mode::ZeroPageY => self.state.registers.y,
                    _ => self.state.registers.x,
                };
                self.state.low = self.state.low.wrapping_add(index);
                self.state.stage = if self.state.instruction.mode == Mode::IndirectX {
                    PointerLow
                } else {
                    self.state.address = u16::from(self.state.low);
                    self.memory_stage()
                };
            }
            PointerLow => {
                self.state.value = data;
                self.state.stage = PointerHigh;
            }
            PointerHigh => {
                let base = u16::from_le_bytes([self.state.value, data]);
                if self.state.instruction.mode == Mode::IndirectY {
                    self.indexed_address(base, self.state.registers.y);
                    self.state.stage = IndexedRead;
                } else {
                    self.state.address = base;
                    self.state.stage = self.memory_stage();
                }
            }
            AbsoluteLow => {
                self.state.low = data;
                self.state.registers.pc = self.state.registers.pc.wrapping_add(1);
                self.state.stage = if self.state.instruction.op == Operation::Jsr {
                    JsrStackDummy
                } else {
                    AbsoluteHigh
                };
            }
            AbsoluteHigh => {
                self.state.registers.pc = self.state.registers.pc.wrapping_add(1);
                let base = u16::from_le_bytes([self.state.low, data]);
                if self.state.instruction.op == Operation::Jmp {
                    if self.state.instruction.mode == Mode::Indirect {
                        self.state.address = base;
                        self.state.stage = JumpIndirectLow;
                    } else {
                        self.state.registers.pc = base;
                        self.finish();
                    }
                    return;
                }
                match self.state.instruction.mode {
                    Mode::AbsoluteX | Mode::AbsoluteY => {
                        let index = if self.state.instruction.mode == Mode::AbsoluteX {
                            self.state.registers.x
                        } else {
                            self.state.registers.y
                        };
                        self.indexed_address(base, index);
                        self.state.stage = IndexedRead;
                    }
                    _ => {
                        self.state.address = base;
                        self.state.stage = self.memory_stage();
                    }
                }
            }
            IndexedRead => {
                if self.state.provisional == self.state.address
                    && is_read(self.state.instruction.op)
                {
                    self.read_value(data);
                    self.finish();
                } else {
                    self.state.stage = self.memory_stage();
                }
            }
            Read => {
                if is_modify(self.state.instruction.op) {
                    self.state.value = data;
                    self.state.stage = ModifyOld;
                } else {
                    self.read_value(data);
                    self.finish();
                }
            }
            Write => {
                if self.state.instruction.op == Operation::Tas {
                    self.state.registers.sp = self.state.registers.a & self.state.registers.x;
                }
                self.finish();
            }
            ModifyOld => self.state.stage = ModifyNew,
            ModifyNew => {
                let result = self.modified_value();
                self.modify_flags(result);
                self.finish();
            }
            BranchOffset => {
                self.state.registers.pc = self.state.registers.pc.wrapping_add(1);
                if self.branch_taken() {
                    self.state.branch_interrupt = self.state.nmi_poll || self.state.irq_poll;
                    let pc = self.state.registers.pc;
                    self.state.address = pc.wrapping_add_signed(i16::from(data as i8));
                    self.state.provisional = (pc & 0xff00) | (self.state.address & 0xff);
                    self.state.stage = BranchDummy;
                } else {
                    self.finish();
                }
            }
            BranchDummy => {
                if self.state.provisional == self.state.address {
                    self.state.registers.pc = self.state.address;
                    self.finish_polled(self.state.branch_interrupt);
                } else {
                    self.state.stage = BranchPage;
                }
            }
            BranchPage => {
                self.state.registers.pc = self.state.address;
                self.finish_polled(
                    self.state.branch_interrupt || self.state.nmi_poll || self.state.irq_poll,
                );
            }
            JumpIndirectLow => {
                self.state.low = data;
                self.state.stage = JumpIndirectHigh;
            }
            JumpIndirectHigh => {
                self.state.registers.pc = u16::from_le_bytes([self.state.low, data]);
                self.finish();
            }
            JsrStackDummy => self.state.stage = JsrPushHigh,
            JsrPushHigh => {
                self.state.registers.sp = self.state.registers.sp.wrapping_sub(1);
                self.state.stage = JsrPushLow;
            }
            JsrPushLow => {
                self.state.registers.sp = self.state.registers.sp.wrapping_sub(1);
                self.state.stage = JsrTargetHigh;
            }
            JsrTargetHigh => {
                self.state.registers.pc = u16::from_le_bytes([self.state.low, data]);
                self.finish();
            }
            StackDummy => {
                self.state.stage = match self.state.instruction.op {
                    Operation::Pha | Operation::Php => StackPush,
                    _ => StackPullDummy,
                };
            }
            StackPullDummy => {
                self.state.registers.sp = self.state.registers.sp.wrapping_add(1);
                self.state.stage = match self.state.instruction.op {
                    Operation::Rts => ReturnLow,
                    _ => StackPull,
                };
            }
            StackPush => {
                self.state.registers.sp = self.state.registers.sp.wrapping_sub(1);
                self.finish();
            }
            StackPull => match self.state.instruction.op {
                Operation::Pla => {
                    self.state.registers.a = data;
                    self.nz(data);
                    self.finish();
                }
                Operation::Plp => {
                    self.state.registers.p = (data & !0x10) | UNUSED;
                    self.finish();
                }
                Operation::Rti => {
                    self.state.registers.p = (data & !0x10) | UNUSED;
                    self.state.registers.sp = self.state.registers.sp.wrapping_add(1);
                    self.state.stage = ReturnLow;
                }
                _ => unreachable!("only pull instructions enter StackPull"),
            },
            ReturnLow => {
                self.state.registers.sp = self.state.registers.sp.wrapping_add(1);
                self.state.low = data;
                self.state.stage = ReturnHigh;
            }
            ReturnHigh => {
                self.state.address = u16::from_le_bytes([self.state.low, data]);
                if self.state.instruction.op == Operation::Rts {
                    self.state.stage = RtsFinal;
                } else {
                    self.state.registers.pc = self.state.address;
                    self.finish();
                }
            }
            RtsFinal => {
                self.state.registers.pc = self.state.address.wrapping_add(1);
                self.finish();
            }
            InterruptDummy => self.state.stage = InterruptSecond,
            InterruptSecond => {
                if self.state.interrupt_brk {
                    self.state.registers.pc = self.state.registers.pc.wrapping_add(1);
                }
                self.state.stage = InterruptPushHigh;
            }
            InterruptPushHigh => {
                self.state.registers.sp = self.state.registers.sp.wrapping_sub(1);
                self.state.stage = InterruptPushLow;
            }
            InterruptPushLow => {
                self.state.registers.sp = self.state.registers.sp.wrapping_sub(1);
                self.state.stage = InterruptPushStatus;
            }
            InterruptPushStatus => {
                self.state.registers.sp = self.state.registers.sp.wrapping_sub(1);
                self.state.registers.p |= INTERRUPT;
                if self.state.nmi_poll {
                    self.state.vector = 0xfffa;
                    self.state.pending_nmi = false;
                }
                self.state.stage = InterruptVectorLow;
            }
            InterruptVectorLow => {
                self.state.low = data;
                self.state.stage = InterruptVectorHigh;
            }
            InterruptVectorHigh => {
                self.state.registers.pc = u16::from_le_bytes([self.state.low, data]);
                self.state.stage = Fetch;
            }
            ResetHeld | Jam => {}
        }
    }

    fn indexed_address(&mut self, base: u16, index: u8) {
        self.state.address = base.wrapping_add(u16::from(index));
        self.state.provisional = (base & 0xff00) | (self.state.address & 0xff);
    }

    fn memory_stage(&self) -> Stage {
        if is_write(self.state.instruction.op) {
            Stage::Write
        } else {
            Stage::Read
        }
    }

    fn store_value(&self) -> u8 {
        match self.state.instruction.op {
            Operation::Sta => self.state.registers.a,
            Operation::Stx => self.state.registers.x,
            Operation::Sty => self.state.registers.y,
            Operation::Sax => self.state.registers.a & self.state.registers.x,
            Operation::Shy | Operation::Shx | Operation::Ahx | Operation::Tas => {
                let mask = if self.state.indexed_stalled {
                    0xff
                } else {
                    ((self.state.provisional >> 8) as u8).wrapping_add(1)
                };
                self.store_register() & mask
            }
            _ => unreachable!("only store instructions enter write stage"),
        }
    }

    fn store_register(&self) -> u8 {
        match self.state.instruction.op {
            Operation::Shy => self.state.registers.y,
            Operation::Shx => self.state.registers.x,
            Operation::Ahx | Operation::Tas => self.state.registers.a & self.state.registers.x,
            _ => unreachable!("only unstable store instructions use store_register"),
        }
    }

    fn flag(&self, flag: u8) -> bool {
        self.state.registers.p & flag != 0
    }

    fn set_flag(&mut self, flag: u8, value: bool) {
        if value {
            self.state.registers.p |= flag;
        } else {
            self.state.registers.p &= !flag;
        }
    }

    fn nz(&mut self, value: u8) {
        self.set_flag(ZERO, value == 0);
        self.set_flag(NEGATIVE, value & 0x80 != 0);
    }

    fn compare(&mut self, lhs: u8, rhs: u8) {
        self.set_flag(CARRY, lhs >= rhs);
        self.nz(lhs.wrapping_sub(rhs));
    }

    fn add(&mut self, operand: u8) {
        let a = self.state.registers.a;
        let sum = u16::from(a) + u16::from(operand) + u16::from(self.flag(CARRY));
        let result = sum as u8;
        self.set_flag(CARRY, sum > 0xff);
        self.set_flag(OVERFLOW, (!(a ^ operand) & (a ^ result) & 0x80) != 0);
        self.state.registers.a = result;
        self.nz(result);
    }

    fn read_value(&mut self, data: u8) {
        use Operation::*;
        match self.state.instruction.op {
            Ora => {
                self.state.registers.a |= data;
                self.nz(self.state.registers.a);
            }
            And => {
                self.state.registers.a &= data;
                self.nz(self.state.registers.a);
            }
            Eor => {
                self.state.registers.a ^= data;
                self.nz(self.state.registers.a);
            }
            Adc => self.add(data),
            Sbc => self.add(!data),
            Lda => {
                self.state.registers.a = data;
                self.nz(data);
            }
            Ldx => {
                self.state.registers.x = data;
                self.nz(data);
            }
            Ldy => {
                self.state.registers.y = data;
                self.nz(data);
            }
            Cmp => self.compare(self.state.registers.a, data),
            Cpx => self.compare(self.state.registers.x, data),
            Cpy => self.compare(self.state.registers.y, data),
            Bit => {
                self.set_flag(ZERO, self.state.registers.a & data == 0);
                self.set_flag(NEGATIVE, data & 0x80 != 0);
                self.set_flag(OVERFLOW, data & 0x40 != 0);
            }
            Lax => {
                self.state.registers.a = data;
                self.state.registers.x = data;
                self.nz(data);
            }
            // The instruction-ROM checksum selects this LXA behavior. Real chips can vary.
            Lxa => {
                let value = data;
                self.state.registers.a = value;
                self.state.registers.x = value;
                self.nz(value);
            }
            // Mesen 2 precedence: fixed $EE constant, no RDY or analog variation.
            Ane => {
                let value = (self.state.registers.a | 0xee) & self.state.registers.x & data;
                self.state.registers.a = value;
                self.nz(value);
            }
            Las => {
                let value = self.state.registers.sp & data;
                self.state.registers.sp = value;
                self.state.registers.a = value;
                self.state.registers.x = value;
                self.nz(value);
            }
            Anc => {
                self.state.registers.a &= data;
                self.nz(self.state.registers.a);
                self.set_flag(CARRY, self.flag(NEGATIVE));
            }
            Alr => {
                let value = self.state.registers.a & data;
                self.set_flag(CARRY, value & 1 != 0);
                self.state.registers.a = value >> 1;
                self.nz(self.state.registers.a);
            }
            Arr => {
                let value = self.state.registers.a & data;
                let result = (value >> 1) | (u8::from(self.flag(CARRY)) << 7);
                self.state.registers.a = result;
                self.nz(result);
                self.set_flag(CARRY, result & 0x40 != 0);
                self.set_flag(OVERFLOW, ((result >> 6) ^ (result >> 5)) & 1 != 0);
            }
            Axs => {
                let value = self.state.registers.a & self.state.registers.x;
                self.state.registers.x = value.wrapping_sub(data);
                self.set_flag(CARRY, value >= data);
                self.nz(self.state.registers.x);
            }
            Nop => {}
            _ => unreachable!("only read instructions consume data"),
        }
    }

    fn modified_value(&self) -> u8 {
        use Operation::*;
        let value = self.state.value;
        match self.state.instruction.op {
            Asl | Slo => value << 1,
            Lsr | Sre => value >> 1,
            Rol | Rla => (value << 1) | u8::from(self.flag(CARRY)),
            Ror | Rra => (value >> 1) | (u8::from(self.flag(CARRY)) << 7),
            Inc | Isc => value.wrapping_add(1),
            Dec | Dcp => value.wrapping_sub(1),
            _ => unreachable!("only modify instructions enter modify stage"),
        }
    }

    fn modify_flags(&mut self, result: u8) {
        use Operation::*;
        match self.state.instruction.op {
            Asl | Rol | Slo | Rla => self.set_flag(CARRY, self.state.value & 0x80 != 0),
            Lsr | Ror | Sre | Rra => self.set_flag(CARRY, self.state.value & 1 != 0),
            _ => {}
        }
        match self.state.instruction.op {
            Slo => {
                self.state.registers.a |= result;
                self.nz(self.state.registers.a);
            }
            Rla => {
                self.state.registers.a &= result;
                self.nz(self.state.registers.a);
            }
            Sre => {
                self.state.registers.a ^= result;
                self.nz(self.state.registers.a);
            }
            Rra => self.add(result),
            Dcp => self.compare(self.state.registers.a, result),
            Isc => self.add(!result),
            _ => self.nz(result),
        }
    }

    fn implied(&mut self) {
        use Operation::*;
        match self.state.instruction.op {
            Asl | Lsr | Rol | Ror => {
                self.state.value = self.state.registers.a;
                let value = self.modified_value();
                self.state.registers.a = value;
                self.modify_flags(value);
            }
            Nop => {}
            Clc => self.set_flag(CARRY, false),
            Sec => self.set_flag(CARRY, true),
            Cli => self.set_flag(INTERRUPT, false),
            Sei => self.set_flag(INTERRUPT, true),
            Clv => self.set_flag(OVERFLOW, false),
            Cld => self.set_flag(DECIMAL, false),
            Sed => self.set_flag(DECIMAL, true),
            Tax => {
                self.state.registers.x = self.state.registers.a;
                self.nz(self.state.registers.x);
            }
            Tay => {
                self.state.registers.y = self.state.registers.a;
                self.nz(self.state.registers.y);
            }
            Txa => {
                self.state.registers.a = self.state.registers.x;
                self.nz(self.state.registers.a);
            }
            Tya => {
                self.state.registers.a = self.state.registers.y;
                self.nz(self.state.registers.a);
            }
            Tsx => {
                self.state.registers.x = self.state.registers.sp;
                self.nz(self.state.registers.x);
            }
            Txs => self.state.registers.sp = self.state.registers.x,
            Inx => {
                self.state.registers.x = self.state.registers.x.wrapping_add(1);
                self.nz(self.state.registers.x);
            }
            Iny => {
                self.state.registers.y = self.state.registers.y.wrapping_add(1);
                self.nz(self.state.registers.y);
            }
            Dex => {
                self.state.registers.x = self.state.registers.x.wrapping_sub(1);
                self.nz(self.state.registers.x);
            }
            Dey => {
                self.state.registers.y = self.state.registers.y.wrapping_sub(1);
                self.nz(self.state.registers.y);
            }
            _ => unreachable!("only implied instructions enter implied stage"),
        }
    }

    fn branch_taken(&self) -> bool {
        use Operation::*;
        match self.state.instruction.op {
            Bpl => !self.flag(NEGATIVE),
            Bmi => self.flag(NEGATIVE),
            Bvc => !self.flag(OVERFLOW),
            Bvs => self.flag(OVERFLOW),
            Bcc => !self.flag(CARRY),
            Bcs => self.flag(CARRY),
            Bne => !self.flag(ZERO),
            Beq => self.flag(ZERO),
            _ => unreachable!("only branches enter branch stage"),
        }
    }
}

fn is_write(op: Operation) -> bool {
    matches!(
        op,
        Operation::Sta
            | Operation::Stx
            | Operation::Sty
            | Operation::Sax
            | Operation::Shy
            | Operation::Shx
            | Operation::Ahx
            | Operation::Tas
    )
}

fn is_modify(op: Operation) -> bool {
    matches!(
        op,
        Operation::Asl
            | Operation::Lsr
            | Operation::Rol
            | Operation::Ror
            | Operation::Inc
            | Operation::Dec
            | Operation::Slo
            | Operation::Rla
            | Operation::Sre
            | Operation::Rra
            | Operation::Dcp
            | Operation::Isc
    )
}

fn is_read(op: Operation) -> bool {
    !is_write(op) && !is_modify(op)
}

fn decode(opcode: u8) -> Instruction {
    use Mode::*;
    use Operation::*;
    let (op, mode) = match opcode {
        0x00 => (Brk, Implied),
        0x20 => (Jsr, Implied),
        0x40 => (Rti, Implied),
        0x60 => (Rts, Implied),
        0x4c => (Jmp, Absolute),
        0x6c => (Jmp, Indirect),
        0x08 => (Php, Implied),
        0x28 => (Plp, Implied),
        0x48 => (Pha, Implied),
        0x68 => (Pla, Implied),
        0x02 | 0x12 | 0x22 | 0x32 | 0x42 | 0x52 | 0x62 | 0x72 | 0x92 | 0xb2 | 0xd2 | 0xf2 => {
            (Jam, Implied)
        }
        0x03 => (Slo, IndirectX),
        0x07 => (Slo, ZeroPage),
        0x0f => (Slo, Absolute),
        0x13 => (Slo, IndirectY),
        0x17 => (Slo, ZeroPageX),
        0x1b => (Slo, AbsoluteY),
        0x1f => (Slo, AbsoluteX),
        0x23 => (Rla, IndirectX),
        0x27 => (Rla, ZeroPage),
        0x2f => (Rla, Absolute),
        0x33 => (Rla, IndirectY),
        0x37 => (Rla, ZeroPageX),
        0x3b => (Rla, AbsoluteY),
        0x3f => (Rla, AbsoluteX),
        0x43 => (Sre, IndirectX),
        0x47 => (Sre, ZeroPage),
        0x4f => (Sre, Absolute),
        0x53 => (Sre, IndirectY),
        0x57 => (Sre, ZeroPageX),
        0x5b => (Sre, AbsoluteY),
        0x5f => (Sre, AbsoluteX),
        0x63 => (Rra, IndirectX),
        0x67 => (Rra, ZeroPage),
        0x6f => (Rra, Absolute),
        0x73 => (Rra, IndirectY),
        0x77 => (Rra, ZeroPageX),
        0x7b => (Rra, AbsoluteY),
        0x7f => (Rra, AbsoluteX),
        0xc3 => (Dcp, IndirectX),
        0xc7 => (Dcp, ZeroPage),
        0xcf => (Dcp, Absolute),
        0xd3 => (Dcp, IndirectY),
        0xd7 => (Dcp, ZeroPageX),
        0xdb => (Dcp, AbsoluteY),
        0xdf => (Dcp, AbsoluteX),
        0xe3 => (Isc, IndirectX),
        0xe7 => (Isc, ZeroPage),
        0xef => (Isc, Absolute),
        0xf3 => (Isc, IndirectY),
        0xf7 => (Isc, ZeroPageX),
        0xfb => (Isc, AbsoluteY),
        0xff => (Isc, AbsoluteX),
        0x83 => (Sax, IndirectX),
        0x87 => (Sax, ZeroPage),
        0x8f => (Sax, Absolute),
        0x97 => (Sax, ZeroPageY),
        0xa3 => (Lax, IndirectX),
        0xa7 => (Lax, ZeroPage),
        0xaf => (Lax, Absolute),
        0xb3 => (Lax, IndirectY),
        0xb7 => (Lax, ZeroPageY),
        0xbf => (Lax, AbsoluteY),
        0xab => (Lxa, Immediate),
        0x8b => (Ane, Immediate),
        0xbb => (Las, AbsoluteY),
        0x93 => (Ahx, IndirectY),
        0x9f => (Ahx, AbsoluteY),
        0x9b => (Tas, AbsoluteY),
        0x9c => (Shy, AbsoluteX),
        0x9e => (Shx, AbsoluteY),
        0x0b | 0x2b => (Anc, Immediate),
        0x4b => (Alr, Immediate),
        0x6b => (Arr, Immediate),
        0xcb => (Axs, Immediate),
        0xeb => (Sbc, Immediate),
        0x1a | 0x3a | 0x5a | 0x7a | 0xda | 0xfa => (Nop, Implied),
        0x80 | 0x82 | 0x89 | 0xc2 | 0xe2 => (Nop, Immediate),
        0x04 | 0x44 | 0x64 => (Nop, ZeroPage),
        0x14 | 0x34 | 0x54 | 0x74 | 0xd4 | 0xf4 => (Nop, ZeroPageX),
        0x0c => (Nop, Absolute),
        0x1c | 0x3c | 0x5c | 0x7c | 0xdc | 0xfc => (Nop, AbsoluteX),
        0x01 => (Ora, IndirectX),
        0x05 => (Ora, ZeroPage),
        0x09 => (Ora, Immediate),
        0x0d => (Ora, Absolute),
        0x11 => (Ora, IndirectY),
        0x15 => (Ora, ZeroPageX),
        0x19 => (Ora, AbsoluteY),
        0x1d => (Ora, AbsoluteX),
        0x21 => (And, IndirectX),
        0x25 => (And, ZeroPage),
        0x29 => (And, Immediate),
        0x2d => (And, Absolute),
        0x31 => (And, IndirectY),
        0x35 => (And, ZeroPageX),
        0x39 => (And, AbsoluteY),
        0x3d => (And, AbsoluteX),
        0x41 => (Eor, IndirectX),
        0x45 => (Eor, ZeroPage),
        0x49 => (Eor, Immediate),
        0x4d => (Eor, Absolute),
        0x51 => (Eor, IndirectY),
        0x55 => (Eor, ZeroPageX),
        0x59 => (Eor, AbsoluteY),
        0x5d => (Eor, AbsoluteX),
        0x61 => (Adc, IndirectX),
        0x65 => (Adc, ZeroPage),
        0x69 => (Adc, Immediate),
        0x6d => (Adc, Absolute),
        0x71 => (Adc, IndirectY),
        0x75 => (Adc, ZeroPageX),
        0x79 => (Adc, AbsoluteY),
        0x7d => (Adc, AbsoluteX),
        0x81 => (Sta, IndirectX),
        0x85 => (Sta, ZeroPage),
        0x8d => (Sta, Absolute),
        0x91 => (Sta, IndirectY),
        0x95 => (Sta, ZeroPageX),
        0x99 => (Sta, AbsoluteY),
        0x9d => (Sta, AbsoluteX),
        0xa1 => (Lda, IndirectX),
        0xa5 => (Lda, ZeroPage),
        0xa9 => (Lda, Immediate),
        0xad => (Lda, Absolute),
        0xb1 => (Lda, IndirectY),
        0xb5 => (Lda, ZeroPageX),
        0xb9 => (Lda, AbsoluteY),
        0xbd => (Lda, AbsoluteX),
        0xc1 => (Cmp, IndirectX),
        0xc5 => (Cmp, ZeroPage),
        0xc9 => (Cmp, Immediate),
        0xcd => (Cmp, Absolute),
        0xd1 => (Cmp, IndirectY),
        0xd5 => (Cmp, ZeroPageX),
        0xd9 => (Cmp, AbsoluteY),
        0xdd => (Cmp, AbsoluteX),
        0xe1 => (Sbc, IndirectX),
        0xe5 => (Sbc, ZeroPage),
        0xe9 => (Sbc, Immediate),
        0xed => (Sbc, Absolute),
        0xf1 => (Sbc, IndirectY),
        0xf5 => (Sbc, ZeroPageX),
        0xf9 => (Sbc, AbsoluteY),
        0xfd => (Sbc, AbsoluteX),
        0x06 => (Asl, ZeroPage),
        0x0a => (Asl, Accumulator),
        0x0e => (Asl, Absolute),
        0x16 => (Asl, ZeroPageX),
        0x1e => (Asl, AbsoluteX),
        0x26 => (Rol, ZeroPage),
        0x2a => (Rol, Accumulator),
        0x2e => (Rol, Absolute),
        0x36 => (Rol, ZeroPageX),
        0x3e => (Rol, AbsoluteX),
        0x46 => (Lsr, ZeroPage),
        0x4a => (Lsr, Accumulator),
        0x4e => (Lsr, Absolute),
        0x56 => (Lsr, ZeroPageX),
        0x5e => (Lsr, AbsoluteX),
        0x66 => (Ror, ZeroPage),
        0x6a => (Ror, Accumulator),
        0x6e => (Ror, Absolute),
        0x76 => (Ror, ZeroPageX),
        0x7e => (Ror, AbsoluteX),
        0x86 => (Stx, ZeroPage),
        0x8e => (Stx, Absolute),
        0x96 => (Stx, ZeroPageY),
        0xa2 => (Ldx, Immediate),
        0xa6 => (Ldx, ZeroPage),
        0xae => (Ldx, Absolute),
        0xb6 => (Ldx, ZeroPageY),
        0xbe => (Ldx, AbsoluteY),
        0xc6 => (Dec, ZeroPage),
        0xce => (Dec, Absolute),
        0xd6 => (Dec, ZeroPageX),
        0xde => (Dec, AbsoluteX),
        0xe6 => (Inc, ZeroPage),
        0xee => (Inc, Absolute),
        0xf6 => (Inc, ZeroPageX),
        0xfe => (Inc, AbsoluteX),
        0x24 => (Bit, ZeroPage),
        0x2c => (Bit, Absolute),
        0x84 => (Sty, ZeroPage),
        0x8c => (Sty, Absolute),
        0x94 => (Sty, ZeroPageX),
        0xa0 => (Ldy, Immediate),
        0xa4 => (Ldy, ZeroPage),
        0xac => (Ldy, Absolute),
        0xb4 => (Ldy, ZeroPageX),
        0xbc => (Ldy, AbsoluteX),
        0xc0 => (Cpy, Immediate),
        0xc4 => (Cpy, ZeroPage),
        0xcc => (Cpy, Absolute),
        0xe0 => (Cpx, Immediate),
        0xe4 => (Cpx, ZeroPage),
        0xec => (Cpx, Absolute),
        0x10 => (Bpl, Relative),
        0x30 => (Bmi, Relative),
        0x50 => (Bvc, Relative),
        0x70 => (Bvs, Relative),
        0x90 => (Bcc, Relative),
        0xb0 => (Bcs, Relative),
        0xd0 => (Bne, Relative),
        0xf0 => (Beq, Relative),
        0x18 => (Clc, Implied),
        0x38 => (Sec, Implied),
        0x58 => (Cli, Implied),
        0x78 => (Sei, Implied),
        0xb8 => (Clv, Implied),
        0xd8 => (Cld, Implied),
        0xf8 => (Sed, Implied),
        0x88 => (Dey, Implied),
        0x8a => (Txa, Implied),
        0x98 => (Tya, Implied),
        0x9a => (Txs, Implied),
        0xa8 => (Tay, Implied),
        0xaa => (Tax, Implied),
        0xba => (Tsx, Implied),
        0xc8 => (Iny, Implied),
        0xca => (Dex, Implied),
        0xe8 => (Inx, Implied),
        0xea => (Nop, Implied),
    };
    Instruction { op, mode }
}
