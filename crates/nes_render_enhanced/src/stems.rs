use nes_hardware::{
    check_event_window, ApuGeneratorState, AudioEventPayload, ChannelId, ChannelSnapshot, ChipId,
    ClockProfile, MasterTick, Ratio, ShapeEvent, TimedAudioEvent,
};

#[cfg(feature = "vrc6")]
use crate::chips::vrc6::Vrc6Renderer;
#[cfg(feature = "vrc6")]
use nes_hardware::Vrc6GeneratorState;

use crate::{dmc::Dmc, noise::Noise, pulse::Pulse, triangle::Triangle, ChannelGains, RenderError};

const NOISE_PHASES: usize = nes_render_common::KERNEL_PHASES;

/// One lockstep output stream for a physical APU channel.
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelBuffer {
    pub channel: ChannelId,
    pub samples: Vec<f32>,
}

/// Hardware sequencer position of a tone channel at a resync tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SequencerPosition {
    /// Hardware sequencer index: 0-7 for a pulse duty sequencer (which steps downwards from
    /// 0 after a `$4003`/`$4007` write), 0-31 for the triangle sequence.
    pub step: u8,
    /// CPU cycles elapsed in the current step.
    pub step_cycles: u32,
}

/// Sequencer positions of the channels whose Enhanced waveform phase comes from hardware.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SequencerPositions {
    pub pulse: [SequencerPosition; 2],
    pub triangle: SequencerPosition,
}

/// Smooth base-APU renderer. Each call consumes a contiguous event window and returns five
/// channel-isolated stems in hardware channel order. Continuous generators are sampled at
/// the end of each device-sample interval, after consuming that interval's events.
#[derive(Clone, Debug)]
pub struct EnhancedRenderer {
    clock: ClockProfile,
    rate: u32,
    gains: ChannelGains,
    end: MasterTick,
    frames: u64,
    pulses: [Pulse; 2],
    triangle: Triangle,
    noise: Noise,
    dmc: Dmc,
    #[cfg(feature = "vrc6")]
    vrc6: Vrc6Renderer,
    generator_states: [ApuGeneratorState; 5],
}

impl EnhancedRenderer {
    /// Uses [`ChannelGains::DEFAULT`].
    pub fn new(clock: ClockProfile, sample_rate: u32) -> Result<Self, RenderError> {
        Self::with_gains(clock, sample_rate, ChannelGains::DEFAULT)
    }

    pub fn with_gains(
        clock: ClockProfile,
        sample_rate: u32,
        gains: ChannelGains,
    ) -> Result<Self, RenderError> {
        if sample_rate == 0 {
            return Err(RenderError::InvalidSampleRate);
        }
        if !gains.is_valid() {
            return Err(RenderError::InvalidGain);
        }
        Ok(Self {
            clock,
            rate: sample_rate,
            gains,
            end: MasterTick::ZERO,
            frames: 0,
            pulses: std::array::from_fn(|_| Pulse::default()),
            triangle: Triangle::default(),
            noise: Noise::default(),
            dmc: Dmc::default(),
            #[cfg(feature = "vrc6")]
            vrc6: Vrc6Renderer::default(),
            generator_states: [ApuGeneratorState::default(); 5],
        })
    }

    pub fn frames_rendered(&self) -> u64 {
        self.frames
    }

    pub fn gains(&self) -> ChannelGains {
        self.gains
    }

    /// Current semantic state for pulse 1, pulse 2, triangle, noise and DMC.
    pub fn generator_states(&self) -> &[ApuGeneratorState; 5] {
        &self.generator_states
    }

    #[cfg(feature = "vrc6")]
    pub fn vrc6_generator_states(&self) -> &[Vrc6GeneratorState; 3] {
        self.vrc6.generator_states()
    }

    #[cfg(feature = "vrc6")]
    pub fn set_vrc6_mixe_millibels(&mut self, millibels: i16) {
        self.vrc6.set_mixe_millibels(millibels);
    }

    /// Largest stem value `channel` produces: its highest DAC level times its gain. Band-limited
    /// edges can overshoot it slightly. `None` for channels this build does not render.
    pub fn channel_full_scale(&self, channel: ChannelId) -> Option<f64> {
        let g = self.gains;
        match (channel.chip, channel.index) {
            (ChipId::Apu, 0 | 1) => Some(15.0 * g.pulse),
            (ChipId::Apu, 2) => Some(15.0 * g.triangle),
            (ChipId::Apu, 3) => Some(15.0 * g.noise),
            (ChipId::Apu, 4) => Some(127.0 * g.dmc),
            #[cfg(feature = "vrc6")]
            (ChipId::Vrc6, index) => self.vrc6.channel_full_scale(index),
            _ => None,
        }
    }

