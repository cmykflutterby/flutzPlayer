//! NROM machine for the APU scenario programs: our CPU, 2 KB of RAM, 32 KB of PRG ROM and the
//! APU on an `nes_io::CpuBus`. Included with `#[path]`; not a cargo target.
//! Its PPU stand-in models vblank status timing and OAMADDR/OAMDATA only; it does not render.
//! Vblank and NMI timing follow TriCNES (`_local/refs/TriCNES`, `Emulator.cs` `_EmulatorCore`,
//! `_EmulatePPU`, `UpdatePPUIOBus`): PPU dots A, B and C fall at master offsets 0, 4 and 8 of a
//! CPU cycle, after the bus access; the NMI level is sampled at offset 4, after dot A; a `$2002`
//! read selects the PPU through offset 7, so the vblank flag cannot be set during dots A and B;
//! and the PPU leads the first CPU cycle by two dots at power-on.
//!
//! A CPU cycle runs in two halves so a probe can look at the machine between them:
//! `begin_cycle` performs the bus access, `end_cycle` clocks the APU and completes the cycle.
#![allow(dead_code)]

use std::{cell::RefCell, rc::Rc};

use nes_apu::{Apu, RegisterError};
use nes_cpu::{Cpu, CpuStatus, Registers};
use nes_hardware::{
    AudioEventSink, BoundedEventBuffer, BusRead, ClockProfile, CpuBusCycle, CpuPins, CpuRead,
    CpuWrite, DmcFetchCompletion, DmcFetchRequest, MasterTick, NullEventSink, OamDmaRequest,
    ResetKind, TimedAudioEvent, MAX_EVENTS_PER_CPU_CYCLE,
};
use nes_io::{
    dma::{DmaBusAction, DmaUnit},
    CpuBus, CpuBusDevice,
};

struct Ram(Vec<u8>);

impl CpuBusDevice for Ram {
    fn read(&mut self, access: CpuRead) -> BusRead {
        self.peek(access.address)
    }

    fn peek(&self, address: u16) -> BusRead {
        BusRead::full(self.0[usize::from(address) % self.0.len()])
    }

    fn write(&mut self, access: CpuWrite) {
        let index = usize::from(access.address) % self.0.len();
        self.0[index] = access.value;
    }
}

struct Prg(Vec<u8>);

impl CpuBusDevice for Prg {
    fn read(&mut self, access: CpuRead) -> BusRead {
        self.peek(access.address)
    }

    fn peek(&self, address: u16) -> BusRead {
        BusRead::full(self.0[usize::from(address - 0x8000) % self.0.len()])
    }

    fn write(&mut self, _access: CpuWrite) {}
}

/// Sunsoft FME-7 (mapper 69) PRG banking and CPU-cycle IRQ counter per NESdev: command
/// register at `$8000-$9FFF`, parameter at `$A000-$BFFF`, 8 KiB banks at `$8000/$A000/$C000`
/// (commands `$9-$B`), last bank fixed at `$E000`. The counter decrements every CPU cycle while
/// enabled and raises IRQ on `$0000 -> $FFFF`; any command-`$D` write acknowledges it. CHR,
/// `$6000` banking (command `$8`) and 5B audio are not modeled.
pub struct Fme7 {
    prg: Vec<u8>,
    command: u8,
    banks: [u8; 3],
    counter: u16,
    counter_enabled: bool,
    irq_enabled: bool,
    irq: bool,
}

impl Fme7 {
    fn new(prg: Vec<u8>) -> Self {
        Self {
            prg,
            command: 0,
            banks: [0; 3],
            counter: 0,
            counter_enabled: false,
            irq_enabled: false,
            irq: false,
        }
    }

    fn clock_cpu(&mut self) -> bool {
        if self.counter_enabled {
            if self.counter == 0 && self.irq_enabled {
                self.irq = true;
            }
            self.counter = self.counter.wrapping_sub(1);
        }
        self.irq
    }
}

struct Fme7Port(Rc<RefCell<Fme7>>);

