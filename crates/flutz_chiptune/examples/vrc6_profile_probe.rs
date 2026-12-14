//! Process-local Windows stack sampling and public-API VRC6 cost comparisons.
//!
//! Build release with `-C force-frame-pointers=yes -C debuginfo=2`.
//! Usage: vrc6_profile_probe <fixture-dir> <output-dir> [audio-seconds]
//!        vrc6_profile_probe --integrated <fixture.nsf> <output.md> <seconds> <on|off>
//!            [enhanced|authentic]
//! Requires GNU addr2line on PATH. No system-wide tracing or production instrumentation.

#![allow(unsafe_code)]

#[cfg(not(all(windows, target_arch = "x86_64")))]
compile_error!("This probe requires 64-bit Windows.");

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    ffi::c_void,
    fmt::Write as _,
    fs,
    hint::black_box,
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

use flutz_chiptune::{ChiptuneEngine, EngineOptions, RenderMode};
use nes_expansion_vrc6::{PulseRegisters, SawRegisters, Vrc6Audio, Vrc6Pulse, Vrc6Saw};
use nes_hardware::{
    AudioEventPayload, AudioEventSink, AudioSinkError, ChipEvent, ClockProfile, ExpansionChip,
    MasterTick, TimedAudioEvent,
};
use nes_render_enhanced::{EnhancedRenderer, SequencerPositions};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
const RATE: u32 = 48_000;
const FRAMES: u64 = 512;
const BENCH_SECONDS: f64 = 1.0;
static ACTIVE_BLOCK: AtomicU64 = AtomicU64::new(u64::MAX);

#[derive(Clone, Copy, Default)]
struct Allocations {
    calls: u64,
    bytes: u64,
    reallocations: u64,
}

thread_local! {
    static ALLOCATIONS: Cell<Option<Allocations>> = const { Cell::new(None) };
}

struct CountingAllocator;
#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            count_allocation(layout.size(), false);
        }
        pointer
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            count_allocation(layout.size(), false);
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe {
            System.dealloc(pointer, layout);
        }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let pointer = unsafe { System.realloc(pointer, layout, size) };
        if !pointer.is_null() {
            count_allocation(size, true);
        }
        pointer
    }
}

fn count_allocation(size: usize, reallocation: bool) {
    let _ = ALLOCATIONS.try_with(|cell| {
        if let Some(mut counts) = cell.get() {
            counts.calls += 1;
            counts.bytes += size as u64;
            counts.reallocations += u64::from(reallocation);
            cell.set(Some(counts));
        }
    });
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn OpenThread(access: u32, inherit: i32, id: u32) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn SuspendThread(handle: *mut c_void) -> u32;
    fn ResumeThread(handle: *mut c_void) -> u32;
    fn GetThreadContext(handle: *mut c_void, context: *mut Context) -> i32;
    fn ReadProcessMemory(
        process: *mut c_void,
        address: *const c_void,
        buffer: *mut c_void,
        size: usize,
        read: *mut usize,
    ) -> i32;
    fn GetThreadTimes(
        handle: *mut c_void,
        creation: *mut u64,
        exit: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
}

#[repr(C, align(16))]
// Windows AMD64 CONTEXT storage; register offsets below follow that native layout.
struct Context([u8; 1232]);

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct Suspended<'a> {
    handle: &'a Handle,
    active: bool,
}

impl Suspended<'_> {
    fn resume(mut self) -> Result<()> {
        if unsafe { ResumeThread(self.handle.0) } == u32::MAX {
            let error = io::Error::last_os_error();
            drop(self);
            return Err(error.into());
        }
        self.active = false;
        Ok(())
    }
}

impl Drop for Suspended<'_> {
    fn drop(&mut self) {
        if self.active && unsafe { ResumeThread(self.handle.0) } == u32::MAX {
            std::process::abort();
        }
    }
}

struct Image {
    base: u64,
    preferred: u64,
    size: u64,
    exe: PathBuf,
}

