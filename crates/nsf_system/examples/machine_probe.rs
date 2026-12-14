//! External integration probe for NSF memory loading and startup profiles.

use nes_apu::Apu;
use nes_cpu::CpuStatus;
use nes_hardware::{
    AudioEventPayload, AudioEventSink, AudioSinkError, BoundedEventBuffer, BusRead, ChipId,
    ClockProfile, CpuAccessKind, CpuBusCycle, CpuWrite, DeadlineSchedule, DmcDmaPhase, MasterTick,
    NullEventSink, Region, StateHash, TimedAudioEvent, MAX_EVENTS_PER_CPU_CYCLE,
};
use nes_io::dma::DmaBusAction;
use nsf_format::{parse, NsfFile};
use nsf_system::{
    ExecutionBudget, MachineError, NsfMachine, NsfMemory, PlayerRoutine, RunReport, StartupProfile,
    StopReason,
};
use std::{
    collections::hash_map::DefaultHasher,
    env, fs,
    hash::Hasher,
    path::{Path, PathBuf},
    process::ExitCode,
};

const EXAMPLES: [&str; 7] = [
    "Dr. Mario (1990-07-27)(Nintendo R&D1)(Nintendo).nsf",
    "Mega Man 2 [RockMan 2 - Dr. Wily no Nazo] (1988-12-24)(Capcom).nsf",
    "Teenage Mutant Ninja Turtles [Gekikame Ninja Den] (1989-05-12)(Konami).nsf",
    "Teenage Mutant Ninja Turtles II - The Arcade Game [Teenage Mutant Ninja Turtles] (1990-12-07)(Konami).nsf",
    "Teenage Mutant Ninja Turtles III - The Manhattan Project [Teenage Mutant Ninja Turtles II - The Manhattan Project] (1991-12-13)(Konami).nsf",
    "Tetris (1989-11)(Nintendo R&D1)(Nintendo).nsf",
    "The Adventures Of Bayou Billy (SFX).nsf",
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn image(root: &Path, name: &str) -> Vec<u8> {
    fs::read(root.join("_local").join("nsf-examples").join(name))
        .unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn at_fixture(root: &Path, name: &str) -> Vec<u8> {
    fs::read(root.join("_local").join("nsf-tests").join("at").join(name))
        .unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn byte(read: BusRead) -> u8 {
    read.resolve(0)
}

fn access(address: u16, value: u8, at: MasterTick) -> CpuWrite {
    CpuWrite {
        address,
        value,
        at,
        kind: CpuAccessKind::Data,
    }
}

fn check_flat_and_banked(root: &Path) -> usize {
    let mut cases = 0;
    for name in EXAMPLES {
        let bytes = image(root, name);
        let file = parse(&bytes).expect(name);
        let mut memory = NsfMemory::load(&file).expect("valid memory layout");
        let header = file.header();
        let program = file.program();
        if file.features().banked {
            let banks = header.banks.expect("banked flag");
            let pad = usize::from(header.load_address & 0x0fff);
            let bank_count = (pad + program.len()).div_ceil(0x1000).max(1);
            let first_bank_slot = banks
                .iter()
                .position(|&bank| bank == 0)
                .expect("the fixture maps its first program bank");
            let first_byte_address = 0x8000 + first_bank_slot as u16 * 0x1000 + pad as u16;
            assert_eq!(
                byte(memory.peek(first_byte_address)),
                program[0],
                "{name}: first program bank mapping"
            );
            for (slot, &bank) in banks.iter().enumerate() {
                let bank = usize::from(bank);
                for offset in [0, 0x0fff] {
                    let physical = bank * 0x1000 + offset;
                    let expected = if physical >= bank_count * 0x1000 {
                        BusRead::OPEN
                    } else if (pad..pad + program.len()).contains(&physical) {
                        BusRead::full(program[physical - pad])
                    } else {
                        BusRead::full(0)
                    };
                    assert_eq!(
                        memory.peek(0x8000 + (slot as u16) * 0x1000 + offset as u16),
                        expected,
                        "{name}: bank slot {slot} offset {offset:#x}"
                    );
                }
            }
        } else {
            assert_eq!(
                byte(memory.peek(header.load_address)),
                program[0],
                "{name}: first program byte at load address"
            );
            for offset in [0, program.len() / 2, program.len() - 1] {
                let address = usize::from(header.load_address) + offset;
                assert_eq!(
                    byte(memory.peek(address as u16)),
                    program[offset],
                    "{name}: flat image offset {offset}"
                );
            }
            assert_eq!(memory.peek(0x6000), BusRead::full(0), "{name}: initial RAM");
            assert_eq!(
                memory.peek(0x7fff),
                BusRead::full(0),
                "{name}: final RAM byte"
            );
        }
        memory.write(access(0x0001, 0x5a, MasterTick::ZERO));
        assert_eq!(
            memory.peek(0x0801),
            BusRead::full(0x5a),
            "{name}: RAM mirror"
        );
        assert_eq!(memory.peek(0x1fff), BusRead::full(0), "{name}: RAM end");
        assert_eq!(
            memory.peek(0x2000),
            BusRead::OPEN,
            "{name}: PPU range is unmapped"
        );
        assert_eq!(
            memory.peek(0x4000),
            BusRead::OPEN,
            "{name}: APU is hosted separately"
        );
        cases += 1;
    }
    cases
}

fn synthetic(bits: u8) -> NsfFile<'static> {
    synthetic_with_program(bits, &[])
}

fn synthetic_with_program(bits: u8, program: &[u8]) -> NsfFile<'static> {
    synthetic_image(1, bits, 0, 0x8000, 0x8000, program)
}

fn synthetic_nsf2(
    flags: u8,
    init_address: u16,
    play_address: u16,
    program: &[u8],
) -> NsfFile<'static> {
    synthetic_image(2, 0, flags, init_address, play_address, program)
}

fn synthetic_image(
    version: u8,
    expansion_bits: u8,
    nsf2_flags: u8,
    init_address: u16,
    play_address: u16,
    program: &[u8],
) -> NsfFile<'static> {
    assert!(program.len() <= 0x8000, "program fits synthetic PRG");
    let mut bytes = vec![0; 128 + 0x8000];
    bytes[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    bytes[5] = version;
    bytes[8..14].copy_from_slice(&[
        0x00,
        0x80,
        init_address as u8,
        (init_address >> 8) as u8,
        play_address as u8,
        (play_address >> 8) as u8,
    ]);
    bytes[123] = expansion_bits;
    bytes[124] = nsf2_flags;
    bytes[128..].fill(0xa5);
    bytes[128..128 + program.len()].copy_from_slice(program);
    parse(Box::leak(bytes.into_boxed_slice())).expect("synthetic NSF")
}

fn check_sidestep_report() -> usize {
    let expected: Vec<_> = [
        (ChipId::Vrc6, 0, 0x9000, 0xa5),
        (ChipId::Vrc7, 1, 0x9010, 0xa5),
        (ChipId::Fds, 2, 0x4020, 0),
        (ChipId::Mmc5, 3, 0x5000, 0),
        (ChipId::N163, 4, 0x4800, 0),
        (ChipId::S5b, 5, 0xc000, 0xa5),
    ]
    .into_iter()
    .filter(|(chip, _, _, _)| !(cfg!(feature = "vrc6") && *chip == ChipId::Vrc6))
    .collect();
    let all_chips = synthetic(0x7f);
    let report = NsfMemory::load(&all_chips)
        .expect("all-chip NSF")
        .sidestep_report()
        .clone();
    assert_eq!(report.unknown_expansion_bits, 0x40);
    assert_eq!(
        report.chips.len(),
        expected.len(),
        "one report per requested chip"
    );
    for (entry, (chip, _, _, _)) in report.chips.iter().zip(expected.iter().copied()) {
        assert_eq!(entry.chip, chip);
        assert!(!entry.ranges.is_empty());
    }
    for (chip, bit, address, value) in expected {
        let file = synthetic(1 << bit);
        let mut memory = NsfMemory::load(&file).expect("single-chip NSF layout");
        assert_eq!(memory.sidestep_report().chips.len(), 1);
        assert_eq!(memory.sidestep_report().chips[0].chip, chip);
        let before = memory.peek(address);
        assert_eq!(byte(before), value, "{chip}: pre-write read behavior");
        memory.write(access(address, 0x11, MasterTick::ZERO));
        assert_eq!(
            memory.peek(address),
            before,
            "{chip}: sidestepped write changed memory"
        );
    }
    1
}

