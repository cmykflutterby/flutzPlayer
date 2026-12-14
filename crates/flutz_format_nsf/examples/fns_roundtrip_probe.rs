use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use flutz_core::FlutzError;
use flutz_format_nsf::{
    probe_fns_metadata, read_fns_with_report, register_nsf_formats, resolve_mixer_settings,
    resolve_settings, write_fns, AnalysisRecord, FnsDefaults, FnsFile, FnsMixerDefaults,
    FnsPreferences, FnsSourceContext, FnsUnknownChunk, LengthResolution, MasterMixerRecord,
    MixerSetRecord, MixerStripRecord, OptionalU64, PlayTick, RawEnum, ResolvedFilterProfile,
    ResolvedLoopState, ResolvedRegion, ResolvedRenderMode, SubsongRecord, TimingRecord,
};
use flutz_formats::{
    FormatRegistry, MetadataField, PeqConfig, PeqPresetFile, PresetMetadata, SourceAudioBlock,
    TrackMetadata,
};
use nsf_format::{parse as parse_nsf, FileVariant, PlayRates, Regions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mode = env::args().nth(1).unwrap_or_else(|| "all".to_owned());
    if mode != "all" {
        return Err(format!("unknown mode {mode:?}; expected all").into());
    }

    check_full_roundtrip()?;
    check_table_order()?;
    check_malformed_inputs()?;
    check_warning_preservation()?;
    check_example_sources()?;
    check_settings_resolution()?;
    check_metadata_probe_and_registry()?;
    println!("fns-roundtrip: all cases ok");
    Ok(())
}

fn check_full_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
    let file = full_file(minimal_nsf(), true);
    let encoded = write_fns(&file)?;
    let decoded = read_fns_with_report(&encoded)?;
    assert!(!decoded.warnings.is_empty());
    let reencoded = write_fns(&decoded.file)?;
    assert_eq!(encoded, reencoded);
    assert_eq!(decoded.file.unknown_chunks[0].payload, b"opaque-data");
    assert_eq!(decoded.file.defaults.trailing, [0xA1, 0xA2]);
    assert_eq!(decoded.file.defaults.silence_timeout_ms, Some(1_250));
    assert_eq!(decoded.file.subsongs[0].timings[0].trailing, [0xB1, 0xB2]);
    assert_eq!(decoded.file.subsongs[0].render_mode, RawEnum(91));
    assert_eq!(
        decoded.file.subsongs[0].metadata.notes,
        "Track-specific notes"
    );
    assert_eq!(
        decoded.file.subsongs[0].metadata.extra_fields[0].key,
        "subkey"
    );
    assert_eq!(decoded.file.mixer_sets[0].render_mode, RawEnum(77));
    assert_eq!(decoded.file.analyses, file.analyses);
    let mut without = file.clone();
    without.analyses.clear();
    let without_bytes = write_fns(&without)?;
    assert!(read_fns_with_report(&without_bytes)?
        .file
        .analyses
        .is_empty());
    assert!(
        !without_bytes.windows(4).any(|id| id == b"ANLS"),
        "ANLS written with no analyses"
    );
    println!("full-populated-byte-roundtrip: ok");
    Ok(())
}

fn check_table_order() -> Result<(), Box<dyn std::error::Error>> {
    let mut file = full_file(minimal_nsf(), false);
    file.unknown_chunks.push(FnsUnknownChunk {
        chunk_id: *b"YET!",
        flags: 3,
        ordinal: 4,
        payload: b"earlier-unknown".to_vec(),
    });
    let encoded = write_fns(&file)?;
    let shuffled = shuffle_table_records(&encoded);
    let original = read_fns_with_report(&encoded)?;
    let reordered = read_fns_with_report(&shuffled)?;
    assert_eq!(original.file, reordered.file);
    assert_eq!(original.file.unknown_chunks[0].payload, b"earlier-unknown");
    assert_eq!(original.file.unknown_chunks[1].payload, b"opaque-data");
    println!("shuffled-table-entries: ok");
    Ok(())
}

