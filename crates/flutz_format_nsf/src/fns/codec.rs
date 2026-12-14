use std::collections::BTreeSet;

use flutz_core::{FlutzError, Result};
use flutz_formats::{
    deserialize_preset_toml, serialize_preset_toml, MetadataField, SourceAudioBlock, TrackMetadata,
};
use nsf_format::{parse, FileVariant};

use super::model::{
    AnalysisRecord, FnsDefaults, FnsFile, FnsUnknownChunk, MasterMixerRecord, MixerSetRecord,
    MixerStripRecord, OptionalU64, PlayTick, RawEnum, SubsongRecord, TimingRecord,
};
use super::wire::{
    write_blob_into, write_bool, write_exact_4, write_f64, write_u64, write_utf8_into, Cursor,
};

pub const FNS_MAGIC: &[u8; 4] = b"FNSF";
pub const FNS_CHUNK_TABLE_MAGIC: &[u8; 4] = b"NIDX";
const HEADER_SIZE: usize = 52;
const TABLE_HEADER_SIZE: usize = 28;
const CHUNK_RECORD_SIZE: usize = 36;
const SILENCE_TIMEOUT_MARKER: &[u8; 4] = b"STMS";

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct FnsChunkId(pub [u8; 4]);

impl FnsChunkId {
    pub const NSRC: Self = Self(*b"NSRC");
    pub const META: Self = Self(*b"META");
    pub const NDEF: Self = Self(*b"NDEF");
    pub const SUBS: Self = Self(*b"SUBS");
    pub const NMIX: Self = Self(*b"NMIX");
    pub const PEQ: Self = Self(*b"PEQ ");
    pub const ANLS: Self = Self(*b"ANLS");

