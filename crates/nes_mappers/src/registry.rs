//! Mapper construction and the list of implemented identifiers.

use crate::{Mapper, MapperError, MapperId, Nrom, NromMirroring, NsfConfig, NsfMapper};
#[cfg(feature = "vrc6")]
use crate::{Vrc6Mapper, Vrc6Variant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardConfig {
    Nrom { mirroring: NromMirroring },
    Nsf(NsfConfig),
    Vrc6,
}

pub fn supported_mappers() -> &'static [MapperId] {
    #[cfg(feature = "vrc6")]
    {
        return &[
            MapperId::INes {
                number: 0,
                submapper: 0,
            },
            MapperId::INes {
                number: 24,
                submapper: 0,
            },
            MapperId::INes {
                number: 26,
                submapper: 0,
            },
            MapperId::Nsf,
        ];
    }

    #[cfg(not(feature = "vrc6"))]
    &[
        MapperId::INes {
            number: 0,
            submapper: 0,
        },
        MapperId::Nsf,
    ]
}

pub fn create_mapper(id: MapperId, config: &BoardConfig) -> Result<Box<dyn Mapper>, MapperError> {
    match (id, config) {
        (
            MapperId::INes {
                number: 0,
                submapper: 0,
            },
            BoardConfig::Nrom { mirroring },
        ) => Ok(Box::new(Nrom::new(*mirroring))),
        (MapperId::Nsf, BoardConfig::Nsf(config)) => Ok(Box::new(NsfMapper::new(config.clone()))),
        #[cfg(feature = "vrc6")]
        (
            MapperId::INes {
                number: 24,
                submapper: 0,
            },
            BoardConfig::Vrc6,
        ) => Ok(Box::new(Vrc6Mapper::new(Vrc6Variant::Mapper24))),
        #[cfg(feature = "vrc6")]
        (
            MapperId::INes {
                number: 26,
                submapper: 0,
            },
            BoardConfig::Vrc6,
        ) => Ok(Box::new(Vrc6Mapper::new(Vrc6Variant::Mapper26))),
        (id, _) if supported_mappers().contains(&id) => Err(MapperError::InvalidConfig),
        (id, _) => Err(MapperError::Unsupported(id)),
    }
}
