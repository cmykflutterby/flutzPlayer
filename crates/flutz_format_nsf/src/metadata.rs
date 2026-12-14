use flutz_core::{FlutzError, Result};
use flutz_formats::{SourceAudioBlock, TrackMetadata};
use nsf_format::{FileVariant, NsfFile};

use crate::fns::codec::{
    parse_source, read_container, read_metadata, read_source, read_subsongs,
    validate_subsong_indices, FnsChunkId, FnsWarning,
};
use crate::{FnsFile, FnsSourceContext, SubsongRecord};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnsMetadata {
    pub source: SourceAudioBlock,
    pub metadata: TrackMetadata,
    pub subsongs: Vec<SubsongRecord>,
    pub song_count: u8,
    pub source_variant: FileVariant,
    pub source_context: FnsSourceContext,
    pub warnings: Vec<FnsWarning>,
}

/// Read only FNS display metadata and the NSF-family source header; never constructs an emulator.
pub fn probe_fns_metadata(bytes: &[u8]) -> Result<FnsMetadata> {
    let container = read_container(bytes)?;
    let mut source = None;
    let mut metadata = None;
    let mut subsongs = None;
    let mut warnings = Vec::new();
    for record in &container.records {
        if ![FnsChunkId::NSRC.0, FnsChunkId::META.0, FnsChunkId::SUBS.0].contains(&record.chunk_id)
        {
            continue;
        }
        let payload = container.payload(record)?;
        match record.chunk_id {
            id if id == FnsChunkId::NSRC.0 => source = Some(read_source(payload)?),
            id if id == FnsChunkId::META.0 => metadata = Some(read_metadata(payload)?),
            id if id == FnsChunkId::SUBS.0 => {
                subsongs = Some(read_subsongs(payload, &mut warnings)?)
            }
            _ => {}
        }
    }

    let mut source =
        source.ok_or_else(|| FlutzError::InvalidInput("required NSRC chunk is missing".into()))?;
    let (detected_format, nsf_file) = parse_source(&source.bytes)?;
    if source.format_id != detected_format {
        warnings.push(FnsWarning {
            chunk_id: FnsChunkId::NSRC.0,
            message: format!(
                "NSRC format_id {:?} disagrees with source format {:?}; detected format used",
                source.format_id, detected_format
            ),
        });
        source.format_id = detected_format;
    }
    let mut subsongs = subsongs
        .ok_or_else(|| FlutzError::InvalidInput("required SUBS chunk is missing".into()))?;
    validate_subsong_indices(&mut subsongs, nsf_file.header().songs, &mut warnings);
    let song_count = nsf_file.header().songs;
    let source_variant = nsf_file.variant();
    let source_context = FnsSourceContext::from_nsf_file(&nsf_file);
    let source_warnings: Vec<_> = nsf_file
        .warnings()
        .iter()
        .map(|source_warning| format!("source NSF warning: {source_warning:?}"))
        .collect();
    let metadata = resolve_metadata(
        metadata
            .ok_or_else(|| FlutzError::InvalidInput("required META chunk is missing".into()))?,
        &source,
        &nsf_file,
    );
    drop(nsf_file);
    warnings.extend(source_warnings.into_iter().map(|message| FnsWarning {
        chunk_id: FnsChunkId::NSRC.0,
        message,
    }));
    Ok(FnsMetadata {
        source,
        metadata,
        subsongs,
        song_count,
        source_variant,
        source_context,
        warnings,
    })
}

fn resolve_metadata(
    metadata: TrackMetadata,
    source: &SourceAudioBlock,
    nsf: &NsfFile<'_>,
) -> TrackMetadata {
    let mut resolved = file_source_metadata(nsf);
    resolved.project_name = resolved.album.clone();
    resolved.artist = resolved.album_artist.clone();
    resolved.source_filename = source.original_filename.clone();
    overlay_metadata(&mut resolved, &metadata);
    resolved
}

/// Resolves every subsong's display metadata from an NSF-family source and optional FNS
/// overrides, in subsong index order. File-level source fields come first, then the subsong's
/// own source fields (NSFe `tlbl`/`taut`), then `META`, then the subsong's `SUBS` record.
/// `track_number` and `track_total` are always derived from the subsong order.
pub fn resolve_subsong_metadata(
    source_bytes: &[u8],
    fns: Option<&FnsFile>,
) -> Result<Vec<TrackMetadata>> {
    let nsf = nsf_format::parse(source_bytes)
        .map_err(|error| FlutzError::InvalidInput(format!("NSF source: {error:?}")))?;
    let file_level = file_source_metadata(&nsf);
    let source_metadata = nsf.metadata();
    let songs = nsf.header().songs;
    let mut resolved = Vec::with_capacity(usize::from(songs));
    for song in 0..songs {
        let index = usize::from(song);
        let mut metadata = file_level.clone();
        if let Some(fns) = fns {
            metadata.source_filename = fns.source.original_filename.clone();
        }
        metadata.project_name = source_metadata
            .track_labels
            .get(index)
            .and_then(|label| parsable(Some(label)))
            .unwrap_or_else(|| format!("Song {}", index + 1));
        metadata.artist = source_metadata
            .track_authors
            .get(index)
            .and_then(|author| parsable(Some(author)))
            .unwrap_or_else(|| file_level.album_artist.clone());
        if let Some(fns) = fns {
            overlay_metadata(&mut metadata, &fns.metadata);
            if let Some(record) = fns
                .subsongs
                .iter()
                .find(|record| record.subsong_index == u64::from(song))
            {
                overlay_metadata(&mut metadata, &record.metadata);
            }
        }
        metadata.track_number = (index + 1).to_string();
        metadata.track_total = songs.to_string();
        resolved.push(metadata);
    }
    Ok(resolved)
}