impl Image {
    fn current() -> Result<Self> {
        let exe = std::env::current_exe()?;
        let bytes = fs::read(&exe)?;
        let pe =
            u32::from_le_bytes(bytes.get(60..64).ok_or("short PE header")?.try_into()?) as usize;
        let optional = pe + 24;
        if bytes.get(pe..pe + 4) != Some(b"PE\0\0")
            || bytes.get(optional..optional + 2) != Some(&[0x0b, 0x02])
        {
            return Err("expected a PE32+ executable".into());
        }
        let preferred = u64::from_le_bytes(bytes[optional + 24..optional + 32].try_into()?);
        let size = u32::from_le_bytes(bytes[optional + 56..optional + 60].try_into()?) as u64;
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as u64;
        if base == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self {
            base,
            preferred,
            size,
            exe,
        })
    }

    fn translate(&self, pc: u64) -> Option<u64> {
        (pc >= self.base && pc - self.base < self.size).then(|| pc - self.base + self.preferred)
    }

    fn symbols(&self, addresses: &HashSet<u64>) -> Result<HashMap<u64, Vec<String>>> {
        let addresses: Vec<_> = addresses.iter().copied().collect();
        let mut symbols = HashMap::new();
        for chunk in addresses.chunks(100) {
            let output = Command::new("addr2line")
                .args(["-a", "-f", "-C", "-i", "-e"])
                .arg(&self.exe)
                .args(chunk.iter().map(|address| format!("0x{address:x}")))
                .output()?;
            if !output.status.success() {
                return Err(format!(
                    "addr2line failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
            let text = String::from_utf8(output.stdout)?;
            let mut lines = text.lines();
            let mut current = None;
            while let Some(line) = lines.next() {
                if let Some(address) = line.strip_prefix("0x") {
                    let address = u64::from_str_radix(address, 16)?;
                    current = Some(address);
                    symbols.entry(address).or_insert_with(Vec::new);
                } else {
                    let location = lines
                        .next()
                        .ok_or("addr2line returned an incomplete pair")?;
                    let address = current.ok_or("addr2line omitted address")?;
                    symbols
                        .get_mut(&address)
                        .ok_or("missing symbol entry")?
                        .push(format!("{line} [{location}]"));
                }
            }
        }
        let output = Command::new("nm")
            .args(["-n", "--defined-only", "-C"])
            .arg(&self.exe)
            .output()?;
        if !output.status.success() {
            return Err(format!("nm failed: {}", String::from_utf8_lossy(&output.stderr)).into());
        }
        let text = String::from_utf8(output.stdout)?;
        let mut functions = Vec::new();
        for line in text.lines() {
            let mut fields = line.splitn(3, ' ');
            let (Some(address), Some(kind), Some(name)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if matches!(kind, "t" | "T") {
                functions.push((u64::from_str_radix(address, 16)?, name.to_owned()));
            }
        }
        functions.sort_by_key(|(address, _)| *address);
        for (&address, names) in &mut symbols {
            for name in names {
                if name.starts_with("?? ") {
                    let index = functions.partition_point(|(start, _)| *start <= address);
                    if index > 0 {
                        *name = format!("{}{}", functions[index - 1].1, &name[2..]);
                    }
                }
            }
        }
        Ok(symbols)
    }
}

fn sample(handle: &Handle, image: &Image) -> Result<(Vec<u64>, u64)> {
    if unsafe { SuspendThread(handle.0) } == u32::MAX {
        return Err(io::Error::last_os_error().into());
    }
    let guard = Suspended {
        handle,
        active: true,
    };
    let mut context = Context([0; 1232]);
    context.0[48..52].copy_from_slice(&0x0010_0003_u32.to_le_bytes());
    if unsafe { GetThreadContext(handle.0, &mut context) } == 0 {
        let error = io::Error::last_os_error();
        drop(guard);
        return Err(error.into());
    }
    let word = |offset| u64::from_le_bytes(context.0[offset..offset + 8].try_into().unwrap());
    // Avoid allocator locks while the worker is suspended; allocate only after resuming it.
    let mut pcs = [0_u64; 48];
    pcs[0] = word(248);
    let stack = word(152);
    let mut frame = word(160);
    let mut count = 1;
    while count < pcs.len() && frame >= stack && frame - stack < 16 * 1024 * 1024 {
        let mut pair = [0_u64; 2];
        let mut read = 0;
        if unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                frame as *const c_void,
                pair.as_mut_ptr().cast(),
                16,
                &mut read,
            )
        } == 0
            || read != 16
        {
            break;
        }
        pcs[count] = pair[1];
        count += 1;
        if pair[0] <= frame {
            break;
        }
        frame = pair[0];
    }
    let block = ACTIVE_BLOCK.load(Ordering::Relaxed);
    guard.resume()?;
    let mut stack = vec![image.translate(pcs[0]).unwrap_or(0)];
    stack.extend(pcs[1..count].iter().filter_map(|&pc| image.translate(pc)));
    Ok((stack, block))
}

fn profile(
    image: &Image,
    label: &str,
    work: impl FnOnce() -> Result<String> + Send + 'static,
    out: &mut String,
) -> Result<()> {
    let done = Arc::new(AtomicBool::new(false));
    let finished = done.clone();
    let (id_tx, id_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        id_tx
            .send(unsafe { GetCurrentThreadId() })
            .map_err(|e| e.to_string())?;
        go_rx.recv().map_err(|e| e.to_string())?;
        ALLOCATIONS.with(|cell| cell.set(Some(Allocations::default())));
        let result = work();
        let allocations = ALLOCATIONS.with(|cell| cell.replace(None).unwrap());
        finished.store(true, Ordering::Release);
        result.map(|result| (result, allocations))
    });
    let id = id_rx.recv()?;
    let handle = Handle(unsafe { OpenThread(0x0002 | 0x0008 | 0x0040, 0, id) });
    if handle.0.is_null() {
        let error = io::Error::last_os_error();
        go_tx.send(())?;
        let _ = worker.join();
        return Err(error.into());
    }
    let started = Instant::now();
    go_tx.send(())?;
    let mut stacks = Vec::new();
    let mut sample_error = None;
    while !done.load(Ordering::Acquire) && !worker.is_finished() {
        thread::sleep(Duration::from_millis(1));
        if done.load(Ordering::Acquire) || worker.is_finished() {
            break;
        }
        match sample(&handle, image) {
            Ok(stack) => stacks.push(stack),
            Err(error) => {
                sample_error = Some(error);
                break;
            }
        }
    }
    let (result, allocations) = worker.join().map_err(|_| "profile worker panicked")??;
    if let Some(error) = sample_error {
        return Err(error);
    }
    let elapsed = started.elapsed();
    let (mut creation, mut exit, mut kernel, mut user) = (0_u64, 0_u64, 0_u64, 0_u64);
    if unsafe { GetThreadTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let unique = stacks
        .iter()
        .flat_map(|(stack, _)| stack)
        .copied()
        .filter(|&pc| pc != 0)
        .collect();
    let symbols = image.symbols(&unique)?;
    let mut inclusive = HashMap::<String, usize>::new();
    let mut leaf = HashMap::<String, usize>::new();
    let mut groups = BTreeMap::<&str, usize>::new();
    let mut table_blocks = BTreeMap::<u64, usize>::new();
    let mut empty = 0;
    for (stack, block) in &stacks {
        if stack.iter().all(|&pc| pc == 0) {
            empty += 1;
        }
        let mut seen = HashSet::new();
        for (index, pc) in stack.iter().enumerate() {
            if index == 0 && *pc == 0 {
                *leaf.entry("native/outside executable".into()).or_default() += 1;
            }
            if let Some(names) = symbols.get(pc) {
                if index == 0 {
                    if let Some(name) = names.first() {
                        *leaf.entry(function_name(name).to_owned()).or_default() += 1;
                    }
                }
                for name in names {
                    let name = function_name(name);
                    if seen.insert(name.to_owned()) {
                        *inclusive.entry(name.to_owned()).or_default() += 1;
                    }
                }
            }
        }
        for (group, fragment) in [
            ("VRC6 hardware", "nes_expansion_vrc6::"),
            ("VRC6 Enhanced DSP", "nes_render_enhanced::chips::vrc6"),
            ("Base APU Enhanced DSP", "nes_render_enhanced::pulse::"),
            ("Mixer", "flutz_mixer::"),
            ("Pulse table preparation", "ensure_wave_table"),
            ("Memory copy", "memcpy"),
            ("Memory move", "memmove"),
        ] {
            if seen.iter().any(|name| name.contains(fragment)) {
                *groups.entry(group).or_default() += 1;
            }
        }
        if *block != u64::MAX && seen.iter().any(|name| name.contains("ensure_wave_table")) {
            *table_blocks.entry(*block).or_default() += 1;
        }
    }
    writeln!(out, "\n## {label}\n\n{result}\n")?;
    writeln!(
        out,
        "Sampled wall: {:.3}s; worker CPU: {:.3}s; samples: {}; no executable frame: {}.",
        elapsed.as_secs_f64(),
        (kernel + user) as f64 / 10_000_000.0,
        stacks.len(),
        empty
    )?;
    writeln!(
        out,
        "Worker allocations: {}; requested bytes: {}; reallocations: {} (includes workload setup).",
        allocations.calls, allocations.bytes, allocations.reallocations
    )?;
    writeln!(out, "\nGrouped inclusive samples (overlapping):")?;
    for (name, count) in groups {
        writeln!(
            out,
            "- {name}: {:.2}% ({count})",
            100.0 * count as f64 / stacks.len().max(1) as f64
        )?;
    }
    if !table_blocks.is_empty() {
        writeln!(out, "\nBlocks sampled inside pulse-table preparation:")?;
        for (block, count) in table_blocks {
            writeln!(
                out,
                "- block {block} @ {:.3}s: {count} samples.",
                block as f64 * FRAMES as f64 / f64::from(RATE)
            )?;
        }
    }
    for (name, counts) in [("Leaf", leaf), ("Inclusive (overlapping)", inclusive)] {
        let mut ranked: Vec<_> = counts.into_iter().collect();
        ranked.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        writeln!(out, "\n### {name}\n")?;
        for (symbol, count) in ranked.into_iter().take(30) {
            writeln!(
                out,
                "- {:.2}% ({count}): `{symbol}`",
                100.0 * count as f64 / stacks.len().max(1) as f64
            )?;
        }
    }
    println!("profiled {label}: {result}");
    Ok(())
}

fn function_name(symbol: &str) -> &str {
    symbol.split(" [").next().unwrap_or(symbol)
}

#[derive(Default)]
struct Sink {
    suppress: bool,
    events: [u64; 5],
    suppressed: u64,
    collect: bool,
    buffer: Vec<TimedAudioEvent>,
}

impl AudioEventSink for Sink {
    fn remaining_capacity(&self) -> usize {
        usize::MAX
    }
    fn wants_vrc6_divider_timers(&self) -> bool {
        !self.suppress
    }
    fn record_suppressed_vrc6_divider_timers(&mut self, count: u64) {
        self.suppressed += count;
    }
    fn push(&mut self, event: TimedAudioEvent) -> std::result::Result<(), AudioSinkError> {
        let kind = match event.payload {
            AudioEventPayload::DacLevel(_) => 0,
            AudioEventPayload::Chip(ChipEvent::Vrc6(
                nes_hardware::vrc6::Vrc6Event::DividerTimer(_),
            )) => 1,
            AudioEventPayload::Chip(ChipEvent::Vrc6(
                nes_hardware::vrc6::Vrc6Event::SequencerStep(_),
            )) => 2,
            AudioEventPayload::Chip(ChipEvent::Vrc6(
                nes_hardware::vrc6::Vrc6Event::SawAccumulator(_),
            )) => 3,
            _ => 4,
        };
        self.events[kind] += 1;
        if self.collect {
            self.buffer.push(event);
        }
        Ok(())
    }
}

fn chip(mask: u8, duty: u8) -> Vrc6Audio {
    let mut chip = Vrc6Audio::default();
    for (index, base) in [0x9000, 0xa000].into_iter().enumerate() {
        assert!(chip.write_register(base, duty << 4 | 15));
        assert!(chip.write_register(base + 1, 0xff));
        assert!(chip.write_register(
            base + 2,
            0x0f | if mask & (1 << index) != 0 { 0x80 } else { 0 }
        ));
    }
    assert!(chip.write_register(0xb000, 42));
    assert!(chip.write_register(0xb001, 16));
    assert!(chip.write_register(0xb002, if mask & 4 != 0 { 0x80 } else { 0 }));
    chip
}

fn hardware(kind: u8) -> Result<String> {
    let clock = ClockProfile::ntsc();
    let mut audio = chip(7, 7);
    let mut pulse = Vrc6Pulse::default();
    pulse.set_registers(PulseRegisters {
        period: 4095,
        volume: 15,
        duty: 7,
        enabled: true,
        ignore_duty: false,
    });
    let mut saw = Vrc6Saw::default();
    saw.set_registers(SawRegisters {
        period: 16,
        accumulator_rate: 42,
        enabled: true,
    });
    let mut sink = Sink {
        suppress: kind != 4,
        ..Sink::default()
    };
    let started = Instant::now();
    let mut cycles = 0_u64;
    let mut sum = 0_u64;
    while started.elapsed().as_secs_f64() < BENCH_SECONDS {
        for _ in 0..100_000 {
            sum = sum.wrapping_add(match kind {
                0 => u64::from(pulse.clock(black_box(0))),
                1 => u64::from(saw.clock(black_box(0))),
                2 => audio.clock_cpu_cycle().into_iter().map(u64::from).sum(),
                _ => {
                    audio.clock_cpu(clock.cpu_cycle_start(cycles), &mut sink)?;
                    u64::from(audio.outputs()[2])
                }
            });
            cycles += 1;
        }
        black_box(sum);
        black_box(&audio);
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "{} calls, {:.3} ns/call; pushed [DAC, timer, step, accumulator, other] {:?}; suppressed timers {}.",
        cycles,
        elapsed.as_secs_f64() * 1e9 / cycles as f64,
        sink.events,
        sink.suppressed
    ))
}