fn check_fds_memory(root: &Path) -> usize {
    let name =
        "Zelda no Densetsu - The Hyrule Fantasy (FDS)(1986-02-21)(Nintendo EAD)(Nintendo).nsf";
    let bytes = fs::read(root.join("_local").join("nsf-tests").join("jw").join(name))
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    let file = parse(&bytes).expect("FDS NSF");
    let memory = NsfMemory::load(&file).expect("FDS memory layout");
    assert_eq!(
        byte(memory.peek(file.header().load_address)),
        file.program()[0],
        "FDS program mapped through initial FDS bank"
    );
    assert_eq!(
        memory.peek(0x6000).driven,
        0xff,
        "FDS bank 6 is mapped into $6000"
    );
    assert_eq!(
        memory.peek(0x7000).driven,
        0xff,
        "FDS bank 7 is mapped into $7000"
    );
    assert!(memory
        .sidestep_report()
        .chips
        .iter()
        .any(|entry| entry.chip == ChipId::Fds));
    1
}

fn check_startup(root: &Path) -> usize {
    let name = EXAMPLES[1];
    let bytes = image(root, name);
    let file = parse(&bytes).expect("banked example");
    let mut memory = NsfMemory::load(&file).expect("banked memory");
    let mut apu = Apu::new(ClockProfile::ntsc());
    let mut events = BoundedEventBuffer::with_capacity(4096);

    for region in [Region::Ntsc, Region::Pal] {
        let profile = StartupProfile::new(&file, region);
        let writes = profile.writes();
        assert_eq!(profile.clock, ClockProfile::for_region(region));
        assert_eq!(writes.len(), 31);
        assert_eq!(writes[0].access.address, 0x4000);
        assert_eq!(writes[19].access.address, 0x4013);
        assert_eq!(
            writes[0..20]
                .iter()
                .map(|write| write.access.value)
                .collect::<Vec<_>>(),
            vec![0; 20]
        );
        assert_eq!(
            [
                (writes[20].access.address, writes[20].access.value),
                (writes[21].access.address, writes[21].access.value),
                (writes[22].access.address, writes[22].access.value),
            ],
            [(0x4015, 0), (0x4015, 0x0f), (0x4017, 0x40)]
        );
        assert_eq!(writes[23].access.address, 0x5ff8);
        assert_eq!(writes[30].access.address, 0x5fff);
        for (cycle, write) in writes.iter().enumerate() {
            assert_eq!(write.cpu_cycle, cycle as u64);
            assert_eq!(
                write.access.at,
                MasterTick(cycle as u64 * u64::from(profile.clock.cpu_divisor))
            );
            assert_eq!(write.access.kind, CpuAccessKind::Data);
        }
        assert_eq!(
            profile.entry.registers,
            nes_cpu::Registers {
                pc: file.header().init_address,
                a: file.header().starting_song,
                x: u8::from(region == Region::Pal),
                y: 0,
                sp: 0xfd,
                p: 0x26,
            }
        );
        memory.write(access(0x0002, 0x99, MasterTick::ZERO));
        profile
            .apply(&file, &mut memory, &mut apu, &mut events)
            .expect("apply complete startup profile");
        assert_eq!(
            memory.peek(0x0002),
            BusRead::full(0),
            "track reload clears RAM"
        );
        assert_eq!(memory.peek(0x0802), BusRead::full(0), "RAM mirror cleared");
        for (slot, &bank) in file
            .header()
            .banks
            .expect("banked header")
            .iter()
            .enumerate()
        {
            assert_eq!(
                memory.peek(0x5ff8 + slot as u16),
                BusRead::full(bank),
                "startup bank register {slot}"
            );
        }
        assert!(!apu.frame().five_step_mode);
        assert!(!apu.frame().irq_enabled);
        assert_eq!(apu.cpu_peek(0x4015).value & 0x0f, 0);
    }

    let fds_name =
        "Zelda no Densetsu - The Hyrule Fantasy (FDS)(1986-02-21)(Nintendo EAD)(Nintendo).nsf";
    let fds_bytes = fs::read(
        root.join("_local")
            .join("nsf-tests")
            .join("jw")
            .join(fds_name),
    )
    .unwrap_or_else(|error| panic!("{fds_name}: {error}"));
    let fds = parse(&fds_bytes).expect("FDS NSF");
    let profile = StartupProfile::new(&fds, Region::Ntsc);
    let deferred = profile.deferred_fds_writes.expect("FDS deferred profile");
    assert_eq!(
        deferred.map(|write| (write.address, write.value)),
        [(0x4023, 0), (0x4023, 0x83), (0x4080, 0x80), (0x408a, 0xe8)]
    );
    assert!(profile
        .writes()
        .iter()
        .all(|write| { !matches!(write.access.address, 0x4023 | 0x4080 | 0x408a) }));
    2
}

fn program_fixture(program: &[u8]) -> NsfFile<'static> {
    let mut bytes = vec![0; 128 + 0x8000];
    bytes[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    bytes[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x00, 0x80]);
    bytes[128..128 + program.len()].copy_from_slice(program);
    bytes[128 + 0x4000] = 0xa5;
    bytes[128 + 0x7ffc..128 + 0x7ffe].copy_from_slice(&[0x00, 0x80]);
    parse(Box::leak(bytes.into_boxed_slice())).expect("machine clock NSF")
}

fn player_fixture(program: &[u8], songs: u8, starting_song: u8) -> NsfFile<'static> {
    let mut bytes = vec![0; 128 + 0x8000];
    bytes[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    bytes[6] = songs;
    bytes[7] = starting_song + 1;
    bytes[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x01, 0x80]);
    bytes[128..128 + program.len()].copy_from_slice(program);
    parse(Box::leak(bytes.into_boxed_slice())).expect("player ABI NSF")
}

fn player_fixture_with_rate(program: &[u8], period_us: u16, region: Region) -> NsfFile<'static> {
    let mut bytes = vec![0; 128 + 0x8000];
    bytes[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    bytes[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x01, 0x80]);
    let (rate_offset, region_byte) = match region {
        Region::Ntsc => (0x6e, 0),
        Region::Pal => (0x78, 1),
    };
    bytes[rate_offset..rate_offset + 2].copy_from_slice(&period_us.to_le_bytes());
    bytes[0x7a] = region_byte;
    bytes[128..128 + program.len()].copy_from_slice(program);
    parse(Box::leak(bytes.into_boxed_slice())).expect("timed player NSF")
}

fn clock_fixture() -> NsfFile<'static> {
    program_fixture(&[
        0xa9, 0x3f, 0x8d, 0x00, 0x40, 0xa9, 0x08, 0x8d, 0x03, 0x40, 0x4c, 0x0a, 0x80,
    ])
}

fn dmc_fixture(odd_cycle_prefix: bool) -> NsfFile<'static> {
    let mut program = Vec::new();
    if odd_cycle_prefix {
        program.extend_from_slice(&[0x24, 0x00]);
    }
    program.extend_from_slice(&[
        0xa9, 0x0f, 0x8d, 0x10, 0x40, 0xa9, 0x00, 0x8d, 0x12, 0x40, 0xa9, 0x00, 0x8d, 0x13, 0x40,
        0xa9, 0x10, 0x8d, 0x15, 0x40,
    ]);
    if odd_cycle_prefix {
        program.push(0x48);
    }
    let loop_address = 0x8000 + program.len() as u16;
    program.extend_from_slice(&[0x4c, loop_address as u8, (loop_address >> 8) as u8]);
    program_fixture(&program)
}

fn oam_fixture(odd_cycle_prefix: bool) -> NsfFile<'static> {
    let mut program = Vec::new();
    if odd_cycle_prefix {
        program.extend_from_slice(&[0x24, 0x00]);
    }
    program.extend_from_slice(&[0xa9, 0x02, 0x8d, 0x14, 0x40]);
    let loop_address = 0x8000 + program.len() as u16;
    program.extend_from_slice(&[0x4c, loop_address as u8, (loop_address >> 8) as u8]);
    program_fixture(&program)
}