    fn is_known(id: [u8; 4]) -> bool {
        [
            Self::NSRC.0,
            Self::META.0,
            Self::NDEF.0,
            Self::SUBS.0,
            Self::NMIX.0,
            Self::PEQ.0,
            Self::ANLS.0,
        ]
        .contains(&id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnsWarning {
    pub chunk_id: [u8; 4],
    pub message: String,
}

#[derive(Debug)]
pub struct FnsReadReport {
    pub file: FnsFile,
    pub warnings: Vec<FnsWarning>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct ChunkRecord {
    pub(crate) chunk_id: [u8; 4],
    offset: u64,
    length: u64,
    flags: u64,
    ordinal: u64,
}

#[derive(Debug)]
pub(crate) struct FnsContainer<'a> {
    pub header_flags: u64,
    pub chunk_table_flags: u64,
    pub(crate) records: Vec<ChunkRecord>,
    bytes: &'a [u8],
}

impl FnsContainer<'_> {
    pub(crate) fn payload(&self, record: &ChunkRecord) -> Result<&[u8]> {
        let start = usize::try_from(record.offset)
            .map_err(|_| invalid("chunk offset does not fit memory"))?;
        let length = usize::try_from(record.length)
            .map_err(|_| invalid("chunk length does not fit memory"))?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| invalid("chunk extent overflows"))?;
        self.bytes
            .get(start..end)
            .ok_or_else(|| invalid("chunk extent is out of bounds"))
    }
}

pub fn validate_fns_magic(bytes: &[u8]) -> Result<()> {
    if bytes.starts_with(FNS_MAGIC) {
        Ok(())
    } else {
        Err(invalid("missing FNSF magic"))
    }
}

pub fn read_fns(bytes: &[u8]) -> Result<FnsFile> {
    let report = read_fns_with_report(bytes)?;
    if let Some(warning) = report.warnings.first() {
        return Err(invalid(format!(
            "FNS has recoverable warnings; use read_fns_with_report: {}",
            warning.message
        )));
    }
    Ok(report.file)
}

pub fn read_fns_with_report(bytes: &[u8]) -> Result<FnsReadReport> {
    let container = read_container(bytes)?;
    let mut warnings = Vec::new();
    let mut source = None;
    let mut metadata = None;
    let mut defaults = None;
    let mut subsongs = None;
    let mut mixer_sets = None;
    let mut peq = None;
    let mut analyses = Vec::new();
    let mut unknown_chunks = Vec::new();
    let mut source_song_count = None;
    let mut source_warnings = Vec::new();

    for record in &container.records {
        let payload = container.payload(record)?;
        match record.chunk_id {
            id if id == FnsChunkId::NSRC.0 => {
                let mut parsed = read_source(payload)?;
                let (detected, source_file) = parse_source(&parsed.bytes)?;
                source_song_count = Some(source_file.header().songs);
                source_warnings.extend(
                    source_file
                        .warnings()
                        .iter()
                        .map(|source_warning| format!("source NSF warning: {source_warning:?}")),
                );
                if parsed.format_id != detected {
                    warnings.push(warning(
                        id,
                        format!(
                            "NSRC format_id {:?} disagrees with source format {:?}; detected format used",
                            parsed.format_id, detected
                        ),
                    ));
                    parsed.format_id = detected;
                }
                drop(source_file);
                source = Some(parsed);
            }
            id if id == FnsChunkId::META.0 => metadata = Some(read_metadata(payload)?),
            id if id == FnsChunkId::NDEF.0 => {
                defaults = Some(read_defaults(payload, &mut warnings)?)
            }
            id if id == FnsChunkId::SUBS.0 => {
                subsongs = Some(read_subsongs(payload, &mut warnings)?)
            }
            id if id == FnsChunkId::NMIX.0 => {
                mixer_sets = Some(read_mixer_sets(payload, &mut warnings)?)
            }
            id if id == FnsChunkId::PEQ.0 => {
                let text = read_single_utf8(payload, "PEQ ")?;
                peq = Some(
                    deserialize_preset_toml(&text).map_err(|error| invalid(error.to_string()))?,
                );
            }
            id if id == FnsChunkId::ANLS.0 => analyses = read_analyses(payload)?,
            id => unknown_chunks.push(FnsUnknownChunk {
                chunk_id: id,
                flags: record.flags,
                ordinal: record.ordinal,
                payload: payload.to_vec(),
            }),
        }
    }

    let source = source.ok_or_else(|| invalid("required NSRC chunk is missing"))?;
    let mut subsongs = subsongs.ok_or_else(|| invalid("required SUBS chunk is missing"))?;
    let song_count = source_song_count.ok_or_else(|| invalid("NSRC source was not parsed"))?;
    validate_subsong_indices(&mut subsongs, song_count, &mut warnings);
    let mixer_sets = mixer_sets.ok_or_else(|| invalid("required NMIX chunk is missing"))?;
    validate_mixer_indices(&mixer_sets, song_count, &mut warnings);
    warnings.extend(source_warnings.into_iter().map(|message| FnsWarning {
        chunk_id: FnsChunkId::NSRC.0,
        message,
    }));

    let file = FnsFile {
        header_flags: container.header_flags,
        chunk_table_flags: container.chunk_table_flags,
        source,
        metadata: metadata.ok_or_else(|| invalid("required META chunk is missing"))?,
        defaults: defaults.ok_or_else(|| invalid("required NDEF chunk is missing"))?,
        subsongs,
        mixer_sets,
        peq,
        analyses,
        unknown_chunks,
    };
    Ok(FnsReadReport { file, warnings })
}

pub fn write_fns(file: &FnsFile) -> Result<Vec<u8>> {
    if file.source.bytes.is_empty() {
        return Err(invalid("NSRC source bytes are empty"));
    }
    parse_source(&file.source.bytes)?;
    let mut payloads = vec![
        (FnsChunkId::NSRC.0, 0, write_source(&file.source), 0),
        (FnsChunkId::META.0, 0, write_metadata(&file.metadata), 1),
        (FnsChunkId::NDEF.0, 0, write_defaults(&file.defaults), 2),
        (FnsChunkId::SUBS.0, 0, write_subsongs(&file.subsongs)?, 3),
        (
            FnsChunkId::NMIX.0,
            0,
            write_mixer_sets(&file.mixer_sets)?,
            4,
        ),
    ];
    if let Some(peq) = &file.peq {
        let text = serialize_preset_toml(peq).map_err(|error| invalid(error.to_string()))?;
        let ordinal = payloads.len() as u64;
        payloads.push((FnsChunkId::PEQ.0, 0, write_utf8(&text), ordinal));
    }
    if !file.analyses.is_empty() {
        let ordinal = payloads.len() as u64;
        payloads.push((
            FnsChunkId::ANLS.0,
            0,
            write_analyses(&file.analyses)?,
            ordinal,
        ));
    }
    if file
        .unknown_chunks
        .iter()
        .any(|chunk| FnsChunkId::is_known(chunk.chunk_id))
    {
        return Err(invalid(
            "known FNS chunks cannot be supplied as unknown chunks",
        ));
    }
    let mut unknown = file.unknown_chunks.clone();
    unknown.sort_by_key(|chunk| chunk.ordinal);
    let ordinal_start = payloads.len() as u64;
    for (index, chunk) in unknown.into_iter().enumerate() {
        payloads.push((
            chunk.chunk_id,
            chunk.flags,
            chunk.payload,
            ordinal_start + index as u64,
        ));
    }
    write_container(file.header_flags, file.chunk_table_flags, payloads)
}

pub(crate) fn read_container(bytes: &[u8]) -> Result<FnsContainer<'_>> {
    validate_fns_magic(bytes)?;
    if bytes.len() < HEADER_SIZE {
        return Err(invalid("FNS header is truncated"));
    }
    let mut cursor = Cursor::new(bytes);
    let _magic = cursor.read_exact_4()?;
    let header_size = cursor.read_usize("header_size")?;
    let header_flags = cursor.read_u64()?;
    let file_size = cursor.read_usize("file_size")?;
    let table_offset = cursor.read_usize("chunk_table_offset")?;
    let table_length = cursor.read_usize("chunk_table_length")?;
    let chunk_count = cursor.read_usize("chunk_count")?;
    if header_size < HEADER_SIZE || header_size > bytes.len() {
        return Err(invalid("FNS header_size is out of bounds"));
    }
    if file_size != bytes.len() {
        return Err(invalid("FNS file_size does not match actual size"));
    }
    let table_end = table_offset
        .checked_add(table_length)
        .ok_or_else(|| invalid("FNS chunk table extent overflows"))?;
    if table_end > bytes.len() {
        return Err(invalid("FNS chunk table is out of bounds"));
    }
    let table = &bytes[table_offset..table_end];
    if table.len() < TABLE_HEADER_SIZE {
        return Err(invalid("FNS chunk table header is truncated"));
    }
    let mut table_cursor = Cursor::new(table);
    if table_cursor.read_exact_4()? != *FNS_CHUNK_TABLE_MAGIC {
        return Err(invalid("missing NIDX chunk table magic"));
    }
    let table_size = table_cursor.read_usize("table_length")?;
    let table_flags = table_cursor.read_u64()?;
    let table_count = table_cursor.read_usize("table chunk_count")?;
    if table_size != table.len() {
        return Err(invalid("FNS table_length does not match table bytes"));
    }
    if table_count != chunk_count {
        return Err(invalid("FNS header and table chunk counts disagree"));
    }
    let expected_table_size = CHUNK_RECORD_SIZE
        .checked_mul(chunk_count)
        .and_then(|length| TABLE_HEADER_SIZE.checked_add(length))
        .ok_or_else(|| invalid("FNS chunk table size overflows"))?;
    if expected_table_size != table.len() {
        return Err(invalid("FNS chunk table length/count mismatch"));
    }
    let mut records = Vec::with_capacity(chunk_count);
    for _ in 0..chunk_count {
        records.push(ChunkRecord {
            chunk_id: table_cursor.read_exact_4()?,
            offset: table_cursor.read_u64()?,
            length: table_cursor.read_u64()?,
            flags: table_cursor.read_u64()?,
            ordinal: table_cursor.read_u64()?,
        });
    }
    let mut singleton_ids = BTreeSet::new();
    for record in &records {
        if FnsChunkId::is_known(record.chunk_id) && !singleton_ids.insert(record.chunk_id) {
            return Err(invalid(format!(
                "duplicate singleton chunk {:?}",
                record.chunk_id
            )));
        }
        let start = usize::try_from(record.offset)
            .map_err(|_| invalid("chunk offset does not fit memory"))?;
        let length = usize::try_from(record.length)
            .map_err(|_| invalid("chunk length does not fit memory"))?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| invalid("chunk extent overflows"))?;
        if end > bytes.len() {
            return Err(invalid(format!(
                "chunk {:?} is out of bounds",
                record.chunk_id
            )));
        }
    }
    for required in [
        FnsChunkId::NSRC.0,
        FnsChunkId::META.0,
        FnsChunkId::NDEF.0,
        FnsChunkId::SUBS.0,
        FnsChunkId::NMIX.0,
    ] {
        if !singleton_ids.contains(&required) {
            return Err(invalid(format!("required chunk {:?} is missing", required)));
        }
    }
    Ok(FnsContainer {
        header_flags,
        chunk_table_flags: table_flags,
        records,
        bytes,
    })
}

