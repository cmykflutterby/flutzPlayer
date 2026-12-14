//! flutzPlayer chiptune playback engine.

mod analysis;
mod analysis_queue;
mod channel_state;
mod engine;
mod memory;
mod mixer_config;
mod order;
mod seek;
mod swing_meter;

pub use analysis::{analyze_subsong, LoopAnalysis, LoopAnalysisSource};
pub use channel_state::ChannelState;
pub use engine::{
    ChiptuneEngine, EngineError, EngineOptions, RenderReport, TransportState,
    UnresolvedSilenceAction, MIN_SILENCE_TIMEOUT_MS,
};
pub use flutz_format_nsf::ResolvedLoopState;
pub use memory::{ChiptuneMemoryHooks, WorkerMemoryBinder};
pub use mixer_config::{
    ChipStrip, ChiptuneMaster, ChiptuneMixerConfig, MasterDefaults, MixerConfigError, RenderMode,
};
pub use nes_hardware::{ChannelId, ChannelSnapshot, ChipId, Region, ShapeEvent};
pub use nes_render_authentic::BoardProfile;
pub use order::SubsongOrder;
pub use seek::{seek_checkpoint, CheckpointCache, SeekResult, CHECKPOINT_INTERVAL};
mod length;
mod loop_state;
pub use length::{resolve_play_length, ResolvedPlayLength};