fn check_malformed_inputs() -> Result<(), Box<dyn std::error::Error>> {
    let encoded = write_fns(&full_file(minimal_nsf(), false))?;
    expect_invalid("missing-magic", b"BADFNS");
    expect_invalid("header-shorter-than-52", &encoded[..51]);

    let mut bad = encoded.clone();
    set_u64(&mut bad, 4, 51);
    expect_invalid("header-size-below-52", &bad);
    let mut bad = encoded.clone();
    set_u64(&mut bad, 4, u64::MAX);
    expect_invalid("header-size-beyond-file", &bad);
    let mut bad = encoded.clone();
    set_u64(&mut bad, 20, (encoded.len() + 1) as u64);
    expect_invalid("file-size-mismatch", &bad);

    let mut bad = encoded.clone();
    set_u64(&mut bad, 28, u64::MAX);
    expect_invalid("table-out-of-bounds", &bad);
    let mut bad = encoded.clone();
    set_u64(&mut bad, 36, read_u64(&encoded, 36) - 1);
    expect_invalid("table-length-mismatch", &bad);
    let mut bad = encoded.clone();
    set_u64(&mut bad, 44, read_u64(&encoded, 44) + 1);
    expect_invalid("header-table-count-disagreement", &bad);
    let mut bad = encoded.clone();
    bad[52..56].copy_from_slice(b"BAD!");
    expect_invalid("table-magic", &bad);

    let (row, _, _) = chunk(&encoded, *b"NSRC", 0);
    let mut bad = encoded.clone();
    set_u64(&mut bad, row + 4, u64::MAX);
    expect_invalid("chunk-offset-overflow", &bad);
    let mut bad = encoded.clone();
    set_u64(&mut bad, row + 12, u64::MAX);
    expect_invalid("chunk-length-overflow", &bad);
    let mut bad = encoded.clone();
    set_u64(&mut bad, row + 4, encoded.len() as u64 + 1);
    set_u64(&mut bad, row + 12, 0);
    expect_invalid("chunk-extent-out-of-bounds", &bad);

    let (_, analyses_start, _) = chunk(&encoded, *b"ANLS", 0);
    let mut bad = encoded.clone();
    set_u64(&mut bad, analyses_start, u64::MAX);
    expect_invalid("analysis-count-oversized", &bad);
    let mut bad = encoded.clone();
    set_u64(&mut bad, analyses_start + 8, u64::MAX);
    expect_invalid("analysis-record-truncated", &bad);

    let mut bad = encoded.clone();
    set_chunk_id(&mut bad, *b"NSRC", 0, *b"MISS");
    expect_invalid("missing-required-chunk", &bad);
    let mut bad = encoded.clone();
    set_chunk_id(&mut bad, *b"XTRA", 0, *b"META");
    expect_invalid("duplicate-singleton-chunk", &bad);

    let (source_row, source_start, _) = chunk(&encoded, *b"NSRC", 0);
    let mut bad = encoded.clone();
    set_u64(&mut bad, source_start, u64::MAX);
    expect_invalid("truncated-length-prefixed-field", &bad);
    let mut bad = encoded.clone();
    bad[source_start + 8] = 0xFF;
    expect_invalid("invalid-utf8", &bad);
    let mut bad = encoded.clone();
    set_u64(&mut bad, source_blob_length_offset(&encoded), u64::MAX);
    expect_invalid("blob-length-out-of-range", &bad);
    let mut bad = encoded.clone();
    let ndef_start = chunk(&encoded, *b"NDEF", 0).1;
    bad[ndef_start + 32] = 2;
    expect_invalid("invalid-bool", &bad);

    let mut bad = encoded.clone();
    let (subs_row, subs_start, _) = chunk(&encoded, *b"SUBS", 0);
    set_u64(&mut bad, subs_start + 8, u64::MAX);
    expect_invalid("record-length-out-of-range", &bad);
    let _ = subs_row;

    let mut bad = encoded.clone();
    set_u64(&mut bad, subs_start, u64::from(u32::MAX));
    expect_invalid("oversized-subsong-record-count", &bad);
    let mut bad = encoded.clone();
    let (_, mix_start, _) = chunk(&encoded, *b"NMIX", 0);
    set_u64(&mut bad, mix_start, u64::from(u32::MAX));
    expect_invalid("oversized-mixer-set-count", &bad);

    let mut bad = encoded.clone();
    let timing_count_offset = subs_timing_count_offset(&encoded);
    set_u64(&mut bad, timing_count_offset, u64::from(u32::MAX));
    expect_invalid("oversized-timing-count", &bad);
    let mut bad = encoded.clone();
    let strip_count_offset = mixer_strip_count_offset(&encoded);
    assert_eq!(read_u64(&encoded, strip_count_offset), 1);
    set_u64(&mut bad, strip_count_offset, u64::from(u32::MAX));
    expect_invalid("oversized-strip-count", &bad);

    let mut bad = encoded.clone();
    let (_, source_start, _) = chunk(&encoded, *b"NSRC", 0);
    let blob_len_offset = source_blob_length_offset(&encoded);
    let empty_chunk_len = blob_len_offset + 8 - source_start;
    set_u64(&mut bad, blob_len_offset, 0);
    set_u64(&mut bad, source_row + 12, empty_chunk_len as u64);
    expect_invalid("empty-nsrc", &bad);
    let mut bad = encoded.clone();
    bad[source_blob_length_offset(&encoded) + 8] = b'X';
    expect_invalid("nsf-format-rejects-source", &bad);

    let mut duplicate_subsong = full_file(minimal_nsf(), false);
    duplicate_subsong
        .subsongs
        .push(duplicate_subsong.subsongs[0].clone());
    expect_invalid("duplicate-subsong-index", &write_fns(&duplicate_subsong)?);
    let mut duplicate_timing = full_file(minimal_nsf(), false);
    let duplicate_record = duplicate_timing.subsongs[0].timings[0].clone();
    duplicate_timing.subsongs[0].timings.push(duplicate_record);
    expect_invalid("duplicate-timing-region", &write_fns(&duplicate_timing)?);
    let mut duplicate_set = full_file(minimal_nsf(), false);
    duplicate_set
        .mixer_sets
        .push(duplicate_set.mixer_sets[0].clone());
    expect_invalid("duplicate-mixer-set-key", &write_fns(&duplicate_set)?);
    let mut duplicate_strip = full_file(minimal_nsf(), false);
    let duplicate_record = duplicate_strip.mixer_sets[0].strips[0].clone();
    duplicate_strip.mixer_sets[0].strips.push(duplicate_record);
    expect_invalid("duplicate-strip-key", &write_fns(&duplicate_strip)?);
    println!("malformed-input-cases: ok");
    Ok(())
}

