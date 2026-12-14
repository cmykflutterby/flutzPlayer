use flutz_formats::{PeqPresetFile, SourceAudioBlock, TrackMetadata};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub struct OptionalU64 {
    pub set: bool,
    pub value: u64,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub struct RawEnum(pub u64);

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub struct PlayTick(pub u64);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FnsFile {
    pub header_flags: u64,
    pub chunk_table_flags: u64,
    pub source: SourceAudioBlock,
    pub metadata: TrackMetadata,
    pub defaults: FnsDefaults,
    pub subsongs: Vec<SubsongRecord>,
    pub mixer_sets: Vec<MixerSetRecord>,
    pub peq: Option<PeqPresetFile>,
    /// Saved loop analyses (`ANLS`); empty when none were saved.
    pub analyses: Vec<AnalysisRecord>,
    pub unknown_chunks: Vec<FnsUnknownChunk>,
}

/// One saved subsong analysis. `payload` is opaque to the file format: the playback engine
/// that wrote it defines its contents and ignores payloads it cannot read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AnalysisRecord {
    pub subsong_index: u64,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FnsDefaults {
    pub render_mode: RawEnum,
    pub region: RawEnum,
    pub filter_profile: RawEnum,
    pub loop_state: RawEnum,
    pub loop_count: OptionalU64,
    pub default_length_ms: OptionalU64,
    pub silence_timeout_ms: Option<u32>,
    pub trailing: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubsongRecord {
    pub subsong_index: u64,
    pub metadata: TrackMetadata,
    pub render_mode: RawEnum,
    pub region: RawEnum,
    pub filter_profile: RawEnum,
    pub loop_state: RawEnum,
    pub loop_count: OptionalU64,
    pub timings: Vec<TimingRecord>,
    pub trailing: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TimingRecord {
    pub region: RawEnum,
    pub length_source: RawEnum,
    pub length_play_ticks: PlayTick,
    pub has_loop: bool,
    pub loop_start_play_tick: PlayTick,
    pub loop_end_play_tick: PlayTick,
    pub trailing: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MixerSetRecord {
    pub scope: RawEnum,
    pub subsong_index: u64,
    pub render_mode: RawEnum,
    pub has_master: bool,
    pub master: MasterMixerRecord,
    pub strips: Vec<MixerStripRecord>,
    pub trailing: Vec<u8>,
}

impl Default for MixerSetRecord {
    fn default() -> Self {
        Self {
            scope: RawEnum(1),
            subsong_index: 0,
            render_mode: RawEnum(1),
            has_master: false,
            master: MasterMixerRecord::default(),
            strips: Vec::new(),
            trailing: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MasterMixerRecord {
    pub volume_db: f64,
    pub limiter_enabled: bool,
    pub limiter_amount: f64,
    pub limiter_release: f64,
    pub reverb: f64,
    pub chorus: f64,
    pub eq_low_db: f64,
    pub eq_mid_db: f64,
    pub eq_high_db: f64,
    pub pan: f64,
}

impl Default for MasterMixerRecord {
    fn default() -> Self {
        Self {
            volume_db: 0.0,
            limiter_enabled: false,
            limiter_amount: 0.25,
            limiter_release: 0.5,
            reverb: 0.0,
            chorus: 0.0,
            eq_low_db: 0.0,
            eq_mid_db: 0.0,
            eq_high_db: 0.0,
            pan: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MixerStripRecord {
    pub chip: u64,
    pub channel: u64,
    pub volume: f64,
    pub mute: bool,
    pub pan: f64,
    pub gain_db: f64,
    pub limiter_enabled: bool,
    pub limiter_amount: f64,
    pub limiter_release: f64,
    pub reverb: f64,
    pub chorus: f64,
    pub trailing: Vec<u8>,
}

impl Default for MixerStripRecord {
    fn default() -> Self {
        Self {
            chip: 0,
            channel: 0,
            volume: 1.0,
            mute: false,
            pan: 0.0,
            gain_db: 0.0,
            limiter_enabled: false,
            limiter_amount: 0.25,
            limiter_release: 0.5,
            reverb: 0.0,
            chorus: 0.0,
            trailing: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FnsUnknownChunk {
    pub chunk_id: [u8; 4],
    pub flags: u64,
    pub ordinal: u64,
    pub payload: Vec<u8>,
}
