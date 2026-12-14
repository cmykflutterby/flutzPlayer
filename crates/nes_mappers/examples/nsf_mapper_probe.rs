use std::{env, fs, path::PathBuf};

use nes_hardware::{CpuAccessKind, CpuRead, CpuWrite, MasterTick, NullEventSink, ResetKind};
use nes_mappers::{CartridgeMemory, Mapper, MapperId, NsfConfig, NsfMapper};

fn cpu_read(mapper: &mut NsfMapper, memory: &CartridgeMemory, address: u16) -> u8 {
    mapper
        .cpu_read(
            memory,
            CpuRead {
                address,
                at: MasterTick::ZERO,
                kind: CpuAccessKind::Data,
            },
        )
        .resolve(0)
}

fn cpu_write(mapper: &mut NsfMapper, memory: &mut CartridgeMemory, address: u16, value: u8) {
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

fn example_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    Ok(crate_dir
        .parent()
        .and_then(|path| path.parent())
        .ok_or("crate is not under workspace crates")?
        .join("_local")
        .join("nsf-examples"))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cases = [
        ("Mega Man 2", [0, 1, 2, 3, 4, 0, 0, 0]),
        ("Teenage Mutant Ninja Turtles III", [8, 8, 0, 1, 1, 2, 8, 8]),
        (
            "Teenage Mutant Ninja Turtles II",
            [0, 0, 0, 0, 8, 9, 10, 11],
        ),
    ];
    let dir = example_dir()?;
    let mut verified = 0;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("nsf") {
            continue;
        }
        let Some((_, expected)) = cases.iter().find(|(prefix, _)| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        }) else {
            continue;
        };
        let bytes = fs::read(&path)?;
        let banks: [u8; 8] = bytes
            .get(0x70..0x78)
            .ok_or("truncated NSF header")?
            .try_into()?;
        if &banks != expected {
            return Err(format!("{} bank header mismatch: {banks:02x?}", path.display()).into());
        }
        let config = NsfConfig {
            load_address: u16::from_le_bytes([bytes[8], bytes[9]]),
            bank_init: banks,
            banked: true,
            fds_audio: false,
            irq_enabled: false,
            vrc6_enabled: false,
        };
        let mut prg = vec![0; 256 * 0x1000];
        for bank in 0..256 {
            let start = bank * 0x1000;
            prg[start..start + 0x1000].fill(bank as u8);
        }
        let mut memory = CartridgeMemory::new(prg, vec![], 0);
        let mut mapper = NsfMapper::new(config.clone());
        if mapper.id() != MapperId::Nsf {
            return Err("NSF mapper id mismatch".into());
        }
        for (slot, &bank) in banks.iter().enumerate() {
            if cpu_read(&mut mapper, &memory, 0x8000 + (slot as u16) * 0x1000) != bank {
                return Err(format!("{} bank slot {slot} mismatch", path.display()).into());
            }
        }
        let checkpoint = mapper.checkpoint();
        mapper.cpu_write(
            &mut memory,
            CpuWrite {
                address: 0x5ff8,
                value: 0x2a,
                at: MasterTick::ZERO,
                kind: CpuAccessKind::Data,
            },
        );
        if cpu_read(&mut mapper, &memory, 0x8000) != 0x2a {
            return Err("NSF bank register write did not switch PRG".into());
        }
        mapper.restore(&checkpoint)?;
        if cpu_read(&mut mapper, &memory, 0x8000) != banks[0] {
            return Err("NSF bank checkpoint restore mismatch".into());
        }
        let image = [0x12, 0x34, 0x56];
        let padded = CartridgeMemory::nsf_non_banked(&image, 0x8123).ok_or("padding failed")?;
        let unbanked = NsfMapper::new(NsfConfig {
            load_address: 0x8123,
            bank_init: [0; 8],
            banked: false,
            fds_audio: false,
            irq_enabled: false,
            vrc6_enabled: false,
        });
        if unbanked.cpu_peek(&padded, 0x8123).resolve(0) != 0x12
            || unbanked.cpu_peek(&padded, 0x8125).resolve(0) != 0x56
        {
            return Err("NSF non-banked padded load layout mismatch".into());
        }
        verified += 1;
    }
    if verified != cases.len() {
        return Err(format!("verified {verified} of {} banked examples", cases.len()).into());
    }
    let image: Vec<_> = (0..4).flat_map(|bank| vec![bank; 0x1000]).collect();
    let mut fds_memory =
        CartridgeMemory::nsf_fds_banked(&image, 0x8000).ok_or("FDS bank layout failed")?;
    let mut fds = NsfMapper::new(NsfConfig {
        load_address: 0x8000,
        bank_init: [0, 1, 2, 3, 0, 1, 2, 3],
        banked: true,
        fds_audio: true,
        irq_enabled: false,
        vrc6_enabled: false,
    });
    if cpu_read(&mut fds, &fds_memory, 0x6000) != 2 || cpu_read(&mut fds, &fds_memory, 0x7000) != 3
    {
        return Err("FDS lower banks did not initialize from header slots 6 and 7".into());
    }
    cpu_write(&mut fds, &mut fds_memory, 0x8000, 0xa0);
    if cpu_read(&mut fds, &fds_memory, 0xc000) != 0xa0 {
        return Err("FDS upper RAM writes must be visible through aliases".into());
    }
    cpu_write(&mut fds, &mut fds_memory, 0x6000, 0xb2);
    if cpu_read(&mut fds, &fds_memory, 0xa000) != 0xb2 {
        return Err("FDS lower RAM writes must be visible through upper aliases".into());
    }
    cpu_write(&mut fds, &mut fds_memory, 0xf000, 0xff);
    if cpu_read(&mut fds, &fds_memory, 0x7000) != 3 {
        return Err("FDS writes at $E000-$FFFF must be ignored".into());
    }
    let checkpoint = fds.checkpoint();
    cpu_write(&mut fds, &mut fds_memory, 0x5ff6, 0);
    if cpu_read(&mut fds, &fds_memory, 0x6000) != 0xa0 {
        return Err("FDS lower bank switch did not select shared bank".into());
    }
    fds.restore(&checkpoint)?;
    if cpu_read(&mut fds, &fds_memory, 0x6000) != 0xb2 {
        return Err("FDS checkpoint did not restore lower bank".into());
    }
    cpu_write(&mut fds, &mut fds_memory, 0x5ff6, 0);
    fds.reset(ResetKind::Soft);
    if cpu_read(&mut fds, &fds_memory, 0x6000) != 0xb2 {
        return Err("FDS reset did not restore initial lower bank".into());
    }

    let mut unbanked_memory = CartridgeMemory::nsf_non_banked(&[0xa1, 0xb2, 0xc3], 0x7fff)
        .ok_or("unbanked FDS load failed")?;
    let mut unbanked_fds = NsfMapper::new(NsfConfig {
        load_address: 0x7fff,
        bank_init: [0; 8],
        banked: false,
        fds_audio: true,
        irq_enabled: false,
        vrc6_enabled: false,
    });
    if cpu_read(&mut unbanked_fds, &unbanked_memory, 0x7fff) != 0xa1
        || cpu_read(&mut unbanked_fds, &unbanked_memory, 0x8000) != 0xb2
    {
        return Err("FDS unbanked image did not cross $8000 correctly".into());
    }
    cpu_write(&mut unbanked_fds, &mut unbanked_memory, 0x8001, 0x55);
    if cpu_read(&mut unbanked_fds, &unbanked_memory, 0x8001) != 0x55 {
        return Err("FDS unbanked upper RAM write was lost".into());
    }
    if CartridgeMemory::nsf_non_banked(&[0; 2], 0xffff).is_some()
        || CartridgeMemory::nsf_non_banked(&[0], 0x5fff).is_some()
    {
        return Err("invalid unbanked load accepted".into());
    }
    let mut irq = NsfMapper::new(NsfConfig {
        load_address: 0x8000,
        bank_init: [0; 8],
        banked: false,
        fds_audio: false,
        irq_enabled: true,
        vrc6_enabled: false,
    });
    let mut irq_memory = CartridgeMemory::new(vec![0; 0x8000], vec![], 0);
    cpu_write(&mut irq, &mut irq_memory, 0x401b, 0x30);
    cpu_write(&mut irq, &mut irq_memory, 0x401c, 0x00);
    cpu_write(&mut irq, &mut irq_memory, 0x401d, 0x01);
    let mut sink = NullEventSink;
    for cycle in 0..=0x30 {
        let result = irq.clock_cpu(MasterTick::ZERO, &mut sink)?;
        if result.irq != (cycle == 0x30) {
            return Err(format!("NSF2 IRQ timer asserted on unexpected cycle {cycle}").into());
        }
    }
    let irq_checkpoint = irq.checkpoint();
    if cpu_read(&mut irq, &irq_memory, 0x401d) != 0x81
        || irq.clock_cpu(MasterTick::ZERO, &mut sink)?.irq
    {
        return Err("NSF2 IRQ status read did not acknowledge the cartridge timer".into());
    }
    irq.restore(&irq_checkpoint)?;
    if cpu_read(&mut irq, &irq_memory, 0x401d) != 0x81 {
        return Err("NSF2 IRQ mapper checkpoint did not restore timer state".into());
    }
    irq.reset(ResetKind::Soft);
    if cpu_read(&mut irq, &irq_memory, 0x401d) != 0 {
        return Err("NSF mapper reset did not clear the NSF2 timer".into());
    }
    let padded = CartridgeMemory::nsf_fds_banked(&[0x5a], 0x8123).ok_or("FDS padding failed")?;
    if padded.prg_ram.get(0x123) != Some(&0x5a) {
        return Err("FDS bank image was not padded to the load-address offset".into());
    }
    println!("PASS: NSF bank tables, FDS aliases, and cartridge-side NSF2 IRQ timer");
    Ok(())
}
