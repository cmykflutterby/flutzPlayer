//! Strip isolation probe (13.9 findings): through the public engine API, checks that
//! - each VRC6 strip meter follows its channel at channel full scale: a channel whose DAC level
//!   stays 0 over a window must not meter (STALE), no meter may pass full scale plus edge
//!   overshoot (OVER), a meter must reach at least half its DAC level's share of full scale
//!   (LOW), and the meter peak per DAC level must not keep climbing while the channel plays
//!   (DRIFT),
//! - each APU strip meter reads its channel's share of full output: nothing while gated off
//!   (HELD), at least half its volume's share while gated on (LOW), and no more than full
//!   scale plus edge overshoot (OVER), and
//! - muting every strip silences output in both render modes, and that each muted channel is
//!   absent from the residual (LEAK).
//!
//! Usage: `strip_isolation_probe -- <file.nsf> [song] [seconds]`. All checks always run. Output
//! is printed; nothing is written. Song is one-based.

#[cfg(feature = "vrc6")]
mod probe {
    use std::{collections::VecDeque, env, fs};

    use flutz_chiptune::{ChannelId, ChipId, ChiptuneEngine, EngineOptions, RenderMode};

    const RATE: u32 = 48_000;
    const BLOCK: usize = 1_024;
    /// Blocks per reported meter window (about 0.5 s).
    const WINDOW: usize = 24;
    /// Seconds rendered before the muted residual is measured (master reverb tail).
    const SETTLE_SECONDS: f64 = 1.0;
    /// Meter full scale is the channel's highest DAC level at strip volume 1.0. Band-limiting
    /// legitimately exceeds it: a narrow band-limited pulse peaks at (2/pi)*Si(pi) ~= 1.179 of
    /// its level, and the smooth saw ramp climbs toward the next accumulator value before a wrap,
    /// up to (255 + 63) / 8 ~= 39.75 of 31 levels, plus ~9% ringing on the drop (~1.41).
    const FULL_SCALE: [f32; 3] = [1.2, 1.2, 1.45];
    /// Highest DAC level of VRC6 pulse 1, pulse 2 and saw.
    const MAX_DAC: [u16; 3] = [15, 15, 31];
    /// A window whose DAC level reached `dac` must meter at least this share of
    /// `dac / MAX_DAC`. Block-end DAC samples only under-report the level actually played.
    const LOW_SHARE: f32 = 0.5;
    /// DAC levels below this are too coarse to compare meter-per-level ratios.
    const RATIO_MIN_DAC: u16 = 4;
    /// Largest allowed growth of a channel's meter-per-DAC-level ratio over its smallest.
    const DRIFT_LIMIT: f32 = 4.0;
    /// APU meter checks read state at every block end, so blocks are short (2.7 ms).
    const APU_BLOCK: usize = 128;
    /// Blocks a gate or volume must hold before its meter is judged. The engine meter covers
    /// the last 40-80 ms (3840 frames at 48 kHz), so 32 blocks (4096 frames) fill it.
    const APU_RUN: usize = 32;
    /// A channel gated off for a full meter window must read at most this (HELD).
    const APU_HELD: f32 = 0.05;
    /// Largest APU meter reading. A band-limited step overshoots by about 9% of its height
    /// (Gibbs), on both the high and low side, so a full swing can read about 1.18.
    const APU_OVER: f32 = 1.3;

    struct Args {
        bytes: Vec<u8>,
        song: u8,
        seconds: f64,
    }

    fn args() -> Result<Args, Box<dyn std::error::Error>> {
        let mut args = env::args().skip(1);
        let path = args
            .next()
            .ok_or("usage: strip_isolation_probe <file.nsf> [song] [seconds]")?;
        let song = args
            .next()
            .map(|s| s.parse::<u8>())
            .transpose()?
            .unwrap_or(1);
        let seconds = args
            .next()
            .map(|s| s.parse::<f64>())
            .transpose()?
            .unwrap_or(10.0);
        Ok(Args {
            bytes: fs::read(path)?,
            song: song.max(1) - 1,
            seconds,
        })
    }

    fn engine(args: &Args, mode: RenderMode) -> Result<ChiptuneEngine, Box<dyn std::error::Error>> {
        let mut options = EngineOptions::new(RATE);
        options.mode = mode;
        let mut engine = ChiptuneEngine::open(args.bytes.clone(), options)?;
        engine.select_subsong(args.song)?;
        engine.play();
        Ok(engine)
    }

    fn label(channel: ChannelId) -> String {
        format!("{}.{}", channel.chip.name(), channel.index)
    }