impl CpuBusDevice for Fme7Port {
    fn read(&mut self, access: CpuRead) -> BusRead {
        self.peek(access.address)
    }

    fn peek(&self, address: u16) -> BusRead {
        let fme7 = self.0.borrow();
        let bank_count = fme7.prg.len() / 0x2000;
        let bank = match address {
            0x8000..=0x9fff => usize::from(fme7.banks[0]),
            0xa000..=0xbfff => usize::from(fme7.banks[1]),
            0xc000..=0xdfff => usize::from(fme7.banks[2]),
            _ => bank_count - 1,
        } % bank_count;
        BusRead::full(fme7.prg[bank * 0x2000 + usize::from(address & 0x1fff)])
    }

    fn write(&mut self, access: CpuWrite) {
        let fme7 = &mut *self.0.borrow_mut();
        match access.address & 0xe000 {
            0x8000 => fme7.command = access.value & 0x0f,
            0xa000 => match fme7.command {
                command @ 0x9..=0xb => {
                    fme7.banks[usize::from(command - 0x9)] = access.value & 0x3f;
                }
                0xd => {
                    fme7.irq = false;
                    fme7.irq_enabled = access.value & 0x01 != 0;
                    fme7.counter_enabled = access.value & 0x80 != 0;
                }
                0xe => fme7.counter = (fme7.counter & 0xff00) | u16::from(access.value),
                0xf => fme7.counter = (fme7.counter & 0x00ff) | (u16::from(access.value) << 8),
                _ => {}
            },
            _ => {}
        }
    }
}

struct PrgRam(Rc<RefCell<Vec<u8>>>);

impl CpuBusDevice for PrgRam {
    fn read(&mut self, access: CpuRead) -> BusRead {
        self.peek(access.address)
    }

    fn peek(&self, address: u16) -> BusRead {
        BusRead::full(self.0.borrow()[usize::from(address - 0x6000)])
    }

    fn write(&mut self, access: CpuWrite) {
        self.0.borrow_mut()[usize::from(access.address - 0x6000)] = access.value;
    }
}

struct Shared {
    apu: Apu,
    events: BoundedEventBuffer,
    fault: Option<String>,
}

struct ApuPort(Rc<RefCell<Shared>>);

impl CpuBusDevice for ApuPort {
    fn read(&mut self, access: CpuRead) -> BusRead {
        self.0.borrow_mut().apu.cpu_read(access)
    }

    fn peek(&self, address: u16) -> BusRead {
        self.0.borrow().apu.cpu_peek(address)
    }

    fn write(&mut self, access: CpuWrite) {
        let shared = &mut *self.0.borrow_mut();
        match shared.apu.cpu_write(access, &mut shared.events) {
            // `$4014` and `$4016` share the range but belong to other devices.
            Ok(()) | Err(RegisterError::NotApuRegister(_)) => {}
            Err(error) => shared.fault = Some(error.to_string()),
        }
    }
}

#[derive(Default)]
struct OamState {
    requests: u64,
    writes: u64,
    reads: u64,
    first_read: Option<u16>,
    last_read: Option<u16>,
}

struct PpuState {
    control: u8,
    status: bool,
    dot: u32,
    /// A `$2002` read is selecting the PPU; it ends after dot B of the read cycle.
    reading_status: bool,
    oam_address: u8,
    oam: [u8; 256],
}

impl Default for PpuState {
    fn default() -> Self {
        Self {
            control: 0,
            status: false,
            // TriCNES runs two PPU dots (master clocks 4 and 8) before the first CPU cycle.
            dot: 2,
            reading_status: false,
            oam_address: 0,
            oam: [0; 256],
        }
    }
}

impl PpuState {
    fn clock_dot(&mut self) {
        const FRAME_DOTS: u32 = 341 * 262;
        const VBLANK_START: u32 = 341 * 241 + 1;
        const PRE_RENDER_START: u32 = 341 * 261 + 1;

        match self.dot {
            VBLANK_START => self.status = true,
            PRE_RENDER_START => self.status = false,
            _ => {}
        }
        if self.reading_status {
            self.status = false;
        }
        self.dot += 1;
        if self.dot == FRAME_DOTS {
            self.dot = 0;
        }
    }

