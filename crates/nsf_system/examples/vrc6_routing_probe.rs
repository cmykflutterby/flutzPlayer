use nes_hardware::{
    AudioEventPayload, BoundedEventBuffer, BusRead, ChipId, CpuAccessKind, CpuWrite, MasterTick,
    Region,
};
use nsf_format::{parse, NsfFile};
use nsf_system::{NsfMachine, NsfMemory};

fn synthetic_nsf(expansion_bits: u8) -> Result<NsfFile<'static>, Box<dyn std::error::Error>> {
    synthetic_nsf_with_program(expansion_bits, &[])
}

fn synthetic_nsf_with_program(
    expansion_bits: u8,
    program: &[u8],
) -> Result<NsfFile<'static>, Box<dyn std::error::Error>> {
    let mut bytes = vec![0; 128 + 0x8000];
    bytes[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    bytes[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x01, 0x80]);
    bytes[123] = expansion_bits;
    bytes[128..].fill(0xa5);
    bytes[128..128 + program.len()].copy_from_slice(program);
    Ok(parse(Box::leak(bytes.into_boxed_slice()))?)
}

fn write(
    memory: &mut NsfMemory,
    events: &mut BoundedEventBuffer,
    address: u16,
    value: u8,
) -> Result<(), Box<dyn std::error::Error>> {
    memory.write_with_sink(
        CpuWrite {
            address,
            value,
            at: MasterTick::ZERO,
            kind: CpuAccessKind::Data,
        },
        events,
    )?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = synthetic_nsf(0x01)?;
    let mut memory = NsfMemory::load(&file)?;
    let mut events = BoundedEventBuffer::with_capacity(1024);
    if cfg!(feature = "vrc6") {
        if !memory.sidestep_report().chips.is_empty() {
            return Err("enabled VRC6 NSF was still reported as sidestepped".into());
        }
        memory.publish_snapshots(MasterTick::ZERO, &mut events)?;
        events.clear();
        write(&mut memory, &mut events, 0x9000, 0x0f)?;
        write(&mut memory, &mut events, 0x9002, 0x80)?;
        memory.clock_cpu(MasterTick::ZERO, &mut events)?;
        if memory.peek(0x9000) != BusRead::full(0xa5) {
            return Err("VRC6 writes must not hide or modify the mapped NSF program bytes".into());
        }
        if !events.as_slice().iter().any(|event| {
            event.channel.chip == ChipId::Vrc6
                && event.channel.index == 0
                && event.payload == AudioEventPayload::Volume(15)
        }) || !events.as_slice().iter().any(|event| {
            event.channel.chip == ChipId::Vrc6
                && event.channel.index == 0
                && event.payload == AudioEventPayload::Gate(true)
        }) {
            return Err("VRC6 NSF writes were not published through the audio event sink".into());
        }

        let checkpoint = memory.checkpoint();
        events.clear();
        write(&mut memory, &mut events, 0x9000, 0x02)?;
        memory.clock_cpu(MasterTick::ZERO, &mut events)?;
        memory.restore(&checkpoint)?;
        events.clear();
        memory.publish_snapshots(MasterTick::ZERO, &mut events)?;
        if !events.as_slice().iter().any(|event| {
            event.channel.chip == ChipId::Vrc6
                && event.channel.index == 0
                && matches!(
                    event.payload,
                    AudioEventPayload::Snapshot(snapshot) if snapshot.volume == 15
                )
        }) {
            return Err("VRC6 NSF checkpoint did not restore audio state".into());
        }

        let mut program = vec![0xa5; 0x100b];
        program[..4].copy_from_slice(&[0x20, 0x00, 0x90, 0x60]); // JSR $9000; RTS
        program[0x1000..].copy_from_slice(&[
            0xa9, 0x0f, 0x8d, 0x00, 0x90, 0xa9, 0x80, 0x8d, 0x02, 0x90, 0x60,
        ]);
        let machine_file = synthetic_nsf_with_program(0x01, &program)?;
        let mut machine = NsfMachine::new(&machine_file, Region::Ntsc)?;
        events.clear();
        machine.start_track(&machine_file, 0, &mut events)?;
        events.clear();
        for _ in 0..40 {
            machine.clock_cpu_cycle(&mut events)?;
        }
        if !events.as_slice().iter().any(|event| {
            event.channel.chip == ChipId::Vrc6
                && event.channel.index == 0
                && event.payload == AudioEventPayload::Volume(15)
        }) || !events.as_slice().iter().any(|event| {
            event.channel.chip == ChipId::Vrc6
                && event.channel.index == 0
                && event.payload == AudioEventPayload::Gate(true)
        }) {
            return Err("NSF code at $9000 did not execute and publish VRC6 writes".into());
        }
    } else if memory.sidestep_report().chips.len() != 1
        || memory.sidestep_report().chips[0].chip != ChipId::Vrc6
    {
        return Err("build without VRC6 did not report the requested chip as sidestepped".into());
    }

    let no_chip = synthetic_nsf(0)?;
    let memory = NsfMemory::load(&no_chip)?;
    if memory.peek(0x9000) != BusRead::full(0xa5) {
        return Err("NSF without VRC6 flag no longer exposes its program mapping".into());
    }
    println!("PASS: VRC6 NSF flag routing, event publication, snapshots and checkpoint");
    Ok(())
}
