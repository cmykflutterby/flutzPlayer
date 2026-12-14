//! Public-API VRC6 validation probe.
//!
//! Usage: `cargo run -p nes_expansion_vrc6 --example vrc6_probe -- --step 13.1a`

use std::hash::Hasher;

use nes_expansion_vrc6::{
    PulseRegisters, SawRegisters, Vrc6Audio, Vrc6Pulse, Vrc6Registers, Vrc6Saw,
    MAX_EVENTS_PER_CALL, REGISTER_RANGES,
};
use nes_hardware::{
    AudioEventPayload, BoundedEventBuffer, BusRead, ChipEvent, ChipId, CpuAccessKind, CpuRead,
    CpuWrite, ExpansionChip, MasterTick, ShapeEvent, StateHash, TimedAudioEvent,
    MAX_EVENTS_PER_CPU_CYCLE,
};

type Error = Box<dyn std::error::Error>;

fn check(condition: bool, message: impl AsRef<str>) -> Result<(), Error> {
    if condition {
        Ok(())
    } else {
        Err(message.as_ref().to_owned().into())
    }
}

fn main() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    let flag = args.next().ok_or("expected --step")?;
    let step = args.next().ok_or("--step requires an id")?;
    if flag != "--step" {
        return Err(format!("unsupported probe step: {flag} {step}").into());
    }
    match step.as_str() {
        "13.1a" => verify_register_decode()?,
        "13.1b-pulse" => {
            verify_register_decode()?;
            verify_pulse()?;
        }
        "13.1b-saw" => {
            verify_register_decode()?;
            verify_pulse()?;
            verify_saw()?;
        }
        "13.1c" => {
            verify_register_decode()?;
            verify_pulse()?;
            verify_saw()?;
            verify_frequency_control()?;
        }
        "13.1d" => {
            verify_register_decode()?;
            verify_pulse()?;
            verify_saw()?;
            verify_frequency_control()?;
            verify_power_on()?;
        }
        "13.1e" => {
            verify_register_decode()?;
            verify_pulse()?;
            verify_saw()?;
            verify_frequency_control()?;
            verify_power_on()?;
            verify_events_and_checkpoint()?;
        }
        _ => return Err(format!("unsupported probe step: {step}").into()),
    }
    println!("vrc6_probe {step}: all cases ok");
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ObservedChannel {
    dac_level: u16,
    period: u32,
    volume: u8,
    gate: bool,
    duty: u8,
    ignore_duty: bool,
    register_period: u16,
    timer: u16,
    step: u8,
    saw_rate: u8,
    accumulator: u8,
    frequency_shift: u8,
    halt_audio: bool,
}

fn observe_events(
    state: &mut [ObservedChannel; 3],
    events: &[TimedAudioEvent],
) -> Result<(), Error> {
    for event in events {
        let channel = state
            .get_mut(usize::from(event.channel.index))
            .ok_or("VRC6 event has an invalid channel")?;
        match event.payload {
            AudioEventPayload::Snapshot(snapshot) => {
                channel.dac_level = snapshot.dac_level;
                channel.period = snapshot.period;
                channel.volume = snapshot.volume;
                channel.gate = snapshot.gate;
                if let Some(shape) = snapshot.shape {
                    observe_shape(channel, shape);
                }
            }
            AudioEventPayload::DacLevel(level) => channel.dac_level = level,
            AudioEventPayload::Period(period) => channel.period = period,
            AudioEventPayload::Volume(volume) => channel.volume = volume,
            AudioEventPayload::Gate(gate) => channel.gate = gate,
            AudioEventPayload::PhaseReset => channel.step = 0,
            AudioEventPayload::Shape(shape) => observe_shape(channel, shape),
            AudioEventPayload::Chip(ChipEvent::Vrc6(event)) => match event {
                nes_hardware::vrc6::Vrc6Event::RegisterPeriod(period) => {
                    channel.register_period = period;
                }
                nes_hardware::vrc6::Vrc6Event::FrequencyShift(shift) => {
                    channel.frequency_shift = shift;
                }
                nes_hardware::vrc6::Vrc6Event::HaltAudio(halted) => {
                    channel.halt_audio = halted;
                }
                nes_hardware::vrc6::Vrc6Event::SawAccumulatorRate(rate) => {
                    channel.saw_rate = rate;
                }
                nes_hardware::vrc6::Vrc6Event::DividerTimer(timer) => {
                    channel.timer = timer;
                }
                nes_hardware::vrc6::Vrc6Event::SequencerStep(step) => channel.step = step,
                nes_hardware::vrc6::Vrc6Event::SawAccumulator(value) => {
                    channel.accumulator = value;
                }
                _ => {}
            },
            AudioEventPayload::Chip(_) => {}
            _ => {}
        }
    }
    Ok(())
}

