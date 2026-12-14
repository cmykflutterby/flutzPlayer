//! Calibrates and checks the Authentic VRC6 mix contribution through the public renderer API.

#[cfg(feature = "vrc6")]
mod probe {
    use nes_expansion_vrc6::Vrc6Audio;
    use nes_hardware::{
        AudioEventPayload, ChannelId, ChannelSnapshot, ChipId, ClockProfile, MasterTick,
        TimedAudioEvent,
    };
    use nes_render_authentic::{
        vrc6_mixe_gain, AuthenticRenderer, BoardProfile, VRC6_REFERENCE_RMS_CHIP,
    };

    const NTSC_CPU_HZ_NUMERATOR: u64 = 19_687_500;
    const NTSC_CPU_HZ_DENOMINATOR: u64 = 11;

    fn measured_rms() -> f64 {
        let mut vrc6 = Vrc6Audio::default();
        vrc6.write_register(0x9000, 0x7f);
        vrc6.write_register(0x9001, 0xfd);
        vrc6.write_register(0x9002, 0x80);

        let warmup = NTSC_CPU_HZ_NUMERATOR / (NTSC_CPU_HZ_DENOMINATOR * 2);
        let count = NTSC_CPU_HZ_NUMERATOR / NTSC_CPU_HZ_DENOMINATOR;
        let mut sum = 0.0;
        let mut sum_squares = 0.0;
        for cycle in 0..warmup + count {
            let output = vrc6.clock_cpu_cycle();
            if cycle >= warmup {
                let sample = f64::from(output[0]);
                sum += sample;
                sum_squares += sample * sample;
            }
        }
        let mean = sum / count as f64;
        (sum_squares / count as f64 - mean * mean).sqrt()
    }

    fn check(condition: bool, message: impl AsRef<str>) -> Result<(), Box<dyn std::error::Error>> {
        if condition {
            Ok(())
        } else {
            Err(message.as_ref().to_owned().into())
        }
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() != Some("--chip") || args.next().as_deref() != Some("vrc6") {
            return Err("usage: chip_mix_probe -- --chip vrc6".into());
        }
        if args.next().is_some() {
            return Err("unexpected arguments".into());
        }

        let rms_chip = measured_rms();
        let reference_level = 95.88 / (8128.0 / 15.0 + 100.0);
        let rms_reference = reference_level / 2.0;
        let expected_gain = rms_reference / rms_chip;
        let gain = vrc6_mixe_gain(0);
        println!("v6-ref RMS_chip={rms_chip:.17}, RMS_ref={rms_reference:.17}, g={gain:.17}");
        check(
            (rms_chip - VRC6_REFERENCE_RMS_CHIP).abs() < 1e-12,
            format!("calibration RMS changed: expected {VRC6_REFERENCE_RMS_CHIP}, got {rms_chip}"),
        )?;
        check(
            (gain - expected_gain).abs() < 1e-12,
            format!("VRC6 mix gain differs: expected {expected_gain}, got {gain}"),
        )?;

        let mut renderer = AuthenticRenderer::new(ClockProfile::ntsc(), 48_000, BoardProfile::Raw)?;
        let mut output = Vec::new();
        let levels = [[0, 0, 0], [15, 0, 0], [0, 15, 0], [15, 15, 31], [0, 0, 31]];
        let mut end = 0;
        for state in levels {
            let at = MasterTick(end);
            let events = state
                .into_iter()
                .enumerate()
                .map(|(index, level)| {
                    TimedAudioEvent::new(
                        at,
                        ChannelId::new(ChipId::Vrc6, index as u8),
                        AudioEventPayload::Snapshot(ChannelSnapshot {
                            dac_level: level,
                            ..ChannelSnapshot::default()
                        }),
                    )
                })
                .collect::<Vec<_>>();
            end += 1;
            renderer.render_window(&events, MasterTick(end), &mut output)?;
            let raw_level: u16 = state.into_iter().sum();
            let expected = f64::from(raw_level) * gain;
            check(
                (renderer.pre_filter_mix() - expected).abs() < 1e-12,
                format!(
                    "VRC6 levels {state:?}: expected contribution {expected}, got {}",
                    renderer.pre_filter_mix()
                ),
            )?;
        }

        let boosted = vrc6_mixe_gain(1_100);
        check(
            (boosted / gain - 10.0_f64.powf(1_100.0 / 2_000.0)).abs() < 1e-12,
            "VRC6 mixe millibels did not scale the calibrated gain",
        )?;
        renderer.set_vrc6_mixe_millibels(1_100)?;
        let expected = f64::from(31_u16) * boosted;
        check(
            (renderer.pre_filter_mix() - expected).abs() < 1e-12,
            "renderer did not apply the VRC6 mixe override",
        )?;
        println!("PASS: VRC6 stepped DAC sum and calibrated mixe gain");
        Ok(())
    }
}

#[cfg(feature = "vrc6")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    probe::run()
}

#[cfg(not(feature = "vrc6"))]
fn main() {
    eprintln!("chip_mix_probe requires the vrc6 feature");
}
