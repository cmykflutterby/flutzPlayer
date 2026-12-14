//! Phase 12.1 probe: chiptune files route through the app format registry and play through
//! `PlaybackController`'s public API (load, render, transport, seek, loop, stop, replace).
//! Phase 12.2 adds the mixer panel's data path: strip meters, strip edits and the HW reset.
//! Phase 12.3 adds the NSF panel's data path: channel display, subsong select, render mode,
//! region and board setters, and (through a windowless app) per-subsong metadata records whose
//! unsaved edits survive subsong changes, plus the `album – project_name` title. Stop keeps
//! mixer edits, edits are kept per subsong, and the FAM/NES loop controls (default five
//! passes, fixed count, infinite, defaults for later files) drive the engine.
//! `--analysis-refresh-only` runs only the stopped-timeline regression with a generated NSF.

use std::{env, fs, path::Path, path::PathBuf};

use flutz_app::{
    app::{AppStartupConfig, DatStartupSummary, FlutzDesktopApp, SoundFontCatalogEntry},
    app_format_registry,
    playback::{ChiptuneLoopDefaults, ChiptuneLoopStyle, ChiptuneOpenDefaults, PlaybackController},
    playlist::PlaylistRepeatMode,
};
use flutz_chiptune::{BoardProfile, ChiptuneMaster, Region, RenderMode};
use flutz_formats::{decode_path_samples_with_symphonia, ContentKind, MasteringCapability};
use flutz_media_controls::NoopMediaControlsBackend;
use flutz_mixer::MixerStripControls;