fn check_machine_clocking() -> usize {
    let file = clock_fixture();
    let mut machine = NsfMachine::new(&file, Region::Ntsc).expect("machine construction");
    let mut events = BoundedEventBuffer::with_capacity(4096);
    let mut apu_write_ticks = Vec::new();
    for _ in 0..32 {
        let cycle = machine
            .clock_cpu_cycle(&mut events)
            .expect("one machine CPU cycle");
        assert_eq!(
            cycle.at,
            machine.clock_profile().cpu_cycle_start(cycle.cpu_cycle)
        );
        if matches!(cycle.cpu_bus_cycle, Some(CpuBusCycle::Write(write)) if matches!(write.address, 0x4000 | 0x4003))
        {
            apu_write_ticks.push(cycle.at);
        }
        assert_eq!(machine.cpu_cycles(), machine.apu_cycles());
    }
    assert_eq!(apu_write_ticks.len(), 2, "both APU writes were executed");
    for write_tick in apu_write_ticks {
        assert!(
            events.as_slice().iter().any(|event| event.at == write_tick),
            "an APU event must use its register write's bus-cycle start timestamp"
        );
    }

    for region in [Region::Ntsc, Region::Pal] {
        let file = clock_fixture();
        let mut machine = NsfMachine::new(&file, region).expect("machine construction");
        let profile = machine.clock_profile();
        let end = MasterTick(profile.master_ticks_for_micros(10_000_000));
        let expected = profile.cpu_cycles_before(end);
        let mut sink = NullEventSink;
        while machine.cpu_cycles() < expected {
            machine
                .clock_cpu_cycle(&mut sink)
                .expect("10-second machine clock run");
        }
        assert_eq!(machine.cpu_cycles(), expected);
        assert_eq!(machine.apu_cycles(), expected);
        assert!(
            profile.cpu_cycle_start(expected - 1) < end,
            "{region:?}: final CPU cycle must start before the endpoint"
        );
        assert!(
            profile.cpu_cycle_start(expected) >= end,
            "{region:?}: next CPU cycle must start at or after the endpoint"
        );
    }
    3
}

fn check_dmc_dma(region: Region, odd_cycle_prefix: bool) -> bool {
    let file = dmc_fixture(odd_cycle_prefix);
    let mut machine = NsfMachine::new(&file, region).expect("DMC machine construction");
    let mut sink = NullEventSink;
    let mut request_count = 0;
    let mut phases = Vec::new();
    let mut first_get_cycle = None;
    let mut sample_read = None;

    for _ in 0..128 {
        let before = machine.registers();
        let cycle = machine
            .clock_cpu_cycle(&mut sink)
            .expect("DMC machine cycle");
        assert_eq!(machine.cpu_cycles(), machine.apu_cycles());
        if cycle.apu.dmc_fetch_request.is_some() {
            request_count += 1;
        }
        if let Some(dma) = cycle.dma_cycle {
            if let Some(phase) = dma.dmc_phase {
                assert!(dma.cpu_halted, "DMC DMA must hold the CPU: {dma:?}");
                assert_eq!(
                    machine.registers(),
                    before,
                    "CPU advanced during a DMC halt cycle"
                );
                first_get_cycle.get_or_insert(dma.get_cycle);
                phases.push(phase);
            }
            if matches!(dma.action, nes_io::dma::DmaBusAction::DmcRead { .. }) {
                sample_read = Some(cycle.at);
            }
        }
        if phases.last() == Some(&DmcDmaPhase::Get) {
            break;
        }
    }

    let first_get = first_get_cycle.expect("DMC request reached DMA arbitration");
    let expected = if first_get {
        vec![DmcDmaPhase::Halt, DmcDmaPhase::Dummy, DmcDmaPhase::Get]
    } else {
        vec![
            DmcDmaPhase::Halt,
            DmcDmaPhase::Dummy,
            DmcDmaPhase::Align,
            DmcDmaPhase::Get,
        ]
    };
    assert_eq!(phases, expected, "{region:?}: DMC DMA phase sequence");
    assert_eq!(request_count, 1, "{region:?}: expected one DMC fetch");
    assert!(
        sample_read.is_some(),
        "{region:?}: sample get did not occur"
    );
    assert_eq!(
        machine.apu().dmc().sample_buffer,
        Some(0xa5),
        "{region:?}: fetched byte was not completed into the APU"
    );
    first_get
}

fn check_oam_dma(odd_cycle_prefix: bool) -> usize {
    let file = oam_fixture(odd_cycle_prefix);
    let mut machine = NsfMachine::new(&file, Region::Ntsc).expect("OAM machine construction");
    let mut sink = NullEventSink;
    let mut write_seen = false;
    let mut stalled_cycles = 0;
    let mut first_get_cycle = None;
    let mut oam_reads = 0;
    let mut oam_writes = 0;

    for _ in 0..700 {
        let cycle = machine
            .clock_cpu_cycle(&mut sink)
            .expect("OAM machine cycle");
        assert_eq!(machine.cpu_cycles(), machine.apu_cycles());
        if matches!(
            cycle.cpu_bus_cycle,
            Some(CpuBusCycle::Write(write)) if write.address == 0x4014
        ) {
            write_seen = true;
            continue;
        }
        if !write_seen {
            continue;
        }
        if let Some(dma) = cycle.dma_cycle {
            if dma.oam_phase.is_some() {
                assert!(dma.cpu_halted, "OAM DMA must hold the CPU: {dma:?}");
                first_get_cycle.get_or_insert(dma.get_cycle);
                stalled_cycles += 1;
            } else if stalled_cycles > 0 {
                break;
            }
            match dma.action {
                DmaBusAction::OamRead { address, .. } => {
                    assert_eq!(address, 0x0200 + oam_reads as u16);
                    oam_reads += 1;
                }
                DmaBusAction::OamWrite { address, value } => {
                    assert_eq!(address, 0x2004);
                    assert_eq!(value, 0);
                    oam_writes += 1;
                }
                _ => {}
            }
        }
    }

    let expected = if first_get_cycle.expect("OAM DMA did not start") {
        514
    } else {
        513
    };
    assert_eq!(
        stalled_cycles, expected,
        "OAM DMA stall length, odd prefix {odd_cycle_prefix}, first get {first_get_cycle:?}"
    );
    assert_eq!(oam_reads, 256, "all source bytes were read");
    assert_eq!(oam_writes, 256, "all bytes reached the OAM data port");
    expected
}

fn check_dma_wiring() -> usize {
    let even_ntsc = check_dmc_dma(Region::Ntsc, false);
    let odd_ntsc = check_dmc_dma(Region::Ntsc, true);
    assert_ne!(
        even_ntsc, odd_ntsc,
        "prefix must select the other DMA parity"
    );
    check_dmc_dma(Region::Pal, false);
    check_dmc_dma(Region::Pal, true);
    assert_eq!(check_oam_dma(false), 513);
    assert_eq!(check_oam_dma(true), 514);
    6
}

fn run_until_player_return(
    machine: &mut NsfMachine,
    sink: &mut NullEventSink,
    expected: PlayerRoutine,
) -> nsf_system::MachineCycle {
    for _ in 0..200_000 {
        let cycle = machine.clock_cpu_cycle(sink).expect("clock player routine");
        if let Some(returned) = cycle.call_returned {
            assert_eq!(returned, expected);
            assert!(cycle.cpu_bus_cycle.is_none());
            return cycle;
        }
    }
    panic!("{expected:?} did not reach the return trap");
}

