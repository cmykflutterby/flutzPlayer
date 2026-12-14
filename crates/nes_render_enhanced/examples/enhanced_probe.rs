#[cfg(feature = "vrc6")]
use nes_hardware::ChipEvent;
use nes_hardware::{
    AudioEventPayload, ChannelId, ChannelSnapshot, ChipId, ClockProfile, MasterTick, ShapeEvent,
    TimedAudioEvent,
};
use nes_render_authentic::{AuthenticRenderer, BoardProfile};
use nes_render_enhanced::{ChannelGains, EnhancedRenderer, PanLayout, RenderError};

const RATE: u32 = 48_000;
const FRAMES: u64 = 2_400;

#[derive(Clone, Copy)]
enum Family {
    Pulse,
    Triangle,
    Noise,
    Dmc,
    Frame,
}

impl Family {
    fn name(self) -> &'static str {
        match self {
            Self::Pulse => "pulse",
            Self::Triangle => "triangle",
            Self::Noise => "noise",
            Self::Dmc => "dmc",
            Self::Frame => "frame",
        }
    }

    fn parameters(self) -> (u32, u32, u32, u32, u8) {
        match self {
            Self::Pulse => (900, 1200, 40, 428, 0),
            Self::Triangle => (1500, 730, 31, 428, 1),
            Self::Noise => (1100, 1300, 17, 428, 2),
            Self::Dmc => (1300, 1500, 29, 106, 3),
            Self::Frame => (1700, 1800, 45, 54, 2),
        }
    }
}

fn channel(index: u8) -> ChannelId {
    ChannelId::new(ChipId::Apu, index)
}

fn event(cycle: u64, index: u8, payload: AudioEventPayload) -> TimedAudioEvent {
    TimedAudioEvent::new(
        ClockProfile::ntsc().cpu_cycle_start(cycle),
        channel(index),
        payload,
    )
}

fn events(family: Family) -> Vec<TimedAudioEvent> {
    let (pulse1_period, pulse2_period, triangle_period, dmc_period, duty) = family.parameters();
    let mut result = vec![
        event(
            0,
            0,
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: 15,
                period: pulse1_period,
                volume: 15,
                gate: true,
                shape: Some(ShapeEvent::Duty(duty)),
            }),
        ),
        event(
            0,
            1,
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: 15,
                period: pulse2_period,
                volume: 15,
                gate: true,
                shape: Some(ShapeEvent::Duty((duty + 1) % 4)),
            }),
        ),
        event(
            0,
            2,
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: 15,
                period: triangle_period,
                volume: 15,
                gate: true,
                shape: None,
            }),
        ),
        event(
            0,
            3,
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: 15,
                period: 0,
                volume: 15,
                gate: true,
                shape: Some(ShapeEvent::NoiseMode { short: false }),
            }),
        ),
        event(
            0,
            4,
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: 127,
                period: dmc_period,
                volume: 0,
                gate: true,
                shape: None,
            }),
        ),
    ];

    let cycles = (FRAMES as f64 / f64::from(RATE) * 1_789_772.727_272_727) as u64;
    let end_cycle = cycles.max(1);
    result.extend([
        event(600, 0, AudioEventPayload::Period(pulse1_period / 2)),
        event(600, 0, AudioEventPayload::PhaseReset),
        event(
            800,
            1,
            AudioEventPayload::Shape(ShapeEvent::Duty((duty + 2) % 4)),
        ),
        event(800, 1, AudioEventPayload::Period(pulse2_period / 2)),
    ]);

    for cycle in (u64::from(triangle_period + 1)..end_cycle).step_by((triangle_period + 1) as usize)
    {
        let step = (cycle / u64::from(triangle_period + 1)) % 32;
        let level = if step < 16 { 15 - step } else { step - 16 };
        result.push(event(cycle, 2, AudioEventPayload::DacLevel(level as u16)));
    }

    let noise_step = 31u64;
    for (index, cycle) in (noise_step..end_cycle)
        .step_by(noise_step as usize)
        .enumerate()
    {
        let bit = ((index.wrapping_mul(17) + index / 3) & 1) != 0;
        result.push(event(
            cycle,
            3,
            AudioEventPayload::DacLevel(if bit { 15 } else { 0 }),
        ));
        if index == 40 {
            result.push(event(
                cycle,
                3,
                AudioEventPayload::Shape(ShapeEvent::NoiseMode { short: true }),
            ));
        }
    }

    for (index, cycle) in (u64::from(dmc_period)..end_cycle)
        .step_by(dmc_period.max(1) as usize)
        .enumerate()
    {
        let level = ((index * 37 + 13) % 128) as u16;
        result.push(event(cycle, 4, AudioEventPayload::DacLevel(level)));
    }
    result.push(event(end_cycle / 2, 0, AudioEventPayload::Volume(15)));
    result.sort_by_key(|item| item.at);
    result
}