const BLOCK_FRAMES: usize = 1_024;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    if env::args().any(|arg| arg == "--analysis-refresh-only") {
        return stopped_analysis_refresh_check(&root);
    }
    let nsf_path = env::args().nth(1).map(PathBuf::from).unwrap_or_else(|| {
        root.join("_local")
            .join("nsf-examples")
            .join("Dr. Mario (1990-07-27)(Nintendo R&D1)(Nintendo).nsf")
    });
    let decoded_path = root.join("encoded-audio").join("mp3-44100-stereo.mp3");

    let registry = app_format_registry();
    for extension in ["nsf", "nsfe", "fns", "NSF"] {
        let descriptor = registry
            .find_by_extension(&extension.to_ascii_lowercase())
            .copied()
            .ok_or_else(|| format!("extension {extension} is not registered"))?;
        check(
            descriptor.content_kind == ContentKind::Chiptune
                && descriptor.mastering == MasteringCapability::None,
            format!("{extension} routes to chiptune without mastering"),
        )?;
        println!(
            "registry extension={extension} format_id={} content_kind={} status=ok",
            descriptor.id,
            descriptor.content_kind.as_str()
        );
    }
    let descriptor = registry
        .find_by_extension("nsf")
        .copied()
        .ok_or("nsf descriptor missing")?;

    let mut playback = PlaybackController::new(
        root.join("drops/flutzplayer/data"),
        Vec::<SoundFontCatalogEntry>::new(),
        Default::default(),
        false,
        false,
    );
    let summary = playback.load_chiptune(
        nsf_path.clone(),
        descriptor.id,
        descriptor.friendly_name,
        fs::read(&nsf_path)?,
    )?;
    let loaded = playback
        .chiptune_transport_metadata()
        .ok_or("chiptune metadata missing after load")?;
    check(loaded.songs > 0, "file reports at least one subsong")?;
    check(
        playback.transport_tick() == 0,
        "load starts at the audio origin",
    )?;
    check(!playback.playback_active(), "load leaves playback stopped")?;
    println!(
        "load summary=\"{summary}\" songs={} subsong={} sample_rate={} length_frames={} status=ok",
        loaded.songs, loaded.subsong, loaded.sample_rate, loaded.length_frames
    );
    println!("load status_line=\"{}\"", playback.status_line());

    let one_second_blocks = loaded.sample_rate as usize / BLOCK_FRAMES + 1;
    let mut peak = 0.0f32;
    for _ in 0..one_second_blocks * 3 {
        let report = playback.chiptune_render_probe(BLOCK_FRAMES)?;
        peak = peak.max(report.peak);
    }
    let after_render = playback.debug_metrics();
    println!(
        "render peak={peak:.6} transport_seconds={:.3} transport_tick={} duration_seconds={:.3} playing={} subsong={:?}",
        after_render.transport_seconds,
        after_render.transport_tick,
        after_render.transport_duration_seconds,
        playback.playback_active(),
        playback.chiptune_transport_metadata().map(|m| m.subsong)
    );
    check(peak > 0.0, "rendering produces audio")?;

    let meters = playback.chiptune_channel_meters();
    check(
        meters.len() == 5 && meters.iter().any(|(_, meter)| meter.peak > 0.0),
        format!("Enhanced playback reports five live strip meters: {meters:?}"),
    )?;
    let mut config = playback
        .chiptune_mixer_config()
        .ok_or("chiptune mixer config missing")?;
    for strip in config.strips() {
        config.set_controls(
            strip.channel,
            MixerStripControls {
                mute: true,
                ..strip.controls
            },
        )?;
    }
    // A flat master isolates strip muting from the Enhanced default reverb/chorus tail.
    config.set_master(ChiptuneMaster::default());
    playback.set_chiptune_mixer_config(config.clone())?;
    // The mixer ramps gain changes across one block; the board filter then decays briefly.
    playback.chiptune_render_probe(BLOCK_FRAMES)?;
    let muted = playback.chiptune_render_probe(BLOCK_FRAMES)?;
    check(
        muted.peak < peak * 0.05
            && playback
                .chiptune_channel_meters()
                .iter()
                .all(|(_, meter)| meter.peak == 0.0),
        format!(
            "muting every strip silences output and meters: peak={} meters={:?}",
            muted.peak,
            playback.chiptune_channel_meters()
        ),
    )?;
    config.reset_to_defaults();
    playback.set_chiptune_mixer_config(config)?;
    check(
        playback
            .chiptune_mixer_config()
            .is_some_and(|config| config.is_hardware_default()),
        "HW reset restores hardware defaults",
    )?;
    println!(
        "mixer meters={} mute_all=silent hw_reset=ok status=ok",
        meters.len()
    );
    check(
        playback.transport_tick() > 0,
        "rendering advances play ticks",
    )?;
    check(
        (after_render.transport_seconds - 3.0).abs() < 0.1,
        "three seconds rendered moves the transport about three seconds",
    )?;

    // Analysis applies at a block boundary after it finishes; keep rendering until it lands.
    let mut analyzed_length = playback
        .chiptune_transport_metadata()
        .map(|metadata| metadata.length_frames)
        .unwrap_or(0);
    for _ in 0..one_second_blocks * 30 {
        if analyzed_length != loaded.length_frames {
            break;
        }
        playback.chiptune_render_probe(BLOCK_FRAMES)?;
        analyzed_length = playback
            .chiptune_transport_metadata()
            .map(|metadata| metadata.length_frames)
            .unwrap_or(0);
    }
    println!(
        "analysis initial_length_frames={} analyzed_length_frames={} applied={}",
        loaded.length_frames,
        analyzed_length,
        analyzed_length != loaded.length_frames
    );

    playback.seek_transport_seconds(2.0)?;
    let after_seek = playback.debug_metrics();
    check(
        (after_seek.transport_seconds - 2.0).abs() <= 1.0 / 50.0,
        "seek by seconds lands within one play tick",
    )?;
    let fraction_target = 0.5f32;
    playback.seek_transport_fraction(fraction_target)?;
    let fraction = playback.transport_fraction();
    check(
        (fraction - fraction_target).abs() < 0.01,
        "seek by fraction lands at the requested fraction",
    )?;
    let tick_target = 30u64;
    playback.seek_transport_tick(tick_target)?;
    check(
        playback.transport_tick() == tick_target,
        "seek by play tick is counted from the audio origin",
    )?;
    println!(
        "seek seconds={:.4} fraction={fraction:.4} tick={} status=ok",
        after_seek.transport_seconds,
        playback.transport_tick()
    );

    playback.set_loop_enabled(true)?;
    let looped = playback.chiptune_render_probe(BLOCK_FRAMES)?;
    playback.set_loop_enabled(false)?;
    let unlooped = playback.chiptune_render_probe(BLOCK_FRAMES)?;
    check(
        looped.playing && unlooped.playing,
        "loop toggles keep playback running",
    )?;
    println!("loop toggle_on=ok toggle_off=ok status=ok");

    nsf_panel_controller_checks(&mut playback, BLOCK_FRAMES)?;

    playback.stop()?;
    check(!playback.playback_active(), "stop halts playback")?;
    check(
        playback.transport_tick() == 0,
        "stop rewinds to the audio origin",
    )?;
    println!("stop transport_tick=0 status=ok");

    let mp3 = registry
        .find_by_extension("mp3")
        .copied()
        .ok_or("mp3 descriptor missing")?;
    let decoded = decode_path_samples_with_symphonia(&decoded_path, mp3.id, Some(4_096))?;
    playback.load_decoded_audio_buffer(
        decoded_path.clone(),
        mp3.id,
        mp3.friendly_name,
        decoded,
        None,
    )?;
    check(
        playback.chiptune_transport_metadata().is_none(),
        "loading decoded audio releases the chiptune",
    )?;
    check(
        playback.decoded_transport_metadata().is_some(),
        "decoded audio is loaded after the chiptune",
    )?;
    println!("replace decoded_load_clears_chiptune=true status=ok");

    nsf_panel_app_checks(&root, &nsf_path)?;
    retention_and_loop_app_checks(&root, &nsf_path)?;
    ini_preferences_app_checks(&root, &nsf_path)?;
    fns_save_app_checks(&root, &nsf_path)?;

    println!("chiptune_playback_probe status=ok");
    Ok(())
}