fn observe_shape(channel: &mut ObservedChannel, shape: ShapeEvent) {
    match shape {
        ShapeEvent::Duty(duty) => channel.duty = duty,
        ShapeEvent::DigitizedMode(ignore_duty) => channel.ignore_duty = ignore_duty,
        _ => {}
    }
}

fn diagnostic_state(audio: &Vrc6Audio) -> [ObservedChannel; 3] {
    let registers = audio.registers();
    let pulses = audio.pulses();
    let shift = registers.frequency_shift;
    let mut state = [ObservedChannel::default(); 3];
    for index in 0..2 {
        let settings = registers.pulses[index];
        state[index] = ObservedChannel {
            dac_level: u16::from(pulses[index].output()),
            period: u32::from(settings.period >> shift),
            volume: settings.volume,
            gate: settings.enabled,
            duty: settings.duty,
            ignore_duty: settings.ignore_duty,
            register_period: settings.period,
            timer: pulses[index].timer(),
            step: pulses[index].step(),
            frequency_shift: shift,
            halt_audio: registers.halt_audio,
            ..ObservedChannel::default()
        };
    }
    state[2] = ObservedChannel {
        dac_level: u16::from(audio.saw().output()),
        period: u32::from(registers.saw.period >> shift),
        gate: registers.saw.enabled,
        register_period: registers.saw.period,
        timer: audio.saw().timer(),
        step: audio.saw().step(),
        saw_rate: registers.saw.accumulator_rate,
        accumulator: audio.saw().accumulator(),
        frequency_shift: shift,
        halt_audio: registers.halt_audio,
        ..ObservedChannel::default()
    };
    state
}

fn run_contract_cycle(
    audio: &mut Vrc6Audio,
    at: MasterTick,
    write: Option<(u16, u8)>,
    events: &mut BoundedEventBuffer,
    observed: &mut [ObservedChannel; 3],
) -> Result<Vec<TimedAudioEvent>, Error> {
    if let Some((address, value)) = write {
        audio.cpu_write(
            CpuWrite {
                address,
                value,
                at,
                kind: CpuAccessKind::Data,
            },
            events,
        )?;
    }
    audio.clock_cpu(at, events)?;
    let emitted: Vec<_> = events.drain().collect();
    check(
        emitted.len() <= audio.max_events_per_cycle(),
        "one VRC6 cycle stays inside its declared event budget",
    )?;
    check(
        emitted.iter().all(|event| event.at == at),
        "every event is stamped at the CPU cycle that changed state",
    )?;
    observe_events(observed, &emitted)?;
    check(
        *observed == diagnostic_state(audio),
        format!("event-rebuilt state equals diagnostics at master tick {at}"),
    )?;
    Ok(emitted)
}