fn boundary_tick(frame: u64) -> MasterTick {
    let clock = ClockProfile::ntsc();
    let numerator = u128::from(frame) * u128::from(clock.master_hz.num());
    let denominator = u128::from(clock.master_hz.den()) * u128::from(RATE);
    let tick = numerator.div_ceil(denominator);
    MasterTick(u64::try_from(tick).expect("short probe timeline fits in u64"))
}

fn render(family: Family, block_size: u64) -> Result<[Vec<f32>; 5], Box<dyn std::error::Error>> {
    render_with(family, block_size, ChannelGains::DEFAULT)
}

fn render_with(
    family: Family,
    block_size: u64,
    gains: ChannelGains,
) -> Result<[Vec<f32>; 5], Box<dyn std::error::Error>> {
    let clock = ClockProfile::ntsc();
    let events = events(family);
    let mut renderer = EnhancedRenderer::with_gains(clock, RATE, gains)?;
    let mut samples: [Vec<f32>; 5] = std::array::from_fn(|_| Vec::with_capacity(FRAMES as usize));
    let mut event_index = 0;
    let mut frame = 0;

    while frame < FRAMES {
        let next_frame = (frame + block_size).min(FRAMES);
        let end = boundary_tick(next_frame);
        let event_end = events[event_index..].partition_point(|item| item.at < end) + event_index;
        let buffers = renderer.render_window(&events[event_index..event_end], end)?;
        for (index, buffer) in buffers.into_iter().enumerate() {
            samples[index].extend(buffer.samples);
        }
        event_index = event_end;
        frame = next_frame;
    }
    if event_index != events.len() {
        return Err(format!("{} probe left events unconsumed", family.name()).into());
    }
    Ok(samples)
}

