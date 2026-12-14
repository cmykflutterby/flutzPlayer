use nes_hardware::event::vrc6::Vrc6Event;
use nes_hardware::{
    AudioEventPayload, BoundedEventBuffer, BusRead, ChipEvent, CpuAccessKind, CpuRead, CpuWrite,
    MasterTick, NullEventSink,
};
use nes_mappers::{
    create_mapper, supported_mappers, BoardConfig, CartridgeMemory, Mapper, MapperCycleResult,
    MapperId,
};

fn read(mapper: &mut dyn Mapper, memory: &CartridgeMemory, address: u16) -> BusRead {
    mapper.cpu_read(
        memory,
        CpuRead {
            address,
            at: MasterTick::ZERO,
            kind: CpuAccessKind::Data,
        },
    )
}

fn write(mapper: &mut dyn Mapper, memory: &mut CartridgeMemory, address: u16, value: u8) {
    mapper.cpu_write(
        memory,
        CpuWrite {
            address,
            value,
            at: MasterTick::ZERO,
            kind: CpuAccessKind::Data,
        },
    );
}

fn clock(
    mapper: &mut dyn Mapper,
    cycles: usize,
) -> Result<MapperCycleResult, Box<dyn std::error::Error>> {
    let mut sink = NullEventSink;
    let mut result = MapperCycleResult::default();
    for _ in 0..cycles {
        result = mapper.clock_cpu(MasterTick::ZERO, &mut sink)?;
    }
    Ok(result)
}

fn memory() -> CartridgeMemory {
    let prg = (0..32).flat_map(|bank| vec![bank as u8; 0x2000]).collect();
    let chr = (0..16).flat_map(|bank| vec![bank as u8; 0x0400]).collect();
    CartridgeMemory::new(prg, chr, 0)
}

fn create_vrc6_mapper(number: u16) -> Result<Box<dyn Mapper>, Box<dyn std::error::Error>> {
    let id = MapperId::INes {
        number,
        submapper: 0,
    };
    if !supported_mappers().contains(&id) {
        return Err(format!("mapper {number} is not registered").into());
    }
    Ok(create_mapper(id, &BoardConfig::Vrc6)?)
}

fn scanline_irq(latch: u8, expected_cycle: usize) -> Result<(), Box<dyn std::error::Error>> {
    let mut mapper = create_vrc6_mapper(24)?;
    let mut mem = memory();
    write(mapper.as_mut(), &mut mem, 0xf000, latch);
    write(mapper.as_mut(), &mut mem, 0xf001, 0x03);
    let mut sink = NullEventSink;
    for cycle in 1..=expected_cycle {
        let irq = mapper.clock_cpu(MasterTick::ZERO, &mut sink)?.irq;
        if irq != (cycle == expected_cycle) {
            return Err(format!(
                "scanline IRQ for latch ${latch:02X} asserted at unexpected cycle {cycle}"
            )
            .into());
        }
    }
    if latch != 0xfe {
        return Ok(());
    }

    write(mapper.as_mut(), &mut mem, 0xf002, 0);
    if !clock(mapper.as_mut(), 227)?.irq {
        return Err("scanline IRQ did not repeat after acknowledge-enable".into());
    }
    Ok(())
}

