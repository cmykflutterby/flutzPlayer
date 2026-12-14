use nes_hardware::{AudioEventPayload, ChipId, TimedAudioEvent};
use nes_hardware::{ClockProfile, Ratio, Vrc6GeneratorState};
use nes_render_common::vrc6_mixe_gain;

use crate::{ChannelControl, RenderError};

/// VRC6 DAC sum. User controls act on each channel's level before the linear sum, like the
/// APU mixer's controls act before its nonlinear formula.
#[derive(Clone, Debug)]
pub(crate) struct Vrc6Mixer {
    levels: [u16; 3],
    controls: [ChannelControl; 3],
    gain: f64,
    output: f64,
    generator_states: [Vrc6GeneratorState; 3],
}

impl Default for Vrc6Mixer {
    fn default() -> Self {
        Self {
            levels: [0; 3],
            controls: [ChannelControl::default(); 3],
            gain: vrc6_mixe_gain(0),
            output: 0.0,
            generator_states: [Vrc6GeneratorState::default(); 3],
        }
    }
}

impl Vrc6Mixer {
    pub(crate) fn set_channel_controls(&mut self, controls: [ChannelControl; 3]) {
        self.controls = controls;
        self.refresh();
    }

    pub(crate) fn set_gain(&mut self, gain: f64) -> Result<(), RenderError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(RenderError::InvalidMixGain);
        }
        self.gain = gain;
        self.refresh();
        Ok(())
    }

    pub(crate) fn validate(event: &TimedAudioEvent) -> Result<(), RenderError> {
        let index = usize::from(event.channel.index);
        if event.channel.chip != ChipId::Vrc6 || index >= 3 {
            return Err(RenderError::UnsupportedChannel(event.channel));
        }
        let level = match event.payload {
            AudioEventPayload::Snapshot(snapshot) => snapshot.dac_level,
            AudioEventPayload::DacLevel(level) => level,
            _ => return Ok(()),
        };
        let maximum = if index == 2 { 31 } else { 15 };
        if level > maximum {
            return Err(RenderError::InvalidLevel {
                channel: event.channel,
                level,
            });
        }
        Ok(())
    }

    pub(crate) fn consume(
        &mut self,
        event: &TimedAudioEvent,
        clock: ClockProfile,
    ) -> Result<(), RenderError> {
        Self::validate(event)?;
        let index = usize::from(event.channel.index);
        let level = match event.payload {
            AudioEventPayload::Snapshot(snapshot) => Some(snapshot.dac_level),
            AudioEventPayload::DacLevel(level) => Some(level),
            _ => None,
        };
        if let Some(level) = level.filter(|&level| level != self.levels[index]) {
            self.levels[index] = level;
            self.refresh();
        }
        update_generator_state(&mut self.generator_states, event, clock)?;
        Ok(())
    }

    pub(crate) fn generator_states(&self) -> &[Vrc6GeneratorState; 3] {
        &self.generator_states
    }

    pub(crate) fn output(&self) -> f64 {
        self.output
    }

    fn refresh(&mut self) {
        let any_solo = self.controls.iter().any(ChannelControl::solo);
        self.output = self
            .levels
            .iter()
            .zip(&self.controls)
            .map(|(&level, control)| f64::from(level) * control.gain(any_solo))
            .sum::<f64>()
            * self.gain;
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