fn check_warning_preservation() -> Result<(), Box<dyn std::error::Error>> {
    let mut file = full_file(minimal_nsf(), true);
    file.source.format_id = "wrong-id".to_owned();
    file.subsongs[0].subsong_index = 9;
    file.subsongs[0].timings[0].region = RawEnum(88);
    file.mixer_sets[0].scope = RawEnum(2);
    file.mixer_sets[0].subsong_index = 99;
    file.mixer_sets[0].strips[0].chip = 99;
    let invalid_channel = MixerStripRecord {
        chip: 0,
        channel: 99,
        ..MixerStripRecord::default()
    };
    file.mixer_sets[0].strips.push(invalid_channel);
    let bytes = write_fns(&file)?;
    let report = read_fns_with_report(&bytes)?;
    assert!(report.warnings.len() >= 7, "{:?}", report.warnings);
    assert_eq!(report.file.source.format_id, "nsf");
    assert_eq!(report.file.subsongs[0].subsong_index, 9);
    assert_eq!(report.file.subsongs[0].timings[0].region, RawEnum(88));
    assert_eq!(report.file.mixer_sets[0].strips[0].chip, 99);
    assert_eq!(report.file.unknown_chunks[0].flags, 0x55);
    assert!(report
        .warnings
        .iter()
        .any(|warning| warning.message.contains("channel (0, 99)")));
    println!("warnings-load-and-preserve-raw-data: ok");
    Ok(())
}