/// Focused UI regression: analysis must update length and loop shading without rendering.
fn stopped_analysis_refresh_check(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use egui_kittest::Harness;
    use std::{
        thread,
        time::{Duration, Instant},
    };

    let output = root
        .join("_local")
        .join("runtime-tests")
        .join("analysis-refresh");
    let data = output.join("data");
    fs::create_dir_all(&data)?;
    let path = output.join("stationary.nsf");
    let player = [
        0xa9, 0x3f, 0x8d, 0x00, 0x40, 0xa9, 0x40, 0x8d, 0x02, 0x40, 0xa9, 0x08, 0x8d, 0x03, 0x40,
        0xa9, 0x01, 0x8d, 0x15, 0x40, 0x60,
    ];
    let mut source = vec![0u8; 128 + player.len()];
    source[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    source[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x00, 0x80]);
    source[128..].copy_from_slice(&player);
    fs::write(&path, source)?;

    let mut harness = Harness::builder().build_eframe(|cc| {
        FlutzDesktopApp::new_with_context(
            &cc.egui_ctx,
            startup_config(data),
            Box::new(NoopMediaControlsBackend::default()),
        )
    });
    harness.state_mut().open_project_path(path);
    let before = harness
        .state()
        .chiptune_transport_metadata()
        .ok_or("no NSF metadata")?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        harness.step();
        let app = harness.state();
        let metadata = app.chiptune_transport_metadata().ok_or("no NSF metadata")?;
        if metadata.length_play_ticks != before.length_play_ticks {
            check(
                app.transport_tick() == 0,
                "analysis does not advance stopped transport",
            )?;
            check(
                app.transport_tick_length() == metadata.length_play_ticks,
                "timeline length updates",
            )?;
            check(
                app.transport_loop_range() == metadata.loop_range_play_ticks,
                "timeline uses engine loop points",
            )?;
            check(
                metadata.loop_range_play_ticks != before.loop_range_play_ticks,
                "loop shading updates",
            )?;
            check(
                app.dirty(),
                "analysis that fills in missing points marks the file dirty",
            )?;
            break;
        }
        check(
            Instant::now() < deadline,
            "analysis reaches the stopped timeline within 30 seconds",
        )?;
        thread::sleep(Duration::from_millis(10));
    }
    println!("chiptune_playback_probe stopped_analysis_refresh=ok");
    Ok(())
}

fn nsf_panel_controller_checks(
    playback: &mut PlaybackController,
    block_frames: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let before = playback
        .chiptune_transport_metadata()
        .ok_or("chiptune metadata missing")?;
    check(before.songs > 1, "the probe file has more than one subsong")?;
    let records = playback.chiptune_subsong_metadata()?;
    check(
        records.len() == usize::from(before.songs),
        format!(
            "one metadata record per subsong: {} records for {} songs",
            records.len(),
            before.songs
        ),
    )?;

    let mut pitched = false;
    for _ in 0..8 {
        playback.chiptune_render_probe(block_frames)?;
        pitched |= playback
            .chiptune_channel_display()
            .iter()
            .any(|display| display.state.snapshot.gate && display.frequency_hz.is_some());
    }
    let display = playback.chiptune_channel_display();
    check(
        display.len() == 5 && pitched,
        format!("channel display lists five APU channels with a sounding pitch: {display:?}"),
    )?;

    let target = before.subsong + 1;
    playback.chiptune_select_subsong(target)?;
    let report = playback.chiptune_render_probe(block_frames)?;
    let selected = playback
        .chiptune_transport_metadata()
        .ok_or("chiptune metadata missing")?;
    check(
        selected.subsong == target && report.playing && playback.playback_active(),
        format!(
            "subsong select keeps playing: subsong={} playing={}",
            selected.subsong, report.playing
        ),
    )?;
    check(
        playback.transport_tick() < 10,
        format!(
            "subsong select starts at the new subsong's origin: tick={}",
            playback.transport_tick()
        ),
    )?;

    playback.chiptune_set_render_mode(RenderMode::Authentic)?;
    playback.chiptune_set_board_profile(BoardProfile::Raw)?;
    playback.chiptune_set_region(Region::Pal)?;
    let report = playback.chiptune_render_probe(block_frames)?;
    let changed = playback
        .chiptune_transport_metadata()
        .ok_or("chiptune metadata missing")?;
    check(
        changed.render_mode == RenderMode::Authentic
            && changed.board == BoardProfile::Raw
            && changed.region == Region::Pal
            && changed.subsong == target
            && report.playing,
        format!(
            "mode, board and region setters apply and keep playing: {:?} {:?} {:?} subsong={}",
            changed.render_mode, changed.board, changed.region, changed.subsong
        ),
    )?;
    check(
        playback.chiptune_region_is_native(Region::Ntsc)
            && !playback.chiptune_region_is_native(Region::Pal),
        "an NTSC-only file reports only NTSC as native",
    )?;
    playback.chiptune_set_region(Region::Ntsc)?;
    playback.chiptune_set_render_mode(RenderMode::Enhanced)?;
    playback.chiptune_set_board_profile(before.board)?;
    println!(
        "nsf_panel records={} display_channels={} subsong_select={} mode_board_region=ok status=ok",
        records.len(),
        display.len(),
        target
    );
    Ok(())
}

fn probe_app(root: &Path) -> Result<FlutzDesktopApp, Box<dyn std::error::Error>> {
    let data_dir = root
        .join("_local")
        .join("runtime-tests")
        .join("chiptune_playback_probe")
        .join("data");
    fs::create_dir_all(&data_dir)?;
    Ok(app_with_data_dir(data_dir))
}

fn app_with_data_dir(data_dir: PathBuf) -> FlutzDesktopApp {
    FlutzDesktopApp::new_with_context(
        &egui::Context::default(),
        startup_config(data_dir),
        Box::new(NoopMediaControlsBackend::default()),
    )
}

fn startup_config(data_dir: PathBuf) -> AppStartupConfig {
    AppStartupConfig {
        data_dir,
        dat_summary: DatStartupSummary::Unavailable("probe runs without DAT files".into()),
        audio_backend: Default::default(),
        debug_memory: false,
        debug_latency: false,
        debug_analyzer: false,
        debug_render_errors: false,
        launch_open_path: None,
    }
}

