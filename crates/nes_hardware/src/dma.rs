//! DMA requests and phases arbitrated by the host.

use crate::clock::MasterTick;

/// The APU asks the host to fetch one DMC sample byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DmcFetchRequest {
    pub address: u16,
}

/// The host's answer to a [`DmcFetchRequest`], delivered on the DMA `Get` cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DmcFetchCompletion {
    pub address: u16,
    pub value: u8,
    pub at: MasterTick,
}

/// Cycle roles of a DMC DMA. A DMA runs `Halt`, `Dummy`, zero or one `Align`, then `Get`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DmcDmaPhase {
    Halt,
    Dummy,
    Align,
    Get,
}

/// A `$4014` write starting OAM DMA from CPU page `page`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OamDmaRequest {
    pub page: u8,
}
