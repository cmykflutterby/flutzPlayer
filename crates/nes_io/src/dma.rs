//! CPU-cycle arbitration for the NES OAM and DMC DMA units.

use nes_hardware::{CpuBusCycle, DmcDmaPhase, DmcFetchRequest, OamDmaRequest};

/// The OAM transfer step performed on a CPU cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OamDmaPhase {
    Halt,
    Align,
    Get,
    Put,
}

/// The bus operation selected by DMA arbitration for one CPU cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DmaBusAction {
    /// Run the CPU's pending bus operation.
    Cpu,
    /// Re-read the halted CPU address, including device side effects.
    CpuDummyRead { address: u16 },
    /// Read one byte from the OAM source page.
    OamRead {
        address: u16,
        internal_address: Option<u16>,
        read_source: bool,
    },
    /// Write the buffered OAM byte to `$2004`.
    OamWrite { address: u16, value: u8 },
    /// Read one DMC sample byte.
    DmcRead {
        address: u16,
        internal_address: Option<u16>,
        read_source: bool,
    },
}

/// The selected bus action and the DMA phases participating in that cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DmaCycle {
    pub action: DmaBusAction,
    pub cpu_halted: bool,
    pub get_cycle: bool,
    pub oam_phase: Option<OamDmaPhase>,
    pub dmc_phase: Option<DmcDmaPhase>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaRequestError {
    OamTransferAlreadyActive,
    DmcTransferAlreadyActive,
}

impl std::fmt::Display for DmaRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OamTransferAlreadyActive => f.write_str("an OAM DMA transfer is already active"),
            Self::DmcTransferAlreadyActive => f.write_str("a DMC DMA transfer is already active"),
        }
    }
}

impl std::error::Error for DmaRequestError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum OamStage {
    Halt,
    Align,
    Get,
    Put,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct OamTransfer {
    page: u8,
    index: u8,
    stage: OamStage,
    value: Option<u8>,
}

/// Arbitrates the CPU, OAM DMA and DMC DMA one CPU cycle at a time.
///
/// `get_cycle` describes the first CPU cycle after power-on; subsequent calls alternate
/// get/put regardless of the CPU cycle number.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DmaUnit {
    get_cycle: bool,
    dmc_halt_on_opcode: bool,
    oam: Option<OamTransfer>,
    dmc: Option<(DmcFetchRequest, DmcDmaPhase)>,
    dmc_abort_pending: bool,
    oam_read_pending: bool,
    halted_cpu_address: Option<u16>,
}

/// Opaque, complete state of the CPU DMA arbiter.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DmaUnitCheckpoint(DmaUnit);

/// Plain-data DMA arbiter state while no OAM DMA is in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DmaUnitSnapshot {
    pub get_cycle: bool,
    pub dmc_halt_on_opcode: bool,
    pub dmc: Option<(DmcFetchRequest, DmcDmaPhase)>,
    pub dmc_abort_pending: bool,
    pub oam_read_pending: bool,
    pub halted_cpu_address: Option<u16>,
}

impl DmaUnit {
    pub fn new(first_cycle_is_get: bool) -> Self {
        Self {
            get_cycle: first_cycle_is_get,
            dmc_halt_on_opcode: false,
            oam: None,
            dmc: None,
            dmc_abort_pending: false,
            oam_read_pending: false,
            halted_cpu_address: None,
        }
    }

    pub fn checkpoint(&self) -> DmaUnitCheckpoint {
        DmaUnitCheckpoint(self.clone())
    }

    pub fn restore(&mut self, checkpoint: &DmaUnitCheckpoint) {
        *self = checkpoint.0.clone();
    }

    /// The state as plain data; `None` while an OAM DMA is in progress.
    pub fn snapshot(&self) -> Option<DmaUnitSnapshot> {
        self.oam.is_none().then_some(DmaUnitSnapshot {
            get_cycle: self.get_cycle,
            dmc_halt_on_opcode: self.dmc_halt_on_opcode,
            dmc: self.dmc,
            dmc_abort_pending: self.dmc_abort_pending,
            oam_read_pending: self.oam_read_pending,
            halted_cpu_address: self.halted_cpu_address,
        })
    }

    /// Applies a snapshot; no OAM DMA is in progress afterwards.
    pub fn restore_snapshot(&mut self, snapshot: &DmaUnitSnapshot) {
        *self = Self {
            get_cycle: snapshot.get_cycle,
            dmc_halt_on_opcode: snapshot.dmc_halt_on_opcode,
            oam: None,
            dmc: snapshot.dmc,
            dmc_abort_pending: snapshot.dmc_abort_pending,
            oam_read_pending: snapshot.oam_read_pending,
            halted_cpu_address: snapshot.halted_cpu_address,
        };
    }

