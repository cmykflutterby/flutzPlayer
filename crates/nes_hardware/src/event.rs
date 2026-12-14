//! Timed audio observation events published by hardware models.

use std::fmt;

use crate::chip::ChannelId;
use crate::clock::MasterTick;

/// One observation from a hardware channel, stamped on the master timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimedAudioEvent {
    pub at: MasterTick,
    pub channel: ChannelId,
    pub payload: AudioEventPayload,
}

impl TimedAudioEvent {
    pub fn new(at: MasterTick, channel: ChannelId, payload: AudioEventPayload) -> TimedAudioEvent {
        TimedAudioEvent {
            at,
            channel,
            payload,
        }
    }
}

/// Event payload families. Authentic rendering needs only `DacLevel` and `Snapshot`; enhanced
/// rendering uses the semantic events. New variants may be added (contract change process).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioEventPayload {
    /// Full channel state, published at startup and after a checkpoint restore.
    Snapshot(ChannelSnapshot),
    /// Native output level at the channel's DAC bit depth.
    DacLevel(u16),
    /// Timer reload in the channel's hardware units.
    Period(u32),
    /// Envelope or constant volume before gating.
    Volume(u8),
    /// Audible gating: length/linear counter, sweep mute, channel enable.
    Gate(bool),
    /// Sequencer or phase restart.
    PhaseReset,
    Shape(ShapeEvent),
    Chip(ChipEvent),
}

/// Complete channel state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ChannelSnapshot {
    pub dac_level: u16,
    pub period: u32,
    pub volume: u8,
    pub gate: bool,
    pub shape: Option<ShapeEvent>,
}

/// Waveform selectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ShapeEvent {
    /// Pulse duty index (APU 0-3, MMC5 0-3, VRC6 0-7).
    Duty(u8),
    /// Noise LFSR mode; `short` is the 93-step mode.
    NoiseMode { short: bool },
    /// VRC6 pulse "ignore duty" (digitized) mode.
    DigitizedMode(bool),
    /// 5B per-channel mixer enables.
    ToneNoiseMix { tone: bool, noise: bool },
}

/// Typed per-chip extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ChipEvent {
    Vrc6(vrc6::Vrc6Event),
    Vrc7(vrc7::Vrc7Event),
    Fds(fds::FdsEvent),
    N163(n163::N163Event),
    S5b(s5b::S5bEvent),
}

pub mod vrc6 {
    /// VRC6 state not represented by the source-neutral channel events.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum Vrc6Event {
        RegisterPeriod(u16),
        FrequencyShift(u8),
        HaltAudio(bool),
        SawAccumulatorRate(u8),
        DividerTimer(u16),
        SequencerStep(u8),
        SawAccumulator(u8),
    }
}

pub mod vrc7 {
    /// VRC7 internal register writes; the FM voice state is derived from them.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum Vrc7Event {
        Register { index: u8, value: u8 },
    }
}

pub mod fds {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum FdsEvent {
        WaveRamWrite { index: u8, value: u8 },
        ModulationTableWrite { value: u8 },
        ModulationFrequency(u16),
        ModulationDepth(u8),
        MasterVolume(u8),
    }
}

pub mod n163 {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum N163Event {
        WaveRamWrite { address: u8, value: u8 },
        ActiveChannels(u8),
    }
}

pub mod s5b {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum S5bEvent {
        NoisePeriod(u8),
        EnvelopePeriod(u16),
        EnvelopeShape(u8),
        EnvelopeEnabled(bool),
    }
}

/// Ordering violation found by [`check_event_window`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventOrderError {
    /// Event at `index` is earlier than the event before it.
    Decreasing { index: usize, at: MasterTick },
    /// Event at `index` is at or after the window end.
    AtOrAfterEnd {
        index: usize,
        at: MasterTick,
        end: MasterTick,
    },
    /// Event at `index` is before the previous window's end.
    BeforeStart {
        index: usize,
        at: MasterTick,
        start: MasterTick,
    },
    /// The window end moved backwards.
    EndDecreased {
        previous: MasterTick,
        end: MasterTick,
    },
}

impl fmt::Display for EventOrderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EventOrderError::Decreasing { index, at } => {
                write!(f, "event {index} at {at} is earlier than its predecessor")
            }
            EventOrderError::AtOrAfterEnd { index, at, end } => {
                write!(f, "event {index} at {at} is not before window end {end}")
            }
            EventOrderError::BeforeStart { index, at, start } => {
                write!(f, "event {index} at {at} is before window start {start}")
            }
            EventOrderError::EndDecreased { previous, end } => {
                write!(f, "window end {end} is before previous end {previous}")
            }
        }
    }
}

impl std::error::Error for EventOrderError {}

/// Validates one observation window `[start, end)`: events nondecreasing, every `at` in the
/// window, and `end >= start`. `start` is the previous window's `end`.
pub fn check_event_window(
    events: &[TimedAudioEvent],
    start: MasterTick,
    end: MasterTick,
) -> Result<(), EventOrderError> {
    if end < start {
        return Err(EventOrderError::EndDecreased {
            previous: start,
            end,
        });
    }
    let mut previous = start;
    for (index, event) in events.iter().enumerate() {
        if event.at < start {
            return Err(EventOrderError::BeforeStart {
                index,
                at: event.at,
                start,
            });
        }
        if event.at < previous {
            return Err(EventOrderError::Decreasing {
                index,
                at: event.at,
            });
        }
        if event.at >= end {
            return Err(EventOrderError::AtOrAfterEnd {
                index,
                at: event.at,
                end,
            });
        }
        previous = event.at;
    }
    Ok(())
}
