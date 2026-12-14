use nes_hardware::{
    CpuAccessKind, CpuBusCycle, CpuRead, CpuWrite, DmcDmaPhase, DmcFetchRequest, MasterTick,
    OamDmaRequest,
};
use nes_io::dma::{DmaBusAction, DmaCycle, DmaUnit, OamDmaPhase};

fn cpu_read_address(tick: u64, address: u16) -> CpuBusCycle {
    CpuBusCycle::Read(CpuRead {
        address,
        at: MasterTick(tick),
        kind: CpuAccessKind::Data,
    })
}

fn cpu_opcode_read(tick: u64, address: u16) -> CpuBusCycle {
    CpuBusCycle::Read(CpuRead {
        address,
        at: MasterTick(tick),
        kind: CpuAccessKind::OpcodeFetch,
    })
}

fn cpu_write(tick: u64, address: u16, value: u8) -> CpuBusCycle {
    CpuBusCycle::Write(CpuWrite {
        address,
        value,
        at: MasterTick(tick),
        kind: CpuAccessKind::Data,
    })
}

fn step(unit: &mut DmaUnit, tick: &mut u64, read: bool) -> Result<DmaCycle, String> {
    step_at(unit, tick, read, 0x4016)
}

fn step_at(
    unit: &mut DmaUnit,
    tick: &mut u64,
    read: bool,
    read_address: u16,
) -> Result<DmaCycle, String> {
    let cycle = unit.next_cycle(if read {
        cpu_read_address(*tick, read_address)
    } else {
        cpu_write(*tick, 0x0000, 0)
    })?;
    *tick += 1;
    if let DmaBusAction::OamRead { address, .. } = cycle.action {
        unit.complete_oam_read(address as u8)?;
    }
    Ok(cycle)
}

fn assert_oam_alignment(first_cycle_is_get: bool, expected_cycles: usize) -> Result<(), String> {
    let mut unit = DmaUnit::new(first_cycle_is_get);
    let mut tick = 0;
    let write = unit.next_cycle(cpu_write(tick, 0x4014, 0x02))?;
    if write.action != DmaBusAction::Cpu {
        return Err("the CPU's $4014 write was not allowed to complete".into());
    }
    tick += 1;
    unit.request_oam(OamDmaRequest { page: 0x02 })
        .map_err(|error| error.to_string())?;
    let mut reads = 0usize;
    let mut writes = 0usize;
    for cycle_index in 0..expected_cycles {
        let cycle = step(&mut unit, &mut tick, true)?;
        if cycle_index == 0
            && (cycle.action != DmaBusAction::CpuDummyRead { address: 0x4016 }
                || cycle.oam_phase != Some(OamDmaPhase::Halt))
        {
            return Err(format!("unexpected OAM halt cycle: {cycle:?}"));
        }
        if cycle_index == 0 {
            continue;
        }
        match cycle.action {
            DmaBusAction::OamRead { address, .. } => {
                let expected = 0x0200 + reads as u16;
                if address != expected {
                    return Err(format!(
                        "OAM read {reads} used {address:#06X}, expected {expected:#06X}"
                    ));
                }
                reads += 1;
            }
            DmaBusAction::OamWrite { address, value } => {
                if address != 0x2004 || value != reads.wrapping_sub(1) as u8 {
                    return Err(format!(
                        "unexpected OAM put: {cycle:?}, after {reads} reads"
                    ));
                }
                writes += 1;
            }
            DmaBusAction::CpuDummyRead { .. } if cycle_index == 1 && expected_cycles == 514 => {}
            DmaBusAction::CpuDummyRead { .. } => {
                return Err(format!(
                    "unexpected OAM idle cycle {cycle_index}: {cycle:?}"
                ));
            }
            action => return Err(format!("unexpected action in OAM transfer: {action:?}")),
        }
    }
    if reads != 256 || writes != 256 {
        return Err(format!(
            "OAM copied {reads} bytes in and {writes} bytes out"
        ));
    }
    let resumed = step(&mut unit, &mut tick, true)?;
    if resumed.action != DmaBusAction::Cpu || resumed.cpu_halted {
        return Err(format!("CPU did not resume after OAM DMA: {resumed:?}"));
    }
    Ok(())
}