    /// The get/put phase of the next CPU cycle.
    pub fn next_cycle_is_get(&self) -> bool {
        self.get_cycle
    }

    /// Restrict new DMC halts to CPU opcode reads, as required by PAL 2A07 behavior.
    pub fn set_dmc_halt_on_opcode(&mut self, enabled: bool) {
        self.dmc_halt_on_opcode = enabled;
    }

    /// Schedule OAM DMA. A later write replaces the page while halt is still pending.
    pub fn request_oam(&mut self, request: OamDmaRequest) -> Result<(), DmaRequestError> {
        match &mut self.oam {
            Some(transfer) if transfer.stage == OamStage::Halt => {
                transfer.page = request.page;
                Ok(())
            }
            Some(_) => Err(DmaRequestError::OamTransferAlreadyActive),
            None => {
                self.oam = Some(OamTransfer {
                    page: request.page,
                    index: 0,
                    stage: OamStage::Halt,
                    value: None,
                });
                Ok(())
            }
        }
    }

    /// Schedule one DMC fetch. The request's call timing determines its get/put alignment.
    pub fn request_dmc(&mut self, request: DmcFetchRequest) -> Result<(), DmaRequestError> {
        if self.dmc.is_some() || self.dmc_abort_pending {
            return Err(DmaRequestError::DmcTransferAlreadyActive);
        }
        self.dmc = Some((request, DmcDmaPhase::Halt));
        Ok(())
    }

    /// Cancel a DMC request before its halt, or abort it after one final halted cycle.
    ///
    /// Returns `true` when a queued or active transfer was canceled.
    pub fn cancel_dmc(&mut self) -> bool {
        match self.dmc {
            Some((_, DmcDmaPhase::Halt)) => {
                self.dmc = None;
                true
            }
            Some(_) => {
                self.dmc_abort_pending = true;
                true
            }
            None => false,
        }
    }

