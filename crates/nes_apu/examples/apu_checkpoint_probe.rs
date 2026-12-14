use std::error::Error;

use nes_apu::{Apu, ApuCheckpointError, REGISTERS};
use nes_hardware::{
    ClockProfile, CpuAccessKind, CpuWrite, DmcFetchCompletion, DmcFetchRequest, MasterTick,
    NullEventSink, ResetKind,
};

const CHECKPOINT_CYCLE: u64 = 100_000;
const END_CYCLE: u64 = 200_000;

#[derive(Clone, Copy)]
enum Family {
    Pulse,
    Triangle,
    Noise,
    Dmc,
    Frame,
}

impl Family {
    fn name(self) -> &'static str {
        match self {
            Self::Pulse => "pulse",
            Self::Triangle => "triangle",
            Self::Noise => "noise",
            Self::Dmc => "dmc",
            Self::Frame => "frame",
        }
    }

    fn setup(self) -> &'static [(u16, u8)] {
        match self {
            Self::Pulse => &[
                (0x4015, 0x01),
                (0x4000, 0x5d),
                (0x4002, 0x58),
                (0x4003, 0x08),
            ],
            Self::Triangle => &[
                (0x4015, 0x04),
                (0x4008, 0xff),
                (0x400a, 0x60),
                (0x400b, 0x08),
            ],
            Self::Noise => &[
                (0x4015, 0x08),
                (0x400c, 0x1c),
                (0x400e, 0x83),
                (0x400f, 0x08),
            ],
            Self::Dmc => &[
                (0x4010, 0x8f),
                (0x4012, 0x00),
                (0x4013, 0x03),
                (0x4015, 0x10),
            ],
            Self::Frame => &[(0x4017, 0x00)],
        }
    }
}

fn sample_byte(address: u16) -> u8 {
    address.wrapping_mul(37).wrapping_add(11) as u8
}

fn cpu_cycle(
    apu: &mut Apu,
    sink: &mut NullEventSink,
    pending_fetch: &mut Option<DmcFetchRequest>,
    cycle: u64,
    write: Option<(u16, u8)>,
    saw_frame_irq: &mut bool,
) -> Result<(), String> {
    let at = MasterTick(cycle * 12);
    if let Some(request) = pending_fetch.take() {
        apu.complete_dmc_fetch(DmcFetchCompletion {
            address: request.address,
            value: sample_byte(request.address),
            at,
        })
        .map_err(|error| error.to_string())?;
    }

    let before_peek = apu.checkpoint();
    let frame_irq_before = apu.frame().irq_flag;
    let status = apu.cpu_peek(0x4015);
    if frame_irq_before {
        if status.value & 0x40 == 0 || !apu.frame().irq_flag {
            return Err(format!(
                "$4015 peek changed an asserted frame IRQ at cycle {cycle}"
            ));
        }
        *saw_frame_irq = true;
    }
    if apu.checkpoint() != before_peek {
        return Err(format!("$4015 peek changed APU state at cycle {cycle}"));
    }
    for address in REGISTERS {
        let _ = apu.cpu_peek(address);
    }
    if apu.checkpoint() != before_peek {
        return Err(format!("APU register peek changed state at cycle {cycle}"));
    }

    if let Some((address, value)) = write {
        apu.cpu_write(
            CpuWrite {
                address,
                value,
                at,
                kind: CpuAccessKind::Data,
            },
            sink,
        )
        .map_err(|error| error.to_string())?;
    }

    let result = apu.clock_cpu(at, sink).map_err(|error| error.to_string())?;
    if result.cancel_dmc_dma {
        apu.cancel_dmc_fetch();
        *pending_fetch = None;
    } else if let Some(request) = result.dmc_fetch_request {
        if pending_fetch.replace(request).is_some() {
            return Err(format!("overlapping DMC requests at cycle {cycle}"));
        }
    }
    Ok(())
}

fn assert_power_on(profile: ClockProfile) -> Result<(), Box<dyn Error>> {
    let mut apu = Apu::new(profile);
    let pulse = apu.pulse(0).ok_or("pulse 1 diagnostic state missing")?;
    let triangle = apu.triangle();
    let noise = apu.noise();
    let dmc = apu.dmc();
    let frame = apu.frame();
    if pulse.duty != 0
        || pulse.period != 0
        || pulse.output != 0
        || pulse.gate
        || triangle.period != 0
        || triangle.linear_counter != 0
        || noise.shift_register != 0
        || noise.short_mode
        || noise.volume != 0
        || dmc.irq_enabled
        || dmc.irq_flag
        || dmc.looping
        || dmc.output != 0
        || frame.five_step_mode
        || frame.sequence_position != 0
        || !frame.irq_enabled
        || frame.irq_flag
        || apu.cpu_peek(0x4015).value & 0xdf != 0
    {
        return Err(format!(
            "unexpected power-on state: pulse={pulse:?}, triangle={triangle:?}, noise={noise:?}, \
             dmc={dmc:?}, frame={frame:?}"
        )
        .into());
    }

    let mut sink = NullEventSink;
    apu.clock_cpu(MasterTick::ZERO, &mut sink)?;
    if apu.noise().shift_register != 0x4000 {
        return Err(format!(
            "first noise timer clock produced ${:04X}, expected $4000",
            apu.noise().shift_register
        )
        .into());
    }

    apu.reset(ResetKind::PowerOn);
    if apu.checkpoint() != Apu::new(profile).checkpoint() {
        return Err("power-on reset did not restore the initial state".into());
    }
    Ok(())
}