fn assert_dmc_length(first_cycle_is_get: bool, expected_cycles: usize) -> Result<(), String> {
    let mut unit = DmaUnit::new(first_cycle_is_get);
    unit.request_dmc(DmcFetchRequest { address: 0xC123 })
        .map_err(|error| error.to_string())?;
    let mut tick = 0;
    let mut phases = Vec::new();
    let mut got_byte = false;
    for _ in 0..expected_cycles {
        let cycle = step(&mut unit, &mut tick, true)?;
        phases.push(cycle.dmc_phase);
        if matches!(
            cycle.action,
            DmaBusAction::DmcRead {
                address: 0xC123,
                ..
            }
        ) {
            got_byte = true;
        }
        if !cycle.cpu_halted {
            return Err(format!("DMC failed to hold CPU: {cycle:?}"));
        }
    }
    let expected = if first_cycle_is_get {
        vec![
            Some(DmcDmaPhase::Halt),
            Some(DmcDmaPhase::Dummy),
            Some(DmcDmaPhase::Get),
        ]
    } else {
        vec![
            Some(DmcDmaPhase::Halt),
            Some(DmcDmaPhase::Dummy),
            Some(DmcDmaPhase::Align),
            Some(DmcDmaPhase::Get),
        ]
    };
    if phases != expected || !got_byte {
        return Err(format!("unexpected DMC phases/actions: {phases:?}"));
    }
    if step(&mut unit, &mut tick, true)?.action != DmaBusAction::Cpu {
        return Err("CPU did not resume after DMC DMA".into());
    }
    Ok(())
}

fn assert_start_collision(first_cycle_is_get: bool) -> Result<(), String> {
    let mut unit = DmaUnit::new(first_cycle_is_get);
    let mut tick = 0;
    let write = unit.next_cycle(cpu_write(tick, 0x4014, 0x02))?;
    if write.action != DmaBusAction::Cpu {
        return Err("the CPU's $4014 write did not complete".into());
    }
    tick += 1;
    unit.request_oam(OamDmaRequest { page: 0x02 })
        .map_err(|error| error.to_string())?;
    unit.request_dmc(DmcFetchRequest { address: 0xC456 })
        .map_err(|error| error.to_string())?;
    let first = step(&mut unit, &mut tick, true)?;
    if first.oam_phase != Some(OamDmaPhase::Halt)
        || first.dmc_phase != Some(DmcDmaPhase::Halt)
        || !matches!(first.action, DmaBusAction::CpuDummyRead { .. })
    {
        return Err(format!(
            "OAM and DMC did not share the halt cycle: {first:?}"
        ));
    }
    let mut saw_dmc_get = false;
    let mut saw_oam_resume = false;
    let mut dmc_won_get_collision = false;
    for _ in 0..6 {
        let cycle = step(&mut unit, &mut tick, true)?;
        if cycle.dmc_phase == Some(DmcDmaPhase::Get) && cycle.oam_phase == Some(OamDmaPhase::Get) {
            if !matches!(cycle.action, DmaBusAction::DmcRead { .. }) {
                return Err(format!("DMC did not win the shared get cycle: {cycle:?}"));
            }
            dmc_won_get_collision = true;
        }
        saw_dmc_get |= matches!(
            cycle.action,
            DmaBusAction::DmcRead {
                address: 0xC456,
                ..
            }
        );
        saw_oam_resume |= matches!(
            cycle.action,
            DmaBusAction::OamRead {
                address: 0x0200,
                ..
            }
        );
        if saw_dmc_get && saw_oam_resume {
            break;
        }
    }
    if !saw_dmc_get || !saw_oam_resume || !dmc_won_get_collision {
        return Err("DMC did not take priority and return OAM to a get cycle".into());
    }
    Ok(())
}

