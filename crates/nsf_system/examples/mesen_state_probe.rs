//! Runs generated APU scenario programs on the patched Mesen 2 core and on our hardware
//! crates, and compares CPU and APU state at every CPU cycle.
//!
//! A scenario is one `nsf_gen` song emitted as an NROM `.nes` program (`support/apu_scenario.rs`).
//! Mesen records its state at the end of every CPU cycle; our machine is sampled at the same
//! point, after the cycle's bus access and before the APU clock that Mesen performs at the
//! start of its next cycle. Mesen cycle `M` is our cycle `M - 1`: Mesen's reset takes eight
//! cycles and ours seven.
//!
//! Documented hardware behavior outranks Mesen. Pulse and noise `OutputVolume` are checked
//! against the documented gate rules applied to Mesen's other fields, and cycles where Mesen's
//! own level lags those rules are counted. The noise shift register is compared after its first
//! timer clock, excluding the power-on seed difference.
//!
//! The events check runs after each of our APU clocks: pulse, triangle, noise and DMC state
//! rebuilt from the event stream alone must equal the diagnostic views, in the contracts' fixed
//! order, with one pulse `PhaseReset` per `$4003`/`$4007` write. The run prints event counts.
//!
//! `--capture-only` runs Mesen alone and prints a SHA-256 of its compared fields per scenario,
//! which must be identical between runs. `--compare` also runs our machine and stops a
//! scenario at its first mismatch, writing the surrounding cycles to
//! `_local/runtime-tests/mesen-state/<family>/<name>-<region>.mismatch.jsonl`.
//! `--mix` also compares the public Authentic mix against the nonlinear formula applied to
//! Mesen's pre-bus APU snapshot, using the documented level rules. This aligns the previous
//! completed cycle's event stream without conflating the next bus write with an APU clock.
//!
//! Usage: `cargo run --release -p nsf_system --example mesen_state_probe --
//! (--capture-only | --compare | --mix) --family NAME --region ntsc|pal`, or
//! `--inspect-nsf PATH --chip vrc6 [--cycles N]` to read mapper state entries.

#[cfg(not(windows))]
fn main() {
    eprintln!("the Mesen 2 interop core is built for Windows only");
    std::process::exit(1);
}

#[cfg(windows)]
#[path = "support/apu_harness.rs"]
mod apu_harness;
#[cfg(windows)]
#[path = "support/apu_scenario.rs"]
mod apu_scenario;
#[cfg(windows)]
#[path = "support/mesen.rs"]
mod mesen;
#[cfg(windows)]
#[path = "support/nsf_gen.rs"]
mod nsf_gen;
#[cfg(windows)]
#[path = "support/nsfplay.rs"]
mod nsfplay;

#[cfg(windows)]
mod probe {
    use std::{
        collections::{HashMap, VecDeque},
        fmt::Write as _,
        fs,
        path::{Path, PathBuf},
        time::Instant,
    };

    use nes_apu::{
        DmcState as ApuDmcState, FrameState, NoiseState as ApuNoiseState, PulseState,
        TriangleState, MAX_EVENTS_PER_CALL,
    };
    use nes_cpu::Cpu;
    use nes_hardware::{
        AudioEventPayload, ChipId, ClockProfile, CpuAccessKind, CpuBusCycle, CpuPins, MasterTick,
        ShapeEvent,
    };
    use nes_render_authentic::ApuMixer;
    use sha2::{Digest, Sha256};

    use crate::apu_harness::ApuMachine;
    use crate::apu_scenario::{self, Region, Scenario};
    use crate::mesen::{
        self, CycleRecord, MapperStateEntry, MapperStateValue, Mesen, SquareState, BATCH,
    };
    use crate::{nsf_gen, nsfplay};

    type Error = Box<dyn std::error::Error>;