fn verify_events_and_checkpoint() -> Result<(), Error> {
    let mut audio = Vrc6Audio::default();
    check(
        audio.chip_id() == ChipId::Vrc6,
        "VRC6 reports its chip identity",
    )?;
    check(
        audio.channels().len() == 3
            && audio.register_ranges() == REGISTER_RANGES
            && audio.max_events_per_cycle() == MAX_EVENTS_PER_CALL
            && MAX_EVENTS_PER_CALL <= MAX_EVENTS_PER_CPU_CYCLE,
        "public channel, register-range and event-budget contract",
    )?;
    for address in [
        0x9000, 0x9001, 0x9002, 0x9003, 0xa000, 0xa001, 0xa002, 0xb000, 0xb001, 0xb002,
    ] {
        check(
            audio.cpu_peek(address) == BusRead::OPEN,
            format!("${address:04X} peek leaves the bus open"),
        )?;
    }
    check(
        audio.cpu_read(CpuRead {
            address: 0x9000,
            at: MasterTick::ZERO,
            kind: CpuAccessKind::Data,
        }) == BusRead::OPEN,
        "VRC6 audio reads preserve open bus",
    )?;

    let mut buffer = BoundedEventBuffer::with_capacity(MAX_EVENTS_PER_CPU_CYCLE);
    audio.publish_snapshots(MasterTick::ZERO, &mut buffer)?;
    let snapshots: Vec<_> = buffer.drain().collect();
    check(
        snapshots.len() >= 3
            && snapshots[..3]
                .iter()
                .all(|event| matches!(event.payload, AudioEventPayload::Snapshot(_))),
        "publish_snapshots emits every channel snapshot before chip details",
    )?;
    let mut observed = [ObservedChannel::default(); 3];
    observe_events(&mut observed, &snapshots)?;
    check(
        observed == diagnostic_state(&audio),
        "snapshot reconstructs power-on state",
    )?;

    let writes = [
        (0, 0x9000, 0x75),
        (1, 0x9001, 0xfd),
        (2, 0x9002, 0x80),
        (3, 0xa000, 0x8f),
        (4, 0xa001, 0x24),
        (5, 0xa002, 0x81),
        (6, 0xb000, 0x2b),
        (7, 0xb001, 0xfd),
        (8, 0xb002, 0x80),
        (9, 0x9003, 0x02),
        (10, 0x9002, 0),
        (11, 0x9002, 0x80),
        (12, 0x9003, 0),
    ];
    let mut write_index = 0;
    let mut write_cycles = 0..=10_000_u64;
    for cycle in write_cycles.by_ref() {
        let write = writes.get(write_index).filter(|(at, _, _)| *at == cycle);
        if write.is_some() {
            write_index += 1;
        }
        run_contract_cycle(
            &mut audio,
            MasterTick(cycle * 12),
            write.map(|(_, address, value)| (*address, *value)),
            &mut buffer,
            &mut observed,
        )?;
    }
    check(
        write_index == writes.len(),
        "all scripted register writes executed",
    )?;

    let checkpoint = audio.checkpoint();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    audio.state_hash(&mut hasher);
    let checkpoint_hash = hasher.finish();
    let replay_start = 10_001_u64;
    let mut first_trace = Vec::new();
    for cycle in replay_start..replay_start + 128 {
        first_trace.extend(run_contract_cycle(
            &mut audio,
            MasterTick(cycle * 12),
            None,
            &mut buffer,
            &mut observed,
        )?);
    }

    audio.restore(&checkpoint);
    let mut restored_hash = std::collections::hash_map::DefaultHasher::new();
    audio.state_hash(&mut restored_hash);
    check(
        restored_hash.finish() == checkpoint_hash,
        "checkpoint restores the complete hashed state",
    )?;
    let mut restored_observed = [ObservedChannel::default(); 3];
    audio.publish_snapshots(MasterTick(10_000 * 12), &mut buffer)?;
    let restored_snapshots: Vec<_> = buffer.drain().collect();
    observe_events(&mut restored_observed, &restored_snapshots)?;
    check(
        restored_observed == diagnostic_state(&audio),
        "restored snapshots reconstruct channel diagnostics",
    )?;
    let mut restored_trace = Vec::new();
    for cycle in replay_start..replay_start + 128 {
        restored_trace.extend(run_contract_cycle(
            &mut audio,
            MasterTick(cycle * 12),
            None,
            &mut buffer,
            &mut restored_observed,
        )?);
    }
    check(
        first_trace == restored_trace,
        "checkpoint restore reproduces the exact event trace",
    )?;
    println!(
        "expansion contract: snapshots, open bus, cycle events, state reconstruction and 128-cycle checkpoint replay ok"
    );
    Ok(())
}