fn write_container(
    header_flags: u64,
    table_flags: u64,
    payloads: Vec<([u8; 4], u64, Vec<u8>, u64)>,
) -> Result<Vec<u8>> {
    let chunk_count = payloads.len();
    let table_length = chunk_count
        .checked_mul(CHUNK_RECORD_SIZE)
        .and_then(|length| TABLE_HEADER_SIZE.checked_add(length))
        .ok_or_else(|| invalid("FNS chunk table size overflows"))?;
    let payload_start = HEADER_SIZE
        .checked_add(table_length)
        .ok_or_else(|| invalid("FNS payload offset overflows"))?;
    let mut payload_cursor = payload_start;
    let mut records = Vec::with_capacity(chunk_count);
    for (chunk_id, flags, payload, ordinal) in &payloads {
        records.push(ChunkRecord {
            chunk_id: *chunk_id,
            offset: payload_cursor as u64,
            length: payload.len() as u64,
            flags: *flags,
            ordinal: *ordinal,
        });
        payload_cursor = payload_cursor
            .checked_add(payload.len())
            .ok_or_else(|| invalid("FNS file size overflows"))?;
    }
    let mut output = Vec::with_capacity(payload_cursor);
    write_exact_4(&mut output, *FNS_MAGIC);
    write_u64(&mut output, HEADER_SIZE as u64);
    write_u64(&mut output, header_flags);
    write_u64(&mut output, payload_cursor as u64);
    write_u64(&mut output, HEADER_SIZE as u64);
    write_u64(&mut output, table_length as u64);
    write_u64(&mut output, chunk_count as u64);
    write_exact_4(&mut output, *FNS_CHUNK_TABLE_MAGIC);
    write_u64(&mut output, table_length as u64);
    write_u64(&mut output, table_flags);
    write_u64(&mut output, chunk_count as u64);
    for record in &records {
        write_exact_4(&mut output, record.chunk_id);
        write_u64(&mut output, record.offset);
        write_u64(&mut output, record.length);
        write_u64(&mut output, record.flags);
        write_u64(&mut output, record.ordinal);
    }
    for (_, _, payload, _) in payloads {
        output.extend_from_slice(&payload);
    }
    Ok(output)
}

