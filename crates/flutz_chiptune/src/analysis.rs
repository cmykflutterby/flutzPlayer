//! Bounded NSF loop and output-level analysis.

use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    hash::Hasher,
    sync::atomic::{AtomicBool, Ordering},
};

use nes_hardware::{
    AudioEventPayload, BoundedEventBuffer, CpuBusCycle, NullEventSink, Region, StateHash,
    TimedAudioEvent, MAX_EVENTS_PER_CPU_CYCLE,
};
use nsf_system::{NsfMachine, NsfMachineCheckpoint};

use crate::{seek::seek_checkpoint_cancellable, EngineError};

const MAX_ANALYSIS_US: u64 = 15 * 60 * 1_000_000;
const UNRESOLVED_SILENCE_US: u64 = 10_000_000;
/// NSFPlay `DETECT_TIME`: the newest stretch of register writes that must repeat earlier.
const WRITE_MATCH_US: u64 = 30_000_000;
/// NSFPlay `DETECT_INT`: how often the register-write detector is consulted.
const WRITE_CHECK_INTERVAL_US: u64 = 5_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopAnalysisSource {
    StateHash,
    RegisterWrites,
    Default,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopAnalysis {
    pub loop_start: Option<u64>,
    pub loop_end: Option<u64>,
    pub source: LoopAnalysisSource,
    pub proven_silence_end: bool,
    /// For a proven silent ending, the play tick where output levels last changed; the loop
    /// window itself may start later inside the same silence.
    pub proven_silence_start: Option<u64>,
    pub unresolved_silence_start: Option<u64>,
    pub unresolved_silence_end: Option<u64>,
}

#[derive(Clone, Debug)]
pub(crate) struct AnalysisResult {
    pub analysis: LoopAnalysis,
    pub loop_start_checkpoint: Option<NsfMachineCheckpoint>,
    pub loop_end_checkpoint: Option<NsfMachineCheckpoint>,
    /// Encoded loop-start state saved in FNS `ANLS` records; see `loop_state`.
    pub loop_state: Option<Vec<u8>>,
    /// Requested by Reanalyze or Rescan: the analysed length replaces lengths the file
    /// declares (NSFe `time`, FNS subsong timing).
    pub authoritative: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegisterWrite {
    address: u16,
    value: u8,
}

/// Analyze one zero-based subsong, stopping at the first state repeat, an NSFPlay-style
/// register-write repeat (the newest 30 seconds of sound-register writes match an earlier
/// stretch), or 15 minutes of emulated time.
pub fn analyze_subsong(
    bytes: &[u8],
    region: Region,
    song: u8,
) -> Result<LoopAnalysis, EngineError> {
    Ok(analyze_subsong_inner_with_options(bytes, region, song, None, false)?.analysis)
}

pub(crate) fn analyze_subsong_worker(
    bytes: &[u8],
    region: Region,
    song: u8,
    stop_on_unresolved_silence: bool,
    cancelled: &AtomicBool,
) -> Result<AnalysisResult, EngineError> {
    let result = analyze_subsong_inner_with_options(
        bytes,
        region,
        song,
        Some(cancelled),
        stop_on_unresolved_silence,
    )
    .map_err(|error| match error {
        EngineError::SeekCancelled => EngineError::AnalysisCancelled,
        other => other,
    })?;
    crate::loop_state::align_result(bytes, region, song, result)
}

fn analyze_subsong_inner_with_options(
    bytes: &[u8],
    region: Region,
    song: u8,
    cancelled: Option<&AtomicBool>,
    stop_on_unresolved_silence: bool,
) -> Result<AnalysisResult, EngineError> {
    let file = nsf_system::nsf_format::parse(bytes).map_err(EngineError::Parse)?;
    let mut machine = NsfMachine::new(&file, region).map_err(EngineError::Machine)?;
    let mut sink = BoundedEventBuffer::with_capacity(MAX_EVENTS_PER_CPU_CYCLE.saturating_mul(4));
    machine
        .start_track(&file, song, &mut sink)
        .map_err(EngineError::Machine)?;
    let mut levels = HashMap::new();
    apply_level_events(sink.drain(), &mut levels);

    let period_us = u64::from(machine.play_rate_us().max(1));
    let max_ticks = MAX_ANALYSIS_US.div_ceil(period_us);
    let silence_timeout_ticks = UNRESOLVED_SILENCE_US.div_ceil(period_us);
    let write_match_ticks =
        usize::try_from(WRITE_MATCH_US.div_ceil(period_us)).unwrap_or(usize::MAX);
    let write_check_ticks = WRITE_CHECK_INTERVAL_US.div_ceil(period_us);
    let mut write_hashes = Vec::<u64>::new();
    let mut last_write_check = 0_usize;
    let start_checkpoint = machine.checkpoint();
    let mut seen = HashMap::<u64, u64>::new();
    seen.insert(state_hash(&machine), 0);
    let mut level_history = vec![levels.clone()];
    let mut level_changes = vec![false];
    let mut write_history: Vec<Vec<RegisterWrite>> = Vec::new();
    let mut unresolved_silence_start = None;
    let mut unresolved_silence_end = None;
    let mut stable_since = 0;
    let mut previous_levels = levels.clone();
    let mut cycles = 0_u64;

    for tick in 1..=max_ticks {
        let mut writes = Vec::new();
        let mut levels_changed = false;
        while machine.play_ticks_started() < tick {
            if cycles.is_multiple_of(4096)
                && cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed))
            {
                return Err(EngineError::AnalysisCancelled);
            }
            let cycle = machine
                .clock_cpu_cycle(&mut sink)
                .map_err(EngineError::Machine)?;
            cycles += 1;
            if let Some(CpuBusCycle::Write(write)) = cycle.cpu_bus_cycle {
                if is_sound_register(write.address) {
                    writes.push(RegisterWrite {
                        address: write.address,
                        value: write.value,
                    });
                }
            }
            levels_changed |= apply_level_events(sink.drain(), &mut levels);
        }

        write_hashes.push(write_list_hash(&writes));
        write_history.push(writes);
        level_history.push(levels.clone());
        level_changes.push(levels_changed);
        if levels_changed || levels != previous_levels {
            stable_since = tick;
            previous_levels.clone_from(&levels);
        } else if tick.saturating_sub(stable_since) >= silence_timeout_ticks
            && unresolved_silence_start.is_none()
        {
            unresolved_silence_start = Some(stable_since);
            unresolved_silence_end = Some(tick);
        }

        let hash = state_hash(&machine);
        if let Some(&start) = seen.get(&hash) {
            let loop_start_checkpoint = if start == 0 {
                start_checkpoint.clone()
            } else {
                seek_checkpoint_cancellable(bytes, region, song, start, None, cancelled)?.checkpoint
            };
            let mut prior = NsfMachine::new(&file, region).map_err(EngineError::Machine)?;
            prior
                .restore(&loop_start_checkpoint, &mut NullEventSink)
                .map_err(EngineError::Checkpoint)?;
            if machine.same_state(&prior) {
                let silent_from = silent_from(&level_history, &level_changes, start, tick);
                return Ok(AnalysisResult {
                    analysis: LoopAnalysis {
                        loop_start: Some(start),
                        loop_end: Some(tick),
                        source: LoopAnalysisSource::StateHash,
                        proven_silence_end: silent_from.is_some(),
                        proven_silence_start: silent_from,
                        unresolved_silence_start,
                        unresolved_silence_end,
                    },
                    loop_start_checkpoint: Some(loop_start_checkpoint),
                    loop_end_checkpoint: Some(machine.checkpoint()),
                    loop_state: None,
                    authoritative: false,
                });
            }
            seen.insert(hash, tick);
        } else {
            seen.insert(hash, tick);
        }

        if tick.is_multiple_of(write_check_ticks) {
            let since_last_check = last_write_check;
            last_write_check = write_history.len();
            if let Some((start, end)) = find_write_repeat(
                &write_history,
                &write_hashes,
                write_match_ticks,
                since_last_check,
            ) {
                let start_tick = start as u64;
                let end_tick = end as u64;
                let loop_start_checkpoint = if start_tick == 0 {
                    start_checkpoint.clone()
                } else {
                    seek_checkpoint_cancellable(bytes, region, song, start_tick, None, cancelled)?
                        .checkpoint
                };
                let loop_end_checkpoint =
                    seek_checkpoint_cancellable(bytes, region, song, end_tick, None, cancelled)?
                        .checkpoint;
                let silent_from = silent_from(&level_history, &level_changes, start_tick, tick);
                return Ok(AnalysisResult {
                    analysis: LoopAnalysis {
                        loop_start: Some(start_tick),
                        loop_end: Some(end_tick),
                        source: LoopAnalysisSource::RegisterWrites,
                        proven_silence_end: silent_from.is_some(),
                        proven_silence_start: silent_from,
                        unresolved_silence_start,
                        unresolved_silence_end,
                    },
                    loop_start_checkpoint: Some(loop_start_checkpoint),
                    loop_end_checkpoint: Some(loop_end_checkpoint),
                    loop_state: None,
                    authoritative: false,
                });
            }
        }

        if stop_on_unresolved_silence && unresolved_silence_end == Some(tick) {
            return Ok(AnalysisResult {
                analysis: LoopAnalysis {
                    loop_start: None,
                    loop_end: None,
                    source: LoopAnalysisSource::Default,
                    proven_silence_end: false,
                    proven_silence_start: None,
                    unresolved_silence_start,
                    unresolved_silence_end,
                },
                loop_start_checkpoint: None,
                loop_end_checkpoint: None,
                loop_state: None,
                authoritative: false,
            });
        }
    }

    Ok(AnalysisResult {
        analysis: LoopAnalysis {
            loop_start: None,
            loop_end: None,
            source: LoopAnalysisSource::Default,
            proven_silence_end: false,
            proven_silence_start: None,
            unresolved_silence_start,
            unresolved_silence_end,
        },
        loop_start_checkpoint: None,
        loop_end_checkpoint: None,
        loop_state: None,
        authoritative: false,
    })
}

