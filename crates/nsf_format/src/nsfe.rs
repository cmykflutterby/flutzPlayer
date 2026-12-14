use crate::{
    header::word, model::decode_text, FileVariant, Header, NsfError, NsfFile, NsfWarning,
    PlayRates, Region, Regions, UnknownChunk, Vrc7Config, Vrc7Variant,
};

pub(crate) fn parse(bytes: &[u8]) -> Result<NsfFile<'_>, NsfError> {
    let mut file = NsfFile::new(
        FileVariant::Nsfe,
        Header {
            songs: 0,
            starting_song: 0,
            load_address: 0,
            init_address: 0,
            play_address: 0,
            region_byte: 0,
            regions: Regions::from_header(0),
            rates: PlayRates::default(),
            expansion_bits: 0,
            banks: None,
            nsf2_flags: 0,
        },
        &[],
    );
    read_chunks(&mut file, bytes, 4)?;
    file.validate()
}

pub(crate) fn read_chunks<'a>(
    file: &mut NsfFile<'a>,
    mut bytes: &'a [u8],
    mut offset: usize,
) -> Result<(), NsfError> {
    let standalone = file.variant == FileVariant::Nsfe;
    let (mut info, mut data, mut end) = (false, false, false);
    while !bytes.is_empty() {
        let (header, rest) = bytes
            .split_first_chunk::<8>()
            .ok_or(NsfError::TruncatedChunkHeader { offset })?;
        let [a, b, c, d, i, j, k, l] = *header;
        let id = [i, j, k, l];
        let malformed = NsfError::MalformedChunk { id, offset };
        let size = u32::from_le_bytes([a, b, c, d]) as usize;
        let (chunk, tail) = rest
            .split_at_checked(size)
            .ok_or_else(|| malformed.clone())?;

        if !standalone && matches!(&id, b"INFO" | b"DATA" | b"BANK" | b"NSF2") {
            return Err(NsfError::ForbiddenChunk { id, offset });
        }
        file.chunk_ids.push(id);
        let header = &mut file.header;
        let meta = &mut file.metadata;
        match &id {
            b"INFO" => {
                if info {
                    return Err(NsfError::DuplicateChunk { id, offset });
                }
                if chunk.len() < 9 {
                    return Err(malformed);
                }
                header.load_address = word(chunk, 0);
                header.init_address = word(chunk, 2);
                header.play_address = word(chunk, 4);
                header.region_byte = chunk[6];
                header.regions = Regions::from_header(chunk[6]);
                header.expansion_bits = chunk[7];
                header.songs = chunk[8];
                header.starting_song = chunk.get(9).copied().unwrap_or(0);
                info = true;
            }
            b"DATA" => {
                if data {
                    return Err(NsfError::DuplicateChunk { id, offset });
                }
                if !info {
                    return Err(malformed);
                }
                file.program = chunk;
                data = true;
            }
            b"BANK" => {
                let mut banks = [0; 8];
                let count = chunk.len().min(banks.len());
                banks[..count].copy_from_slice(&chunk[..count]);
                header.banks = Some(banks);
            }
            b"RATE" => {
                if chunk.len() < 2 {
                    return Err(malformed);
                }
                header.rates.ntsc_us = word(chunk, 0);
                if chunk.len() >= 4 {
                    header.rates.pal_us = word(chunk, 2);
                }
                header.rates.dendy_us = if chunk.len() >= 6 { word(chunk, 4) } else { 0 };
            }
            b"NSF2" => header.nsf2_flags = *chunk.first().ok_or(malformed)?,
            b"VRC7" => {
                let Some((&variant, patches)) = chunk.split_first() else {
                    return Err(malformed);
                };
                if !matches!(patches.len(), 0 | 128 | 152) {
                    return Err(malformed);
                }
                meta.vrc7 = Some(Vrc7Config {
                    variant: match variant {
                        0 => Vrc7Variant::Vrc7,
                        1 => Vrc7Variant::Ym2413,
                        other => Vrc7Variant::Unknown(other),
                    },
                    patches,
                });
            }
            b"mixe" => {
                let records = chunk.as_chunks::<3>();
                if !records.1.is_empty() {
                    return Err(malformed);
                }
                for &[device, lo, hi] in records.0 {
                    meta.mix_millibels
                        .insert(device, i16::from_le_bytes([lo, hi]));
                }
            }
            b"auth" => {
                check_string_list(chunk, &malformed)?;
                for (field, raw) in [
                    &mut meta.title,
                    &mut meta.artist,
                    &mut meta.copyright,
                    &mut meta.ripper,
                ]
                .into_iter()
                .zip(strings(chunk))
                {
                    *field = (!raw.is_empty()).then(|| decode_text(raw));
                }
            }
            b"tlbl" | b"taut" => {
                check_string_list(chunk, &malformed)?;
                let values = strings(chunk).take(255).map(decode_text).collect();
                if &id == b"tlbl" {
                    meta.track_labels = values;
                } else {
                    meta.track_authors = values;
                }
            }
            b"time" | b"fade" => {
                let values = chunk
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .take(255)
                    .copied()
                    .map(i32::from_le_bytes)
                    .collect();
                if &id == b"time" {
                    meta.times_ms = values;
                } else {
                    meta.fades_ms = values;
                }
            }
            b"plst" => meta.playlist = Some(chunk),
            b"psfx" => meta.sound_effect_tracks = chunk,
            b"text" => meta.text = Some(decode_text(strings(chunk).next().unwrap_or_default())),
            b"regn" => {
                if standalone && !info {
                    return Err(malformed);
                }
                header.regions = Regions {
                    mask: *chunk.first().ok_or(malformed)?,
                    preferred: match chunk.get(1) {
                        Some(0) => Some(Region::Ntsc),
                        Some(1) => Some(Region::Pal),
                        Some(2) => Some(Region::Dendy),
                        _ => None,
                    },
                };
            }
            b"NEND" => {
                end = true;
                break;
            }
            _ => {
                let mandatory = id[0].is_ascii_uppercase();
                file.unknown_chunks.push(UnknownChunk {
                    id,
                    offset,
                    data: chunk,
                    mandatory,
                });
                file.warnings.push(NsfWarning::UnknownChunk {
                    id,
                    offset,
                    mandatory,
                });
            }
        }
        offset += 8 + size;
        bytes = tail;
    }
    if standalone {
        for (found, id) in [(info, *b"INFO"), (data, *b"DATA"), (end, *b"NEND")] {
            if !found {
                return Err(NsfError::MissingChunk(id));
            }
        }
    }
    // Standalone NSFe requires NEND. Appended metadata can end at a complete
    // chunk boundary, as in the pinned NSF1 and NSF2 reference files.
    let count = usize::from(file.header.songs);
    file.metadata.track_labels.truncate(count);
    file.metadata.track_authors.truncate(count);
    file.metadata.times_ms.truncate(count);
    file.metadata.fades_ms.truncate(count);
    Ok(())
}

fn strings(chunk: &[u8]) -> impl Iterator<Item = &[u8]> {
    chunk
        .split_inclusive(|&b| b == 0)
        .map(|s| s.strip_suffix(b"\0").unwrap_or(s))
}

fn check_string_list(chunk: &[u8], error: &NsfError) -> Result<(), NsfError> {
    if chunk.is_empty() || chunk.ends_with(b"\0") {
        Ok(())
    } else {
        Err(error.clone())
    }
}