pub(crate) fn parse_source(bytes: &[u8]) -> Result<(String, nsf_format::NsfFile<'_>)> {
    if bytes.is_empty() {
        return Err(invalid("NSRC source bytes are empty"));
    }
    let file =
        parse(bytes).map_err(|error| invalid(format!("NSRC rejected by nsf_format: {error}")))?;
    let format_id = match file.variant() {
        FileVariant::Nsf1 => "nsf",
        FileVariant::Nsfe => "nsfe",
        FileVariant::Nsf2 => "nsf2",
    };
    Ok((format_id.to_owned(), file))
}

fn warning(chunk_id: [u8; 4], message: String) -> FnsWarning {
    FnsWarning { chunk_id, message }
}

fn invalid(message: impl Into<String>) -> FlutzError {
    FlutzError::InvalidInput(message.into())
}

pub(crate) fn read_source(bytes: &[u8]) -> Result<SourceAudioBlock> {
    let mut cursor = Cursor::new(bytes);
    let source = SourceAudioBlock {
        format_id: cursor.read_utf8()?,
        original_filename: cursor.read_utf8()?,
        media_type: cursor.read_utf8()?,
        bytes: cursor.read_blob()?,
    };
    cursor.finish("NSRC")?;
    if source.bytes.is_empty() {
        return Err(invalid("NSRC source bytes are empty"));
    }
    Ok(source)
}

fn write_source(source: &SourceAudioBlock) -> Vec<u8> {
    let mut output = Vec::new();
    write_utf8_into(&mut output, &source.format_id);
    write_utf8_into(&mut output, &source.original_filename);
    write_utf8_into(&mut output, &source.media_type);
    write_blob_into(&mut output, &source.bytes);
    output
}

pub(crate) fn read_metadata(bytes: &[u8]) -> Result<TrackMetadata> {
    let mut cursor = Cursor::new(bytes);
    let metadata = read_metadata_fields(&mut cursor)?;
    cursor.finish("META")?;
    Ok(metadata)
}

fn read_metadata_fields(cursor: &mut Cursor<'_>) -> Result<TrackMetadata> {
    let project_name = cursor.read_utf8()?;
    let source_filename = cursor.read_utf8()?;
    let artist = cursor.read_utf8()?;
    let album = cursor.read_utf8()?;
    let album_artist = cursor.read_utf8()?;
    let composer = cursor.read_utf8()?;
    let conductor = cursor.read_utf8()?;
    let genre = cursor.read_utf8()?;
    let date = cursor.read_utf8()?;
    let track_number = cursor.read_utf8()?;
    let track_total = cursor.read_utf8()?;
    let disc_number = cursor.read_utf8()?;
    let disc_total = cursor.read_utf8()?;
    let description = cursor.read_utf8()?;
    let copyright = cursor.read_utf8()?;
    let publisher = cursor.read_utf8()?;
    let encoded_by = cursor.read_utf8()?;
    let encoder = cursor.read_utf8()?;
    let language = cursor.read_utf8()?;
    let lyrics = cursor.read_utf8()?;
    let url = cursor.read_utf8()?;
    let notes = cursor.read_utf8()?;
    let count = cursor.read_usize("META extra field count")?;
    cursor.ensure_count(count, 16, "META extra field count")?;
    let mut extra_fields = Vec::with_capacity(count);
    for _ in 0..count {
        extra_fields.push(MetadataField {
            key: cursor.read_utf8()?,
            value: cursor.read_utf8()?,
        });
    }
    Ok(TrackMetadata {
        project_name,
        source_filename,
        artist,
        album,
        album_artist,
        composer,
        conductor,
        genre,
        date,
        track_number,
        track_total,
        disc_number,
        disc_total,
        description,
        copyright,
        publisher,
        encoded_by,
        encoder,
        language,
        lyrics,
        url,
        notes,
        extra_fields,
    })
}