    /// Full-scale master headroom for the calibrated APU and VRC6 channel sums.
    #[cfg(feature = "vrc6")]
    pub fn vrc6_mix_headroom(&self, apu_mixe_gains: [f64; 2]) -> f32 {
        let apu_peak = 30.0 * self.gains.pulse * apu_mixe_gains[0]
            + (15.0 * self.gains.triangle + 15.0 * self.gains.noise + 127.0 * self.gains.dmc)
                * apu_mixe_gains[1];
        let vrc6_peak = self.vrc6.full_scale_peak();
        (1.0 / (apu_peak + vrc6_peak).max(1.0)) as f32
    }

    /// Validates the complete window before mutating generator state.
    pub fn render_window(
        &mut self,
        events: &[TimedAudioEvent],
        end: MasterTick,
    ) -> Result<[ChannelBuffer; 5], RenderError> {
        let buffers = self.render_window_all(events, end)?;
        let mut apu_buffers = buffers
            .into_iter()
            .filter(|buffer| buffer.channel.chip == ChipId::Apu);
        Ok(std::array::from_fn(|_| {
            apu_buffers
                .next()
                .expect("five APU stems are always returned")
        }))
    }

    /// Renders all enabled channel stems supported by this build in chip/channel order.
    pub fn render_window_all(
        &mut self,
        events: &[TimedAudioEvent],
        end: MasterTick,
    ) -> Result<Vec<ChannelBuffer>, RenderError> {
        check_event_window(events, self.end, end).map_err(RenderError::EventOrder)?;
        let (end_frame, _) = self.position(end)?;
        self.frame_tick(end_frame)?;
        if end_frame < self.frames {
            return Err(RenderError::TimelineOverflow);
        }
        for event in events {
            validate_event(event)?;
            if event.channel.chip == ChipId::Apu {
                validate_generator_state(event, self.clock)?;
            }
            #[cfg(feature = "vrc6")]
            if event.channel.chip == ChipId::Vrc6 {
                Vrc6Renderer::validate_generator_state(event, self.clock)?;
            }
        }
        let frame_count =
            usize::try_from(end_frame - self.frames).map_err(|_| RenderError::TimelineOverflow)?;
        let mut output: Vec<ChannelBuffer> = (0..5)
            .map(|index| ChannelBuffer {
                channel: ChannelId::new(ChipId::Apu, index as u8),
                samples: Vec::with_capacity(frame_count),
            })
            .collect();
        #[cfg(feature = "vrc6")]
        output.extend((0..3).map(|index| ChannelBuffer {
            channel: ChannelId::new(ChipId::Vrc6, index),
            samples: Vec::with_capacity(frame_count),
        }));

        let mut sample_ticks = FrameTickCursor::new(self.frames, self.clock, self.rate)?;
        let mut event_index = 0;
        while self.frames < end_frame {
            while event_index < events.len() {
                let (event_frame, phase) = self.position(events[event_index].at)?;
                if event_frame > self.frames {
                    break;
                }
                self.apply(&events[event_index], phase)?;
                event_index += 1;
            }

            // Events in this sample interval have already been applied.
            let at = sample_ticks.next()?;
            let g = self.gains;
            let values = [
                (self.pulses[0].sample(at, self.clock, self.rate) * g.pulse) as f32,
                (self.pulses[1].sample(at, self.clock, self.rate) * g.pulse) as f32,
                (self.triangle.sample(at, self.clock, self.rate) * g.triangle) as f32,
                (self.noise.sample() * g.noise) as f32,
                (self.dmc.sample(at) * g.dmc) as f32,
            ];
            for (stem, value) in output.iter_mut().take(5).zip(values) {
                stem.samples.push(value);
            }
            #[cfg(feature = "vrc6")]
            for (stem, value) in output[5..]
                .iter_mut()
                .zip(self.vrc6.sample(at, self.clock, self.rate))
            {
                stem.samples.push(value as f32);
            }
            self.frames += 1;
        }

        while event_index < events.len() {
            let (_, phase) = self.position(events[event_index].at)?;
            self.apply(&events[event_index], phase)?;
            event_index += 1;
        }
        self.end = end;
        Ok(output)
    }