fn renderer(mask: u8) -> Result<String> {
    let clock = ClockProfile::ntsc();
    let mut audio = chip(mask, 7);
    let mut sink = Sink {
        suppress: true,
        collect: true,
        ..Sink::default()
    };
    audio.publish_snapshots(MasterTick::ZERO, &mut sink)?;
    let snapshots = std::mem::take(&mut sink.buffer);
    let mut blocks = Vec::new();
    let mut cycle = 0_u64;
    for index in 1..=100 {
        let end = frame_tick(clock, index * FRAMES);
        while clock.cpu_cycle_start(cycle) < end {
            audio.clock_cpu(clock.cpu_cycle_start(cycle), &mut sink)?;
            cycle += 1;
        }
        blocks.push((end, std::mem::take(&mut sink.buffer)));
    }
    let started = Instant::now();
    let mut frames = 0;
    while started.elapsed().as_secs_f64() < BENCH_SECONDS {
        let mut render = EnhancedRenderer::new(clock, RATE)?;
        render.resync(MasterTick::ZERO, &snapshots, SequencerPositions::default())?;
        for (end, events) in &blocks {
            black_box(render.render_window_all(events, *end)?);
            frames += FRAMES;
        }
    }
    let elapsed = started.elapsed();
    Ok(format!("{} frames; {:.3} ns/frame; {:.2}x audio; {} replayed events per pass. APU silent; eight stems allocated.",
        frames, elapsed.as_secs_f64() * 1e9 / frames as f64,
        frames as f64 / f64::from(RATE) / elapsed.as_secs_f64(),
        blocks.iter().map(|(_, events)| events.len()).sum::<usize>()))
}

