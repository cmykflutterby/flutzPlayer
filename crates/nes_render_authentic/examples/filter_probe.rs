use std::f64::consts::TAU;

use nes_render_authentic::{BoardFilter, BoardProfile};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut checks = 0;
    for rate in [44_100, 48_000] {
        for profile in [
            BoardProfile::Raw,
            BoardProfile::Famicom,
            BoardProfile::Nes001,
        ] {
            let dt = 1.0 / f64::from(rate);
            let fc = if profile == BoardProfile::Famicom {
                37.0
            } else {
                90.0
            };
            let rc = 1.0 / (TAU * fc);
            let a = rc / (rc + dt);
            let low_rc = 1.0 / (TAU * 14_000.0);
            let b = dt / (low_rc + dt);
            let mut filter = BoardFilter::new(profile, rate)?;
            let mut composition = 0.0;
            for n in 0..4096 {
                let high = a.powi(n + 1);
                composition += b * (high - composition);
                let expected = match profile {
                    BoardProfile::Raw => 1.0,
                    BoardProfile::Famicom => high,
                    BoardProfile::Nes001 => composition,
                };
                assert!((filter.process(1.0) - expected).abs() <= 1e-9);
            }
            let mut filter = BoardFilter::new(profile, rate)?;
            let impulse: Vec<_> = (0..65_536)
                .map(|n| filter.process(if n == 0 { 1.0 } else { 0.0 }))
                .collect();
            for frequency in [20.0, 37.0, 90.0, 1000.0, 14_000.0, 20_000.0] {
                let w = TAU * frequency / f64::from(rate);
                let (mut real, mut imaginary) = (0.0, 0.0);
                for (n, &sample) in impulse.iter().enumerate() {
                    real += sample * (w * n as f64).cos();
                    imaginary -= sample * (w * n as f64).sin();
                }
                let high =
                    a * (2.0 - 2.0 * w.cos()).sqrt() / (1.0 + a * a - 2.0 * a * w.cos()).sqrt();
                let low = b / (1.0 + (1.0 - b).powi(2) - 2.0 * (1.0 - b) * w.cos()).sqrt();
                let expected = match profile {
                    BoardProfile::Raw => 1.0,
                    BoardProfile::Famicom => high,
                    BoardProfile::Nes001 => high * low,
                };
                assert!(
                    (real.hypot(imaginary) - expected).abs() <= 1e-9,
                    "{profile:?} {rate} Hz, {frequency} Hz"
                );
            }
            checks += 1;
        }
    }
    assert!(BoardFilter::new(BoardProfile::Raw, 0).is_err());
    println!("PASS: {checks} board/rate pairs; step and impulse-DFT responses");
    Ok(())
}