fn compare_authentic(family: Family) -> Result<(), Box<dyn std::error::Error>> {
    let clock = ClockProfile::ntsc();
    let mut authentic = AuthenticRenderer::new(clock, RATE, BoardProfile::Raw)?;
    let mut enhanced = EnhancedRenderer::new(clock, RATE)?;
    let events = events(family);
    if authentic.generator_states() != enhanced.generator_states() {
        return Err(format!("{}: initial generator states differ", family.name()).into());
    }

    let mut start = 0;
    while start < events.len() {
        let tick = events[start].at;
        let end = events[start..].partition_point(|event| event.at == tick) + start;
        let window_end = MasterTick(
            tick.0
                .checked_add(1)
                .ok_or("event tick cannot be advanced")?,
        );
        authentic.render_window(&events[start..end], window_end, &mut Vec::new())?;
        enhanced.render_window(&events[start..end], window_end)?;
        if authentic.generator_states() != enhanced.generator_states() {
            return Err(format!(
                "{}: generator states differ after event group at tick {}:\n  Authentic: {:?}\n  Enhanced: {:?}",
                family.name(),
                tick.0,
                authentic.generator_states(),
                enhanced.generator_states()
            )
            .into());
        }
        start = end;
    }
    println!(
        "PASS {} vs Authentic: generator state sequence exact across {} event groups",
        family.name(),
        events
            .iter()
            .map(|event| event.at)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut vs_authentic = false;
    let mut chip = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--vs-authentic" => vs_authentic = true,
            "--chip" => chip = Some(args.next().ok_or("--chip needs a chip name")?),
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    if let Some(chip) = chip {
        if chip != "vrc6" {
            return Err(format!("unsupported chip {chip}").into());
        }
        #[cfg(not(feature = "vrc6"))]
        return Err("VRC6 support is not enabled".into());
        #[cfg(feature = "vrc6")]
        return vrc6_probe(vs_authentic);
    }
    for family in [
        Family::Pulse,
        Family::Triangle,
        Family::Noise,
        Family::Dmc,
        Family::Frame,
    ] {
        let expected = render(family, 1)?;
        for size in [64, 512, 4_096] {
            let actual = render(family, size)?;
            if actual != expected {
                return Err(format!(
                    "{}: stems differ between block sizes 1 and {size}",
                    family.name()
                )
                .into());
            }
        }

        for frame in 0..FRAMES as usize {
            for (index, stem) in expected.iter().enumerate() {
                if !stem[frame].is_finite() || stem[frame].abs() > 1.0 {
                    return Err(format!(
                        "{}: channel {index} clips at frame {frame}: {}",
                        family.name(),
                        stem[frame]
                    )
                    .into());
                }
            }
            let mixed: f32 = expected.iter().map(|stem| stem[frame]).sum();
            if !mixed.is_finite() || mixed.abs() > 1.0 {
                return Err(format!(
                    "{}: full-volume mixed output clips at frame {frame}: {mixed}",
                    family.name()
                )
                .into());
            }
        }
        println!(
            "PASS {}: {FRAMES} frames; block sizes 1/64/512/4096 identical; all-channel mix within +/-1",
            family.name()
        );
        if vs_authentic {
            compare_authentic(family)?;
        }
    }
    custom_gains()?;
    pan_layout()?;
    triangle_antialias()
}

#[cfg(feature = "vrc6")]
fn vrc6_probe(vs_authentic: bool) -> Result<(), Box<dyn std::error::Error>> {
    let clock = ClockProfile::ntsc();
    let events = vrc6_events();
    if vs_authentic {
        let mut authentic = AuthenticRenderer::new(clock, RATE, BoardProfile::Raw)?;
        let mut enhanced = EnhancedRenderer::new(clock, RATE)?;
        let mut start = 0;
        while start < events.len() {
            let tick = events[start].at;
            let end = events[start..].partition_point(|event| event.at == tick) + start;
            let window_end = MasterTick(tick.0.checked_add(1).ok_or("tick overflow")?);
            authentic.render_window(&events[start..end], window_end, &mut Vec::new())?;
            enhanced.render_window_all(&events[start..end], window_end)?;
            if authentic.vrc6_generator_states() != enhanced.vrc6_generator_states() {
                return Err(format!(
                    "VRC6 state differs after tick {}:\n  Authentic: {:?}\n  Enhanced: {:?}",
                    tick.0,
                    authentic.vrc6_generator_states(),
                    enhanced.vrc6_generator_states()
                )
                .into());
            }
            start = end;
        }
        println!(
            "PASS VRC6 vs Authentic: generator state sequence exact across {} event groups",
            events
                .iter()
                .map(|event| event.at)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        );
    }

    let mut full_scale_events = full_scale_apu_events();
    full_scale_events.extend(vrc6_full_scale_events());
    full_scale_events.sort_by_key(|event| event.at);
    let mut renderer = EnhancedRenderer::new(clock, RATE)?;
    let stems = renderer.render_window_all(&full_scale_events, boundary_tick(FRAMES))?;
    let headroom = renderer.vrc6_mix_headroom([1.0; 2]);
    let mut peak = 0.0f32;
    for frame in 0..FRAMES as usize {
        let mixed: f32 = stems.iter().map(|stem| stem.samples[frame]).sum::<f32>() * headroom;
        if !mixed.is_finite() || mixed.abs() > 1.0 {
            return Err(format!(
                "full-scale APU + VRC6 mix clips at frame {frame}: {mixed} (headroom {headroom})"
            )
            .into());
        }
        peak = peak.max(mixed.abs());
    }
    println!("PASS VRC6 full-scale mix: peak={peak:.6} with headroom={headroom:.6}; no clipping");
    Ok(())
}

#[cfg(feature = "vrc6")]
fn vrc6_event(cycle: u64, index: u8, payload: AudioEventPayload) -> TimedAudioEvent {
    TimedAudioEvent::new(
        ClockProfile::ntsc().cpu_cycle_start(cycle),
        ChannelId::new(ChipId::Vrc6, index),
        payload,
    )
}

#[cfg(feature = "vrc6")]
fn vrc6_events() -> Vec<TimedAudioEvent> {
    use nes_hardware::vrc6::Vrc6Event;

    let mut events = Vec::new();
    for index in 0..3 {
        events.push(vrc6_event(
            0,
            index,
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: if index == 2 { 31 } else { 15 },
                period: 0x0fff,
                volume: 15,
                gate: true,
                shape: (index < 2).then_some(ShapeEvent::Duty(7)),
            }),
        ));
    }
    events.extend([
        vrc6_event(
            0,
            0,
            AudioEventPayload::Shape(ShapeEvent::DigitizedMode(true)),
        ),
        vrc6_event(
            0,
            1,
            AudioEventPayload::Shape(ShapeEvent::DigitizedMode(true)),
        ),
        vrc6_event(
            0,
            2,
            AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::SawAccumulatorRate(0x2a))),
        ),
        vrc6_event(60, 0, AudioEventPayload::Gate(false)),
        vrc6_event(61, 0, AudioEventPayload::Gate(true)),
        vrc6_event(61, 0, AudioEventPayload::PhaseReset),
        vrc6_event(120, 1, AudioEventPayload::Period(0)),
        vrc6_event(
            180,
            2,
            AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::SawAccumulator(0xf8))),
        ),
        vrc6_event(180, 2, AudioEventPayload::DacLevel(31)),
        vrc6_event(
            240,
            2,
            AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::HaltAudio(true))),
        ),
        vrc6_event(
            300,
            2,
            AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::HaltAudio(false))),
        ),
    ]);
    events.sort_by_key(|event| event.at);
    events
}

