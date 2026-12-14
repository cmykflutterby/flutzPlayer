//! Lists the strongest spectral peaks of listening-set WAV windows to locate buzz and aliasing.
//! `cargo run --release -p nsf_system --example wav_spectrum_probe -- START_SECONDS FILE.wav...`
#[path = "support/nsfplay.rs"]
mod nsfplay;

use std::f64::consts::TAU;

const RATE: f64 = 48_000.0;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n_size: usize = std::env::var("SPECTRUM_N").map_or(Ok(8192), |v| v.parse())?;
    let band: Option<(f64, f64)> = std::env::var("SPECTRUM_BAND").ok().and_then(|v| {
        let (a, b) = v.split_once("..")?;
        Some((a.parse().ok()?, b.parse().ok()?))
    });
    let mut args = std::env::args().skip(1);
    let start: f64 = args
        .next()
        .ok_or("usage: START_SECONDS FILE.wav...")?
        .parse()?;
    for path in args {
        let pcm = nsfplay::read_wav(std::path::Path::new(&path))?;
        let offset = (start * RATE) as usize;
        let window = pcm
            .get(offset..offset + n_size)
            .ok_or_else(|| format!("{path}: window out of range"))?;
        if std::env::var_os("SPECTRUM_DUMP").is_some() {
            let step = n_size / 64;
            let v: Vec<_> = window.iter().step_by(step).map(|x| x.to_string()).collect();
            println!("{path} decimated: {}", v.join(" "));
        }
        let mean = window.iter().map(|&x| f64::from(x)).sum::<f64>() / n_size as f64;
        let mut bins = Vec::with_capacity(n_size / 2);
        for k in 1..n_size / 2 {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, &x) in window.iter().enumerate() {
                let hann = 0.5 - 0.5 * (TAU * i as f64 / n_size as f64).cos();
                let angle = TAU * (k * i % n_size) as f64 / n_size as f64;
                let v = (f64::from(x) - mean) * hann;
                re += v * angle.cos();
                im -= v * angle.sin();
            }
            bins.push((k, (re * re + im * im).sqrt()));
        }
        let peak = bins.iter().map(|b| b.1).fold(0.0, f64::max).max(1e-9);
        let mut peaks: Vec<_> = (1..bins.len() - 1)
            .filter(|&i| bins[i].1 >= bins[i - 1].1 && bins[i].1 > bins[i + 1].1)
            .map(|i| bins[i])
            .filter(|(k, _)| {
                let hz = *k as f64 * RATE / n_size as f64;
                band.is_none_or(|(lo, hi)| hz >= lo && hz <= hi)
            })
            .collect();
        peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
        println!("{path}");
        for (k, mag) in peaks.into_iter().take(14) {
            print!(
                "  {:7.1}Hz {:6.1}dB",
                k as f64 * RATE / n_size as f64,
                20.0 * (mag / peak).log10()
            );
        }
        println!();
        let low: f64 = bins
            .iter()
            .filter(|(k, _)| (*k as f64 * RATE / n_size as f64) < 300.0)
            .map(|b| b.1 * b.1)
            .sum();
        let total: f64 = bins.iter().map(|b| b.1 * b.1).sum();
        println!(
            "  energy below 300 Hz: {:.1} dB of total",
            10.0 * (low / total).log10()
        );
    }
    Ok(())
}
