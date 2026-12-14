//! NSF/NSFe/FNS format support for flutzPlayer.

mod fns;
mod metadata;
mod registration;

pub use fns::{
    read_fns, read_fns_with_report, resolve_length, resolve_mixer_settings, resolve_settings,
    validate_fns_magic, write_fns, AnalysisRecord, FnsChunkId, FnsDefaults, FnsFile,
    FnsMixerDefaults, FnsPreferences, FnsReadReport, FnsResolvedMixerSettings, FnsResolvedSettings,
    FnsSourceContext, FnsUnknownChunk, FnsWarning, LengthResolution, MasterMixerRecord,
    MixerSetRecord, MixerStripRecord, OptionalU64, PlayTick, RawEnum, ResolvedFilterProfile,
    ResolvedLoopState, ResolvedRegion, ResolvedRenderMode, SettingsWarning, SubsongRecord,
    TimingRecord,
};
pub use metadata::{
    probe_fns_metadata, resolve_subsong_metadata, split_nsf_copyright, FnsMetadata,
};
pub use registration::{register_nsf_formats, NSF_FORMATS};