fn write_metadata(metadata: &TrackMetadata) -> Vec<u8> {
    let mut output = Vec::new();
    write_metadata_fields(&mut output, metadata);
    output
}

fn write_metadata_fields(output: &mut Vec<u8>, metadata: &TrackMetadata) {
    for field in [
        &metadata.project_name,
        &metadata.source_filename,
        &metadata.artist,
        &metadata.album,
        &metadata.album_artist,
        &metadata.composer,
        &metadata.conductor,
        &metadata.genre,
        &metadata.date,
        &metadata.track_number,
        &metadata.track_total,
        &metadata.disc_number,
        &metadata.disc_total,
        &metadata.description,
        &metadata.copyright,
        &metadata.publisher,
        &metadata.encoded_by,
        &metadata.encoder,
        &metadata.language,
        &metadata.lyrics,
        &metadata.url,
        &metadata.notes,
    ] {
        write_utf8_into(output, field);
    }
    write_u64(output, metadata.extra_fields.len() as u64);
    for field in &metadata.extra_fields {
        write_utf8_into(output, &field.key);
        write_utf8_into(output, &field.value);
    }
}

fn read_defaults(bytes: &[u8], warnings: &mut Vec<FnsWarning>) -> Result<FnsDefaults> {
    let mut cursor = Cursor::new(bytes);
    let mut defaults = FnsDefaults {
        render_mode: RawEnum(cursor.read_u64()?),
        region: RawEnum(cursor.read_u64()?),
        filter_profile: RawEnum(cursor.read_u64()?),
        loop_state: RawEnum(cursor.read_u64()?),
        loop_count: cursor.read_optional_u64()?,
        default_length_ms: cursor.read_optional_u64()?,
        silence_timeout_ms: None,
        trailing: Vec::new(),
    };
    if defaults.loop_count.set && defaults.loop_count.value == 0 {
        return Err(invalid("NDEF loop_count must be at least one when set"));
    }
    defaults.trailing = cursor.read_remaining().to_vec();
    if defaults.trailing.len() >= 8 {
        let marker_start = defaults.trailing.len() - 8;
        if &defaults.trailing[marker_start..marker_start + 4] == SILENCE_TIMEOUT_MARKER {
            let value_start = marker_start + 4;
            defaults.silence_timeout_ms = Some(u32::from_le_bytes(
                defaults.trailing[value_start..]
                    .try_into()
                    .map_err(|_| invalid("invalid NDEF silence timeout"))?,
            ));
            defaults.trailing.truncate(marker_start);
        }
    }
    if !defaults.trailing.is_empty() {
        warnings.push(warning(
            FnsChunkId::NDEF.0,
            "NDEF contains trailing fields; preserved".to_owned(),
        ));
    }
    warn_setting_enum(
        FnsChunkId::NDEF.0,
        "render_mode",
        defaults.render_mode,
        &[0, 1, 2],
        warnings,
    );
    warn_setting_enum(
        FnsChunkId::NDEF.0,
        "region",
        defaults.region,
        &[0, 1, 2],
        warnings,
    );
    warn_setting_enum(
        FnsChunkId::NDEF.0,
        "filter_profile",
        defaults.filter_profile,
        &[0, 1, 2, 3],
        warnings,
    );
    warn_setting_enum(
        FnsChunkId::NDEF.0,
        "loop_state",
        defaults.loop_state,
        &[0, 1, 2, 3],
        warnings,
    );
    Ok(defaults)
}

fn write_defaults(defaults: &FnsDefaults) -> Vec<u8> {
    let mut output = Vec::new();
    write_u64(&mut output, defaults.render_mode.0);
    write_u64(&mut output, defaults.region.0);
    write_u64(&mut output, defaults.filter_profile.0);
    write_u64(&mut output, defaults.loop_state.0);
    write_optional_u64(&mut output, defaults.loop_count);
    write_optional_u64(&mut output, defaults.default_length_ms);
    output.extend_from_slice(&defaults.trailing);
    if let Some(timeout_ms) = defaults.silence_timeout_ms {
        output.extend_from_slice(SILENCE_TIMEOUT_MARKER);
        output.extend_from_slice(&timeout_ms.to_le_bytes());
    }
    output
}

