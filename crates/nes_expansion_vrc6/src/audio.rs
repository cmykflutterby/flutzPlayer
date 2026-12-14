//! Composed VRC6 audio device and event observations.

use std::{
    hash::{Hash, Hasher},
    ops::RangeInclusive,
};

use nes_hardware::{
    vrc6::Vrc6Event, AudioEventPayload, AudioEventSink, AudioSinkError, BusRead, ChannelDescriptor,
    ChannelId, ChannelKind, ChannelSnapshot, ChipEvent, ChipId, CpuRead, CpuWrite, ExpansionChip,
    ExpansionCycleResult, MasterTick, PeriodRule, ResetKind, ShapeEvent, StateHash,
    TimedAudioEvent, MAX_EVENTS_PER_CPU_CYCLE,
};

use crate::{PulseRegisters, SawRegisters, Vrc6Pulse, Vrc6Registers, Vrc6Saw};

const fn channel(index: u8) -> ChannelId {
    ChannelId::new(ChipId::Vrc6, index)
}

const PULSE_PERIOD: PeriodRule = PeriodRule::Linear {
    cpu_cycles_per_step: 16,
    offset: 1,
    steps_per_cycle: 1,
};

const SAW_PERIOD: PeriodRule = PeriodRule::Linear {
    cpu_cycles_per_step: 14,
    offset: 1,
    steps_per_cycle: 1,
};

/// VRC6 channels in pulse 1, pulse 2, saw order.
pub const CHANNELS: [ChannelDescriptor; 3] = [
    ChannelDescriptor {
        id: channel(0),
        kind: ChannelKind::Pulse,
        name: "Pulse 1",
        dac_bits: 4,
        period_rule: PULSE_PERIOD,
    },
    ChannelDescriptor {
        id: channel(1),
        kind: ChannelKind::Pulse,
        name: "Pulse 2",
        dac_bits: 4,
        period_rule: PULSE_PERIOD,
    },
    ChannelDescriptor {
        id: channel(2),
        kind: ChannelKind::Sawtooth,
        name: "Saw",
        dac_bits: 5,
        period_rule: SAW_PERIOD,
    },
];

/// Canonical NSF audio register ranges; mapper mirrors are handled by mapper adapters.
pub const REGISTER_RANGES: [RangeInclusive<u16>; 3] =
    [0x9000..=0x9003, 0xa000..=0xa002, 0xb000..=0xb002];

/// Upper bound for all audio events emitted by one register write plus CPU clock.
pub const MAX_EVENTS_PER_CALL: usize = 25;

const _: () = assert!(MAX_EVENTS_PER_CALL <= MAX_EVENTS_PER_CPU_CYCLE);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct PulsePublished {
    duty: u8,
    ignore_duty: bool,
    register_period: u16,
    period: u32,
    volume: u8,
    gate: bool,
    level: u8,
    timer: u16,
    step: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct SawPublished {
    register_period: u16,
    period: u32,
    rate: u8,
    gate: bool,
    level: u8,
    timer: u16,
    step: u8,
    accumulator: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Published {
    pulses: [PulsePublished; 2],
    saw: SawPublished,
    frequency_shift: [u8; 3],
    halt_audio: [bool; 3],
}

impl Default for Published {
    fn default() -> Self {
        Self {
            pulses: [PulsePublished {
                timer: 1,
                ..PulsePublished::default()
            }; 2],
            saw: SawPublished {
                timer: 1,
                ..SawPublished::default()
            },
            frequency_shift: [0; 3],
            halt_audio: [false; 3],
        }
    }
}

/// Register and oscillator state for the VRC6's two pulses and sawtooth channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Vrc6Audio {
    registers: Vrc6Registers,
    pulses: [Vrc6Pulse; 2],
    saw: Vrc6Saw,
    phase_reset_pending: [bool; 3],
    published: Published,
    /// False after a register write until `publish_changes` has compared the register-derived
    /// state (duty, mode, periods, volume, gate, shift, halt, phase reset) with `published`.
    registers_published: bool,
}

/// Opaque complete VRC6 audio state captured by [`Vrc6Audio::checkpoint`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Vrc6Checkpoint(Vrc6Audio);

/// Plain-data pulse channel state inside a [`Vrc6AudioSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Vrc6PulseSnapshot {
    pub registers: PulseRegisters,
    pub timer: u16,
    pub step: u8,
    pub output: u8,
}

/// Plain-data saw channel state inside a [`Vrc6AudioSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Vrc6SawSnapshot {
    pub registers: SawRegisters,
    pub timer: u16,
    pub step: u8,
    pub accumulator: u8,
    pub output: u8,
}