#[cfg(feature = "vrc6")]
fn full_scale_apu_events() -> Vec<TimedAudioEvent> {
    events(Family::Frame)
}

#[cfg(feature = "vrc6")]
fn vrc6_full_scale_events() -> Vec<TimedAudioEvent> {
    let mut events = Vec::new();
    for index in 0..3 {
        events.push(vrc6_event(
            0,
            index,
            AudioEventPayload::Snapshot(ChannelSnapshot {
                dac_level: if index == 2 { 31 } else { 15 },
                period: 0x0fff,
                volume: 15,
                gate: true,
                shape: (index < 2).then_some(ShapeEvent::Duty(7)),
            }),
        ));
    }
    events
}

fn triangle_antialias() -> Result<(), Box<dyn std::error::Error>> {
    for clock in [ClockProfile::ntsc(), ClockProfile::pal()] {
        for rate in [44_100, 48_000, 96_000] {
            for period in [0_u32, 1, 2, 126] {
                let cycles = clock.cpu_hz().num() / clock.cpu_hz().den() / 10;
                let end = clock.cpu_cycle_start(cycles);
                let mut events = vec![TimedAudioEvent::new(
                    MasterTick::ZERO,
                    channel(2),
                    AudioEventPayload::Snapshot(ChannelSnapshot {
                        dac_level: 15,
                        period,
                        volume: 15,
                        gate: true,
                        shape: None,
                    }),
                )];
                for step in 1..cycles / u64::from(period + 1) {
                    let position = step % 32;
                    let level = if position < 16 {
                        15 - position
                    } else {
                        position - 16
                    };
                    // Hardware emits changes only; duplicate endpoint levels are not events.
                    if position != 0 && position != 16 {
                        events.push(TimedAudioEvent::new(
                            clock.cpu_cycle_start(step * u64::from(period + 1)),
                            channel(2),
                            AudioEventPayload::DacLevel(level as u16),
                        ));
                    }
                }
                let mut renderer = EnhancedRenderer::new(clock, rate)?;
                let stems = renderer.render_window(&events, end)?;
                let samples = &stems[2].samples;
                let mean =
                    samples.iter().map(|&x| f64::from(x)).sum::<f64>() / samples.len() as f64;
                let ac_rms = (samples
                    .iter()
                    .map(|&x| (f64::from(x) - mean).powi(2))
                    .sum::<f64>()
                    / samples.len() as f64)
                    .sqrt();
                let frequency = clock.cpu_hz().num() as f64
                    / clock.cpu_hz().den() as f64
                    / (32.0 * f64::from(period + 1));
                if frequency >= f64::from(rate) / 2.0 {
                    if ac_rms > 1e-7 {
                        return Err(format!("ultrasonic triangle aliases at {rate} Hz, period {period}: AC RMS {ac_rms}").into());
                    }
                } else if ac_rms < 0.04 {
                    return Err(format!(
                        "audible triangle lost at {rate} Hz, period {period}: AC RMS {ac_rms}"
                    )
                    .into());
                }
                if frequency < f64::from(rate) / 2.0 && frequency * 3.0 > f64::from(rate) / 2.0 {
                    let omega = std::f64::consts::TAU * frequency / f64::from(rate);
                    let mut reference = [0.0; 2];
                    for (frame, &sample) in samples.iter().enumerate() {
                        let phase = omega * frame as f64;
                        reference[0] += (f64::from(sample) - mean) * phase.cos();
                        reference[1] += (f64::from(sample) - mean) * phase.sin();
                    }
                    for value in &mut reference {
                        *value *= 2.0 / samples.len() as f64;
                    }
                    let residual = (samples
                        .iter()
                        .enumerate()
                        .map(|(frame, &sample)| {
                            let phase = omega * frame as f64;
                            (f64::from(sample)
                                - mean
                                - reference[0] * phase.cos()
                                - reference[1] * phase.sin())
                            .powi(2)
                        })
                        .sum::<f64>()
                        / samples.len() as f64)
                        .sqrt();
                    if residual > 0.0002 {
                        return Err(format!("triangle has non-harmonic sample-timing noise at {rate} Hz, period {period}: residual RMS {residual}").into());
                    }
                }

                let held_at = MasterTick(end.0 + u64::from(clock.cpu_divisor));
                let held = renderer.render_window(
                    &[TimedAudioEvent::new(
                        end,
                        channel(2),
                        AudioEventPayload::Gate(false),
                    )],
                    MasterTick(held_at.0 + end.0),
                )?;
                let expected = (f64::from(renderer.generator_states()[2].volume_step)
                    * renderer.gains().triangle) as f32;
                if held[2].samples.iter().any(|&x| x != expected) {
                    return Err("gated triangle must hold its last hardware DAC level".into());
                }
            }
        }
    }
    println!("PASS triangle: ultrasonic playback has no audible alias; audible periods remain; stopped DAC holds (NTSC/PAL, 44.1/48/96 kHz)");
    Ok(())
}