pub(crate) fn read_subsongs(
    bytes: &[u8],
    warnings: &mut Vec<FnsWarning>,
) -> Result<Vec<SubsongRecord>> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.read_usize("SUBS record_count")?;
    cursor.ensure_count(count, 8, "SUBS record_count")?;
    let mut records = Vec::with_capacity(count);
    let mut seen_subsongs = BTreeSet::new();
    for _ in 0..count {
        let body = cursor.read_length_prefixed_record("SUBS subsong")?;
        let mut record = Cursor::new(body);
        let subsong_index = record.read_u64()?;
        if !seen_subsongs.insert(subsong_index) {
            return Err(invalid(format!(
                "duplicate SUBS subsong_index {subsong_index}"
            )));
        }
        let metadata = read_metadata_fields(&mut record)?;
        let render_mode = RawEnum(record.read_u64()?);
        let region = RawEnum(record.read_u64()?);
        let filter_profile = RawEnum(record.read_u64()?);
        let loop_state = RawEnum(record.read_u64()?);
        let loop_count = record.read_optional_u64()?;
        if loop_count.set && loop_count.value == 0 {
            return Err(invalid("SUBS loop_count must be at least one when set"));
        }
        let timing_count = record.read_usize("SUBS timing_count")?;
        record.ensure_count(timing_count, 8, "SUBS timing_count")?;
        let mut timings = Vec::with_capacity(timing_count);
        let mut seen_regions = BTreeSet::new();
        for _ in 0..timing_count {
            let timing_body = record.read_length_prefixed_record("SUBS timing")?;
            let mut timing = Cursor::new(timing_body);
            let timing_record = TimingRecord {
                region: RawEnum(timing.read_u64()?),
                length_source: RawEnum(timing.read_u64()?),
                length_play_ticks: PlayTick(timing.read_u64()?),
                has_loop: timing.read_bool()?,
                loop_start_play_tick: PlayTick(timing.read_u64()?),
                loop_end_play_tick: PlayTick(timing.read_u64()?),
                trailing: timing.read_remaining().to_vec(),
            };
            if !seen_regions.insert(timing_record.region.0) {
                return Err(invalid(format!(
                    "duplicate SUBS timing region {}",
                    timing_record.region.0
                )));
            }
            if timing_record.region.0 != 1 && timing_record.region.0 != 2 {
                warnings.push(warning(
                    FnsChunkId::SUBS.0,
                    format!(
                        "unknown timing region {}; record preserved and ignored",
                        timing_record.region.0
                    ),
                ));
            }
            if !(0..=6).contains(&timing_record.length_source.0) {
                warnings.push(warning(
                    FnsChunkId::SUBS.0,
                    format!(
                        "unknown length_source {}; value preserved",
                        timing_record.length_source.0
                    ),
                ));
            }
            if !timing_record.trailing.is_empty() {
                warnings.push(warning(
                    FnsChunkId::SUBS.0,
                    "timing record contains trailing fields; preserved".to_owned(),
                ));
            }
            timings.push(timing_record);
        }
        let trailing = record.read_remaining().to_vec();
        if !trailing.is_empty() {
            warnings.push(warning(
                FnsChunkId::SUBS.0,
                "subsong record contains trailing fields; preserved".to_owned(),
            ));
        }
        for (field, value, allowed) in [
            ("render_mode", render_mode, &[0, 1, 2][..]),
            ("region", region, &[0, 1, 2][..]),
            ("filter_profile", filter_profile, &[0, 1, 2, 3][..]),
            ("loop_state", loop_state, &[0, 1, 2, 3][..]),
        ] {
            warn_setting_enum(FnsChunkId::SUBS.0, field, value, allowed, warnings);
        }
        records.push(SubsongRecord {
            subsong_index,
            metadata,
            render_mode,
            region,
            filter_profile,
            loop_state,
            loop_count,
            timings,
            trailing,
        });
    }
    cursor.finish("SUBS")?;
    Ok(records)
}

fn write_subsongs(records: &[SubsongRecord]) -> Result<Vec<u8>> {
    let mut records = records.to_vec();
    records.sort_by_key(|record| record.subsong_index);
    let mut output = Vec::new();
    write_u64(&mut output, records.len() as u64);
    for record in &records {
        let mut body = Vec::new();
        write_u64(&mut body, record.subsong_index);
        write_metadata_fields(&mut body, &record.metadata);
        write_u64(&mut body, record.render_mode.0);
        write_u64(&mut body, record.region.0);
        write_u64(&mut body, record.filter_profile.0);
        write_u64(&mut body, record.loop_state.0);
        write_optional_u64(&mut body, record.loop_count);
        write_u64(&mut body, record.timings.len() as u64);
        for timing in &record.timings {
            let mut timing_body = Vec::new();
            write_u64(&mut timing_body, timing.region.0);
            write_u64(&mut timing_body, timing.length_source.0);
            write_u64(&mut timing_body, timing.length_play_ticks.0);
            write_bool(&mut timing_body, timing.has_loop);
            write_u64(&mut timing_body, timing.loop_start_play_tick.0);
            write_u64(&mut timing_body, timing.loop_end_play_tick.0);
            timing_body.extend_from_slice(&timing.trailing);
            write_record(&mut body, &timing_body)?;
        }
        body.extend_from_slice(&record.trailing);
        write_record(&mut output, &body)?;
    }
    Ok(output)
}