fn assert_end_collision(target_index: u8, extra_cycles: usize) -> Result<(), String> {
    let mut unit = DmaUnit::new(true);
    let mut tick = 0;
    unit.next_cycle(cpu_write(tick, 0x4014, 0x03))?;
    tick += 1;
    unit.request_oam(OamDmaRequest { page: 0x03 })
        .map_err(|error| error.to_string())?;
    let mut queued = false;
    for _ in 0..600 {
        let cycle = step(&mut unit, &mut tick, true)?;
        match cycle.action {
            DmaBusAction::OamRead { address, .. } => {
                let next_get_index = address as u8;
                if next_get_index == target_index {
                    unit.request_dmc(DmcFetchRequest { address: 0xC789 })
                        .map_err(|error| error.to_string())?;
                    queued = true;
                    break;
                }
            }
            DmaBusAction::CpuDummyRead { .. } => {}
            _ => {}
        }
    }
    if !queued {
        return Err(format!("OAM source index {target_index} was never reached"));
    }

    let mut after_last_put = None;
    let mut cycles_after_last_put = 0usize;
    let mut last_oam_get_index = Some(target_index);
    let mut got_dmc = false;
    for _ in 0..10 {
        let cycle = step(&mut unit, &mut tick, true)?;
        match cycle.action {
            DmaBusAction::OamRead { address, .. } => last_oam_get_index = Some(address as u8),
            DmaBusAction::OamWrite { .. } if last_oam_get_index == Some(u8::MAX) => {
                after_last_put = Some(tick);
            }
            _ => {}
        }
        if after_last_put.is_some() && !matches!(cycle.action, DmaBusAction::OamWrite { .. }) {
            cycles_after_last_put += 1;
            if matches!(
                cycle.action,
                DmaBusAction::DmcRead {
                    address: 0xC789,
                    ..
                }
            ) {
                got_dmc = true;
                break;
            }
        }
    }
    if !got_dmc {
        return Err(format!(
            "DMC fetch did not finish near the OAM end (target index {target_index})"
        ));
    }
    if cycles_after_last_put != extra_cycles {
        return Err(format!(
            "DMC at OAM put {target_index} took {cycles_after_last_put} cycles beyond the last put, expected {extra_cycles}"
        ));
    }
    Ok(())
}

fn assert_middle_collision(target_index: u8) -> Result<(), String> {
    let mut unit = DmaUnit::new(true);
    let mut tick = 0;
    unit.next_cycle(cpu_write(tick, 0x4014, 0x02))?;
    tick += 1;
    unit.request_oam(OamDmaRequest { page: 0x02 })
        .map_err(|error| error.to_string())?;

    let mut reads = Vec::new();
    let mut writes = 0usize;
    let mut queued = false;
    let mut dmc_reads = 0usize;
    let mut dmc_won_get_collision = false;
    for _ in 0..600 {
        let cycle = step(&mut unit, &mut tick, true)?;
        if cycle.dmc_phase == Some(DmcDmaPhase::Get) && cycle.oam_phase == Some(OamDmaPhase::Get) {
            if !matches!(cycle.action, DmaBusAction::DmcRead { .. }) {
                return Err(format!("DMC did not win the shared get cycle: {cycle:?}"));
            }
            dmc_won_get_collision = true;
        }
        match cycle.action {
            DmaBusAction::OamRead { address, .. } => {
                let index = address as u8;
                if index != reads.len() as u8 {
                    return Err(format!(
                        "middle collision skipped or repeated OAM index {} before {index}",
                        reads.len()
                    ));
                }
                reads.push(index);
                if index == target_index {
                    unit.request_dmc(DmcFetchRequest { address: 0xC789 })
                        .map_err(|error| error.to_string())?;
                    queued = true;
                }
            }
            DmaBusAction::OamWrite { address, .. } => {
                if address != 0x2004 {
                    return Err(format!("OAM put used {address:#06X}, expected $2004"));
                }
                writes += 1;
            }
            DmaBusAction::DmcRead {
                address: 0xC789, ..
            } => dmc_reads += 1,
            _ => {}
        }
        if reads.len() == 256 && writes == 256 && dmc_reads == 1 {
            break;
        }
    }

    if !queued || reads.len() != 256 || writes != 256 || dmc_reads != 1 || !dmc_won_get_collision {
        return Err(format!(
            "middle collision completed {}/256 OAM reads, {writes}/256 puts, and {dmc_reads}/1 DMC reads",
            reads.len()
        ));
    }
    if step(&mut unit, &mut tick, true)?.action != DmaBusAction::Cpu {
        return Err("CPU did not resume after the middle collision".into());
    }
    Ok(())
}

