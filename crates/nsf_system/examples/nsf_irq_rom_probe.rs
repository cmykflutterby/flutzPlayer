//! Builds interrupt-source ROMs and emulator-reference WAVs for Phase 7.6 hardware comparison.
//! `cargo run --release -p nsf_system --example nsf_irq_rom_probe`
#[path = "support/apu_harness.rs"]
mod apu_harness;
#[path = "support/nsfplay.rs"]
mod nsfplay;

use nes_hardware::{BoundedEventBuffer, ClockProfile, CpuBusCycle, Region};
use nes_render_authentic::{AuthenticRenderer, BoardProfile};
use nsf_system::NsfMachine;
use std::{error::Error, fs, path::Path};

const IRQ_RELOAD: u16 = 30_000;
const DURATION_SECONDS: u64 = 5;
const PCM_GAIN: f32 = 0.8;
// Pulse timer $0FD gives about 440 Hz on NTSC. Periods whose sweep add-mode target exceeds
// $7FF (for example $7FF with an unwritten $4001) mute the pulse on hardware.
const PULSE_TIMER_LOW: u8 = 0xfd;
const PULSE_TIMER_HIGH: u8 = 0x00;
// RMS floor that separates the marker tone from filter transients in an otherwise silent render.
const MIN_AUDIBLE_RMS: f32 = 0.02;
const SAW_LOAD: u16 = 0xe000;
const SAW_INIT: u16 = 0xe001;
const SAW_PLAY: u16 = 0xe053;
const SAW_NMI_WRAPPER: u16 = 0x8100;
const SAW_SECONDS: u64 = 60;
// FME-7 saw-song port code, placed in the NSF image's zero-filled tail ($E3A6-$FFF9).
const FME7_SAW_RESET: u16 = 0xe400;
const FME7_SAW_IRQ: u16 = 0xe500;
const FME7_SAW_RATE_HELPER: u16 = 0xe5c0;
const FME7_SAW_TABLES: u16 = 0xe600;
const NTSC_DMC_PERIODS: [u16; 16] = [
    428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54,
];

type ProbeError = Box<dyn Error>;

fn put(prg: &mut [u8], address: u16, bytes: &[u8]) -> Result<(), ProbeError> {
    let start = usize::from(
        address
            .checked_sub(0x8000)
            .ok_or("program address below PRG")?,
    );
    let end = start
        .checked_add(bytes.len())
        .ok_or("program length overflow")?;
    let destination = prg.get_mut(start..end).ok_or("program exceeds PRG image")?;
    destination.copy_from_slice(bytes);
    Ok(())
}

fn nrom_header() -> [u8; 16] {
    [
        b'N', b'E', b'S', 0x1a, 2, 0, 0, 0x08, 0, 0, 0, 7, 0, 0, 0, 0,
    ]
}

fn nrom_rom(init: &[u8], irq: &[u8], sample: bool) -> Result<Vec<u8>, ProbeError> {
    let mut prg = vec![0; 0x8000];
    put(&mut prg, 0x8000, init)?;
    put(&mut prg, 0x8100, irq)?;
    if sample {
        prg[0x4000..0x5000].fill(0x00);
    }
    for (offset, vector) in [(0x7ffa, 0x8100u16), (0x7ffc, 0x8000), (0x7ffe, 0x8100)] {
        prg[offset..offset + 2].copy_from_slice(&vector.to_le_bytes());
    }
    let mut rom = nrom_header().to_vec();
    rom.extend_from_slice(&prg);
    Ok(rom)
}

fn irq_main(setup: &[u8]) -> Vec<u8> {
    let mut code = vec![0x78, 0xd8, 0xa2, 0xff, 0x9a];
    code.extend_from_slice(setup);
    code.extend_from_slice(&[0x58]);
    let loop_address = 0x8000 + code.len() as u16;
    code.extend_from_slice(&[0x4c]);
    code.extend_from_slice(&loop_address.to_le_bytes());
    code
}

fn marker_irq(ack: &[u8], restart: &[u8]) -> Vec<u8> {
    let mut code = vec![0x48];
    code.extend_from_slice(ack);
    code.extend_from_slice(&marker_update());
    code.extend_from_slice(restart);
    code.extend_from_slice(&[0x68, 0x40]);
    code
}

fn marker_update() -> [u8; 17] {
    [
        0xa5, 0x00, // LDA marker
        0x49, 0x01, // EOR #1
        0x85, 0x00, // STA marker
        0xf0, 0x04, // BEQ quiet
        0xa9, 0xbf, // LDA #pulse volume 15
        0xd0, 0x02, // BNE store
        0xa9, 0xb0, // quiet: LDA #pulse volume 0
        0x8d, 0x00, 0x40, // store: STA $4000
    ]
}

fn frame_irq_rom() -> Result<Vec<u8>, ProbeError> {
    let setup = [
        0xa9,
        0x00,
        0x85,
        0x00, // LDA #0 / STA marker
        0xa9,
        0x00,
        0x8d,
        0x15,
        0x40, // disable DMC and channel IRQs
        0xa9,
        0x01,
        0x8d,
        0x15,
        0x40, // enable pulse 1
        0xa9,
        0xbf,
        0x8d,
        0x00,
        0x40, // pulse 1 constant-volume tone, halted length
        0xa9,
        PULSE_TIMER_LOW,
        0x8d,
        0x02,
        0x40, // pulse 1 timer low
        0xa9,
        PULSE_TIMER_HIGH,
        0x8d,
        0x03,
        0x40, // pulse 1 timer high
        0xa9,
        0x00,
        0x8d,
        0x17,
        0x40, // enable four-step frame IRQ
    ];
    let handler = marker_irq(&[0xad, 0x15, 0x40], &[]);
    nrom_rom(&irq_main(&setup), &handler, false)
}

