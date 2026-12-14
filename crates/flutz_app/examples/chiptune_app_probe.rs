//! Phase 13.8 probe: player support for an expansion chip, through the app's public API.
//!
//! `chiptune_app_probe -- --chip vrc6 [file.nsf]` opens a VRC6 NSF (default Madara) and checks
//! that no VRC6 sidestep warning is raised, that the mixer and Chips tab list the three VRC6
//! channels under their player labels, that their pitch follows CPU/(16×(P+1)) for the pulses
//! and CPU/(14×(P+1)) for the saw (P is the shift-applied period), that the strips meter audio,
//! and that the mixer `HW` button resets edited VRC6 strips.

use std::{env, fs, path::Path, path::PathBuf};

use flutz_app::{
    app::{AppStartupConfig, DatStartupSummary, FlutzDesktopApp, SoundFontCatalogEntry},
    app_format_registry,
    playback::{chiptune_channel_label, ChiptuneChannelDisplay, PlaybackController},
};
use flutz_chiptune::{ChannelId, ChipId};
use flutz_media_controls::NoopMediaControlsBackend;
use flutz_mixer::MixerStripControls;

const BLOCK_FRAMES: usize = 1_024;
const NTSC_CPU_HZ: f64 = 236_250_000.0 / 11.0 / 12.0;
const VRC6_LABELS: [&str; 3] = ["VRC6 Pulse 1", "VRC6 Pulse 2", "VRC6 Saw"];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut args = env::args().skip(1);
    let mut chip = None;
    let mut path = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--chip" => chip = args.next(),
            _ => path = Some(PathBuf::from(arg)),
        }
    }
    match chip.as_deref() {
        Some("vrc6") => {}
        other => return Err(format!("usage: --chip vrc6 [file.nsf] (got {other:?})").into()),
    }
    let nsf_path =
        path.unwrap_or_else(|| root.join("_local/runtime-tests/phase-13-7/fixtures/Madara.nsf"));
    let vrc6: Vec<ChannelId> = (0..3).map(|i| ChannelId::new(ChipId::Vrc6, i)).collect();

    for (channel, expected) in vrc6.iter().zip(VRC6_LABELS) {
        check(
            chiptune_channel_label(*channel) == expected,
            format!("{channel} is labelled {expected:?}"),
        )?;
    }

    let descriptor = app_format_registry()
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
    playback.load_chiptune(
        nsf_path.clone(),
        descriptor.id,
        descriptor.friendly_name,
        fs::read(&nsf_path)?,
    )?;
    let sidestepped = playback.chiptune_sidestepped_chips();
    check(
        sidestepped.is_empty(),
        format!("no chip is sidestepped: {sidestepped:?}"),
    )?;
    let config = playback
        .chiptune_mixer_config()
        .ok_or("chiptune mixer config missing")?;
    let strip_channels: Vec<ChannelId> = config.strips().iter().map(|s| s.channel).collect();
    check(
        vrc6.iter().all(|channel| strip_channels.contains(channel)),
        format!("the mixer has the three VRC6 strips: {strip_channels:?}"),
    )?;

    let mut pitched = [false; 3];
    let mut checked_pitches = 0usize;
    let mut metered = [false; 3];
    for _ in 0..(44_100 / BLOCK_FRAMES) * 6 {
        playback.chiptune_render_probe(BLOCK_FRAMES)?;
        let display = playback.chiptune_channel_display();
        for (index, channel) in vrc6.iter().enumerate() {
            let entry = display
                .iter()
                .find(|entry| entry.state.channel == *channel)
                .ok_or_else(|| format!("the Chips tab lists {channel}"))?;
            check(
                entry.label() == VRC6_LABELS[index],
                format!("Chips tab label for {channel}: {:?}", entry.label()),
            )?;
            if let Some(hz) = entry.frequency_hz {
                check_pitch(entry, hz)?;
                pitched[index] |= entry.state.snapshot.gate;
                checked_pitches += 1;
            }
        }
        for (channel, meter) in playback.chiptune_channel_meters() {
            if let Some(index) = vrc6.iter().position(|c| *c == channel) {
                metered[index] |= meter.peak > 0.0;
            }
        }
    }
    check(
        pitched.iter().all(|&p| p),
        format!("every VRC6 channel sounds with a pitch: {pitched:?}"),
    )?;
    check(
        metered.iter().all(|&m| m),
        format!("every VRC6 strip meters audio: {metered:?}"),
    )?;
    let shapes: Vec<String> = playback
        .chiptune_channel_display()
        .iter()
        .filter(|entry| entry.state.channel.chip == ChipId::Vrc6)
        .map(ChiptuneChannelDisplay::shape_label)
        .collect();
    println!(
        "vrc6 labels={VRC6_LABELS:?} pitch_checks={checked_pitches} shapes={shapes:?} status=ok"
    );

    let mut config = playback
        .chiptune_mixer_config()
        .ok_or("chiptune mixer config missing")?;
    for channel in &vrc6 {
        let controls = config.controls(*channel).ok_or("VRC6 strip missing")?;
        config.set_controls(
            *channel,
            MixerStripControls {
                volume: 0.25,
                mute: true,
                ..controls
            },
        )?;
    }
    playback.set_chiptune_mixer_config(config.clone())?;
    check(
        !playback
            .chiptune_mixer_config()
            .is_some_and(|config| config.is_hardware_default()),
        "edited VRC6 strips leave hardware defaults",
    )?;
    config.reset_to_defaults();
    playback.set_chiptune_mixer_config(config)?;
    check(
        playback
            .chiptune_mixer_config()
            .is_some_and(|config| config.is_hardware_default()),
        "HW reset restores the VRC6 strips",
    )?;
    println!("vrc6 hw_reset=ok status=ok");

    let mut app = probe_app(&root)?;
    app.open_project_path(nsf_path.clone());
    check(app.chiptune_loaded(), "the app opens the VRC6 NSF")?;
    check(
        app.chiptune_sidestepped_chips().is_empty(),
        "the app shows no VRC6 sidestep warning",
    )?;
    let labels: Vec<String> = app
        .chiptune_mixer_config()
        .ok_or("app mixer config missing")?
        .strips()
        .iter()
        .map(|strip| chiptune_channel_label(strip.channel))
        .collect();
    check(
        VRC6_LABELS
            .iter()
            .all(|label| labels.iter().any(|l| l == label)),
        format!("the app mixer shows the VRC6 strips: {labels:?}"),
    )?;
    println!(
        "app file={:?} strips={labels:?} sidestep=none status=ok",
        nsf_path.file_name().unwrap_or_default()
    );
    Ok(())
}