fn cycle_irq(latch: u8, until: usize) -> Result<(), Box<dyn std::error::Error>> {
    let mut mapper = create_vrc6_mapper(24)?;
    let mut mem = memory();
    write(mapper.as_mut(), &mut mem, 0xf000, latch);
    write(mapper.as_mut(), &mut mem, 0xf001, 0x07);
    if until > 1 && clock(mapper.as_mut(), until - 1)?.irq {
        return Err(format!("cycle IRQ for latch ${latch:02X} asserted too early").into());
    }
    if !clock(mapper.as_mut(), 1)?.irq {
        return Err(format!("cycle IRQ for latch ${latch:02X} did not assert").into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut mem = memory();
    let mut mapper = create_vrc6_mapper(24)?;
    if mapper.id()
        != (MapperId::INes {
            number: 24,
            submapper: 0,
        })
    {
        return Err("mapper 24 factory identity mismatch".into());
    }

    write(mapper.as_mut(), &mut mem, 0x8000, 3);
    write(mapper.as_mut(), &mut mem, 0xc000, 5);
    for (address, expected) in [(0x8000, 6), (0xa000, 7), (0xc000, 5), (0xe000, 31)] {
        if read(mapper.as_mut(), &mem, address) != BusRead::full(expected) {
            return Err(format!("PRG bank at ${address:04X} mismatch").into());
        }
    }

    for slot in 0..8u16 {
        let address = if slot < 4 {
            0xd000 + slot
        } else {
            0xe000 + slot - 4
        };
        write(mapper.as_mut(), &mut mem, address, (slot + 4) as u8);
        let ppu_address = slot * 0x0400;
        if mapper.ppu_read(
            &mem,
            nes_hardware::PpuRead {
                address: ppu_address,
                at: MasterTick::ZERO,
            },
        ) != BusRead::full((slot + 4) as u8)
        {
            return Err(format!("CHR bank {slot} mismatch").into());
        }
    }

    write(mapper.as_mut(), &mut mem, 0xb003, 0x04);
    if mapper.mirroring() != nes_mappers::Mirroring::Horizontal {
        return Err("$B003 horizontal mirroring mismatch".into());
    }
    if read(mapper.as_mut(), &mem, 0x6000) != BusRead::OPEN {
        return Err("PRG RAM should be disabled before $B003 bit 7 is set".into());
    }
    write(mapper.as_mut(), &mut mem, 0x6000, 0x5a);
    write(mapper.as_mut(), &mut mem, 0xb003, 0x80);
    write(mapper.as_mut(), &mut mem, 0x6000, 0xa5);
    if read(mapper.as_mut(), &mem, 0x6000) != BusRead::full(0xa5) {
        return Err("enabled PRG RAM write/read mismatch".into());
    }

    let checkpoint = mapper.checkpoint();
    write(mapper.as_mut(), &mut mem, 0x8000, 1);
    mapper.restore(&checkpoint)?;
    if read(mapper.as_mut(), &mem, 0x8000) != BusRead::full(6) {
        return Err("mapper checkpoint did not restore PRG banking".into());
    }

    let mut variant_b = create_vrc6_mapper(26)?;
    let mut variant_b_mem = memory();
    variant_b_mem.prg_rom[1] = 0x11;
    variant_b_mem.prg_rom[2] = 0x22;
    if read(variant_b.as_mut(), &variant_b_mem, 0x8001) != BusRead::full(0x11)
        || read(variant_b.as_mut(), &variant_b_mem, 0x8002) != BusRead::full(0x22)
    {
        return Err("mapper 26 swapped CPU PRG data address lines".into());
    }
    let mut events = BoundedEventBuffer::with_capacity(256);
    variant_b.cpu_write_with_sink(
        &mut variant_b_mem,
        CpuWrite {
            address: 0x9002,
            value: 0x35,
            at: MasterTick::ZERO,
            kind: CpuAccessKind::Data,
        },
        &mut events,
    )?;
    variant_b.clock_cpu(MasterTick::ZERO, &mut events)?;
    if !events.as_slice().iter().any(|event| {
        matches!(
            event.payload,
            AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::RegisterPeriod(0x35)))
        )
    }) {
        return Err("mapper 26 did not swap A0/A1 for its pulse period register".into());
    }

    cycle_irq(0xfe, 2)?;
    cycle_irq(0x00, 256)?;
    scanline_irq(0xfe, 228)?;
    scanline_irq(0x00, 29099)?;

    let mut irq_mapper = create_vrc6_mapper(24)?;
    let mut irq_mem = memory();
    write(irq_mapper.as_mut(), &mut irq_mem, 0xf000, 0xfe);
    write(irq_mapper.as_mut(), &mut irq_mem, 0xf001, 0x07);
    clock(irq_mapper.as_mut(), 1)?;
    let irq_checkpoint = irq_mapper.checkpoint();
    if !clock(irq_mapper.as_mut(), 1)?.irq {
        return Err("IRQ checkpoint scenario did not reach its expected interrupt".into());
    }
    irq_mapper.restore(&irq_checkpoint)?;
    if !clock(irq_mapper.as_mut(), 1)?.irq {
        return Err("IRQ checkpoint did not restore the pending counter state".into());
    }

    let mut one_shot = create_vrc6_mapper(24)?;
    let mut one_shot_mem = memory();
    write(one_shot.as_mut(), &mut one_shot_mem, 0xf000, 0xfe);
    write(one_shot.as_mut(), &mut one_shot_mem, 0xf001, 0x06);
    clock(one_shot.as_mut(), 2)?;
    write(one_shot.as_mut(), &mut one_shot_mem, 0xf002, 0);
    if clock(one_shot.as_mut(), 8)?.irq {
        return Err("acknowledge did not disable one-shot IRQ".into());
    }
    println!("PASS: VRC6 mapper 24/26 banking, CHR, PRG RAM, IRQ and checkpoint probes");
    Ok(())
}