fn dmc_irq_rom() -> Result<Vec<u8>, ProbeError> {
    let setup = [
        0xa9,
        0x00,
        0x85,
        0x00, // LDA #0 / STA marker
        0xa9,
        0x01,
        0x8d,
        0x15,
        0x40, // enable pulse 1
        0xa9,
        0xbf,
        0x8d,
        0x00,
        0x40, // pulse 1 constant-volume tone, halted length
        0xa9,
        PULSE_TIMER_LOW,
        0x8d,
        0x02,
        0x40, // pulse 1 timer low
        0xa9,
        PULSE_TIMER_HIGH,
        0x8d,
        0x03,
        0x40, // pulse 1 timer high
        0xa9,
        0x40,
        0x8d,
        0x17,
        0x40, // inhibit frame-counter IRQs
        0xa9,
        0x80,
        0x8d,
        0x10,
        0x40, // DMC IRQ enabled, slowest rate
        0xa9,
        0x00,
        0x8d,
        0x12,
        0x40, // sample starts at $C000
        0xa9,
        0x1f,
        0x8d,
        0x13,
        0x40, // 497-byte sample
        0xa9,
        0x11,
        0x8d,
        0x15,
        0x40, // start DMC and keep pulse 1 enabled
    ];
    let restart = [
        0xa9, 0x80, 0x8d, 0x10, 0x40, // re-enable sample-end IRQ
        0xa9, 0x11, 0x8d, 0x15, 0x40, // restart sample and keep pulse 1 enabled
    ];
    let handler = marker_irq(&[0xa9, 0x00, 0x8d, 0x10, 0x40], &restart);
    nrom_rom(&irq_main(&setup), &handler, true)
}

fn fme7_write(code: &mut Vec<u8>, command: u8, value: u8) {
    code.extend_from_slice(&[0xa9, command, 0x8d, 0x00, 0x80]);
    code.extend_from_slice(&[0xa9, value, 0x8d, 0x00, 0xa0]);
}

fn fme7_load_and_enable(code: &mut Vec<u8>) {
    fme7_write(code, 0x0e, IRQ_RELOAD as u8);
    fme7_write(code, 0x0f, (IRQ_RELOAD >> 8) as u8);
    fme7_write(code, 0x0d, 0x81);
}

fn fme7_irq_rom() -> Result<Vec<u8>, ProbeError> {
    let mut init = vec![
        0x78,
        0xd8,
        0xa2,
        0xff,
        0x9a, // SEI / CLD / initialize stack
        0xa9,
        0x00,
        0x85,
        0x00, // clear marker state
        0xa9,
        0x01,
        0x8d,
        0x15,
        0x40, // enable pulse 1
        0xa9,
        0xbf,
        0x8d,
        0x00,
        0x40, // pulse 1 constant-volume tone, halted length
        0xa9,
        PULSE_TIMER_LOW,
        0x8d,
        0x02,
        0x40, // pulse 1 timer low
        0xa9,
        PULSE_TIMER_HIGH,
        0x8d,
        0x03,
        0x40, // pulse 1 timer high
    ];
    fme7_load_and_enable(&mut init);
    init.extend_from_slice(&[0x58]);
    let loop_address = 0xe000 + init.len() as u16;
    init.extend_from_slice(&[0x4c]);
    init.extend_from_slice(&loop_address.to_le_bytes());

    let mut handler = vec![0x48];
    fme7_write(&mut handler, 0x0d, 0x00);
    handler.extend_from_slice(&marker_update());
    fme7_load_and_enable(&mut handler);
    handler.extend_from_slice(&[0x68, 0x40]);

    let mut prg = vec![0; 0x8000];
    put(&mut prg, 0xe000, &init)?;
    put(&mut prg, 0xe100, &handler)?;
    for (offset, vector) in [(0x7ffa, 0xe100u16), (0x7ffc, 0xe000), (0x7ffe, 0xe100)] {
        prg[offset..offset + 2].copy_from_slice(&vector.to_le_bytes());
    }
    let header = [
        b'N', b'E', b'S', 0x1a, 2, 0, 0x50, 0x40, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut rom = header.to_vec();
    rom.extend_from_slice(&prg);
    Ok(rom)
}

/// Checks the mapper-69 header and that the reset/IRQ vectors point at the expected fixed-bank
/// entry code (`SEI` and `PHA`).
fn validate_fme7_rom(rom: &[u8], expected_reset: u16, expected_irq: u16) -> Result<(), ProbeError> {
    if rom.len() != 16 + 0x8000 || &rom[..4] != b"NES\x1a" {
        return Err("FME-7 fixture has an invalid iNES image size or signature".into());
    }
    let mapper = (u16::from(rom[6] >> 4)) | u16::from(rom[7] & 0xf0);
    if mapper != 69 {
        return Err(format!("FME-7 fixture header selects mapper {mapper}, not 69").into());
    }
    let prg = &rom[16..];
    let reset = u16::from_le_bytes([prg[0x7ffc], prg[0x7ffd]]);
    let irq = u16::from_le_bytes([prg[0x7ffe], prg[0x7fff]]);
    if reset != expected_reset
        || irq != expected_irq
        || reset < 0xe000
        || irq < 0xe000
        || prg[usize::from(reset - 0x8000)] != 0x78
        || prg[usize::from(irq - 0x8000)] != 0x48
    {
        return Err(format!(
            "FME-7 fixture has unexpected fixed-bank code or vectors: reset ${reset:04X}, IRQ ${irq:04X}"
        )
        .into());
    }
    Ok(())
}

fn nsf2_timer_reference() -> Result<Vec<u8>, ProbeError> {
    let mut init = vec![
        0x78, // SEI
        0xa9,
        0x40,
        0x8d,
        0xfe,
        0xff, // IRQ vector low
        0xa9,
        0x80,
        0x8d,
        0xff,
        0xff, // IRQ vector high
        0xa9,
        IRQ_RELOAD as u8,
        0x8d,
        0x1b,
        0x40,
        0xa9,
        (IRQ_RELOAD >> 8) as u8,
        0x8d,
        0x1c,
        0x40,
        0xa9,
        0x01,
        0x8d,
        0x1d,
        0x40, // activate NSF2 timer
        0xa9,
        0x01,
        0x8d,
        0x15,
        0x40, // enable pulse 1
        0xa9,
        0xbf,
        0x8d,
        0x00,
        0x40, // pulse 1 constant-volume tone, halted length
        0xa9,
        PULSE_TIMER_LOW,
        0x8d,
        0x02,
        0x40, // pulse 1 timer low
        0xa9,
        PULSE_TIMER_HIGH,
        0x8d,
        0x03,
        0x40, // pulse 1 timer high
        0x58,
        0x60, // CLI / RTS
    ];
    let handler = marker_irq(&[0xad, 0x1d, 0x40], &[]);
    init.resize(0x40, 0xea);
    init.extend_from_slice(&handler);

    let mut image = vec![0; 128 + 0x8000];
    image[..8].copy_from_slice(b"NESM\x1a\x01\x01\x01");
    image[5] = 2;
    image[8..14].copy_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x00, 0x00]);
    image[0x78..0x7a].copy_from_slice(&16_639u16.to_le_bytes());
    image[0x7a..0x7c].copy_from_slice(&19_997u16.to_le_bytes());
    image[0x7c] = 0x10;
    image[128..].fill(0xa5);
    image[128..128 + init.len()].copy_from_slice(&init);
    Ok(image)
}