/// Custom gains scale each stem independently; doubling one kind's gain doubles exactly its stems.
fn custom_gains() -> Result<(), Box<dyn std::error::Error>> {
    let base = ChannelGains::DEFAULT;
    let kinds: [(&str, ChannelGains, &[usize]); 4] = [
        (
            "pulse",
            ChannelGains {
                pulse: base.pulse * 2.0,
                ..base
            },
            &[0, 1],
        ),
        (
            "triangle",
            ChannelGains {
                triangle: base.triangle * 2.0,
                ..base
            },
            &[2],
        ),
        (
            "noise",
            ChannelGains {
                noise: base.noise * 2.0,
                ..base
            },
            &[3],
        ),
        (
            "dmc",
            ChannelGains {
                dmc: base.dmc * 2.0,
                ..base
            },
            &[4],
        ),
    ];
    let expected = render(Family::Frame, 512)?;
    if let Some(index) = expected.iter().position(|s| s.iter().all(|&x| x == 0.0)) {
        return Err(
            format!("frame family leaves channel {index} silent; gain check is vacuous").into(),
        );
    }
    for (name, gains, doubled) in kinds {
        let actual = render_with(Family::Frame, 512, gains)?;
        for (index, (a, e)) in actual.iter().zip(&expected).enumerate() {
            let factor = if doubled.contains(&index) { 2.0 } else { 1.0 };
            if a.iter()
                .zip(e)
                .any(|(a, e)| a.to_bits() != (e * factor).to_bits())
            {
                return Err(
                    format!("{name} gain x2: channel {index} not scaled by {factor}").into(),
                );
            }
        }
    }
    let silent = render_with(
        Family::Frame,
        512,
        ChannelGains {
            pulse: 0.0,
            triangle: 0.0,
            noise: 0.0,
            dmc: 0.0,
        },
    )?;
    if silent.iter().flatten().any(|&s| s != 0.0) {
        return Err("zero gains must render silence".into());
    }
    for bad in [f64::NAN, f64::INFINITY, -0.001] {
        let gains = ChannelGains { noise: bad, ..base };
        if EnhancedRenderer::with_gains(ClockProfile::ntsc(), RATE, gains).err()
            != Some(RenderError::InvalidGain)
        {
            return Err(format!("gain {bad} was not rejected").into());
        }
    }
    if EnhancedRenderer::new(ClockProfile::ntsc(), RATE)?.gains() != ChannelGains::default() {
        return Err("new() must use the default gains".into());
    }
    println!("PASS custom gains: per-kind x2 scales only its stems; zero is silent; NaN/inf/negative rejected");
    Ok(())
}