    const FAMILIES: [&str; 6] = ["pulse", "triangle", "noise", "dmc", "frame", "oam"];
    /// CPU cycles of our reset sequence before the first instruction.
    const RESET_CYCLES: u64 = 7;
    /// Cycles kept before a mismatch for the dump.
    const HISTORY: usize = 48;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct CpuFields {
        cycle: u64,
        pc: u16,
        a: u8,
        x: u8,
        y: u8,
        sp: u8,
        /// With bit 5 forced on: it is not a physical flag and the cores store it differently.
        ps: u8,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct SquareFields {
        duty: u8,
        duty_position: u8,
        period: u16,
        sweep_enabled: bool,
        sweep_negate: bool,
        sweep_period: u8,
        sweep_shift: u8,
        enabled: bool,
        output_volume: u8,
        length_halt: bool,
        length_counter: u8,
        length_reload_value: u8,
        envelope_start_flag: bool,
        envelope_loop: bool,
        envelope_constant_volume: bool,
        envelope_divider: u8,
        envelope_counter: u8,
        envelope_volume: u8,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct TriangleFields {
        period: u16,
        sequence_position: u8,
        enabled: bool,
        output_volume: u8,
        linear_counter: u8,
        linear_counter_reload: u8,
        linear_reload_flag: bool,
        length_halt: bool,
        length_counter: u8,
        length_reload_value: u8,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct NoiseFields {
        period: u16,
        shift_register: u16,
        mode_flag: bool,
        enabled: bool,
        output_volume: u8,
        length_halt: bool,
        length_counter: u8,
        length_reload_value: u8,
        envelope_start_flag: bool,
        envelope_loop: bool,
        envelope_constant_volume: bool,
        envelope_divider: u8,
        envelope_counter: u8,
        envelope_volume: u8,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct FrameFields {
        five_step_mode: bool,
        sequence_position: u8,
        irq_enabled: bool,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct DmcFields {
        sample_address: u16,
        next_sample_address: u16,
        sample_length: u16,
        period: u16,
        timer: u16,
        bytes_remaining: u16,
        looping: bool,
        irq_enabled: bool,
        output: u8,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Vrc6PulseFields {
        volume: u8,
        duty_cycle: u8,
        ignore_duty: bool,
        period: u16,
        enabled: bool,
        timer: u16,
        step: u8,
        frequency_shift: u8,
        output: u8,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Vrc6SawFields {
        accumulator_rate: u8,
        accumulator: u8,
        period: u16,
        enabled: bool,
        timer: u16,
        step: u8,
        frequency_shift: u8,
        output: u8,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Vrc6Fields {
        pulse1: Vrc6PulseFields,
        pulse2: Vrc6PulseFields,
        saw: Vrc6SawFields,
        halt_audio: bool,
    }

    fn mapper_value_number(entry: &MapperStateEntry) -> Result<u64, Error> {
        match &entry.value {
            MapperStateValue::Bool(value) => Ok(u64::from(*value)),
            MapperStateValue::Number(value) => Ok(*value),
            _ => Err(format!("{} is not a numeric mapper-state entry", entry.name).into()),
        }
    }

    fn vrc6_fields(entries: &[MapperStateEntry]) -> Result<Vrc6Fields, Error> {
        let mut group = "";
        let mut values = HashMap::new();
        for entry in entries {
            if entry.value == MapperStateValue::None {
                group = &entry.name;
                continue;
            }
            let group = if entry.name == "HaltAudio" {
                "VRC6 Audio"
            } else {
                group
            };
            if values
                .insert(
                    (group.to_owned(), entry.name.clone()),
                    mapper_value_number(entry)?,
                )
                .is_some()
            {
                return Err(format!("duplicate VRC6 mapper field {}", entry.name).into());
            }
        }

        let get = |group: &str, name: &str| -> Result<u64, Error> {
            values
                .get(&(group.to_owned(), name.to_owned()))
                .copied()
                .ok_or_else(|| format!("Mesen omitted VRC6 {group} field {name}").into())
        };
        let narrow = |group: &str, name: &str| -> Result<u8, Error> {
            u8::try_from(get(group, name)?)
                .map_err(|_| format!("Mesen VRC6 {group} {name} exceeds u8").into())
        };
        let wide = |group: &str, name: &str| -> Result<u16, Error> {
            u16::try_from(get(group, name)?)
                .map_err(|_| format!("Mesen VRC6 {group} {name} exceeds u16").into())
        };
        let boolean = |group: &str, name: &str| -> Result<bool, Error> {
            match get(group, name)? {
                0 => Ok(false),
                1 => Ok(true),
                value => Err(format!("Mesen VRC6 {group} {name} is not boolean: {value}").into()),
            }
        };
        let pulse = |name: &str| -> Result<Vrc6PulseFields, Error> {
            Ok(Vrc6PulseFields {
                volume: narrow(name, "Volume")?,
                duty_cycle: narrow(name, "DutyCycle")?,
                ignore_duty: boolean(name, "IgnoreDuty")?,
                period: wide(name, "Frequency")?,
                enabled: boolean(name, "Enabled")?,
                timer: wide(name, "Timer")?,
                step: narrow(name, "Step")?,
                frequency_shift: narrow(name, "FrequencyShift")?,
                output: narrow(name, "Output")?,
            })
        };
        let saw = "VRC6 Saw";
        Ok(Vrc6Fields {
            pulse1: pulse("VRC6 Pulse 1")?,
            pulse2: pulse("VRC6 Pulse 2")?,
            saw: Vrc6SawFields {
                accumulator_rate: narrow(saw, "AccumulatorRate")?,
                accumulator: narrow(saw, "Accumulator")?,
                period: wide(saw, "Frequency")?,
                enabled: boolean(saw, "Enabled")?,
                timer: wide(saw, "Timer")?,
                step: narrow(saw, "Step")?,
                frequency_shift: narrow(saw, "FrequencyShift")?,
                output: narrow(saw, "Output")?,
            },
            halt_audio: boolean("VRC6 Audio", "HaltAudio")?,
        })
    }

    impl From<&mesen::FrameCounterState> for FrameFields {
        fn from(state: &mesen::FrameCounterState) -> FrameFields {
            FrameFields {
                five_step_mode: state.five_step_mode != 0,
                sequence_position: state.sequence_position,
                irq_enabled: state.irq_enabled != 0,
            }
        }
    }

    impl From<FrameState> for FrameFields {
        fn from(state: FrameState) -> FrameFields {
            FrameFields {
                five_step_mode: state.five_step_mode,
                sequence_position: state.sequence_position,
                irq_enabled: state.irq_enabled,
            }
        }
    }

    impl From<&TriangleState> for TriangleFields {
        fn from(state: &TriangleState) -> TriangleFields {
            TriangleFields {
                period: state.period,
                sequence_position: state.sequence_position,
                enabled: state.length.enabled,
                output_volume: state.output,
                linear_counter: state.linear_counter,
                linear_counter_reload: state.linear_counter_reload,
                linear_reload_flag: state.linear_reload_flag,
                length_halt: state.length.halt,
                length_counter: state.length.counter,
                length_reload_value: state.length.pending_reload,
            }
        }
    }

    impl From<&mesen::NoiseState> for NoiseFields {
        fn from(state: &mesen::NoiseState) -> NoiseFields {
            NoiseFields {
                period: state.period,
                shift_register: state.shift_register,
                mode_flag: state.mode_flag != 0,
                enabled: state.enabled != 0,
                // Named exception `noise-output-latch-mesen`: calculate from the current
                // shift-register, length-counter and envelope state rather than its latch.
                output_volume: noise_level(state),
                length_halt: state.length_counter.halt != 0,
                length_counter: state.length_counter.counter,
                length_reload_value: state.length_counter.reload_value,
                envelope_start_flag: state.envelope.start_flag != 0,
                envelope_loop: state.envelope.looped != 0,
                envelope_constant_volume: state.envelope.constant_volume != 0,
                envelope_divider: state.envelope.divider,
                envelope_counter: state.envelope.counter,
                envelope_volume: state.envelope.volume,
            }
        }
    }

    impl From<ApuNoiseState> for NoiseFields {
        fn from(state: ApuNoiseState) -> NoiseFields {
            NoiseFields {
                period: state.period,
                shift_register: state.shift_register,
                mode_flag: state.short_mode,
                enabled: state.length.enabled,
                output_volume: state.output,
                length_halt: state.length.halt,
                length_counter: state.length.counter,
                length_reload_value: state.length.pending_reload,
                envelope_start_flag: state.envelope.start,
                envelope_loop: state.length.halt,
                envelope_constant_volume: state.envelope.constant_volume,
                envelope_divider: state.envelope.divider,
                envelope_counter: state.envelope.decay_level,
                envelope_volume: state.envelope.volume,
            }
        }
    }

    impl From<&mesen::TriangleState> for TriangleFields {
        fn from(state: &mesen::TriangleState) -> TriangleFields {
            TriangleFields {
                period: state.period,
                sequence_position: state.sequence_position,
                enabled: state.enabled != 0,
                // Named exception `triangle-initial-output-mesen`: the hardware level is
                // derived from the current phase, including before its first timer step.
                output_volume: triangle_level(state.sequence_position),
                linear_counter: state.linear_counter,
                linear_counter_reload: state.linear_counter_reload,
                linear_reload_flag: state.linear_reload_flag != 0,
                length_halt: state.length_counter.halt != 0,
                length_counter: state.length_counter.counter,
                length_reload_value: state.length_counter.reload_value,
            }
        }
    }

    /// NESdev "APU Pulse" sequence lookup table, indexed by duty and sequencer position.
    const DUTY: [[u8; 8]; 4] = [
        [0, 0, 0, 0, 0, 0, 0, 1],
        [0, 0, 0, 0, 0, 0, 1, 1],
        [0, 0, 0, 0, 1, 1, 1, 1],
        [1, 1, 1, 1, 1, 1, 0, 0],
    ];

    /// NESdev "APU Triangle" sequence, indexed by sequencer position.
    const TRIANGLE_SEQUENCE: [u8; 32] = [
        15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11,
        12, 13, 14, 15,
    ];

    fn triangle_level(position: u8) -> u8 {
        TRIANGLE_SEQUENCE[usize::from(position & 0x1f)]
    }

    fn noise_level(state: &mesen::NoiseState) -> u8 {
        if state.length_counter.counter == 0 || state.shift_register & 1 != 0 {
            0
        } else if state.envelope.constant_volume != 0 {
            state.envelope.volume
        } else {
            state.envelope.counter
        }
    }

    /// The documented pulse level for Mesen's state: the envelope volume, unless the sequencer
    /// output is zero, the sweep adder overflows, the length counter is zero or the period is
    /// below 8.
    fn pulse_level(state: &SquareState) -> u8 {
        let period = u32::from(state.period);
        let overflow = state.sweep_negate == 0 && period + (period >> state.sweep_shift) > 0x7ff;
        if period < 8 || overflow || state.length_counter.counter == 0 {
            return 0;
        }
        let volume = if state.envelope.constant_volume != 0 {
            state.envelope.volume
        } else {
            state.envelope.counter
        };
        DUTY[usize::from(state.duty & 3)][usize::from(state.duty_position & 7)] * volume
    }

    /// The field groups compared so far. CPU registers are compared from the first instruction.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Fields {
        cpu: CpuFields,
        irq: bool,
        square: [SquareFields; 2],
        triangle: TriangleFields,
        noise: NoiseFields,
        dmc: DmcFields,
        frame: FrameFields,
    }

    impl From<&mesen::DmcState> for DmcFields {
        fn from(state: &mesen::DmcState) -> DmcFields {
            DmcFields {
                sample_address: state.sample_addr,
                next_sample_address: state.next_sample_addr,
                sample_length: state.sample_length,
                period: state.period,
                timer: state.timer,
                bytes_remaining: state.bytes_remaining,
                looping: state.looped != 0,
                irq_enabled: state.irq_enabled != 0,
                output: state.output_volume,
            }
        }
    }

    impl From<ApuDmcState> for DmcFields {
        fn from(state: ApuDmcState) -> DmcFields {
            DmcFields {
                sample_address: state.sample_address,
                next_sample_address: state.next_sample_address,
                sample_length: state.sample_length,
                period: state.period,
                timer: state.timer,
                bytes_remaining: state.bytes_remaining,
                looping: state.looping,
                irq_enabled: state.irq_enabled,
                output: state.output,
            }
        }
    }

    impl From<&SquareState> for SquareFields {
        fn from(state: &SquareState) -> SquareFields {
            SquareFields {
                duty: state.duty,
                duty_position: state.duty_position,
                period: state.period,
                sweep_enabled: state.sweep_enabled != 0,
                sweep_negate: state.sweep_negate != 0,
                sweep_period: state.sweep_period,
                sweep_shift: state.sweep_shift,
                enabled: state.enabled != 0,
                // Named exception `pulse-output-latch-mesen`: the documented rule, not
                // Mesen's lagging field.
                output_volume: pulse_level(state),
                length_halt: state.length_counter.halt != 0,
                length_counter: state.length_counter.counter,
                length_reload_value: state.length_counter.reload_value,
                envelope_start_flag: state.envelope.start_flag != 0,
                envelope_loop: state.envelope.looped != 0,
                envelope_constant_volume: state.envelope.constant_volume != 0,
                envelope_divider: state.envelope.divider,
                envelope_counter: state.envelope.counter,
                envelope_volume: state.envelope.volume,
            }
        }
    }

    /// Mapping from our diagnostic view to Mesen's `ApuSquareState` fields.
    impl From<PulseState> for SquareFields {
        fn from(state: PulseState) -> SquareFields {
            SquareFields {
                duty: state.duty,
                duty_position: state.sequence_position,
                period: state.period,
                sweep_enabled: state.sweep_enabled,
                sweep_negate: state.sweep_negate,
                sweep_period: state.sweep_divider_period,
                sweep_shift: state.sweep_shift,
                enabled: state.length.enabled,
                output_volume: state.output,
                length_halt: state.length.halt,
                length_counter: state.length.counter,
                length_reload_value: state.length.pending_reload,
                envelope_start_flag: state.envelope.start,
                envelope_loop: state.length.halt,
                envelope_constant_volume: state.envelope.constant_volume,
                envelope_divider: state.envelope.divider,
                envelope_counter: state.envelope.decay_level,
                envelope_volume: state.envelope.volume,
            }
        }
    }

    impl From<&CycleRecord> for Fields {
        fn from(record: &CycleRecord) -> Fields {
            Fields {
                cpu: CpuFields {
                    cycle: record.cpu.cycle_count,
                    pc: record.cpu.pc,
                    a: record.cpu.a,
                    x: record.cpu.x,
                    y: record.cpu.y,
                    sp: record.cpu.sp,
                    ps: record.cpu.ps | 0x20,
                },
                irq: record.cpu.irq_flag != 0,
                square: [(&record.apu.square1).into(), (&record.apu.square2).into()],
                triangle: (&record.apu.triangle).into(),
                noise: (&record.apu.noise).into(),
                dmc: (&record.apu.dmc).into(),
                frame: (&record.apu.frame_counter).into(),
            }
        }
    }

    /// Our machine between a cycle's bus access and its APU clock.
    fn our_fields(machine: &ApuMachine) -> Fields {
        let r = machine.registers();
        machine.with_apu(|apu| Fields {
            cpu: CpuFields {
                cycle: machine.cycle() + 1,
                pc: r.pc,
                a: r.a,
                x: r.x,
                y: r.y,
                sp: r.sp,
                ps: r.p | 0x20,
            },
            irq: apu.irq(),
            square: [0, 1].map(|index| apu.pulse(index).unwrap_or_default().into()),
            triangle: TriangleFields::from(&apu.triangle()),
            noise: apu.noise().into(),
            dmc: apu.dmc().into(),
            frame: apu.frame().into(),
        })
    }

    /// Names the first field group that differs. `cpu` is false during the reset cycles.
    fn first_difference(ours: &Fields, theirs: &Fields, cpu: bool) -> Option<&'static str> {
        if ours.square[0] != theirs.square[0] {
            Some("Square1")
        } else if ours.square[1] != theirs.square[1] {
            Some("Square2")
        } else if ours.triangle != theirs.triangle {
            Some("Triangle")
        } else if ours.noise != theirs.noise {
            Some("Noise")
        } else if ours.dmc != theirs.dmc {
            Some("Dmc")
        } else if ours.frame != theirs.frame {
            Some("FrameCounter")
        } else if ours.irq != theirs.irq {
            Some("CPU IRQ line")
        } else if cpu && ours.cpu != theirs.cpu {
            Some("CPU")
        } else {
            None
        }
    }

    /// Every Mesen field of the tracker's compared set, in a fixed byte order, for hashing.
    fn hash_record(hash: &mut Sha256, record: &CycleRecord) {
        let (cpu, apu) = (&record.cpu, &record.apu);
        hash.update(cpu.cycle_count.to_le_bytes());
        hash.update(cpu.pc.to_le_bytes());
        hash.update([cpu.a, cpu.x, cpu.y, cpu.sp, cpu.ps, cpu.irq_flag]);
        for square in [&apu.square1, &apu.square2] {
            hash.update(square.period.to_le_bytes());
            hash.update([
                square.duty,
                square.duty_position,
                square.sweep_enabled,
                square.sweep_negate,
                square.sweep_period,
                square.sweep_shift,
                square.enabled,
                square.output_volume,
                square.length_counter.halt,
                square.length_counter.counter,
                square.length_counter.reload_value,
                square.envelope.start_flag,
                square.envelope.looped,
                square.envelope.constant_volume,
                square.envelope.divider,
                square.envelope.counter,
                square.envelope.volume,
            ]);
        }
        let (triangle, noise, dmc, frame) =
            (&apu.triangle, &apu.noise, &apu.dmc, &apu.frame_counter);
        hash.update(triangle.period.to_le_bytes());
        hash.update([
            triangle.sequence_position,
            triangle.enabled,
            triangle.output_volume,
            triangle.linear_counter,
            triangle.linear_counter_reload,
            triangle.linear_reload_flag,
            triangle.length_counter.halt,
            triangle.length_counter.counter,
            triangle.length_counter.reload_value,
        ]);
        hash.update(noise.period.to_le_bytes());
        hash.update(noise.shift_register.to_le_bytes());
        hash.update([
            noise.mode_flag,
            noise.enabled,
            noise.output_volume,
            noise.length_counter.halt,
            noise.length_counter.counter,
            noise.length_counter.reload_value,
            noise.envelope.start_flag,
            noise.envelope.looped,
            noise.envelope.constant_volume,
            noise.envelope.divider,
            noise.envelope.counter,
            noise.envelope.volume,
        ]);
        for value in [
            dmc.sample_addr,
            dmc.next_sample_addr,
            dmc.sample_length,
            dmc.period,
            dmc.timer,
            dmc.bytes_remaining,
        ] {
            hash.update(value.to_le_bytes());
        }
        hash.update([dmc.looped, dmc.irq_enabled, dmc.output_volume]);
        hash.update([
            frame.five_step_mode,
            frame.sequence_position,
            frame.irq_enabled,
        ]);
    }

    /// Runs the program on our CPU alone and checks that every tick block starts exactly one
    /// region frame after the previous one.
    fn check_tick_timing(scenario: &Scenario) -> Result<(), Error> {
        let prg = &scenario.rom[16..];
        let mut ram = [0u8; 0x800];
        let mut cpu = Cpu::new();
        let period = u64::from(scenario.region.tick_cycles());
        let first = RESET_CYCLES + u64::from(scenario.init_cycles);
        let mut heads = scenario
            .tick_heads
            .iter()
            .copied()
            .chain([scenario.end])
            .enumerate()
            .peekable();
        let last = first + scenario.tick_heads.len() as u64 * period;
        for cycle in 0..=last {
            let access = cpu
                .next_bus_cycle(MasterTick(cycle))
                .ok_or("CPU stopped in a scenario program")?;
            let address = access.address();
            let data = match access {
                CpuBusCycle::Read(read) => {
                    if read.kind == CpuAccessKind::OpcodeFetch {
                        if let Some(&(index, head)) = heads.peek() {
                            if address == head {
                                let expected = first + index as u64 * period;
                                if cycle != expected {
                                    return Err(format!(
                                        "{}: tick {index} starts at cycle {cycle}, expected {expected}",
                                        scenario.name
                                    )
                                    .into());
                                }
                                heads.next();
                            }
                        }
                    }
                    match address {
                        0x0000..=0x1FFF => ram[usize::from(address & 0x7FF)],
                        0x8000..=0xFFFF => prg[usize::from(address - 0x8000)],
                        _ => 0,
                    }
                }
                CpuBusCycle::Write(write) => {
                    if address < 0x2000 {
                        ram[usize::from(address & 0x7FF)] = write.value;
                    }
                    write.value
                }
            };
            cpu.sample_pins(CpuPins::default());
            cpu.complete_bus_cycle(data);
        }
        if heads.peek().is_some() {
            return Err(format!("{}: not every tick block was reached", scenario.name).into());
        }
        Ok(())
    }

    /// A channel as rebuilt from the event stream alone.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct EventModel {
        shape: Option<ShapeEvent>,
        period: u32,
        volume: u8,
        gate: bool,
        level: u16,
    }

    const EVENT_KINDS: [&str; 8] = [
        "Snapshot",
        "Shape",
        "Period",
        "Volume",
        "Gate",
        "PhaseReset",
        "Chip",
        "DacLevel",
    ];

    /// Position of a payload in the contracts' same-cycle order (Section 3.2), `Snapshot`
    /// first (Section 1.5).
    fn event_rank(payload: &AudioEventPayload) -> Option<usize> {
        Some(match payload {
            AudioEventPayload::Snapshot(_) => 0,
            AudioEventPayload::Shape(_) => 1,
            AudioEventPayload::Period(_) => 2,
            AudioEventPayload::Volume(_) => 3,
            AudioEventPayload::Gate(_) => 4,
            AudioEventPayload::PhaseReset => 5,
            AudioEventPayload::Chip(_) => 6,
            AudioEventPayload::DacLevel(_) => 7,
            _ => return None,
        })
    }

    /// Our side of a comparison: the machine, event-rebuilt channel state, and recent cycles
    /// for a mismatch dump.
    struct Ours {
        machine: ApuMachine,
        mixer: ApuMixer,
        mix: bool,
        pending_events: Vec<nes_hardware::TimedAudioEvent>,
        /// `None` until the channel's `Snapshot` arrives.
        models: [Option<EventModel>; 5],
        history: VecDeque<(Fields, Fields)>,
        /// Cycles where a Mesen pulse `OutputVolume` differs from the documented rule.
        latch_exceptions: u64,
        /// Cycles where Mesen's triangle level differs from its documented sequence phase.
        triangle_exceptions: u64,
        /// Cycles where Mesen's noise `OutputVolume` differs from the current-state gate rule.
        noise_latch_exceptions: u64,
        /// The Mesen shift register starts at 1; compare it once the first timer clock advances it.
        noise_shift_ready: bool,
        /// Samples excluded before the first Mesen noise timer-clock transition.
        noise_power_on_cycles: u64,
        status_reads: u64,
        status_irq_set_reads: u64,
        status_irq_clear_reads: u64,
        status_active_reads: u64,
        /// Events seen per kind, indexed like `EVENT_KINDS`.
        event_counts: [u64; 8],
    }

    impl Ours {
        fn new(scenario: &Scenario, mix: bool) -> Result<Ours, Error> {
            let profile = match scenario.region {
                Region::Ntsc => ClockProfile::ntsc(),
                Region::Pal => ClockProfile::pal(),
            };
            let mut machine = ApuMachine::new(&scenario.rom, profile)?;
            let mut pending_events = Vec::new();
            machine.drain_events(|event| pending_events.push(event));
            let mut mixer = ApuMixer::default();
            for event in &pending_events {
                mixer.consume(event)?;
            }
            Ok(Ours {
                machine,
                mixer,
                mix,
                pending_events,
                models: [None; 5],
                history: VecDeque::with_capacity(HISTORY + 1),
                latch_exceptions: 0,
                triangle_exceptions: 0,
                noise_latch_exceptions: 0,
                noise_shift_ready: false,
                noise_power_on_cycles: 0,
                status_reads: 0,
                status_irq_set_reads: 0,
                status_irq_clear_reads: 0,
                status_active_reads: 0,
                event_counts: [0; 8],
            })
        }

        /// Runs one of our cycles against Mesen's record of the same cycle, then checks the
        /// cycle's events.
        fn compare(&mut self, record: &CycleRecord, cpu: bool) -> Result<(), String> {
            let Some(access) = self.machine.begin_cycle()? else {
                return Err("CPU unexpectedly entered reset-held state".into());
            };
            if matches!(access, CpuBusCycle::Read(read) if read.address == 0x4015) {
                let ours = self
                    .machine
                    .bus_data()
                    .ok_or("no data for the $4015 status read")?;
                if ours & 0xDF != record.value & 0xDF {
                    return Err(format!(
                        "$4015 status read differs at Mesen cycle {}: ours {ours:#04X}, Mesen {:#04X}",
                        record.cpu.cycle_count,
                        record.value
                    ));
                }
                self.status_reads += 1;
                self.status_irq_set_reads += u64::from(record.value & 0x40 != 0);
                self.status_irq_clear_reads += u64::from(record.value & 0x40 == 0);
                self.status_active_reads += u64::from(record.value & 0x0F != 0);
            }
            let ours = our_fields(&self.machine);
            let mut theirs = Fields::from(record);
            if !self.noise_shift_ready && record.apu.noise.shift_register == 1 {
                self.noise_power_on_cycles += 1;
            }
            self.noise_shift_ready |= record.apu.noise.shift_register != 1;
            if !self.noise_shift_ready {
                theirs.noise.shift_register = ours.noise.shift_register;
                theirs.noise.output_volume = ours.noise.output_volume;
            }
            for square in [&record.apu.square1, &record.apu.square2] {
                self.latch_exceptions += u64::from(square.output_volume != pulse_level(square));
            }
            self.triangle_exceptions += u64::from(
                record.apu.triangle.output_volume
                    != triangle_level(record.apu.triangle.sequence_position),
            );
            self.noise_latch_exceptions +=
                u64::from(record.apu.noise.output_volume != noise_level(&record.apu.noise));
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back((ours, theirs));
            // Mesen records intermediate CPU microstate on its internal DMA cycles; the
            // CPU state is compared on cycles with a recorded bus operation.
            if let Some(group) = first_difference(&ours, &theirs, cpu && record.operation != 0xFF) {
                return Err(format!(
                    "{group} differs at Mesen cycle {} (Mesen op {:#04X} ${:04X}; ours {access:?})",
                    record.cpu.cycle_count, record.operation, record.address
                ));
            }
            if self.mix {
                let apu = &record.before_bus_apu;
                let pulse = f64::from(pulse_level(&apu.square1) + pulse_level(&apu.square2));
                let tnd = f64::from(triangle_level(apu.triangle.sequence_position)) / 8227.0
                    + f64::from(noise_level(&apu.noise)) / 12241.0
                    + f64::from(apu.dmc.output_volume) / 22638.0;
                let expected = if pulse == 0.0 {
                    0.0
                } else {
                    95.88 / (8128.0 / pulse + 100.0)
                } + if tnd == 0.0 {
                    0.0
                } else {
                    159.79 / (1.0 / tnd + 100.0)
                };
                let actual = self.mixer.output();
                if (actual - expected).abs() > 1e-12 {
                    return Err(format!(
                        "mix differs at Mesen cycle {}: {actual} vs {expected}",
                        record.cpu.cycle_count
                    ));
                }
            }
            self.machine.end_cycle()?;
            self.check_events(access)
                .map_err(|error| format!("{error} at Mesen cycle {}", record.cpu.cycle_count))
        }

        /// The events of one completed cycle: all stamped with the cycle's tick, in the fixed
        /// order per channel, at most `MAX_EVENTS_PER_CALL` from the clock, one `PhaseReset`
        /// exactly when the cycle wrote `$4003`/`$4007`, and the state rebuilt from them equals
        /// each implemented channel's diagnostic view after the clock.
        fn check_events(&mut self, access: CpuBusCycle) -> Result<(), String> {
            let (at, written) = match access {
                CpuBusCycle::Read(read) => (read.at, None),
                CpuBusCycle::Write(write) => (write.at, Some(write.address)),
            };
            let mut events = std::mem::take(&mut self.pending_events);
            self.machine.drain_events(|event| events.push(event));
            for event in &events {
                self.mixer
                    .consume(event)
                    .map_err(|error| error.to_string())?;
            }
            let (mut last_rank, mut resets, mut clocked) = ([None::<usize>; 5], [0u32; 5], 0);
            for event in &events {
                let index = usize::from(event.channel.index);
                if event.channel.chip != ChipId::Apu || index >= 5 {
                    return Err(format!("event for unexpected channel {:?}", event.channel));
                }
                if event.at != at {
                    return Err(format!(
                        "event stamped {:?}, expected the cycle's {at:?}",
                        event.at
                    ));
                }
                let rank = event_rank(&event.payload)
                    .ok_or_else(|| format!("unexpected payload {:?}", event.payload))?;
                if last_rank[index].is_some_and(|last| rank <= last) {
                    return Err(format!(
                        "channel {index} event {} out of the fixed order",
                        EVENT_KINDS[rank]
                    ));
                }
                last_rank[index] = Some(rank);
                self.event_counts[rank] += 1;
                clocked += usize::from(rank != 0);
                let model = &mut self.models[index];
                match (event.payload, model.as_mut()) {
                    (AudioEventPayload::Snapshot(snapshot), _) => {
                        let shape = match (index, snapshot.shape) {
                            (0 | 1, Some(shape @ ShapeEvent::Duty(_))) => Some(shape),
                            (0 | 1, _) => {
                                return Err(format!("pulse {} snapshot without a duty", index + 1));
                            }
                            (2, None) => None,
                            (2, Some(shape)) => {
                                return Err(format!("triangle snapshot has shape {shape:?}"));
                            }
                            (3, Some(shape @ ShapeEvent::NoiseMode { .. })) => Some(shape),
                            (3, _) => return Err("noise snapshot without NoiseMode".into()),
                            (4, None) => None,
                            (4, Some(shape)) => {
                                return Err(format!("DMC snapshot has shape {shape:?}"));
                            }
                            _ => return Err(format!("invalid APU channel index {index}")),
                        };
                        *model = Some(EventModel {
                            shape,
                            period: snapshot.period,
                            volume: snapshot.volume,
                            gate: snapshot.gate,
                            level: snapshot.dac_level,
                        });
                    }
                    (_, None) => {
                        return Err(format!("channel {index} event before its Snapshot"));
                    }
                    (AudioEventPayload::Shape(ShapeEvent::Duty(duty)), Some(m)) if index < 2 => {
                        m.shape = Some(ShapeEvent::Duty(duty));
                    }
                    (AudioEventPayload::Shape(shape @ ShapeEvent::NoiseMode { .. }), Some(m))
                        if index == 3 =>
                    {
                        m.shape = Some(shape);
                    }
                    (AudioEventPayload::Period(period), Some(m)) => m.period = period,
                    (AudioEventPayload::Volume(volume), Some(m)) if index < 2 || index == 3 => {
                        m.volume = volume;
                    }
                    (AudioEventPayload::Gate(gate), Some(m)) => m.gate = gate,
                    (AudioEventPayload::PhaseReset, Some(_)) if index < 2 => {
                        resets[index] += 1;
                    }
                    (AudioEventPayload::DacLevel(level), Some(m)) => m.level = level,
                    (payload, Some(_)) => {
                        return Err(format!("unexpected pulse payload {payload:?}"));
                    }
                }
            }
            if clocked > MAX_EVENTS_PER_CALL {
                return Err(format!(
                    "{clocked} events from one clock, bound {MAX_EVENTS_PER_CALL}"
                ));
            }
            for (index, resets) in resets.into_iter().enumerate() {
                let expected = u32::from(index < 2 && written == Some(0x4003 + 4 * index as u16));
                if resets != expected {
                    return Err(format!(
                        "channel {index} has {resets} PhaseReset events, expected {expected}"
                    ));
                }
                let expected = if index < 2 {
                    let state = self
                        .machine
                        .with_apu(|apu| apu.pulse(index))
                        .ok_or("no pulse diagnostic view")?;
                    EventModel {
                        shape: Some(ShapeEvent::Duty(state.duty)),
                        period: u32::from(state.period),
                        volume: state.volume,
                        gate: state.gate,
                        level: u16::from(state.output),
                    }
                } else if index == 2 {
                    let state = self.machine.with_apu(|apu| apu.triangle());
                    EventModel {
                        shape: None,
                        period: u32::from(state.period),
                        volume: state.volume,
                        gate: state.gate,
                        level: u16::from(state.output),
                    }
                } else if index == 3 {
                    let state = self.machine.with_apu(|apu| apu.noise());
                    EventModel {
                        shape: Some(ShapeEvent::NoiseMode {
                            short: state.short_mode,
                        }),
                        period: u32::from(state.period),
                        volume: state.volume,
                        gate: state.gate,
                        level: u16::from(state.output),
                    }
                } else {
                    let state = self.machine.with_apu(|apu| apu.dmc());
                    EventModel {
                        shape: None,
                        period: u32::from(state.period),
                        volume: 0,
                        gate: state.gate,
                        level: u16::from(state.output),
                    }
                };
                let rebuilt =
                    self.models[index].ok_or_else(|| format!("channel {index} has no Snapshot"))?;
                if rebuilt != expected {
                    return Err(format!(
                        "channel {index} state from events {rebuilt:?} differs from its diagnostic view {expected:?}"
                    ));
                }
            }
            Ok(())
        }

        fn dump(&self, path: &Path) -> Result<(), Error> {
            let mut text = String::new();
            for (ours, theirs) in &self.history {
                writeln!(
                    text,
                    "{{\"mesen_cycle\":{},\"ours\":\"{ours:?}\",\"mesen\":\"{theirs:?}\"}}",
                    theirs.cpu.cycle
                )?;
            }
            fs::write(path, text)?;
            Ok(())
        }
    }

    struct Outcome {
        cycles: u64,
        sha256: String,
        seconds: f64,
        mismatch: Option<String>,
        latch_exceptions: u64,
        triangle_exceptions: u64,
        noise_latch_exceptions: u64,
        noise_power_on_cycles: u64,
        status_reads: u64,
        status_irq_set_reads: u64,
        status_irq_clear_reads: u64,
        status_active_reads: u64,
        event_counts: [u64; 8],
    }

    /// Runs one scenario on Mesen, and on our machine when `compare` is set.
    fn run_scenario(
        mesen: &mut Mesen,
        scenario: &Scenario,
        directory: &Path,
        compare: bool,
        mix: bool,
    ) -> Result<Outcome, Error> {
        let stem = format!("{}-{}", scenario.name, scenario.region.name());
        let rom = directory.join(format!("{stem}.nes"));
        fs::write(&rom, &scenario.rom)?;
        let started = Instant::now();
        let reset = mesen.power_on(&rom)?;
        // Mesen's rounded CPU clock rates.
        let expected_rate = match scenario.region {
            Region::Ntsc => 1_789_773,
            Region::Pal => 1_662_607,
        };
        if mesen.clock_rate() != expected_rate {
            return Err(format!(
                "{stem}: Mesen runs at {} Hz, expected {expected_rate}",
                mesen.clock_rate()
            )
            .into());
        }

        let mut hash = Sha256::new();
        let mut ours = if compare {
            Some(Ours::new(scenario, mix)?)
        } else {
            None
        };
        let mut mismatch = None;
        // Mesen's reset cycle 0 has no counterpart; cycles 1-7 are our reset cycles 0-6.
        for record in &reset {
            hash_record(&mut hash, record);
        }
        if let Some(ours) = &mut ours {
            for record in &reset[1..] {
                if let Err(error) = ours.compare(record, false) {
                    mismatch = Some(error);
                    break;
                }
            }
        }

        let period = u64::from(scenario.region.tick_cycles());
        let first_tick = mesen::POWER_ON_CYCLE + 1 + u64::from(scenario.init_cycles);
        let total = scenario.program_cycles();
        let (mut done, mut next_head) = (0u64, 0usize);
        while done < total && mismatch.is_none() {
            let batch = (total - done + 1).min(u64::from(mesen::BATCH)) as u32;
            for record in mesen.run(batch)? {
                if done == total {
                    break;
                }
                let cycle = mesen::POWER_ON_CYCLE + 1 + done;
                if record.cpu.cycle_count != cycle {
                    return Err(format!(
                        "{stem}: Mesen recorded cycle {}, expected {cycle}",
                        record.cpu.cycle_count
                    )
                    .into());
                }
                if record.operation == mesen::OPERATION_EXEC_OPCODE
                    && scenario.tick_heads.get(next_head) == Some(&record.address)
                {
                    let expected = first_tick + next_head as u64 * period;
                    // DMC DMA steals CPU cycles, so the generated ROM's tick opcode can
                    // move past its no-DMA arithmetic deadline; both cores remain cycle-compared.
                    if scenario.family != "dmc" && cycle != expected {
                        return Err(format!(
                            "{stem}: Mesen starts tick {next_head} at cycle {cycle}, expected {expected}"
                        )
                        .into());
                    }
                    next_head += 1;
                }
                hash_record(&mut hash, record);
                if let Some(ours) = &mut ours {
                    if let Err(error) = ours.compare(record, true) {
                        mismatch = Some(error);
                        break;
                    }
                }
                done += 1;
            }
        }
        if compare && scenario.family == "oam" && mismatch.is_none() {
            let machine = ours.as_ref().expect("comparison creates our machine");
            let expected_page = scenario
                .expected_oam_page
                .ok_or("OAM scenario has no expected source page")?;
            let expected_requests = scenario
                .expected_oam_requests
                .ok_or("OAM scenario has no expected request count")?;
            let (requests, reads, writes, first_read, last_read) = machine.machine.oam_summary();
            if requests != expected_requests
                || reads != 256
                || writes != 256
                || first_read != Some(u16::from(expected_page) << 8)
                || last_read != Some((u16::from(expected_page) << 8) | 0x00FF)
            {
                return Err(format!(
                    "{}: OAM saw {requests} $4014 writes and copied {reads} reads/{writes} writes from {first_read:?}..{last_read:?}, expected {expected_requests} requests and 256 reads/writes from page {expected_page:#04X}",
                    scenario.name,
                )
                .into());
            }
        }
        if mismatch.is_none() && next_head != scenario.tick_heads.len() {
            return Err(format!("{stem}: Mesen did not reach every tick block").into());
        }
        if let (Some(ours), Some(_)) = (&ours, &mismatch) {
            ours.dump(&directory.join(format!("{stem}.mismatch.jsonl")))?;
        }
        Ok(Outcome {
            cycles: reset.len() as u64 + done,
            sha256: format!("{:x}", hash.finalize()),
            seconds: started.elapsed().as_secs_f64(),
            mismatch,
            latch_exceptions: ours.as_ref().map_or(0, |ours| ours.latch_exceptions),
            triangle_exceptions: ours.as_ref().map_or(0, |ours| ours.triangle_exceptions),
            noise_latch_exceptions: ours.as_ref().map_or(0, |ours| ours.noise_latch_exceptions),
            noise_power_on_cycles: ours.as_ref().map_or(0, |ours| ours.noise_power_on_cycles),
            status_reads: ours.as_ref().map_or(0, |ours| ours.status_reads),
            status_irq_set_reads: ours.as_ref().map_or(0, |ours| ours.status_irq_set_reads),
            status_irq_clear_reads: ours.as_ref().map_or(0, |ours| ours.status_irq_clear_reads),
            status_active_reads: ours.as_ref().map_or(0, |ours| ours.status_active_reads),
            event_counts: ours.map_or([0; 8], |ours| ours.event_counts),
        })
    }

    fn inspect_nsf_mapper_state(path: &Path, chip: &str, cycles: u32) -> Result<(), Error> {
        if chip != "vrc6" {
            return Err(format!("unsupported inspection chip {chip}").into());
        }
        if cycles == 0 || cycles > BATCH {
            return Err(format!("inspection cycles must be between 1 and {BATCH}").into());
        }
        let root = nsfplay::repo_root();
        let mut mesen = Mesen::open(&root)?;
        mesen.power_on(path)?;
        mesen.run(cycles)?;
        let entries = mesen.mapper_state_entries()?;
        let fields = vrc6_fields(&entries)?;
        println!(
            "Mesen VRC6 mapper state after {cycles} CPU cycles ({} entries): {fields:#?}",
            entries.len()
        );
        Ok(())
    }

    pub fn run() -> Result<bool, Error> {
        let mut args = std::env::args().skip(1);
        let (mut mode, mut family, mut region) = (None, None, None);
        let (mut inspect_nsf, mut chip) = (None, None);
        let mut inspect_cycles = 10_000_u32;
        let mut mix = false;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--capture-only" => mode = Some(false),
                "--compare" => mode = Some(true),
                "--mix" => {
                    mode = Some(true);
                    mix = true;
                }
                "--family" => family = Some(args.next().ok_or("--family needs a value")?),
                "--inspect-nsf" => {
                    inspect_nsf = Some(PathBuf::from(
                        args.next().ok_or("--inspect-nsf needs a path")?,
                    ))
                }
                "--chip" => chip = Some(args.next().ok_or("--chip needs a value")?),
                "--cycles" => {
                    inspect_cycles = args
                        .next()
                        .ok_or("--cycles needs a value")?
                        .parse()
                        .map_err(|error| format!("invalid --cycles value: {error}"))?
                }
                "--region" => {
                    region = Some(match args.next().as_deref() {
                        Some("ntsc") => Region::Ntsc,
                        Some("pal") => Region::Pal,
                        _ => return Err("--region needs ntsc or pal".into()),
                    })
                }
                option => return Err(format!("unknown option {option}").into()),
            }
        }
        if let Some(path) = inspect_nsf {
            if mode.is_some() || family.is_some() || region.is_some() {
                return Err("--inspect-nsf cannot be combined with scenario options".into());
            }
            let chip = chip.ok_or("--inspect-nsf requires --chip")?;
            inspect_nsf_mapper_state(&path, &chip, inspect_cycles)?;
            return Ok(true);
        }
        if chip.is_some() || inspect_cycles != 10_000 {
            return Err("--chip and --cycles require --inspect-nsf".into());
        }
        let compare = mode.ok_or("--capture-only or --compare is required")?;
        let family = family.ok_or("--family is required")?;
        if !FAMILIES.contains(&family.as_str()) {
            return Err(format!("unknown family {family}; expected one of {FAMILIES:?}").into());
        }
        let region = region.ok_or("--region is required")?;
        let root = nsfplay::repo_root();
        let directory = root
            .join("_local")
            .join("runtime-tests")
            .join("mesen-state")
            .join(&family);
        fs::create_dir_all(&directory)?;

        let scenarios = if family == "oam" {
            apu_scenario::build_oam_family(region)?
        } else {
            nsf_gen::family(&family)
                .iter()
                .map(|spec| apu_scenario::build(spec, region))
                .collect::<Result<Vec<_>, _>>()?
        };
        for scenario in &scenarios {
            check_tick_timing(scenario)?;
        }
        let cases: usize = scenarios.iter().map(|s| s.cases.len()).sum();
        println!(
            "{} scenarios, {cases} cases, {} tick blocks of {} CPU cycles each (checked on our CPU)",
            scenarios.len(),
            scenarios.iter().map(|s| s.tick_heads.len()).sum::<usize>(),
            region.tick_cycles()
        );

        let mut mesen = Mesen::open(&root)?;
        println!("MesenCore.dll SHA-256 {}", mesen.dll_sha256);
        let (
            mut cycles,
            mut failed,
            mut seconds,
            mut latch_exceptions,
            mut triangle_exceptions,
            mut noise_latch_exceptions,
            mut noise_power_on_cycles,
            mut status_reads,
            mut status_irq_set_reads,
            mut status_irq_clear_reads,
            mut status_active_reads,
        ) = (
            0u64, 0usize, 0f64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64,
        );
        let mut event_counts = [0u64; 8];
        for scenario in &scenarios {
            let outcome = run_scenario(&mut mesen, scenario, &directory, compare, mix)?;
            cycles += outcome.cycles;
            seconds += outcome.seconds;
            latch_exceptions += outcome.latch_exceptions;
            triangle_exceptions += outcome.triangle_exceptions;
            noise_latch_exceptions += outcome.noise_latch_exceptions;
            noise_power_on_cycles += outcome.noise_power_on_cycles;
            status_reads += outcome.status_reads;
            status_irq_set_reads += outcome.status_irq_set_reads;
            status_irq_clear_reads += outcome.status_irq_clear_reads;
            status_active_reads += outcome.status_active_reads;
            for (total, count) in event_counts.iter_mut().zip(outcome.event_counts) {
                *total += count;
            }
            let stem = format!("{}-{}", scenario.name, region.name());
            match &outcome.mismatch {
                Some(error) => {
                    failed += 1;
                    println!("MISMATCH {stem}: {error} (after {} cycles)", outcome.cycles);
                }
                None => println!(
                    "{} {stem}: {} cycles, Mesen SHA-256 {}",
                    if compare { "MATCH" } else { "CAPTURED" },
                    outcome.cycles,
                    outcome.sha256
                ),
            }
        }
        println!(
            "{cases} cases, {cycles} CPU cycles, {:.0} cycles/s",
            cycles as f64 / seconds
        );
        if compare {
            if family == "frame" {
                println!(
                    "STATUS $4015 reads checked: {status_reads}, IRQ set: {status_irq_set_reads}, IRQ clear: {status_irq_clear_reads}, active channel: {status_active_reads}"
                );
                if status_reads == 0
                    || status_irq_set_reads == 0
                    || status_irq_clear_reads == 0
                    || status_active_reads == 0
                {
                    return Err("frame family did not cover the expected $4015 status bits".into());
                }
            }
            if family == "pulse" {
                println!(
                    "EXCEPTION pulse-output-latch-mesen: Mesen's pulse level lags the documented gates on {latch_exceptions} channel-cycles"
                );
            }
            if family == "triangle" {
                println!(
                    "EXCEPTION triangle-initial-output-mesen: Mesen's output differs from the phase-derived level on {triangle_exceptions} channel-cycles"
                );
            }
            if family == "noise" {
                println!(
                    "EXCEPTION noise-output-latch-mesen: Mesen's noise level lags the documented gates on {noise_latch_exceptions} channel-cycles"
                );
                println!(
                    "EXCEPTION noise-lfsr-power-on-mesen: deferred shift-register comparison for {noise_power_on_cycles} initial channel-cycles"
                );
            }
            let counts: Vec<String> = EVENT_KINDS
                .iter()
                .zip(event_counts)
                .map(|(kind, count)| format!("{kind}={count}"))
                .collect();
            println!("EVENTS {}", counts.join(" "));
        }
        if failed == 0 {
            println!(
                "PASS: {} {family} {} scenarios",
                if compare {
                    "zero mismatches in"
                } else {
                    "captured"
                },
                region.name()
            );
        } else {
            println!("FAIL: {failed} of {} scenarios differ", scenarios.len());
        }
        Ok(failed == 0)
    }
}

#[cfg(windows)]
fn main() {
    let code = match probe::run() {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error) => {
            eprintln!("FAIL: {error}");
            1
        }
    };
    // The Mesen core's worker threads can outlive `main`; leave explicitly.
    std::process::exit(code);
}
