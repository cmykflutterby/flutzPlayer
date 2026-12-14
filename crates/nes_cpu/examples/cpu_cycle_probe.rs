//! Standalone CPU bus-cycle probe; no APU, file-format or audio dependencies.

use nes_cpu::{Cpu, CpuStatus};
use nes_hardware::{CpuAccessKind, CpuBusCycle, CpuPins, MasterTick};

struct Harness {
    cpu: Cpu,
    memory: Vec<u8>,
    trace: Vec<CpuBusCycle>,
}

impl Harness {
    fn new(start: u16, program: &[u8]) -> Self {
        let mut memory = vec![0; 65536];
        let start = usize::from(start);
        memory[start..start + program.len()].copy_from_slice(program);
        memory[0xfffc] = start as u8;
        memory[0xfffd] = (start >> 8) as u8;
        Self {
            cpu: Cpu::new(),
            memory,
            trace: Vec::new(),
        }
    }

    fn cycle(&mut self, pins: CpuPins) -> Result<(), String> {
        let at = MasterTick(self.trace.len() as u64 * 12);
        let access = self
            .cpu
            .next_bus_cycle(at)
            .ok_or_else(|| format!("CPU stopped: {:?}", self.cpu.status()))?;
        self.trace.push(access);
        let data = match access {
            CpuBusCycle::Read(read) => self.memory[usize::from(read.address)],
            CpuBusCycle::Write(write) => {
                self.memory[usize::from(write.address)] = write.value;
                write.value
            }
        };
        self.cpu.sample_pins(pins);
        self.cpu.complete_bus_cycle(data);
        Ok(())
    }

