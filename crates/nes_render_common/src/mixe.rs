const REFERENCE_APU_LEVEL: f64 = 95.88 / (8128.0 / 15.0 + 100.0);
const REFERENCE_APU_RMS: f64 = REFERENCE_APU_LEVEL / 2.0;

pub const VRC6_REFERENCE_RMS_CHIP: f64 = 7.499_999_870_963_665_5;

pub fn vrc6_mixe_gain(millibels: i16) -> f64 {
    REFERENCE_APU_RMS * 10.0_f64.powf(f64::from(millibels) / 2_000.0) / VRC6_REFERENCE_RMS_CHIP
}
