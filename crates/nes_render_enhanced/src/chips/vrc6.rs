use nes_hardware::{
    AudioEventPayload, ChipEvent, ChipId, ClockProfile, MasterTick, Ratio, ShapeEvent,
    TimedAudioEvent, Vrc6GeneratorState,
};
use nes_render_common::{vrc6_mixe_gain, StepSynth};

use crate::{
    wavetables::{harmonic_limit, pulse_table, WaveTable},
    RenderError,
};
#[derive(Clone, Debug)]
pub(crate) struct Vrc6Renderer {
    pulses: [Pulse; 2],
    saw: Saw,
    generator_states: [Vrc6GeneratorState; 3],
    gain: f64,
}

impl Default for Vrc6Renderer {
    fn default() -> Self {
        Self {
            pulses: std::array::from_fn(|_| Pulse::default()),
            saw: Saw::default(),
            generator_states: [Vrc6GeneratorState::default(); 3],
            gain: vrc6_mixe_gain(0),
        }
    }
}

impl Vrc6Renderer {
    pub(crate) fn set_mixe_millibels(&mut self, millibels: i16) {
        self.gain = vrc6_mixe_gain(millibels);
    }

    pub(crate) fn full_scale_peak(&self) -> f64 {
        61.0 * self.gain
    }

    pub(crate) fn channel_full_scale(&self, index: u8) -> Option<f64> {
        match index {
            0 | 1 => Some(15.0 * self.gain),
            2 => Some(31.0 * self.gain),
            _ => None,
        }
    }