fn check_example_sources() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("crate has no repository root")?
        .to_path_buf();
    let examples = root.join("_local").join("nsf-examples");
    if !examples.exists() {
        return Err(format!("missing required sample directory {}", examples.display()).into());
    }
    let mut files = fs::read_dir(&examples)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    files.sort();
    let mut count = 0;
    for path in files {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        if !["nsf", "nsfe"]
            .iter()
            .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        {
            continue;
        }
        let bytes = fs::read(&path)?;
        let (format_id, media_type) = source_identity(&bytes)?;
        let file = FnsFile {
            source: SourceAudioBlock {
                format_id: format_id.to_owned(),
                original_filename: path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_owned(),
                media_type: media_type.to_owned(),
                bytes: bytes.clone(),
            },
            ..FnsFile::default()
        };
        let encoded = write_fns(&file)?;
        let probed = probe_fns_metadata(&encoded)?;
        assert_eq!(probed.song_count, nsf_format::parse(&bytes)?.header().songs);
        let mut loaded = read_fns_with_report(&encoded)?.file;
        loaded.metadata.project_name = "Edited title".to_owned();
        let saved = write_fns(&loaded)?;
        let reopened = read_fns_with_report(&saved)?.file;
        assert_eq!(reopened.source.bytes, bytes, "{}", path.display());
        count += 1;
    }
    assert!(
        count > 0,
        "no NSF/NSFe examples found in {}",
        examples.display()
    );
    println!("example-source-byte-preservation: {count} files ok");
    Ok(())
}

fn check_settings_resolution() -> Result<(), Box<dyn std::error::Error>> {
    let defaults = FnsDefaults {
        render_mode: RawEnum(1),
        region: RawEnum(1),
        filter_profile: RawEnum(1),
        loop_state: RawEnum(1),
        loop_count: OptionalU64 {
            set: true,
            value: 3,
        },
        default_length_ms: OptionalU64 {
            set: true,
            value: 2_000,
        },
        silence_timeout_ms: Some(2_000),
        trailing: Vec::new(),
    };
    let timing = TimingRecord {
        region: RawEnum(2),
        length_source: RawEnum(6),
        length_play_ticks: PlayTick(777),
        has_loop: false,
        ..TimingRecord::default()
    };
    let sub = SubsongRecord {
        subsong_index: 0,
        metadata: TrackMetadata {
            project_name: "Subsong".to_owned(),
            artist: "Sub author".to_owned(),
            ..TrackMetadata::default()
        },
        render_mode: RawEnum(2),
        region: RawEnum(2),
        filter_profile: RawEnum(3),
        loop_state: RawEnum(3),
        loop_count: OptionalU64 {
            set: true,
            value: 4,
        },
        timings: vec![timing],
        ..SubsongRecord::default()
    };
    let prefs = FnsPreferences::default();
    let mut source = source_context();
    source.source_names = vec!["Source name".to_owned()];
    source.source_authors = vec!["Source author".to_owned()];
    source.source_times_ms = vec![10_000];
    let resolved = resolve_settings(Some(&sub), &defaults, &source, &prefs, 0, None);
    assert_eq!(resolved.render_mode, ResolvedRenderMode::Enhanced);
    assert_eq!(resolved.region, ResolvedRegion::Pal);
    assert_eq!(resolved.filter_profile, ResolvedFilterProfile::Raw);
    assert_eq!(resolved.loop_state, ResolvedLoopState::Counted);
    assert_eq!(resolved.loop_count, 4);
    assert_eq!(resolved.length_play_ticks, PlayTick(777));
    assert_eq!(resolved.length_source, LengthResolution::SubsongTiming);
    assert_eq!(resolved.name, "Subsong");
    assert_eq!(resolved.author, "Sub author");
    println!("settings-subsong-overrides: ok");

    let mut unknown_enum_sub = sub.clone();
    unknown_enum_sub.render_mode = RawEnum(91);
    unknown_enum_sub.region = RawEnum(91);
    unknown_enum_sub.filter_profile = RawEnum(91);
    unknown_enum_sub.loop_state = RawEnum(91);
    let inherited = resolve_settings(Some(&unknown_enum_sub), &defaults, &source, &prefs, 0, None);
    assert_eq!(inherited.render_mode, ResolvedRenderMode::Authentic);
    assert_eq!(inherited.region, ResolvedRegion::Ntsc);
    assert_eq!(inherited.filter_profile, ResolvedFilterProfile::Famicom);
    assert_eq!(inherited.loop_state, ResolvedLoopState::Off);
    println!("unknown-setting-enums-inherit: ok");

    let no_timing = SubsongRecord::default();
    let source_time = resolve_settings(
        Some(&no_timing),
        &FnsDefaults::default(),
        &source,
        &prefs,
        0,
        None,
    );
    assert_eq!(source_time.length_source, LengthResolution::SourceTime);
    let mut no_time_source = source.clone();
    no_time_source.source_times_ms.clear();
    let analyzed = resolve_settings(
        Some(&no_timing),
        &FnsDefaults::default(),
        &no_time_source,
        &prefs,
        0,
        Some(PlayTick(900)),
    );
    assert_eq!(analyzed.length_source, LengthResolution::Analysis);
    let file_default = resolve_settings(
        Some(&no_timing),
        &defaults,
        &no_time_source,
        &prefs,
        0,
        None,
    );
    assert_eq!(file_default.length_source, LengthResolution::DefaultLength);
    let preference = resolve_settings(
        Some(&no_timing),
        &FnsDefaults::default(),
        &no_time_source,
        &prefs,
        0,
        None,
    );
    assert_eq!(preference.length_source, LengthResolution::Preference);
    assert_eq!(preference.loop_count, 2);
    println!("settings-length-precedence-and-defaults: ok");

    let mut dual_region = source_context();
    dual_region.regions = Regions {
        mask: 3,
        preferred: Some(nsf_format::Region::Pal),
    };
    let dual = resolve_settings(None, &FnsDefaults::default(), &dual_region, &prefs, 0, None);
    assert_eq!(dual.region, ResolvedRegion::Ntsc);
    let mut dendy = source_context();
    dendy.regions = Regions {
        mask: 4,
        preferred: Some(nsf_format::Region::Dendy),
    };
    let dendy_settings = resolve_settings(None, &FnsDefaults::default(), &dendy, &prefs, 0, None);
    assert_eq!(dendy_settings.region, ResolvedRegion::Pal);
    assert!(!dendy_settings.warnings.is_empty());
    println!("settings-dual-region-dendy-and-fallbacks: ok");

    let mut file_set = MixerSetRecord::default();
    file_set.master.volume_db = -2.0;
    file_set.strips.push(MixerStripRecord::default());
    file_set.strips[0].chip = 0;
    file_set.strips[0].channel = 0;
    file_set.strips[0].volume = 0.75;
    let mut sub_set = MixerSetRecord {
        scope: RawEnum(2),
        subsong_index: 0,
        has_master: true,
        ..MixerSetRecord::default()
    };
    sub_set.master.volume_db = -4.0;
    let sub_strip = MixerStripRecord {
        chip: 0,
        channel: 0,
        volume: 0.25,
        mute: true,
        ..MixerStripRecord::default()
    };
    sub_set.strips.push(sub_strip);
    let mut defaults = FnsMixerDefaults::default();
    let default_strip = MixerStripRecord {
        chip: 0,
        channel: 0,
        pan: -0.5,
        ..MixerStripRecord::default()
    };
    defaults.strips.push(default_strip);
    let resolved_mixer = resolve_mixer_settings(
        &[file_set, sub_set],
        0,
        ResolvedRenderMode::Authentic,
        &defaults,
    );
    assert_eq!(resolved_mixer.master.volume_db, -4.0);
    assert_eq!(resolved_mixer.strips[0].volume, 0.25);
    assert!(resolved_mixer.strips[0].mute);
    assert_eq!(resolved_mixer.strips[0].pan, -0.5);
    println!("settings-mixer-scope-resolution: ok");
    Ok(())
}