fn check_pitch(entry: &ChiptuneChannelDisplay, hz: f64) -> Result<(), Box<dyn std::error::Error>> {
    let steps = if entry.state.channel.index == 2 {
        14.0
    } else {
        16.0
    };
    let period = f64::from(entry.state.snapshot.period);
    let expected = NTSC_CPU_HZ / (steps * (period + 1.0));
    check(
        (hz - expected).abs() <= expected * 1e-9,
        format!(
            "{} pitch {hz} Hz is CPU/({steps}×({period}+1)) = {expected} Hz",
            entry.label()
        ),
    )
}

fn probe_app(root: &Path) -> Result<FlutzDesktopApp, Box<dyn std::error::Error>> {
    let data_dir = root.join("_local/runtime-tests/chiptune_app_probe/data");
    fs::create_dir_all(&data_dir)?;
    Ok(FlutzDesktopApp::new_with_context(
        &egui::Context::default(),
        AppStartupConfig {
            data_dir,
            dat_summary: DatStartupSummary::Unavailable("probe runs without DAT files".into()),
            audio_backend: Default::default(),
            debug_memory: false,
            debug_latency: false,
            debug_analyzer: false,
            debug_render_errors: false,
            launch_open_path: None,
        },
        Box::new(NoopMediaControlsBackend::default()),
    ))
}

fn check(condition: bool, what: impl Into<String>) -> Result<(), Box<dyn std::error::Error>> {
    if condition {
        Ok(())
    } else {
        Err(format!("check failed: {}", what.into()).into())
    }
}
