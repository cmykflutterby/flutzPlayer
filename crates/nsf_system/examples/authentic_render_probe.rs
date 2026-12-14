//! Public-machine integration checks for Phase 8.1, 8.3 and the Phase 8 trace-invariance gate.
//! `cargo run --release -p nsf_system --example authentic_render_probe`
#[path = "support/nsfplay.rs"]
mod nsfplay;

use nes_hardware::{BoundedEventBuffer, ClockProfile, MasterTick, Region, TimedAudioEvent};
use nes_render_authentic::{ApuMixer, AuthenticRenderer, BoardProfile};
use nes_render_enhanced::EnhancedRenderer;
use nsf_system::{ExecutionBudget, NsfMachine, StopReason};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

type Error = Box<dyn std::error::Error>;

fn independent_mix(levels: [u16; 5]) -> f64 {
    let [p1, p2, t, n, d] = levels.map(f64::from);
    let pulse = if p1 + p2 == 0.0 {
        0.0
    } else {
        95.88 / (8128.0 / (p1 + p2) + 100.0)
    };
    let tnd = t / 8227.0 + n / 12241.0 + d / 22638.0;
    pulse
        + if tnd == 0.0 {
            0.0
        } else {
            159.79 / (1.0 / tnd + 100.0)
        }
}

fn dac_files(root: &Path) -> Result<(), Error> {
    for name in ["dac_square", "dac_tnd0", "dac_tnd1", "dac_tnd2", "dac_tnd3"] {
        let path = root
            .join("_local")
            .join("nsf-tests")
            .join("at")
            .join(format!("{name}.nsf"));
        let bytes = fs::read(&path)?;
        let file = nsf_format::parse(&bytes)?;
        let mut machine = NsfMachine::new(&file, Region::Ntsc)?;
        let mut sink = BoundedEventBuffer::with_capacity(65_536);
        machine.start_track(&file, 0, &mut sink)?;
        let mut mixer = ApuMixer::default();
        let mut independent = [0; 5];
        let end = ClockProfile::ntsc().cpu_cycles_before(MasterTick(
            ClockProfile::ntsc().master_hz.num() / ClockProfile::ntsc().master_hz.den(),
        ));
        for _ in machine.cpu_cycles()..end {
            machine.clock_cpu_cycle(&mut sink)?;
            for event in sink.drain() {
                let i = usize::from(event.channel.index);
                match event.payload {
                    nes_hardware::AudioEventPayload::Snapshot(s) => independent[i] = s.dac_level,
                    nes_hardware::AudioEventPayload::DacLevel(level) => independent[i] = level,
                    _ => {}
                }
                mixer.consume(&event)?;
            }
            assert!((mixer.output() - independent_mix(independent)).abs() <= 1e-12);
        }
        println!("PASS: {name} per-cycle nonlinear mix");
    }
    Ok(())
}

fn digest_events(hash: &mut Sha256, events: &[TimedAudioEvent]) {
    // Hash the full typed event, not only DAC payloads.
    use std::hash::{Hash, Hasher};
    struct DigestHasher<'a>(&'a mut Sha256);
    impl Hasher for DigestHasher<'_> {
        fn finish(&self) -> u64 {
            unreachable!("streaming hash has no u64 finish")
        }
        fn write(&mut self, bytes: &[u8]) {
            self.0.update(bytes);
        }
    }
    for event in events {
        event.hash(&mut DigestHasher(hash));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Authentic,
    Enhanced,
}

fn deadline(frame: u64, rate: u32, profile: ClockProfile) -> MasterTick {
    MasterTick(
        (u128::from(frame) * u128::from(profile.master_hz.num()))
            .div_ceil(u128::from(rate) * u128::from(profile.master_hz.den())) as u64,
    )
}

/// Renders `events` in `block`-frame windows; Enhanced stems are concatenated per channel.
fn render_blocks(
    mode: Mode,
    events: &[TimedAudioEvent],
    rate: u32,
    frames: u64,
    block: u64,
    profile: ClockProfile,
) -> Result<Vec<f32>, Error> {
    let mut authentic = AuthenticRenderer::new(profile, rate, BoardProfile::Raw)?;
    let mut enhanced = EnhancedRenderer::new(profile, rate)?;
    let mut mono = Vec::new();
    let mut stems: [Vec<f32>; 5] = Default::default();
    let mut offset = 0;
    for frame in (block..frames)
        .step_by(block as usize)
        .chain(std::iter::once(frames))
    {
        let tick = deadline(frame, rate, profile);
        let end = events.partition_point(|event| event.at < tick);
        match mode {
            Mode::Authentic => authentic.render_window(&events[offset..end], tick, &mut mono)?,
            Mode::Enhanced => {
                for (all, stem) in stems
                    .iter_mut()
                    .zip(enhanced.render_window(&events[offset..end], tick)?)
                {
                    all.extend_from_slice(&stem.samples);
                }
            }
        }
        offset = end;
    }
    Ok(match mode {
        Mode::Authentic => mono,
        Mode::Enhanced => stems.concat(),
    })
}