    /// Moves the timeline to `at` without rendering. VRC6 snapshots may include supplemental
    /// state events; APU pulse and triangle phase comes from `sequencers`.
    pub fn resync(
        &mut self,
        at: MasterTick,
        snapshots: &[TimedAudioEvent],
        sequencers: SequencerPositions,
    ) -> Result<(), RenderError> {
        let (frame, _) = self.position(at)?;
        for event in snapshots {
            validate_event(event)?;
            if event.at != at
                || (!matches!(event.payload, AudioEventPayload::Snapshot(_))
                    && event.channel.chip != ChipId::Vrc6)
            {
                return Err(RenderError::InvalidEvent {
                    channel: event.channel,
                });
            }
            if event.channel.chip == ChipId::Apu
                && matches!(event.payload, AudioEventPayload::Snapshot(_))
            {
                validate_generator_state(event, self.clock)?;
            }
            #[cfg(feature = "vrc6")]
            if event.channel.chip == ChipId::Vrc6 {
                Vrc6Renderer::validate_generator_state(event, self.clock)?;
            }
        }
        if sequencers.pulse.iter().any(|pulse| pulse.step >= 8) || sequencers.triangle.step >= 32 {
            return Err(RenderError::InvalidSequencerPosition);
        }
        for event in snapshots {
            self.apply(event, 0)?;
        }
        #[cfg(feature = "vrc6")]
        self.vrc6.resync_phase(at, self.clock);
        for (pulse, position) in self.pulses.iter_mut().zip(sequencers.pulse) {
            pulse.set_sequencer(position.step, position.step_cycles, at);
        }
        let triangle = sequencers.triangle;
        self.triangle
            .set_sequencer(triangle.step, triangle.step_cycles, at);
        self.end = at;
        self.frames = frame;
        Ok(())
    }

    fn position(&self, tick: MasterTick) -> Result<(u64, usize), RenderError> {
        let rate_scale = u64::from(self.rate)
            .checked_mul(self.clock.master_hz.den())
            .ok_or(RenderError::TimelineOverflow)?;
        let denominator = self.clock.master_hz.num();
        if let Some(numerator) = tick.0.checked_mul(rate_scale) {
            let frame = numerator / denominator;
            let remainder = numerator % denominator;
            let phase = remainder.checked_mul(NOISE_PHASES as u64).map_or_else(
                || (u128::from(remainder) * NOISE_PHASES as u128 / u128::from(denominator)) as u64,
                |phase| phase / denominator,
            );
            return Ok((frame, phase as usize));
        }
        let numerator = u128::from(tick.0) * u128::from(rate_scale);
        let denominator = u128::from(denominator);
        let frame =
            u64::try_from(numerator / denominator).map_err(|_| RenderError::TimelineOverflow)?;
        let phase = (numerator % denominator) * NOISE_PHASES as u128 / denominator;
        Ok((frame, phase as usize))
    }

    fn frame_tick(&self, frame: u64) -> Result<MasterTick, RenderError> {
        let denominator = self
            .clock
            .master_hz
            .den()
            .checked_mul(u64::from(self.rate))
            .ok_or(RenderError::TimelineOverflow)?;
        if let Some(numerator) = frame.checked_mul(self.clock.master_hz.num()) {
            return Ok(MasterTick(numerator / denominator));
        }
        let numerator = u128::from(frame) * u128::from(self.clock.master_hz.num());
        let denominator = u128::from(denominator);
        let tick =
            u64::try_from(numerator / denominator).map_err(|_| RenderError::TimelineOverflow)?;
        Ok(MasterTick(tick))
    }

    fn apply(&mut self, event: &TimedAudioEvent, phase: usize) -> Result<(), RenderError> {
        #[cfg(feature = "vrc6")]
        if event.channel.chip == ChipId::Vrc6 {
            return self.vrc6.apply(event, phase, self.clock);
        }
        let index = usize::from(event.channel.index);
        match event.payload {
            AudioEventPayload::Snapshot(snapshot) => {
                self.apply_snapshot(index, snapshot, event.at);
            }
            AudioEventPayload::Period(period) => match index {
                0 | 1 => self.pulses[index].set_period(period, event.at, self.clock),
                2 => self.triangle.set_period(period, event.at, self.clock),
                4 => self.dmc.set_period(period, event.at, self.clock),
                _ => {}
            },
            AudioEventPayload::Volume(volume) => match index {
                0 | 1 => self.pulses[index].set_volume(volume),
                3 => self.noise.set_volume(volume, phase),
                _ => {}
            },
            AudioEventPayload::Gate(gate) => match index {
                0 | 1 => self.pulses[index].set_gate(gate),
                2 => self.triangle.set_gate(gate, event.at, self.clock),
                3 => self.noise.set_gate(gate, phase),
                // Disabling DMC playback does not clear its DAC latch.
                4 => {}
                _ => unreachable!("event channel was validated"),
            },
            AudioEventPayload::PhaseReset => {
                self.pulses[index].set_phase_reset(event.at);
            }
            AudioEventPayload::Shape(ShapeEvent::Duty(duty)) => {
                self.pulses[index].set_duty(duty);
            }
            AudioEventPayload::Shape(ShapeEvent::NoiseMode { .. }) => {}
            AudioEventPayload::Shape(_) | AudioEventPayload::Chip(_) => {
                return Err(RenderError::InvalidEvent {
                    channel: event.channel,
                });
            }
            AudioEventPayload::DacLevel(level) => match index {
                // Pulse shape, pitch and amplitude come from semantic events, not DAC levels.
                0 | 1 => {}
                2 => self.triangle.set_level(level as u8, event.at, self.clock),
                3 => self.noise.set_bit(level != 0, phase),
                4 => self.dmc.set_level(level as u8, event.at),
                _ => unreachable!("event channel was validated"),
            },
            _ => {
                return Err(RenderError::InvalidEvent {
                    channel: event.channel,
                });
            }
        }
        update_generator_state(&mut self.generator_states, event, self.clock)?;
        Ok(())
    }