/// Values last published as audio events for one channel (index 0-1 pulse, 2 saw). Fields
/// that do not apply to a channel stay zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Vrc6PublishedSnapshot {
    pub duty: u8,
    pub ignore_duty: bool,
    pub register_period: u16,
    pub period: u32,
    pub volume: u8,
    pub rate: u8,
    pub gate: bool,
    pub level: u8,
    pub timer: u16,
    pub step: u8,
    pub accumulator: u8,
    pub frequency_shift: u8,
    pub halt_audio: bool,
}

/// Plain-data copy of the complete VRC6 audio state, for hosts that store it in their own
/// format. Fields are the model's internal counters and can change between crate versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Vrc6AudioSnapshot {
    pub registers: Vrc6Registers,
    pub pulses: [Vrc6PulseSnapshot; 2],
    pub saw: Vrc6SawSnapshot,
    pub phase_reset_pending: [bool; 3],
    pub published: [Vrc6PublishedSnapshot; 3],
    pub registers_published: bool,
}

impl Vrc6Audio {
    /// Applies a canonical VRC6 audio-register write.
    pub fn write_register(&mut self, address: u16, value: u8) -> bool {
        if !self.registers.write_register(address, value) {
            return false;
        }
        self.registers_published = false;
        match address {
            0x9000..=0x9002 => {
                self.pulses[0].set_registers(self.registers.pulses[0]);
                if address == 0x9002 && !self.registers.pulses[0].enabled {
                    self.phase_reset_pending[0] = true;
                }
            }
            0xa000..=0xa002 => {
                self.pulses[1].set_registers(self.registers.pulses[1]);
                if address == 0xa002 && !self.registers.pulses[1].enabled {
                    self.phase_reset_pending[1] = true;
                }
            }
            0xb000..=0xb002 => {
                self.saw.set_registers(self.registers.saw);
                if address == 0xb002 && !self.registers.saw.enabled {
                    self.phase_reset_pending[2] = true;
                }
            }
            0x9003 => {}
            _ => return false,
        }
        true
    }

    /// Reads of the VRC6 sound registers leave the CPU data bus undriven.
    pub fn read_register(&self, address: u16) -> Option<u8> {
        self.registers.read_register(address)
    }

    /// Advances active oscillators by one CPU cycle and returns pulse 1, pulse 2, and saw DACs.
    /// `$9003` halt holds all timers and phases in place.
    pub fn clock_cpu_cycle(&mut self) -> [u8; 3] {
        if !self.registers.halt_audio {
            [
                self.pulses[0].clock(self.registers.frequency_shift),
                self.pulses[1].clock(self.registers.frequency_shift),
                self.saw.clock(self.registers.frequency_shift),
            ]
        } else {
            self.outputs()
        }
    }

    /// Current register-programmed audio state.
    pub fn registers(&self) -> &Vrc6Registers {
        &self.registers
    }

    /// Current pulse channel runtime state.
    pub fn pulses(&self) -> &[Vrc6Pulse; 2] {
        &self.pulses
    }

    /// Current saw channel runtime state.
    pub fn saw(&self) -> &Vrc6Saw {
        &self.saw
    }

    /// Current DAC levels without advancing the oscillators.
    pub fn outputs(&self) -> [u8; 3] {
        [
            self.pulses[0].output(),
            self.pulses[1].output(),
            self.saw.output(),
        ]
    }

    /// Captures all registers, channel phases, timers and event-publication state.
    pub fn checkpoint(&self) -> Vrc6Checkpoint {
        Vrc6Checkpoint(*self)
    }

    /// Restores a complete VRC6 checkpoint.
    pub fn restore(&mut self, checkpoint: &Vrc6Checkpoint) {
        *self = checkpoint.0;
    }