fn state_hash(machine: &NsfMachine) -> u64 {
    let mut hasher = DefaultHasher::new();
    machine.state_hash(&mut hasher);
    hasher.finish()
}

/// NSFPlay `NESDetector::Write` address filter: APU, expansion-chip, and NSF2 IRQ registers.
fn is_sound_register(address: u16) -> bool {
    matches!(
        address,
        0x4000..=0x4013
            | 0x4015
            | 0x4017
            | 0x9000..=0x9002
            | 0xA000..=0xA002
            | 0xB000..=0xB002
            | 0x9010
            | 0x9030
            | 0x4040..=0x4092
            | 0x4800
            | 0xF800
            | 0x5000..=0x5007
            | 0x5010
            | 0x5011
            | 0xC000
            | 0xE000
            | 0x401B..=0x401D
    )
}

fn write_list_hash(writes: &[RegisterWrite]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for write in writes {
        hasher.write_u16(write.address);
        hasher.write_u8(write.value);
    }
    hasher.write_usize(writes.len());
    hasher.finish()
}

/// Per-tick form of NSFPlay `BasicDetector::IsLooped`: the newest `window` ticks must match an
/// earlier stretch, the earliest match wins, and the loop runs from that match to the window.
/// Like NSFPlay, nothing is reported unless sound registers were written since the last check.
fn find_write_repeat(
    history: &[Vec<RegisterWrite>],
    hashes: &[u64],
    window: usize,
    since_last_check: usize,
) -> Option<(usize, usize)> {
    let end = history.len().checked_sub(window)?;
    if history[since_last_check.min(history.len())..]
        .iter()
        .all(Vec::is_empty)
    {
        return None;
    }
    let newest_hashes = &hashes[end..];
    let newest = &history[end..];
    (0..end)
        .find(|&start| {
            &hashes[start..start + window] == newest_hashes
                && &history[start..start + window] == newest
        })
        .map(|start| (start, end))
}