fn check_metadata_probe_and_registry() -> Result<(), Box<dyn std::error::Error>> {
    let mut metadata_file = full_file(minimal_nsf(), false);
    metadata_file.metadata.project_name.clear();
    metadata_file.metadata.album.clear();
    let encoded = write_fns(&metadata_file)?;
    let metadata = probe_fns_metadata(&encoded)?;
    assert_eq!(metadata.song_count, 2);
    assert_eq!(metadata.metadata.project_name, "Probe source");
    assert_eq!(metadata.subsongs.len(), 1);
    assert_eq!(metadata.source_context.source_artist, "Source artist");
    let source_context = FnsSourceContext::from_nsf_bytes(&minimal_nsf())?;
    assert!(source_context.regions.supports(nsf_format::Region::Ntsc));
    let mut registry: FormatRegistry = FormatRegistry::new();
    register_nsf_formats(&mut registry);
    assert_eq!(registry.descriptors().len(), 3);
    assert_eq!(registry.find_by_extension("NSF").unwrap().id, "nsf");
    assert_eq!(registry.find_by_extension(".nsfe").unwrap().id, "nsfe");
    assert_eq!(registry.find_by_extension("fns").unwrap().id, "fns");
    println!("metadata-probe-and-registry-registration: ok");
    Ok(())
}

