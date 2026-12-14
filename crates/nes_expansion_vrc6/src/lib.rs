//! Konami VRC6 expansion sound hardware model.

mod audio;
mod pulse;
mod regs;
mod saw;

pub use audio::{
    Vrc6Audio, Vrc6AudioSnapshot, Vrc6Checkpoint, Vrc6PublishedSnapshot, Vrc6PulseSnapshot,
    Vrc6SawSnapshot, CHANNELS, MAX_EVENTS_PER_CALL, REGISTER_RANGES,
};
pub use pulse::Vrc6Pulse;
pub use regs::{PulseRegisters, SawRegisters, Vrc6Registers};
pub use saw::Vrc6Saw;