    /// Meter timeline for the VRC6 strips against their decoded DAC levels.
    fn meters(args: &Args) -> Result<usize, Box<dyn std::error::Error>> {
        let mut engine = engine(args, RenderMode::Enhanced)?;
        let vrc6: Vec<ChannelId> = (0..3).map(|i| ChannelId::new(ChipId::Vrc6, i)).collect();
        let blocks = (args.seconds * f64::from(RATE)) as usize / BLOCK;
        let mut out = vec![0.0f32; BLOCK * 2];
        let mut peak = [0.0f32; 3];
        let mut dac = [0u16; 3];
        let mut gate = [false; 3];
        let mut min_ratio = [f32::INFINITY; 3];
        let mut failures = 0;
        println!("meters: window peak / max DAC level / gate seen, per VRC6 channel");
        for block in 0..blocks {
            engine.render_interleaved(&mut out)?;
            for (channel, meter) in engine.channel_meters() {
                if let Some(i) = vrc6.iter().position(|c| *c == channel) {
                    peak[i] = peak[i].max(meter.peak);
                }
            }
            for state in engine.channel_states() {
                if let Some(i) = vrc6.iter().position(|c| *c == state.channel) {
                    dac[i] = dac[i].max(state.snapshot.dac_level);
                    gate[i] |= state.snapshot.gate;
                }
            }
            if (block + 1) % WINDOW == 0 {
                let t = (block + 1) as f64 * BLOCK as f64 / f64::from(RATE);
                let mut line = format!("t={t:6.2}s");
                for i in 0..3 {
                    // A channel that stayed gated off at DAC 0 in the window has no signal to
                    // meter. (Block-end DAC samples of a gated pulse can all land on its low
                    // half, so the gate is required too.)
                    let stale = !gate[i] && dac[i] == 0 && peak[i] > 1e-3;
                    let over = peak[i] > FULL_SCALE[i];
                    let low = dac[i] >= RATIO_MIN_DAC
                        && peak[i] < LOW_SHARE * f32::from(dac[i]) / f32::from(MAX_DAC[i]);
                    let mut drift = false;
                    if dac[i] >= RATIO_MIN_DAC {
                        let ratio = peak[i] / f32::from(dac[i]);
                        min_ratio[i] = min_ratio[i].min(ratio);
                        drift = ratio > min_ratio[i] * DRIFT_LIMIT;
                    }
                    failures += usize::from(stale)
                        + usize::from(over)
                        + usize::from(low)
                        + usize::from(drift);
                    line.push_str(&format!(
                        "  {}: peak={:.4} dac={:2} gate={}{}{}{}{}",
                        label(vrc6[i]),
                        peak[i],
                        dac[i],
                        u8::from(gate[i]),
                        if stale { " STALE" } else { "" },
                        if over { " OVER" } else { "" },
                        if low { " LOW" } else { "" },
                        if drift { " DRIFT" } else { "" }
                    ));
                }
                println!("{line}");
                peak = [0.0; 3];
                dac = [0; 3];
                gate = [false; 3];
            }
        }
        Ok(failures)
    }

    /// APU strip meters against block-end channel state. Each channel's meter must stay
    /// within APU_OVER. After a gate or volume has held for APU_RUN blocks:
    /// - a gated-off pulse, triangle or noise must read at most APU_HELD (HELD; the triangle
    ///   holds its DAC level when halted, and that DC must not meter), and
    /// - a gated-on triangle (period >= 2) must read at least LOW_SHARE of full scale, and a
    ///   gated-on pulse (period >= 8) or noise at envelope volume v >= 4 at least LOW_SHARE of
    ///   v/15 (LOW).
    ///
    /// The DMC has no gate to judge and is only checked for OVER.
    fn apu_meters(args: &Args) -> Result<usize, Box<dyn std::error::Error>> {
        let mut engine = engine(args, RenderMode::Enhanced)?;
        let apu: Vec<ChannelId> = (0..5).map(|i| ChannelId::new(ChipId::Apu, i)).collect();
        let blocks = (args.seconds * f64::from(RATE)) as usize / APU_BLOCK;
        let mut out = vec![0.0f32; APU_BLOCK * 2];
        let mut history: [VecDeque<(bool, bool, u8)>; 5] = Default::default();
        let mut max_peak = [0.0f32; 5];
        let mut counts = [[0usize; 3]; 5];
        let mut judged = [[0usize; 2]; 5];
        for _ in 0..blocks {
            engine.render_interleaved(&mut out)?;
            let meters = engine.channel_meters();
            for state in engine.channel_states() {
                let Some(i) = apu.iter().position(|c| *c == state.channel) else {
                    continue;
                };
                let peak = meters
                    .iter()
                    .find(|(channel, _)| *channel == state.channel)
                    .map_or(0.0, |(_, meter)| meter.peak);
                max_peak[i] = max_peak[i].max(peak);
                counts[i][2] += usize::from(peak > APU_OVER);
                if i == 4 {
                    continue;
                }
                let snapshot = state.snapshot;
                let min_period = match i {
                    2 => 2,
                    3 => 0,
                    _ => 8,
                };
                let sounding = snapshot.gate && snapshot.period >= min_period;
                let recent = &mut history[i];
                if recent.len() == APU_RUN {
                    recent.pop_front();
                }
                recent.push_back((snapshot.gate, sounding, snapshot.volume));
                if recent.len() < APU_RUN {
                    continue;
                }
                if recent.iter().all(|(gate, _, _)| !gate) {
                    judged[i][0] += 1;
                    counts[i][0] += usize::from(peak > APU_HELD);
                }
                if recent.iter().all(|(_, sounding, _)| *sounding) {
                    let volume = recent.iter().map(|(_, _, v)| *v).min().unwrap_or(0);
                    let expected = if i == 2 {
                        Some(1.0)
                    } else if volume >= 4 {
                        Some(f32::from(volume) / 15.0)
                    } else {
                        None
                    };
                    if let Some(expected) = expected {
                        judged[i][1] += 1;
                        counts[i][1] += usize::from(peak < LOW_SHARE * expected);
                    }
                }
            }
        }
        let mut failures = 0;
        println!("apu meters: blocks judged off/on, failing HELD/LOW/OVER blocks, max peak");
        for i in 0..5 {
            let [held, low, over] = counts[i];
            failures += held + low + over;
            println!(
                "  {}: off={} on={} held={held} low={low} over={over} max_peak={:.4}{}{}{}",
                label(apu[i]),
                judged[i][0],
                judged[i][1],
                max_peak[i],
                if held > 0 { " HELD" } else { "" },
                if low > 0 { " LOW" } else { "" },
                if over > 0 { " OVER" } else { "" },
            );
        }
        Ok(failures)
    }

