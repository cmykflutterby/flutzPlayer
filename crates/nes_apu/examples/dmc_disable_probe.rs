use nes_apu::Apu;
use nes_hardware::{ClockProfile, CpuAccessKind, CpuWrite, MasterTick, NullEventSink};

const NTSC_CPU_TICKS: u64 = 12;

fn clock(
    apu: &mut Apu,
    sink: &mut NullEventSink,
    tick: &mut u64,
) -> Result<nes_apu::ApuCycleResult, nes_hardware::AudioSinkError> {
    let result = apu.clock_cpu(MasterTick(*tick), sink)?;
    *tick += NTSC_CPU_TICKS;
    Ok(result)
}

fn write(
    apu: &mut Apu,
    sink: &mut NullEventSink,
    tick: &mut u64,
    address: u16,
    value: u8,
) -> Result<nes_apu::ApuCycleResult, Box<dyn std::error::Error>> {
    apu.cpu_write(
        CpuWrite {
            address,
            value,
            at: MasterTick(*tick),
            kind: CpuAccessKind::Data,
        },
        sink,
    )?;
    Ok(clock(apu, sink, tick)?)
}

fn assert_disable_delay(
    idle_before_disable: bool,
    expected_cycles: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut apu = Apu::new(ClockProfile::ntsc());
    let mut sink = NullEventSink;
    let mut tick = 0;
    for (address, value) in [(0x4010, 0x80), (0x4012, 0), (0x4013, 0), (0x4015, 0x10)] {
        write(&mut apu, &mut sink, &mut tick, address, value)?;
    }

    let mut request = None;
    for _ in 0..8 {
        if let Some(next) = clock(&mut apu, &mut sink, &mut tick)?.dmc_fetch_request {
            request = Some(next);
            break;
        }
    }
    let request = request.ok_or_else(|| "DMC fetch request was not emitted".to_owned())?;
    if request.address != 0xC000 || !apu.dmc().fetch_pending {
        return Err(format!("unexpected pending DMC fetch: {request:?}, {:?}", apu.dmc()).into());
    }

    if idle_before_disable {
        let result = clock(&mut apu, &mut sink, &mut tick)?;
        if result.cancel_dmc_dma || result.dmc_fetch_request.is_some() {
            return Err(format!("unexpected idle-cycle DMC result: {result:?}").into());
        }
    }

    let mut cycles = 1;
    let mut result = write(&mut apu, &mut sink, &mut tick, 0x4015, 0)?;
    while !result.cancel_dmc_dma && cycles < 4 {
        result = clock(&mut apu, &mut sink, &mut tick)?;
        cycles += 1;
    }
    if cycles != expected_cycles || !result.cancel_dmc_dma {
        return Err(format!(
            "DMC cancellation took {cycles} CPU cycles; expected {expected_cycles}"
        )
        .into());
    }

    apu.cancel_dmc_fetch();
    let state = apu.dmc();
    if state.fetch_pending || state.bytes_remaining != 0 || state.irq_flag {
        return Err(format!("DMC state was not canceled cleanly: {state:?}").into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    assert_disable_delay(false, 3)?;
    assert_disable_delay(true, 2)?;
    println!("PASS: $4015 DMC disable cancels pending fetch after 3/2 CPU cycles by write parity");
    Ok(())
}