    /// Plain-data copy of the complete state; see [`Vrc6AudioSnapshot`].
    pub fn snapshot(&self) -> Vrc6AudioSnapshot {
        let p = &self.published;
        let pulse = |index: usize| {
            let q = p.pulses[index];
            Vrc6PublishedSnapshot {
                duty: q.duty,
                ignore_duty: q.ignore_duty,
                register_period: q.register_period,
                period: q.period,
                volume: q.volume,
                gate: q.gate,
                level: q.level,
                timer: q.timer,
                step: q.step,
                frequency_shift: p.frequency_shift[index],
                halt_audio: p.halt_audio[index],
                ..Vrc6PublishedSnapshot::default()
            }
        };
        let s = p.saw;
        Vrc6AudioSnapshot {
            registers: self.registers,
            pulses: [self.pulses[0].snapshot(), self.pulses[1].snapshot()],
            saw: self.saw.snapshot(),
            phase_reset_pending: self.phase_reset_pending,
            published: [
                pulse(0),
                pulse(1),
                Vrc6PublishedSnapshot {
                    register_period: s.register_period,
                    period: s.period,
                    rate: s.rate,
                    gate: s.gate,
                    level: s.level,
                    timer: s.timer,
                    step: s.step,
                    accumulator: s.accumulator,
                    frequency_shift: p.frequency_shift[2],
                    halt_audio: p.halt_audio[2],
                    ..Vrc6PublishedSnapshot::default()
                },
            ],
            registers_published: self.registers_published,
        }
    }

    /// Applies a snapshot, including published values, so no events are emitted.
    pub fn restore_snapshot(&mut self, snapshot: &Vrc6AudioSnapshot) {
        let pulse = |q: &Vrc6PublishedSnapshot| PulsePublished {
            duty: q.duty,
            ignore_duty: q.ignore_duty,
            register_period: q.register_period,
            period: q.period,
            volume: q.volume,
            gate: q.gate,
            level: q.level,
            timer: q.timer,
            step: q.step,
        };
        let [p0, p1, s] = &snapshot.published;
        *self = Self {
            registers: snapshot.registers,
            pulses: [
                Vrc6Pulse::from_snapshot(&snapshot.pulses[0]),
                Vrc6Pulse::from_snapshot(&snapshot.pulses[1]),
            ],
            saw: Vrc6Saw::from_snapshot(&snapshot.saw),
            phase_reset_pending: snapshot.phase_reset_pending,
            published: Published {
                pulses: [pulse(p0), pulse(p1)],
                saw: SawPublished {
                    register_period: s.register_period,
                    period: s.period,
                    rate: s.rate,
                    gate: s.gate,
                    level: s.level,
                    timer: s.timer,
                    step: s.step,
                    accumulator: s.accumulator,
                },
                frequency_shift: snapshot.published.map(|q| q.frequency_shift),
                halt_audio: snapshot.published.map(|q| q.halt_audio),
            },
            registers_published: snapshot.registers_published,
        };
    }

