use nes_hardware::{CpuRead, CpuWrite, MasterTick, PpuRead, PpuWrite, ResetKind};
use nes_mappers::{
    create_mapper, BoardConfig, CartridgeMemory, Mapper, MapperError, MapperId, Mirroring, Nrom,
    NromMirroring,
};

fn read_cpu(mapper: &mut Nrom, memory: &CartridgeMemory, address: u16) -> u8 {
    mapper
        .cpu_read(
            memory,
            CpuRead {
                address,
                at: MasterTick::ZERO,
                kind: nes_hardware::CpuAccessKind::Data,
            },
        )
        .resolve(0)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let nrom_config = BoardConfig::Nrom {
        mirroring: NromMirroring::Horizontal,
    };
    if !matches!(
        create_mapper(
            MapperId::INes {
                number: 1,
                submapper: 0
            },
            &nrom_config
        ),
        Err(MapperError::Unsupported(MapperId::INes {
            number: 1,
            submapper: 0
        }))
    ) {
        return Err("unsupported mapper did not return MapperError::Unsupported".into());
    }
    if !matches!(
        create_mapper(MapperId::Nsf, &nrom_config),
        Err(MapperError::InvalidConfig)
    ) {
        return Err("mapper/config mismatch was not rejected".into());
    }
    for (mirroring, expected) in [
        (NromMirroring::Horizontal, Mirroring::Horizontal),
        (NromMirroring::Vertical, Mirroring::Vertical),
    ] {
        for prg_len in [0x4000, 0x8000] {
            let mut prg: Vec<u8> = (0..prg_len).map(|i| (i / 0x1000) as u8).collect();
            if prg_len == 0x4000 {
                prg.fill(0x5a);
            }
            let mut memory = CartridgeMemory::new(prg, vec![], 0x2000);
            let mut mapper = Nrom::new(mirroring);
            if mapper.mirroring() != expected {
                return Err("NROM mirroring mismatch".into());
            }
            if read_cpu(&mut mapper, &memory, 0x8000) != if prg_len == 0x4000 { 0x5a } else { 0 } {
                return Err("NROM first PRG window mismatch".into());
            }
            if read_cpu(&mut mapper, &memory, 0xc000) != if prg_len == 0x4000 { 0x5a } else { 4 } {
                return Err("NROM second PRG window mismatch".into());
            }
            mapper.cpu_write(
                &mut memory,
                CpuWrite {
                    address: 0x6001,
                    value: 0xa5,
                    at: MasterTick::ZERO,
                    kind: nes_hardware::CpuAccessKind::Data,
                },
            );
            if read_cpu(&mut mapper, &memory, 0x6001) != 0xa5 {
                return Err("NROM PRG RAM read/write mismatch".into());
            }
            mapper.ppu_write(
                &mut memory,
                PpuWrite {
                    address: 0x1234,
                    value: 0x7c,
                    at: MasterTick::ZERO,
                },
            );
            if mapper
                .ppu_read(
                    &memory,
                    PpuRead {
                        address: 0x1234,
                        at: MasterTick::ZERO,
                    },
                )
                .resolve(0)
                != 0x7c
            {
                return Err("NROM CHR RAM read/write mismatch".into());
            }
            let checkpoint = mapper.checkpoint();
            mapper.reset(ResetKind::Soft);
            mapper.restore(&checkpoint)?;
        }
    }
    println!("PASS: NROM 16/32 KiB PRG, horizontal/vertical mirroring, RAM and checkpoint");
    Ok(())
}