    /// Runs the CPU cycle's three dots and returns the NMI level sampled between dots A and B.
    fn clock_cpu(&mut self) -> bool {
        self.clock_dot();
        let nmi = self.control & 0x80 != 0 && self.status;
        self.clock_dot();
        self.reading_status = false;
        self.clock_dot();
        nmi
    }
}

struct PpuPort {
    ppu: Rc<RefCell<PpuState>>,
    oam: Rc<RefCell<OamState>>,
}

impl CpuBusDevice for PpuPort {
    fn read(&mut self, access: CpuRead) -> BusRead {
        match access.address & 7 {
            2 => {
                let mut ppu = self.ppu.borrow_mut();
                let status = ppu.status;
                ppu.status = false;
                ppu.reading_status = true;
                BusRead::partial(u8::from(status) << 7, 0x80)
            }
            4 => {
                let ppu = self.ppu.borrow();
                BusRead::full(ppu.oam[usize::from(ppu.oam_address)])
            }
            _ => BusRead::OPEN,
        }
    }

    fn peek(&self, address: u16) -> BusRead {
        match address & 7 {
            2 => BusRead::partial(u8::from(self.ppu.borrow().status) << 7, 0x80),
            4 => {
                let ppu = self.ppu.borrow();
                BusRead::full(ppu.oam[usize::from(ppu.oam_address)])
            }
            _ => BusRead::OPEN,
        }
    }

    fn write(&mut self, access: CpuWrite) {
        match access.address & 7 {
            0 => self.ppu.borrow_mut().control = access.value,
            3 => self.ppu.borrow_mut().oam_address = access.value,
            4 => {
                {
                    let mut ppu = self.ppu.borrow_mut();
                    let index = usize::from(ppu.oam_address);
                    ppu.oam[index] = access.value;
                    ppu.oam_address = ppu.oam_address.wrapping_add(1);
                }
                self.oam.borrow_mut().writes += 1;
            }
            _ => {}
        }
    }
}

pub struct ApuMachine {
    cpu: Cpu,
    bus: CpuBus,
    shared: Rc<RefCell<Shared>>,
    oam: Rc<RefCell<OamState>>,
    ppu: Rc<RefCell<PpuState>>,
    prg_ram: Rc<RefCell<Vec<u8>>>,
    fme7: Option<Rc<RefCell<Fme7>>>,
    fme7_irq: bool,
    dma: DmaUnit,
    cpu_divisor: u64,
    cycle: u64,
    data: Option<u8>,
    dmc_completion: Option<DmcFetchCompletion>,
    cpu_halted: bool,
    cpu_reset_held: bool,
    reset_requested_at: Option<u64>,
    reset_sent: bool,
    soft_reset_this_cycle: bool,
    soft_reset_count: u64,
}

