//! Plain-data APU state for hosts that store or transfer it in their own format.
//!
//! [`Apu::snapshot`](crate::Apu::snapshot) fills these structs and
//! [`Apu::restore_snapshot`](crate::Apu::restore_snapshot) applies them. Region tables and the
//! pulse-1 sweep quirk come from the clock profile the APU was created with, so they are not
//! part of the snapshot. Fields are the model's internal counters; their meaning can change
//! between crate versions, so a stored snapshot should carry the host's own version stamp.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct EnvelopeSnapshot {
    pub start: bool,
    pub constant_volume: bool,
    pub divider: u8,
    pub decay_level: u8,
    pub volume: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LengthSnapshot {
    pub enabled: bool,
    pub halt: bool,
    pub pending_halt: bool,
    pub counter: u8,
    pub pending_reload: u8,
    pub counter_at_load: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SweepSnapshot {
    pub enabled: bool,
    pub negate: bool,
    pub divider_period: u8,
    pub shift: u8,
    pub reload: bool,
    pub divider: u8,
    pub target: u16,
}

/// Values the APU last published as audio events for a channel. Restoring them keeps the
/// event stream after a restore identical to the original run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PublishedSnapshot {
    pub duty: u8,
    pub period: u16,
    pub volume: u8,
    pub gate: bool,
    pub short_mode: bool,
    pub level: u8,
    pub phase_reset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PulseSnapshot {
    pub duty: u8,
    pub sequence_position: u8,
    pub period: u16,
    pub timer_reload: u16,
    pub timer: u16,
    pub envelope: EnvelopeSnapshot,
    pub length: LengthSnapshot,
    pub sweep: SweepSnapshot,
    pub published: PublishedSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TriangleSnapshot {
    pub period: u16,
    pub timer: u16,
    pub sequence_position: u8,
    pub linear_counter: u8,
    pub linear_counter_reload: u8,
    pub linear_reload_flag: bool,
    pub linear_control: bool,
    pub length: LengthSnapshot,
    pub published: PublishedSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct NoiseSnapshot {
    pub period: u16,
    pub timer: u16,
    pub shift_register: u16,
    pub short_mode: bool,
    pub envelope: EnvelopeSnapshot,
    pub length: LengthSnapshot,
    pub published: PublishedSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DmcSnapshot {
    pub period: u16,
    pub timer: u16,
    pub sample_address: u16,
    pub sample_length: u16,
    pub next_sample_address: u16,
    pub bytes_remaining: u16,
    pub output: u8,
    pub irq_enabled: bool,
    pub irq_flag: bool,
    pub looping: bool,
    pub sample_buffer: Option<u8>,
    pub shift_register: u8,
    pub bits_remaining: u8,
    pub silence: bool,
    pub transfer_start_delay: u8,
    pub disable_delay: u8,
    pub fetch_delay: u8,
    pub fetch_pending: Option<u16>,
    pub published: PublishedSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FrameSnapshot {
    pub five_step: bool,
    pub step: u8,
    pub cycle: u32,
    pub pending: Option<u8>,
    pub delay: u8,
    pub irq_inhibit: bool,
    pub blocked: u8,
    pub irq_flag: bool,
    pub irq_line: bool,
    pub irq_line_follow: bool,
    pub clear_delay: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ApuSnapshot {
    pub last_frame_register: u8,
    pub between_apu_cycles: bool,
    pub pulses: [PulseSnapshot; 2],
    pub triangle: TriangleSnapshot,
    pub noise: NoiseSnapshot,
    pub dmc: DmcSnapshot,
    pub frame: FrameSnapshot,
}