fn write_audio(path: &Path, samples: &[f32], rate: u32) -> Result<(), ProbeError> {
    let peak = samples
        .iter()
        .map(|sample| sample.abs())
        .fold(0.0_f32, f32::max);
    if !peak.is_finite() || peak * PCM_GAIN > 1.0 {
        return Err(format!("{} would clip at fixed gain {PCM_GAIN}", path.display()).into());
    }
    let settled = &samples[(rate as usize / 10).min(samples.len())..];
    let rms = (settled.iter().map(|sample| sample * sample).sum::<f32>()
        / settled.len().max(1) as f32)
        .sqrt();
    if rms < MIN_AUDIBLE_RMS {
        return Err(format!(
            "{} is effectively silent (RMS {rms:.6} after 100 ms); hardware testers would hear nothing",
            path.display()
        )
        .into());
    }
    let pcm: Vec<i16> = samples
        .iter()
        .map(|sample| (sample * PCM_GAIN * f32::from(i16::MAX)).round() as i16)
        .collect();
    nsfplay::write_wav(path, &pcm)?;
    println!(
        "WAV {} ({:.3}s, peak {peak:.6}, RMS {rms:.6}, fixed gain {PCM_GAIN})",
        path.display(),
        samples.len() as f64 / f64::from(rate)
    );
    Ok(())
}

/// Runs `seconds` of a mapper-0 or mapper-69 ROM through the public CPU/APU harness, calling
/// `observe` after each completed cycle with that cycle's bus access, and returns 48 kHz
/// Famicom-board samples.
fn run_apu_rom(
    rom: &[u8],
    seconds: u64,
    mut observe: impl FnMut(&apu_harness::ApuMachine, Option<CpuBusCycle>),
) -> Result<Vec<f32>, ProbeError> {
    let profile = ClockProfile::ntsc();
    let mut machine = apu_harness::ApuMachine::new(rom, profile)?;
    let mut renderer = AuthenticRenderer::new(profile, 48_000, BoardProfile::Famicom)?;
    let cycles = (u128::from(profile.cpu_hz().num()) * u128::from(seconds)
        / u128::from(profile.cpu_hz().den())) as u64;
    let mut events = Vec::new();
    let mut samples = Vec::new();
    for cycle in 0..cycles {
        let access = machine.begin_cycle()?;
        machine.end_cycle()?;
        observe(&machine, access);
        machine.drain_events(|event| {
            events.push(event);
        });
        if (cycle + 1).is_multiple_of(1024) || cycle + 1 == cycles {
            renderer.render_window(&events, profile.cpu_cycle_start(cycle + 1), &mut samples)?;
            events.clear();
        }
    }
    Ok(samples)
}

/// Renders `seconds` of a ROM to `<stem>-famicom.wav` and returns the write count for each APU
/// register `$4000-$4017`.
fn render_apu_rom(
    rom: &[u8],
    out: &Path,
    stem: &str,
    seconds: u64,
) -> Result<[u64; 0x18], ProbeError> {
    let mut writes = [0_u64; 0x18];
    let samples = run_apu_rom(rom, seconds, |_, access| {
        if let Some(CpuBusCycle::Write(write)) = access {
            if let Some(count) = write
                .address
                .checked_sub(0x4000)
                .and_then(|register| writes.get_mut(usize::from(register)))
            {
                *count += 1;
            }
        }
    })?;
    write_audio(&out.join(format!("{stem}-famicom.wav")), &samples, 48_000)?;
    Ok(writes)
}

fn render_marker_rom(
    rom: &[u8],
    out: &Path,
    stem: &str,
    expected: std::ops::RangeInclusive<u64>,
) -> Result<u64, ProbeError> {
    let marker_events = render_apu_rom(rom, out, stem, DURATION_SECONDS)?[0];
    if !expected.contains(&marker_events) {
        return Err(format!("{stem}: unexpected pulse-volume write count {marker_events}").into());
    }
    println!(
        "ROM {} ({marker_events} marker events)",
        out.join(format!("{stem}.nes")).display()
    );
    Ok(marker_events)
}