fn full_file(source_bytes: Vec<u8>, with_trailing: bool) -> FnsFile {
    let trailing = if with_trailing {
        vec![0xA1, 0xA2]
    } else {
        Vec::new()
    };
    let mut file = FnsFile {
        header_flags: 0x1234,
        chunk_table_flags: 0x5678,
        source: SourceAudioBlock {
            format_id: "nsf".to_owned(),
            original_filename: "probe.nsf".to_owned(),
            media_type: "audio/x-nsf".to_owned(),
            bytes: source_bytes,
        },
        metadata: TrackMetadata {
            project_name: "Probe project".to_owned(),
            source_filename: "probe.nsf".to_owned(),
            artist: "Probe artist".to_owned(),
            extra_fields: vec![MetadataField {
                key: "key".to_owned(),
                value: "value".to_owned(),
            }],
            ..TrackMetadata::default()
        },
        defaults: FnsDefaults {
            render_mode: RawEnum(if with_trailing { 91 } else { 2 }),
            region: RawEnum(1),
            filter_profile: RawEnum(3),
            loop_state: RawEnum(2),
            loop_count: OptionalU64 {
                set: true,
                value: 2,
            },
            default_length_ms: OptionalU64 {
                set: false,
                value: 77,
            },
            silence_timeout_ms: with_trailing.then_some(1_250),
            trailing: trailing.clone(),
        },
        subsongs: vec![SubsongRecord {
            subsong_index: 0,
            metadata: TrackMetadata {
                project_name: "Track one".to_owned(),
                artist: "Track author".to_owned(),
                album: "A track-level album".to_owned(),
                notes: "Track-specific notes".to_owned(),
                extra_fields: vec![MetadataField {
                    key: "subkey".to_owned(),
                    value: "subvalue".to_owned(),
                }],
                ..TrackMetadata::default()
            },
            render_mode: RawEnum(if with_trailing { 91 } else { 0 }),
            region: RawEnum(0),
            filter_profile: RawEnum(0),
            loop_state: RawEnum(0),
            loop_count: OptionalU64 {
                set: false,
                value: 42,
            },
            timings: vec![TimingRecord {
                region: RawEnum(if with_trailing { 88 } else { 1 }),
                length_source: RawEnum(if with_trailing { 77 } else { 6 }),
                length_play_ticks: PlayTick(1234),
                has_loop: true,
                loop_start_play_tick: PlayTick(100),
                loop_end_play_tick: PlayTick(400),
                trailing: if with_trailing {
                    vec![0xB1, 0xB2]
                } else {
                    Vec::new()
                },
            }],
            trailing: trailing.clone(),
        }],
        mixer_sets: vec![MixerSetRecord {
            scope: RawEnum(1),
            subsong_index: 0,
            render_mode: RawEnum(if with_trailing { 77 } else { 2 }),
            has_master: true,
            master: MasterMixerRecord {
                volume_db: -1.5,
                pan: 0.25,
                ..MasterMixerRecord::default()
            },
            strips: vec![MixerStripRecord {
                chip: 0,
                channel: 0,
                volume: 0.8,
                pan: -0.4,
                ..MixerStripRecord::default()
            }],
            trailing: trailing.clone(),
        }],
        peq: Some(PeqPresetFile {
            metadata: PresetMetadata::default(),
            config: PeqConfig::default(),
            extra_fields: BTreeMap::new(),
        }),
        unknown_chunks: vec![FnsUnknownChunk {
            chunk_id: *b"XTRA",
            flags: 0x55,
            ordinal: 17,
            payload: b"opaque-data".to_vec(),
        }],
        analyses: vec![
            AnalysisRecord {
                subsong_index: 0,
                payload: b"engine-defined-analysis".to_vec(),
            },
            AnalysisRecord {
                subsong_index: 0,
                payload: Vec::new(),
            },
        ],
    };
    if with_trailing {
        file.mixer_sets[0].strips[0].trailing = vec![0xC1];
    }
    file
}

