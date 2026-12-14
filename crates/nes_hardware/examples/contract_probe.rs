//! Contract probe for `nes_hardware`: clock accumulation, play-tick deadlines, output-frame
//! boundaries, event-window ordering, bounded-sink backpressure and chip identity.
//!
//! Run: `cargo run --release -p nes_hardware --example contract_probe`
//! Exits nonzero if any section fails.

use std::process::ExitCode;

use nes_hardware::{
    check_event_window, AudioEventPayload, AudioEventSink, AudioSinkError, BoundedEventBuffer,
    ChannelId, ChipId, ClockProfile, DeadlineSchedule, EventOrderError, MasterTick, ProfileError,
    Ratio, Region, TimedAudioEvent, MAX_EVENTS_PER_CPU_CYCLE,
};

type Check = Result<String, String>;
type Section = (&'static str, fn() -> Check);

fn ensure(condition: bool, message: impl FnOnce() -> String) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message())
    }
}

/// CPU cycles starting strictly before the master tick at `seconds`, computed independently.
fn expected_cpu_cycles(profile: &ClockProfile, seconds: u64) -> u64 {
    let master = u128::from(seconds) * u128::from(profile.master_hz.num())
        / u128::from(profile.master_hz.den());
    master.div_ceil(u128::from(profile.cpu_divisor)) as u64
}

fn clock_accumulation() -> Check {
    let ntsc = ClockProfile::ntsc();
    let pal = ClockProfile::pal();
    ensure(
        ntsc.cpu_hz() == Ratio::new(236_250_000, 132).unwrap(),
        || format!("NTSC cpu_hz {:?}", ntsc.cpu_hz()),
    )?;
    ensure(pal.cpu_hz() == Ratio::new(53_203_425, 32).unwrap(), || {
        format!("PAL cpu_hz {:?}", pal.cpu_hz())
    })?;
    ensure(ClockProfile::for_region(Region::Pal) == pal, || {
        "for_region(Pal) mismatch".into()
    })?;

    let mut lines = Vec::new();
    for (name, profile, low, high) in [
        ("NTSC", ntsc, 1_789_772u64, 1_789_773u64),
        ("PAL", pal, 1_662_607, 1_662_608),
    ] {
        let mut previous = 0u64;
        for second in 1..=3_600u64 {
            let tick = MasterTick(profile.master_ticks_for_micros(second * 1_000_000));
            let total = profile.cpu_cycles_before(tick);
            let expected = expected_cpu_cycles(&profile, second);
            ensure(total == expected, || {
                format!("{name} second {second}: {total} cycles, expected {expected}")
            })?;
            let step = total - previous;
            ensure(step == low || step == high, || {
                format!("{name} second {second}: {step} cycles in one second")
            })?;
            previous = total;
        }
        let start = profile.cpu_cycle_start(1_000);
        ensure(profile.cpu_cycles_before(start) == 1_000, || {
            format!("{name}: cycles_before(cycle_start(1000)) != 1000")
        })?;
        ensure(
            profile.cpu_cycles_before(start.saturating_add(1)) == 1_001,
            || format!("{name}: cycles_before(start+1) != 1001"),
        )?;
        lines.push(format!("{name} 1h={previous}"));
    }

    ensure(
        Ratio::new(1, 0) == Err(ProfileError::ZeroDenominator),
        || "Ratio::new(1,0) accepted".into(),
    )?;
    ensure(
        ClockProfile::custom(Region::Ntsc, Ratio::integer(1).unwrap(), 0, 2)
            == Err(ProfileError::ZeroDivisor),
        || "custom profile with zero divisor accepted".into(),
    )?;
    Ok(lines.join(", "))
}

