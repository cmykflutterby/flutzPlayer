use nes_hardware::{AudioEventPayload, ChannelId, ChannelSnapshot, TimedAudioEvent};

/// Decoded state of one sound channel, tracked from the machine's audio events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelState {
    pub channel: ChannelId,
    pub snapshot: ChannelSnapshot,
}

/// Replaces every state with the defaults, then applies `events`.
pub(crate) fn reset_channel_states(states: &mut [ChannelState], events: &[TimedAudioEvent]) {
    for state in states.iter_mut() {
        state.snapshot = ChannelSnapshot::default();
    }
    apply_channel_events(states, events);
}

/// Applies each event to the state of its channel; events for untracked channels are ignored.
pub(crate) fn apply_channel_events(states: &mut [ChannelState], events: &[TimedAudioEvent]) {
    for event in events {
        let Some(state) = states
            .iter_mut()
            .find(|state| state.channel == event.channel)
        else {
            continue;
        };
        let snapshot = &mut state.snapshot;
        match event.payload {
            AudioEventPayload::Snapshot(next) => *snapshot = next,
            AudioEventPayload::DacLevel(level) => snapshot.dac_level = level,
            AudioEventPayload::Period(period) => snapshot.period = period,
            AudioEventPayload::Volume(volume) => snapshot.volume = volume,
            AudioEventPayload::Gate(gate) => snapshot.gate = gate,
            AudioEventPayload::Shape(shape) => snapshot.shape = Some(shape),
            _ => {}
        }
    }
}