/// Step 12.5: saving embeds the untouched source and round-trips per-subsong metadata, settings,
/// mixer edits and the file-specific silence timeout through the app's public save/load paths.
fn fns_save_app_checks(root: &Path, nsf_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let source_bytes = fs::read(nsf_path)?;
    let output_dir = root
        .join("_local")
        .join("runtime-tests")
        .join("chiptune_playback_probe")
        .join("fns-save");
    if output_dir.exists() {
        fs::remove_dir_all(&output_dir)?;
    }
    fs::create_dir_all(&output_dir)?;
    let output_path = output_dir.join("saved.fns");

    let mut app = probe_app(root)?;
    app.open_project_path(nsf_path.to_path_buf());
    app.select_chiptune_subsong(1);
    let mut second = app.metadata_edit_state().clone();
    second.project_name = "Saved song two".to_owned();
    second.notes = "Notes for song two".to_owned();
    app.apply_metadata_edit(second);
    app.select_chiptune_subsong(2);
    let mut third = app.metadata_edit_state().clone();
    third.project_name = "Saved song three".to_owned();
    third.notes = "Notes for song three".to_owned();
    app.apply_metadata_edit(third);
    app.select_chiptune_subsong(1);
    check(
        app.metadata_edit_state().project_name == "Saved song two"
            && app.metadata_edit_state().notes == "Notes for song two",
        "each subsong retains its latest metadata before save",
    )?;

    app.set_chiptune_render_mode(RenderMode::Authentic);
    app.set_chiptune_region(Region::Pal);
    app.set_chiptune_board_profile(BoardProfile::Raw);
    app.set_chiptune_loop_passes(4);
    app.set_chiptune_silence_timeout_ms(1_250);
    let mut mixer = app
        .chiptune_mixer_config()
        .ok_or("chiptune mixer missing")?;
    let mut master = mixer.master_for(RenderMode::Authentic);
    master.controls.volume_db = -3.0;
    mixer.set_master_for(RenderMode::Authentic, master);
    app.set_chiptune_mixer_config(mixer);
    app.save_project_to_path(output_path.clone());
    check(
        fs::read(nsf_path)? == source_bytes,
        "saving an FNS never changes the source NSF",
    )?;

    let saved = flutz_format_nsf::read_fns(&fs::read(&output_path)?)?;
    check(
        saved.source.bytes == source_bytes,
        "the FNS embeds the original source bytes",
    )?;
    check(
        saved.defaults.silence_timeout_ms == Some(1_250),
        format!(
            "a non-default silence timeout is saved: {:?}",
            saved.defaults.silence_timeout_ms
        ),
    )?;
    let song_two = saved
        .subsongs
        .iter()
        .find(|record| record.subsong_index == 1)
        .ok_or("saved song two record missing")?;
    let song_three = saved
        .subsongs
        .iter()
        .find(|record| record.subsong_index == 2)
        .ok_or("saved song three record missing")?;
    check(
        song_two.metadata.project_name == "Saved song two"
            && song_two.metadata.notes == "Notes for song two"
            && song_three.metadata.project_name == "Saved song three"
            && song_three.metadata.notes == "Notes for song three",
        "all subsong metadata is serialized into SUBS",
    )?;
    check(
        song_two.render_mode.0 == 1
            && song_two.region.0 == 2
            && song_two.filter_profile.0 == 3
            && song_two.loop_state.0 == 3
            && song_two.loop_count.set
            && song_two.loop_count.value == 4
            && saved
                .subsongs
                .iter()
                .all(|record| record.loop_state.0 == 3 && record.loop_count.value == 4),
        "per-subsong settings and the file-wide loop override are serialized",
    )?;
    check(
        saved.mixer_sets.iter().any(|set| {
            set.scope.0 == 2
                && set.subsong_index == 1
                && set.render_mode.0 == 1
                && set.has_master
                && set.master.volume_db == -3.0
        }),
        "edited master mixer settings are serialized at the edited subsong/mode scope",
    )?;

    let mut metadata = app.metadata_edit_state().clone();
    metadata.notes = "Resaved through Save".to_owned();
    app.apply_metadata_edit(metadata);
    app.save_project();
    check(
        flutz_format_nsf::read_fns(&fs::read(&output_path)?)?
            .subsongs
            .iter()
            .find(|record| record.subsong_index == 1)
            .is_some_and(|record| record.metadata.notes == "Resaved through Save"),
        "Save updates an existing FNS project in place",
    )?;

    app.open_project_path(output_path);
    app.select_chiptune_subsong(1);
    let reopened = app
        .chiptune_transport_metadata()
        .ok_or("reopened FNS transport metadata missing")?;
    check(
        reopened.render_mode == RenderMode::Authentic
            && reopened.region == Region::Pal
            && reopened.board == BoardProfile::Raw
            && reopened.loop_passes == Some(4)
            && reopened.silence_timeout_ms == 1_250,
        format!("saved settings resolve when reopened: {reopened:?}"),
    )?;
    check(
        app.metadata_edit_state().project_name == "Saved song two"
            && app.metadata_edit_state().notes == "Resaved through Save",
        "subsong metadata resolves after reopening",
    )?;
    check(
        app.chiptune_mixer_config().is_some_and(|config| {
            config.master_for(RenderMode::Authentic).controls.volume_db == -3.0
        }),
        "mixer edits resolve after reopening",
    )?;
    println!("fns_save metadata=settings=mixer=silence=source_preserved status=ok");
    Ok(())
}