    /// Selects the bus action for the next CPU cycle.
    ///
    /// If this returns an `OamRead`, the host must call [`complete_oam_read`](Self::complete_oam_read)
    /// with the resolved bus value before requesting another cycle.
    pub fn next_cycle(&mut self, cpu_cycle: CpuBusCycle) -> Result<DmaCycle, String> {
        if self.oam_read_pending {
            return Err("the previous OAM get cycle has not been completed".into());
        }

        let current_get = self.get_cycle;
        let following_get = !current_get;
        let cpu_address = cpu_cycle.address();
        let cpu_is_read = cpu_cycle.is_read();
        let canceled_dmc_cycle = self.dmc_abort_pending;
        if canceled_dmc_cycle {
            self.dmc_abort_pending = false;
            self.dmc = None;
        }
        let dmc_active = self
            .dmc
            .is_some_and(|(_, phase)| phase != DmcDmaPhase::Halt);
        let oam_halt =
            self.oam.is_some_and(|oam| oam.stage == OamStage::Halt) && (cpu_is_read || dmc_active);
        let dmc_opcode_cycle = !self.dmc_halt_on_opcode
            || matches!(cpu_cycle, CpuBusCycle::Read(read) if read.kind == nes_hardware::CpuAccessKind::OpcodeFetch);
        let dmc_halt = dmc_opcode_cycle
            && self
                .dmc
                .is_some_and(|(_, phase)| phase == DmcDmaPhase::Halt)
            && (cpu_is_read || self.oam.is_some_and(|oam| oam.stage != OamStage::Halt));
        let active = canceled_dmc_cycle
            || self.oam.is_some_and(|oam| oam.stage != OamStage::Halt)
            || self
                .dmc
                .is_some_and(|(_, phase)| phase != DmcDmaPhase::Halt)
            || oam_halt
            || dmc_halt;

        if active && matches!(cpu_cycle, CpuBusCycle::Write(_)) {
            return Err("CPU supplied a write cycle while DMA was holding it".into());
        }

        if !active {
            self.halted_cpu_address = None;
            self.get_cycle = following_get;
            return Ok(DmaCycle {
                action: DmaBusAction::Cpu,
                cpu_halted: false,
                get_cycle: current_get,
                oam_phase: None,
                dmc_phase: None,
            });
        }
        self.halted_cpu_address.get_or_insert(cpu_address);

        let oam_stage = self
            .oam
            .map(|oam| if oam_halt { OamStage::Halt } else { oam.stage });
        let dmc_phase = self.dmc.map(
            |(_, phase)| {
                if dmc_halt {
                    DmcDmaPhase::Halt
                } else {
                    phase
                }
            },
        );

        let mut action = DmaBusAction::CpuDummyRead {
            address: cpu_address,
        };
        let mut oam_read = false;
        let mut dmc_get = false;

        if dmc_phase == Some(DmcDmaPhase::Get) {
            if !current_get {
                return Err("DMC get phase reached a put cycle".into());
            }
            let (request, _) = self.dmc.expect("DMC phase requires a request");
            action = DmaBusAction::DmcRead {
                address: request.address,
                internal_address: self.internal_read_address(request.address),
                read_source: self.read_dma_source(request.address),
            };
            dmc_get = true;
        } else if let Some(stage) = oam_stage {
            match stage {
                OamStage::Get if current_get => {
                    let oam = self.oam.expect("OAM phase requires a transfer");
                    action = DmaBusAction::OamRead {
                        address: (u16::from(oam.page) << 8) | u16::from(oam.index),
                        internal_address: self.internal_read_address(
                            (u16::from(oam.page) << 8) | u16::from(oam.index),
                        ),
                        read_source: self
                            .read_dma_source((u16::from(oam.page) << 8) | u16::from(oam.index)),
                    };
                    oam_read = true;
                }
                OamStage::Put if !current_get => {
                    let oam = self.oam.expect("OAM phase requires a transfer");
                    let value = oam
                        .value
                        .ok_or_else(|| "OAM put cycle has no completed get value".to_owned())?;
                    action = DmaBusAction::OamWrite {
                        address: 0x2004,
                        value,
                    };
                }
                OamStage::Halt | OamStage::Align | OamStage::Get | OamStage::Put => {}
            }
        }

        if oam_halt {
            if let Some(oam) = &mut self.oam {
                oam.stage = if following_get {
                    OamStage::Get
                } else {
                    OamStage::Align
                };
            }
        } else if let Some(oam) = &mut self.oam {
            match oam_stage {
                Some(OamStage::Align) => oam.stage = OamStage::Get,
                Some(OamStage::Get) if dmc_get => oam.stage = OamStage::Align,
                Some(OamStage::Get) if oam_read => oam.stage = OamStage::Put,
                Some(OamStage::Put) if matches!(action, DmaBusAction::OamWrite { .. }) => {}
                _ => {}
            }
        }

        if matches!(action, DmaBusAction::OamWrite { .. }) {
            let oam = self.oam.as_mut().expect("OAM put requires a transfer");
            if oam.index == u8::MAX {
                self.oam = None;
            } else {
                oam.index += 1;
                oam.stage = OamStage::Get;
                oam.value = None;
            }
        }

        if let Some((_, phase)) = &mut self.dmc {
            match dmc_phase {
                Some(DmcDmaPhase::Halt) if dmc_halt => *phase = DmcDmaPhase::Dummy,
                Some(DmcDmaPhase::Dummy) => {
                    *phase = if following_get {
                        DmcDmaPhase::Get
                    } else {
                        DmcDmaPhase::Align
                    };
                }
                Some(DmcDmaPhase::Align) => *phase = DmcDmaPhase::Get,
                Some(DmcDmaPhase::Get) if dmc_get => self.dmc = None,
                _ => {}
            }
        }

        self.oam_read_pending = oam_read;
        self.get_cycle = following_get;
        Ok(DmaCycle {
            action,
            cpu_halted: true,
            get_cycle: current_get,
            oam_phase: oam_stage.map(|stage| match stage {
                OamStage::Halt => OamDmaPhase::Halt,
                OamStage::Align => OamDmaPhase::Align,
                OamStage::Get => OamDmaPhase::Get,
                OamStage::Put => OamDmaPhase::Put,
            }),
            dmc_phase,
        })
    }

    /// Completes an OAM get by supplying the byte read from the bus.
    pub fn complete_oam_read(&mut self, value: u8) -> Result<(), String> {
        if !self.oam_read_pending {
            return Err("no OAM get cycle is awaiting completion".into());
        }
        let oam = self
            .oam
            .as_mut()
            .ok_or_else(|| "OAM transfer ended before its get completed".to_owned())?;
        oam.value = Some(value);
        self.oam_read_pending = false;
        Ok(())
    }

    /// Mesen's internal-register conflict is enabled only when the halted CPU read was in I/O.
    fn internal_read_address(&self, address: u16) -> Option<u16> {
        let halted_from_internal_registers = self
            .halted_cpu_address
            .is_some_and(|halted| (0x4000..=0x401f).contains(&halted));
        if !halted_from_internal_registers {
            return None;
        }
        match address & 0x1f {
            0x15..=0x17 => Some(0x4000 | (address & 0x1f)),
            _ => None,
        }
    }

    fn read_dma_source(&self, address: u16) -> bool {
        if let Some(internal_address) = self.internal_read_address(address) {
            return address != internal_address;
        }
        let halted_from_internal_registers = self
            .halted_cpu_address
            .is_some_and(|halted| (0x4000..=0x401f).contains(&halted));
        halted_from_internal_registers || !(0x4000..=0x401f).contains(&address)
    }
}

impl Default for DmaUnit {
    fn default() -> Self {
        Self::new(true)
    }
}