fn deadlines() -> Check {
    let mut lines = Vec::new();
    for (name, profile, period) in [
        ("NTSC", ClockProfile::ntsc(), 16_639u32),
        ("NTSC", ClockProfile::ntsc(), 16_666),
        ("NTSC", ClockProfile::ntsc(), 16_640),
        ("PAL", ClockProfile::pal(), 19_997),
        ("PAL", ClockProfile::pal(), 20_000),
    ] {
        let origin = MasterTick(12 * 7);
        let schedule = DeadlineSchedule::new(origin, period, profile);
        let exact_num = u128::from(period) * u128::from(profile.master_hz.num());
        let exact_den = u128::from(profile.master_hz.den()) * 1_000_000;
        let floor = (exact_num / exact_den) as u64;
        let ceil = exact_num.div_ceil(exact_den) as u64;
        ensure(schedule.deadline(0) == origin, || {
            format!("{name} {period}: deadline(0) != origin")
        })?;
        ensure(schedule.deadlines_reached(MasterTick(0)) == 0, || {
            format!("{name} {period}: deadlines before origin")
        })?;
        let mut previous = schedule.deadline(0);
        for k in 1..=200_000u64 {
            let current = schedule.deadline(k);
            let diff = current.0 - previous.0;
            ensure(diff == floor || diff == ceil, || {
                format!("{name} {period}: deadline {k} step {diff} not in [{floor},{ceil}]")
            })?;
            if k % 997 == 0 || k < 64 {
                ensure(schedule.deadlines_reached(current) == k + 1, || {
                    format!("{name} {period}: deadlines_reached(deadline({k})) wrong")
                })?;
                ensure(
                    schedule.deadlines_reached(MasterTick(current.0 - 1)) == k,
                    || format!("{name} {period}: deadlines_reached(deadline({k})-1) wrong"),
                )?;
            }
            previous = current;
        }
        // Closed form has no drift after a simulated hour of play ticks.
        let k = 3_600u64 * 1_000_000 / u64::from(period);
        let expected = origin.0 + (u128::from(k) * exact_num / exact_den) as u64;
        ensure(schedule.deadline(k).0 == expected, || {
            format!("{name} {period}: deadline({k}) drifted")
        })?;
        let cpu_period = exact_num as f64 / exact_den as f64 / f64::from(profile.cpu_divisor);
        lines.push(format!(
            "{name} {period}us={floor}..{ceil}t ({cpu_period:.1} cpu)"
        ));
    }
    Ok(lines.join(", "))
}

fn frame_boundaries() -> Check {
    for profile in [ClockProfile::ntsc(), ClockProfile::pal()] {
        for rate in [44_100u32, 48_000, 96_000] {
            for tick in (0..50_000_000u64).step_by(9_973) {
                let f = profile.frames_before(MasterTick(tick), rate);
                ensure(profile.master_ticks_for_frames(f, rate) <= tick, || {
                    format!(
                        "{:?} {rate}: frame {f} starts after tick {tick}",
                        profile.region
                    )
                })?;
                ensure(profile.master_ticks_for_frames(f + 1, rate) >= tick, || {
                    format!(
                        "{:?} {rate}: frame {} starts before tick {tick}",
                        profile.region,
                        f + 1
                    )
                })?;
            }
            let one_second = MasterTick(profile.master_ticks_for_micros(1_000_000));
            let frames = profile.frames_before(one_second, rate);
            ensure(frames.abs_diff(u64::from(rate)) <= 1, || {
                format!("{:?} {rate}: {frames} frames in one second", profile.region)
            })?;
        }
    }
    Ok("NTSC/PAL x 44.1k/48k/96k consistent".into())
}

fn event(at: u64, index: u8) -> TimedAudioEvent {
    TimedAudioEvent::new(
        MasterTick(at),
        ChannelId::new(ChipId::Apu, index % 5),
        AudioEventPayload::DacLevel(u16::from(index)),
    )
}

fn event_windows() -> Check {
    let ok = [
        event(10, 0),
        event(10, 1),
        event(10, 2),
        event(11, 0),
        event(19, 3),
    ];
    check_event_window(&ok, MasterTick(10), MasterTick(20)).map_err(|e| e.to_string())?;
    check_event_window(&[], MasterTick(20), MasterTick(20)).map_err(|e| e.to_string())?;

    let decreasing = [event(12, 0), event(11, 1)];
    let at_end = [event(12, 0), event(20, 1)];
    let before = [event(9, 0)];
    let cases: [(&[TimedAudioEvent], u64, u64, &str); 4] = [
        (&decreasing, 10, 20, "decreasing"),
        (&at_end, 10, 20, "at-end"),
        (&before, 10, 20, "before-start"),
        (&[], 20, 10, "end-decreased"),
    ];
    for (events, start, end, label) in cases {
        let result = check_event_window(events, MasterTick(start), MasterTick(end));
        let matched = matches!(
            (label, result),
            (
                "decreasing",
                Err(EventOrderError::Decreasing { index: 1, .. })
            ) | (
                "at-end",
                Err(EventOrderError::AtOrAfterEnd { index: 1, .. })
            ) | (
                "before-start",
                Err(EventOrderError::BeforeStart { index: 0, .. })
            ) | ("end-decreased", Err(EventOrderError::EndDecreased { .. }))
        );
        ensure(matched, || format!("{label}: got {result:?}"))?;
    }
    Ok("equal ticks accepted; 4 violations rejected".into())
}

/// A resumable producer: CPU cycle `n` emits `n * 37 % 65` events (0..=64), stamped at the
/// cycle start. Progress lives outside the sink so a stop never loses or repeats work.
struct Producer {
    profile: ClockProfile,
    next_cycle: u64,
}

impl Producer {
    fn events_in(cycle: u64) -> u64 {
        cycle * 37 % (MAX_EVENTS_PER_CPU_CYCLE as u64 + 1)
    }