fn verify_power_on() -> Result<(), Error> {
    let audio = Vrc6Audio::default();
    check(
        audio.registers().pulses == [PulseRegisters::default(); 2]
            && audio.registers().saw == SawRegisters::default()
            && audio.registers().frequency_shift == 0
            && !audio.registers().halt_audio,
        "power-on register fields are clear",
    )?;
    check(
        audio
            .pulses()
            .iter()
            .all(|pulse| pulse.timer() == 1 && pulse.step() == 0 && pulse.output() == 0)
            && audio.saw().timer() == 1
            && audio.saw().step() == 0
            && audio.saw().accumulator() == 0
            && audio.saw().output() == 0,
        "power-on timers are one and sequencers and DACs are clear",
    )?;
    check(
        audio.read_register(0x9000).is_none()
            && audio.read_register(0xa002).is_none()
            && audio.read_register(0xb002).is_none(),
        "power-on audio register reads preserve open bus",
    )?;
    println!("power-on: clear register/channel state, timer 1, open bus ok");
    Ok(())
}

fn verify_frequency_control() -> Result<(), Error> {
    for (control, shift, halted) in [
        (0x00, 0, false),
        (0x01, 0, true),
        (0x02, 4, false),
        (0x03, 4, true),
        (0x04, 8, false),
        (0x05, 8, true),
        (0x06, 8, false),
        (0x07, 8, true),
    ] {
        let mut audio = Vrc6Audio::default();
        audio.write_register(0x9000, 0x8f);
        audio.write_register(0x9001, 0xfd);
        audio.write_register(0x9002, 0x80);
        audio.write_register(0xa000, 0x8f);
        audio.write_register(0xa001, 0xfd);
        audio.write_register(0xa002, 0x80);
        audio.write_register(0xb000, 0x2a);
        audio.write_register(0xb001, 0xfd);
        audio.write_register(0xb002, 0x80);
        audio.write_register(0x9003, control);

        check(
            audio.registers().frequency_shift == shift && audio.registers().halt_audio == halted,
            format!("$9003 {control:#04x} selects frequency shift and halt"),
        )?;
        audio.clock_cpu_cycle();
        let expected_timer = (0x0fd_u16 >> shift) + 1;
        if halted {
            check(
                audio
                    .pulses()
                    .iter()
                    .all(|pulse| pulse.timer() == 1 && pulse.step() == 0)
                    && audio.saw().timer() == 1
                    && audio.saw().step() == 0,
                format!("$9003 {control:#04x} halts all divider state"),
            )?;
            check(
                audio.outputs()[0] == 15 && audio.outputs()[1] == 15,
                "halt holds the current pulse DAC output",
            )?;
            audio.write_register(0x9003, control & !0x01);
            audio.clock_cpu_cycle();
        }
        check(
            audio
                .pulses()
                .iter()
                .all(|pulse| pulse.timer() == expected_timer)
                && audio.saw().timer() == expected_timer,
            format!("$9003 {control:#04x} loads shifted period {expected_timer}"),
        )?;
    }
    println!("frequency control: all $9003 values, halt and 0/4/8 shifts ok");
    Ok(())
}