/// Empty data directory for one ini case.
fn ini_case_dir(root: &Path, case: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = root
        .join("_local")
        .join("runtime-tests")
        .join("chiptune_playback_probe")
        .join("ini")
        .join(case);
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// `[section]`/key pairs every generated preferences.ini has, each with a comment above it.
const INI_KEYS: &[(&str, &[&str])] = &[
    ("", &["default_preset_id"]),
    ("window", &["playlist_open", "metadata_open"]),
    ("playlist", &["repeat_mode"]),
    (
        "chiptune",
        &[
            "render_mode",
            "filter_profile",
            "native_region",
            "region",
            "default_track_length_ms",
            "loop_style",
            "loop_iterations",
            "silence_timeout_ms",
        ],
    ),
    (
        "chiptune.enhanced_master",
        &[
            "volume_db",
            "pan",
            "reverb",
            "chorus",
            "eq_low_db",
            "eq_mid_db",
            "eq_high_db",
            "limiter_enabled",
            "limiter_amount",
        ],
    ),
    (
        "chiptune.authentic_master",
        &[
            "volume_db",
            "pan",
            "reverb",
            "chorus",
            "eq_low_db",
            "eq_mid_db",
            "eq_high_db",
            "limiter_enabled",
            "limiter_amount",
        ],
    ),
    ("decoded_audio_peq", &["bypass"]),
];

/// Checks that every [`INI_KEYS`] entry appears once in its section with a comment line above.
fn check_ini_documented(text: &str) -> Result<(), Box<dyn std::error::Error>> {
    toml::from_str::<toml::Table>(text)
        .map_err(|error| format!("ini is not valid TOML: {error}"))?;
    let mut section = String::new();
    let mut previous = "";
    let mut found = Vec::<(String, String, bool)>::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            section = name.trim_matches(['[', ']']).to_owned();
        } else if let Some((key, _)) = trimmed.split_once(" = ") {
            if !trimmed.starts_with('#') {
                found.push((section.clone(), key.to_owned(), previous.starts_with('#')));
            }
        }
        previous = trimmed;
    }
    for (expected_section, keys) in INI_KEYS {
        for key in *keys {
            let matches: Vec<_> = found
                .iter()
                .filter(|(section, found_key, _)| section == expected_section && found_key == key)
                .collect();
            check(
                matches.len() == 1,
                format!(
                    "[{expected_section}] {key} is written once: {}",
                    matches.len()
                ),
            )?;
            check(
                matches[0].2,
                format!("[{expected_section}] {key} has a comment above it"),
            )?;
        }
    }
    Ok(())
}

