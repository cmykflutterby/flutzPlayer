//! Delta modulation channel: sample reader, output unit and 7-bit DAC.

use std::fmt;

use nes_hardware::{DmcFetchCompletion, DmcFetchRequest, MasterTick, Region};

const NTSC_PERIODS: [u16; 16] = [
    428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54,
];
const PAL_PERIODS: [u16; 16] = [
    398, 354, 316, 298, 276, 236, 210, 198, 176, 148, 132, 118, 98, 78, 66, 50,
];

/// Diagnostic view of the DMC reader and output unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DmcState {
    /// Timer reload value in Mesen's units (region table value minus one).
    pub period: u16,
    pub timer: u16,
    pub sample_address: u16,
    pub next_sample_address: u16,
    pub sample_length: u16,
    pub bytes_remaining: u16,
    pub output: u8,
    pub irq_enabled: bool,
    pub irq_flag: bool,
    pub looping: bool,
    pub gate: bool,
    pub sample_buffer: Option<u8>,
    pub shift_register: u8,
    pub bits_remaining: u8,
    pub silence: bool,
    pub fetch_pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmcFetchError {
    Unexpected {
        expected: Option<u16>,
        actual: u16,
        at: MasterTick,
    },
}

impl fmt::Display for DmcFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unexpected {
                expected,
                actual,
                at,
            } => write!(
                f,
                "unexpected DMC fetch completion for ${actual:04X} at {at:?}; expected {expected:?}"
            ),
        }
    }
}

impl std::error::Error for DmcFetchError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct DmcClockResult {
    pub request: Option<DmcFetchRequest>,
    pub cancel_dma: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Dmc {
    region: Region,
    period: u16,
    timer: u16,
    sample_address: u16,
    sample_length: u16,
    next_sample_address: u16,
    bytes_remaining: u16,
    output: u8,
    irq_enabled: bool,
    irq_flag: bool,
    looping: bool,
    sample_buffer: Option<u8>,
    shift_register: u8,
    bits_remaining: u8,
    silence: bool,
    transfer_start_delay: u8,
    disable_delay: u8,
    fetch_delay: u8,
    fetch_pending: Option<u16>,
}

impl Dmc {
    pub(crate) fn new(region: Region) -> Dmc {
        let period = period_table(region)[0] - 1;
        Dmc {
            region,
            period,
            timer: period,
            sample_address: 0xc000,
            sample_length: 1,
            next_sample_address: 0,
            bytes_remaining: 0,
            output: 0,
            irq_enabled: false,
            irq_flag: false,
            looping: false,
            sample_buffer: None,
            shift_register: 0,
            bits_remaining: 8,
            silence: true,
            transfer_start_delay: 0,
            disable_delay: 0,
            fetch_delay: 0,
            fetch_pending: None,
        }
    }

    /// Channel state without the published values, which the APU keeps.
    pub(crate) fn snapshot(&self) -> crate::DmcSnapshot {
        crate::DmcSnapshot {
            period: self.period,
            timer: self.timer,
            sample_address: self.sample_address,
            sample_length: self.sample_length,
            next_sample_address: self.next_sample_address,
            bytes_remaining: self.bytes_remaining,
            output: self.output,
            irq_enabled: self.irq_enabled,
            irq_flag: self.irq_flag,
            looping: self.looping,
            sample_buffer: self.sample_buffer,
            shift_register: self.shift_register,
            bits_remaining: self.bits_remaining,
            silence: self.silence,
            transfer_start_delay: self.transfer_start_delay,
            disable_delay: self.disable_delay,
            fetch_delay: self.fetch_delay,
            fetch_pending: self.fetch_pending,
            published: Default::default(),
        }
    }

    pub(crate) fn restore_snapshot(&mut self, s: &crate::DmcSnapshot) {
        self.period = s.period;
        self.timer = s.timer;
        self.sample_address = s.sample_address;
        self.sample_length = s.sample_length;
        self.next_sample_address = s.next_sample_address;
        self.bytes_remaining = s.bytes_remaining;
        self.output = s.output;
        self.irq_enabled = s.irq_enabled;
        self.irq_flag = s.irq_flag;
        self.looping = s.looping;
        self.sample_buffer = s.sample_buffer;
        self.shift_register = s.shift_register;
        self.bits_remaining = s.bits_remaining;
        self.silence = s.silence;
        self.transfer_start_delay = s.transfer_start_delay;
        self.disable_delay = s.disable_delay;
        self.fetch_delay = s.fetch_delay;
        self.fetch_pending = s.fetch_pending;
    }

    pub(crate) fn write_control(&mut self, value: u8) {
        self.irq_enabled = value & 0x80 != 0;
        self.looping = value & 0x40 != 0;
        self.period = period_table(self.region)[usize::from(value & 0x0f)] - 1;
        if !self.irq_enabled {
            self.irq_flag = false;
        }
    }

