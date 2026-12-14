use crate::{
    model::decode_text, nsfe, FileVariant, Header, Metadata, NsfError, NsfFile, PlayRates, Regions,
};

pub(crate) fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

pub(crate) fn parse(bytes: &[u8]) -> Result<NsfFile<'_>, NsfError> {
    let Some((header, rest)) = bytes.split_first_chunk::<128>() else {
        return Err(NsfError::Truncated {
            needed: 128,
            available: bytes.len(),
        });
    };
    if !header.starts_with(b"NESM\x1a") {
        return Err(NsfError::BadMagic);
    }
    let variant = match header[5] {
        1 => FileVariant::Nsf1,
        2 => FileVariant::Nsf2,
        version => return Err(NsfError::UnsupportedVersion(version)),
    };
    let declared = u32::from_le_bytes([header[125], header[126], header[127], 0]) as usize;
    let size = if declared == 0 { rest.len() } else { declared };
    let (program, chunks) = rest.split_at_checked(size).ok_or(NsfError::Truncated {
        needed: 128 + size,
        available: bytes.len(),
    })?;
    let mut banks = [0; 8];
    banks.copy_from_slice(&header[112..120]);
    if header[6] == 0 {
        return Err(NsfError::InvalidSongCount);
    }
    let starting_song = header[7].checked_sub(1).ok_or(NsfError::OutOfBounds {
        field: "one-based starting song",
    })?;
    let nsf2_flags = if variant == FileVariant::Nsf2 {
        header[124]
    } else {
        0
    };
    if nsf2_flags & 0x80 != 0 && chunks.is_empty() {
        return Err(NsfError::MissingRequiredMetadata);
    }
    let mut file = NsfFile::new(
        variant,
        Header {
            songs: header[6],
            starting_song,
            load_address: word(header, 8),
            init_address: word(header, 10),
            play_address: word(header, 12),
            region_byte: header[122],
            regions: Regions::from_header(header[122]),
            rates: PlayRates {
                ntsc_us: word(header, 110),
                pal_us: word(header, 120),
                dendy_us: 0,
            },
            expansion_bits: header[123],
            banks: banks.iter().any(|&bank| bank != 0).then_some(banks),
            nsf2_flags,
        },
        program,
    );
    let text = |start| {
        let field: &[u8] = &header[start..start + 32];
        let field = field.split(|&b| b == 0).next().unwrap_or_default();
        (!field.is_empty()).then(|| decode_text(field))
    };
    file.metadata = Metadata {
        title: text(14),
        artist: text(46),
        copyright: text(78),
        ..Metadata::default()
    };
    nsfe::read_chunks(&mut file, chunks, 128 + size)?;
    file.validate()
}