/// Step 12.4: `preferences.ini` keys. A missing file is written with every key documented and
/// the code defaults; an existing complete file is left alone; a file missing keys gets them
/// added while values it has are kept (unrecognised words as written, numbers clamped); the
/// `[chiptune]` values drive files opened later and the HW button; `[playlist] repeat_mode`
/// drives new playlists; an unparsable file is left untouched.
fn ini_preferences_app_checks(
    root: &Path,
    nsf_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    // Missing file: written with defaults and documented.
    let dir = ini_case_dir(root, "defaults")?;
    let ini_path = dir.join("preferences.ini");
    let app = app_with_data_dir(dir.clone());
    let text = fs::read_to_string(&ini_path)?;
    check_ini_documented(&text)?;
    check(
        app.chiptune_open_defaults() == ChiptuneOpenDefaults::default()
            && app.chiptune_loop_defaults() == ChiptuneLoopDefaults::default(),
        "a generated ini gives the code defaults",
    )?;
    for expected in [
        "render_mode = \"enhanced\"",
        "filter_profile = \"famicom\"",
        "native_region = \"ntsc\"",
        "region = \"native\"",
        "loop_style = \"fixed\"",
        "loop_iterations = 5",
        "silence_timeout_ms = 2000",
        "repeat_mode = \"playlist\"",
    ] {
        check(
            text.lines().any(|line| line == expected),
            format!("generated ini has `{expected}`"),
        )?;
    }
    println!("ini case=defaults keys_documented=true status=ok");

    // Complete file edited by hand: startup leaves it byte-for-byte alone.
    let edited = format!(
        "# my note\n{}",
        text.replace("render_mode = \"enhanced\"", "render_mode = \"authentic\"")
    );
    fs::write(&ini_path, &edited)?;
    let app = app_with_data_dir(dir.clone());
    check(
        fs::read_to_string(&ini_path)? == edited,
        "startup does not rewrite a complete ini",
    )?;
    check(
        app.chiptune_open_defaults().render_mode == RenderMode::Authentic,
        "a hand-edited render_mode is used",
    )?;
    println!("ini case=complete-untouched status=ok");

    // File missing keys: they are added; values present are kept or clamped.
    let dir = ini_case_dir(root, "custom")?;
    let ini_path = dir.join("preferences.ini");
    fs::write(
        &ini_path,
        "[playlist]\nrepeat_mode = \"off\"\n\n\
         [chiptune]\nrender_mode = \"authentic\"\nfilter_profile = \"raw\"\n\
         native_region = \"pal\"\nregion = \"native\"\ndefault_track_length_ms = 90000\n\
         loop_style = \"sometimes\"\nloop_iterations = 999\nsilence_timeout_ms = \"1500\"\n\n\
         [chiptune.enhanced_master]\nreverb = 40\n\n\
         [chiptune.authentic_master]\nvolume_db = -6\npan = 0.25\n",
    )?;
    let mut app = app_with_data_dir(dir.clone());
    let text = fs::read_to_string(&ini_path)?;
    check_ini_documented(&text)?;
    for expected in [
        "repeat_mode = \"off\"",
        "loop_style = \"sometimes\"",
        "loop_iterations = 255",
        "silence_timeout_ms = 1500",
        "default_track_length_ms = 90000",
    ] {
        check(
            text.lines().any(|line| line == expected),
            format!("the rewritten ini keeps `{expected}`"),
        )?;
    }
    let open = app.chiptune_open_defaults();
    let looping = app.chiptune_loop_defaults();
    check(
        open.render_mode == RenderMode::Authentic
            && open.board == BoardProfile::Raw
            && open.region == Region::Pal
            && open.region_follows_file
            && open.track_length_ms == 90_000,
        format!("[chiptune] keys set the open defaults: {open:?}"),
    )?;
    check(
        looping.style == ChiptuneLoopStyle::Fixed
            && looping.iterations == 255
            && looping.silence_timeout_ms == 1_500,
        format!("an unknown loop_style reads as fixed; numbers are clamped: {looping:?}"),
    )?;
    let authentic = open.master_defaults.authentic;
    check(
        authentic.controls.volume_db == -6.0
            && authentic.pan == 0.25
            && open.master_defaults.enhanced.controls.reverb == 40.0
            && open.master_defaults.enhanced.controls.chorus
                == ChiptuneMaster::default_for(RenderMode::Enhanced)
                    .controls
                    .chorus,
        "master tables override only the keys they set",
    )?;

    app.open_project_path(nsf_path.to_path_buf());
    let metadata = app
        .chiptune_transport_metadata()
        .ok_or("chiptune metadata missing")?;
    check(
        app.chiptune_render_mode() == Some(RenderMode::Authentic)
            && metadata.board == BoardProfile::Raw,
        format!(
            "files open in the ini mode and filter: {:?} {:?}",
            app.chiptune_render_mode(),
            metadata.board
        ),
    )?;
    check(
        metadata.region == Region::Ntsc,
        format!(
            "region = native plays an NTSC-only file as NTSC even when native_region = pal: {:?}",
            metadata.region
        ),
    )?;
    let mut config = app.chiptune_mixer_config().ok_or("mixer config missing")?;
    check(
        config.master() == authentic,
        "an opened file starts with the ini master",
    )?;
    let mut master = config.master();
    master.pan = -0.5;
    config.set_master(master);
    config.reset_to_defaults();
    app.set_chiptune_mixer_config(config);
    check(
        app.chiptune_mixer_config()
            .is_some_and(|config| config.master() == authentic && config.is_hardware_default()),
        "HW resets the master to the ini values",
    )?;
    app.new_playlist();
    check(
        app.playlist_repeat_mode() == Some(PlaylistRepeatMode::Off),
        format!(
            "new playlists use [playlist] repeat_mode: {:?}",
            app.playlist_repeat_mode()
        ),
    )?;
    println!("ini case=custom keys_added=true master_hw=true region_native=true status=ok");

    for (input, expected) in [(0, 0), (1, 500), (499, 500), (500, 500)] {
        let dir = ini_case_dir(root, &format!("silence-minimum-{input}"))?;
        let ini_path = dir.join("preferences.ini");
        fs::write(
            &ini_path,
            format!("[chiptune]\nsilence_timeout_ms = {input}\n"),
        )?;
        let app = app_with_data_dir(dir);
        check(
            app.chiptune_loop_defaults().silence_timeout_ms == expected,
            format!("silence timeout {input} resolves to {expected}"),
        )?;
        check(
            fs::read_to_string(ini_path)?
                .lines()
                .any(|line| line == format!("silence_timeout_ms = {expected}")),
            "the completed ini writes the normalized silence timeout",
        )?;
    }
    println!("ini case=silence-minimum zero_off=true minimum_ms=500 status=ok");

    // Forced region.
    let dir = ini_case_dir(root, "forced-pal")?;
    fs::write(
        dir.join("preferences.ini"),
        "[chiptune]\nregion = \"pal\"\n",
    )?;
    let mut app = app_with_data_dir(dir);
    app.open_project_path(nsf_path.to_path_buf());
    check(
        app.chiptune_transport_metadata()
            .is_some_and(|metadata| metadata.region == Region::Pal),
        "region = pal forces PAL on an NTSC file",
    )?;
    println!("ini case=forced-pal status=ok");

    // repeat_mode = track: new playlists start on Repeat Track with ⟲ lit; ⟲ off falls back to
    // Repeat Playlist and back on returns to Track.
    let dir = ini_case_dir(root, "repeat-track")?;
    fs::write(
        dir.join("preferences.ini"),
        "[playlist]\nrepeat_mode = \"track\"\n",
    )?;
    let mut app = app_with_data_dir(dir);
    // ⟲ needs loaded content (an empty transport cannot loop); playlist loads re-sync it.
    app.open_project_path(nsf_path.to_path_buf());
    app.new_playlist();
    check(
        app.playlist_repeat_mode() == Some(PlaylistRepeatMode::Track) && app.loop_enabled_value(),
        format!(
            "a Track default lights ⟲ on a new playlist: {:?} loop={}",
            app.playlist_repeat_mode(),
            app.loop_enabled_value()
        ),
    )?;
    app.set_loop_enabled(false);
    check(
        app.playlist_repeat_mode() == Some(PlaylistRepeatMode::Playlist)
            && !app.loop_enabled_value(),
        format!(
            "⟲ off with a Track default goes to Repeat Playlist: {:?}",
            app.playlist_repeat_mode()
        ),
    )?;
    app.set_loop_enabled(true);
    check(
        app.playlist_repeat_mode() == Some(PlaylistRepeatMode::Track) && app.loop_enabled_value(),
        "⟲ back on returns to Repeat Track",
    )?;
    println!("ini case=repeat-track loop_button_synced=true status=ok");

    // Unparsable file: kept as written, defaults used.
    let dir = ini_case_dir(root, "invalid")?;
    let ini_path = dir.join("preferences.ini");
    let broken = "[chiptune\nrender_mode = \"authentic\"\n";
    fs::write(&ini_path, broken)?;
    let mut app = app_with_data_dir(dir);
    app.toggle_metadata_popup();
    check(
        fs::read_to_string(&ini_path)? == broken,
        "an unparsable ini is never overwritten",
    )?;
    check(
        app.chiptune_open_defaults() == ChiptuneOpenDefaults::default(),
        "an unparsable ini gives the code defaults",
    )?;
    println!("ini case=invalid file_kept=true status=ok");
    Ok(())
}