fn assert_checkpoint_replay(family: Family) -> Result<(), Box<dyn Error>> {
    let profile = ClockProfile::ntsc();
    let mut apu = Apu::new(profile);
    let mut sink = NullEventSink;
    let mut pending_fetch = None;
    let mut tick = 0;
    let mut saw_frame_irq = false;

    for &(address, value) in family.setup() {
        cpu_cycle(
            &mut apu,
            &mut sink,
            &mut pending_fetch,
            tick,
            Some((address, value)),
            &mut saw_frame_irq,
        )?;
        tick += 1;
    }
    while tick < CHECKPOINT_CYCLE {
        cpu_cycle(
            &mut apu,
            &mut sink,
            &mut pending_fetch,
            tick,
            None,
            &mut saw_frame_irq,
        )?;
        tick += 1;
    }

    let middle = apu.checkpoint();
    let pending_at_checkpoint = pending_fetch;
    let mut expected = Vec::with_capacity((END_CYCLE - CHECKPOINT_CYCLE) as usize);
    while tick < END_CYCLE {
        cpu_cycle(
            &mut apu,
            &mut sink,
            &mut pending_fetch,
            tick,
            None,
            &mut saw_frame_irq,
        )?;
        tick += 1;
        expected.push(apu.checkpoint());
    }

    apu.restore(&middle)?;
    pending_fetch = pending_at_checkpoint;
    tick = CHECKPOINT_CYCLE;
    for (offset, state) in expected.iter().enumerate() {
        cpu_cycle(
            &mut apu,
            &mut sink,
            &mut pending_fetch,
            tick,
            None,
            &mut saw_frame_irq,
        )?;
        tick += 1;
        if apu.checkpoint() != *state {
            return Err(format!(
                "{} checkpoint replay diverged at CPU cycle {tick}",
                family.name()
            )
            .into());
        }
        if offset + 1 == expected.len() && tick != END_CYCLE {
            return Err("checkpoint replay ended at the wrong CPU cycle".into());
        }
    }
    if !saw_frame_irq {
        return Err(format!(
            "{} peek probe did not observe the frame IRQ asserted",
            family.name()
        )
        .into());
    }
    Ok(())
}

fn assert_soft_reset() -> Result<(), Box<dyn Error>> {
    let mut apu = Apu::new(ClockProfile::ntsc());
    let mut sink = NullEventSink;
    let mut pending_fetch = None;
    let mut tick = 0;
    let mut saw_frame_irq = false;
    for (address, value) in [
        (0x4000, 0x5d),
        (0x4002, 0x58),
        (0x4003, 0x08),
        (0x4015, 0x01),
        (0x4017, 0xc0),
    ] {
        cpu_cycle(
            &mut apu,
            &mut sink,
            &mut pending_fetch,
            tick,
            Some((address, value)),
            &mut saw_frame_irq,
        )?;
        tick += 1;
    }
    while tick < 30_000 {
        cpu_cycle(
            &mut apu,
            &mut sink,
            &mut pending_fetch,
            tick,
            None,
            &mut saw_frame_irq,
        )?;
        tick += 1;
    }
    if !apu.frame().five_step_mode || apu.frame().sequence_position == 0 {
        return Err("soft-reset setup did not advance the five-step frame sequencer".into());
    }

    apu.reset(ResetKind::Soft);
    if apu.cpu_peek(0x4015).value & 0x1f != 0 || !apu.frame().irq_enabled {
        return Err("soft reset did not clear channel enables or reset $4017 IRQ inhibit".into());
    }
    for _ in 0..4 {
        cpu_cycle(
            &mut apu,
            &mut sink,
            &mut pending_fetch,
            tick,
            None,
            &mut saw_frame_irq,
        )?;
        tick += 1;
    }
    if !apu.frame().five_step_mode || apu.frame().sequence_position != 0 {
        return Err(format!(
            "soft reset did not restart the remembered $4017 mode: {:?}",
            apu.frame()
        )
        .into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    assert_power_on(ClockProfile::ntsc())?;
    assert_power_on(ClockProfile::pal())?;
    let checkpoint = Apu::new(ClockProfile::ntsc()).checkpoint();
    let mut pal = Apu::new(ClockProfile::pal());
    let before_mismatch = pal.checkpoint();
    if pal.restore(&checkpoint) != Err(ApuCheckpointError::ProfileMismatch)
        || pal.checkpoint() != before_mismatch
    {
        return Err("cross-profile checkpoint restore was accepted or changed state".into());
    }
    for family in [
        Family::Pulse,
        Family::Triangle,
        Family::Noise,
        Family::Dmc,
        Family::Frame,
    ] {
        assert_checkpoint_replay(family)?;
    }
    assert_soft_reset()?;
    println!(
        "PASS: NTSC/PAL power-on, noise seed/first clock, five-family 100k-200k checkpoint replay, per-cycle peeks, and soft reset"
    );
    Ok(())
}