fn read_mixer_sets(bytes: &[u8], warnings: &mut Vec<FnsWarning>) -> Result<Vec<MixerSetRecord>> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.read_usize("NMIX set_count")?;
    cursor.ensure_count(count, 8, "NMIX set_count")?;
    let mut records = Vec::with_capacity(count);
    let mut seen_sets = BTreeSet::new();
    for _ in 0..count {
        let body = cursor.read_length_prefixed_record("NMIX set")?;
        let mut record = Cursor::new(body);
        let scope = RawEnum(record.read_u64()?);
        let subsong_index = record.read_u64()?;
        let render_mode = RawEnum(record.read_u64()?);
        let has_master = record.read_bool()?;
        let master = MasterMixerRecord {
            volume_db: record.read_f64()?,
            limiter_enabled: record.read_bool()?,
            limiter_amount: record.read_f64()?,
            limiter_release: record.read_f64()?,
            reverb: record.read_f64()?,
            chorus: record.read_f64()?,
            eq_low_db: record.read_f64()?,
            eq_mid_db: record.read_f64()?,
            eq_high_db: record.read_f64()?,
            pan: record.read_f64()?,
        };
        let strip_count = record.read_usize("NMIX strip_count")?;
        record.ensure_count(strip_count, 8, "NMIX strip_count")?;
        let mut strips = Vec::with_capacity(strip_count);
        let mut seen_strips = BTreeSet::new();
        for _ in 0..strip_count {
            let strip_body = record.read_length_prefixed_record("NMIX strip")?;
            let mut strip = Cursor::new(strip_body);
            let chip = strip.read_u64()?;
            let channel = strip.read_u64()?;
            if !seen_strips.insert((chip, channel)) {
                return Err(invalid(format!("duplicate NMIX strip ({chip}, {channel})")));
            }
            let strip_record = MixerStripRecord {
                chip,
                channel,
                volume: strip.read_f64()?,
                mute: strip.read_bool()?,
                pan: strip.read_f64()?,
                gain_db: strip.read_f64()?,
                limiter_enabled: strip.read_bool()?,
                limiter_amount: strip.read_f64()?,
                limiter_release: strip.read_f64()?,
                reverb: strip.read_f64()?,
                chorus: strip.read_f64()?,
                trailing: strip.read_remaining().to_vec(),
            };
            if !strip_record.trailing.is_empty() {
                warnings.push(warning(
                    FnsChunkId::NMIX.0,
                    "strip record contains trailing fields; preserved".to_owned(),
                ));
            }
            if channel_count(chip).is_none_or(|channels| channel >= channels) {
                warnings.push(warning(
                    FnsChunkId::NMIX.0,
                    format!(
                        "unknown chip/channel ({chip}, {channel}); strip preserved and ignored"
                    ),
                ));
            }
            strips.push(strip_record);
        }
        if !seen_sets.insert((scope.0, subsong_index, render_mode.0)) {
            return Err(invalid(
                "duplicate NMIX (scope, subsong_index, render_mode) set",
            ));
        }
        warn_setting_enum(FnsChunkId::NMIX.0, "scope", scope, &[1, 2], warnings);
        warn_setting_enum(
            FnsChunkId::NMIX.0,
            "render_mode",
            render_mode,
            &[1, 2],
            warnings,
        );
        let trailing = record.read_remaining().to_vec();
        if !trailing.is_empty() {
            warnings.push(warning(
                FnsChunkId::NMIX.0,
                "mixer set contains trailing fields; preserved".to_owned(),
            ));
        }
        records.push(MixerSetRecord {
            scope,
            subsong_index,
            render_mode,
            has_master,
            master,
            strips,
            trailing,
        });
    }
    cursor.finish("NMIX")?;
    Ok(records)
}

