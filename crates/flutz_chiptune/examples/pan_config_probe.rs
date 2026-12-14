//! Checks the chiptune mixer pan configuration through the public API: Enhanced strips default to
//! the spread layout, Authentic strips are always centred, mode switches keep each set, and real
//! Enhanced stems mixed through `flutz_mixer` land at the expected stereo positions.

use flutz_chiptune::{ChiptuneMaster, ChiptuneMixerConfig, MixerConfigError, RenderMode};
use flutz_core::StripId;
use flutz_mixer::{
    AudioBlockView, MasterControls, MixerEngine, MixerSettings, MixerStripControls,
    MixerStripIdentity, MixerStripInputView, StereoFrame,
};
use nes_hardware::{
    AudioEventPayload, ChannelId, ChannelSnapshot, ChipId, ClockProfile, MasterTick, ShapeEvent,
    TimedAudioEvent,
};
use nes_render_enhanced::{constant_power_position, EnhancedRenderer, PanLayout};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const RATE: u32 = 48_000;
const BLOCK: u64 = 2_400;

fn check(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn apu(index: u8) -> ChannelId {
    ChannelId::new(ChipId::Apu, index)
}

/// Expected Enhanced default: the spread position converted to the mixer's constant-power law.
fn spread(channel: ChannelId) -> f64 {
    constant_power_position(PanLayout::SPREAD.pan(channel).unwrap_or(f64::NAN))
}

fn main() -> Result<()> {
    load_rules()?;
    mode_switch_rules()?;
    edit_and_reset_rules()?;
    mixed_stereo()?;
    println!("ok");
    Ok(())
}

fn load_rules() -> Result<()> {
    let config = ChiptuneMixerConfig::load(&[], RenderMode::Enhanced);
    let strips = config.strips();
    check(strips.len() == 5, "APU-only content must have 5 strips")?;
    for (index, strip) in strips.iter().enumerate() {
        check(strip.channel == apu(index as u8), "APU strips out of order")?;
        check(
            strip.controls.pan == spread(strip.channel),
            "Enhanced APU strip not at its spread position",
        )?;
    }

    // Duplicates and an explicit APU are ignored; chips come out in ChipId order.
    let config = ChiptuneMixerConfig::load(
        &[ChipId::N163, ChipId::Vrc6, ChipId::Vrc6, ChipId::Apu],
        RenderMode::Enhanced,
    );
    let strips = config.strips();
    check(
        strips.len() == 5 + 3 + 8,
        "APU+VRC6+N163 must have 16 strips",
    )?;
    let chips: Vec<ChipId> = strips.iter().map(|s| s.channel.chip).collect();
    check(
        chips.windows(2).all(|w| w[0] <= w[1]),
        "strips not in chip order",
    )?;
    for strip in &strips {
        check(
            strip.controls.pan == spread(strip.channel),
            "expansion strip not at its spread position",
        )?;
        let reset = MixerStripControls {
            pan: strip.controls.pan,
            ..MixerStripControls::default()
        };
        check(
            strip.controls == reset,
            "Enhanced defaults change more than pan",
        )?;
    }
    check(
        config.controls(ChannelId::new(ChipId::Fds, 0)).is_none(),
        "undeclared chip must have no strip",
    )?;

    let authentic = ChiptuneMixerConfig::load(&ChipId::ALL, RenderMode::Authentic);
    check(
        authentic.strips().len() == 29,
        "all chips must give 29 strips",
    )?;
    check(
        authentic
            .strips()
            .iter()
            .all(|s| s.controls == MixerStripControls::default()),
        "Authentic strips must be centred defaults",
    )?;

    let mut bad = PanLayout::SPREAD;
    bad.vrc7[2] = 1.5;
    check(
        ChiptuneMixerConfig::with_layout(&[], RenderMode::Enhanced, bad)
            == Err(MixerConfigError::InvalidPanLayout),
        "invalid layout must be rejected",
    )?;
    println!("load rules: ok");
    Ok(())
}

fn mode_switch_rules() -> Result<()> {
    let mut config = ChiptuneMixerConfig::load(&[ChipId::S5b], RenderMode::Authentic);
    check(
        config.strips().iter().all(|s| s.controls.pan == 0.0),
        "Authentic load must centre every strip",
    )?;
    config.set_mode(RenderMode::Enhanced);
    check(
        config
            .strips()
            .iter()
            .all(|s| s.controls.pan == spread(s.channel)),
        "selecting Enhanced must apply the spread layout",
    )?;
    config.set_mode(RenderMode::Authentic);
    check(
        config.strips().iter().all(|s| s.controls.pan == 0.0),
        "returning to Authentic must centre every strip",
    )?;
    println!("mode switch rules: ok");
    Ok(())
}

fn edit_and_reset_rules() -> Result<()> {
    let mut config = ChiptuneMixerConfig::load(&[], RenderMode::Enhanced);
    let edited = MixerStripControls {
        pan: 0.3,
        volume: 0.8,
        ..MixerStripControls::default()
    };
    config.set_controls(apu(0), edited)?;
    config.set_mode(RenderMode::Authentic);
    check(
        config.controls(apu(0)).map(|c| c.pan) == Some(0.0),
        "Authentic must stay centred after an Enhanced pan edit",
    )?;

    config.set_controls(
        apu(1),
        MixerStripControls {
            pan: -1.0,
            volume: 0.5,
            ..MixerStripControls::default()
        },
    )?;
    let authentic = config.controls(apu(1)).ok_or("missing strip")?;
    check(
        authentic.pan == 0.0 && authentic.volume == 0.5,
        "Authentic edits keep volume but force centre",
    )?;

    config.set_mode(RenderMode::Enhanced);
    check(
        config.controls(apu(0)) == Some(edited),
        "Enhanced edit must survive an Authentic round trip",
    )?;
    // HW resets every strip and the master of the active mode only.
    let mut both = ChiptuneMixerConfig::load(&[ChipId::Vrc6], RenderMode::Authentic);
    let loud = MixerStripControls {
        volume: 1.7,
        mute: true,
        reverb: 0.4,
        ..MixerStripControls::default()
    };
    let edited_master = ChiptuneMaster {
        controls: MasterControls {
            volume_db: -6.0,
            reverb: 0.3,
            eq_low_db: 4.0,
            ..MasterControls::default()
        },
        pan: 0.25,
    };
    let enhanced_default = ChiptuneMaster::default_for(RenderMode::Enhanced);
    check(
        both.master() == ChiptuneMaster::default()
            && ChiptuneMaster::default_for(RenderMode::Authentic) == ChiptuneMaster::default(),
        "Authentic master must load flat",
    )?;
    check(
        both.master_for(RenderMode::Enhanced) == enhanced_default
            && enhanced_default.controls
                == MasterControls {
                    reverb: 5.0,
                    chorus: 10.0,
                    eq_low_db: 3.5,
                    eq_mid_db: 4.5,
                    eq_high_db: 5.5,
                    ..MasterControls::default()
                }
            && enhanced_default.pan == 0.0,
        "Enhanced master must load at 5% reverb, 10% chorus, +3.5 dB low, +4.5 dB mid, +5.5 dB high",
    )?;
    both.set_controls(apu(3), loud)?;
    both.set_master(edited_master);
    both.set_mode(RenderMode::Enhanced);
    for strip in both.strips() {
        both.set_controls(strip.channel, MixerStripControls { pan: -0.2, ..loud })?;
    }
    both.set_master(edited_master);
    both.set_mode(RenderMode::Authentic);
    both.set_mode(RenderMode::Enhanced);
    check(
        both.master() == edited_master,
        "Enhanced master edits must survive an Authentic round trip",
    )?;
    both.reset_to_defaults();
    check(
        both.strips().iter().all(|s| {
            s.controls
                == MixerStripControls {
                    pan: spread(s.channel),
                    ..MixerStripControls::default()
                }
        }),
        "HW must restore every Enhanced strip to its spread default",
    )?;
    check(
        both.master() == enhanced_default && both.is_hardware_default(),
        "HW must restore the Enhanced master to its Enhanced defaults",
    )?;
    check(
        both.controls_for(RenderMode::Authentic, apu(3)) == Some(loud)
            && both.master_for(RenderMode::Authentic) == edited_master,
        "Enhanced HW must not touch Authentic settings",
    )?;
    both.set_mode(RenderMode::Authentic);
    both.reset_to_defaults();
    check(
        both.strips()
            .iter()
            .all(|s| s.controls == MixerStripControls::default())
            && both.master() == ChiptuneMaster::default(),
        "HW must restore every Authentic strip and the master to defaults",
    )?;
    check(
        both.controls_for(RenderMode::Enhanced, apu(0))
            .map(|c| c.pan)
            == Some(spread(apu(0))),
        "Authentic HW must not touch Enhanced settings",
    )?;

    // Settings saved in a file win over the default for that mode only.
    let saved = MixerStripControls {
        pan: 0.9,
        ..MixerStripControls::default()
    };
    config.set_controls_for(RenderMode::Enhanced, apu(2), saved)?;
    config.set_controls_for(RenderMode::Authentic, apu(2), saved)?;
    check(
        config.controls_for(RenderMode::Enhanced, apu(2)) == Some(saved),
        "saved Enhanced pan must win",
    )?;
    check(
        config
            .controls_for(RenderMode::Authentic, apu(2))
            .map(|c| c.pan)
            == Some(0.0),
        "saved Authentic pan must be centred",
    )?;
    let vrc7 = ChannelId::new(ChipId::Vrc7, 0);
    check(
        config.set_controls(vrc7, saved) == Err(MixerConfigError::UnknownChannel(vrc7)),
        "edits to undeclared channels must fail",
    )?;
    println!("edit and reset rules: ok");
    Ok(())
}

/// One pulse channel sounding alone, rendered by the Enhanced renderer.
fn pulse_stems(index: u8) -> Result<Vec<Vec<f32>>> {
    let clock = ClockProfile::ntsc();
    let event = TimedAudioEvent::new(
        clock.cpu_cycle_start(0),
        apu(index),
        AudioEventPayload::Snapshot(ChannelSnapshot {
            dac_level: 15,
            period: 253,
            volume: 15,
            gate: true,
            shape: Some(ShapeEvent::Duty(2)),
        }),
    );
    let mut renderer = EnhancedRenderer::new(clock, RATE)?;
    let end = MasterTick(
        (u128::from(2 * BLOCK) * u128::from(clock.master_hz.num()))
            .div_ceil(u128::from(RATE) * u128::from(clock.master_hz.den())) as u64,
    );
    let stems = renderer.render_window(&[event], end)?;
    Ok(stems.into_iter().map(|stem| stem.samples).collect())
}

type Mixed = (f64, f64, Vec<StereoFrame>);

fn chip_identity(strip_id: usize, channel: ChannelId) -> MixerStripIdentity {
    MixerStripIdentity::ChipChannel {
        strip_id: StripId(strip_id as u64),
        chip_id: channel.chip.as_u8(),
        channel_index: channel.index,
    }
}

/// Mixes two blocks of `stems` with the active strips; returns the second block's left and right
/// RMS and frames, so pan ramps from the first block are excluded.
fn mix(config: &ChiptuneMixerConfig, stems: &[Vec<f32>]) -> Result<Mixed> {
    let mut engine = MixerEngine::new(MixerSettings::default());
    let strips = config.strips();
    let mut frames = Vec::new();
    for block in 0..2 {
        let range = (block * BLOCK) as usize..((block + 1) * BLOCK) as usize;
        let views: Vec<MixerStripInputView<'_>> = strips
            .iter()
            .zip(stems)
            .enumerate()
            .map(|(i, (strip, stem))| MixerStripInputView {
                identity: chip_identity(i, strip.channel),
                controls: strip.controls,
                automatic_processing: false,
                block: AudioBlockView::Split {
                    left: &stem[range.clone()],
                    right: &stem[range.clone()],
                    gain: 1.0,
                },
            })
            .collect();
        frames = engine.mix_views(&views)?.output.frames;
    }
    let rms = |side: fn(&StereoFrame) -> f32| {
        (frames
            .iter()
            .map(|f| f64::from(side(f)).powi(2))
            .sum::<f64>()
            / frames.len() as f64)
            .sqrt()
    };
    Ok((rms(|f| f.left), rms(|f| f.right), frames))
}

fn mixed_stereo() -> Result<()> {
    let mut config = ChiptuneMixerConfig::load(&[], RenderMode::Enhanced);
    for index in 0..2u8 {
        let stems = pulse_stems(index)?;
        check(
            stems
                .iter()
                .enumerate()
                .all(|(i, s)| (i == usize::from(index)) == s.iter().any(|v| *v != 0.0)),
            "only the selected pulse stem may sound",
        )?;

        config.set_mode(RenderMode::Enhanced);
        let (left, right, _) = mix(&config, &stems)?;
        // NSFPlay's linear balance law: left 1 - p, right 1 + p.
        let p = PanLayout::SPREAD.apu[usize::from(index)];
        let expected = (1.0 - p) / (1.0 + p);
        check(
            (left / right / expected - 1.0).abs() < 1e-3,
            "Enhanced L/R ratio does not match NSFPlay's spread pan",
        )?;
        check(
            if index == 0 {
                left > right
            } else {
                right > left
            },
            "pulse 1 must lean left and pulse 2 right",
        )?;
        println!(
            "Enhanced pulse {}: L {left:.5} R {right:.5} ({:+.2} dB; NSFPlay {:+.2} dB)",
            index + 1,
            20.0 * (left / right).log10(),
            20.0 * expected.log10()
        );

        config.set_mode(RenderMode::Authentic);
        let (_, _, frames) = mix(&config, &stems)?;
        check(
            frames.iter().any(|f| f.left != 0.0),
            "Authentic mix must not be silent",
        )?;
        check(
            frames.iter().all(|f| f.left == f.right),
            "Authentic mix must be mono (identical left and right)",
        )?;
    }
    println!("mixed stereo: ok");
    Ok(())
}