    fn run_until_stop(&mut self, max_cycles: usize) -> Result<(), String> {
        for _ in 0..max_cycles {
            if self.cpu.status() != CpuStatus::Running {
                return Ok(());
            }
            self.cycle(CpuPins::default())?;
        }
        Err("CPU did not stop within the cycle budget".to_owned())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let program = [
        0xa2, 0x01, // LDX #1
        0xbd, 0xff, 0x20, // LDA $20ff,X (page crossing)
        0x8d, 0x00, 0x30, // STA $3000
        0xe6, 0x30, // INC $30
        0xf8, // SED
        0x18, // CLC
        0x69, 0x01, // ADC #1 (NES ignores decimal mode)
        0xc9, 0x80, // CMP #$80
        0xf0, 0x02, // BEQ skips LDA
        0xa9, 0x00, // LDA #0
        0xea, // NOP
        0x02, // JAM stops the run
    ];
    let mut h = Harness::new(0xc000, &program);
    h.memory[0x2100] = 0x7f;
    h.memory[0x0030] = 0xff;
    for _ in 0..7 {
        h.cycle(CpuPins::default())?;
    }
    let reset_addresses: Vec<_> = h.trace.iter().map(CpuBusCycle::address).collect();
    assert_eq!(reset_addresses, [0, 0, 0x100, 0x1ff, 0x1fe, 0xfffc, 0xfffd]);
    assert_eq!(h.cpu.registers().pc, 0xc000);
    assert_eq!(h.cpu.registers().sp, 0xfd);

    let mut held = Harness::new(0x8000, &[0xea]);
    held.memory[0xfffc] = 0x34;
    held.memory[0xfffd] = 0x12;
    held.cpu.sample_pins(CpuPins {
        reset: true,
        ..CpuPins::default()
    });
    let checkpoint = held.cpu.checkpoint();
    for _ in 0..12 {
        assert_eq!(held.cpu.status(), CpuStatus::ResetHeld);
        assert!(held.cpu.next_bus_cycle(MasterTick::ZERO).is_none());
        held.cpu.sample_pins(CpuPins {
            reset: true,
            rdy: false,
            ..CpuPins::default()
        });
    }
    held.cpu.restore(&checkpoint);
    held.cpu.sample_pins(CpuPins::default());
    for _ in 0..7 {
        held.cycle(CpuPins::default())?;
    }
    assert_eq!(held.cpu.registers().pc, 0x1234);
    assert_eq!(held.cpu.registers().sp, 0xfd);
    assert!(held.trace.iter().all(CpuBusCycle::is_read));

    let mut jam = Harness::new(0x8000, &[0x02]);
    for _ in 0..8 {
        jam.cycle(CpuPins::default())?;
    }
    assert_eq!(jam.cpu.status(), CpuStatus::Jammed);
    jam.memory[0xfffc] = 0;
    jam.memory[0xfffd] = 0x90;
    jam.cycle(CpuPins {
        reset: true,
        rdy: false,
        ..CpuPins::default()
    })?;
    assert_eq!(jam.cpu.status(), CpuStatus::ResetHeld);
    assert!(jam.cpu.next_bus_cycle(MasterTick::ZERO).is_none());
    jam.cpu.sample_pins(CpuPins::default());
    for _ in 0..7 {
        jam.cycle(CpuPins::default())?;
    }
    assert_eq!(jam.cpu.registers().pc, 0x9000);
    assert_eq!(jam.cpu.registers().sp, 0xfa);

    let mut during_write = Harness::new(0x8000, &[0xa9, 0x55, 0x85, 0x20]);
    for _ in 0..11 {
        during_write.cycle(CpuPins::default())?;
    }
    during_write.cycle(CpuPins {
        reset: true,
        ..CpuPins::default()
    })?;
    assert_eq!(during_write.memory[0x20], 0x55);
    assert_eq!(during_write.cpu.status(), CpuStatus::ResetHeld);
    during_write.cpu.sample_pins(CpuPins::default());
    for _ in 0..7 {
        during_write.cycle(CpuPins::default())?;
    }
    assert_eq!(during_write.cpu.registers().pc, 0x8000);
    assert_eq!(during_write.memory[0x20], 0x55);

    let before = h.cpu.checkpoint();
    h.cycle(CpuPins {
        rdy: false,
        ..CpuPins::default()
    })?;
    assert_eq!(
        h.cpu.next_bus_cycle(MasterTick(96)).unwrap().address(),
        0xc000
    );
    h.cpu.restore(&before);
    h.run_until_stop(100)?;
    assert_eq!(h.cpu.status(), CpuStatus::Jammed);
    assert_eq!(h.cpu.registers().pc, 0xc016);
    assert_eq!(h.cpu.registers().a, 0x80);
    assert_eq!(h.memory[0x3000], 0x7f);
    assert_eq!(h.memory[0x30], 0);

    let trace: Vec<_> = h
        .trace
        .iter()
        .map(|cycle| match cycle {
            CpuBusCycle::Read(r) => (r.address, r.kind, None),
            CpuBusCycle::Write(w) => (w.address, w.kind, Some(w.value)),
        })
        .collect();
    assert!(trace.windows(2).any(|w| w
        == [
            (0x2000, CpuAccessKind::Dummy, None),
            (0x2100, CpuAccessKind::Data, None),
        ]));
    assert!(trace.windows(3).any(|w| w
        == [
            (0x0030, CpuAccessKind::Data, None),
            (0x0030, CpuAccessKind::Dummy, Some(0xff)),
            (0x0030, CpuAccessKind::Data, Some(0x00)),
        ]));

    let mut interrupt = Harness::new(0x8000, &[0xea, 0xea]);
    interrupt.memory[0xfffa] = 0x34;
    interrupt.memory[0xfffb] = 0x12;
    for _ in 0..7 {
        interrupt.cycle(CpuPins::default())?;
    }
    interrupt.cycle(CpuPins {
        nmi: true,
        rdy: false,
        ..CpuPins::default()
    })?;
    interrupt.cycle(CpuPins::default())?;
    interrupt.cycle(CpuPins::default())?;
    for _ in 0..7 {
        interrupt.cycle(CpuPins::default())?;
    }
    assert_eq!(interrupt.cpu.registers().pc, 0x1234);
    assert_eq!(&interrupt.memory[0x1fb..=0x1fd], &[0x24, 0x01, 0x80]);

    let mut stalled_nmi = Harness::new(0x8000, &[0xea, 0xea]);
    stalled_nmi.memory[0xfffa] = 0x34;
    stalled_nmi.memory[0xfffb] = 0x12;
    for _ in 0..8 {
        stalled_nmi.cycle(CpuPins::default())?;
    }
    for nmi in [false, true, false, false] {
        stalled_nmi.cycle(CpuPins {
            nmi,
            rdy: false,
            ..CpuPins::default()
        })?;
    }
    assert!(stalled_nmi.trace[8..12]
        .iter()
        .all(|cycle| matches!(cycle, CpuBusCycle::Read(read) if read.address == 0x8001)));
    let pending = stalled_nmi.cpu.checkpoint();
    for _ in 0..8 {
        stalled_nmi.cycle(CpuPins::default())?;
    }
    assert_eq!(stalled_nmi.cpu.registers().pc, 0x1234);
    assert_eq!(&stalled_nmi.memory[0x1fb..=0x1fd], &[0x24, 0x01, 0x80]);
    let completed = stalled_nmi.cpu.checkpoint();
    stalled_nmi.cpu.restore(&pending);
    for _ in 0..8 {
        stalled_nmi.cycle(CpuPins::default())?;
    }
    assert_eq!(stalled_nmi.cpu.checkpoint(), completed);

    let mut irq = Harness::new(0x8000, &[0x58, 0xea, 0xea]);
    irq.memory[0xfffe] = 0x00;
    irq.memory[0xffff] = 0x90;
    for _ in 0..7 {
        irq.cycle(CpuPins::default())?;
    }
    let irq_pins = CpuPins {
        irq: true,
        ..CpuPins::default()
    };
    for _ in 0..4 {
        irq.cycle(irq_pins)?;
    }
    assert_eq!(
        irq.cpu.registers().pc,
        0x8002,
        "CLI must delay IRQ through the next instruction"
    );
    for _ in 0..7 {
        irq.cycle(irq_pins)?;
    }
    assert_eq!(irq.cpu.registers().pc, 0x9000);
    assert_eq!(&irq.memory[0x1fc..=0x1fd], &[0x02, 0x80]);

    let mut cli_sei = Harness::new(0x8000, &[0x58, 0x78, 0xea]);
    cli_sei.memory[0xfffe] = 0;
    cli_sei.memory[0xffff] = 0x90;
    for _ in 0..7 {
        cli_sei.cycle(CpuPins::default())?;
    }
    for _ in 0..11 {
        cli_sei.cycle(irq_pins)?;
    }
    assert_eq!(cli_sei.cpu.registers().pc, 0x9000);
    assert_eq!(&cli_sei.memory[0x1fb..=0x1fd], &[0x24, 0x02, 0x80]);

    let mut plp_sei = Harness::new(0x8000, &[0x28, 0x78, 0xea]);
    plp_sei.memory[0x1fe] = 0x20;
    plp_sei.memory[0xfffe] = 0;
    plp_sei.memory[0xffff] = 0x90;
    for _ in 0..7 {
        plp_sei.cycle(CpuPins::default())?;
    }
    for _ in 0..13 {
        plp_sei.cycle(irq_pins)?;
    }
    assert_eq!(plp_sei.cpu.registers().pc, 0x9000);
    assert_eq!(&plp_sei.memory[0x1fc..=0x1fe], &[0x24, 0x02, 0x80]);

    let mut rti_irq = Harness::new(0x8000, &[0x40]);
    rti_irq.memory[0x1fe] = 0x20;
    rti_irq.memory[0x1ff] = 0;
    rti_irq.memory[0x100] = 0x90;
    rti_irq.memory[0xfffe] = 0;
    rti_irq.memory[0xffff] = 0xa0;
    for _ in 0..7 {
        rti_irq.cycle(CpuPins::default())?;
    }
    for _ in 0..13 {
        rti_irq.cycle(irq_pins)?;
    }
    assert_eq!(rti_irq.cpu.registers().pc, 0xa000);
    assert_eq!(rti_irq.memory[0x100], 0x90);
    assert_eq!(rti_irq.memory[0x1ff], 0);
    assert_eq!(rti_irq.memory[0x1fe], 0x20);

    for crossing in [false, true] {
        let start = if crossing { 0x80fb } else { 0x8000 };
        let mut branch = Harness::new(start, &[0x58, 0xea, 0xd0, u8::from(crossing), 0xea]);
        branch.memory[0xfffe] = 0;
        branch.memory[0xffff] = 0x90;
        branch.memory[0x8100] = 0xea;
        for _ in 0..11 {
            branch.cycle(CpuPins::default())?;
        }
        branch.cycle(CpuPins::default())?;
        branch.cycle(CpuPins::default())?;
        branch.cycle(irq_pins)?;
        if crossing {
            branch.cycle(irq_pins)?;
            assert!(matches!(
                branch.trace[14],
                CpuBusCycle::Read(read)
                    if read.address == 0x8000 && read.kind == CpuAccessKind::Dummy
            ));
        } else {
            branch.cycle(irq_pins)?;
            branch.cycle(irq_pins)?;
        }
        for _ in 0..7 {
            branch.cycle(irq_pins)?;
        }
        assert_eq!(branch.cpu.registers().pc, 0x9000);
        let return_pc = u16::from_le_bytes([branch.memory[0x1fc], branch.memory[0x1fd]]);
        assert_eq!(return_pc, if crossing { 0x8100 } else { 0x8005 });
    }

    for (nmi_cycle, expected_vector) in [(3, 0x9000), (4, 0xa000)] {
        let mut brk = Harness::new(0x8000, &[0x00, 0xea]);
        brk.memory[0xfffa] = 0x00;
        brk.memory[0xfffb] = 0x90;
        brk.memory[0xfffe] = 0x00;
        brk.memory[0xffff] = 0xa0;
        brk.memory[0xa000] = 0xea;
        for _ in 0..7 {
            brk.cycle(CpuPins::default())?;
        }
        for cycle in 0..7 {
            brk.cycle(CpuPins {
                nmi: cycle >= nmi_cycle,
                ..CpuPins::default()
            })?;
        }
        assert_eq!(brk.cpu.registers().pc, expected_vector);
        assert_eq!(&brk.memory[0x1fb..=0x1fd], &[0x34, 0x02, 0x80]);
        if nmi_cycle == 4 {
            for _ in 0..9 {
                brk.cycle(CpuPins {
                    nmi: true,
                    ..CpuPins::default()
                })?;
            }
            assert_eq!(
                brk.cpu.registers().pc,
                0x9000,
                "late NMI must remain pending"
            );
        }
    }

    for opcode in [0x93, 0x9b, 0x9c, 0x9e, 0x9f] {
        for crossing in [false, true] {
            for stall_cycle in ["none", "operand", "dummy"] {
                let low = if crossing { 0xf8 } else { 0x10 };
                let mut program = vec![0xa9, 0x0f, 0xa2, 0x0f, 0xa0, 0x0f, opcode];
                if opcode == 0x93 {
                    program.push(0x80);
                } else {
                    program.extend_from_slice(&[low, 0x12]);
                }
                program.push(0x02);
                let mut store = Harness::new(0x8000, &program);
                store.memory[0x80..=0x81].copy_from_slice(&[low, 0x12]);
                let address = if crossing { 0x0307 } else { 0x121f };
                store.memory[address] = 0xa5;
                store.memory[0x1307] = 0x5a;

                let before_dummy = 7 + 6 + if opcode == 0x93 { 4 } else { 3 };
                for _ in 0..before_dummy - 1 {
                    store.cycle(CpuPins::default())?;
                }
                if stall_cycle == "operand" {
                    store.cycle(CpuPins {
                        rdy: false,
                        ..CpuPins::default()
                    })?;
                }
                store.cycle(CpuPins::default())?;
                let dummy_address = if crossing { 0x1207 } else { 0x121f };
                if stall_cycle == "dummy" {
                    for _ in 0..2 {
                        store.cycle(CpuPins {
                            rdy: false,
                            ..CpuPins::default()
                        })?;
                        assert!(matches!(
                            store.trace.last(),
                            Some(CpuBusCycle::Read(read))
                                if read.address == dummy_address
                                    && read.kind == CpuAccessKind::Dummy
                        ));
                    }
                }
                store.cycle(CpuPins::default())?;
                store.cycle(CpuPins {
                    rdy: false,
                    ..CpuPins::default()
                })?;
                let expected = if stall_cycle == "dummy" { 0x0f } else { 0x03 };
                assert_eq!(
                    store.memory[address], expected,
                    "opcode ${opcode:02X}, crossing {crossing}, stall {stall_cycle}"
                );
                if crossing {
                    assert_eq!(store.memory[0x1307], 0x5a);
                }
                let next_pc = if opcode == 0x93 { 0x8008 } else { 0x8009 };
                assert!(
                    matches!(
                        store.cpu.next_bus_cycle(MasterTick::ZERO),
                        Some(CpuBusCycle::Read(read))
                            if read.address == next_pc && read.kind == CpuAccessKind::OpcodeFetch
                    ),
                    "RDY must not hold writes"
                );
                assert_eq!(
                    store.cpu.registers().sp,
                    if opcode == 0x9b { 0x0f } else { 0xfd }
                );
            }
        }
    }
    let mut consecutive = Harness::new(
        0x8000,
        &[
            0xa2, 0x0f, 0xa0, 0x01, 0x9e, 0xff, 0x12, 0x9e, 0xfe, 0x12, 0x02,
        ],
    );
    for _ in 0..(7 + 2 + 2 + 3) {
        consecutive.cycle(CpuPins::default())?;
    }
    consecutive.cycle(CpuPins {
        rdy: false,
        ..CpuPins::default()
    })?;
    for _ in 0..7 {
        consecutive.cycle(CpuPins::default())?;
    }
    assert_eq!(consecutive.memory[0x0300], 0x0f);
    assert_eq!(consecutive.memory[0x12ff], 0x03);
    println!("PASS: held reset, JAM recovery, stalls, checkpoints, bus timing, decimal-disabled ADC, interrupts and 31 indexed-store RDY cases");
    Ok(())
}