fn frame_tick(clock: ClockProfile, frame: u64) -> MasterTick {
    MasterTick(
        (u128::from(frame) * u128::from(clock.master_hz.num())
            / (u128::from(clock.master_hz.den()) * u128::from(RATE))) as u64,
    )
}

fn integrated(bytes: Vec<u8>, seconds: f64, vrc6: bool, mode: RenderMode) -> Result<String> {
    let mut bytes = bytes;
    if bytes.get(..5) != Some(b"NESM\x1a") {
        return Err("control requires an NSF file".into());
    }
    if !vrc6 {
        bytes[0x7b] &= !1;
    }
    let mut options = EngineOptions::new(RATE);
    options.mode = mode;
    let mut engine = ChiptuneEngine::open(bytes, options)?;
    engine.play();
    let blocks = (seconds * f64::from(RATE) / FRAMES as f64).ceil() as u64;
    let mut output = vec![0.0; FRAMES as usize * 2];
    let mut calls = Vec::with_capacity(blocks as usize);
    let started = Instant::now();
    for block in 0..blocks {
        ACTIVE_BLOCK.store(block, Ordering::Relaxed);
        let call = Instant::now();
        black_box(engine.render_interleaved(&mut output)?);
        calls.push((block, call.elapsed().as_secs_f64()));
        ACTIVE_BLOCK.store(u64::MAX, Ordering::Relaxed);
    }
    let elapsed = started.elapsed();
    calls.sort_by(|a, b| a.1.total_cmp(&b.1));
    let slowest = calls
        .iter()
        .rev()
        .take(5)
        .map(|(block, seconds)| {
            format!(
                "block {block} @ {:.3}s = {:.3}ms",
                *block as f64 * FRAMES as f64 / f64::from(RATE),
                seconds * 1000.0
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Ok(format!("{:.2}x; p50 {:.3} ms; p99 {:.3} ms; max {:.3} ms; {} blocks. Sampling affects these times; not a gate run.",
        blocks as f64 * FRAMES as f64 / f64::from(RATE) / elapsed.as_secs_f64(),
        calls[calls.len()/2].1*1000.0, calls[calls.len()*99/100].1*1000.0,
        calls[calls.len()-1].1*1000.0, blocks) + &format!("\n\nSlowest calls: {slowest}."))
}

fn cold_tables(out: &mut String) -> Result<()> {
    writeln!(out, "\n## Cold versus warmed pulse table preparation\n")?;
    for duty in 0..8 {
        let audio = chip(3, duty);
        let mut sink = Sink {
            collect: true,
            ..Sink::default()
        };
        audio.publish_snapshots(MasterTick::ZERO, &mut sink)?;
        let mut render = EnhancedRenderer::new(ClockProfile::ntsc(), RATE)?;
        let start = Instant::now();
        render.resync(
            MasterTick::ZERO,
            &sink.buffer,
            SequencerPositions::default(),
        )?;
        let cold = start.elapsed();
        let start = Instant::now();
        render.resync(
            MasterTick::ZERO,
            &sink.buffer,
            SequencerPositions::default(),
        )?;
        writeln!(
            out,
            "- duty {duty}, 128 harmonics: first {:.3} ms; warm {:.3} ms.",
            cold.as_secs_f64() * 1000.0,
            start.elapsed().as_secs_f64() * 1000.0
        )?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--cold-tables") {
        if args.len() != 2 {
            return Err("--cold-tables needs an output file".into());
        }
        let mut report = String::new();
        cold_tables(&mut report)?;
        fs::write(&args[1], report)?;
        return Ok(());
    }
    if args.first().is_some_and(|arg| arg == "--integrated") {
        if !(5..=6).contains(&args.len()) {
            return Err(
                "--integrated needs fixture, output, seconds, on/off and optional enhanced/authentic"
                    .into(),
            );
        }
        let bytes = fs::read(&args[1])?;
        let seconds: f64 = args[3].to_string_lossy().parse()?;
        if !seconds.is_finite() || !(1.0..=60.0).contains(&seconds) {
            return Err("audio-seconds must be finite and between 1 and 60".into());
        }
        let enabled = match args[4].to_str() {
            Some("on") => true,
            Some("off") => false,
            _ => return Err("integrated mode must be on or off".into()),
        };
        let mode = match args.get(5).and_then(|arg| arg.to_str()) {
            None | Some("enhanced") => RenderMode::Enhanced,
            Some("authentic") => RenderMode::Authentic,
            _ => return Err("render mode must be enhanced or authentic".into()),
        };
        let mut report = String::new();
        profile(
            &Image::current()?,
            &format!(
                "{} VRC6={enabled} mode={mode:?} (fresh process)",
                args[1].to_string_lossy()
            ),
            move || integrated(bytes, seconds, enabled, mode),
            &mut report,
        )?;
        fs::write(&args[2], report)?;
        return Ok(());
    }
    if !(2..=3).contains(&args.len()) {
        return Err("usage: vrc6_profile_probe <fixture-dir> <output-dir> [audio-seconds]".into());
    }
    let seconds = args
        .get(2)
        .map(|s| s.to_string_lossy().parse::<f64>())
        .transpose()?
        .unwrap_or(10.0);
    if !seconds.is_finite() || !(1.0..=60.0).contains(&seconds) {
        return Err("audio-seconds must be finite and between 1 and 60".into());
    }
    let fixtures = Path::new(&args[0]);
    let output = Path::new(&args[1]);
    fs::create_dir_all(output)?;
    let image = Image::current()?;
    let mut report = String::from("# VRC6 process-local function profiling\n\n1 ms requested stack sampling; release with frame pointers and debug symbols. Percentages are sample counts, not instrumented function durations. Functions are aggregated across source lines. Inclusive entries overlap. Outside-executable frames are omitted except for the current leaf marker; partial stacks and inline/tail-call information limit attribution. Public-API batch timings include loop/black-box costs. Sampling includes workload setup. No production code changed.\n");
    let cold = output.join("cold-tables.md");
    let result = Command::new(&image.exe)
        .arg("--cold-tables")
        .arg(&cold)
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "cold-table subprocess failed: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    report.push_str(&fs::read_to_string(cold)?);
    for (file, name) in [("Madara.nsf", "Madara"), ("v6-stress.nsf", "stress")] {
        for enabled in [false, true] {
            let path = output.join(format!("{name}-{enabled}.md"));
            let result = Command::new(&image.exe)
                .arg("--integrated")
                .arg(fixtures.join(file))
                .arg(&path)
                .arg(seconds.to_string())
                .arg(if enabled { "on" } else { "off" })
                .output()?;
            if !result.status.success() {
                return Err(format!(
                    "integrated subprocess failed: {}",
                    String::from_utf8_lossy(&result.stderr)
                )
                .into());
            }
            print!("{}", String::from_utf8_lossy(&result.stdout));
            report.push_str(&fs::read_to_string(path)?);
            fs::write(output.join("function-profile.md"), &report)?;
        }
    }
    for (kind, name) in [
        (0, "Vrc6Pulse::clock"),
        (1, "Vrc6Saw::clock"),
        (2, "Vrc6Audio::clock_cpu_cycle"),
        (3, "ExpansionChip::clock_cpu timers suppressed"),
        (4, "ExpansionChip::clock_cpu full events"),
    ] {
        profile(&image, name, move || hardware(kind), &mut report)?;
        fs::write(output.join("function-profile.md"), &report)?;
    }
    for (mask, name) in [
        (0, "renderer silent"),
        (1, "renderer pulse 1"),
        (2, "renderer pulse 2"),
        (4, "renderer saw"),
        (7, "renderer all VRC6"),
    ] {
        profile(&image, name, move || renderer(mask), &mut report)?;
        fs::write(output.join("function-profile.md"), &report)?;
    }
    println!("wrote {}", output.join("function-profile.md").display());
    Ok(())
}
