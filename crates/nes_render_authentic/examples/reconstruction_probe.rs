use nes_hardware::{
    AudioEventPayload, ChannelId, ChipId, ClockProfile, MasterTick, TimedAudioEvent,
};
use nes_render_authentic::{AuthenticRenderer, BoardProfile, StepKernel};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let kernel = StepKernel::default();
    for phase in kernel.phases() {
        assert!((phase.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
        let level = 95.88_f64 / (8128.0 / 15.0 + 100.0);
        let settled: f64 = phase.iter().map(|weight| weight * level).sum();
        assert!((settled - level).abs() <= 1e-9);
    }
    // This DAC level's nonlinear result is checked in f32, using its rounded target.
    let event = TimedAudioEvent::new(
        MasterTick::ZERO,
        ChannelId::new(ChipId::Apu, 0),
        AudioEventPayload::DacLevel(15),
    );
    for rate in [44_100, 48_000, 96_000] {
        let clock = ClockProfile::ntsc();
        let end = MasterTick(
            (clock.master_hz.num() * 128).div_ceil(clock.master_hz.den() * u64::from(rate)),
        );
        let mut renderer = AuthenticRenderer::new(clock, rate, BoardProfile::Raw)?;
        let mut output = Vec::new();
        renderer.render_window(&[event], end, &mut output)?;
        let expected = (95.88_f64 / (8128.0 / 15.0 + 100.0)) as f32;
        for &sample in &output[32..] {
            assert!((f64::from(sample) - f64::from(expected)).abs() <= 1e-9);
        }
        let mut split = AuthenticRenderer::new(clock, rate, BoardProfile::Raw)?;
        let mut actual = Vec::new();
        split.render_window(&[event], MasterTick(1), &mut actual)?;
        for tick in 2..=end.0 {
            split.render_window(&[], MasterTick(tick), &mut actual)?;
        }
        assert_eq!(output, actual);
        let before = split.clone();
        assert!(split.render_window(&[event], end, &mut actual).is_err());
        assert_eq!(split.frames_rendered(), before.frames_rendered());
        let mut resumed = Vec::new();
        let mut reference = Vec::new();
        split.render_window(&[], MasterTick(end.0 + 1000), &mut resumed)?;
        before
            .clone()
            .render_window(&[], MasterTick(end.0 + 1000), &mut reference)?;
        assert_eq!(resumed, reference);
    }
    assert!(AuthenticRenderer::new(ClockProfile::ntsc(), 0, BoardProfile::Raw).is_err());
    let huge_clock = ClockProfile::custom(
        nes_hardware::Region::Ntsc,
        nes_hardware::Ratio::new(1, u64::MAX)?,
        1,
        1,
    )?;
    let mut huge = AuthenticRenderer::new(huge_clock, u32::MAX, BoardProfile::Raw)?;
    let mut samples = Vec::new();
    assert!(huge
        .render_window(&[], MasterTick(u64::MAX), &mut samples)
        .is_err());
    assert!(samples.is_empty());
    let audible = ultrasonic_triangle_audible_rms()?;
    assert!(
        audible < 2e-5,
        "ultrasonic triangle leaks {audible:.2e} RMS below 16 kHz"
    );
    println!("PASS: 64 normalized phases, settled DC, partition invariance and rejected-window atomicity at three rates");
    println!("PASS: timer-period-0 triangle stays below 16 kHz leakage limit ({audible:.2e} RMS)");
    Ok(())
}

/// A timer-period-0 triangle steps every CPU cycle (55.9 kHz fundamental). Band-limited
/// reconstruction must leave almost nothing audible; quantized step timing aliases into tones.
fn ultrasonic_triangle_audible_rms() -> Result<f64, Box<dyn std::error::Error>> {
    const N: usize = 4096;
    let clock = ClockProfile::ntsc();
    let mut renderer = AuthenticRenderer::new(clock, 48_000, BoardProfile::Raw)?;
    let channel = ChannelId::new(ChipId::Apu, 2);
    let cycles = 1_789_773 / 8;
    let events: Vec<_> = (0..cycles)
        .map(|cycle| {
            let index = cycle % 32;
            let level = if index < 16 { 15 - index } else { index - 16 };
            TimedAudioEvent::new(
                MasterTick(cycle * u64::from(clock.cpu_divisor)),
                channel,
                AudioEventPayload::DacLevel(level as u16),
            )
        })
        .collect();
    let mut output = Vec::new();
    renderer.render_window(
        &events,
        MasterTick(cycles * u64::from(clock.cpu_divisor)),
        &mut output,
    )?;
    let window = &output[output.len() - N - 64..output.len() - 64];
    let mean = window.iter().map(|&x| f64::from(x)).sum::<f64>() / N as f64;
    let mut audible = 0.0;
    for k in 1..(N * 16_000 / 48_000) {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, &x) in window.iter().enumerate() {
            let hann = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / N as f64).cos();
            let angle = std::f64::consts::TAU * ((k * i) % N) as f64 / N as f64;
            let v = (f64::from(x) - mean) * hann;
            re += v * angle.cos();
            im -= v * angle.sin();
        }
        audible += re * re + im * im;
    }
    // Parseval with Hann power gain 3/8, single-sided spectrum.
    Ok((2.0 * audible / (N as f64 * N as f64 * 0.375)).sqrt())
}