    pub(crate) fn write_output(&mut self, value: u8) {
        self.output = value & 0x7f;
    }

    pub(crate) fn write_sample_address(&mut self, value: u8) {
        self.sample_address = 0xc000 | (u16::from(value) << 6);
    }

    pub(crate) fn write_sample_length(&mut self, value: u8) {
        self.sample_length = (u16::from(value) << 4) | 1;
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool, between_apu_cycles: bool) {
        if !enabled {
            if self.disable_delay == 0 {
                self.disable_delay = if between_apu_cycles { 3 } else { 2 };
            }
        } else if self.bytes_remaining == 0 {
            self.init_sample();
            // `clock_cpu` publishes requests after the write cycle's APU clock; include that
            // boundary so the host starts DMA on the same read as Mesen's 2/3-cycle delay.
            self.transfer_start_delay = if between_apu_cycles { 4 } else { 3 };
        }
    }

    fn init_sample(&mut self) {
        self.next_sample_address = self.sample_address;
        self.bytes_remaining = self.sample_length;
    }

    pub(crate) fn clock_cpu(&mut self) -> DmcClockResult {
        let mut result = DmcClockResult::default();
        self.fetch_delay = self.fetch_delay.saturating_sub(1);
        if self.disable_delay > 0 {
            self.disable_delay -= 1;
            if self.disable_delay == 0 {
                self.bytes_remaining = 0;
                result.cancel_dma = true;
            }
        }
        if self.transfer_start_delay > 0 {
            self.transfer_start_delay -= 1;
        }

        if self.timer == 0 {
            self.timer = self.period;
            self.clock_output_unit();
        } else {
            self.timer -= 1;
        }

        if self.transfer_start_delay == 0
            && self.sample_buffer.is_none()
            && self.bytes_remaining > 0
            && self.fetch_delay == 0
            && self.fetch_pending.is_none()
        {
            let address = self.next_sample_address;
            self.fetch_pending = Some(address);
            result.request = Some(DmcFetchRequest { address });
        }
        result
    }

    fn clock_output_unit(&mut self) {
        if !self.silence {
            if self.shift_register & 1 != 0 {
                if self.output <= 125 {
                    self.output += 2;
                }
            } else if self.output >= 2 {
                self.output -= 2;
            }
            self.shift_register >>= 1;
        }

        self.bits_remaining -= 1;
        if self.bits_remaining == 0 {
            self.bits_remaining = 8;
            if let Some(value) = self.sample_buffer.take() {
                self.shift_register = value;
                self.silence = false;
                // The bus arbiter observes the refill request on the following CPU cycle.
                self.fetch_delay = 1;
            } else {
                self.silence = true;
            }
        }
    }

    pub(crate) fn complete_fetch(
        &mut self,
        completion: DmcFetchCompletion,
    ) -> Result<(), DmcFetchError> {
        if self.fetch_pending != Some(completion.address) {
            return Err(DmcFetchError::Unexpected {
                expected: self.fetch_pending,
                actual: completion.address,
                at: completion.at,
            });
        }
        self.fetch_pending = None;
        if self.bytes_remaining == 0 {
            return Ok(());
        }

        self.sample_buffer = Some(completion.value);
        self.next_sample_address = self.next_sample_address.wrapping_add(1);
        if self.next_sample_address == 0 {
            self.next_sample_address = 0x8000;
        }
        self.bytes_remaining -= 1;
        if self.bytes_remaining == 0 {
            if self.looping {
                self.init_sample();
            } else if self.irq_enabled {
                self.irq_flag = true;
            }
        }
        Ok(())
    }

    pub(crate) fn cancel_fetch(&mut self) {
        self.fetch_pending = None;
    }

    pub(crate) fn clear_irq(&mut self) {
        self.irq_flag = false;
    }

    pub(crate) fn irq(&self) -> bool {
        self.irq_flag
    }

    pub(crate) fn status(&self) -> bool {
        self.bytes_remaining > 0
    }

    pub(crate) fn state(&self) -> DmcState {
        DmcState {
            period: self.period,
            timer: self.timer,
            sample_address: self.sample_address,
            next_sample_address: self.next_sample_address,
            sample_length: self.sample_length,
            bytes_remaining: self.bytes_remaining,
            output: self.output,
            irq_enabled: self.irq_enabled,
            irq_flag: self.irq_flag,
            looping: self.looping,
            gate: !self.silence,
            sample_buffer: self.sample_buffer,
            shift_register: self.shift_register,
            bits_remaining: self.bits_remaining,
            silence: self.silence,
            fetch_pending: self.fetch_pending.is_some(),
        }
    }
}

fn period_table(region: Region) -> &'static [u16; 16] {
    match region {
        Region::Ntsc => &NTSC_PERIODS,
        Region::Pal => &PAL_PERIODS,
    }
}
