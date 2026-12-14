//! NSF, NSFe and NSF2 readers.

mod error;
mod features;
mod header;
mod model;
mod nsfe;

pub use error::{NsfError, NsfWarning};
pub use features::FileFeatures;
pub use model::{
    ChunkId, FileVariant, Header, Metadata, NsfFile, PlayRates, Region, Regions, UnknownChunk,
    Vrc7Config, Vrc7Variant,
};

/// Parse an NSF-family image without executing it. Program bytes and raw chunk payloads
/// borrow from `bytes`. Inspect [`NsfFile::features`] before admitting a file for playback.
pub fn parse(bytes: &[u8]) -> Result<NsfFile<'_>, NsfError> {
    if bytes.starts_with(b"NSFE") {
        nsfe::parse(&bytes[4..])
    } else {
        header::parse(bytes)
    }
}
