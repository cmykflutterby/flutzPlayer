use std::sync::Arc;

use crate::RingBufferConfig;

pub type AudioThreadBinder = Arc<dyn Fn() -> Box<dyn Send> + Send + Sync>;

#[derive(Clone, Default)]
pub struct AudioMemoryHooks {
    pub producer: Option<AudioThreadBinder>,
    pub callback: Option<AudioThreadBinder>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct AudioDeviceConfig {
    pub sample_rate: u32,
    pub channels: u16,
    pub internal_block_frames: u16,
    pub ring_buffer: RingBufferConfig,
}

impl Default for AudioDeviceConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            internal_block_frames: 512,
            ring_buffer: RingBufferConfig::default(),
        }
    }
}

/// One output format a playback device reports (its native or shared-mode mix format).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct AudioDeviceFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Picks the format an output session runs at for its whole lifetime: the most channels first,
/// then the highest rate among those, so a high-rate mono format never wins over a lower-rate
/// stereo or surround one. Formats with no rate or no channels are ignored.
pub fn select_session_format(candidates: &[AudioDeviceFormat]) -> Option<AudioDeviceFormat> {
    candidates
        .iter()
        .copied()
        .filter(|format| format.sample_rate > 0 && format.channels > 0)
        .max_by_key(|format| (format.channels, format.sample_rate))
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub enum AudioDeviceState {
    #[default]
    Closed,
    Open,
    Running,
}
