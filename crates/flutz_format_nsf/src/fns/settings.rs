use std::collections::BTreeMap;

use crate::fns::model::{
    FnsDefaults, MasterMixerRecord, MixerSetRecord, MixerStripRecord, PlayTick, RawEnum,
    SubsongRecord, TimingRecord,
};
use nsf_format::{NsfFile, PlayRates, Region, Regions};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ResolvedRenderMode {
    Authentic,
    Enhanced,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ResolvedRegion {
    Ntsc,
    Pal,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ResolvedFilterProfile {
    Famicom,
    Nes001,
    Raw,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ResolvedLoopState {
    Off,
    Infinite,
    Counted,
}

impl RawEnum {
    pub fn as_render_mode(self) -> Option<ResolvedRenderMode> {
        render_mode(self.0)
    }

    pub fn as_region(self) -> Option<ResolvedRegion> {
        region(self.0)
    }

    pub fn as_filter_profile(self) -> Option<ResolvedFilterProfile> {
        filter_profile(self.0)
    }

    pub fn as_loop_state(self) -> Option<ResolvedLoopState> {
        loop_state(self.0)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum LengthResolution {
    SubsongTiming,
    SourceTime,
    Analysis,
    DefaultLength,
    Preference,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnsPreferences {
    pub render_mode: ResolvedRenderMode,
    pub region: ResolvedRegion,
    pub region_follows_file: bool,
    pub filter_profile: ResolvedFilterProfile,
    pub loop_state: ResolvedLoopState,
    pub loop_count: u64,
    pub default_length_ms: u64,
}

impl Default for FnsPreferences {
    fn default() -> Self {
        Self {
            render_mode: ResolvedRenderMode::Enhanced,
            region: ResolvedRegion::Ntsc,
            region_follows_file: true,
            filter_profile: ResolvedFilterProfile::Famicom,
            loop_state: ResolvedLoopState::Off,
            loop_count: 2,
            default_length_ms: 150_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnsSourceContext {
    pub regions: Regions,
    pub play_rates: PlayRates,
    pub source_times_ms: Vec<i32>,
    pub source_names: Vec<String>,
    pub source_authors: Vec<String>,
    pub source_artist: String,
}

impl Default for FnsSourceContext {
    fn default() -> Self {
        Self {
            regions: Regions {
                mask: 1,
                preferred: None,
            },
            play_rates: PlayRates::default(),
            source_times_ms: Vec::new(),
            source_names: Vec::new(),
            source_authors: Vec::new(),
            source_artist: String::new(),
        }
    }
}

impl FnsSourceContext {
    pub fn from_nsf_bytes(bytes: &[u8]) -> flutz_core::Result<Self> {
        let file = nsf_format::parse(bytes)
            .map_err(|error| flutz_core::FlutzError::InvalidInput(error.to_string()))?;
        Ok(Self::from_nsf_file(&file))
    }

    pub(crate) fn from_nsf_file(file: &NsfFile<'_>) -> Self {
        let header = file.header();
        let metadata = file.metadata();
        Self {
            regions: header.regions,
            play_rates: header.rates,
            source_times_ms: metadata.times_ms.clone(),
            source_names: metadata.track_labels.clone(),
            source_authors: metadata.track_authors.clone(),
            source_artist: metadata.artist.clone().unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsWarning {
    DendyRegionUsesPal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnsResolvedSettings {
    pub render_mode: ResolvedRenderMode,
    pub region: ResolvedRegion,
    pub filter_profile: ResolvedFilterProfile,
    pub loop_state: ResolvedLoopState,
    pub loop_count: u64,
    pub length_play_ticks: PlayTick,
    pub length_source: LengthResolution,
    pub name: String,
    pub author: String,
    pub warnings: Vec<SettingsWarning>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FnsMixerDefaults {
    pub master: MasterMixerRecord,
    pub strips: Vec<MixerStripRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnsResolvedMixerSettings {
    pub master: MasterMixerRecord,
    pub strips: Vec<MixerStripRecord>,
}

pub fn resolve_settings(
    subsong: Option<&SubsongRecord>,
    defaults: &FnsDefaults,
    source: &FnsSourceContext,
    preferences: &FnsPreferences,
    subsong_index: u64,
    analysis_length: Option<PlayTick>,
) -> FnsResolvedSettings {
    let mut warnings = Vec::new();
    let sub = subsong;
    let render_mode = sub
        .and_then(|s| render_mode(s.render_mode.0))
        .or_else(|| render_mode(defaults.render_mode.0))
        .unwrap_or(preferences.render_mode);
    let region = sub
        .and_then(|s| region(s.region.0))
        .or_else(|| region(defaults.region.0))
        .unwrap_or_else(|| {
            source_region(
                source.regions,
                preferences.region,
                preferences.region_follows_file,
                &mut warnings,
            )
        });
    let filter_profile = sub
        .and_then(|s| filter_profile(s.filter_profile.0))
        .or_else(|| filter_profile(defaults.filter_profile.0))
        .unwrap_or(preferences.filter_profile);
    let loop_state = sub
        .and_then(|s| loop_state(s.loop_state.0))
        .or_else(|| loop_state(defaults.loop_state.0))
        .unwrap_or(preferences.loop_state);
    let loop_count = sub
        .map(|s| s.loop_count)
        .filter(|value| value.set)
        .or_else(|| defaults.loop_count.set.then_some(defaults.loop_count))
        .map(|value| value.value)
        .unwrap_or(preferences.loop_count);

    let timing = sub.and_then(|record| {
        record
            .timings
            .iter()
            .find(|timing| timing.region.0 == region_to_raw(region))
    });
    let (length_play_ticks, length_source) = resolve_length(
        timing,
        source,
        preferences,
        defaults,
        subsong_index,
        region,
        analysis_length,
    );
    let name = sub
        .map(|record| record.metadata.project_name.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            usize::try_from(subsong_index)
                .ok()
                .and_then(|index| source.source_names.get(index))
                .filter(|value| !value.is_empty())
                .cloned()
        })
        .unwrap_or_else(|| format!("Song {}", subsong_index.saturating_add(1)));
    let author = sub
        .map(|record| record.metadata.artist.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            usize::try_from(subsong_index)
                .ok()
                .and_then(|index| source.source_authors.get(index))
                .filter(|value| !value.is_empty())
                .cloned()
        })
        .unwrap_or_else(|| source.source_artist.clone());

    FnsResolvedSettings {
        render_mode,
        region,
        filter_profile,
        loop_state,
        loop_count,
        length_play_ticks,
        length_source,
        name,
        author,
        warnings,
    }
}

/// Resolve scopes for one mode. Callers provide the mode-specific hardware defaults so this
/// format crate does not depend on either renderer's mixer or pan layout.
pub fn resolve_mixer_settings(
    mixer_sets: &[MixerSetRecord],
    subsong_index: u64,
    render_mode: ResolvedRenderMode,
    hardware_defaults: &FnsMixerDefaults,
) -> FnsResolvedMixerSettings {
    let mode_id = match render_mode {
        ResolvedRenderMode::Authentic => 1,
        ResolvedRenderMode::Enhanced => 2,
    };
    let file_set = mixer_sets
        .iter()
        .find(|set| set.scope.0 == 1 && set.subsong_index == 0 && set.render_mode.0 == mode_id);
    let subsong_set = mixer_sets.iter().find(|set| {
        set.scope.0 == 2 && set.subsong_index == subsong_index && set.render_mode.0 == mode_id
    });

    let master = subsong_set
        .filter(|set| set.has_master)
        .or_else(|| file_set.filter(|set| set.has_master))
        .map(|set| set.master.clone())
        .unwrap_or_else(|| hardware_defaults.master.clone());

    let mut resolved: BTreeMap<(u64, u64), MixerStripRecord> = hardware_defaults
        .strips
        .iter()
        .filter(|strip| valid_strip(strip.chip, strip.channel))
        .cloned()
        .map(|strip| ((strip.chip, strip.channel), strip))
        .collect();
    for set in [file_set, subsong_set].into_iter().flatten() {
        for strip in &set.strips {
            if !valid_strip(strip.chip, strip.channel) {
                continue;
            }
            let entry = resolved
                .entry((strip.chip, strip.channel))
                .or_insert_with(|| MixerStripRecord {
                    chip: strip.chip,
                    channel: strip.channel,
                    ..MixerStripRecord::default()
                });
            apply_strip(entry, strip, render_mode);
        }
    }
    FnsResolvedMixerSettings {
        master,
        strips: resolved.into_values().collect(),
    }
}

fn apply_strip(
    target: &mut MixerStripRecord,
    source: &MixerStripRecord,
    render_mode: ResolvedRenderMode,
) {
    target.volume = source.volume;
    target.mute = source.mute;
    if render_mode == ResolvedRenderMode::Enhanced {
        target.pan = source.pan;
        target.gain_db = source.gain_db;
        target.limiter_enabled = source.limiter_enabled;
        target.limiter_amount = source.limiter_amount;
        target.limiter_release = source.limiter_release;
        target.reverb = source.reverb;
        target.chorus = source.chorus;
    }
}

fn valid_strip(chip: u64, channel: u64) -> bool {
    let count = match chip {
        0 => 5,
        1 => 3,
        2 => 6,
        3 => 1,
        4 => 3,
        5 => 8,
        6 => 3,
        _ => return false,
    };
    channel < count
}

fn render_mode(value: u64) -> Option<ResolvedRenderMode> {
    match value {
        1 => Some(ResolvedRenderMode::Authentic),
        2 => Some(ResolvedRenderMode::Enhanced),
        _ => None,
    }
}

fn region(value: u64) -> Option<ResolvedRegion> {
    match value {
        1 => Some(ResolvedRegion::Ntsc),
        2 => Some(ResolvedRegion::Pal),
        _ => None,
    }
}

fn filter_profile(value: u64) -> Option<ResolvedFilterProfile> {
    match value {
        1 => Some(ResolvedFilterProfile::Famicom),
        2 => Some(ResolvedFilterProfile::Nes001),
        3 => Some(ResolvedFilterProfile::Raw),
        _ => None,
    }
}

fn loop_state(value: u64) -> Option<ResolvedLoopState> {
    match value {
        1 => Some(ResolvedLoopState::Off),
        2 => Some(ResolvedLoopState::Infinite),
        3 => Some(ResolvedLoopState::Counted),
        _ => None,
    }
}

fn source_region(
    regions: Regions,
    preferred: ResolvedRegion,
    follows_file: bool,
    warnings: &mut Vec<SettingsWarning>,
) -> ResolvedRegion {
    let ntsc = regions.supports(Region::Ntsc);
    let pal = regions.supports(Region::Pal);
    if follows_file {
        if ntsc && !pal {
            return ResolvedRegion::Ntsc;
        }
        if pal && !ntsc {
            return ResolvedRegion::Pal;
        }
        if !ntsc && !pal && regions.supports(Region::Dendy) {
            warnings.push(SettingsWarning::DendyRegionUsesPal);
            return ResolvedRegion::Pal;
        }
    }
    preferred
}

fn region_to_raw(region: ResolvedRegion) -> u64 {
    match region {
        ResolvedRegion::Ntsc => 1,
        ResolvedRegion::Pal => 2,
    }
}

pub fn resolve_length(
    timing: Option<&TimingRecord>,
    source: &FnsSourceContext,
    preferences: &FnsPreferences,
    defaults: &FnsDefaults,
    subsong_index: u64,
    region: ResolvedRegion,
    analysis_length: Option<PlayTick>,
) -> (PlayTick, LengthResolution) {
    if let Some(timing) = timing.filter(|record| record.length_play_ticks.0 != 0) {
        return (timing.length_play_ticks, LengthResolution::SubsongTiming);
    }
    if let Some(ms) = source
        .source_times_ms
        .get(usize::try_from(subsong_index).unwrap_or(usize::MAX))
        .copied()
        .filter(|ms| *ms > 0)
    {
        return (
            milliseconds_to_play_ticks(ms as u64, source.play_rates, region),
            LengthResolution::SourceTime,
        );
    }
    if let Some(length) = analysis_length.filter(|length| length.0 != 0) {
        return (length, LengthResolution::Analysis);
    }
    if defaults.default_length_ms.set {
        return (
            milliseconds_to_play_ticks(defaults.default_length_ms.value, source.play_rates, region),
            LengthResolution::DefaultLength,
        );
    }
    (
        milliseconds_to_play_ticks(preferences.default_length_ms, source.play_rates, region),
        LengthResolution::Preference,
    )
}

fn milliseconds_to_play_ticks(ms: u64, rates: PlayRates, region: ResolvedRegion) -> PlayTick {
    let region = match region {
        ResolvedRegion::Ntsc => Region::Ntsc,
        ResolvedRegion::Pal => Region::Pal,
    };
    let period_us = u64::from(rates.period_us(region));
    let total_us = ms.saturating_mul(1_000);
    PlayTick(total_us.saturating_add(period_us.saturating_sub(1)) / period_us)
}