fn check_player_abi(root: &Path) -> usize {
    let file = player_fixture(&[0x60, 0x60], 3, 1);
    let mut machine = NsfMachine::new(&file, Region::Ntsc).expect("player machine");
    let mut sink = NullEventSink;
    machine
        .start_track(&file, 1, &mut sink)
        .expect("start selected track");
    assert_eq!(
        machine.registers(),
        nes_cpu::Registers {
            pc: 0x8000,
            a: 1,
            x: 0,
            y: 0,
            sp: 0xfd,
            p: 0x26,
        },
        "INIT entry registers"
    );
    assert_eq!(
        machine.cpu_cycles(),
        23,
        "startup writes consume their cycles"
    );
    assert_eq!(machine.apu_cycles(), machine.cpu_cycles());
    assert_eq!(machine.memory().peek(0x01fe), BusRead::full(0xef));
    assert_eq!(machine.memory().peek(0x01ff), BusRead::full(0x01));

    run_until_player_return(&mut machine, &mut sink, PlayerRoutine::Init);
    assert_eq!(machine.registers().pc, 0x4100, "player wait-loop entry");
    assert_eq!(machine.registers().sp, 0xff);
    assert_eq!(machine.cpu_status(), CpuStatus::Running);
    for (address, kind) in [
        (0x4100, CpuAccessKind::OpcodeFetch),
        (0x4101, CpuAccessKind::Operand),
        (0x4102, CpuAccessKind::Operand),
    ] {
        let cycle = machine
            .clock_cpu_cycle(&mut sink)
            .expect("clock player wait loop");
        assert!(matches!(
            cycle.cpu_bus_cycle,
            Some(CpuBusCycle::Read(read)) if read.address == address && read.kind == kind
        ));
    }
    assert_eq!(
        machine.registers().pc,
        0x4100,
        "JMP wait loop returns to its opcode"
    );
    assert!(
        machine.call_play().is_ok(),
        "PLAY starts after INIT returns"
    );
    assert_eq!(machine.registers().pc, 0x8001);
    assert_eq!(machine.registers().sp, 0xfd);
    assert_eq!(machine.memory().peek(0x01fe), BusRead::full(0xef));
    assert_eq!(machine.memory().peek(0x01ff), BusRead::full(0x01));
    run_until_player_return(&mut machine, &mut sink, PlayerRoutine::Play);

    assert_eq!(machine.play_address(), 0x8001);
    assert_eq!(machine.play_rate_us(), 16_639);

    let bytes = fs::read(
        root.join("_local")
            .join("nsf-tests")
            .join("at")
            .join("nsf_init_y.nsf"),
    )
    .expect("read pinned nsf_init_y fixture");
    let file = parse(&bytes).expect("parse nsf_init_y fixture");
    let song = file.header().starting_song;
    let mut fixture_machine = NsfMachine::new(&file, Region::Ntsc).expect("nsf_init_y machine");
    fixture_machine
        .start_track(&file, song, &mut sink)
        .expect("start nsf_init_y track");
    assert_eq!(
        fixture_machine.registers(),
        nes_cpu::Registers {
            pc: file.header().init_address,
            a: song,
            x: 0,
            y: 0,
            sp: 0xfd,
            p: 0x26,
        },
        "nsf_init_y entry registers"
    );
    run_until_player_return(&mut fixture_machine, &mut sink, PlayerRoutine::Init);
    if fixture_machine.play_address() != 0 {
        fixture_machine.call_play().expect("start nsf_init_y PLAY");
        run_until_player_return(&mut fixture_machine, &mut sink, PlayerRoutine::Play);
    }
    2
}

fn irq_fixture(enable_interrupts: bool) -> NsfFile<'static> {
    let mut program = Vec::new();
    if enable_interrupts {
        program.push(0x58);
    }
    program.extend_from_slice(&[0xa9, 0x00, 0x8d, 0x17, 0x40]);
    let loop_address = 0x8000 + program.len() as u16;
    program.extend_from_slice(&[0x4c, loop_address as u8, (loop_address >> 8) as u8]);
    player_fixture(&program, 1, 0)
}

fn check_irq_aggregation() -> usize {
    let mut sink = NullEventSink;
    let mut clear_i =
        NsfMachine::new(&irq_fixture(true), Region::Ntsc).expect("IRQ-enabled machine");
    let clear_file = irq_fixture(true);
    clear_i
        .start_track(&clear_file, 0, &mut sink)
        .expect("start IRQ-enabled track");
    let mut entered_trap = false;
    let mut acknowledged = false;
    let mut status_read_pending = false;
    for _ in 0..40_000 {
        let cycle = clear_i
            .clock_cpu_cycle(&mut sink)
            .expect("clock IRQ-enabled machine");
        // A $4015 read on an APU get cycle clears the frame IRQ one cycle later.
        if status_read_pending {
            assert!(!cycle.irq, "reading $4015 must acknowledge frame IRQ");
            acknowledged = true;
            break;
        }
        if matches!(
            cycle.cpu_bus_cycle,
            Some(CpuBusCycle::Read(read))
                if read.address == 0x01f2 && read.kind == CpuAccessKind::OpcodeFetch
        ) {
            assert!(cycle.irq, "IRQ line must remain asserted on trap entry");
            entered_trap = true;
        }
        if matches!(
            cycle.cpu_bus_cycle,
            Some(CpuBusCycle::Read(read)) if read.address == 0x4015
        ) && entered_trap
        {
            if !cycle.irq {
                acknowledged = true;
                break;
            }
            status_read_pending = true;
        }
    }
    assert!(entered_trap, "I-clear CPU must enter the player's IRQ trap");
    assert!(
        acknowledged,
        "player IRQ trap must read status and clear the line"
    );

    let masked_file = irq_fixture(false);
    let mut masked = NsfMachine::new(&masked_file, Region::Ntsc).expect("masked IRQ machine");
    masked
        .start_track(&masked_file, 0, &mut sink)
        .expect("start masked track");
    let mut irq_trap_seen = false;
    let mut irq_line_seen = false;
    for _ in 0..40_000 {
        let cycle = masked
            .clock_cpu_cycle(&mut sink)
            .expect("clock masked IRQ machine");
        irq_line_seen |= cycle.irq;
        irq_trap_seen |= matches!(
            cycle.cpu_bus_cycle,
            Some(CpuBusCycle::Read(read))
                if read.address == 0x01f2 && read.kind == CpuAccessKind::OpcodeFetch
        );
    }
    assert!(
        irq_line_seen,
        "frame IRQ source must assert the CPU IRQ line"
    );
    assert!(!irq_trap_seen, "I-set CPU must mask frame IRQ entry");
    2
}

fn check_deadline_rates() -> usize {
    let cases = [
        (Region::Ntsc, 16_639),
        (Region::Ntsc, 16_666),
        (Region::Pal, 19_997),
        (Region::Ntsc, 8_000),
    ];
    for (region, period_us) in cases {
        let file = player_fixture_with_rate(&[0x60, 0x60], period_us, region);
        let mut machine = NsfMachine::new(&file, region).expect("deadline machine");
        let mut sink = NullEventSink;
        machine
            .start_track(&file, 0, &mut sink)
            .expect("start deadline track");
        let init_return = run_until_player_return(&mut machine, &mut sink, PlayerRoutine::Init);
        let profile = machine.clock_profile();
        let schedule = DeadlineSchedule::new(init_return.at, u32::from(period_us), profile);
        for deadline_index in 1..=3 {
            let deadline = schedule.deadline(deadline_index);
            let expected_cycle = profile.cpu_cycles_before(deadline);
            let mut started = None;
            let mut deadlines_reached = 0;
            for _ in 0..100_000 {
                let cycle = machine
                    .clock_cpu_cycle(&mut sink)
                    .expect("clock to scheduled PLAY deadline");
                deadlines_reached += cycle.play_deadlines_reached;
                if cycle.play_started {
                    started = Some(cycle);
                    break;
                }
            }
            let started = started.expect("scheduled PLAY deadline starts a call");
            assert!(started.cpu_cycle >= expected_cycle);
            assert!(started.at >= deadline);
            assert_eq!(deadlines_reached, 1);
            assert!(matches!(
                started.cpu_bus_cycle,
                Some(CpuBusCycle::Read(read))
                    if read.address == 0x8001 && read.kind == CpuAccessKind::OpcodeFetch
            ));
        }
        assert_eq!(machine.play_ticks_started(), 3);
        assert_eq!(machine.dropped_play_deadlines(), 0);
        assert_eq!(machine.scheduled_play_calls(), 3);
    }
    4
}

