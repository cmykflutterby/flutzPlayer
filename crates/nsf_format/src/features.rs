use crate::{FileVariant, NsfFile, Regions, Vrc7Variant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileFeatures {
    pub variant: FileVariant,
    /// Raw expansion requests, including bits not supported by the player.
    pub expansion_bits: u8,
    pub regions: Regions,
    pub irq: bool,
    pub non_returning_init: bool,
    pub suppressed_play: bool,
    pub mandatory_metadata: bool,
    pub banked: bool,
    pub mixe: bool,
    pub vrc7_variant: Option<Vrc7Variant>,
    pub unknown_mandatory_chunks: bool,
}

impl NsfFile<'_> {
    /// Describe requested features without deciding whether an engine can run them.
    pub fn features(&self) -> FileFeatures {
        let flags = self.header.nsf2_flags;
        FileFeatures {
            variant: self.variant,
            expansion_bits: self.header.expansion_bits,
            regions: self.header.regions,
            irq: flags & 0x10 != 0,
            non_returning_init: flags & 0x20 != 0,
            suppressed_play: flags & 0x40 != 0,
            mandatory_metadata: flags & 0x80 != 0,
            banked: self.header.banks.is_some(),
            mixe: self.chunk_ids.contains(b"mixe"),
            vrc7_variant: self.metadata.vrc7.as_ref().map(|vrc7| vrc7.variant),
            unknown_mandatory_chunks: self.unknown_chunks.iter().any(|chunk| chunk.mandatory),
        }
    }
}