/// Stop keeps mixer edits, each subsong keeps its own edits, and FAM/NES loop controls: the
/// default of five passes, a fixed pass count shared by all subsongs, infinite, and the
/// defaults applied to files opened later.
fn retention_and_loop_app_checks(
    root: &Path,
    nsf_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut app = probe_app(root)?;
    app.open_project_path(nsf_path.to_path_buf());
    check(app.chiptune_loaded(), "the app loads the NSF")?;
    check(
        app.chiptune_loop_passes() == Some(Some(5)),
        format!(
            "chiptunes default to five passes: {:?}",
            app.chiptune_loop_passes()
        ),
    )?;
    check(
        app.chiptune_silence_timeout_ms() == Some(2000),
        format!(
            "chiptunes cut trailing silence after 2000 ms by default: {:?}",
            app.chiptune_silence_timeout_ms()
        ),
    )?;

    let mut edited = app.chiptune_mixer_config().ok_or("mixer config missing")?;
    let mut master = edited.master();
    master.pan = 0.37;
    edited.set_master(master);
    app.set_chiptune_mixer_config(edited);
    app.play();
    app.stop();
    let after_stop = app.chiptune_mixer_config().ok_or("mixer config missing")?;
    check(
        after_stop.master().pan == 0.37,
        format!(
            "stop keeps the edited master: pan={}",
            after_stop.master().pan
        ),
    )?;

    app.select_chiptune_subsong(1);
    let unedited = app.chiptune_mixer_config().ok_or("mixer config missing")?;
    check(
        unedited.master() == ChiptuneMaster::default_for(unedited.mode()),
        format!(
            "an unedited subsong loads defaults: {:?}",
            unedited.master()
        ),
    )?;
    app.select_chiptune_subsong(0);
    check(
        app.chiptune_mixer_config()
            .is_some_and(|config| config.master().pan == 0.37),
        "returning to an edited subsong restores its edits",
    )?;

    app.set_chiptune_loop_passes(3);
    app.select_chiptune_subsong(2);
    check(
        app.chiptune_loop_passes() == Some(Some(3)),
        format!(
            "a fixed pass count applies to every subsong: {:?}",
            app.chiptune_loop_passes()
        ),
    )?;
    app.set_chiptune_loop_infinite();
    check(
        app.chiptune_loop_passes() == Some(None) && app.loop_enabled_value(),
        "infinite loops the subsong and lights the transport loop button",
    )?;
    app.set_loop_enabled(false);
    check(
        app.chiptune_loop_passes() == Some(Some(3)),
        format!(
            "turning the transport loop off returns to the fixed count: {:?}",
            app.chiptune_loop_passes()
        ),
    )?;
    app.set_chiptune_loop_passes(4);
    check(
        app.chiptune_loop_passes() == Some(Some(4)) && !app.loop_enabled_value(),
        "a fixed count from the panel turns the transport loop off",
    )?;

    app.set_chiptune_loop_defaults(ChiptuneLoopDefaults {
        style: ChiptuneLoopStyle::Infinite,
        iterations: 5,
        ..ChiptuneLoopDefaults::default()
    });
    app.open_project_path(nsf_path.to_path_buf());
    check(
        app.chiptune_loop_passes() == Some(None)
            && app.loop_enabled_value()
            && app.chiptune_mixer_config().is_some_and(|config| {
                config.master() == ChiptuneMaster::default_for(config.mode())
            }),
        "a newly opened file uses the loop defaults (⟲ on for infinite) and default mixer settings",
    )?;
    app.set_loop_enabled(false);
    check(
        app.chiptune_loop_passes() == Some(Some(5)) && !app.loop_enabled_value(),
        format!(
            "turning ⟲ off on an infinite default plays the default pass count: {:?}",
            app.chiptune_loop_passes()
        ),
    )?;

    app.set_chiptune_loop_defaults(ChiptuneLoopDefaults {
        style: ChiptuneLoopStyle::None,
        iterations: 5,
        silence_timeout_ms: 750,
    });
    app.open_project_path(nsf_path.to_path_buf());
    check(
        app.chiptune_loop_passes() == Some(Some(1)) && !app.loop_enabled_value(),
        format!(
            "loop style none plays each subsong once with ⟲ off: {:?}",
            app.chiptune_loop_passes()
        ),
    )?;
    check(
        app.chiptune_silence_timeout_ms() == Some(750),
        format!(
            "a newly opened file uses the default silence timeout: {:?}",
            app.chiptune_silence_timeout_ms()
        ),
    )?;
    app.set_chiptune_silence_timeout_ms(1);
    check(
        app.chiptune_silence_timeout_ms() == Some(500),
        "the panel's enabled silence timeout is at least 500 ms",
    )?;
    app.set_chiptune_silence_timeout_ms(0);
    check(
        app.chiptune_silence_timeout_ms() == Some(0),
        "the panel's silence timeout applies to the loaded file",
    )?;
    app.open_project_path(nsf_path.to_path_buf());
    check(
        app.chiptune_silence_timeout_ms() == Some(750),
        "reopening a file returns to the default silence timeout",
    )?;
    check(
        ChiptuneLoopStyle::from_ini_str(" Infinite ") == Some(ChiptuneLoopStyle::Infinite)
            && ChiptuneLoopStyle::from_ini_str("none") == Some(ChiptuneLoopStyle::None)
            && ChiptuneLoopStyle::from_ini_str("sometimes").is_none()
            && ChiptuneLoopStyle::Fixed.as_ini_str() == "fixed",
        "loop styles round-trip through their ini spellings",
    )?;
    println!(
        "retention stop=kept per_subsong=kept loop_default=5 fixed=ok infinite=ok none=ok silence_timeout=ok status=ok"
    );
    Ok(())
}