fn verify_saw() -> Result<(), Error> {
    for (rate, expected) in [
        (
            0x08,
            [
                0x00, 0x08, 0x08, 0x10, 0x10, 0x18, 0x18, 0x20, 0x20, 0x28, 0x28, 0x30, 0x30, 0x00,
            ],
        ),
        (
            0x2b,
            [
                0x00, 0x2b, 0x2b, 0x56, 0x56, 0x81, 0x81, 0xac, 0xac, 0xd7, 0xd7, 0x02, 0x02, 0x00,
            ],
        ),
    ] {
        let mut registers = Vrc6Registers::default();
        registers.write_register(0xb000, rate);
        registers.write_register(0xb002, 0x80);
        let mut saw = Vrc6Saw::default();
        saw.set_registers(registers.saw);
        for (index, expected_accumulator) in expected.into_iter().enumerate() {
            let output = saw.clock(0);
            let step = (index as u8 + 1) % 14;
            check(
                saw.step() == step && saw.accumulator() == expected_accumulator,
                format!(
                    "saw rate {rate:#04x} step {step}: accumulator {:#04x}, expected {expected_accumulator:#04x}",
                    saw.accumulator()
                ),
            )?;
            check(
                output == expected_accumulator >> 3,
                format!("saw rate {rate:#04x} step {step} DAC output"),
            )?;
        }
        for expected_accumulator in expected {
            saw.clock(0);
            check(
                saw.accumulator() == expected_accumulator,
                format!("saw rate {rate:#04x} repeats after 14 steps"),
            )?;
        }
    }

    let mut registers = Vrc6Registers::default();
    registers.write_register(0xb000, 0x2b);
    registers.write_register(0xb002, 0x80);
    let mut saw = Vrc6Saw::default();
    saw.set_registers(registers.saw);
    for _ in 0..6 {
        saw.clock(0);
    }
    check(saw.accumulator() == 0x81, "saw accumulates six rates")?;
    registers.write_register(0xb002, 0);
    saw.set_registers(registers.saw);
    check(
        saw.accumulator() == 0 && saw.step() == 0 && saw.output() == 0,
        "disabling clears saw phase, accumulator and output",
    )?;
    println!("saw state: rates 0x08/0x2B, 8-bit overflow, wrap and disable ok");
    Ok(())
}

fn verify_pulse() -> Result<(), Error> {
    for (duty, expected_high) in [(0, 1), (7, 8)] {
        let mut registers = Vrc6Registers::default();
        registers.write_register(0x9000, (duty << 4) | 15);
        registers.write_register(0x9002, 0x80);
        let mut pulse = Vrc6Pulse::default();
        pulse.set_registers(registers.pulses[0]);
        let mut highs = 0;
        for cycle in 0..32 {
            let output = pulse.clock(0);
            highs += usize::from(output == 15);
            check(
                output == if (cycle + 1) % 16 <= duty { 15 } else { 0 },
                format!("duty {duty} sequence at cycle {cycle}"),
            )?;
        }
        check(
            highs == expected_high * 2,
            format!("duty {duty} high-time across two periods"),
        )?;
    }

    let mut registers = Vrc6Registers::default();
    registers.write_register(0x9000, 0x8f);
    registers.write_register(0x9002, 0x80);
    let mut pulse = Vrc6Pulse::default();
    pulse.set_registers(registers.pulses[0]);
    for _ in 0..32 {
        check(pulse.clock(0) == 15, "ignore-duty mode holds full volume")?;
    }

    let mut registers = Vrc6Registers::default();
    registers.write_register(0x9000, 0x0f);
    registers.write_register(0x9002, 0x80);
    let mut pulse = Vrc6Pulse::default();
    pulse.set_registers(registers.pulses[0]);
    for _ in 0..5 {
        pulse.clock(0);
    }
    registers.write_register(0x9002, 0);
    pulse.set_registers(registers.pulses[0]);
    check(
        pulse.step() == 0 && pulse.output() == 0,
        "disabling immediately resets phase and DAC output",
    )?;
    registers.write_register(0x9002, 0x80);
    pulse.set_registers(registers.pulses[0]);
    check(
        pulse.clock(0) == 0 && pulse.step() == 1,
        "enable resumes from reset phase",
    )?;

    registers.write_register(0x9001, 1);
    registers.write_register(0x9002, 0x80);
    let mut pulse = Vrc6Pulse::default();
    pulse.set_registers(registers.pulses[0]);
    pulse.clock(0);
    check(
        pulse.step() == 1,
        "period 1 starts with the first divider expiry",
    )?;
    pulse.clock(0);
    check(pulse.step() == 1, "period 1 holds for the second CPU cycle")?;
    pulse.clock(0);
    check(
        pulse.step() == 2,
        "period 1 expires again on the third CPU cycle",
    )?;
    println!("pulse state: duty 0/7, two periods, disable/enable and divider ok");
    Ok(())
}