impl ApuMachine {
    /// `rom` is an iNES mapper-0 file with 16 or 32 KB of PRG ROM, or a mapper-69 (FME-7)
    /// file with 32 KB of PRG ROM.
    pub fn new(rom: &[u8], profile: ClockProfile) -> Result<ApuMachine, String> {
        if rom.len() < 16 || &rom[..4] != b"NES\x1a" || rom[6] & 0x04 != 0 {
            return Err("expected a mapper-0 or mapper-69 ROM without a trainer".into());
        }
        let nes2 = rom[7] & 0x0c == 0x08;
        let mapper = u16::from((rom[6] >> 4) | (rom[7] & 0xf0))
            | if nes2 {
                u16::from(rom[8] & 0x0f) << 8
            } else {
                0
            };
        if mapper != 0 && mapper != 69 {
            return Err(format!("expected mapper 0 or 69, found mapper {mapper}"));
        }
        let prg_units = if nes2 {
            if rom[9] & 0x0f == 0x0f {
                return Err("NES 2.0 exponent-encoded PRG sizes are unsupported".into());
            }
            u16::from(rom[4]) | (u16::from(rom[9] & 0x0f) << 8)
        } else {
            u16::from(rom[4])
        };
        let prg_len = usize::from(prg_units) * 0x4000;
        if !matches!(prg_len, 0x4000 | 0x8000) || rom.len() < 16 + prg_len {
            return Err("expected 16 or 32 KB of PRG ROM".into());
        }
        let fme7 = (mapper == 69)
            .then(|| Rc::new(RefCell::new(Fme7::new(rom[16..16 + prg_len].to_vec()))));
        let prg_device: Box<dyn CpuBusDevice> = match &fme7 {
            Some(fme7) => Box::new(Fme7Port(Rc::clone(fme7))),
            None => Box::new(Prg(rom[16..16 + prg_len].to_vec())),
        };
        let mut apu = Apu::new(profile);
        let mut alignment_sink = NullEventSink;
        // Two pre-reset cycles plus the CPU's seven reset cycles place the $4017 write at
        // NESdev's documented nine-cycle boundary before the first instruction.
        for cycle in 0..2 {
            apu.clock_cpu(
                MasterTick(u64::from(profile.cpu_divisor) * cycle),
                &mut alignment_sink,
            )
            .map_err(|error| error.to_string())?;
        }
        let shared = Rc::new(RefCell::new(Shared {
            apu,
            events: BoundedEventBuffer::with_capacity(4 * MAX_EVENTS_PER_CPU_CYCLE),
            fault: None,
        }));
        let oam = Rc::new(RefCell::new(OamState::default()));
        let ppu = Rc::new(RefCell::new(PpuState::default()));
        let prg_ram = Rc::new(RefCell::new(vec![0; 0x2000]));
        {
            let shared = &mut *shared.borrow_mut();
            shared
                .apu
                .publish_snapshots(MasterTick::ZERO, &mut shared.events)
                .map_err(|error| error.to_string())?;
        }
        let mut bus = CpuBus::new();
        bus.map(0x0000..=0x1fff, Box::new(Ram(vec![0; 0x800])))
            .and_then(|_| {
                bus.map(
                    0x2000..=0x3fff,
                    Box::new(PpuPort {
                        ppu: Rc::clone(&ppu),
                        oam: Rc::clone(&oam),
                    }),
                )
            })
            .and_then(|_| bus.map(0x4000..=0x4017, Box::new(ApuPort(Rc::clone(&shared)))))
            .and_then(|_| bus.map(0x6000..=0x7fff, Box::new(PrgRam(Rc::clone(&prg_ram)))))
            .and_then(|_| bus.map(0x8000..=0xffff, prg_device))
            .map_err(|error| error.to_string())?;
        let mut dma = DmaUnit::new(true);
        dma.set_dmc_halt_on_opcode(profile.region == nes_hardware::Region::Pal);
        Ok(ApuMachine {
            cpu: Cpu::new(),
            bus,
            shared,
            oam,
            ppu,
            prg_ram,
            fme7,
            fme7_irq: false,
            dma,
            cpu_divisor: u64::from(profile.cpu_divisor),
            cycle: 0,
            data: None,
            dmc_completion: None,
            cpu_halted: false,
            cpu_reset_held: false,
            reset_requested_at: None,
            reset_sent: false,
            soft_reset_this_cycle: false,
            soft_reset_count: 0,
        })
    }

    /// CPU cycles completed since power-on.
    pub fn cycle(&self) -> u64 {
        self.cycle
    }

    /// FME-7 IRQ output after the last completed cycle; always false for mapper 0.
    pub fn fme7_irq(&self) -> bool {
        self.fme7_irq
    }

    /// Resolved CPU bus value for the in-progress cycle.
    pub fn bus_data(&self) -> Option<u8> {
        self.data
    }

    pub fn oam_write_count(&self) -> u64 {
        self.oam.borrow().writes
    }