fn assert_last_page_wins() -> Result<(), String> {
    let mut unit = DmaUnit::new(true);
    let mut tick = 0;
    for page in [0x02, 0x41] {
        let write = unit.next_cycle(cpu_write(tick, 0x4014, page))?;
        if write.action != DmaBusAction::Cpu || write.cpu_halted {
            return Err(format!("CPU $4014 write was not completed: {write:?}"));
        }
        tick += 1;
        unit.request_oam(OamDmaRequest { page })
            .map_err(|error| error.to_string())?;
    }

    for _ in 0..8 {
        if let DmaBusAction::OamRead { address, .. } = step(&mut unit, &mut tick, true)?.action {
            if address != 0x4100 {
                return Err(format!(
                    "OAM DMA used page {:#04X}; the last $4014 write selected page $41",
                    address >> 8
                ));
            }
            return Ok(());
        }
    }
    Err("OAM DMA did not start after the pending $4014 writes".into())
}

fn assert_internal_register_conflicts() -> Result<(), String> {
    let mut oam = DmaUnit::new(true);
    oam.next_cycle(cpu_write(0, 0x4014, 0x02))?;
    oam.request_oam(OamDmaRequest { page: 0x02 })
        .map_err(|error| error.to_string())?;
    let mut tick = 1;
    let mut saw_apu_alias = false;
    for _ in 0..600 {
        let cycle = step_at(&mut oam, &mut tick, true, 0x4015)?;
        if let DmaBusAction::OamRead {
            address: 0x0215,
            internal_address,
            read_source,
        } = cycle.action
        {
            saw_apu_alias = internal_address == Some(0x4015) && read_source;
            break;
        }
    }
    if !saw_apu_alias {
        return Err("OAM source $0215 did not collide with internal $4015".into());
    }

    let mut unhalted = DmaUnit::new(true);
    unhalted.next_cycle(cpu_write(0, 0x4014, 0x40))?;
    unhalted
        .request_oam(OamDmaRequest { page: 0x40 })
        .map_err(|error| error.to_string())?;
    let mut tick = 1;
    let mut saw_open_bus = false;
    for _ in 0..600 {
        let cycle = step_at(&mut unhalted, &mut tick, true, 0x8000)?;
        if let DmaBusAction::OamRead {
            address: 0x4015,
            internal_address,
            read_source,
        } = cycle.action
        {
            saw_open_bus = internal_address.is_none() && !read_source;
            break;
        }
    }
    if !saw_open_bus {
        return Err("an external CPU halt incorrectly read internal $4015".into());
    }

    let mut dmc = DmaUnit::new(true);
    dmc.request_dmc(DmcFetchRequest { address: 0xC015 })
        .map_err(|error| error.to_string())?;
    let mut tick = 0;
    let mut saw_dmc_alias = false;
    for _ in 0..8 {
        let cycle = step_at(&mut dmc, &mut tick, true, 0x4015)?;
        if let DmaBusAction::DmcRead {
            address: 0xC015,
            internal_address,
            read_source,
        } = cycle.action
        {
            saw_dmc_alias = internal_address == Some(0x4015) && read_source;
            break;
        }
    }
    if !saw_dmc_alias {
        return Err("DMC source $C015 did not collide with internal $4015".into());
    }
    Ok(())
}