    pub(crate) fn validate(event: &TimedAudioEvent) -> Result<(), RenderError> {
        let index = usize::from(event.channel.index);
        if event.channel.chip != ChipId::Vrc6 || index >= 3 {
            return Err(RenderError::UnsupportedChannel(event.channel));
        }
        let max_level = if index == 2 { 31 } else { 15 };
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
                match (index, snapshot.shape) {
                    (0 | 1, Some(ShapeEvent::Duty(duty))) if duty < 8 => {}
                    (0 | 1, None) | (2, None) => {}
                    _ => return Err(invalid_event(event)),
                }
            }
            AudioEventPayload::DacLevel(level) if level > max_level => {
                return Err(RenderError::InvalidLevel {
                    channel: event.channel,
                    level,
                });
            }
            AudioEventPayload::Volume(volume) if index < 2 && volume <= 15 => {}
            AudioEventPayload::Shape(ShapeEvent::Duty(duty)) if index < 2 && duty < 8 => {}
            AudioEventPayload::Shape(ShapeEvent::DigitizedMode(_)) if index < 2 => {}
            AudioEventPayload::Chip(ChipEvent::Vrc6(_))
            | AudioEventPayload::DacLevel(_)
            | AudioEventPayload::Period(_)
            | AudioEventPayload::Gate(_)
            | AudioEventPayload::PhaseReset => {}
            _ => return Err(invalid_event(event)),
        }
        Ok(())
    }

    pub(crate) fn validate_generator_state(
        event: &TimedAudioEvent,
        clock: ClockProfile,
    ) -> Result<(), RenderError> {
        let index = usize::from(event.channel.index);
        match event.payload {
            AudioEventPayload::Snapshot(snapshot) => {
                vrc6_frequency(clock, index, snapshot.period)?;
            }
            AudioEventPayload::Period(period) => {
                vrc6_frequency(clock, index, period)?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn apply(
        &mut self,
        event: &TimedAudioEvent,
        phase: usize,
        clock: ClockProfile,
    ) -> Result<(), RenderError> {
        let index = usize::from(event.channel.index);
        if index < 2 {
            self.pulses[index].apply(event, clock);
        } else {
            self.saw.apply(event, phase as f64, clock);
        }
        update_generator_state(&mut self.generator_states, event, clock)?;
        Ok(())
    }

    pub(crate) fn resync_phase(&mut self, at: MasterTick, clock: ClockProfile) {
        for pulse in &mut self.pulses {
            pulse.set_sequencer(at);
        }
        self.saw.set_sequencer(at, clock);
    }

    pub(crate) fn sample(
        &mut self,
        at: MasterTick,
        clock: ClockProfile,
        sample_rate: u32,
    ) -> [f64; 3] {
        [
            self.pulses[0].sample(at, clock, sample_rate) * self.gain,
            self.pulses[1].sample(at, clock, sample_rate) * self.gain,
            self.saw.sample(at) * self.gain,
        ]
    }

    pub(crate) fn generator_states(&self) -> &[Vrc6GeneratorState; 3] {
        &self.generator_states
    }
}

fn invalid_event(event: &TimedAudioEvent) -> RenderError {
    RenderError::InvalidEvent {
        channel: event.channel,
    }
}

#[derive(Clone, Debug)]
struct Pulse {
    period: u32,
    volume: u8,
    duty: u8,
    digitized: bool,
    gate: bool,
    halted: bool,
    phase: f64,
    phase_at: MasterTick,
    phase_scale: f64,
    sequencer_step: u8,
    divider_timer: u16,
    /// Band-limited table for the current duty and period; `None` after either changes.
    wave_table: Option<WaveTable>,
}

impl Default for Pulse {
    fn default() -> Self {
        Self {
            period: 0,
            volume: 0,
            duty: 0,
            digitized: false,
            gate: false,
            halted: false,
            phase: 0.0,
            phase_at: MasterTick::ZERO,
            phase_scale: 0.0,
            sequencer_step: 0,
            divider_timer: 1,
            wave_table: None,
        }
    }
}

impl Pulse {
    fn apply(&mut self, event: &TimedAudioEvent, clock: ClockProfile) {
        let at = event.at;
        match event.payload {
            AudioEventPayload::Snapshot(snapshot) => {
                self.period = snapshot.period;
                self.volume = snapshot.volume;
                self.gate = snapshot.gate;
                if let Some(ShapeEvent::Duty(duty)) = snapshot.shape {
                    self.set_duty(duty);
                }
                self.phase = 0.0;
                self.phase_at = at;
                self.update_phase_scale(clock);
                self.wave_table = None;
            }
            AudioEventPayload::Period(period) => self.set_period(period, at, clock),
            AudioEventPayload::Volume(volume) => self.volume = volume,
            AudioEventPayload::Gate(gate) => self.gate = gate,
            AudioEventPayload::PhaseReset => {
                self.phase = 0.0;
                self.phase_at = at;
            }
            AudioEventPayload::Shape(ShapeEvent::Duty(duty)) => self.set_duty(duty),
            AudioEventPayload::Shape(ShapeEvent::DigitizedMode(digitized)) => {
                self.digitized = digitized;
            }
            AudioEventPayload::Chip(ChipEvent::Vrc6(event)) => match event {
                nes_hardware::vrc6::Vrc6Event::HaltAudio(halted) => self.set_halted(halted, at),
                nes_hardware::vrc6::Vrc6Event::SequencerStep(step) => {
                    self.sequencer_step = step;
                }
                nes_hardware::vrc6::Vrc6Event::DividerTimer(timer) => {
                    self.divider_timer = timer;
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn set_duty(&mut self, duty: u8) {
        if self.duty != duty {
            self.duty = duty;
            self.wave_table = None;
        }
    }

    fn set_period(&mut self, period: u32, at: MasterTick, clock: ClockProfile) {
        self.phase = self.phase_at(at);
        self.phase_at = at;
        self.period = period;
        self.update_phase_scale(clock);
        self.wave_table = None;
    }

    fn update_phase_scale(&mut self, clock: ClockProfile) {
        let period_ticks = f64::from(clock.cpu_divisor) * 16.0 * (f64::from(self.period) + 1.0);
        self.phase_scale = 1.0 / period_ticks;
    }

    fn set_halted(&mut self, halted: bool, at: MasterTick) {
        self.phase = self.phase_at(at);
        self.phase_at = at;
        self.halted = halted;
    }

    fn set_sequencer(&mut self, at: MasterTick) {
        let step_length = self.period.saturating_add(1);
        let elapsed = step_length.saturating_sub(u32::from(self.divider_timer).min(step_length));
        self.phase = (f64::from(self.sequencer_step % 16)
            + f64::from(elapsed) / f64::from(step_length))
            / 16.0;
        self.phase_at = at;
    }

    fn sample(&mut self, at: MasterTick, clock: ClockProfile, sample_rate: u32) -> f64 {
        if !self.gate || self.volume == 0 {
            return 0.0;
        }
        if self.digitized {
            return f64::from(self.volume);
        }
        let phase = self.phase_at(at);
        let sixteenths = self.duty + 1;
        let table = *self.wave_table.get_or_insert_with(|| {
            pulse_table(
                sixteenths,
                harmonic_limit(clock, sample_rate, 16, self.period),
            )
        });
        // The table is centred on the middle of the high part, which starts at phase 0.
        let centre = f64::from(sixteenths) / 32.0;
        table.sample(phase - centre) * f64::from(self.volume)
    }

    fn phase_at(&self, at: MasterTick) -> f64 {
        if self.halted || !self.gate {
            return self.phase;
        }
        let elapsed = at.0.saturating_sub(self.phase_at.0) as f64;
        (self.phase + elapsed * self.phase_scale).fract()
    }
}

#[derive(Clone, Debug)]
struct Saw {
    period: u32,
    rate: u8,
    accumulator: u8,
    sequence_step: u8,
    divider_timer: u16,
    gate: bool,
    halted: bool,
    unwrapped_level: f64,
    level_at: MasterTick,
    slope: f64,
    slope_per_tick: f64,
    synth: StepSynth,
}

impl Default for Saw {
    fn default() -> Self {
        Self {
            period: 0,
            rate: 0,
            accumulator: 0,
            sequence_step: 0,
            divider_timer: 1,
            gate: false,
            halted: false,
            unwrapped_level: 0.0,
            level_at: MasterTick::ZERO,
            slope: 0.0,
            slope_per_tick: 0.0,
            synth: StepSynth::default(),
        }
    }
}

impl Saw {
    fn apply(&mut self, event: &TimedAudioEvent, phase: f64, clock: ClockProfile) {
        let at = event.at;
        match event.payload {
            AudioEventPayload::Snapshot(snapshot) => {
                self.period = snapshot.period;
                self.gate = snapshot.gate;
                self.accumulator = (snapshot.dac_level.min(31) as u8) << 3;
                self.unwrapped_level = f64::from(snapshot.dac_level);
                self.level_at = at;
                self.update_slope_scale(clock);
                self.synth.settle(0.0);
            }
            AudioEventPayload::Period(period) => self.set_period(period, at, clock),
            AudioEventPayload::Gate(gate) => self.set_gate(gate, at),
            AudioEventPayload::PhaseReset => self.reset(at, phase, clock),
            AudioEventPayload::Chip(ChipEvent::Vrc6(event)) => match event {
                nes_hardware::vrc6::Vrc6Event::SawAccumulatorRate(rate) => {
                    self.set_rate(rate, at, clock)
                }
                nes_hardware::vrc6::Vrc6Event::SawAccumulator(accumulator) => {
                    self.set_accumulator(accumulator, at, phase);
                }
                nes_hardware::vrc6::Vrc6Event::HaltAudio(halted) => self.set_halted(halted, at),
                nes_hardware::vrc6::Vrc6Event::SequencerStep(step) => {
                    self.set_step(step, at, clock);
                }
                nes_hardware::vrc6::Vrc6Event::DividerTimer(timer) => {
                    self.divider_timer = timer;
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn sample(&mut self, at: MasterTick) -> f64 {
        let baseline = if self.gate { self.level_at(at) } else { 0.0 };
        baseline + self.synth.next()
    }

    fn set_period(&mut self, period: u32, at: MasterTick, clock: ClockProfile) {
        self.reanchor(at);
        self.period = period;
        self.update_slope(at, clock);
    }

    fn set_rate(&mut self, rate: u8, at: MasterTick, clock: ClockProfile) {
        self.reanchor(at);
        self.rate = rate & 0x3f;
        self.update_slope(at, clock);
    }

    fn set_gate(&mut self, gate: bool, at: MasterTick) {
        if self.gate && !gate {
            self.synth.settle(0.0);
            self.unwrapped_level = 0.0;
            self.accumulator = 0;
        }
        self.gate = gate;
        self.level_at = at;
    }

    fn set_halted(&mut self, halted: bool, at: MasterTick) {
        self.reanchor(at);
        self.halted = halted;
    }

    /// A reset or wrap drops the smooth ramp to the new accumulator's exact level. Dropping by the
    /// floored DAC step instead would leave the ramp's fractional part behind on every cycle and
    /// build up DC. The band-limited step is then folded into the baseline, so neither the
    /// baseline nor the synth level grows while the gate stays on.
    fn set_accumulator(&mut self, accumulator: u8, at: MasterTick, phase: f64) {
        let before = self.level_at(at);
        let drops = self.sequence_step == 0 || accumulator < self.accumulator;
        self.accumulator = accumulator;
        self.level_at = at;
        if !drops {
            self.unwrapped_level = before;
            return;
        }
        let target = f64::from(accumulator) / 8.0;
        let delta = target - before;
        if delta != 0.0 {
            self.synth.add_step(phase, delta);
            self.synth.shift(-delta);
        }
        self.unwrapped_level = target;
    }

    fn reset(&mut self, at: MasterTick, phase: f64, clock: ClockProfile) {
        self.set_accumulator(0, at, phase);
        self.sequence_step = 0;
        self.update_slope(at, clock);
    }

    fn set_sequencer(&mut self, at: MasterTick, clock: ClockProfile) {
        let step_length = self.period.saturating_add(1);
        let elapsed_in_step =
            step_length.saturating_sub(u32::from(self.divider_timer).min(step_length));
        let elapsed_steps = if self.sequence_step == 0 || self.sequence_step.is_multiple_of(2) {
            u64::from(elapsed_in_step)
        } else {
            u64::from(step_length.saturating_add(elapsed_in_step))
        };
        let elapsed_ticks = elapsed_steps.saturating_mul(u64::from(clock.cpu_divisor));
        self.unwrapped_level = f64::from(self.accumulator >> 3);
        self.level_at = MasterTick(at.0.saturating_sub(elapsed_ticks));
        self.synth.settle(0.0);
        self.slope = if self.sequence_step <= 11 {
            f64::from(self.rate) / 8.0
        } else {
            0.0
        };
        self.update_slope_scale(clock);
    }

    fn set_step(&mut self, step: u8, at: MasterTick, clock: ClockProfile) {
        self.unwrapped_level = self.level_at(at);
        self.sequence_step = step;
        self.update_slope(at, clock);
    }

    fn reanchor(&mut self, at: MasterTick) {
        self.unwrapped_level = self.level_at(at);
        self.level_at = at;
    }

    fn level_at(&self, at: MasterTick) -> f64 {
        if self.halted || !self.gate {
            return self.unwrapped_level;
        }
        let elapsed = at.0.saturating_sub(self.level_at.0) as f64;
        self.unwrapped_level + self.slope_per_tick * elapsed
    }

    fn update_slope(&mut self, at: MasterTick, clock: ClockProfile) {
        if self.sequence_step <= 11 {
            self.slope = f64::from(self.rate) / 8.0;
        } else {
            self.slope = 0.0;
        }
        self.update_slope_scale(clock);
        self.level_at = at;
    }

    fn update_slope_scale(&mut self, clock: ClockProfile) {
        let duration = f64::from(clock.cpu_divisor) * 2.0 * (f64::from(self.period) + 1.0);
        self.slope_per_tick = self.slope / duration;
    }
}

fn update_generator_state(
    states: &mut [Vrc6GeneratorState; 3],
    event: &TimedAudioEvent,
    clock: ClockProfile,
) -> Result<(), RenderError> {
    let index = usize::from(event.channel.index);
    let state = &mut states[index];
    match event.payload {
        AudioEventPayload::Snapshot(snapshot) => {
            state.frequency = vrc6_frequency(clock, index, snapshot.period)?;
            state.volume_step = if index == 2 {
                snapshot.dac_level
            } else {
                u16::from(snapshot.volume)
            };
            state.gate = snapshot.gate;
            state.onset = snapshot.gate.then_some(event.at);
        }
        AudioEventPayload::Period(period) => {
            state.frequency = vrc6_frequency(clock, index, period)?;
        }
        AudioEventPayload::Volume(volume) if index < 2 => {
            state.volume_step = u16::from(volume);
        }
        AudioEventPayload::DacLevel(level) if index == 2 => state.volume_step = level,
        AudioEventPayload::Chip(ChipEvent::Vrc6(
            nes_hardware::vrc6::Vrc6Event::SawAccumulator(accumulator),
        )) if index == 2 => state.volume_step = u16::from(accumulator >> 3),
        AudioEventPayload::Gate(gate) => {
            if gate && !state.gate {
                state.onset = Some(event.at);
            }
            state.gate = gate;
        }
        AudioEventPayload::PhaseReset => state.onset = Some(event.at),
        _ => {}
    }
    Ok(())
}

fn vrc6_frequency(
    clock: ClockProfile,
    index: usize,
    period: u32,
) -> Result<Option<Ratio>, RenderError> {
    let divisor = if index < 2 { 16_u64 } else { 14 };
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
