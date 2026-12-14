//! Seek by fast-forwarding the hardware with no renderer attached.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

use nes_hardware::{NullEventSink, Region};
use nsf_system::{nsf_format, NsfMachine, NsfMachineCheckpoint};

use crate::EngineError;

/// Play ticks between cached checkpoints; play tick 0 is always cached.
pub const CHECKPOINT_INTERVAL: u64 = 600;

/// CPU cycles one play tick may take before a seek gives up; far above the longest play
/// period (65,535 us is about 117,000 NTSC CPU cycles).
const MAX_CYCLES_PER_PLAY_TICK: u64 = 1_000_000;

/// Machine checkpoints of one subsong, keyed by play tick (0 and every
/// [`CHECKPOINT_INTERVAL`] ticks).
#[derive(Clone, Debug, Default)]
pub struct CheckpointCache {
    checkpoints: BTreeMap<u64, NsfMachineCheckpoint>,
}

impl CheckpointCache {
    pub fn len(&self) -> usize {
        self.checkpoints.len()
    }

    pub fn is_empty(&self) -> bool {
        self.checkpoints.is_empty()
    }

    pub fn play_ticks(&self) -> impl Iterator<Item = u64> + '_ {
        self.checkpoints.keys().copied()
    }

    pub fn get(&self, play_tick: u64) -> Option<&NsfMachineCheckpoint> {
        self.checkpoints.get(&play_tick)
    }

    /// Nearest cached checkpoint at or before `play_tick`.
    pub fn at_or_before(&self, play_tick: u64) -> Option<(u64, &NsfMachineCheckpoint)> {
        self.checkpoints
            .range(..=play_tick)
            .next_back()
            .map(|(&tick, checkpoint)| (tick, checkpoint))
    }

    /// Stores a checkpoint; only play tick 0 and multiples of [`CHECKPOINT_INTERVAL`] are kept.
    pub fn insert(&mut self, play_tick: u64, checkpoint: NsfMachineCheckpoint) {
        if play_tick.is_multiple_of(CHECKPOINT_INTERVAL) {
            self.checkpoints.insert(play_tick, checkpoint);
        }
    }

    pub fn clear(&mut self) {
        self.checkpoints.clear();
    }
}

/// Result of [`seek_checkpoint`].
#[derive(Clone, Debug)]
pub struct SeekResult {
    /// Machine state at the start of the target play tick.
    pub checkpoint: NsfMachineCheckpoint,
    /// Cacheable checkpoints passed on the way, by play tick.
    pub passed: Vec<(u64, NsfMachineCheckpoint)>,
}

/// Fast-forwards subsong `song` (zero-based) of the NSF in `bytes` to play tick `target`: the
/// state right after the CPU cycle in which that play deadline is reached (tick 0 is the state
/// right after track start). Starts from `from` when given, otherwise from track start; `from`
/// must lie at or before the target. Runs with no audio events, so it can run on any thread.
pub fn seek_checkpoint(
    bytes: &[u8],
    region: Region,
    song: u8,
    target: u64,
    from: Option<&NsfMachineCheckpoint>,
) -> Result<SeekResult, EngineError> {
    seek_checkpoint_cancellable(bytes, region, song, target, from, None)
}

pub(crate) fn seek_checkpoint_cancellable(
    bytes: &[u8],
    region: Region,
    song: u8,
    target: u64,
    from: Option<&NsfMachineCheckpoint>,
    cancelled: Option<&AtomicBool>,
) -> Result<SeekResult, EngineError> {
    let file = nsf_format::parse(bytes).map_err(EngineError::Parse)?;
    let mut machine = NsfMachine::new(&file, region).map_err(EngineError::Machine)?;
    let mut sink = NullEventSink;
    let mut passed = Vec::new();
    match from {
        Some(checkpoint) => machine
            .restore(checkpoint, &mut sink)
            .map_err(EngineError::Checkpoint)?,
        None => {
            machine
                .start_track(&file, song, &mut sink)
                .map_err(EngineError::Machine)?;
            passed.push((0, machine.checkpoint()));
        }
    }
    let start = machine.play_ticks_started();
    if start > target {
        return Err(EngineError::SeekBehindStart { start, target });
    }
    let limit = (target - start + 1).saturating_mul(MAX_CYCLES_PER_PLAY_TICK);
    let mut cycles = 0_u64;
    while machine.play_ticks_started() < target {
        if cycles.is_multiple_of(4096) && cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(EngineError::SeekCancelled);
        }
        let cycle = machine
            .clock_cpu_cycle(&mut sink)
            .map_err(EngineError::Machine)?;
        cycles += 1;
        if cycles > limit {
            return Err(EngineError::SeekStalled {
                reached: machine.play_ticks_started(),
                target,
            });
        }
        if cycle.play_deadlines_reached != 0 {
            let tick = machine.play_ticks_started();
            if tick > target {
                return Err(EngineError::SeekOvershot {
                    reached: tick,
                    target,
                });
            }
            if tick.is_multiple_of(CHECKPOINT_INTERVAL) {
                passed.push((tick, machine.checkpoint()));
            }
        }
    }
    Ok(SeekResult {
        checkpoint: machine.checkpoint(),
        passed,
    })
}
