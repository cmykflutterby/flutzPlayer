use crate::{NsfError, NsfWarning};
use std::collections::BTreeMap;

pub type ChunkId = [u8; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileVariant {
    Nsf1,
    Nsfe,
    Nsf2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Ntsc,
    Pal,
    Dendy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Regions {
    /// NSFe region mask: bit 0 NTSC, bit 1 PAL, bit 2 Dendy.
    pub mask: u8,
    pub preferred: Option<Region>,
}

impl Regions {
    pub(crate) fn from_header(byte: u8) -> Self {
        let (mask, preferred) = match byte & 3 {
            0 => (1, None),
            1 => (2, None),
            2 => (3, Some(Region::Ntsc)),
            _ => (3, Some(Region::Pal)),
        };
        Self { mask, preferred }
    }

    pub fn supports(self, region: Region) -> bool {
        self.mask
            & match region {
                Region::Ntsc => 1,
                Region::Pal => 2,
                Region::Dendy => 4,
            }
            != 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayRates {
    pub ntsc_us: u16,
    pub pal_us: u16,
    pub dendy_us: u16,
}

impl PlayRates {
    /// Resolve default-rate sentinels. Dendy falls back to the resolved PAL rate.
    pub fn period_us(self, region: Region) -> u16 {
        match region {
            Region::Ntsc if self.ntsc_us == 0 => 16_639,
            Region::Ntsc => self.ntsc_us,
            Region::Pal if self.pal_us == 0 => 19_997,
            Region::Pal => self.pal_us,
            Region::Dendy if self.dendy_us == 0 => self.period_us(Region::Pal),
            Region::Dendy => self.dendy_us,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub songs: u8,
    /// Zero-based in all file variants.
    pub starting_song: u8,
    pub load_address: u16,
    pub init_address: u16,
    pub play_address: u16,
    /// Raw NSF header or NSFe INFO region byte, before `regn` overrides it.
    pub region_byte: u8,
    pub regions: Regions,
    pub rates: PlayRates,
    pub expansion_bits: u8,
    /// `None` for flat files; NSFe `BANK` can explicitly select all-zero banks.
    pub banks: Option<[u8; 8]>,
    /// Effective NSF2 flags; zero for NSF1, where the byte is reserved.
    pub nsf2_flags: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vrc7Variant {
    Vrc7,
    Ym2413,
    Unknown(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vrc7Config<'a> {
    pub variant: Vrc7Variant,
    /// Empty for the default instrument set.
    pub patches: &'a [u8],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata<'a> {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub copyright: Option<String>,
    pub ripper: Option<String>,
    pub track_labels: Vec<String>,
    pub track_authors: Vec<String>,
    /// Signed milliseconds; negative values request the player default.
    pub times_ms: Vec<i32>,
    pub fades_ms: Vec<i32>,
    pub playlist: Option<&'a [u8]>,
    pub sound_effect_tracks: &'a [u8],
    pub text: Option<String>,
    pub mix_millibels: BTreeMap<u8, i16>,
    pub vrc7: Option<Vrc7Config<'a>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownChunk<'a> {
    pub id: ChunkId,
    pub offset: usize,
    pub data: &'a [u8],
    pub mandatory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NsfFile<'a> {
    pub(crate) variant: FileVariant,
    pub(crate) header: Header,
    pub(crate) program: &'a [u8],
    pub(crate) metadata: Metadata<'a>,
    pub(crate) chunk_ids: Vec<ChunkId>,
    pub(crate) unknown_chunks: Vec<UnknownChunk<'a>>,
    pub(crate) warnings: Vec<NsfWarning>,
}

impl<'a> NsfFile<'a> {
    pub(crate) fn new(variant: FileVariant, header: Header, program: &'a [u8]) -> Self {
        Self {
            variant,
            header,
            program,
            metadata: Metadata::default(),
            chunk_ids: Vec::new(),
            unknown_chunks: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub(crate) fn validate(self) -> Result<Self, NsfError> {
        let header = &self.header;
        if header.load_address < 0x8000 {
            return Err(NsfError::InvalidLoadAddress(header.load_address));
        }
        if header.songs == 0 {
            return Err(NsfError::InvalidSongCount);
        }
        if header.starting_song >= header.songs {
            return Err(NsfError::InvalidStartingSong {
                index: header.starting_song,
                songs: header.songs,
            });
        }
        let limit = if header.banks.is_some() {
            256 * 4096 - usize::from(header.load_address & 0x0fff)
        } else {
            0x1_0000 - usize::from(header.load_address)
        };
        if self.program.len() > limit {
            return Err(NsfError::ProgramTooLarge {
                size: self.program.len(),
                limit,
            });
        }
        for (field, tracks) in [
            ("playlist", self.metadata.playlist.unwrap_or_default()),
            ("sound-effect tracks", self.metadata.sound_effect_tracks),
        ] {
            if tracks.iter().any(|&track| track >= header.songs) {
                return Err(NsfError::OutOfBounds { field });
            }
        }
        Ok(self)
    }

    pub fn variant(&self) -> FileVariant {
        self.variant
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn program(&self) -> &'a [u8] {
        self.program
    }

    pub fn metadata(&self) -> &Metadata<'a> {
        &self.metadata
    }

    pub fn chunk_ids(&self) -> &[ChunkId] {
        &self.chunk_ids
    }

    pub fn unknown_chunks(&self) -> &[UnknownChunk<'a>] {
        &self.unknown_chunks
    }

    pub fn warnings(&self) -> &[NsfWarning] {
        &self.warnings
    }
}

pub(crate) fn decode_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().copied().map(char::from).collect(),
    }
}
