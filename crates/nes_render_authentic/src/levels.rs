use nes_hardware::{AudioEventPayload, ChipId, TimedAudioEvent};

use crate::RenderError;

/// Pulse 1, pulse 2, triangle, noise and DMC, in hardware channel order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApuLevels([u16; 5]);

impl ApuLevels {
    pub fn values(self) -> [u16; 5] {
        self.0
    }

    pub fn validate(event: &TimedAudioEvent) -> Result<(), RenderError> {
        let index = usize::from(event.channel.index);
        if event.channel.chip != ChipId::Apu || index >= 5 {
            return Err(RenderError::UnsupportedChannel(event.channel));
        }
        let level = match event.payload {
            AudioEventPayload::Snapshot(snapshot) => snapshot.dac_level,
            AudioEventPayload::DacLevel(level) => level,
            _ => return Ok(()),
        };
        let maximum = if index == 4 { 127 } else { 15 };
        if level > maximum {
            return Err(RenderError::InvalidLevel {
                channel: event.channel,
                level,
            });
        }
        Ok(())
    }

    /// Semantic events do not change authentic DAC levels.
    pub fn consume(&mut self, event: &TimedAudioEvent) -> Result<(), RenderError> {
        Self::validate(event)?;
        let index = usize::from(event.channel.index);
        match event.payload {
            AudioEventPayload::Snapshot(snapshot) => self.0[index] = snapshot.dac_level,
            AudioEventPayload::DacLevel(level) => self.0[index] = level,
            _ => {}
        }
        Ok(())
    }
}
