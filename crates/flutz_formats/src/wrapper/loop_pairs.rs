use flutz_autoloop::{effective_pair_limit, retained_pair_prefix, LoopPair};
use flutz_core::{FlutzError, Result};

use super::{read_u64, write_u64, Cursor, LoopUnit, MediaLoop};

const HEADER_LENGTH: u64 = 56;
const PAIR_LENGTH: u64 = 16;

/// Extensions travel with their source-frame pair when a list is reordered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopPairRecord {
    pub pair: LoopPair,
    pub extensions: Vec<u8>,
}

/// Stable LPRS fields; runtime detector scores and timing are not persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopPairList {
    pub source_sample_rate: u64,
    pub source_channels: u64,
    pub source_frame_count: u64,
    pub selected_index: Option<u64>,
    pub header_extensions: Vec<u8>,
    pub pair_record_length: u64,
    pub pairs: Vec<LoopPairRecord>,
}

impl Default for LoopPairList {
    fn default() -> Self {
        Self {
            source_sample_rate: 0,
            source_channels: 0,
            source_frame_count: 0,
            selected_index: None,
            header_extensions: Vec::new(),
            pair_record_length: PAIR_LENGTH,
            pairs: Vec::new(),
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum LoopPairSelectionIssue {
    OutsideRetainedList,
    ActiveLoopMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrapperWarning {
    LoopPairSelectionCleared {
        index: u64,
        reason: LoopPairSelectionIssue,
    },
}

fn invalid(message: &str) -> FlutzError {
    FlutzError::InvalidInput(format!("LPRS {message}"))
}

fn validate_source(sample_rate: u64, channels: u64) -> Result<()> {
    if sample_rate == 0 || channels == 0 {
        return Err(invalid(
            "source sample rate and channel count must be nonzero",
        ));
    }
    Ok(())
}

fn payload_length(header: u64, stride: u64, count: u64) -> Result<u64> {
    if header < HEADER_LENGTH || stride < PAIR_LENGTH {
        return Err(invalid(
            "header or pair record is shorter than its stable fields",
        ));
    }
    count
        .checked_mul(stride)
        .and_then(|length| header.checked_add(length))
        .ok_or_else(|| invalid("payload extent overflows"))
}

fn normalize_selection(
    selected: Option<u64>,
    pairs: &[LoopPairRecord],
    active_loop: Option<MediaLoop>,
    warnings: &mut Vec<WrapperWarning>,
) -> Option<u64> {
    let index = selected?;
    let pair = usize::try_from(index)
        .ok()
        .and_then(|index| pairs.get(index));
    let reason = match pair {
        None => Some(LoopPairSelectionIssue::OutsideRetainedList),
        Some(record) => {
            let matching = active_loop.is_some_and(|region| {
                region.unit
                    == LoopUnit::SampleFrames {
                        start: record.pair.start_frame(),
                        end: record.pair.end_frame(),
                    }
            });
            (!matching).then_some(LoopPairSelectionIssue::ActiveLoopMismatch)
        }
    };
    if let Some(reason) = reason {
        warnings.push(WrapperWarning::LoopPairSelectionCleared { index, reason });
        None
    } else {
        Some(index)
    }
}

pub(super) fn write_loop_pairs(
    list: &LoopPairList,
    active_loop: Option<MediaLoop>,
    warnings: &mut Vec<WrapperWarning>,
) -> Result<Vec<u8>> {
    validate_source(list.source_sample_rate, list.source_channels)?;
    let pairs = retained_pair_prefix(&list.pairs);
    let header_length = HEADER_LENGTH
        .checked_add(list.header_extensions.len() as u64)
        .ok_or_else(|| invalid("header extent overflows"))?;
    let length = payload_length(header_length, list.pair_record_length, pairs.len() as u64)?;
    let length = usize::try_from(length).map_err(|_| invalid("payload cannot fit in memory"))?;
    for record in pairs {
        LoopPair::try_new(
            record.pair.start_frame(),
            record.pair.end_frame(),
            list.source_frame_count,
        )
        .map_err(|error| invalid(&error.to_string()))?;
        if record.extensions.len() as u64 != list.pair_record_length - PAIR_LENGTH {
            return Err(invalid(
                "pair extension length does not match the declared stride",
            ));
        }
    }
    let selected = normalize_selection(list.selected_index, pairs, active_loop, warnings);
    let mut out = Vec::new();
    out.try_reserve_exact(length)
        .map_err(|error| invalid(&format!("cannot allocate payload: {error}")))?;
    for value in [
        header_length,
        list.pair_record_length,
        list.source_sample_rate,
        list.source_channels,
        list.source_frame_count,
        pairs.len() as u64,
        selected.unwrap_or(u64::MAX),
    ] {
        write_u64(&mut out, value);
    }
    out.extend_from_slice(&list.header_extensions);
    for record in pairs {
        write_u64(&mut out, record.pair.start_frame());
        write_u64(&mut out, record.pair.end_frame());
        out.extend_from_slice(&record.extensions);
    }
    Ok(out)
}

pub(super) fn read_loop_pairs(
    bytes: &[u8],
    active_loop: Option<MediaLoop>,
    warnings: &mut Vec<WrapperWarning>,
) -> Result<LoopPairList> {
    let mut cursor = Cursor::new(bytes);
    let header_length = read_u64(&mut cursor)?;
    let pair_record_length = read_u64(&mut cursor)?;
    let source_sample_rate = read_u64(&mut cursor)?;
    let source_channels = read_u64(&mut cursor)?;
    let source_frame_count = read_u64(&mut cursor)?;
    let pair_count = read_u64(&mut cursor)?;
    let selected = read_u64(&mut cursor)?;
    let length = payload_length(header_length, pair_record_length, pair_count)?;
    if length != bytes.len() as u64 {
        return Err(invalid("payload length does not match the declared extent"));
    }
    validate_source(source_sample_rate, source_channels)?;
    let retained_count = match effective_pair_limit() {
        Some(limit) => pair_count.min(limit as u64),
        None => pair_count,
    };
    let retained_count =
        usize::try_from(retained_count).map_err(|_| invalid("pair count cannot fit in memory"))?;
    let header_extension_length = usize::try_from(header_length - HEADER_LENGTH)
        .map_err(|_| invalid("header extension cannot fit in memory"))?;
    let header_extensions = cursor.read(header_extension_length)?.to_vec();
    let mut pairs = Vec::new();
    pairs
        .try_reserve_exact(retained_count)
        .map_err(|error| invalid(&format!("cannot allocate retained pairs: {error}")))?;
    for _ in 0..retained_count {
        let start = read_u64(&mut cursor)?;
        let end = read_u64(&mut cursor)?;
        let pair = LoopPair::try_new(start, end, source_frame_count)
            .map_err(|error| invalid(&error.to_string()))?;
        let extension_length = usize::try_from(pair_record_length - PAIR_LENGTH)
            .map_err(|_| invalid("pair extension cannot fit in memory"))?;
        pairs.push(LoopPairRecord {
            pair,
            extensions: cursor.read(extension_length)?.to_vec(),
        });
    }
    // The complete extent was checked above; capped-away records remain opaque.
    let selected_index = normalize_selection(
        (selected != u64::MAX).then_some(selected),
        &pairs,
        active_loop,
        warnings,
    );
    Ok(LoopPairList {
        source_sample_rate,
        source_channels,
        source_frame_count,
        selected_index,
        header_extensions,
        pair_record_length,
        pairs,
    })
}