    pub fn oam_summary(&self) -> (u64, u64, u64, Option<u16>, Option<u16>) {
        let oam = self.oam.borrow();
        (
            oam.requests,
            oam.reads,
            oam.writes,
            oam.first_read,
            oam.last_read,
        )
    }

    pub fn test_result(&self) -> Option<(u8, String)> {
        let ram = self.prg_ram.borrow();
        (ram[1..4] == [0xde, 0xb0, 0x61]).then(|| {
            let text = ram[4..].split(|&byte| byte == 0).next().unwrap_or(&[]);
            (ram[0], String::from_utf8_lossy(text).into_owned())
        })
    }

    pub fn soft_reset_count(&self) -> u64 {
        self.soft_reset_count
    }

    pub fn queue_dmc_fetch(&mut self, request: DmcFetchRequest) -> Result<(), String> {
        self.dma
            .request_dmc(request)
            .map_err(|error| error.to_string())
    }

    fn tick(&self) -> MasterTick {
        MasterTick(self.cycle * self.cpu_divisor)
    }

    fn read_dma_source(
        &mut self,
        address: u16,
        internal_address: Option<u16>,
        read_source: bool,
    ) -> u8 {
        let internal_value = internal_address.map(|address| {
            self.bus.read(CpuRead {
                address,
                at: self.tick(),
                kind: nes_hardware::CpuAccessKind::DmaRead,
            })
        });
        let source_value = read_source.then(|| {
            self.bus.read(CpuRead {
                address,
                at: self.tick(),
                kind: nes_hardware::CpuAccessKind::DmaRead,
            })
        });
        match internal_address {
            Some(0x4015) => internal_value.expect("$4015 conflict has an internal read"),
            Some(0x4016 | 0x4017) => source_value
                .unwrap_or_else(|| internal_value.unwrap_or_else(|| self.bus.open_bus())),
            _ => source_value.unwrap_or_else(|| self.bus.open_bus()),
        }
    }

    /// Performs the bus access of the next CPU cycle; reset-held cycles have no bus access.
    pub fn begin_cycle(&mut self) -> Result<Option<CpuBusCycle>, String> {
        if self.data.is_some() {
            return Err("begin_cycle called twice".into());
        }
        if !self.shared.borrow().events.can_start_cpu_cycle() {
            return Err("the event buffer was not drained".into());
        }
        self.soft_reset_this_cycle = false;
        let access = self.cpu.next_bus_cycle(self.tick());
        let Some(access) = access else {
            if self.cpu.status() == CpuStatus::ResetHeld {
                self.cpu_reset_held = true;
                self.data = Some(self.bus.open_bus());
                return Ok(None);
            }
            return Err(format!("CPU stopped: {:?}", self.cpu.status()));
        };
        self.cpu_reset_held = false;
        let dma_cycle = self.dma.next_cycle(access)?;
        self.cpu_halted = dma_cycle.cpu_halted;
        let data = match dma_cycle.action {
            DmaBusAction::Cpu => match access {
                CpuBusCycle::Read(read) => self.bus.read(read),
                CpuBusCycle::Write(write) => {
                    self.bus.write(write);
                    write.value
                }
            },
            DmaBusAction::CpuDummyRead { address } => self.bus.read(CpuRead {
                address,
                at: self.tick(),
                kind: nes_hardware::CpuAccessKind::DmaDummy,
            }),
            DmaBusAction::OamRead {
                address,
                internal_address,
                read_source,
            } => {
                let value = self.read_dma_source(address, internal_address, read_source);
                self.dma.complete_oam_read(value)?;
                let mut oam = self.oam.borrow_mut();
                oam.reads += 1;
                oam.first_read.get_or_insert(address);
                oam.last_read = Some(address);
                value
            }
            DmaBusAction::OamWrite { address, value } => {
                self.bus.write(CpuWrite {
                    address,
                    value,
                    at: self.tick(),
                    kind: nes_hardware::CpuAccessKind::DmaWrite,
                });
                value
            }
            DmaBusAction::DmcRead {
                address,
                internal_address,
                read_source,
            } => {
                let value = self.read_dma_source(address, internal_address, read_source);
                if self
                    .dmc_completion
                    .replace(DmcFetchCompletion {
                        address,
                        value,
                        at: self.tick(),
                    })
                    .is_some()
                {
                    return Err("a DMC completion was not delivered before the next fetch".into());
                }
                value
            }
        };
        self.data = Some(data);
        if let CpuBusCycle::Write(write) = access {
            if write.address == 0x4014 {
                self.oam.borrow_mut().requests += 1;
                self.dma
                    .request_oam(OamDmaRequest { page: write.value })
                    .map_err(|error| error.to_string())?;
            }
        }
        self.check_reset_protocol();
        self.fault()?;
        Ok(Some(access))
    }