fn source_context() -> FnsSourceContext {
    FnsSourceContext {
        regions: Regions {
            mask: 1,
            preferred: None,
        },
        play_rates: PlayRates {
            ntsc_us: 16_639,
            pal_us: 19_997,
            dendy_us: 0,
        },
        ..FnsSourceContext::default()
    }
}

fn minimal_nsf() -> Vec<u8> {
    let mut bytes = vec![0; 129];
    bytes[..5].copy_from_slice(b"NESM\x1a");
    bytes[5] = 1;
    bytes[6] = 2;
    bytes[7] = 1;
    bytes[8..10].copy_from_slice(&0x8000_u16.to_le_bytes());
    bytes[10..12].copy_from_slice(&0x8000_u16.to_le_bytes());
    bytes[12..14].copy_from_slice(&0x8000_u16.to_le_bytes());
    bytes[14..26].copy_from_slice(b"Probe source");
    bytes[46..59].copy_from_slice(b"Source artist");
    bytes[128] = 0x60;
    bytes
}

fn source_identity(
    bytes: &[u8],
) -> Result<(&'static str, &'static str), Box<dyn std::error::Error>> {
    let source = parse_nsf(bytes)?;
    Ok(match source.variant() {
        FileVariant::Nsf1 => ("nsf", "audio/x-nsf"),
        FileVariant::Nsfe => ("nsfe", "audio/x-nsfe"),
        FileVariant::Nsf2 => ("nsf2", "audio/x-nsf"),
    })
}

fn chunk(bytes: &[u8], id: [u8; 4], occurrence: usize) -> (usize, usize, usize) {
    let table_start = read_u64(bytes, 28) as usize;
    let count = read_u64(bytes, table_start + 20) as usize;
    let mut found = 0;
    for index in 0..count {
        let row = table_start + 28 + index * 36;
        if bytes[row..row + 4] == id {
            if found == occurrence {
                let offset = read_u64(bytes, row + 4) as usize;
                let length = read_u64(bytes, row + 12) as usize;
                return (row, offset, length);
            }
            found += 1;
        }
    }
    panic!("missing chunk {id:?} occurrence {occurrence}");
}

fn set_chunk_id(bytes: &mut [u8], id: [u8; 4], occurrence: usize, replacement: [u8; 4]) {
    let (row, _, _) = chunk(bytes, id, occurrence);
    bytes[row..row + 4].copy_from_slice(&replacement);
}

fn shuffle_table_records(bytes: &[u8]) -> Vec<u8> {
    let mut output = bytes.to_vec();
    let table_start = read_u64(bytes, 28) as usize;
    let count = read_u64(bytes, table_start + 20) as usize;
    let start = table_start + 28;
    let record_len = 36;
    let first = output[start..start + record_len].to_vec();
    let second = output[start + record_len..start + 2 * record_len].to_vec();
    output[start..start + record_len].copy_from_slice(&second);
    output[start + record_len..start + 2 * record_len].copy_from_slice(&first);
    assert!(count >= 2);
    output
}

fn source_blob_length_offset(bytes: &[u8]) -> usize {
    let (_, mut offset, _) = chunk(bytes, *b"NSRC", 0);
    for _ in 0..3 {
        let len = read_u64(bytes, offset) as usize;
        offset += 8 + len;
    }
    offset
}

fn subs_timing_count_offset(bytes: &[u8]) -> usize {
    let (_, start, _) = chunk(bytes, *b"SUBS", 0);
    let (_, name_len) = string_len(bytes, start + 24);
    let author_len_pos = start + 24 + 8 + name_len;
    let (_, author_len) = string_len(bytes, author_len_pos);
    author_len_pos + 8 + author_len + 4 * 8 + 9
}

fn mixer_strip_count_offset(bytes: &[u8]) -> usize {
    let (_, start, _) = chunk(bytes, *b"NMIX", 0);
    start + 8 + 8 + 8 + 8 + 8 + 1 + 8 + 1 + 8 * 8
}

fn string_len(bytes: &[u8], offset: usize) -> (usize, usize) {
    (offset, read_u64(bytes, offset) as usize)
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn set_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn expect_invalid(name: &str, bytes: &[u8]) {
    assert!(
        matches!(
            read_fns_with_report(bytes),
            Err(FlutzError::InvalidInput(_))
        ),
        "{name} was not rejected as InvalidInput"
    );
    println!("{name}: ok");
}