    fn render(
        engine: &mut ChiptuneEngine,
        seconds: f64,
    ) -> Result<Vec<f32>, Box<dyn std::error::Error>> {
        let blocks = (seconds * f64::from(RATE)) as usize / BLOCK;
        let mut all = Vec::with_capacity(blocks * BLOCK * 2);
        let mut out = vec![0.0f32; BLOCK * 2];
        for _ in 0..blocks {
            engine.render_interleaved(&mut out)?;
            all.extend_from_slice(&out);
        }
        Ok(all)
    }

    fn rms(samples: &[f32]) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        (samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    }

    /// Engine with every strip muted except `keep`.
    fn isolated(
        args: &Args,
        mode: RenderMode,
        keep: Option<ChannelId>,
    ) -> Result<ChiptuneEngine, Box<dyn std::error::Error>> {
        let mut engine = engine(args, mode)?;
        let mut config = engine.mixer_config().clone();
        for strip in config.strips() {
            let mut controls = strip.controls;
            controls.mute = Some(strip.channel) != keep;
            config.set_controls_for(mode, strip.channel, controls)?;
        }
        engine.set_mixer_config(config)?;
        Ok(engine)
    }

    /// Residual with all strips muted, and its share attributable to each channel.
    fn mute(args: &Args) -> Result<usize, Box<dyn std::error::Error>> {
        let settle = (SETTLE_SECONDS * f64::from(RATE)) as usize * 2;
        let mut failures = 0;
        for mode in [RenderMode::Authentic, RenderMode::Enhanced] {
            let channels: Vec<ChannelId> = engine(args, mode)?
                .mixer_config()
                .strips()
                .iter()
                .map(|strip| strip.channel)
                .collect();
            let muted = render(&mut isolated(args, mode, None)?, args.seconds)?;
            let residual = &muted[settle.min(muted.len())..];
            let residual_rms = rms(residual);
            println!("mute mode={mode:?} all_muted_rms={residual_rms:.3e}");
            for channel in channels {
                let solo = render(&mut isolated(args, mode, Some(channel))?, args.seconds)?;
                let solo = &solo[settle.min(solo.len())..];
                let solo_rms = rms(solo);
                // Least-squares share of this channel's own output found in the muted residual.
                let dot: f64 = residual
                    .iter()
                    .zip(solo)
                    .map(|(a, b)| f64::from(*a) * f64::from(*b))
                    .sum();
                let energy: f64 = solo.iter().map(|s| f64::from(*s).powi(2)).sum();
                let share = if energy > 0.0 { dot / energy } else { 0.0 };
                let leaks = solo_rms > 1e-4 && share.abs() > 0.01;
                failures += usize::from(leaks);
                println!(
                    "  {}: solo_rms={solo_rms:.3e} share_in_muted={share:+.4}{}",
                    label(channel),
                    if leaks { " LEAK" } else { "" }
                );
            }
            if residual_rms > 1e-4 {
                failures += 1;
                println!("  all-muted output is audible: FAIL");
            }
        }
        Ok(failures)
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let args = args()?;
        let failures = meters(&args)? + apu_meters(&args)? + mute(&args)?;
        if failures > 0 {
            return Err(format!("strip_isolation_probe: {failures} failure(s)").into());
        }
        println!("strip_isolation_probe status=ok");
        Ok(())
    }
}

#[cfg(feature = "vrc6")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    probe::run()
}

#[cfg(not(feature = "vrc6"))]
fn main() {
    eprintln!("strip_isolation_probe requires the vrc6 feature");
}
