//! NES CPU bus decoding and open-bus modeling.

pub mod dma;

use std::{fmt, ops::RangeInclusive};

use nes_hardware::{BusRead, CpuRead, CpuWrite};

pub trait CpuBusDevice {
    fn read(&mut self, access: CpuRead) -> BusRead;
    fn peek(&self, address: u16) -> BusRead;
    fn write(&mut self, access: CpuWrite);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusMapError {
    InvalidRange {
        start: u16,
        end: u16,
    },
    Overlap {
        first: usize,
        second: usize,
        start: u16,
        end: u16,
    },
}

impl fmt::Display for BusMapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRange { start, end } => {
                write!(f, "invalid CPU bus range {start:#06x}..={end:#06x}")
            }
            Self::Overlap {
                first,
                second,
                start,
                end,
            } => write!(
                f,
                "CPU bus mappings {first} and {second} overlap at {start:#06x}..={end:#06x}"
            ),
        }
    }
}

impl std::error::Error for BusMapError {}

struct Mapping {
    range: RangeInclusive<u16>,
    device: Box<dyn CpuBusDevice>,
}

#[derive(Default)]
pub struct CpuBus {
    mappings: Vec<Mapping>,
    open_bus: u8,
}

impl CpuBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn map(
        &mut self,
        range: RangeInclusive<u16>,
        device: Box<dyn CpuBusDevice>,
    ) -> Result<usize, BusMapError> {
        let start = *range.start();
        let end = *range.end();
        if start > end {
            return Err(BusMapError::InvalidRange { start, end });
        }
        for (index, mapping) in self.mappings.iter().enumerate() {
            if start <= *mapping.range.end() && *mapping.range.start() <= end {
                return Err(BusMapError::Overlap {
                    first: index,
                    second: self.mappings.len(),
                    start: start.max(*mapping.range.start()),
                    end: end.min(*mapping.range.end()),
                });
            }
        }
        let id = self.mappings.len();
        self.mappings.push(Mapping { range, device });
        Ok(id)
    }

    pub fn read(&mut self, access: CpuRead) -> u8 {
        let response = self
            .mappings
            .iter_mut()
            .find(|mapping| mapping.range.contains(&access.address))
            .map_or(BusRead::OPEN, |mapping| mapping.device.read(access));
        self.open_bus = response.resolve(self.open_bus);
        self.open_bus
    }

    pub fn write(&mut self, access: CpuWrite) {
        if let Some(mapping) = self
            .mappings
            .iter_mut()
            .find(|mapping| mapping.range.contains(&access.address))
        {
            mapping.device.write(access);
        }
        self.open_bus = access.value;
    }

    pub fn peek(&self, address: u16) -> BusRead {
        self.mappings
            .iter()
            .find(|mapping| mapping.range.contains(&address))
            .map_or(BusRead::OPEN, |mapping| mapping.device.peek(address))
    }

    pub fn open_bus(&self) -> u8 {
        self.open_bus
    }
}