/// Loads the pinned `nsf2_saw_song.nsf` (Blargg's DMC saw, NSF2 port by Brad Smith; the
/// nes-audio-tests files may be redistributed and modified) and returns its 8 KiB `$E000` image.
fn saw_song_image() -> Result<Vec<u8>, ProbeError> {
    let path = nsfplay::repo_root()
        .join("_local")
        .join("nsf-tests")
        .join("at")
        .join("nsf2_saw_song.nsf");
    let nsf = fs::read(&path).map_err(|error| {
        format!(
            "{}: {error}; run .\\nsf-audio\\get-test-files.ps1 first",
            path.display()
        )
    })?;
    let word = |offset: usize| u16::from_le_bytes([nsf[offset], nsf[offset + 1]]);
    if nsf.len() != 128 + 0x2000
        || &nsf[..5] != b"NESM\x1a"
        || word(0x08) != SAW_LOAD
        || word(0x0a) != SAW_INIT
        || word(0x0c) != SAW_PLAY
        || nsf[0x70..0x78].iter().any(|&bank| bank != 0)
    {
        return Err(format!(
            "{}: not the expected unbanked $E000 NSF2 saw-song image",
            path.display()
        )
        .into());
    }
    Ok(nsf[128..].to_vec())
}

/// NSF-player power-on for the saw song, assembled at `base`: clears RAM and the APU, runs the
/// NSF2 first INIT (Y=`$80`), enables the vblank NMI that calls PLAY, then the non-returning
/// second INIT (Y=`$81`). `prologue` runs right after the stack is set and `before_second_init`
/// right before the second INIT.
fn saw_reset_code(base: u16, prologue: &[u8], before_second_init: &[u8]) -> Vec<u8> {
    let [init_low, init_high] = SAW_INIT.to_le_bytes();
    let mut reset = vec![0x78, 0xd8, 0xa2, 0xff, 0x9a]; // SEI / CLD / initialize stack
    reset.extend_from_slice(prologue);
    reset.extend_from_slice(&[
        0xa9, 0x00, 0x8d, 0x00, 0x20, // NMI off
        0x8d, 0x01, 0x20, // rendering off
        0x8d, 0x10, 0x40, // DMC IRQ off
        0xa9, 0x40, 0x8d, 0x17, 0x40, // frame IRQ inhibited
        0x2c, 0x02, 0x20, // clear vblank flag
        0x2c, 0x02, 0x20, 0x10, 0xfb, // wait for first vblank
        0xa9, 0x00, 0xaa, // clear $0000-$07FF as an NSF player does
        0x95, 0x00, // STA $00,X
        0x9d, 0x00, 0x01, 0x9d, 0x00, 0x02, 0x9d, 0x00, 0x03, 0x9d, 0x00, 0x04, 0x9d, 0x00, 0x05,
        0x9d, 0x00, 0x06, 0x9d, 0x00, 0x07, // STA $0100-$0700,X
        0xe8, 0xd0, 0xe6, // INX / BNE clear
        0x2c, 0x02, 0x20, 0x10, 0xfb, // wait for second vblank (PPU ready for $2000)
        0xa2, 0x13, 0xa9, 0x00, // $4000-$4013 = 0
        0x9d, 0x00, 0x40, 0xca, 0x10, 0xfa, // STA $4000,X / DEX / BPL
        0x8d, 0x15, 0x40, // $4015 = 0
        0xa9, 0x0f, 0x8d, 0x15, 0x40, // $4015 = $0F
        0xa9, 0x40, 0x8d, 0x17, 0x40, // $4017 = $40
        0xa9, 0x00, 0xa2, 0x00, 0xa0, 0x80, // song 0, NTSC, Y=$80 (first NSF2 INIT)
        0x20, init_low, init_high, // JSR INIT
        0xa9, 0x80, 0x8d, 0x00, 0x20, // enable vblank NMI (PLAY)
    ]);
    reset.extend_from_slice(before_second_init);
    reset.extend_from_slice(&[
        0xa9, 0x00, 0xa2, 0x00, 0xa0,
        0x81, // song 0, NTSC, Y=$81 (second INIT, non-returning)
        0x20, init_low, init_high, // JSR INIT
    ]);
    let idle = base + reset.len() as u16;
    reset.push(0x4c);
    reset.extend_from_slice(&idle.to_le_bytes());
    reset
}

/// Wraps the saw song in a mapper-0 ROM. The 8 KiB image is placed unchanged at `$E000`; only
/// the vectors change, and a real PPU vblank NMI calls PLAY.
fn saw_song_rom() -> Result<Vec<u8>, ProbeError> {
    let image = saw_song_image()?;
    let [play_low, play_high] = SAW_PLAY.to_le_bytes();
    let mut prg = vec![0; 0x8000];
    put(&mut prg, 0x8000, &saw_reset_code(0x8000, &[], &[]))?;
    put(
        &mut prg,
        SAW_NMI_WRAPPER,
        &[0x20, play_low, play_high, 0x40],
    )?;
    prg[0x6000..].copy_from_slice(&image);
    let irq = u16::from_le_bytes([prg[0x7ffe], prg[0x7fff]]);
    if irq < SAW_LOAD {
        return Err(format!("saw-song IRQ vector ${irq:04X} is outside the NSF image").into());
    }
    prg[0x7ffa..0x7ffc].copy_from_slice(&SAW_NMI_WRAPPER.to_le_bytes());
    prg[0x7ffc..0x7ffe].copy_from_slice(&0x8000_u16.to_le_bytes());
    let mut rom = nrom_header().to_vec();
    rom.extend_from_slice(&prg);
    Ok(rom)
}

/// Replaces `expected` at `address` in the `$E000` image, failing if the image differs.
fn patch_image(
    image: &mut [u8],
    address: u16,
    expected: &[u8],
    replacement: &[u8],
) -> Result<(), ProbeError> {
    let start = usize::from(address - SAW_LOAD);
    let slot = &mut image[start..start + expected.len()];
    if slot != expected {
        return Err(format!("saw-song image at ${address:04X} is not {expected:02X?}").into());
    }
    slot.copy_from_slice(replacement);
    Ok(())
}

