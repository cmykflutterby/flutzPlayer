//! Bounded audio-event sinks and backpressure.

use std::fmt;

use crate::event::TimedAudioEvent;

/// Upper bound on events all devices together may emit in one CPU cycle. A host starts a CPU
/// cycle only when the sink reports at least this much remaining capacity.
pub const MAX_EVENTS_PER_CPU_CYCLE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSinkError {
    Full,
}

impl fmt::Display for AudioSinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioSinkError::Full => write!(f, "audio event sink is full"),
        }
    }
}

impl std::error::Error for AudioSinkError {}

/// Receiver of timed audio events. A full sink returns `Full`; optional event classes can be
/// suppressed explicitly by the sink when the observer can reconstruct state another way.
pub trait AudioEventSink {
    fn remaining_capacity(&self) -> usize;
    fn push(&mut self, event: TimedAudioEvent) -> Result<(), AudioSinkError>;

    /// Whether this observer needs per-CPU-cycle VRC6 divider timer updates.
    fn wants_vrc6_divider_timers(&self) -> bool {
        true
    }

    /// Records VRC6 timer updates that the observer elected not to buffer.
    fn record_suppressed_vrc6_divider_timers(&mut self, _count: u64) {}

    /// True when a host may start another CPU cycle.
    fn can_start_cpu_cycle(&self) -> bool {
        self.remaining_capacity() >= MAX_EVENTS_PER_CPU_CYCLE
    }
}

/// A sink that discards events, for hosts that do not observe audio.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullEventSink;

impl AudioEventSink for NullEventSink {
    fn remaining_capacity(&self) -> usize {
        usize::MAX
    }

    fn push(&mut self, _event: TimedAudioEvent) -> Result<(), AudioSinkError> {
        Ok(())
    }
}

/// A fixed-capacity, caller-drained event buffer.
#[derive(Debug, Clone)]
pub struct BoundedEventBuffer {
    events: Vec<TimedAudioEvent>,
    capacity: usize,
}

impl BoundedEventBuffer {
    pub fn with_capacity(capacity: usize) -> BoundedEventBuffer {
        BoundedEventBuffer {
            events: Vec::with_capacity(capacity),
            capacity,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn as_slice(&self) -> &[TimedAudioEvent] {
        &self.events
    }

    pub fn clear(&mut self) {
        self.events.clear();
    }

    /// Removes and returns every buffered event in order.
    pub fn drain(&mut self) -> std::vec::Drain<'_, TimedAudioEvent> {
        self.events.drain(..)
    }
}

impl AudioEventSink for BoundedEventBuffer {
    fn remaining_capacity(&self) -> usize {
        self.capacity - self.events.len()
    }

    fn push(&mut self, event: TimedAudioEvent) -> Result<(), AudioSinkError> {
        if self.events.len() >= self.capacity {
            return Err(AudioSinkError::Full);
        }
        self.events.push(event);
        Ok(())
    }
}