    fn check_reset_protocol(&mut self) {
        let ram = self.prg_ram.borrow();
        let reset_requested = ram[1..4] == [0xde, 0xb0, 0x61] && ram[0] == 0x81;
        if reset_requested && !self.reset_sent {
            self.reset_requested_at.get_or_insert(self.cycle);
        } else if !reset_requested {
            self.reset_requested_at = None;
            self.reset_sent = false;
        }
        drop(ram);
        self.soft_reset_this_cycle = self
            .reset_requested_at
            .is_some_and(|at| self.cycle >= at + 1_789_773 / 10)
            && !self.reset_sent;
        if self.soft_reset_this_cycle {
            self.reset_sent = true;
        }
    }

    /// Clocks the APU for the cycle, samples the pins and completes the CPU cycle.
    pub fn end_cycle(&mut self) -> Result<(), String> {
        let data = self.data.take().ok_or("end_cycle without begin_cycle")?;
        if self.soft_reset_this_cycle {
            self.shared.borrow_mut().apu.reset(ResetKind::Soft);
            self.soft_reset_count += 1;
        }
        let (irq, dmc_fetch_request, cancel_dmc_dma) = {
            let shared = &mut *self.shared.borrow_mut();
            let result = shared
                .apu
                .clock_cpu(self.tick(), &mut shared.events)
                .map_err(|error| error.to_string())?;
            if let Some(completion) = self.dmc_completion.take() {
                shared
                    .apu
                    .complete_dmc_fetch(completion)
                    .map_err(|error| error.to_string())?;
            }
            if result.cancel_dmc_dma {
                shared.apu.cancel_dmc_fetch();
            }
            (result.irq, result.dmc_fetch_request, result.cancel_dmc_dma)
        };
        if cancel_dmc_dma {
            self.dma.cancel_dmc();
        }
        if let Some(request) = dmc_fetch_request {
            self.dma
                .request_dmc(request)
                .map_err(|error| error.to_string())?;
        }
        // Cartridge IRQ is clocked after the APU, before the CPU samples its pins.
        self.fme7_irq = self
            .fme7
            .as_ref()
            .is_some_and(|fme7| fme7.borrow_mut().clock_cpu());
        let nmi = self.ppu.borrow_mut().clock_cpu();
        self.cpu.sample_pins(CpuPins {
            irq: irq || self.fme7_irq,
            nmi,
            reset: self.soft_reset_this_cycle,
            rdy: !self.cpu_halted,
        });
        if !self.cpu_reset_held {
            self.cpu.complete_bus_cycle(data);
        }
        self.soft_reset_this_cycle = false;
        self.cycle += 1;
        Ok(())
    }

    fn fault(&self) -> Result<(), String> {
        self.shared.borrow_mut().fault.take().map_or(Ok(()), Err)
    }

    pub fn registers(&self) -> Registers {
        self.cpu.registers()
    }

    pub fn with_apu<T>(&self, read: impl FnOnce(&Apu) -> T) -> T {
        read(&self.shared.borrow().apu)
    }

    /// Removes the buffered audio events in order.
    pub fn drain_events(&mut self, mut each: impl FnMut(TimedAudioEvent)) {
        self.shared.borrow_mut().events.drain().for_each(&mut each);
    }
}
