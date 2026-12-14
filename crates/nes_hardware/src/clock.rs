//! Region clock profiles, exact rational time and master-oscillator timestamps.
//!
//! All hardware timing uses integer master ticks and exact rationals. Floats never appear in
//! timing conversions; every conversion rounds toward zero (floor).

use std::fmt;

/// Master-oscillator cycles counted from machine power-on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct MasterTick(pub u64);

impl MasterTick {
    pub const ZERO: MasterTick = MasterTick(0);

    pub fn saturating_add(self, ticks: u64) -> MasterTick {
        MasterTick(self.0.saturating_add(ticks))
    }

    pub fn checked_sub(self, earlier: MasterTick) -> Option<u64> {
        self.0.checked_sub(earlier.0)
    }
}

impl fmt::Display for MasterTick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Exact positive rational number, always stored reduced with a nonzero denominator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ratio {
    num: u64,
    den: u64,
}

impl Ratio {
    pub fn new(num: u64, den: u64) -> Result<Ratio, ProfileError> {
        if den == 0 {
            return Err(ProfileError::ZeroDenominator);
        }
        if num == 0 {
            return Err(ProfileError::ZeroValue);
        }
        let divisor = gcd(num, den);
        Ok(Ratio {
            num: num / divisor,
            den: den / divisor,
        })
    }

    pub fn integer(value: u64) -> Result<Ratio, ProfileError> {
        Ratio::new(value, 1)
    }

    pub fn num(self) -> u64 {
        self.num
    }

    pub fn den(self) -> u64 {
        self.den
    }

    /// `floor(value * self)`, computed in 128-bit; `None` if the result exceeds `u64`.
    pub fn mul_floor(self, value: u64) -> Option<u64> {
        let product = u128::from(value) * u128::from(self.num) / u128::from(self.den);
        u64::try_from(product).ok()
    }

    /// `floor(value / self)`, computed in 128-bit; `None` if the result exceeds `u64`.
    pub fn div_floor(self, value: u64) -> Option<u64> {
        let quotient = u128::from(value) * u128::from(self.den) / u128::from(self.num);
        u64::try_from(quotient).ok()
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Errors from constructing clock profiles or rationals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileError {
    ZeroDenominator,
    ZeroValue,
    ZeroDivisor,
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProfileError::ZeroDenominator => write!(f, "ratio denominator is zero"),
            ProfileError::ZeroValue => write!(f, "ratio value is zero"),
            ProfileError::ZeroDivisor => write!(f, "clock divisor is zero"),
        }
    }
}

impl std::error::Error for ProfileError {}

/// Console timing region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    Ntsc,
    Pal,
}

/// Plain-data clock description for one region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClockProfile {
    pub region: Region,
    /// Master oscillator frequency in Hz.
    pub master_hz: Ratio,
    /// Master ticks per CPU cycle.
    pub cpu_divisor: u32,
    /// CPU cycles per APU cycle.
    pub apu_cpu_cycles: u32,
}

impl ClockProfile {
    /// NTSC 2A03: 236,250,000/11 Hz master clock, CPU = master / 12.
    pub fn ntsc() -> ClockProfile {
        ClockProfile {
            region: Region::Ntsc,
            master_hz: Ratio {
                num: 236_250_000,
                den: 11,
            },
            cpu_divisor: 12,
            apu_cpu_cycles: 2,
        }
    }

    /// PAL 2A07: 53,203,425/2 Hz master clock, CPU = master / 16.
    pub fn pal() -> ClockProfile {
        ClockProfile {
            region: Region::Pal,
            master_hz: Ratio {
                num: 53_203_425,
                den: 2,
            },
            cpu_divisor: 16,
            apu_cpu_cycles: 2,
        }
    }

    pub fn for_region(region: Region) -> ClockProfile {
        match region {
            Region::Ntsc => ClockProfile::ntsc(),
            Region::Pal => ClockProfile::pal(),
        }
    }

    /// Builds a custom profile, validating its divisors.
    pub fn custom(
        region: Region,
        master_hz: Ratio,
        cpu_divisor: u32,
        apu_cpu_cycles: u32,
    ) -> Result<ClockProfile, ProfileError> {
        if cpu_divisor == 0 || apu_cpu_cycles == 0 {
            return Err(ProfileError::ZeroDivisor);
        }
        Ok(ClockProfile {
            region,
            master_hz,
            cpu_divisor,
            apu_cpu_cycles,
        })
    }