    fn run_cycle(&mut self, sink: &mut dyn AudioEventSink) -> Result<(), AudioSinkError> {
        let at = self.profile.cpu_cycle_start(self.next_cycle);
        for i in 0..Self::events_in(self.next_cycle) {
            sink.push(TimedAudioEvent::new(
                at,
                ChannelId::new(ChipId::Apu, (i % 5) as u8),
                AudioEventPayload::Period(((self.next_cycle << 8) | i) as u32),
            ))?;
        }
        self.next_cycle += 1;
        Ok(())
    }

    /// Runs until `end_cycle` (true) or until the sink cannot take a worst-case cycle (false).
    fn run_until(
        &mut self,
        end_cycle: u64,
        sink: &mut dyn AudioEventSink,
    ) -> Result<bool, AudioSinkError> {
        while self.next_cycle < end_cycle {
            if !sink.can_start_cpu_cycle() {
                return Ok(false);
            }
            self.run_cycle(sink)?;
        }
        Ok(true)
    }
}

fn backpressure() -> Check {
    let profile = ClockProfile::ntsc();
    let cycles = 20_000u64;

    let mut reference = BoundedEventBuffer::with_capacity(2_000_000);
    let mut producer = Producer {
        profile,
        next_cycle: 0,
    };
    ensure(
        producer.run_until(cycles, &mut reference) == Ok(true),
        || "reference run stopped".into(),
    )?;
    let reference: Vec<TimedAudioEvent> = reference.drain().collect();

    for capacity in [MAX_EVENTS_PER_CPU_CYCLE, 65, 100, 1_000] {
        let mut buffer = BoundedEventBuffer::with_capacity(capacity);
        let mut producer = Producer {
            profile,
            next_cycle: 0,
        };
        let mut collected = Vec::with_capacity(reference.len());
        let mut stops = 0u64;
        let mut window_start = MasterTick(0);
        loop {
            let done = producer
                .run_until(cycles, &mut buffer)
                .map_err(|e| format!("capacity {capacity}: producer hit {e}"))?;
            let end = profile.cpu_cycle_start(producer.next_cycle);
            check_event_window(buffer.as_slice(), window_start, end)
                .map_err(|e| format!("capacity {capacity}: {e}"))?;
            window_start = end;
            collected.extend(buffer.drain());
            if done {
                break;
            }
            stops += 1;
        }
        ensure(collected == reference, || {
            format!(
                "capacity {capacity}: {} events, reference {}",
                collected.len(),
                reference.len()
            )
        })?;
        ensure(stops > 0, || {
            format!("capacity {capacity}: never applied backpressure")
        })?;
    }

    let mut full = BoundedEventBuffer::with_capacity(2);
    full.push(event(0, 0)).map_err(|e| e.to_string())?;
    full.push(event(0, 1)).map_err(|e| e.to_string())?;
    ensure(full.push(event(0, 2)) == Err(AudioSinkError::Full), || {
        "push into full buffer accepted".into()
    })?;
    ensure(full.len() == 2 && full.remaining_capacity() == 0, || {
        "full push changed the buffer".into()
    })?;
    Ok(format!(
        "{} events identical across 4 capacities; full push rejected",
        reference.len()
    ))
}

fn chip_identity() -> Check {
    for (value, chip) in ChipId::ALL.iter().enumerate() {
        ensure(chip.as_u8() as usize == value, || format!("{chip} value"))?;
        ensure(ChipId::from_u8(value as u8) == Some(*chip), || {
            format!("{chip} round trip")
        })?;
        ensure(
            ChannelId::new(*chip, chip.channel_count() - 1).is_valid()
                && !ChannelId::new(*chip, chip.channel_count()).is_valid(),
            || format!("{chip} channel bounds"),
        )?;
    }
    ensure(ChipId::from_u8(7).is_none(), || "ChipId 7 accepted".into())?;
    let counts: Vec<u8> = ChipId::ALL.iter().map(|c| c.channel_count()).collect();
    ensure(counts == [5, 3, 6, 1, 3, 8, 3], || {
        format!("channel counts {counts:?}")
    })?;
    Ok("7 chips, channel counts 5/3/6/1/3/8/3".into())
}

fn main() -> ExitCode {
    let sections: [Section; 6] = [
        ("clock_accumulation", clock_accumulation),
        ("deadlines", deadlines),
        ("frame_boundaries", frame_boundaries),
        ("event_windows", event_windows),
        ("backpressure", backpressure),
        ("chip_identity", chip_identity),
    ];
    let mut failed = 0;
    for (name, check) in sections {
        match check() {
            Ok(detail) => println!("ok   {name}: {detail}"),
            Err(error) => {
                println!("FAIL {name}: {error}");
                failed += 1;
            }
        }
    }
    if failed == 0 {
        println!("contract_probe: all {} sections passed", sections.len());
        ExitCode::SUCCESS
    } else {
        println!("contract_probe: {failed} section(s) failed");
        ExitCode::FAILURE
    }
}