fn nsf_panel_app_checks(root: &Path, nsf_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut app = probe_app(root)?;
    app.open_project_path(nsf_path.to_path_buf());
    check(app.chiptune_loaded(), "the app loads the NSF")?;
    check(
        !app.release_editor_panels_collapsed() && app.chiptune_mixer_open(),
        "the FAM/NES panel row and the strip mixer start open",
    )?;
    app.toggle_release_editor_panels_collapsed();
    check(
        app.release_editor_panels_collapsed(),
        "the FAM/NES collapse button collapses the panel row",
    )?;
    app.stop();
    app.open_project_path(nsf_path.to_path_buf());
    check(
        app.release_editor_panels_collapsed(),
        "a collapsed FAM/NES panel stays collapsed for the rest of the session",
    )?;
    app.toggle_release_editor_panels_collapsed();
    let songs = app
        .chiptune_transport_metadata()
        .ok_or("app chiptune metadata missing")?
        .songs;
    check(songs > 2, "the probe file has at least three subsongs")?;

    let first = app.metadata_edit_state().clone();
    check(
        first.project_name == "Song 1" && !first.album.trim().is_empty(),
        format!(
            "subsong 1 falls back to its track number and keeps the album: {:?} / {:?}",
            first.project_name, first.album
        ),
    )?;
    check(
        app.project_title() == format!("{} – Song 1", first.album.trim()),
        format!("title is album – project_name: {:?}", app.project_title()),
    )?;

    app.select_chiptune_subsong(1);
    let mut second = app.metadata_edit_state().clone();
    check(
        second.project_name == "Song 2" && second.track_number == "2",
        format!(
            "subsong change swaps in subsong 2's record: {:?} #{}",
            second.project_name, second.track_number
        ),
    )?;
    second.project_name = "Probe edit".to_owned();
    app.apply_metadata_edit(second);
    check(
        app.project_title() == format!("{} – Probe edit", first.album.trim()),
        format!("an edit refreshes the title: {:?}", app.project_title()),
    )?;

    app.select_chiptune_subsong(2);
    check(
        app.metadata_edit_state().project_name == "Song 3",
        "subsong 3 shows its own record",
    )?;
    app.select_chiptune_subsong(1);
    check(
        app.metadata_edit_state().project_name == "Probe edit"
            && app
                .chiptune_subsong_metadata(1)
                .is_some_and(|record| record.project_name == "Probe edit")
            && app
                .chiptune_subsong_metadata(2)
                .is_some_and(|record| record.project_name == "Song 3"),
        format!(
            "unsaved edits survive next and previous: {:?}",
            app.metadata_edit_state().project_name
        ),
    )?;
    check(
        app.project_title() == format!("{} – Probe edit", first.album.trim()),
        "returning to an edited subsong restores its title",
    )?;
    println!(
        "nsf_panel_app album={:?} edit_retained=true title={:?} status=ok",
        first.album,
        app.project_title()
    );
    Ok(())
}

fn check(condition: bool, what: impl Into<String>) -> Result<(), Box<dyn std::error::Error>> {
    if condition {
        Ok(())
    } else {
        Err(format!("check failed: {}", what.into()).into())
    }
}