    fn apply_snapshot(&mut self, index: usize, snapshot: ChannelSnapshot, at: MasterTick) {
        match index {
            0 | 1 => {
                let duty = match snapshot.shape {
                    Some(ShapeEvent::Duty(duty)) => duty,
                    _ => 0,
                };
                self.pulses[index].set_snapshot(
                    snapshot.period,
                    snapshot.volume,
                    snapshot.gate,
                    duty,
                    at,
                );
            }
            2 => self.triangle.set_snapshot(
                snapshot.period,
                snapshot.dac_level as u8,
                snapshot.gate,
                at,
            ),
            3 => self
                .noise
                .set_snapshot(snapshot.dac_level != 0, snapshot.volume, snapshot.gate),
            4 => self
                .dmc
                .set_snapshot(snapshot.dac_level as u8, snapshot.period, at, self.clock),
            _ => unreachable!("snapshot channel was validated"),
        }
    }
}

struct FrameTickCursor {
    tick: u64,
    step: u64,
    remainder: u64,
    remainder_accumulator: u64,
    denominator: u64,
}

impl FrameTickCursor {
    fn new(frame: u64, clock: ClockProfile, rate: u32) -> Result<Self, RenderError> {
        let denominator = clock
            .master_hz
            .den()
            .checked_mul(u64::from(rate))
            .ok_or(RenderError::TimelineOverflow)?;
        let numerator = clock.master_hz.num();
        let position = u128::from(frame) * u128::from(numerator);
        let tick = u64::try_from(position / u128::from(denominator))
            .map_err(|_| RenderError::TimelineOverflow)?;
        Ok(Self {
            tick,
            step: numerator / denominator,
            remainder: numerator % denominator,
            remainder_accumulator: (position % u128::from(denominator)) as u64,
            denominator,
        })
    }

    fn next(&mut self) -> Result<MasterTick, RenderError> {
        self.tick = self
            .tick
            .checked_add(self.step)
            .ok_or(RenderError::TimelineOverflow)?;
        let carry_threshold = self.denominator - self.remainder;
        if self.remainder > 0 && self.remainder_accumulator >= carry_threshold {
            self.remainder_accumulator -= carry_threshold;
            self.tick = self
                .tick
                .checked_add(1)
                .ok_or(RenderError::TimelineOverflow)?;
        } else {
            self.remainder_accumulator += self.remainder;
        }
        Ok(MasterTick(self.tick))
    }
}

fn validate_generator_state(
    event: &TimedAudioEvent,
    clock: ClockProfile,
) -> Result<(), RenderError> {
    let index = usize::from(event.channel.index);
    match event.payload {
        AudioEventPayload::Snapshot(snapshot) => {
            frequency(clock, index, snapshot.period)?;
        }
        AudioEventPayload::Period(period) => {
            frequency(clock, index, period)?;
        }
        _ => {}
    }
    Ok(())
}

