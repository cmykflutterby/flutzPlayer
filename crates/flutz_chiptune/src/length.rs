//! NSF/FNS subsong length precedence.

use flutz_format_nsf::{
    resolve_length, resolve_settings, FnsFile, FnsPreferences, FnsResolvedSettings,
    FnsSourceContext, LengthResolution, PlayTick, ResolvedFilterProfile, ResolvedLoopState,
    ResolvedRegion, ResolvedRenderMode,
};
use nes_hardware::Region;

use crate::{BoardProfile, EngineError, EngineOptions, RenderMode};

pub(crate) fn minimum_analysis_ticks(play_rate_us: u16, silence_timeout_ms: u64) -> u64 {
    1_500_u64
        .max(silence_timeout_ms)
        .saturating_mul(1_000)
        .div_ceil(u64::from(play_rate_us).max(1))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedPlayLength {
    pub play_ticks: PlayTick,
    pub source: LengthResolution,
}

/// Resolves length using FNS subsong timing, source metadata, analysis, file defaults, then the
/// configured preference. `source_bytes` must contain the NSF/NSFe source, not the FNS wrapper.
/// Analysis-derived lengths are at least 1500 ms; explicit file timings are unchanged.
pub fn resolve_play_length(
    fns: Option<&FnsFile>,
    source_bytes: &[u8],
    song: u8,
    region: Region,
    default_length_ms: u64,
    analysis_length: Option<PlayTick>,
) -> Result<ResolvedPlayLength, EngineError> {
    let source = FnsSourceContext::from_nsf_bytes(source_bytes).map_err(EngineError::Format)?;
    let defaults = fns.map(|file| file.defaults.clone()).unwrap_or_default();
    let preferences = FnsPreferences {
        default_length_ms,
        ..FnsPreferences::default()
    };
    let resolved_region = match region {
        Region::Ntsc => ResolvedRegion::Ntsc,
        Region::Pal => ResolvedRegion::Pal,
    };
    let timing = fns
        .and_then(|file| {
            file.subsongs
                .iter()
                .find(|sub| sub.subsong_index == u64::from(song))
        })
        .and_then(|sub| {
            sub.timings.iter().find(|timing| {
                timing.region.0
                    == match resolved_region {
                        ResolvedRegion::Ntsc => 1,
                        ResolvedRegion::Pal => 2,
                    }
            })
        });
    let source_region = match region {
        Region::Ntsc => nsf_system::nsf_format::Region::Ntsc,
        Region::Pal => nsf_system::nsf_format::Region::Pal,
    };
    let minimum_ticks = minimum_analysis_ticks(source.play_rates.period_us(source_region), 0);
    let (play_ticks, source_kind) = resolve_length(
        timing,
        &source,
        &preferences,
        &defaults,
        u64::from(song),
        resolved_region,
        analysis_length.map(|length| PlayTick(length.0.max(minimum_ticks))),
    );
    Ok(ResolvedPlayLength {
        play_ticks,
        source: source_kind,
    })
}

pub(crate) fn resolve_loop_settings(
    fns: Option<&FnsFile>,
    source_bytes: &[u8],
    song: u8,
    options: crate::EngineOptions,
) -> Result<(ResolvedLoopState, u64), EngineError> {
    let source = FnsSourceContext::from_nsf_bytes(source_bytes).map_err(EngineError::Format)?;
    let defaults = fns.map(|file| file.defaults.clone()).unwrap_or_default();
    let preferences = FnsPreferences {
        render_mode: match options.mode {
            RenderMode::Authentic => ResolvedRenderMode::Authentic,
            RenderMode::Enhanced => ResolvedRenderMode::Enhanced,
        },
        region: match options.region {
            Region::Ntsc => ResolvedRegion::Ntsc,
            Region::Pal => ResolvedRegion::Pal,
        },
        region_follows_file: options.region_follows_file,
        filter_profile: match options.board {
            BoardProfile::Famicom => ResolvedFilterProfile::Famicom,
            BoardProfile::Nes001 => ResolvedFilterProfile::Nes001,
            BoardProfile::Raw => ResolvedFilterProfile::Raw,
        },
        loop_state: options.loop_state,
        loop_count: options.loop_count,
        default_length_ms: options.track_length_ms,
        ..FnsPreferences::default()
    };
    let settings = resolve_settings_for_song(fns, &source, song, &preferences, &defaults);
    Ok((settings.loop_state, settings.loop_count))
}

pub(crate) fn resolve_subsong_settings(
    fns: Option<&FnsFile>,
    source_bytes: &[u8],
    song: u8,
    options: EngineOptions,
) -> Result<FnsResolvedSettings, EngineError> {
    let source = FnsSourceContext::from_nsf_bytes(source_bytes).map_err(EngineError::Format)?;
    let defaults = fns.map(|file| file.defaults.clone()).unwrap_or_default();
    let preferences = FnsPreferences {
        render_mode: match options.mode {
            RenderMode::Authentic => ResolvedRenderMode::Authentic,
            RenderMode::Enhanced => ResolvedRenderMode::Enhanced,
        },
        region: match options.region {
            Region::Ntsc => ResolvedRegion::Ntsc,
            Region::Pal => ResolvedRegion::Pal,
        },
        region_follows_file: options.region_follows_file,
        filter_profile: match options.board {
            BoardProfile::Famicom => ResolvedFilterProfile::Famicom,
            BoardProfile::Nes001 => ResolvedFilterProfile::Nes001,
            BoardProfile::Raw => ResolvedFilterProfile::Raw,
        },
        loop_state: options.loop_state,
        loop_count: options.loop_count,
        default_length_ms: options.track_length_ms,
    };
    Ok(resolve_settings_for_song(
        fns,
        &source,
        song,
        &preferences,
        &defaults,
    ))
}

fn resolve_settings_for_song(
    fns: Option<&FnsFile>,
    source: &FnsSourceContext,
    song: u8,
    preferences: &FnsPreferences,
    defaults: &flutz_format_nsf::FnsDefaults,
) -> FnsResolvedSettings {
    let subsong = fns.and_then(|file| {
        file.subsongs
            .iter()
            .find(|sub| sub.subsong_index == u64::from(song))
    });
    resolve_settings(
        subsong,
        defaults,
        source,
        preferences,
        u64::from(song),
        None,
    )
}