fn verify_register_decode() -> Result<(), Error> {
    let mut registers = Vrc6Registers::default();
    check(registers.write_register(0x9000, 0xf5), "$9000 is decoded")?;
    check(
        registers.pulses[0]
            == PulseRegisters {
                volume: 5,
                duty: 7,
                ignore_duty: true,
                ..PulseRegisters::default()
            }
            && registers.pulses[1] == PulseRegisters::default()
            && registers.saw == SawRegisters::default(),
        "$9000 changes only pulse 1 control fields",
    )?;

    registers.write_register(0xa000, 0x63);
    check(
        registers.pulses[1].volume == 3
            && registers.pulses[1].duty == 6
            && !registers.pulses[1].ignore_duty
            && registers.pulses[0].volume == 5,
        "$A000 decodes pulse 2 control independently",
    )?;

    for (low, high, low_value, high_value, expected) in [
        (0x9001, 0x9002, 0xfd, 0, 0x0fd),
        (0xa001, 0xa002, 0x12, 8, 0x812),
    ] {
        registers.write_register(low, low_value);
        registers.write_register(high, 0x80 | high_value);
        let pulse = if low == 0x9001 {
            registers.pulses[0]
        } else {
            registers.pulses[1]
        };
        check(
            pulse.period == expected && pulse.enabled,
            format!("${low:04X}/${high:04X} decode period and enable"),
        )?;
        registers.write_register(high, 0x70);
        let pulse = if low == 0x9001 {
            registers.pulses[0]
        } else {
            registers.pulses[1]
        };
        check(
            pulse.period == expected & 0x00ff && !pulse.enabled,
            "high register ignores reserved bits and clears enable",
        )?;
    }

    registers.write_register(0xb000, 0xff);
    registers.write_register(0xb001, 0x34);
    registers.write_register(0xb002, 0x8a);
    check(
        registers.saw
            == SawRegisters {
                accumulator_rate: 0x3f,
                period: 0xa34,
                enabled: true,
            },
        "$B000-$B002 decode saw rate, period and enable",
    )?;

    for (value, shift, halted) in [
        (0x00, 0, false),
        (0x01, 0, true),
        (0x02, 4, false),
        (0x03, 4, true),
        (0x04, 8, false),
        (0x06, 8, false),
        (0x07, 8, true),
    ] {
        registers.write_register(0x9003, value);
        check(
            registers.frequency_shift == shift && registers.halt_audio == halted,
            format!("$9003 {value:#04x} decodes shift and halt"),
        )?;
    }

    for address in [
        0x9000, 0x9001, 0x9002, 0x9003, 0xa000, 0xa001, 0xa002, 0xb000, 0xb001, 0xb002,
    ] {
        check(
            registers.read_register(address).is_none(),
            format!("${address:04X} reads as open bus"),
        )?;
    }
    check(
        !registers.write_register(0x9004, 0xff) && registers.read_register(0x8000).is_none(),
        "non-audio addresses are not decoded and reads are open bus",
    )?;
    println!("register decode: 9 writes, field masks, period assembly, write-only reads ok");
    Ok(())
}