/// Splits an NSF copyright string into `(year, publisher)`. A leading or trailing year in
/// `1900..=2099` becomes the year; the rest, without `©`/`(c)` markers, is the publisher. Either
/// part is empty when not found; this never fails.
pub fn split_nsf_copyright(copyright: &str) -> (String, String) {
    let mut text = copyright.trim();
    loop {
        let stripped = strip_copyright_marker(text);
        if stripped.len() == text.len() {
            break;
        }
        text = stripped;
    }
    let is_year = |candidate: &str| {
        candidate.len() == 4
            && candidate.bytes().all(|byte| byte.is_ascii_digit())
            && (1900..=2099).contains(&candidate.parse::<u16>().unwrap_or(0))
    };
    let boundary = |rest: &str| !rest.starts_with(|c: char| c.is_ascii_digit());
    let (year, rest) = if text.len() >= 4
        && text.is_char_boundary(4)
        && is_year(&text[..4])
        && boundary(&text[4..])
    {
        (text[..4].to_owned(), &text[4..])
    } else if text.len() >= 4
        && text.is_char_boundary(text.len() - 4)
        && is_year(&text[text.len() - 4..])
        && !text[..text.len() - 4].ends_with(|c: char| c.is_ascii_digit())
    {
        (text[text.len() - 4..].to_owned(), &text[..text.len() - 4])
    } else {
        (String::new(), text)
    };
    let mut publisher = rest.trim();
    loop {
        let stripped = strip_copyright_marker(publisher.trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | '-' | '/' | '.' | ':' | ';')
        }));
        if stripped.len() == publisher.len() {
            break;
        }
        publisher = stripped;
    }
    (year, publisher.to_owned())
}

fn strip_copyright_marker(text: &str) -> &str {
    let text = text.trim();
    for marker in ["©", "(c)", "(C)"] {
        if let Some(rest) = text.strip_prefix(marker) {
            return rest.trim_start();
        }
        if let Some(rest) = text.strip_suffix(marker) {
            return rest.trim_end();
        }
    }
    text
}

/// File-level (album) fields mapped from the NSF source.
fn file_source_metadata(nsf: &NsfFile<'_>) -> TrackMetadata {
    let source = nsf.metadata();
    let artist = present(source.artist.as_ref()).unwrap_or_default();
    let copyright = present(source.copyright.as_ref()).unwrap_or_default();
    let (date, publisher) = split_nsf_copyright(&copyright);
    TrackMetadata {
        album: present(source.title.as_ref()).unwrap_or_default(),
        album_artist: artist.clone(),
        composer: artist,
        copyright,
        date,
        publisher,
        encoded_by: present(source.ripper.as_ref()).unwrap_or_default(),
        notes: present(source.text.as_ref()).unwrap_or_default(),
        ..TrackMetadata::default()
    }
}

/// A trimmed source string, or `None` when empty or the NSF `<?>` unknown placeholder.
fn present(value: Option<&String>) -> Option<String> {
    let value = value?.trim();
    (!value.is_empty() && value != "<?>").then(|| value.to_owned())
}

/// Like [`present`], but also rejects text that did not decode cleanly. Non-UTF-8 source bytes
/// decode as Latin-1, so garbled labels show up as control characters (including C1).
fn parsable(value: Option<&String>) -> Option<String> {
    present(value).filter(|text| !text.chars().any(|c| c.is_control() || c == '\u{FFFD}'))
}

fn set_if_present(target: &mut String, value: &str) {
    if !value.is_empty() {
        value.clone_into(target);
    }
}

/// Applies every non-empty field of `overrides` onto `metadata`.
fn overlay_metadata(metadata: &mut TrackMetadata, overrides: &TrackMetadata) {
    for (target, value) in [
        (&mut metadata.project_name, &overrides.project_name),
        (&mut metadata.source_filename, &overrides.source_filename),
        (&mut metadata.artist, &overrides.artist),
        (&mut metadata.album, &overrides.album),
        (&mut metadata.album_artist, &overrides.album_artist),
        (&mut metadata.composer, &overrides.composer),
        (&mut metadata.conductor, &overrides.conductor),
        (&mut metadata.genre, &overrides.genre),
        (&mut metadata.date, &overrides.date),
        (&mut metadata.disc_number, &overrides.disc_number),
        (&mut metadata.disc_total, &overrides.disc_total),
        (&mut metadata.description, &overrides.description),
        (&mut metadata.copyright, &overrides.copyright),
        (&mut metadata.publisher, &overrides.publisher),
        (&mut metadata.encoded_by, &overrides.encoded_by),
        (&mut metadata.encoder, &overrides.encoder),
        (&mut metadata.language, &overrides.language),
        (&mut metadata.lyrics, &overrides.lyrics),
        (&mut metadata.url, &overrides.url),
        (&mut metadata.notes, &overrides.notes),
    ] {
        set_if_present(target, value);
    }
    if !overrides.extra_fields.is_empty() {
        metadata.extra_fields.clone_from(&overrides.extra_fields);
    }
}