fn check_play_deadline_policy() -> usize {
    let mut sink = NullEventSink;
    let short_file = player_fixture_with_rate(&[0x60, 0x60], 8_000, Region::Ntsc);
    let mut short = NsfMachine::new(&short_file, Region::Ntsc).expect("short PLAY machine");
    short
        .start_track(&short_file, 0, &mut sink)
        .expect("start short PLAY track");
    run_until_player_return(&mut short, &mut sink, PlayerRoutine::Init);
    for _ in 0..200_000 {
        short
            .clock_cpu_cycle(&mut sink)
            .expect("clock short PLAY deadlines");
        if short.scheduled_play_calls() >= 8 {
            break;
        }
    }
    assert_eq!(
        short.play_ticks_started(),
        8,
        "short PLAY: {} calls, {} dropped, PC=${:04X}",
        short.scheduled_play_calls(),
        short.dropped_play_deadlines(),
        short.registers().pc
    );
    assert_eq!(short.scheduled_play_calls(), 8);
    assert_eq!(short.dropped_play_deadlines(), 0);

    let long_program = [
        0x60, // INIT: RTS
        0xa0, 0x11, // PLAY: LDY #$11
        0xa2, 0xff, // outer: LDX #$ff
        0xca, // inner: DEX
        0xd0, 0xfd, // BNE inner
        0x88, // DEY
        0xd0, 0xf8, // BNE outer
        0x60, // RTS
    ];
    let long_file = player_fixture_with_rate(&long_program, 8_000, Region::Ntsc);
    let mut long = NsfMachine::new(&long_file, Region::Ntsc).expect("long PLAY machine");
    long.start_track(&long_file, 0, &mut sink)
        .expect("start long PLAY track");
    let init_return = run_until_player_return(&mut long, &mut sink, PlayerRoutine::Init);
    let schedule = DeadlineSchedule::new(
        init_return.at,
        u32::from(long.play_rate_us()),
        long.clock_profile(),
    );
    let period_ticks = schedule.deadline(1).0 - init_return.at.0;
    let mut play_starts = Vec::new();
    for _ in 0..500_000 {
        let cycle = long
            .clock_cpu_cycle(&mut sink)
            .expect("clock overlong PLAY deadlines");
        if cycle.play_started {
            play_starts.push(cycle.at);
        }
        if cycle.call_returned == Some(PlayerRoutine::Play)
            && long.play_ticks_started() >= 12
            && long.scheduled_play_calls() + long.dropped_play_deadlines()
                == long.play_ticks_started()
        {
            break;
        }
    }
    assert!(play_starts.len() >= 7, "long PLAY must run repeatedly");
    for pair in play_starts.windows(2) {
        let elapsed = pair[1].0 - pair[0].0;
        assert!(
            elapsed * 10 >= period_ticks * 14 && elapsed * 10 <= period_ticks * 16,
            "1.5-period PLAY calls should be spaced about 1.5 periods: {elapsed} vs {period_ticks}"
        );
    }
    let deadlines = long.play_ticks_started();
    let calls = long.scheduled_play_calls();
    let drops = long.dropped_play_deadlines();
    assert!(deadlines >= 12);
    assert!(drops > 0, "overlapping deadlines must be dropped");
    assert_eq!(
        deadlines,
        calls + drops,
        "all deadlines are called or dropped"
    );
    assert!(
        calls * 3 >= deadlines * 2 - 3 && calls * 3 <= deadlines * 2 + 3,
        "1.5-period PLAY should average about two calls per three deadlines: {calls}/{deadlines}"
    );
    2
}

fn check_run_until() -> usize {
    let spin_file = synthetic_with_program(0, &[0x4c, 0x00, 0x80]);
    let mut spin = NsfMachine::new(&spin_file, Region::Ntsc).expect("spinning INIT machine");
    let mut sink = NullEventSink;
    spin.start_track(&spin_file, 0, &mut sink)
        .expect("start spinning INIT");
    let profile = spin.clock_profile();
    let start_cycle = spin.cpu_cycles();
    let start_tick = profile.cpu_cycle_start(start_cycle);
    let at_start = spin
        .run_until(start_tick, &mut sink, ExecutionBudget { max_cpu_cycles: 0 })
        .expect("already-reached endpoint");
    assert_eq!(
        at_start,
        RunReport {
            reached: start_tick,
            stop: StopReason::Reached,
            cpu_cycles: 0,
            play_ticks_started: 0,
            dropped_play_deadlines: 0,
        }
    );

    let budget = 12;
    let budget_end = profile.cpu_cycle_start(start_cycle + 100);
    let exhausted = spin
        .run_until(
            budget_end,
            &mut sink,
            ExecutionBudget {
                max_cpu_cycles: budget,
            },
        )
        .expect("bounded spinning INIT");
    assert_eq!(exhausted.stop, StopReason::BudgetExhausted);
    assert_eq!(exhausted.cpu_cycles, budget);
    assert_eq!(
        exhausted.reached,
        profile.cpu_cycle_start(start_cycle + budget)
    );
    assert_eq!(spin.cpu_cycles(), start_cycle + budget);

    let short_end = profile.cpu_cycle_start(start_cycle + budget + 4);
    let reached = spin
        .run_until(short_end, &mut sink, ExecutionBudget { max_cpu_cycles: 20 })
        .expect("resume spinning INIT");
    assert_eq!(reached.stop, StopReason::Reached);
    assert_eq!(reached.cpu_cycles, 4);
    assert_eq!(reached.reached, short_end);

    let jam_file = synthetic_with_program(0, &[0x02]);
    let mut jam = NsfMachine::new(&jam_file, Region::Ntsc).expect("JAM machine");
    jam.start_track(&jam_file, 0, &mut sink)
        .expect("start JAM INIT");
    let jam_start = jam.cpu_cycles();
    let jam_end = jam.clock_profile().cpu_cycle_start(jam_start + 10);
    let jammed = jam
        .run_until(jam_end, &mut sink, ExecutionBudget { max_cpu_cycles: 10 })
        .expect("clock through JAM");
    assert_eq!(jammed.stop, StopReason::Reached);
    assert_eq!(jammed.cpu_cycles, 10);
    assert_eq!(jam.cpu_status(), CpuStatus::Jammed);
    assert_eq!(jam.apu_cycles(), jam.cpu_cycles());

    2
}

fn check_run_until_deadline_report() -> usize {
    let file = player_fixture_with_rate(&[0x60, 0x60], 8_000, Region::Ntsc);
    let mut machine = NsfMachine::new(&file, Region::Ntsc).expect("deadline report machine");
    let mut sink = NullEventSink;
    machine
        .start_track(&file, 0, &mut sink)
        .expect("start deadline report track");
    let init_return = run_until_player_return(&mut machine, &mut sink, PlayerRoutine::Init);
    let schedule = DeadlineSchedule::new(
        init_return.at,
        u32::from(machine.play_rate_us()),
        machine.clock_profile(),
    );
    let first_deadline_cycle = machine
        .clock_profile()
        .cpu_cycles_before(schedule.deadline(1));
    let end = machine
        .clock_profile()
        .cpu_cycle_start(first_deadline_cycle + 3)
        .saturating_add(1);
    let report = machine
        .run_until(
            end,
            &mut sink,
            ExecutionBudget {
                max_cpu_cycles: 100_000,
            },
        )
        .expect("run through first PLAY deadline");
    assert_eq!(report.stop, StopReason::Reached);
    assert_eq!(report.play_ticks_started, 1);
    assert_eq!(report.dropped_play_deadlines, 0);
    assert_eq!(machine.scheduled_play_calls(), 1);
    1
}

