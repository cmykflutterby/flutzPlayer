pub(super) mod codec;
mod model;
mod settings;
mod wire;

pub use codec::{
    read_fns, read_fns_with_report, validate_fns_magic, write_fns, FnsChunkId, FnsReadReport,
    FnsWarning,
};
pub use model::{
    AnalysisRecord, FnsDefaults, FnsFile, FnsUnknownChunk, MasterMixerRecord, MixerSetRecord,
    MixerStripRecord, OptionalU64, PlayTick, RawEnum, SubsongRecord, TimingRecord,
};
pub use settings::{
    resolve_length, resolve_mixer_settings, resolve_settings, FnsMixerDefaults, FnsPreferences,
    FnsResolvedMixerSettings, FnsResolvedSettings, FnsSourceContext, LengthResolution,
    ResolvedFilterProfile, ResolvedLoopState, ResolvedRegion, ResolvedRenderMode, SettingsWarning,
};
