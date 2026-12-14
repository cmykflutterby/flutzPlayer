use nes_hardware::{
    check_event_window, ApuGeneratorState, AudioEventPayload, ChipId, ClockProfile, MasterTick,
    Ratio, TimedAudioEvent,
};

#[cfg(feature = "vrc6")]
use crate::chips::vrc6::Vrc6Mixer;
use crate::{ApuLevels, ApuMixer, BoardFilter, BoardProfile, ChannelControl, RenderError};
#[cfg(feature = "vrc6")]
use nes_hardware::Vrc6GeneratorState;
#[cfg(feature = "vrc6")]
use nes_render_common::vrc6_mixe_gain;
use nes_render_common::{StepSynth, KERNEL_PHASES};

/// Streaming base-APU renderer. Each call consumes a contiguous `[previous_end, end)` window.
/// Output is appended as mono f32; sample timing uses exact integer master-clock ratios.
/// Reconstruction adds 15.5 device samples of nominal latency, never changing hardware time.
#[derive(Clone, Debug)]
pub struct AuthenticRenderer {
    clock: ClockProfile,
    rate: u32,
    end: MasterTick,
    frames: u64,
    mixer: ApuMixer,
    #[cfg(feature = "vrc6")]
    vrc6: Vrc6Mixer,
    synth: StepSynth,
    filter: BoardFilter,
    generator_states: [ApuGeneratorState; 5],
}

impl AuthenticRenderer {
    pub fn new(
        clock: ClockProfile,
        sample_rate: u32,
        board: BoardProfile,
    ) -> Result<Self, RenderError> {
        Self::with_controls(clock, sample_rate, board, [ChannelControl::default(); 5])
    }

    pub fn with_controls(
        clock: ClockProfile,
        sample_rate: u32,
        board: BoardProfile,
        controls: [ChannelControl; 5],
    ) -> Result<Self, RenderError> {
        Ok(Self {
            clock,
            rate: sample_rate,
            end: MasterTick::ZERO,
            frames: 0,
            mixer: ApuMixer::with_controls(controls),
            #[cfg(feature = "vrc6")]
            vrc6: Vrc6Mixer::default(),
            synth: StepSynth::default(),
            filter: BoardFilter::new(board, sample_rate)?,
            generator_states: [ApuGeneratorState::default(); 5],
        })
    }

    pub fn frames_rendered(&self) -> u64 {
        self.frames
    }

    pub fn pre_filter_mix(&self) -> f64 {
        self.mix_output()
    }

    /// Applies user channel controls at the current renderer boundary.
    pub fn set_channel_controls(
        &mut self,
        controls: [ChannelControl; 5],
    ) -> Result<(), RenderError> {
        let before = self.mixer.output();
        self.mixer.set_channel_controls(controls);
        self.add_mix_step(before)?;
        Ok(())
    }

    /// Applies the NSFe `mixe` gains for the pulse and TND DAC groups.
    pub fn set_mixe_gains(&mut self, pulse: f64, tnd: f64) -> Result<(), RenderError> {
        let before = self.mix_output();
        self.mixer.set_mixe_gains(pulse, tnd)?;
        self.add_mix_step(before)?;
        Ok(())
    }

    #[cfg(feature = "vrc6")]
    pub fn set_vrc6_mixe_millibels(&mut self, millibels: i16) -> Result<(), RenderError> {
        let before = self.mix_output();
        self.vrc6.set_gain(vrc6_mixe_gain(millibels))?;
        self.add_mix_step(before)?;
        Ok(())
    }

    /// Applies user controls to VRC6 pulse 1, pulse 2 and saw at the current renderer boundary.
    /// Solo acts within these three channels; callers that solo across chips resolve it to mute.
    #[cfg(feature = "vrc6")]
    pub fn set_vrc6_channel_controls(
        &mut self,
        controls: [ChannelControl; 3],
    ) -> Result<(), RenderError> {
        let before = self.mix_output();
        self.vrc6.set_channel_controls(controls);
        self.add_mix_step(before)?;
        Ok(())
    }

    /// Changes the board filter without changing the reconstructed APU state or timeline.
    pub fn set_board_profile(&mut self, board: BoardProfile) -> Result<(), RenderError> {
        let mut filter = BoardFilter::new(board, self.rate)?;
        filter.settle(self.mixer.output());
        self.filter = filter;
        Ok(())
    }

    fn add_mix_step(&mut self, before: f64) -> Result<(), RenderError> {
        let after = self.mix_output();
        let (_, phase) = self.position(self.end)?;
        self.synth.add_step(phase, after - before);
        Ok(())
    }

    fn mix_output(&self) -> f64 {
        let output = self.mixer.output();
        #[cfg(feature = "vrc6")]
        {
            output + self.vrc6.output()
        }
        #[cfg(not(feature = "vrc6"))]
        {
            output
        }
    }