fn check_run_until_backpressure() -> usize {
    let program = [0xa9, 0x1f, 0x8d, 0x00, 0x40, 0x4c, 0x05, 0x80];
    let file = synthetic_with_program(0, &program);
    let target_cycles = 20;

    let mut reference = NsfMachine::new(&file, Region::Ntsc).expect("reference sink machine");
    let mut discard = NullEventSink;
    reference
        .start_track(&file, 0, &mut discard)
        .expect("start reference sink track");
    let end = reference
        .clock_profile()
        .cpu_cycle_start(reference.cpu_cycles() + target_cycles);
    let mut reference_sink = BoundedEventBuffer::with_capacity(4096);
    let reference_report = reference
        .run_until(
            end,
            &mut reference_sink,
            ExecutionBudget {
                max_cpu_cycles: target_cycles + 1,
            },
        )
        .expect("run with ample event capacity");
    assert_eq!(reference_report.stop, StopReason::Reached);
    assert_eq!(reference_report.cpu_cycles, target_cycles);
    let expected_events = reference_sink.as_slice().to_vec();

    let mut resumed = NsfMachine::new(&file, Region::Ntsc).expect("resumed sink machine");
    resumed
        .start_track(&file, 0, &mut discard)
        .expect("start resumed sink track");
    let mut bounded_sink = BoundedEventBuffer::with_capacity(MAX_EVENTS_PER_CPU_CYCLE);
    let mut delivered = Vec::new();
    let mut total_cycles = 0;
    let mut saw_partial_backpressure = false;
    loop {
        let report = resumed
            .run_until(
                end,
                &mut bounded_sink,
                ExecutionBudget {
                    max_cpu_cycles: target_cycles + 1,
                },
            )
            .expect("resume with bounded event buffer");
        total_cycles += report.cpu_cycles;
        delivered.extend(bounded_sink.drain());
        match report.stop {
            StopReason::Reached => break,
            StopReason::SinkFull => {
                assert!(
                    report.cpu_cycles > 0,
                    "backpressure follows committed progress"
                );
                saw_partial_backpressure = true;
            }
            StopReason::BudgetExhausted => panic!("budget should cover target interval"),
        }
    }
    assert!(
        saw_partial_backpressure,
        "APU event must exercise backpressure"
    );
    assert_eq!(total_cycles, target_cycles);
    assert_eq!(
        delivered, expected_events,
        "resume must not duplicate or skip events"
    );

    let mut stalled = NsfMachine::new(&file, Region::Ntsc).expect("pre-full sink machine");
    stalled
        .start_track(&file, 0, &mut discard)
        .expect("start pre-full sink track");
    let stalled_at = stalled.cpu_cycles();
    let mut pre_full = BoundedEventBuffer::with_capacity(MAX_EVENTS_PER_CPU_CYCLE - 1);
    let report = stalled
        .run_until(
            end,
            &mut pre_full,
            ExecutionBudget {
                max_cpu_cycles: target_cycles + 1,
            },
        )
        .expect("normal stop for pre-full sink");
    assert_eq!(report.stop, StopReason::SinkFull);
    assert_eq!(report.cpu_cycles, 0);
    assert_eq!(stalled.cpu_cycles(), stalled_at);

    struct LyingSink;
    impl AudioEventSink for LyingSink {
        fn remaining_capacity(&self) -> usize {
            MAX_EVENTS_PER_CPU_CYCLE
        }

        fn push(&mut self, _event: TimedAudioEvent) -> Result<(), AudioSinkError> {
            Err(AudioSinkError::Full)
        }
    }
    let mut overflow = NsfMachine::new(&file, Region::Ntsc).expect("overflow sink machine");
    overflow
        .start_track(&file, 0, &mut discard)
        .expect("start overflow sink track");
    let overflow_end = overflow
        .clock_profile()
        .cpu_cycle_start(overflow.cpu_cycles() + target_cycles);
    assert!(matches!(
        overflow.run_until(
            overflow_end,
            &mut LyingSink,
            ExecutionBudget {
                max_cpu_cycles: target_cycles + 1,
            },
        ),
        Err(MachineError::SinkOverflow)
    ));
    3
}

fn check_nsf2_irq_timer() -> usize {
    let mut program = vec![0xea; 0x80];
    let code = [
        0xa9, 0x40, 0x8d, 0xfe, 0xff, 0xa9, 0x80, 0x8d, 0xff, 0xff, 0xa9, 0x30, 0x8d, 0x1b, 0x40,
        0xa9, 0x00, 0x8d, 0x1c, 0x40, 0xa9, 0x01, 0x8d, 0x1d, 0x40, 0x58, 0x4c, 0x1a, 0x80,
    ];
    program[..code.len()].copy_from_slice(&code);
    program[0x40..0x58].copy_from_slice(&[
        0xa9, 0x55, 0x8d, 0x02, 0x00, 0xad, 0x1d, 0x40, 0x8d, 0x03, 0x00, 0xad, 0x1b, 0x40, 0x8d,
        0x04, 0x00, 0xad, 0x1c, 0x40, 0x8d, 0x05, 0x00, 0x40,
    ]);
    let file = synthetic_nsf2(0x10, 0x8000, 0, &program);
    let mut machine = NsfMachine::new(&file, Region::Ntsc).expect("NSF2 timer machine");
    let mut sink = NullEventSink;
    machine
        .start_track(&file, 0, &mut sink)
        .expect("start NSF2 timer track");

    let mut timer_start = None;
    let mut first_irq = None;
    let mut handler_seen = false;
    let mut status_acknowledged = false;
    for _ in 0..1_000 {
        let cycle = machine
            .clock_cpu_cycle(&mut sink)
            .expect("clock NSF2 IRQ timer");
        if matches!(
            cycle.cpu_bus_cycle,
            Some(CpuBusCycle::Write(write)) if write.address == 0x401d && write.value == 1
        ) {
            timer_start = Some(cycle.cpu_cycle);
        }
        if cycle.irq && first_irq.is_none() {
            first_irq = Some(cycle.cpu_cycle);
        }
        handler_seen |= matches!(
            cycle.cpu_bus_cycle,
            Some(CpuBusCycle::Read(read))
                if read.address == 0x8040 && read.kind == CpuAccessKind::OpcodeFetch
        );
        if matches!(
            cycle.cpu_bus_cycle,
            Some(CpuBusCycle::Read(read)) if read.address == 0x401d
        ) && machine.memory().peek(0x0003).resolve(0) == 0
        {
            status_acknowledged = !cycle.irq;
        }
        if machine.memory().peek(0x0002).resolve(0) == 0x55
            && machine.memory().peek(0x0003).resolve(0) == 0x81
            && machine.memory().peek(0x0004).resolve(0) == 0x30
            && machine.memory().peek(0x0005).resolve(0) == 0
        {
            break;
        }
    }
    let timer_start = timer_start.expect("NSF2 timer was activated");
    assert_eq!(
        first_irq,
        Some(timer_start + 0x30),
        "reload N asserts after N+1 timer cycles including the activation cycle"
    );
    assert!(handler_seen, "writable NSF2 IRQ vector dispatches to PRG");
    assert_eq!(machine.memory().peek(0x0002).resolve(0), 0x55);
    assert_eq!(machine.memory().peek(0x0003).resolve(0), 0x81);
    assert_eq!(machine.memory().peek(0x0004).resolve(0), 0x30);
    assert_eq!(machine.memory().peek(0x0005).resolve(0), 0);
    assert!(
        status_acknowledged,
        "$401D status read acknowledges the IRQ"
    );

    let mut initial_vector_program = vec![0xea; 0x8000];
    initial_vector_program[..19].copy_from_slice(&[
        0xa9, 0x30, 0x8d, 0x1b, 0x40, 0xa9, 0x00, 0x8d, 0x1c, 0x40, 0xa9, 0x01, 0x8d, 0x1d, 0x40,
        0x58, 0x4c, 0x10, 0x80,
    ]);
    initial_vector_program[0x40..0x4c].copy_from_slice(&[
        0xa9, 0x55, 0x8d, 0x02, 0x00, 0xad, 0x1d, 0x40, 0x8d, 0x03, 0x00, 0x40,
    ]);
    initial_vector_program[0x7ffe] = 0x40;
    initial_vector_program[0x7fff] = 0x80;
    let file = synthetic_nsf2(0x10, 0x8000, 0, &initial_vector_program);
    let mut machine = NsfMachine::new(&file, Region::Ntsc).expect("initial NSF2 vector machine");
    machine
        .start_track(&file, 0, &mut sink)
        .expect("start initial NSF2 vector track");
    for _ in 0..1_000 {
        machine
            .clock_cpu_cycle(&mut sink)
            .expect("clock initial NSF2 vector");
        if machine.memory().peek(0x0002).resolve(0) == 0x55 {
            break;
        }
    }
    assert_eq!(
        machine.memory().peek(0x0002).resolve(0),
        0x55,
        "initial IRQ vector comes from mapped NSF PRG"
    );
    2
}