fn write_mixer_sets(records: &[MixerSetRecord]) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    write_u64(&mut output, records.len() as u64);
    for record in records {
        let mut body = Vec::new();
        write_u64(&mut body, record.scope.0);
        write_u64(&mut body, record.subsong_index);
        write_u64(&mut body, record.render_mode.0);
        write_bool(&mut body, record.has_master);
        write_f64(&mut body, record.master.volume_db);
        write_bool(&mut body, record.master.limiter_enabled);
        write_f64(&mut body, record.master.limiter_amount);
        write_f64(&mut body, record.master.limiter_release);
        write_f64(&mut body, record.master.reverb);
        write_f64(&mut body, record.master.chorus);
        write_f64(&mut body, record.master.eq_low_db);
        write_f64(&mut body, record.master.eq_mid_db);
        write_f64(&mut body, record.master.eq_high_db);
        write_f64(&mut body, record.master.pan);
        write_u64(&mut body, record.strips.len() as u64);
        for strip in &record.strips {
            let mut strip_body = Vec::new();
            write_u64(&mut strip_body, strip.chip);
            write_u64(&mut strip_body, strip.channel);
            write_f64(&mut strip_body, strip.volume);
            write_bool(&mut strip_body, strip.mute);
            write_f64(&mut strip_body, strip.pan);
            write_f64(&mut strip_body, strip.gain_db);
            write_bool(&mut strip_body, strip.limiter_enabled);
            write_f64(&mut strip_body, strip.limiter_amount);
            write_f64(&mut strip_body, strip.limiter_release);
            write_f64(&mut strip_body, strip.reverb);
            write_f64(&mut strip_body, strip.chorus);
            strip_body.extend_from_slice(&strip.trailing);
            write_record(&mut body, &strip_body)?;
        }
        body.extend_from_slice(&record.trailing);
        write_record(&mut output, &body)?;
    }
    Ok(output)
}

pub(crate) fn validate_subsong_indices(
    records: &mut [SubsongRecord],
    song_count: u8,
    warnings: &mut Vec<FnsWarning>,
) {
    for record in records {
        if record.subsong_index >= u64::from(song_count) {
            warnings.push(warning(
                FnsChunkId::SUBS.0,
                format!(
                    "subsong_index {} is outside source song count {}; record preserved and ignored",
                    record.subsong_index, song_count
                ),
            ));
        }
    }
}

fn validate_mixer_indices(
    records: &[MixerSetRecord],
    song_count: u8,
    warnings: &mut Vec<FnsWarning>,
) {
    for record in records {
        if record.scope.0 == 2 && record.subsong_index >= u64::from(song_count) {
            warnings.push(warning(
                FnsChunkId::NMIX.0,
                format!(
                    "subsong mixer set index {} is outside source song count {}; set preserved and ignored",
                    record.subsong_index, song_count
                ),
            ));
        }
    }
}

fn channel_count(chip: u64) -> Option<u64> {
    match chip {
        0 => Some(5),
        1 => Some(3),
        2 => Some(6),
        3 => Some(1),
        4 => Some(3),
        5 => Some(8),
        6 => Some(3),
        _ => None,
    }
}

fn warn_setting_enum(
    chunk_id: [u8; 4],
    field: &str,
    value: RawEnum,
    known: &[u64],
    warnings: &mut Vec<FnsWarning>,
) {
    if !known.contains(&value.0) {
        warnings.push(warning(
            chunk_id,
            format!("unknown {field} enum {}; raw value preserved", value.0),
        ));
    }
}

fn read_single_utf8(bytes: &[u8], chunk_name: &str) -> Result<String> {
    let mut cursor = Cursor::new(bytes);
    let value = cursor.read_utf8()?;
    cursor.finish(chunk_name)?;
    Ok(value)
}

fn read_analyses(bytes: &[u8]) -> Result<Vec<AnalysisRecord>> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.read_usize("ANLS record_count")?;
    cursor.ensure_count(count, 8, "ANLS record_count")?;
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        let body = cursor.read_length_prefixed_record("ANLS record")?;
        let mut record = Cursor::new(body);
        let subsong_index = record.read_u64()?;
        let payload = record.read_blob()?;
        record.finish("ANLS record")?;
        records.push(AnalysisRecord {
            subsong_index,
            payload,
        });
    }
    cursor.finish("ANLS")?;
    Ok(records)
}

fn write_analyses(records: &[AnalysisRecord]) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    write_u64(&mut output, records.len() as u64);
    for record in records {
        let mut body = Vec::new();
        write_u64(&mut body, record.subsong_index);
        write_blob_into(&mut body, &record.payload);
        write_record(&mut output, &body)?;
    }
    Ok(output)
}

fn write_record(out: &mut Vec<u8>, body: &[u8]) -> Result<()> {
    write_u64(
        out,
        u64::try_from(body.len()).map_err(|_| invalid("record is too large"))?,
    );
    out.extend_from_slice(body);
    Ok(())
}

fn write_optional_u64(out: &mut Vec<u8>, value: OptionalU64) {
    write_bool(out, value.set);
    write_u64(out, value.value);
}

fn write_utf8(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    write_utf8_into(&mut out, text);
    out
}