    /// CPU clock in Hz (derived, exact).
    pub fn cpu_hz(&self) -> Ratio {
        Ratio::new(
            self.master_hz.num,
            self.master_hz.den * u64::from(self.cpu_divisor),
        )
        .expect("validated profile has nonzero parts")
    }

    /// Master tick at which CPU cycle `cycle` starts.
    pub fn cpu_cycle_start(&self, cycle: u64) -> MasterTick {
        MasterTick(cycle.saturating_mul(u64::from(self.cpu_divisor)))
    }

    /// Number of CPU cycles that start strictly before `tick`.
    pub fn cpu_cycles_before(&self, tick: MasterTick) -> u64 {
        tick.0.div_ceil(u64::from(self.cpu_divisor))
    }

    /// `floor(micros * master_hz / 1_000_000)`.
    pub fn master_ticks_for_micros(&self, micros: u64) -> u64 {
        let ticks = u128::from(micros) * u128::from(self.master_hz.num)
            / (u128::from(self.master_hz.den) * 1_000_000);
        u64::try_from(ticks).unwrap_or(u64::MAX)
    }

    /// Master ticks before output frame `frame` at `sample_rate` Hz:
    /// `floor(frame * master_hz / sample_rate)`.
    pub fn master_ticks_for_frames(&self, frame: u64, sample_rate: u32) -> u64 {
        if sample_rate == 0 {
            return u64::MAX;
        }
        let ticks = u128::from(frame) * u128::from(self.master_hz.num)
            / (u128::from(self.master_hz.den) * u128::from(sample_rate));
        u64::try_from(ticks).unwrap_or(u64::MAX)
    }

    /// Whole output frames at `sample_rate` Hz that fit before `tick`:
    /// `floor(tick * sample_rate / master_hz)`.
    pub fn frames_before(&self, tick: MasterTick, sample_rate: u32) -> u64 {
        let frames = u128::from(tick.0) * u128::from(sample_rate) * u128::from(self.master_hz.den)
            / u128::from(self.master_hz.num);
        u64::try_from(frames).unwrap_or(u64::MAX)
    }
}

/// Clock domain of a device with its own oscillator, relative to the master clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClockDomain {
    /// Device cycles per master tick.
    pub per_master: Ratio,
}

/// Drift-free periodic deadlines: deadline `k` is computed from `k`, never by accumulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeadlineSchedule {
    pub origin: MasterTick,
    pub period_micros: u32,
    pub profile: ClockProfile,
}

impl DeadlineSchedule {
    pub fn new(origin: MasterTick, period_micros: u32, profile: ClockProfile) -> DeadlineSchedule {
        DeadlineSchedule {
            origin,
            period_micros,
            profile,
        }
    }

    /// `origin + floor(k * period_micros * master_hz / 1_000_000)`.
    pub fn deadline(&self, k: u64) -> MasterTick {
        let micros = u128::from(k) * u128::from(self.period_micros);
        let ticks = micros * u128::from(self.profile.master_hz.num)
            / (u128::from(self.profile.master_hz.den) * 1_000_000);
        let ticks = u64::try_from(ticks).unwrap_or(u64::MAX);
        self.origin.saturating_add(ticks)
    }

    /// Number of deadlines at or before `tick` (deadline 0 is the origin).
    pub fn deadlines_reached(&self, tick: MasterTick) -> u64 {
        let Some(elapsed) = tick.checked_sub(self.origin) else {
            return 0;
        };
        if self.period_micros == 0 {
            return u64::MAX;
        }
        // Smallest k with deadline(k) > tick, found from the floor estimate then corrected.
        let denom = u128::from(self.period_micros) * u128::from(self.profile.master_hz.num);
        let numer = (u128::from(elapsed) + 1) * u128::from(self.profile.master_hz.den) * 1_000_000;
        let mut k = u64::try_from(numer / denom).unwrap_or(u64::MAX);
        while k > 0 && self.deadline(k) > tick {
            k -= 1;
        }
        while self.deadline(k) <= tick {
            k += 1;
        }
        k
    }
}
