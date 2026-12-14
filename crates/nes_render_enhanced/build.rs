//! Generates the band-limited pulse and triangle wavetables at build time so playback never runs
//! trigonometry or builds tables. Outputs go to Cargo's `OUT_DIR` (under the workspace's
//! `_local/target`), are rebuilt only when this file changes, and are never committed.
//!
//! Every table is an even cosine series, `T(x) = dc + sum_k c_k cos(2 pi k x)` over one period
//! `x` in `[0, 1)`, so only `x` in `[0, 0.5]` is stored (`TABLE_POINTS` little-endian `f32`s).

use std::{
    env,
    f64::consts::{PI, TAU},
    fs,
    path::PathBuf,
};

/// Samples per full period; only `TABLE_SIZE / 2 + 1` points are stored.
const TABLE_SIZE: usize = 2_048;
const TABLE_POINTS: usize = TABLE_SIZE / 2 + 1;
/// Pulse tables exist for harmonic cutoffs `0..=MAX_PULSE_HARMONICS`.
const MAX_PULSE_HARMONICS: usize = 128;
/// APU pulse duty cycles in sixteenths: 1/8, 1/4, 1/2 and 3/4.
const APU_DUTY_SIXTEENTHS: [u8; 4] = [2, 4, 8, 12];
/// VRC6 pulse duty cycles in sixteenths (duty register 0-7), generated with the `vrc6` feature.
const VRC6_DUTY_SIXTEENTHS: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
/// Triangle tables exist for `0..=MAX_TRIANGLE_TERMS` odd harmonics (1, 3, .., 127).
const MAX_TRIANGLE_TERMS: usize = 64;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));

    let mut duties = APU_DUTY_SIXTEENTHS.to_vec();
    if env::var_os("CARGO_FEATURE_VRC6").is_some() {
        duties.extend(VRC6_DUTY_SIXTEENTHS);
    }
    duties.sort_unstable();
    duties.dedup();

    let mut pulse = Vec::with_capacity(duties.len() * (MAX_PULSE_HARMONICS + 1) * TABLE_POINTS * 4);
    for &sixteenths in &duties {
        let duty = f64::from(sixteenths) / 16.0;
        let coefficients: Vec<f64> = (1..=MAX_PULSE_HARMONICS)
            .map(|harmonic| {
                let harmonic = harmonic as f64;
                2.0 * (PI * harmonic * duty).sin() / (PI * harmonic)
            })
            .collect();
        push_tables(&mut pulse, duty, &coefficients, 1);
    }

    let coefficients: Vec<f64> = (0..MAX_TRIANGLE_TERMS)
        .map(|index| {
            let harmonic = (index * 2 + 1) as f64;
            64.0 / (PI * PI * harmonic * harmonic) * (PI * harmonic / 32.0).cos()
        })
        .collect();
    let mut triangle = Vec::with_capacity((MAX_TRIANGLE_TERMS + 1) * TABLE_POINTS * 4);
    push_tables(&mut triangle, 7.5, &coefficients, 2);

    fs::write(out.join("pulse_tables.bin"), pulse).expect("write pulse tables");
    fs::write(out.join("triangle_tables.bin"), triangle).expect("write triangle tables");
    fs::write(
        out.join("wavetable_layout.rs"),
        format!(
            "pub(crate) const TABLE_SIZE: usize = {TABLE_SIZE};\n\
             pub(crate) const TABLE_POINTS: usize = {TABLE_POINTS};\n\
             pub(crate) const MAX_PULSE_HARMONICS: usize = {MAX_PULSE_HARMONICS};\n\
             pub(crate) const PULSE_DUTY_SIXTEENTHS: [u8; {}] = {duties:?};\n\
             pub(crate) const MAX_TRIANGLE_TERMS: usize = {MAX_TRIANGLE_TERMS};\n",
            duties.len()
        ),
    )
    .expect("write wavetable layout");
}

/// Appends one table per term count `0..=coefficients.len()`; term `j` is harmonic
/// `1 + j * stride`. Table `n` holds the partial sum of the first `n` terms.
fn push_tables(out: &mut Vec<u8>, dc: f64, coefficients: &[f64], stride: usize) {
    let mut running = vec![dc; TABLE_POINTS];
    push_table(out, &running);
    for (term, coefficient) in coefficients.iter().enumerate() {
        let harmonic = (1 + term * stride) as f64;
        for (point, value) in running.iter_mut().enumerate() {
            let x = point as f64 / TABLE_SIZE as f64;
            *value += coefficient * (TAU * harmonic * x).cos();
        }
        push_table(out, &running);
    }
}

fn push_table(out: &mut Vec<u8>, table: &[f64]) {
    for &value in table {
        out.extend_from_slice(&(value as f32).to_le_bytes());
    }
}
