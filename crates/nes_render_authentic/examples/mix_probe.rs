use nes_hardware::{
    AudioEventPayload, ChannelId, ChannelSnapshot, ChipId, MasterTick, TimedAudioEvent,
};
use nes_render_authentic::{ApuMixer, ChannelControl};

fn formula(levels: [f64; 5]) -> f64 {
    let [p1, p2, t, n, d] = levels;
    let pulse = p1 + p2;
    let tnd = t / 8227.0 + n / 12241.0 + d / 22638.0;
    (if pulse == 0.0 {
        0.0
    } else {
        95.88 / (8128.0 / pulse + 100.0)
    }) + if tnd == 0.0 {
        0.0
    } else {
        159.79 / (1.0 / tnd + 100.0)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut mixer = ApuMixer::default();
    assert_eq!(mixer.output(), 0.0);
    let levels = [15, 11, 13, 7, 119];
    let events: Vec<_> = levels
        .iter()
        .enumerate()
        .map(|(index, &dac_level)| {
            TimedAudioEvent::new(
                MasterTick::ZERO,
                ChannelId::new(ChipId::Apu, index as u8),
                AudioEventPayload::Snapshot(ChannelSnapshot {
                    dac_level,
                    ..ChannelSnapshot::default()
                }),
            )
        })
        .collect();
    for event in &events {
        mixer.consume(event)?;
    }
    assert!((mixer.output() - formula(levels.map(f64::from))).abs() < 1e-12);
    for (controls, expected) in [
        (
            [ChannelControl::new(0.5, false, false)?; 5],
            levels.map(|v| f64::from(v) * 0.5),
        ),
        (
            [
                ChannelControl::new(1.0, false, true)?,
                ChannelControl::new(1.0, true, true)?,
                ChannelControl::default(),
                ChannelControl::default(),
                ChannelControl::default(),
            ],
            [15.0, 0.0, 0.0, 0.0, 0.0],
        ),
        ([ChannelControl::new(1.0, true, false)?; 5], [0.0; 5]),
    ] {
        let mut controlled = ApuMixer::with_controls(controls);
        for event in &events {
            controlled.consume(event)?;
        }
        assert!((controlled.output() - formula(expected)).abs() < 1e-12);
    }
    let before = mixer.output();
    for payload in [AudioEventPayload::Gate(false), AudioEventPayload::Volume(0)] {
        mixer.consume(&TimedAudioEvent::new(
            MasterTick::ZERO,
            ChannelId::new(ChipId::Apu, 2),
            payload,
        ))?;
    }
    assert_eq!(
        mixer.output(),
        before,
        "DAC level, not semantic gating, drives authentic output"
    );
    let invalid = TimedAudioEvent::new(
        MasterTick::ZERO,
        ChannelId::new(ChipId::Apu, 0),
        AudioEventPayload::DacLevel(16),
    );
    assert!(mixer.consume(&invalid).is_err());
    assert_eq!(mixer.output(), before);
    assert!(ChannelControl::new(f64::NAN, false, false).is_err());
    assert!(ChannelControl::new(-0.1, false, false).is_err());
    assert!(ChannelControl::new(1.1, false, false).is_ok());
    assert!(ChannelControl::new(2.5, false, false).is_ok());
    assert!(ChannelControl::new(2.6, false, false).is_err());
    println!("PASS: nonlinear mix, pre-mix gains, mute/solo, held DAC and input rejection");
    Ok(())
}