fn pan_layout() -> Result<(), Box<dyn std::error::Error>> {
    let spread = PanLayout::default();
    if spread != PanLayout::SPREAD || !spread.is_valid() || !PanLayout::CENTER.is_valid() {
        return Err("default must be the valid SPREAD layout; CENTER must be valid".into());
    }
    let mut placed = 0;
    for chip in ChipId::ALL {
        let count = chip.channel_count();
        if spread.chip(chip).len() != usize::from(count) {
            return Err(format!("{}: layout size differs from channel count", chip.name()).into());
        }
        for index in 0..count {
            let id = ChannelId::new(chip, index);
            if spread.pan(id).is_none() || PanLayout::CENTER.pan(id) != Some(0.0) {
                return Err(format!("{id}: missing or non-centred position").into());
            }
            placed += 1;
        }
        if spread.pan(ChannelId::new(chip, count)).is_some() {
            return Err(format!("{}: index past channel count resolved", chip.name()).into());
        }
    }
    if spread.pan(channel(0)) >= Some(0.0) || spread.pan(channel(1)) <= Some(0.0) {
        return Err("APU pulse 1 must sit left and pulse 2 right".into());
    }
    for bad in [f64::NAN, f64::INFINITY, 1.01, -1.01] {
        let mut layout = PanLayout::SPREAD;
        layout.n163[7] = bad;
        if layout.is_valid() {
            return Err(format!("pan {bad} was not rejected").into());
        }
    }
    println!("PASS pan layout: {placed} channels across all chips placed; CENTER is centred; out-of-range rejected");
    Ok(())
}
