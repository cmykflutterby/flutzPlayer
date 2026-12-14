use super::*;

const APU_CHIP_ID: u8 = 0;
const APU_CHANNELS: u8 = 5;

fn chip_strips() -> Vec<MixerStripInput> {
    (0..APU_CHANNELS)
        .map(|channel_index| {
            let amplitude = 0.2 + 0.15 * f32::from(channel_index);
            let frames = (0..1024)
                .map(|i| {
                    let phase = i as f32 / (32.0 + 8.0 * f32::from(channel_index));
                    let sample = (phase * std::f32::consts::TAU).sin() * amplitude;
                    StereoFrame {
                        left: sample,
                        right: sample,
                    }
                })
                .collect();
            MixerStripInput {
                identity: MixerStripIdentity::ChipChannel {
                    strip_id: StripId(u64::from(channel_index) + 1),
                    chip_id: APU_CHIP_ID,
                    channel_index,
                },
                controls: MixerStripControls::default(),
                automatic_processing: true,
                block: AudioBlock { frames },
            }
        })
        .collect()
}

fn with_midi_identities(strips: &[MixerStripInput]) -> Vec<MixerStripInput> {
    strips
        .iter()
        .enumerate()
        .map(|(index, strip)| MixerStripInput {
            identity: fixtures::probe_identity(strip.identity.strip_id().0, index as u8, 0),
            ..strip.clone()
        })
        .collect()
}

fn smart_mix_settings() -> MixerSettings {
    MixerSettings {
        smart_mix: SmartMixSettings {
            enabled: true,
            target_headroom: 0.25,
            attack: 1.0,
            release: 1.0,
            lookahead: 0.0,
        },
        ..MixerSettings::default()
    }
}

fn same_bits(a: &[StereoFrame], b: &[StereoFrame]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            a.left.to_bits() == b.left.to_bits() && a.right.to_bits() == b.right.to_bits()
        })
}

pub(super) fn run_chip_identity_probe() {
    let chip = chip_strips();
    let midi = with_midi_identities(&chip);
    let mut chip_engine = MixerEngine::new(smart_mix_settings());
    let mut midi_engine = MixerEngine::new(smart_mix_settings());
    let mut reduced = 0;
    for block in 0..3 {
        let chip_report = chip_engine.mix(&chip).expect("chip strips mix");
        let midi_report = midi_engine.mix(&midi).expect("MIDI strips mix");
        assert_eq!(chip_report.strips.len(), usize::from(APU_CHANNELS));
        for (index, (strip, input)) in chip_report.strips.iter().zip(&chip).enumerate() {
            // The report carries the input identity unchanged: chip and channel numbers only,
            // with no SoundFont, program or percussion data to read.
            assert_eq!(strip.identity, input.identity);
            assert!(!strip.identity.is_midi());
            match &strip.identity {
                MixerStripIdentity::ChipChannel {
                    strip_id,
                    chip_id,
                    channel_index,
                } => {
                    assert_eq!(*strip_id, StripId(index as u64 + 1));
                    assert_eq!(*chip_id, APU_CHIP_ID);
                    assert_eq!(usize::from(*channel_index), index);
                }
                MixerStripIdentity::Midi { .. } => panic!("chip strip reported as MIDI"),
            }
        }
        // Smart mix is per strip and identity-blind: the same audio under MIDI identities gets
        // bit-identical gains and output, so no identity-based grouping exists.
        for (chip_strip, midi_strip) in chip_report.strips.iter().zip(&midi_report.strips) {
            assert_eq!(
                chip_strip.identity.strip_id(),
                midi_strip.identity.strip_id()
            );
            for (a, b) in [
                (chip_strip.smart_mix_gain, midi_strip.smart_mix_gain),
                (chip_strip.applied_gain, midi_strip.applied_gain),
                (chip_strip.lookahead_gain, midi_strip.lookahead_gain),
                (chip_strip.normalization_gain, midi_strip.normalization_gain),
            ] {
                assert_eq!(a.to_bits(), b.to_bits(), "block {block}: gains differ");
            }
            if chip_strip.smart_mix_gain < 1.0 {
                reduced += 1;
            }
        }
        assert!(
            same_bits(&chip_report.output.frames, &midi_report.output.frames),
            "block {block}: output differs"
        );
    }
    assert!(reduced > 0, "smart mix never engaged");

    // Chip and MIDI strips share one mix without interfering.
    let mut mixed = chip.clone();
    mixed.push(fixtures::block_strip(
        100,
        "retro_gm",
        0,
        0,
        chip[0].block.frames.clone(),
        MixerStripControls::default(),
    ));
    let report = MixerEngine::new(smart_mix_settings())
        .mix(&mixed)
        .expect("mixed sources mix");
    let midi_count = report
        .strips
        .iter()
        .filter(|s| s.identity.is_midi())
        .count();
    assert_eq!(midi_count, 1);
    assert_eq!(report.strips.len(), usize::from(APU_CHANNELS) + 1);

    println!(
        "chip_identity strips={} chip_id={} smart_mix_reduced_strip_blocks={} midi_equivalent_bits=identical mixed_sources=ok",
        APU_CHANNELS, APU_CHIP_ID, reduced
    );
    println!("chip-identity: ok");
}