fn check_nsf2_non_returning_init() -> usize {
    let mut program = vec![0xea; 0x8000];
    program[..8].copy_from_slice(&[0xc0, 0x80, 0xf0, 0x03, 0x4c, 0x04, 0x80, 0x60]);
    program[0x20..0x27].copy_from_slice(&[0xa9, 0x11, 0xa2, 0x22, 0xa0, 0x33, 0x60]);
    let file = synthetic_nsf2(0x20, 0x8000, 0x8020, &program);
    let mut machine = NsfMachine::new(&file, Region::Pal).expect("NSF2 INIT machine");
    let mut sink = NullEventSink;
    machine
        .start_track(&file, 0, &mut sink)
        .expect("start NSF2 INIT track");
    assert_eq!(machine.registers().y, 0x80, "first INIT receives Y=$80");
    let call_tick = machine
        .clock_profile()
        .cpu_cycle_start(machine.cpu_cycles());
    let first_return = run_until_player_return(&mut machine, &mut sink, PlayerRoutine::Init);
    assert_eq!(first_return.call_returned, Some(PlayerRoutine::Init));
    assert_eq!(machine.registers().pc, 0x8000);
    assert_eq!(machine.registers().y, 0x81, "second INIT receives Y=$81");

    let schedule = DeadlineSchedule::new(
        call_tick,
        u32::from(machine.play_rate_us()),
        machine.clock_profile(),
    );
    let deadline_cycle = machine
        .clock_profile()
        .cpu_cycles_before(schedule.deadline(1));
    let end = machine
        .clock_profile()
        .cpu_cycle_start(deadline_cycle)
        .saturating_add(1);
    let report = machine
        .run_until(
            end,
            &mut sink,
            ExecutionBudget {
                max_cpu_cycles: 100_000,
            },
        )
        .expect("run through NSF2 NMI deadline");
    assert_eq!(report.play_ticks_started, 1);
    assert_eq!(report.dropped_play_deadlines, 0);

    let mut play_started = false;
    let mut play_returned = false;
    for _ in 0..100 {
        let cycle = machine
            .clock_cpu_cycle(&mut sink)
            .expect("clock NSF2 PLAY wrapper");
        play_started |= cycle.play_started;
        play_returned |= cycle.call_returned == Some(PlayerRoutine::Play);
    }
    assert!(play_started, "NMI wrapper calls PLAY");
    assert!(play_returned, "PLAY returns to the NMI wrapper");
    assert_eq!(machine.scheduled_play_calls(), 1);
    assert_eq!(machine.registers().a, 0, "NMI wrapper restores A");
    assert_eq!(machine.registers().x, 1, "NMI wrapper restores X");
    assert_eq!(machine.registers().y, 0x81, "NMI wrapper restores Y");
    let second_deadline_cycle = machine
        .clock_profile()
        .cpu_cycles_before(schedule.deadline(2));
    let second_end = machine
        .clock_profile()
        .cpu_cycle_start(second_deadline_cycle + 100)
        .saturating_add(1);
    let second_report = machine
        .run_until(
            second_end,
            &mut sink,
            ExecutionBudget {
                max_cpu_cycles: 100_000,
            },
        )
        .expect("run through re-enabled NSF2 NMI");
    assert_eq!(second_report.play_ticks_started, 1);
    assert_eq!(machine.scheduled_play_calls(), 2);
    1
}

fn check_nsf2_suppressed_play() -> usize {
    let mut program = vec![0xea; 0x8000];
    program[0] = 0x60;
    program[0x20] = 0x60;
    let rate_file = synthetic_nsf2(0x40, 0x8000, 0x8020, &program);
    let mut machine = NsfMachine::new(&rate_file, Region::Ntsc).expect("suppressed PLAY machine");
    let mut sink = NullEventSink;
    machine
        .start_track(&rate_file, 0, &mut sink)
        .expect("start suppressed PLAY track");
    run_until_player_return(&mut machine, &mut sink, PlayerRoutine::Init);
    assert!(matches!(
        machine.call_play(),
        Err(MachineError::PlaySuppressed)
    ));
    let start_cycle = machine.cpu_cycles();
    let period_ticks = machine
        .clock_profile()
        .master_ticks_for_micros(u64::from(machine.play_rate_us()));
    let end = machine
        .clock_profile()
        .cpu_cycle_start(start_cycle)
        .saturating_add(period_ticks * 3);
    let report = machine
        .run_until(
            end,
            &mut sink,
            ExecutionBudget {
                max_cpu_cycles: 100_000,
            },
        )
        .expect("run suppressed PLAY deadlines");
    assert_eq!(report.stop, StopReason::Reached);
    assert!(report.play_ticks_started >= 2);
    assert_eq!(machine.scheduled_play_calls(), 0);
    1
}

fn check_nsf2_second_init_return() -> usize {
    let mut program = vec![0xea; 0x8000];
    program[..6].copy_from_slice(&[0xc0, 0x80, 0xf0, 0x01, 0x60, 0x60]);
    program[0x20] = 0x60;
    let file = synthetic_nsf2(0x20, 0x8000, 0x8020, &program);
    let mut machine = NsfMachine::new(&file, Region::Ntsc).expect("returning second INIT machine");
    let mut sink = NullEventSink;
    machine
        .start_track(&file, 0, &mut sink)
        .expect("start returning second INIT");
    let call_tick = machine
        .clock_profile()
        .cpu_cycle_start(machine.cpu_cycles());
    let first = run_until_player_return(&mut machine, &mut sink, PlayerRoutine::Init);
    assert_eq!(first.call_returned, Some(PlayerRoutine::Init));
    assert_eq!(machine.registers().y, 0x81);
    let mut second = None;
    let mut last_cycle = None;
    for _ in 0..100 {
        let cycle = machine
            .clock_cpu_cycle(&mut sink)
            .expect("clock returning second INIT");
        if cycle.call_returned == Some(PlayerRoutine::Init) {
            second = Some(cycle);
            break;
        }
        last_cycle = Some(cycle);
    }
    let second = second.unwrap_or_else(|| {
        panic!(
            "second INIT did not return; last cycle {last_cycle:?}, registers {:?}",
            machine.registers()
        )
    });
    assert_eq!(second.call_returned, Some(PlayerRoutine::Init));
    assert_eq!(machine.registers().pc, 0x4100);
    assert_eq!(machine.cpu_status(), CpuStatus::Running);

    let profile = machine.clock_profile();
    let schedule = DeadlineSchedule::new(call_tick, u32::from(machine.play_rate_us()), profile);
    let deadline_cycle = profile.cpu_cycles_before(schedule.deadline(1));
    let end = profile
        .cpu_cycle_start(deadline_cycle + 100)
        .saturating_add(1);
    machine
        .run_until(
            end,
            &mut sink,
            ExecutionBudget {
                max_cpu_cycles: 100_000,
            },
        )
        .expect("run second-INIT fallback loop");
    assert_eq!(machine.scheduled_play_calls(), 1);
    1
}

fn check_nsf2_pinned_fixtures(root: &Path) -> usize {
    let fixtures = [
        ("nsf2_init_no_play.nsf", 0x60, 0),
        ("nsf2_init_play.nsf", 0x20, 1),
        ("nsf2_irq.nsf", 0x10, 1),
        ("nsf2_saw_song.nsf", 0x30, 1),
    ];
    for (name, flags, expected_calls) in fixtures {
        let bytes = at_fixture(root, name);
        let file = parse(&bytes).expect(name);
        let features = file.features();
        assert_eq!(file.header().nsf2_flags, flags, "{name}: NSF2 flags");
        assert_eq!(features.non_returning_init, flags & 0x20 != 0, "{name}");
        assert_eq!(features.irq, flags & 0x10 != 0, "{name}");
        assert_eq!(features.suppressed_play, flags & 0x40 != 0, "{name}");
        let mut machine =
            NsfMachine::new(&file, Region::Ntsc).unwrap_or_else(|error| panic!("{name}: {error}"));
        let mut sink = NullEventSink;
        machine
            .start_track(&file, 0, &mut sink)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            machine.registers().y,
            if features.non_returning_init { 0x80 } else { 0 },
            "{name}: initial Y"
        );
        let mut waiting_between_plays = false;
        let mut wait_loop_fetches_between_plays = 0;
        let mut irq_handlers_between_plays = 0;
        for _ in 0..100_000 {
            let cycle = machine
                .clock_cpu_cycle(&mut sink)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            if name == "nsf2_irq.nsf" {
                if cycle.call_returned == Some(PlayerRoutine::Play) {
                    waiting_between_plays = true;
                } else if cycle.play_started {
                    waiting_between_plays = false;
                } else if waiting_between_plays {
                    if matches!(
                        cycle.cpu_bus_cycle,
                        Some(CpuBusCycle::Read(read))
                            if read.address == 0x4100
                                && read.kind == CpuAccessKind::OpcodeFetch
                    ) {
                        wait_loop_fetches_between_plays += 1;
                    }
                    if matches!(
                        cycle.cpu_bus_cycle,
                        Some(CpuBusCycle::Read(read))
                            if read.address == 0xe075
                                && read.kind == CpuAccessKind::OpcodeFetch
                    ) {
                        irq_handlers_between_plays += 1;
                    }
                }
            }
        }
        if expected_calls == 0 {
            assert_eq!(machine.scheduled_play_calls(), 0, "{name}: suppressed PLAY");
        } else {
            assert!(machine.scheduled_play_calls() > 0, "{name}: PLAY calls");
        }
        if name == "nsf2_irq.nsf" {
            assert!(
                wait_loop_fetches_between_plays > 0,
                "NSF2 IRQ handler runs while the host player executes its wait loop"
            );
            assert!(
                irq_handlers_between_plays > 0,
                "NSF2 IRQ handler executes between PLAY calls"
            );
        }
    }
    fixtures.len()
}