    fn publish_changes(
        &mut self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        let publish_divider_timers = sink.wants_vrc6_divider_timers();
        let check_registers = !self.registers_published;
        let mut suppressed_divider_timers = 0;
        for index in 0..2 {
            let pulse = self.pulses[index];
            if check_registers {
                let registers = self.registers.pulses[index];
                let period = u32::from(registers.period >> self.registers.frequency_shift);
                let published = &mut self.published.pulses[index];
                if registers.duty != published.duty {
                    push_event(
                        sink,
                        at,
                        index,
                        AudioEventPayload::Shape(ShapeEvent::Duty(registers.duty)),
                    )?;
                    published.duty = registers.duty;
                }
                if registers.ignore_duty != published.ignore_duty {
                    push_event(
                        sink,
                        at,
                        index,
                        AudioEventPayload::Shape(ShapeEvent::DigitizedMode(registers.ignore_duty)),
                    )?;
                    published.ignore_duty = registers.ignore_duty;
                }
                if registers.period != published.register_period {
                    push_event(
                        sink,
                        at,
                        index,
                        AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::RegisterPeriod(
                            registers.period,
                        ))),
                    )?;
                    published.register_period = registers.period;
                }
                if period != published.period {
                    push_event(sink, at, index, AudioEventPayload::Period(period))?;
                    published.period = period;
                }
                if registers.volume != published.volume {
                    push_event(sink, at, index, AudioEventPayload::Volume(registers.volume))?;
                    published.volume = registers.volume;
                }
                if registers.enabled != published.gate {
                    push_event(sink, at, index, AudioEventPayload::Gate(registers.enabled))?;
                    published.gate = registers.enabled;
                }
                publish_global_changes(
                    &mut self.published.frequency_shift,
                    &mut self.published.halt_audio,
                    sink,
                    at,
                    index,
                    self.registers.frequency_shift,
                    self.registers.halt_audio,
                )?;
                if self.phase_reset_pending[index] {
                    push_event(sink, at, index, AudioEventPayload::PhaseReset)?;
                    self.phase_reset_pending[index] = false;
                }
            }
            let published = &mut self.published.pulses[index];
            if pulse.step() != published.step {
                push_event(
                    sink,
                    at,
                    index,
                    AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::SequencerStep(
                        pulse.step(),
                    ))),
                )?;
                published.step = pulse.step();
            }
            if pulse.timer() != published.timer {
                if publish_divider_timers {
                    push_event(
                        sink,
                        at,
                        index,
                        AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::DividerTimer(
                            pulse.timer(),
                        ))),
                    )?;
                } else {
                    suppressed_divider_timers += 1;
                }
                published.timer = pulse.timer();
            }
            if pulse.output() != published.level {
                push_event(
                    sink,
                    at,
                    index,
                    AudioEventPayload::DacLevel(u16::from(pulse.output())),
                )?;
                published.level = pulse.output();
            }
        }

        let saw = self.saw;
        if check_registers {
            let period = u32::from(self.registers.saw.period >> self.registers.frequency_shift);
            if self.registers.saw.period != self.published.saw.register_period {
                push_event(
                    sink,
                    at,
                    2,
                    AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::RegisterPeriod(
                        self.registers.saw.period,
                    ))),
                )?;
                self.published.saw.register_period = self.registers.saw.period;
            }
            if period != self.published.saw.period {
                push_event(sink, at, 2, AudioEventPayload::Period(period))?;
                self.published.saw.period = period;
            }
            if self.registers.saw.enabled != self.published.saw.gate {
                push_event(
                    sink,
                    at,
                    2,
                    AudioEventPayload::Gate(self.registers.saw.enabled),
                )?;
                self.published.saw.gate = self.registers.saw.enabled;
            }
            if self.registers.saw.accumulator_rate != self.published.saw.rate {
                push_event(
                    sink,
                    at,
                    2,
                    AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::SawAccumulatorRate(
                        self.registers.saw.accumulator_rate,
                    ))),
                )?;
                self.published.saw.rate = self.registers.saw.accumulator_rate;
            }
            publish_global_changes(
                &mut self.published.frequency_shift,
                &mut self.published.halt_audio,
                sink,
                at,
                2,
                self.registers.frequency_shift,
                self.registers.halt_audio,
            )?;
            if self.phase_reset_pending[2] {
                push_event(sink, at, 2, AudioEventPayload::PhaseReset)?;
                self.phase_reset_pending[2] = false;
            }
            self.registers_published = true;
        }
        if saw.step() != self.published.saw.step {
            push_event(
                sink,
                at,
                2,
                AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::SequencerStep(saw.step()))),
            )?;
            self.published.saw.step = saw.step();
        }
        if saw.timer() != self.published.saw.timer {
            if publish_divider_timers {
                push_event(
                    sink,
                    at,
                    2,
                    AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::DividerTimer(saw.timer()))),
                )?;
            } else {
                suppressed_divider_timers += 1;
            }
            self.published.saw.timer = saw.timer();
        }
        if saw.accumulator() != self.published.saw.accumulator {
            push_event(
                sink,
                at,
                2,
                AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::SawAccumulator(
                    saw.accumulator(),
                ))),
            )?;
            self.published.saw.accumulator = saw.accumulator();
        }
        if saw.output() != self.published.saw.level {
            push_event(
                sink,
                at,
                2,
                AudioEventPayload::DacLevel(u16::from(saw.output())),
            )?;
            self.published.saw.level = saw.output();
        }
        if suppressed_divider_timers > 0 {
            sink.record_suppressed_vrc6_divider_timers(suppressed_divider_timers);
        }
        Ok(())
    }
}

fn push_event(
    sink: &mut dyn AudioEventSink,
    at: MasterTick,
    channel_index: usize,
    payload: AudioEventPayload,
) -> Result<(), AudioSinkError> {
    let channel_index = u8::try_from(channel_index).expect("VRC6 channel index fits u8");
    sink.push(TimedAudioEvent::new(at, channel(channel_index), payload))
}

fn publish_global_changes(
    published_frequency_shift: &mut [u8; 3],
    published_halt_audio: &mut [bool; 3],
    sink: &mut dyn AudioEventSink,
    at: MasterTick,
    channel_index: usize,
    frequency_shift: u8,
    halt_audio: bool,
) -> Result<(), AudioSinkError> {
    let id = channel(channel_index as u8);
    if frequency_shift != published_frequency_shift[channel_index] {
        sink.push(TimedAudioEvent::new(
            at,
            id,
            AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::FrequencyShift(frequency_shift))),
        ))?;
        published_frequency_shift[channel_index] = frequency_shift;
    }
    if halt_audio != published_halt_audio[channel_index] {
        sink.push(TimedAudioEvent::new(
            at,
            id,
            AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::HaltAudio(halt_audio))),
        ))?;
        published_halt_audio[channel_index] = halt_audio;
    }
    Ok(())
}

