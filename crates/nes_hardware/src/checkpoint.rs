//! Checkpoint conventions.
//!
//! Each crate owns its checkpoint type as plain data (`Clone + Eq + Hash`). Checkpoints are
//! in-memory only and carry no serialization guarantees. After a restore, the host publishes
//! one `Snapshot` event per enabled channel before any other event at the restore tick.

use std::hash::Hasher;

/// Hashes the state that determines future behavior, excluding absolute time and pure counters
/// (master tick, total cycles, play-tick index) but including every phase (cycle within an
/// instruction, APU cycle parity, divider counters). A hash match is a candidate only; callers
/// confirm a repeat by comparing full checkpoints.
pub trait StateHash {
    fn state_hash<H: Hasher>(&self, state: &mut H);
}
