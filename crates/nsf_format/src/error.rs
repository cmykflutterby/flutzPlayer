use crate::ChunkId;
use std::{error::Error, fmt};

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NsfError {
    Truncated { needed: usize, available: usize },
    BadMagic,
    UnsupportedVersion(u8),
    OutOfBounds { field: &'static str },
    InvalidLoadAddress(u16),
    InvalidSongCount,
    InvalidStartingSong { index: u8, songs: u8 },
    ProgramTooLarge { size: usize, limit: usize },
    MalformedChunk { id: ChunkId, offset: usize },
    TruncatedChunkHeader { offset: usize },
    DuplicateChunk { id: ChunkId, offset: usize },
    ForbiddenChunk { id: ChunkId, offset: usize },
    MissingChunk(ChunkId),
    MissingRequiredMetadata,
}

impl fmt::Display for NsfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { needed, available } => {
                write!(f, "need {needed} bytes, only {available} available")
            }
            Self::BadMagic => f.write_str("not an NSF or NSFe image"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported NSF version {version}"),
            Self::OutOfBounds { field } => write!(f, "{field} is out of bounds"),
            Self::InvalidLoadAddress(addr) => write!(f, "load address ${addr:04X} is below $8000"),
            Self::InvalidSongCount => f.write_str("song count is zero"),
            Self::InvalidStartingSong { index, songs } => {
                write!(f, "starting song index {index} is outside {songs} songs")
            }
            Self::ProgramTooLarge { size, limit } => {
                write!(f, "program length {size} exceeds addressable size {limit}")
            }
            Self::MalformedChunk { id, offset } => write!(f, "malformed chunk {id:?} at {offset}"),
            Self::TruncatedChunkHeader { offset } => {
                write!(f, "truncated chunk header at {offset}")
            }
            Self::DuplicateChunk { id, offset } => write!(f, "duplicate chunk {id:?} at {offset}"),
            Self::ForbiddenChunk { id, offset } => write!(f, "forbidden chunk {id:?} at {offset}"),
            Self::MissingChunk(id) => write!(f, "missing required chunk {id:?}"),
            Self::MissingRequiredMetadata => f.write_str("missing required NSF2 metadata"),
        }
    }
}

impl Error for NsfError {}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NsfWarning {
    UnknownChunk {
        id: ChunkId,
        offset: usize,
        mandatory: bool,
    },
}