fn update_generator_state(
    states: &mut [ApuGeneratorState; 5],
    event: &TimedAudioEvent,
    clock: ClockProfile,
) -> Result<(), RenderError> {
    let index = usize::from(event.channel.index);
    let state = &mut states[index];
    match event.payload {
        AudioEventPayload::Snapshot(snapshot) => {
            state.frequency = frequency(clock, index, snapshot.period)?;
            state.volume_step = if index == 2 || index == 4 {
                snapshot.dac_level
            } else {
                u16::from(snapshot.volume)
            };
            state.gate = snapshot.gate;
            state.onset = snapshot.gate.then_some(event.at);
        }
        AudioEventPayload::Period(period) => {
            state.frequency = frequency(clock, index, period)?;
        }
        AudioEventPayload::Volume(volume) if index == 0 || index == 1 || index == 3 => {
            state.volume_step = u16::from(volume);
        }
        AudioEventPayload::DacLevel(level) if index == 2 || index == 4 => {
            state.volume_step = level;
        }
        AudioEventPayload::Gate(gate) => {
            if gate && !state.gate {
                state.onset = Some(event.at);
            }
            state.gate = gate;
        }
        AudioEventPayload::PhaseReset if index == 0 || index == 1 => {
            state.onset = Some(event.at);
        }
        _ => {}
    }
    Ok(())
}

fn frequency(clock: ClockProfile, index: usize, period: u32) -> Result<Option<Ratio>, RenderError> {
    let divisor = match index {
        0 | 1 => 16_u64,
        2 => 32,
        3 | 4 => 1,
        _ => unreachable!("event channel was validated"),
    };
    let cpu = clock.cpu_hz();
    let denominator = cpu
        .den()
        .checked_mul(divisor)
        .and_then(|den| den.checked_mul(u64::from(period) + 1))
        .ok_or(RenderError::InvalidGeneratorState)?;
    Ratio::new(cpu.num(), denominator)
        .map(Some)
        .map_err(|_| RenderError::InvalidGeneratorState)
}

fn validate_event(event: &TimedAudioEvent) -> Result<(), RenderError> {
    #[cfg(feature = "vrc6")]
    if event.channel.chip == ChipId::Vrc6 {
        return Vrc6Renderer::validate(event);
    }
    let index = usize::from(event.channel.index);
    if event.channel.chip != ChipId::Apu || index >= 5 {
        return Err(RenderError::UnsupportedChannel(event.channel));
    }
    let max_level = if index == 4 { 127 } else { 15 };
    match event.payload {
        AudioEventPayload::Snapshot(snapshot) => {
            if snapshot.dac_level > max_level {
                return Err(RenderError::InvalidLevel {
                    channel: event.channel,
                    level: snapshot.dac_level,
                });
            }
            if snapshot.volume > 15 {
                return Err(RenderError::InvalidVolume {
                    channel: event.channel,
                    volume: snapshot.volume,
                });
            }
            match snapshot.shape {
                Some(ShapeEvent::Duty(duty)) if index < 2 && duty >= 4 => {
                    return Err(RenderError::InvalidDuty {
                        channel: event.channel,
                        duty,
                    });
                }
                Some(ShapeEvent::Duty(_)) if index < 2 => {}
                Some(ShapeEvent::NoiseMode { .. }) if index == 3 => {}
                None if index == 2 || index == 4 => {}
                _ if index < 2 && snapshot.shape.is_none() => {}
                _ => {
                    return Err(RenderError::InvalidEvent {
                        channel: event.channel,
                    })
                }
            }
        }
        AudioEventPayload::DacLevel(level) if level > max_level => {
            return Err(RenderError::InvalidLevel {
                channel: event.channel,
                level,
            });
        }
        AudioEventPayload::Volume(volume) if (index == 0 || index == 1 || index == 3) => {
            if volume > 15 {
                return Err(RenderError::InvalidVolume {
                    channel: event.channel,
                    volume,
                });
            }
        }
        AudioEventPayload::Volume(_) if index != 0 && index != 1 && index != 3 => {
            return Err(RenderError::InvalidEvent {
                channel: event.channel,
            });
        }
        AudioEventPayload::PhaseReset if index >= 2 => {
            return Err(RenderError::InvalidEvent {
                channel: event.channel,
            });
        }
        AudioEventPayload::PhaseReset => {}
        AudioEventPayload::Shape(ShapeEvent::Duty(duty)) if index < 2 => {
            if duty >= 4 {
                return Err(RenderError::InvalidDuty {
                    channel: event.channel,
                    duty,
                });
            }
        }
        AudioEventPayload::Shape(ShapeEvent::NoiseMode { .. }) if index == 3 => {}
        AudioEventPayload::Shape(_) | AudioEventPayload::Chip(_) => {
            return Err(RenderError::InvalidEvent {
                channel: event.channel,
            });
        }
        AudioEventPayload::DacLevel(_)
        | AudioEventPayload::Period(_)
        | AudioEventPayload::Gate(_) => {}
        _ => {
            return Err(RenderError::InvalidEvent {
                channel: event.channel,
            })
        }
    }
    Ok(())
}