/// Hardware trace hash, every event and the rendered output.
type LiveRun = ([u8; 32], Vec<TimedAudioEvent>, Vec<f32>);

/// Plays Tetris song 1 for 60 s with the live machine feeding one renderer on 4096-frame
/// deadlines. Returns the hardware trace hash, every event and the rendered output.
fn live_run(file: &nsf_format::NsfFile<'_>, rate: u32, mode: Mode) -> Result<LiveRun, Error> {
    let profile = ClockProfile::ntsc();
    let mut machine = NsfMachine::new(file, Region::Ntsc)?;
    let mut sink = BoundedEventBuffer::with_capacity(65_536);
    machine.start_track(file, 0, &mut sink)?;
    let mut authentic = AuthenticRenderer::new(profile, rate, BoardProfile::Raw)?;
    let mut enhanced = EnhancedRenderer::new(profile, rate)?;
    let mut hash = Sha256::new();
    let mut events: Vec<_> = sink.drain().collect();
    let mut all_events = Vec::new();
    let mut mono = Vec::new();
    let mut stems: [Vec<f32>; 5] = Default::default();
    let frames = 60 * u64::from(rate);
    for frame in (4096..frames).step_by(4096).chain(std::iter::once(frames)) {
        let tick = deadline(frame, rate, profile);
        let report = machine.run_until(
            tick,
            &mut sink,
            ExecutionBudget {
                max_cpu_cycles: 1_000_000,
            },
        )?;
        if report.stop != StopReason::Reached {
            return Err(format!("machine stopped early: {:?}", report.stop).into());
        }
        events.extend(sink.drain());
        // A completed CPU cycle can be just past the requested device deadline.
        let split = events.partition_point(|event| event.at < tick);
        digest_events(&mut hash, &events[..split]);
        match mode {
            Mode::Authentic => authentic.render_window(&events[..split], tick, &mut mono)?,
            Mode::Enhanced => {
                for (all, stem) in stems
                    .iter_mut()
                    .zip(enhanced.render_window(&events[..split], tick)?)
                {
                    all.extend_from_slice(&stem.samples);
                }
            }
        }
        all_events.extend_from_slice(&events[..split]);
        events.drain(..split);
    }
    digest_events(&mut hash, &events);
    let output = match mode {
        Mode::Authentic => mono,
        Mode::Enhanced => {
            if stems.iter().any(|stem| stem.len() != frames as usize) {
                return Err("Enhanced stems are not frame-locked".into());
            }
            stems.concat()
        }
    };
    Ok((hash.finalize().into(), all_events, output))
}

fn determinism(root: &Path) -> Result<(), Error> {
    let bytes = fs::read(
        root.join("_local")
            .join("nsf-examples")
            .join("Tetris (1989-11)(Nintendo R&D1)(Nintendo).nsf"),
    )?;
    let file = nsf_format::parse(&bytes)?;
    let profile = ClockProfile::ntsc();
    let mut expected_trace = None;
    for rate in [44_100, 48_000, 96_000] {
        let frames = 60 * u64::from(rate);
        for mode in [Mode::Authentic, Mode::Enhanced] {
            let (trace, all_events, reference) = live_run(&file, rate, mode)?;
            match expected_trace {
                Some(expected) => assert_eq!(
                    trace, expected,
                    "hardware trace changed at {rate} Hz in {mode:?}"
                ),
                None => expected_trace = Some(trace),
            }
            let (again, _, repeat) = live_run(&file, rate, mode)?;
            assert_eq!(
                again, trace,
                "{mode:?} at {rate} Hz: trace not deterministic"
            );
            assert!(
                repeat.len() == reference.len()
                    && reference
                        .iter()
                        .zip(&repeat)
                        .all(|(a, b)| a.to_bits() == b.to_bits()),
                "{mode:?} at {rate} Hz: output not deterministic"
            );
            for block in [1, 64, 512, 4096] {
                let output = render_blocks(mode, &all_events, rate, frames, block, profile)?;
                assert_eq!(reference.len(), output.len());
                assert!(
                    reference
                        .iter()
                        .zip(&output)
                        .all(|(a, b)| a.to_bits() == b.to_bits()),
                    "{mode:?} at {rate} Hz: block {block} output differs"
                );
            }
            println!(
                "PASS: Tetris song 1, 60 s, {rate} Hz, {mode:?}, blocks 1/64/512/4096, repeat run; hardware trace {trace:02x?}"
            );
        }
    }
    println!("PASS: hardware trace identical across Authentic/Enhanced and 44.1/48/96 kHz");
    Ok(())
}
fn main() -> Result<(), Error> {
    let root = nsfplay::repo_root();
    dac_files(&root)?;
    determinism(&root)
}