fn assert_delayed_halt(write_cycles: usize) -> Result<(), String> {
    let mut unit = DmaUnit::new(true);
    unit.request_dmc(DmcFetchRequest { address: 0xCAFE })
        .map_err(|error| error.to_string())?;
    let mut tick = 0;
    for _ in 0..write_cycles {
        let cycle = step(&mut unit, &mut tick, false)?;
        if cycle.action != DmaBusAction::Cpu || cycle.cpu_halted || cycle.dmc_phase.is_some() {
            return Err(format!("DMC halted a CPU write: {cycle:?}"));
        }
    }
    let halt = step(&mut unit, &mut tick, true)?;
    if halt.dmc_phase != Some(DmcDmaPhase::Halt)
        || !halt.cpu_halted
        || halt.action != (DmaBusAction::CpuDummyRead { address: 0x4016 })
    {
        return Err(format!(
            "DMC did not halt on the first read after writes: {halt:?}"
        ));
    }
    Ok(())
}

fn assert_dmc_cancel() -> Result<(), String> {
    let mut before_halt = DmaUnit::new(true);
    before_halt
        .request_dmc(DmcFetchRequest { address: 0xC123 })
        .map_err(|error| error.to_string())?;
    if !before_halt.cancel_dmc() {
        return Err("queued DMC request was not canceled".into());
    }
    let mut tick = 0;
    let canceled = step(&mut before_halt, &mut tick, true)?;
    if canceled.action != DmaBusAction::Cpu || canceled.cpu_halted || canceled.dmc_phase.is_some() {
        return Err(format!(
            "DMC halted after cancellation before halt: {canceled:?}"
        ));
    }

    let mut after_halt = DmaUnit::new(true);
    after_halt
        .request_dmc(DmcFetchRequest { address: 0xC123 })
        .map_err(|error| error.to_string())?;
    let mut tick = 0;
    let halt = step(&mut after_halt, &mut tick, true)?;
    if halt.dmc_phase != Some(DmcDmaPhase::Halt) || !after_halt.cancel_dmc() {
        return Err(format!("DMC did not enter its halt phase: {halt:?}"));
    }
    let abort = step(&mut after_halt, &mut tick, true)?;
    if abort.action != (DmaBusAction::CpuDummyRead { address: 0x4016 })
        || !abort.cpu_halted
        || abort.dmc_phase.is_some()
    {
        return Err(format!(
            "DMC abort did not consume one final halted cycle: {abort:?}"
        ));
    }
    let resumed = step(&mut after_halt, &mut tick, true)?;
    if resumed.action != DmaBusAction::Cpu || resumed.cpu_halted {
        return Err(format!("CPU did not resume after DMC abort: {resumed:?}"));
    }
    Ok(())
}

fn assert_pal_dmc_opcode_halt() -> Result<(), String> {
    let mut unit = DmaUnit::new(true);
    unit.set_dmc_halt_on_opcode(true);
    unit.request_dmc(DmcFetchRequest { address: 0xC123 })
        .map_err(|error| error.to_string())?;
    let data_read = unit.next_cycle(cpu_read_address(0, 0x8000))?;
    if data_read.action != DmaBusAction::Cpu || data_read.cpu_halted {
        return Err(format!(
            "PAL DMC halted on a non-opcode read: {data_read:?}"
        ));
    }
    let opcode_read = unit.next_cycle(cpu_opcode_read(1, 0x8001))?;
    if opcode_read.dmc_phase != Some(DmcDmaPhase::Halt) || !opcode_read.cpu_halted {
        return Err(format!(
            "PAL DMC did not halt on the next opcode read: {opcode_read:?}"
        ));
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    assert_oam_alignment(true, 513)?;
    assert_oam_alignment(false, 514)?;
    assert_dmc_length(true, 3)?;
    assert_dmc_length(false, 4)?;
    assert_start_collision(true)?;
    assert_start_collision(false)?;
    assert_middle_collision(0x80)?;
    assert_end_collision(254, 1)?;
    assert_end_collision(255, 3)?;
    assert_last_page_wins()?;
    assert_internal_register_conflicts()?;
    for write_cycles in 1..=3 {
        assert_delayed_halt(write_cycles)?;
    }
    assert_dmc_cancel()?;
    assert_pal_dmc_opcode_halt()?;
    println!(
        "PASS: OAM 513/514 cycles, DMC 3/4 cycles, start/middle/end collisions, last-page-wins, 1-3 write-cycle halt deferrals, DMC cancellation, and PAL opcode-only halt"
    );
    Ok(())
}