fn state_hash(machine: &NsfMachine) -> u64 {
    let mut hasher = DefaultHasher::new();
    machine.state_hash(&mut hasher);
    hasher.finish()
}

fn run_to_play_ticks(
    machine: &mut NsfMachine,
    sink: &mut BoundedEventBuffer,
    target: u64,
    hashes: &mut Vec<u64>,
    events: Option<&mut Vec<TimedAudioEvent>>,
) {
    let start = machine.play_ticks_started();
    let mut cycles = 0;
    let mut events = events;
    while machine.play_ticks_started() < target {
        let cycle = machine
            .clock_cpu_cycle(sink)
            .expect("clock machine while checking checkpoint replay");
        if let Some(events) = events.as_deref_mut() {
            events.extend(sink.drain());
        } else {
            sink.clear();
        }
        cycles += 1;
        assert!(
            cycles <= 12_000_000,
            "play schedule did not reach tick {target}"
        );
        if cycle.play_deadlines_reached != 0 {
            assert_eq!(cycle.play_deadlines_reached, 1);
            hashes.push(state_hash(machine));
        }
    }
    assert_eq!(hashes.len() as u64, target - start);
}

fn check_machine_checkpoint_replay(root: &Path) -> usize {
    const CHECKPOINT_TICK: u64 = 100;
    const END_TICK: u64 = 200;

    for name in EXAMPLES {
        let bytes = image(root, name);
        let file = parse(&bytes).expect(name);
        let mut first = NsfMachine::new(&file, Region::Ntsc).expect("checkpoint machine");
        let mut null_sink = NullEventSink;
        first
            .start_track(&file, 0, &mut null_sink)
            .expect("start checkpoint fixture");
        let mut events = BoundedEventBuffer::with_capacity(MAX_EVENTS_PER_CPU_CYCLE);
        let mut all_hashes = Vec::new();
        run_to_play_ticks(
            &mut first,
            &mut events,
            CHECKPOINT_TICK,
            &mut all_hashes,
            None,
        );

        let checkpoint = first.checkpoint();
        let checkpoint_hash = state_hash(&first);
        let mut baseline_tail = Vec::new();
        let mut baseline_tail_hashes = Vec::new();
        run_to_play_ticks(
            &mut first,
            &mut events,
            END_TICK,
            &mut baseline_tail_hashes,
            Some(&mut baseline_tail),
        );
        all_hashes.extend_from_slice(&baseline_tail_hashes);

        first
            .restore(&checkpoint, &mut events)
            .expect("restore machine checkpoint");
        let snapshots: Vec<_> = events.drain().collect();
        assert_eq!(snapshots.len(), 5, "{name}: one snapshot per APU channel");
        assert!(snapshots.iter().all(|event| {
            event.at == first.clock_profile().cpu_cycle_start(first.cpu_cycles())
                && matches!(event.payload, AudioEventPayload::Snapshot(_))
        }));
        assert_eq!(state_hash(&first), checkpoint_hash, "{name}: restored hash");
        assert_eq!(
            first.checkpoint(),
            checkpoint,
            "{name}: restored checkpoint"
        );

        let mut replay_tail = Vec::new();
        let mut replay_hashes = Vec::new();
        run_to_play_ticks(
            &mut first,
            &mut events,
            END_TICK,
            &mut replay_hashes,
            Some(&mut replay_tail),
        );
        assert_eq!(replay_tail, baseline_tail, "{name}: replayed event trace");
        assert_eq!(
            replay_hashes, baseline_tail_hashes,
            "{name}: replayed tick hashes"
        );

        let mut second = NsfMachine::new(&file, Region::Ntsc).expect("repeat machine");
        second
            .start_track(&file, 0, &mut null_sink)
            .expect("start repeat fixture");
        let mut second_hashes = Vec::new();
        run_to_play_ticks(&mut second, &mut events, END_TICK, &mut second_hashes, None);
        assert_eq!(
            second_hashes, all_hashes,
            "{name}: repeat-from-start hashes"
        );
    }
    EXAMPLES.len()
}

fn check_checkpoint_rejections() -> usize {
    let file = synthetic(0);
    let mut null_sink = NullEventSink;
    let mut ntsc = NsfMachine::new(&file, Region::Ntsc).expect("NTSC checkpoint machine");
    ntsc.start_track(&file, 0, &mut null_sink)
        .expect("start NTSC checkpoint machine");
    let checkpoint = ntsc.checkpoint();

    let mut pal = NsfMachine::new(&file, Region::Pal).expect("PAL checkpoint machine");
    pal.start_track(&file, 0, &mut null_sink)
        .expect("start PAL checkpoint machine");
    let pal_before = pal.checkpoint();
    let mut sink = BoundedEventBuffer::with_capacity(MAX_EVENTS_PER_CPU_CYCLE);
    assert!(matches!(
        pal.restore(&checkpoint, &mut sink),
        Err(nsf_system::MachineCheckpointError::ProfileMismatch)
    ));
    assert_eq!(pal.checkpoint(), pal_before, "profile mismatch is atomic");

    let ntsc_before = ntsc.checkpoint();
    let mut short_sink = BoundedEventBuffer::with_capacity(4);
    assert!(matches!(
        ntsc.restore(&checkpoint, &mut short_sink),
        Err(nsf_system::MachineCheckpointError::EventSink(
            AudioSinkError::Full
        ))
    ));
    assert_eq!(
        ntsc.checkpoint(),
        ntsc_before,
        "snapshot backpressure is atomic"
    );
    2
}

fn validate_step(step: &str, root: &Path) -> usize {
    match step {
        "7.1" => check_flat_and_banked(root) + check_sidestep_report() + check_fds_memory(root),
        "7.2" => check_startup(root),
        "7.3a" => check_machine_clocking(),
        "7.3b" => check_machine_clocking() + check_dma_wiring(),
        "7.3c" => check_irq_aggregation(),
        "7.3d" => check_player_abi(root),
        "7.3e" => check_deadline_rates() + check_play_deadline_policy(),
        "7.3f" => {
            check_run_until() + check_run_until_deadline_report() + check_run_until_backpressure()
        }
        "7.4" => {
            check_nsf2_irq_timer()
                + check_nsf2_non_returning_init()
                + check_nsf2_second_init_return()
                + check_nsf2_suppressed_play()
                + check_nsf2_pinned_fixtures(root)
        }
        "7.5" => check_machine_checkpoint_replay(root) + check_checkpoint_rejections(),
        "all" => {
            check_flat_and_banked(root)
                + check_sidestep_report()
                + check_fds_memory(root)
                + check_startup(root)
                + check_machine_clocking()
                + check_dma_wiring()
                + check_irq_aggregation()
                + check_player_abi(root)
                + check_deadline_rates()
                + check_play_deadline_policy()
                + check_run_until()
                + check_run_until_deadline_report()
                + check_run_until_backpressure()
                + check_nsf2_irq_timer()
                + check_nsf2_non_returning_init()
                + check_nsf2_second_init_return()
                + check_nsf2_suppressed_play()
                + check_nsf2_pinned_fixtures(root)
                + check_machine_checkpoint_replay(root)
                + check_checkpoint_rejections()
        }
        _ => panic!(
            "supported steps are 7.1, 7.2, 7.3a, 7.3b, 7.3c, 7.3d, 7.3e, 7.3f, 7.4, 7.5, and all (implemented steps only)"
        ),
    }
}

fn main() -> ExitCode {
    let step = env::args()
        .skip_while(|arg| arg != "--step")
        .nth(1)
        .unwrap_or_else(|| {
            panic!("usage: machine_probe --step 7.1|7.2|7.3a|7.3b|7.3c|7.3d|7.3e|7.3f|7.4|7.5|all")
        });
    let cases = validate_step(&step, &root());
    println!("PASS: Phase 7 step {step}, {cases} grouped cases");
    ExitCode::SUCCESS
}