    /// Current semantic state for pulse 1, pulse 2, triangle, noise and DMC.
    pub fn generator_states(&self) -> &[ApuGeneratorState; 5] {
        &self.generator_states
    }

    #[cfg(feature = "vrc6")]
    pub fn vrc6_generator_states(&self) -> &[Vrc6GeneratorState; 3] {
        self.vrc6.generator_states()
    }

    /// Frame and kernel phase of `tick`. The u64 path gives the same integers as the u128 path
    /// and is used whenever the product fits, avoiding 128-bit division per event.
    fn position(&self, tick: MasterTick) -> Result<(u64, f64), RenderError> {
        let denominator = self.clock.master_hz.num();
        let (frame, remainder) = match tick
            .0
            .checked_mul(u64::from(self.rate))
            .and_then(|value| value.checked_mul(self.clock.master_hz.den()))
        {
            Some(numerator) => (numerator / denominator, numerator % denominator),
            None => {
                let numerator = u128::from(tick.0)
                    .checked_mul(u128::from(self.rate))
                    .and_then(|value| value.checked_mul(u128::from(self.clock.master_hz.den())))
                    .ok_or(RenderError::TimelineOverflow)?;
                let denominator = u128::from(denominator);
                (
                    u64::try_from(numerator / denominator)
                        .map_err(|_| RenderError::TimelineOverflow)?,
                    (numerator % denominator) as u64,
                )
            }
        };
        let phase = remainder as f64 * KERNEL_PHASES as f64 / denominator as f64;
        Ok((frame, phase))
    }

    fn emit_until(&mut self, frame: u64, output: &mut Vec<f32>) {
        while self.frames < frame {
            output.push(self.filter.process(self.synth.next()) as f32);
            self.frames += 1;
        }
    }

    /// Moves the timeline to `at` without rendering, e.g. after a seek. VRC6 snapshots may include
    /// supplemental state events. Reconstruction and the board filter settle at the snapshot mix
    /// level, so the next window starts without a step transient.
    pub fn resync(
        &mut self,
        at: MasterTick,
        snapshots: &[TimedAudioEvent],
    ) -> Result<(), RenderError> {
        let (frame, _) = self.position(at)?;
        for event in snapshots {
            validate_event(event)?;
            if event.at != at
                || (!matches!(event.payload, AudioEventPayload::Snapshot(_))
                    && event.channel.chip != ChipId::Vrc6)
            {
                return Err(RenderError::UnsupportedEvent(event.channel));
            }
            if event.channel.chip == ChipId::Apu
                && matches!(event.payload, AudioEventPayload::Snapshot(_))
            {
                validate_generator_state(event, self.clock)?;
            }
        }
        for event in snapshots {
            self.consume_event(event)?;
        }
        let level = self.mix_output();
        self.synth.settle(level);
        self.filter.settle(level);
        self.end = at;
        self.frames = frame;
        Ok(())
    }

    /// Validates the complete window before mutating state or appending output.
    /// Unsupported expansion channels return an error rather than rendering silent audio.
    pub fn render_window(
        &mut self,
        events: &[TimedAudioEvent],
        end: MasterTick,
        output: &mut Vec<f32>,
    ) -> Result<(), RenderError> {
        check_event_window(events, self.end, end).map_err(RenderError::EventOrder)?;
        // Events lie within [self.end, end), so if `end` converts, every event time does too.
        let (end_frame, _) = self.position(end)?;
        for event in events {
            validate_event(event)?;
            if event.channel.chip == ChipId::Apu {
                validate_generator_state(event, self.clock)?;
            }
        }
        for event in events {
            let (frame, phase) = self.position(event.at)?;
            self.emit_until(frame, output);
            let before = self.mix_output();
            self.consume_event(event)?;
            let after = self.mix_output();
            if after != before {
                self.synth.add_step(phase, after - before);
            }
        }
        self.emit_until(end_frame, output);
        self.end = end;
        Ok(())
    }

    fn consume_event(&mut self, event: &TimedAudioEvent) -> Result<(), RenderError> {
        match event.channel.chip {
            ChipId::Apu => {
                self.mixer.consume(event)?;
                update_generator_state(&mut self.generator_states, event, self.clock)?;
                Ok(())
            }
            #[cfg(feature = "vrc6")]
            ChipId::Vrc6 => self.vrc6.consume(event, self.clock),
            _ => Err(RenderError::UnsupportedChannel(event.channel)),
        }
    }
}

fn validate_event(event: &TimedAudioEvent) -> Result<(), RenderError> {
    match event.channel.chip {
        ChipId::Apu => ApuLevels::validate(event),
        #[cfg(feature = "vrc6")]
        ChipId::Vrc6 => Vrc6Mixer::validate(event),
        _ => Err(RenderError::UnsupportedChannel(event.channel)),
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
