//! Flags audible bands where our renderers carry clearly more energy than both references.
//! `cargo run --release -p nsf_system --example listen_band_probe -- [DIR] [--threshold DB]`
//! DIR defaults to `_local/runtime-tests/mesen-wav/base-apu`. Each item's four WAVs are
//! compared over the whole file in third-octave bands from 12.5 Hz to 16 kHz, normalized to each
//! source's AC energy (DC is excluded), so calibration gain and DC offset do not matter.
//! Exits non-zero if any band of ours exceeds the louder reference by more than the threshold.
#[path = "support/nsfplay.rs"]
mod nsfplay;

use std::{f64::consts::TAU, path::Path};

const RATE: f64 = 48_000.0;
const N: usize = 16384;
const HOP: usize = 8192;

fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (ws, wc) = (-TAU / len as f64).sin_cos();
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * cr - im[b] * ci;
                let ti = re[b] * ci + im[b] * cr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let next = cr * wc - ci * ws;
                ci = cr * ws + ci * wc;
                cr = next;
            }
        }
        len <<= 1;
    }
}

fn band_edges() -> Vec<f64> {
    (0..=31)
        .map(|i| 12.5 * 2f64.powf(f64::from(i) / 3.0))
        .take_while(|&hz| hz <= 16_000.0 * 1.13)
        .collect()
}

/// Per-band energy relative to the file's total AC energy, in dB.
fn profile(path: &Path) -> Result<Vec<f64>, String> {
    let pcm = nsfplay::read_wav(path)?;
    let edges = band_edges();
    let mut bands = vec![0.0f64; edges.len() - 1];
    let mut total = 0.0;
    let mut start = 0;
    while start + N <= pcm.len() {
        let window = &pcm[start..start + N];
        let mean = window.iter().map(|&x| f64::from(x)).sum::<f64>() / N as f64;
        let mut re: Vec<f64> = window
            .iter()
            .enumerate()
            .map(|(i, &x)| (f64::from(x) - mean) * (0.5 - 0.5 * (TAU * i as f64 / N as f64).cos()))
            .collect();
        let mut im = vec![0.0; N];
        fft(&mut re, &mut im);
        for k in 1..N / 2 {
            let hz = k as f64 * RATE / N as f64;
            let power = re[k] * re[k] + im[k] * im[k];
            total += power;
            if let Some(band) = edges.windows(2).position(|e| hz >= e[0] && hz < e[1]) {
                bands[band] += power;
            }
        }
        start += HOP;
    }
    let total = total.max(1e-30);
    Ok(bands
        .into_iter()
        .map(|b| 10.0 * (b.max(1e-30) / total).log10())
        .collect())
}

fn main() -> Result<(), String> {
    let mut dir = std::path::PathBuf::from("_local/runtime-tests/mesen-wav/base-apu");
    let mut threshold = 10.0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--threshold" {
            threshold = args
                .next()
                .and_then(|v| v.parse().ok())
                .ok_or("--threshold requires dB")?;
        } else {
            dir = arg.into();
        }
    }
    let mut items: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix("-nsfplay.wav").map(str::to_owned))
        .collect();
    items.sort();
    let edges = band_edges();
    let mut failures = 0;
    for item in items {
        let load = |source: &str| profile(&dir.join(format!("{item}-{source}.wav")));
        let (nsfplay, mesen) = (load("nsfplay")?, load("mesen")?);
        for source in ["ours-authentic", "ours-enhanced"] {
            let ours = load(source)?;
            let mut excess = Vec::new();
            for band in 0..ours.len() {
                let reference = nsfplay[band].max(mesen[band]);
                // Ignore bands that are inaudibly small in our own output.
                if ours[band] > -45.0 && ours[band] - reference > threshold {
                    excess.push(format!(
                        "{:.0}Hz {:+.1}dB (ours {:.1}, ref {:.1})",
                        (edges[band] * edges[band + 1]).sqrt(),
                        ours[band] - reference,
                        ours[band],
                        reference
                    ));
                }
            }
            if excess.is_empty() {
                println!("ok    {item}-{source}");
            } else {
                failures += 1;
                println!("EXTRA {item}-{source}: {}", excess.join(", "));
            }
        }
    }
    if failures > 0 {
        return Err(format!("{failures} renders carry extra band energy"));
    }
    println!("PASS: no band of ours exceeds both references by more than {threshold} dB");
    Ok(())
}