/// When output levels hold still from `start` through `end`, the earliest tick of that
/// unbroken stillness; `None` when the loop contains a level change.
fn silent_from(
    history: &[HashMap<nes_hardware::ChannelId, u16>],
    changes: &[bool],
    start: u64,
    end: u64,
) -> Option<u64> {
    let (Ok(start), Ok(end)) = (usize::try_from(start), usize::try_from(end)) else {
        return None;
    };
    let levels = history.get(start..=end)?;
    let loop_changes = changes.get(start.saturating_add(1)..=end)?;
    if !(levels.windows(2).all(|pair| pair[0] == pair[1])
        && loop_changes.iter().all(|&changed| !changed))
    {
        return None;
    }
    let mut first = start;
    while first > 0 && history[first - 1] == history[first] && !changes[first] {
        first -= 1;
    }
    Some(first as u64)
}

fn apply_level_events(
    events: impl Iterator<Item = TimedAudioEvent>,
    levels: &mut HashMap<nes_hardware::ChannelId, u16>,
) -> bool {
    let mut changed = false;
    for event in events {
        match event.payload {
            AudioEventPayload::Snapshot(snapshot) => {
                changed |=
                    levels.insert(event.channel, snapshot.dac_level) != Some(snapshot.dac_level);
            }
            AudioEventPayload::DacLevel(level) => {
                changed |= levels.insert(event.channel, level) != Some(level);
            }
            _ => {}
        }
    }
    changed
}