impl StateHash for Vrc6Audio {
    fn state_hash<H: Hasher>(&self, state: &mut H) {
        self.hash(state);
    }
}

impl ExpansionChip for Vrc6Audio {
    fn chip_id(&self) -> ChipId {
        ChipId::Vrc6
    }

    fn channels(&self) -> &[ChannelDescriptor] {
        &CHANNELS
    }

    fn register_ranges(&self) -> &[RangeInclusive<u16>] {
        &REGISTER_RANGES
    }

    fn max_events_per_cycle(&self) -> usize {
        MAX_EVENTS_PER_CALL
    }

    fn reset(&mut self, kind: ResetKind) {
        match kind {
            ResetKind::PowerOn => *self = Self::default(),
            ResetKind::Soft => {
                self.registers.halt_audio = false;
                self.registers_published = false;
            }
        }
    }

    fn cpu_read(&mut self, _access: CpuRead) -> BusRead {
        BusRead::OPEN
    }

    fn cpu_peek(&self, _address: u16) -> BusRead {
        BusRead::OPEN
    }

    fn cpu_write(
        &mut self,
        access: CpuWrite,
        _sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        self.write_register(access.address, access.value);
        Ok(())
    }

    fn clock_cpu(
        &mut self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<ExpansionCycleResult, AudioSinkError> {
        self.clock_cpu_cycle();
        self.publish_changes(at, sink)?;
        Ok(ExpansionCycleResult::default())
    }

    fn publish_snapshots(
        &self,
        at: MasterTick,
        sink: &mut dyn AudioEventSink,
    ) -> Result<(), AudioSinkError> {
        for index in 0..3 {
            let id = channel(index as u8);
            let period = if index < 2 {
                u32::from(self.registers.pulses[index].period >> self.registers.frequency_shift)
            } else {
                u32::from(self.registers.saw.period >> self.registers.frequency_shift)
            };
            let (dac_level, volume, gate, shape) = if index < 2 {
                let registers = self.registers.pulses[index];
                (
                    u16::from(self.pulses[index].output()),
                    registers.volume,
                    registers.enabled,
                    Some(ShapeEvent::Duty(registers.duty)),
                )
            } else {
                (
                    u16::from(self.saw.output()),
                    0,
                    self.registers.saw.enabled,
                    None,
                )
            };
            sink.push(TimedAudioEvent::new(
                at,
                id,
                AudioEventPayload::Snapshot(ChannelSnapshot {
                    dac_level,
                    period,
                    volume,
                    gate,
                    shape,
                }),
            ))?;
        }

        for index in 0..2 {
            sink.push(TimedAudioEvent::new(
                at,
                channel(index as u8),
                AudioEventPayload::Shape(ShapeEvent::DigitizedMode(
                    self.registers.pulses[index].ignore_duty,
                )),
            ))?;
            for value in [
                Vrc6Event::RegisterPeriod(self.registers.pulses[index].period),
                Vrc6Event::SequencerStep(self.pulses[index].step()),
                Vrc6Event::DividerTimer(self.pulses[index].timer()),
            ] {
                sink.push(TimedAudioEvent::new(
                    at,
                    channel(index as u8),
                    AudioEventPayload::Chip(ChipEvent::Vrc6(value)),
                ))?;
            }
        }
        for value in [
            Vrc6Event::RegisterPeriod(self.registers.saw.period),
            Vrc6Event::SawAccumulatorRate(self.registers.saw.accumulator_rate),
            Vrc6Event::SequencerStep(self.saw.step()),
            Vrc6Event::DividerTimer(self.saw.timer()),
            Vrc6Event::SawAccumulator(self.saw.accumulator()),
        ] {
            sink.push(TimedAudioEvent::new(
                at,
                channel(2),
                AudioEventPayload::Chip(ChipEvent::Vrc6(value)),
            ))?;
        }
        for index in 0..3 {
            let id = channel(index as u8);
            sink.push(TimedAudioEvent::new(
                at,
                id,
                AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::FrequencyShift(
                    self.registers.frequency_shift,
                ))),
            ))?;
            sink.push(TimedAudioEvent::new(
                at,
                id,
                AudioEventPayload::Chip(ChipEvent::Vrc6(Vrc6Event::HaltAudio(
                    self.registers.halt_audio,
                ))),
            ))?;
        }
        Ok(())
    }
}
