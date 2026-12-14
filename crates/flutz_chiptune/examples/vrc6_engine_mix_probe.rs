//! Checks NSFe VRC6 `mixe` handling through the public chiptune engine API.

#[cfg(feature = "vrc6")]
mod probe {
    use flutz_chiptune::{ChiptuneEngine, EngineOptions, RenderMode};

    const RATE: u32 = 48_000;
    const FRAMES: usize = 4_096;

    fn nsfe_vrc6_tone(millibels: Option<i16>) -> Vec<u8> {
        let player = [
            0xa9, 0x7f, // LDA #$7f: pulse volume and duty.
            0x8d, 0x00, 0x90, // STA $9000
            0xa9, 0xfd, // LDA #$fd: pulse timer low.
            0x8d, 0x01, 0x90, // STA $9001
            0xa9, 0x80, // LDA #$80: enable pulse 1.
            0x8d, 0x02, 0x90, // STA $9002
            0x60, // RTS
        ];
        let mut bytes = b"NSFE".to_vec();
        append_chunk(
            &mut bytes,
            b"INFO",
            &[0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0, 1, 1, 0],
        );
        append_chunk(&mut bytes, b"DATA", &player);
        if let Some(millibels) = millibels {
            let [lo, hi] = millibels.to_le_bytes();
            append_chunk(&mut bytes, b"mixe", &[2, lo, hi]);
        }
        append_chunk(&mut bytes, b"NEND", &[]);
        bytes
    }

    fn append_chunk(bytes: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(id);
        bytes.extend_from_slice(payload);
    }

    fn engine(millibels: Option<i16>) -> Result<ChiptuneEngine, Box<dyn std::error::Error>> {
        let mut options = EngineOptions::new(RATE);
        options.mode = RenderMode::Authentic;
        Ok(ChiptuneEngine::open(nsfe_vrc6_tone(millibels), options)?)
    }

    fn render_rms(engine: &mut ChiptuneEngine) -> Result<f64, Box<dyn std::error::Error>> {
        let mut output = vec![0.0; FRAMES * 2];
        let report = engine.render_interleaved(&mut output)?;
        if report.frames_played != FRAMES {
            return Err(format!("rendered {} of {FRAMES} frames", report.frames_played).into());
        }
        Ok((output
            .iter()
            .map(|sample| f64::from(*sample).powi(2))
            .sum::<f64>()
            / output.len() as f64)
            .sqrt())
    }

    fn check_gain(label: &str, base: f64, boosted: f64) -> Result<(), Box<dyn std::error::Error>> {
        let ratio = boosted / base;
        let expected = 10.0_f64.powf(600.0 / 2_000.0);
        if !ratio.is_finite() || (ratio - expected).abs() > 0.03 {
            return Err(format!("{label}: VRC6 gain ratio {ratio}, expected {expected}").into());
        }
        println!("{label}: VRC6 gain ratio {ratio:.6}");
        Ok(())
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let mut base = engine(None)?;
        let mut boosted = engine(Some(600))?;
        for engine in [&mut base, &mut boosted] {
            engine.play();
        }
        let base_rms = render_rms(&mut base)?;
        let boosted_rms = render_rms(&mut boosted)?;
        check_gain("initial Authentic output", base_rms, boosted_rms)?;

        for engine in [&mut base, &mut boosted] {
            engine.set_sample_rate(32_000)?;
        }
        let base_rms = render_rms(&mut base)?;
        let boosted_rms = render_rms(&mut boosted)?;
        check_gain("rebuilt Authentic output", base_rms, boosted_rms)?;
        println!("PASS: engine applies and preserves VRC6 NSFe mixe settings");
        Ok(())
    }
}

#[cfg(feature = "vrc6")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    probe::run()
}

#[cfg(not(feature = "vrc6"))]
fn main() {
    eprintln!("vrc6_engine_mix_probe requires the vrc6 feature");
}
