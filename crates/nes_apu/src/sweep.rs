//! Pulse-channel sweep unit.

/// Largest timer period the sweep may produce; a larger target mutes the channel.
const MAX_PERIOD: u16 = 0x7ff;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub(crate) struct Sweep {
    pub(crate) enabled: bool,
    pub(crate) negate: bool,
    /// Divider reload value, the register's period plus one. It is 0 until the first write
    /// (Mesen 2 power-on state); the divider is an eight-bit down counter, so that is inert.
    pub(crate) divider_period: u8,
    pub(crate) shift: u8,
    reload: bool,
    divider: u8,
    target: u16,
}

impl Sweep {
    pub(crate) fn snapshot(&self) -> crate::SweepSnapshot {
        crate::SweepSnapshot {
            enabled: self.enabled,
            negate: self.negate,
            divider_period: self.divider_period,
            shift: self.shift,
            reload: self.reload,
            divider: self.divider,
            target: self.target,
        }
    }

    pub(crate) fn from_snapshot(s: &crate::SweepSnapshot) -> Sweep {
        Sweep {
            enabled: s.enabled,
            negate: s.negate,
            divider_period: s.divider_period,
            shift: s.shift,
            reload: s.reload,
            divider: s.divider,
            target: s.target,
        }
    }

    pub(crate) fn write(&mut self, value: u8, period: u16, ones_complement: bool) {
        self.enabled = value & 0x80 != 0;
        self.negate = value & 0x08 != 0;
        self.divider_period = ((value >> 4) & 0x07) + 1;
        self.shift = value & 0x07;
        self.update_target(period, ones_complement);
        self.reload = true;
    }

    /// Recomputes the target period: the period plus or minus itself shifted right. Pulse 1
    /// subtracts one more when negating, and a negative result is clamped to zero.
    pub(crate) fn update_target(&mut self, period: u16, ones_complement: bool) {
        let change = period >> self.shift;
        self.target = if self.negate {
            period.saturating_sub(change + u16::from(ones_complement))
        } else {
            period + change
        };
    }

    /// A period below 8, or an out-of-range target while adding, silences the channel.
    pub(crate) fn mutes(&self, period: u16) -> bool {
        period < 8 || (!self.negate && self.target > MAX_PERIOD)
    }

    /// Half-frame clock. Returns the new timer period when the sweep updates it.
    pub(crate) fn clock(&mut self, period: u16) -> Option<u16> {
        let mut updated = None;
        self.divider = self.divider.wrapping_sub(1);
        if self.divider == 0 {
            if self.shift > 0 && self.enabled && period >= 8 && self.target <= MAX_PERIOD {
                updated = Some(self.target);
            }
            self.divider = self.divider_period;
        }
        if self.reload {
            self.divider = self.divider_period;
            self.reload = false;
        }
        updated
    }
}