/// Appends `LDA #command / STA $8000 / LDA table,X / STA $A000`.
fn fme7_write_indexed(code: &mut Vec<u8>, command: u8, table: u16) {
    let [low, high] = table.to_le_bytes();
    code.extend_from_slice(&[0xa9, command, 0x8d, 0x00, 0x80]);
    code.extend_from_slice(&[0xbd, low, high, 0x8d, 0x00, 0xa0]);
}

/// FME-7 port of the saw song. The song's DMC sample-end IRQs become FME-7 cycle-counter IRQs:
/// the DMC loops its silent one-byte sample with its IRQ off, and an IRQ pre-wrapper reloads the
/// counter with 8 x the DMC period (one sample byte) the song's handler is about to select, then
/// jumps to the song's unchanged handler at `$E09A`. `latency` is the cycle count from counter
/// IRQ to counter restart for the [table-value-negative, table-value-positive] handler paths,
/// subtracted so each IRQ interval equals the DMC byte period.
fn fme7_saw_song_rom(latency: [u16; 2]) -> Result<Vec<u8>, ProbeError> {
    let mut image = saw_song_image()?;
    if image[usize::from(FME7_SAW_RESET - SAW_LOAD)..0x1ffa]
        .iter()
        .any(|&byte| byte != 0)
    {
        return Err("saw-song image has data where the FME-7 port code goes".into());
    }
    // The NSF2 writable IRQ vector stores would hit the FME-7 parameter register.
    patch_image(&mut image, 0xe009, &[0x8d, 0xfe, 0xff], &[0xea; 3])?;
    patch_image(&mut image, 0xe00e, &[0x8d, 0xff, 0xff], &[0xea; 3])?;
    // DMC: loop, IRQ off, same rate $E.
    patch_image(&mut image, 0xe019, &[0xa9, 0x8e], &[0xa9, 0x4e])?;
    let [helper_low, helper_high] = FME7_SAW_RATE_HELPER.to_le_bytes();
    patch_image(
        &mut image,
        0xe0b0,
        &[0x8d, 0x10, 0x40],
        &[0x20, helper_low, helper_high],
    )?;

    let mut tables = [0_u8; 64];
    for (index, period) in NTSC_DMC_PERIODS.iter().enumerate() {
        for (path, latency) in latency.iter().enumerate() {
            let reload = (8 * period - 1)
                .checked_sub(*latency)
                .ok_or("FME-7 handler latency exceeds a DMC byte period")?;
            let [low, high] = reload.to_le_bytes();
            tables[path * 32 + index] = low;
            tables[path * 32 + 16 + index] = high;
        }
    }
    let table = |path: u16, high: u16| FME7_SAW_TABLES + path * 32 + high * 16;

    let mut stop = Vec::new();
    fme7_write(&mut stop, 0x0d, 0x00);
    let mut pre = vec![
        0x48, 0x8a, 0x48, // PHA / TXA / PHA
        0xa6, 0x01, 0xbd, 0x9f, 0xe1, // LDX $01 / LDA $E19F,X (the song handler's first read)
        0x30, 0x00, // BMI negative (offset patched below)
    ];
    let branch = pre.len() - 1;
    pre.extend_from_slice(&[0xa6, 0x00, 0xbd, 0x9f, 0xe1]); // LDX $00 / LDA $E19F,X
    pre.extend_from_slice(&[0x29, 0x0f, 0xaa]); // AND #$0F / TAX
    pre.extend_from_slice(&stop);
    fme7_write_indexed(&mut pre, 0x0e, table(1, 0));
    fme7_write_indexed(&mut pre, 0x0f, table(1, 1));
    let jump = pre.len();
    pre.extend_from_slice(&[0x4c, 0x00, 0x00]); // JMP start (patched below)
    pre[branch] = u8::try_from(pre.len() - branch - 1)?;
    pre.extend_from_slice(&[0x29, 0x0f, 0xaa]); // negative: AND #$0F / TAX
    pre.extend_from_slice(&stop);
    fme7_write_indexed(&mut pre, 0x0e, table(0, 0));
    fme7_write_indexed(&mut pre, 0x0f, table(0, 1));
    let start = FME7_SAW_IRQ + pre.len() as u16;
    pre[jump + 1..jump + 3].copy_from_slice(&start.to_le_bytes());
    fme7_write(&mut pre, 0x0d, 0x81); // start counter, IRQ on
    pre.extend_from_slice(&[0x68, 0xaa, 0x68, 0x4c, 0x9a, 0xe0]); // PLA / TAX / PLA / JMP $E09A

    let helper = [
        0x29, 0x0f, 0x09, 0x40, // AND #$0F / ORA #$40: same rate, loop, IRQ off
        0x8d, 0x10, 0x40, 0x60, // STA $4010 / RTS
    ];

    let mut prologue = Vec::new();
    fme7_write(&mut prologue, 0x0d, 0x00); // counter and IRQ off
    for (command, bank) in [(0x09, 0), (0x0a, 1), (0x0b, 2)] {
        fme7_write(&mut prologue, command, bank); // $8000-$DFFF: zero banks, DMC sample at $C000
    }
    let initial = 8 * NTSC_DMC_PERIODS[0xe] - 1;
    let mut before_second_init = Vec::new();
    fme7_write(&mut before_second_init, 0x0e, initial as u8);
    fme7_write(&mut before_second_init, 0x0f, (initial >> 8) as u8);
    fme7_write(&mut before_second_init, 0x0d, 0x81);
    let reset = saw_reset_code(FME7_SAW_RESET, &prologue, &before_second_init);

    for (address, code) in [
        (FME7_SAW_RESET, &reset[..]),
        (FME7_SAW_IRQ, &pre[..]),
        (FME7_SAW_RATE_HELPER, &helper[..]),
        (FME7_SAW_TABLES, &tables[..]),
    ] {
        let start = usize::from(address - SAW_LOAD);
        image[start..start + code.len()].copy_from_slice(code);
    }
    if usize::from(FME7_SAW_IRQ - FME7_SAW_RESET) < reset.len()
        || usize::from(FME7_SAW_RATE_HELPER - FME7_SAW_IRQ) < pre.len()
    {
        return Err("FME-7 saw-song port code overlaps".into());
    }
    image[0x1ffc..0x1ffe].copy_from_slice(&FME7_SAW_RESET.to_le_bytes());
    image[0x1ffe..0x2000].copy_from_slice(&FME7_SAW_IRQ.to_le_bytes());

    let mut prg = vec![0; 0x8000];
    prg[0x6000..].copy_from_slice(&image);
    let header = [
        b'N', b'E', b'S', 0x1a, 2, 0, 0x50, 0x40, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut rom = header.to_vec();
    rom.extend_from_slice(&prg);
    validate_fme7_rom(&rom, FME7_SAW_RESET, FME7_SAW_IRQ)?;
    Ok(rom)
}

/// One FME-7 IRQ interval: cycles from one counter IRQ to the next, the handler path and DMC
/// rate index selected in between, and the reload written.
struct Fme7Interval {
    cycles: u64,
    path: usize,
    rate: usize,
    reload: u16,
}

/// Rendered samples, measured IRQ intervals and APU register write counts of an FME-7 saw run.
struct Fme7SawRun {
    samples: Vec<f32>,
    intervals: Vec<Fme7Interval>,
    writes: [u64; 0x18],
}

/// Runs the FME-7 saw ROM and returns its rendered samples and measured IRQ intervals.
fn run_fme7_saw(rom: &[u8], seconds: u64) -> Result<Fme7SawRun, ProbeError> {
    let prg = &rom[16..];
    let table_byte = |address: u16| prg[usize::from(address - 0x8000)];
    let mut intervals = Vec::new();
    let mut writes = [0_u64; 0x18];
    let mut last_irq: Option<u64> = None;
    let mut pending: Option<(usize, usize)> = None;
    let mut previous = false;
    let samples = run_apu_rom(rom, seconds, |machine, access| {
        match access {
            Some(CpuBusCycle::Read(read))
                if (FME7_SAW_TABLES..FME7_SAW_TABLES + 64).contains(&read.address) =>
            {
                let offset = usize::from(read.address - FME7_SAW_TABLES);
                if offset % 32 < 16 {
                    pending = Some((offset / 32, offset % 16));
                }
            }
            Some(CpuBusCycle::Write(write)) => {
                if let Some(count) = write
                    .address
                    .checked_sub(0x4000)
                    .and_then(|register| writes.get_mut(usize::from(register)))
                {
                    *count += 1;
                }
            }
            _ => {}
        }
        let irq = machine.fme7_irq();
        if irq && !previous {
            let now = machine.cycle();
            if let (Some(last), Some((path, rate))) = (last_irq, pending.take()) {
                let base = FME7_SAW_TABLES + path as u16 * 32 + rate as u16;
                intervals.push(Fme7Interval {
                    cycles: now - last,
                    path,
                    rate,
                    reload: u16::from_le_bytes([table_byte(base), table_byte(base + 16)]),
                });
            }
            last_irq = Some(now);
        }
        previous = irq;
    })?;
    Ok(Fme7SawRun {
        samples,
        intervals,
        writes,
    })
}

/// Mean of `values` within 16 cycles of their median, which drops intervals stretched by a vblank
/// NMI landing between counter IRQ and reload, and the fraction within 4 cycles of `target`.
fn trimmed_stats(mut values: Vec<i64>, target: f64) -> Option<(f64, f64)> {
    values.sort_unstable();
    let median = *values.get(values.len() / 2)?;
    let kept: Vec<i64> = values
        .iter()
        .copied()
        .filter(|value| (value - median).abs() <= 16)
        .collect();
    let mean = kept.iter().sum::<i64>() as f64 / kept.len() as f64;
    let close = values
        .iter()
        .filter(|&&value| (value as f64 - target).abs() <= 4.0)
        .count();
    Some((mean, close as f64 / values.len() as f64))
}

/// Builds the FME-7 saw ROM, calibrating each handler path's IRQ-to-restart latency on the
/// emulated CPU over the full render length, then renders it and checks that the mean IRQ
/// interval on each path is within one cycle of 8 x the DMC period. Per-interval jitter of a few
/// cycles remains from 6502 IRQ entry (the current instruction finishes first) and DMC DMA.
fn render_fme7_saw_song(out: &Path) -> Result<(), ProbeError> {
    let calibration = run_fme7_saw(&fme7_saw_song_rom([0, 0])?, SAW_SECONDS)?.intervals;
    let mut latency = [0_u16; 2];
    for (path, slot) in latency.iter_mut().enumerate() {
        let excess = calibration
            .iter()
            .filter(|interval| interval.path == path)
            .map(|interval| interval.cycles as i64 - i64::from(interval.reload) - 1)
            .collect();
        let (mean, _) = trimmed_stats(excess, 0.0).ok_or("FME-7 saw calibration saw no IRQs")?;
        *slot = u16::try_from(mean.round() as i64)?;
    }
    let rom = fme7_saw_song_rom(latency)?;
    fs::write(out.join("fme7_saw_song.nes"), &rom)?;
    let Fme7SawRun {
        samples,
        intervals,
        writes,
    } = run_fme7_saw(&rom, SAW_SECONDS)?;
    let mut summary = Vec::new();
    for (path, latency) in latency.iter().enumerate() {
        let errors = intervals
            .iter()
            .filter(|interval| interval.path == path)
            .map(|interval| interval.cycles as i64 - 8 * i64::from(NTSC_DMC_PERIODS[interval.rate]))
            .collect::<Vec<_>>();
        let count = errors.len();
        let (mean, close) =
            trimmed_stats(errors, 0.0).ok_or("FME-7 saw render saw no IRQs on a handler path")?;
        if mean.abs() > 1.0 || close < 0.9 {
            return Err(format!(
                "fme7_saw_song path {path}: mean IRQ interval error {mean:+.2} cycles, {:.1}% within 4",
                close * 100.0
            )
            .into());
        }
        summary.push(format!(
            "path {path}: {count} intervals, latency {latency}, mean error {mean:+.2} cycles, {:.1}% within 4",
            close * 100.0
        ));
    }
    if writes[0x11] == 0 || writes[0x03] == 0 {
        return Err("fme7_saw_song: saw restarts or melody writes missing".into());
    }
    write_audio(&out.join("fme7_saw_song-famicom.wav"), &samples, 48_000)?;
    println!(
        "ROM {} ({} saw restarts, {} melody notes in {SAW_SECONDS} s; {})",
        out.join("fme7_saw_song.nes").display(),
        writes[0x11],
        writes[0x03],
        summary.join("; ")
    );
    Ok(())
}

fn render_saw_song(rom: &[u8], out: &Path) -> Result<(), ProbeError> {
    let writes = render_apu_rom(rom, out, "nsf2_saw_song", SAW_SECONDS)?;
    let (dmc_period, dac, pulse_high) = (writes[0x10], writes[0x11], writes[0x03]);
    // The IRQ handler writes $4010 on every DMC sample-end IRQ, about 1,200 per second.
    if dmc_period < 500 * SAW_SECONDS || dac == 0 || pulse_high == 0 {
        return Err(format!(
            "nsf2_saw_song: DMC IRQ path not running ($4010 {dmc_period}, $4011 {dac}, $4003 {pulse_high} writes)"
        )
        .into());
    }
    println!(
        "ROM {} ({dmc_period} DMC IRQ period writes, {dac} saw restarts, {pulse_high} melody notes in {SAW_SECONDS} s)",
        out.join("nsf2_saw_song.nes").display()
    );
    Ok(())
}

fn render_nsf2_reference(out: &Path) -> Result<(), ProbeError> {
    let bytes = nsf2_timer_reference()?;
    let file = nsf_format::parse(&bytes)?;
    let mut machine = NsfMachine::new(&file, Region::Ntsc)?;
    let profile = ClockProfile::ntsc();
    let mut sink = BoundedEventBuffer::with_capacity(65_536);
    machine.start_track(&file, 0, &mut sink)?;
    let mut events: Vec<_> = sink.drain().collect();
    let mut renderer = AuthenticRenderer::new(profile, 48_000, BoardProfile::Famicom)?;
    let mut samples = Vec::new();
    let mut irq_cycles = 0;
    let mut volume_writes = 0;
    let cycles = (u128::from(profile.cpu_hz().num()) * u128::from(DURATION_SECONDS)
        / u128::from(profile.cpu_hz().den())) as u64;
    for index in 0..cycles {
        let cycle = machine.clock_cpu_cycle(&mut sink)?;
        irq_cycles += u64::from(cycle.irq);
        if let Some(CpuBusCycle::Write(write)) = cycle.cpu_bus_cycle {
            volume_writes += usize::from(write.address == 0x4000);
        }
        events.extend(sink.drain());
        if (index + 1).is_multiple_of(1024) || index + 1 == cycles {
            renderer.render_window(
                &events,
                profile.cpu_cycle_start(machine.cpu_cycles()),
                &mut samples,
            )?;
            events.clear();
        }
    }
    if volume_writes < 150 || irq_cycles == 0 {
        return Err(format!(
            "NSF2 reference: only {volume_writes} volume writes and {irq_cycles} IRQ cycles"
        )
        .into());
    }
    write_audio(
        &out.join("nsf2_timer_reference-famicom.wav"),
        &samples,
        48_000,
    )?;
    println!(
        "NSF2 reference: {volume_writes} timer-driven volume writes and {irq_cycles} asserted IRQ cycles"
    );
    Ok(())
}

fn generate_guide(out: &Path) -> Result<(), ProbeError> {
    let guide = format!(
        "Phase 7.6 interrupt-source hardware fixtures (NTSC)\r\n\
         Generated by: cargo run --release -p nsf_system --example nsf_irq_rom_probe\r\n\
         Output directory: {}\r\n\r\n\
         apu_frame_irq.nes\r\n\
           Mapper 0. Four-step APU frame-counter IRQ; toggles pulse 1 volume at each interrupt.\r\n\
           Expected sound: a continuous buzzy ~440 Hz tone, gated on/off about 30 times per second. Compare with apu_frame_irq-famicom.wav.\r\n\
         apu_dmc_irq.nes\r\n\
           Mapper 0. DMC sample-end IRQ using a 497-byte sample at the slowest DMC rate; the handler restarts the sample.\r\n\
           Expected sound: a ~440 Hz tone that switches on/off roughly every 0.9 s (the DMC sample itself is silent). Compare with apu_dmc_irq-famicom.wav.\r\n\
         fme7_cycle_irq.nes\r\n\
           Mapper 69 (Sunsoft FME-7), no 5B expansion audio required. Uses its CPU-cycle counter and toggles pulse 1 volume.\r\n\
           Expected sound: a ~440 Hz tone gated about 30 times per second, close to nsf2_timer_reference-famicom.wav. The FME-7 test disables and reloads its counter in the IRQ handler, so its repeat phase includes handler work and is not identical to NSF2 auto-reload.\r\n\
         fme7_saw_song.nes  (primary saw-song fixture)\r\n\
           Mapper 69 (Sunsoft FME-7), no 5B expansion audio required. The pinned nsf2_saw_song.nsf code (Blargg's DMC saw wave, NSF2 port by Brad Smith) runs in the fixed $E000 bank with four patches: the NSF2 IRQ-vector stores are removed, and the DMC loops its silent sample with its IRQ disabled. The FME-7 CPU-cycle counter replaces the DMC sample-end IRQ: a small IRQ wrapper reloads the counter with 8 x the DMC period the song's handler is about to select (one DMC byte), then runs the song's unchanged IRQ handler. A real PPU vblank NMI replaces the NSF PLAY call.\r\n\
           Expected sound: the same two-voice Bach piece as nsf2_saw_song.nes, a buzzy saw-wave bass under a pulse melody, looping. Compare with fme7_saw_song-famicom.wav (first 60 s) for bass pitch, tone and tempo.\r\n\
           The reload values subtract handler latency calibrated on the emulated 6502 (mean interval within 1 CPU cycle of the DMC byte period; individual IRQs jitter by a few cycles because the 6502 finishes its current instruction first). A bass that is slightly rough compared with nsf2_saw_song.nes is expected; a bass clearly out of tune against the melody, missing, or a stuck single pitch is a failure.\r\n\
         nsf2_saw_song.nes  (optional comparison)\r\n\
           Mapper 0. The pinned nsf2_saw_song.nsf code (Blargg's DMC saw wave, NSF2 port by Brad Smith) runs unmodified at $E000; only the vectors differ. Its saw bass is made by DMC sample-end IRQs that rewrite $4010/$4011 and restart DMC; a real PPU vblank NMI replaces the NSF PLAY call. No NSF2 timer is involved.\r\n\
           Expected sound: a two-voice Bach piece, a buzzy saw-wave bass under a pulse melody, looping. The reference WAV covers the first 60 s. Compare with nsf2_saw_song-famicom.wav for bass pitch, tone and tempo.\r\n\
           The melody's pulse periods are tuned for NTSC hardware, so a bass out of tune against the melody points to DMC IRQ timing. Missing bass means the DMC IRQ path failed.\r\n\r\n\
         Pass/fail: every ROM must produce sound. Silence means the fixture or the IRQ source failed (or the cart did not load the ROM); report it as a failure. A steady ungated tone means the IRQ never fired or was never acknowledged.\r\n\r\n\
         Hardware procedure:\r\n\
           1. Use the AV Famicom + EverDrive N8 Pro as the primary setup. Record the console's line/headphone output to WAV at 48 kHz if possible.\r\n\
           2. Play the matching reference WAV from its start, then run/reset the ROM and record its audio from power-on. Keep capture gain fixed.\r\n\
           3. Compare gating rate and tone pitch against the reference WAV; listen for drift over its length.\r\n\
           4. fme7_cycle_irq.nes and fme7_saw_song.nes are iNES mapper 69. If the EverDrive menu rejects them, try the PowerPak only if its mapper-69 support is installed; do not treat a loader error as a hardware IRQ result.\r\n\
           5. Record the console, cartridge, ROM, capture file, and any visible timing/drift. These fixtures isolate IRQ sources; they do not validate a particular flash-cart NSF player.\r\n\r\n\
         Third-party saw-song references (optional, from cargo run --release -p nsf_system --example saw_song_reference_probe; needs crates\\nsf_system\\examples\\fceux\\get-fceux.ps1 first):\r\n\
           nsf2_saw_song-nsfplay.wav: NSFPlay nsf2wav render of the original nsf2_saw_song.nsf (NSF2 player, DMC IRQs), 60 s.\r\n\
           fme7_saw_song-fceux.wav: FCEUX 2.8.0 audio of fme7_saw_song.nes from power-on (AVI capture; press OK in its codec dialog), 60 s.\r\n\
         These use each program's own output filtering and level; compare pitch, tone and tempo, not loudness.\r\n\r\n\
         WAVs: mono PCM16, 48000 Hz, Famicom HPF, fixed gain 0.8, no normalization; five seconds each except nsf2_saw_song-famicom.wav and fme7_saw_song-famicom.wav (60 s each).\r\n\
         All WAVs are rendered from emulated APU output. The NSF2 reference runs an NSF2 program on NsfMachine with the cartridge-side $401B-$401D timer (30000-cycle reload); it is close to the FME-7 interval but excludes FME-7 handler restart latency.\r\n",
        out.display()
    );
    fs::write(out.join("README.txt"), guide)?;
    Ok(())
}

fn main() -> Result<(), ProbeError> {
    let out = nsfplay::repo_root()
        .join("_local")
        .join("runtime-tests")
        .join("nsf-host-listen");
    fs::create_dir_all(&out)?;

    let frame = frame_irq_rom()?;
    fs::write(out.join("apu_frame_irq.nes"), &frame)?;
    let frame_events = render_marker_rom(&frame, &out, "apu_frame_irq", 250..=350)?;

    let dmc = dmc_irq_rom()?;
    fs::write(out.join("apu_dmc_irq.nes"), &dmc)?;
    let dmc_events = render_marker_rom(&dmc, &out, "apu_dmc_irq", 4..=10)?;

    let fme7 = fme7_irq_rom()?;
    validate_fme7_rom(&fme7, 0xe000, 0xe100)?;
    fs::write(out.join("fme7_cycle_irq.nes"), fme7)?;
    render_nsf2_reference(&out)?;

    let saw = saw_song_rom()?;
    fs::write(out.join("nsf2_saw_song.nes"), &saw)?;
    render_saw_song(&saw, &out)?;
    render_fme7_saw_song(&out)?;
    generate_guide(&out)?;

    println!(
        "PASS: mapper-0 APU IRQ fixtures (frame {frame_events} markers, DMC {dmc_events}); mapper-69 FME-7 fixtures, NSF2 reference and saw-song ROMs"
    );
    println!("GUIDE {}", out.join("README.txt").display());
    Ok(())
}
