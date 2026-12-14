use nes_hardware::{BusRead, CpuAccessKind, CpuRead, CpuWrite, MasterTick};
use nes_io::{BusMapError, CpuBus, CpuBusDevice};

#[derive(Default)]
struct Device {
    value: u8,
    reads: usize,
    writes: usize,
}

impl CpuBusDevice for Device {
    fn read(&mut self, _access: CpuRead) -> BusRead {
        self.reads += 1;
        BusRead::partial(self.value, 0x0f)
    }

    fn peek(&self, _address: u16) -> BusRead {
        BusRead::partial(self.value, 0x0f)
    }

    fn write(&mut self, access: CpuWrite) {
        self.value = access.value;
        self.writes += 1;
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bus = CpuBus::new();
    bus.map(0x4000..=0x4017, Box::<Device>::default())?;
    let overlap = bus.map(0x4010..=0x4020, Box::<Device>::default());
    if !matches!(overlap, Err(BusMapError::Overlap { .. })) {
        return Err("overlapping mappings were not rejected".into());
    }
    let invalid = bus.map(
        std::ops::RangeInclusive::new(0x5001, 0x5000),
        Box::<Device>::default(),
    );
    if !matches!(invalid, Err(BusMapError::InvalidRange { .. })) {
        return Err("invalid range was not rejected".into());
    }
    let at = MasterTick::ZERO;
    bus.write(CpuWrite {
        address: 0x4000,
        value: 0xab,
        at,
        kind: CpuAccessKind::Data,
    });
    if bus.open_bus() != 0xab {
        return Err("write did not update open bus".into());
    }
    let peek = bus.peek(0x4000);
    if peek.value != 0xab || peek.driven != 0x0f || bus.open_bus() != 0xab {
        return Err("peek changed the latch or lost driven-bit information".into());
    }
    let result = bus.read(CpuRead {
        address: 0x4000,
        at,
        kind: CpuAccessKind::Dummy,
    });
    if result != 0xab {
        return Err(format!("partial read/open-bus resolution returned {result:#04x}").into());
    }
    bus.write(CpuWrite {
        address: 0x8000,
        value: 0x53,
        at,
        kind: CpuAccessKind::DmaDummy,
    });
    if bus.read(CpuRead {
        address: 0x8000,
        at,
        kind: CpuAccessKind::DmaRead,
    }) != 0x53
    {
        return Err("unmapped read did not return open bus".into());
    }
    println!("PASS: map overlap/range errors, access dispatch, driven bits, peeks and open bus");
    Ok(())
}
