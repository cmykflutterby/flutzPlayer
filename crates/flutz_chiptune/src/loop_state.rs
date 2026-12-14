//! Saved loop analyses: the engine-defined payload of FNS `ANLS` records.
//!
//! A payload holds one subsong's [`LoopAnalysis`] and, when the loop has a start, the machine
//! state there so a reopened file can loop without analysing again. The state is the machine
//! snapshot at the first CPU instruction boundary at or after the loop-start play tick,
//! serialized in a fixed field order, XORed against the same snapshot taken right after track
//! start, then zero-run-length encoded. Fresh analyses use that same aligned state, so playback
//! is identical whether the loop start came from analysis or from a saved file.
//!
//! A payload whose state cannot be restored falls back to fast-forwarding to the loop start;
//! the state carries its length and hash, so a state from a different snapshot layout is
//! rejected rather than misread. Payloads carry no version; ones that do not start with
//! [`PAYLOAD_MAGIC`] or do not parse are ignored and the subsong is analysed again.

use std::sync::atomic::AtomicBool;

use nes_hardware::{ClockProfile, DeadlineSchedule, MasterTick, NullEventSink, Region};
use nsf_system::{
    nsf_format,
    snapshot::{
        ApuSnapshot, CpuSnapshot, DmaUnitSnapshot, DmcDmaPhase, DmcFetchRequest, DmcSnapshot,
        EnvelopeSnapshot, FrameSnapshot, LengthSnapshot, NoiseSnapshot, NsfMapperSnapshot,
        PublishedSnapshot, PulseSnapshot, SweepSnapshot, TriangleSnapshot,
    },
    Nsf2InitStage, NsfMachine, NsfMachineCheckpoint, NsfMachineSnapshot, NsfMemorySnapshot,
    PlayerRoutine,
};

use crate::{
    analysis::AnalysisResult, seek::seek_checkpoint_cancellable, EngineError, LoopAnalysis,
    LoopAnalysisSource,
};

/// Marks this engine's payload layout. Earlier `FZLA` payloads are not read.
const PAYLOAD_MAGIC: [u8; 4] = *b"FZAN";
/// CPU cycles stepped looking for an instruction boundary: far above the longest instruction
/// plus DMC DMA stalls, below one OAM DMA.
const MAX_ALIGN_CYCLES: u32 = 64;
/// Upper bound on a decoded state, well above any NSF machine's RAM.
const MAX_STATE_BYTES: usize = 1 << 20;

/// A decoded `ANLS` payload for one subsong.
#[derive(Clone, Debug)]
pub(crate) struct StoredAnalysis {
    pub region: Region,
    pub stop_on_silence: bool,
    pub analysis: LoopAnalysis,
    pub loop_state: Option<Vec<u8>>,
    /// See [`AnalysisResult::authoritative`].
    pub authoritative: bool,
    /// Play tick where the live silence timeout ended the subsong early; it caps the length.
    pub silence_cut: Option<u64>,
}

/// Saved fields beyond the analysis itself.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PayloadExtras {
    pub authoritative: bool,
    pub silence_cut: Option<u64>,
}

pub(crate) fn encode_payload(
    region: Region,
    stop_on_silence: bool,
    analysis: &LoopAnalysis,
    loop_state: Option<&[u8]>,
    extras: PayloadExtras,
) -> Vec<u8> {
    let mut out = Writer::default();
    out.bytes(&PAYLOAD_MAGIC);
    out.u8(region_id(region));
    out.bool(stop_on_silence);
    out.opt_u64(analysis.loop_start);
    out.opt_u64(analysis.loop_end);
    out.u8(match analysis.source {
        LoopAnalysisSource::StateHash => 0,
        LoopAnalysisSource::RegisterWrites => 1,
        LoopAnalysisSource::Default => 2,
    });
    out.bool(analysis.proven_silence_end);
    out.opt_u64(analysis.proven_silence_start);
    out.opt_u64(analysis.unresolved_silence_start);
    out.opt_u64(analysis.unresolved_silence_end);
    out.bool(extras.authoritative);
    out.opt_u64(extras.silence_cut);
    let state = loop_state
        .filter(|state| state.len() <= MAX_STATE_BYTES)
        .unwrap_or_default();
    out.u32(state.len() as u32);
    out.bytes(state);
    out.0
}

/// `None` for payloads of another layout or that do not parse.
pub(crate) fn decode_payload(payload: &[u8]) -> Option<StoredAnalysis> {
    let mut input = Reader::new(payload);
    if input.take(4)? != PAYLOAD_MAGIC {
        return None;
    }
    let region = region_from_id(input.u8()?)?;
    let stop_on_silence = input.bool()?;
    let analysis = LoopAnalysis {
        loop_start: input.opt_u64()?,
        loop_end: input.opt_u64()?,
        source: match input.u8()? {
            0 => LoopAnalysisSource::StateHash,
            1 => LoopAnalysisSource::RegisterWrites,
            2 => LoopAnalysisSource::Default,
            _ => return None,
        },
        proven_silence_end: input.bool()?,
        proven_silence_start: input.opt_u64()?,
        unresolved_silence_start: input.opt_u64()?,
        unresolved_silence_end: input.opt_u64()?,
    };
    let authoritative = input.bool()?;
    let silence_cut = input.opt_u64()?;
    let state_len = usize::try_from(input.u32()?).ok()?;
    let state = input.take(state_len)?;
    input.finish()?;
    Some(StoredAnalysis {
        region,
        stop_on_silence,
        analysis,
        loop_state: (!state.is_empty()).then(|| state.to_vec()),
        authoritative,
        silence_cut,
    })
}

/// Moves a fresh analysis's loop-start checkpoint to its saved form: the next instruction
/// boundary, normalized by a round trip through the encoded state.
pub(crate) fn align_result(
    bytes: &[u8],
    region: Region,
    song: u8,
    mut result: AnalysisResult,
) -> Result<AnalysisResult, EngineError> {
    if let Some(checkpoint) = result.loop_start_checkpoint.take() {
        let (checkpoint, state) = align_loop_start(bytes, region, song, checkpoint)?;
        result.loop_start_checkpoint = Some(checkpoint);
        result.loop_state = state;
    }
    Ok(result)
}

/// The analysis result of a saved payload when it needs no emulation beyond track start: no
/// loop start, or a loop-start state that restores. `None` means fall back to
/// [`restore_result`] on a worker.
pub(crate) fn try_restore_saved(
    bytes: &[u8],
    song: u8,
    stored: &StoredAnalysis,
) -> Result<Option<AnalysisResult>, EngineError> {
    let mut result = AnalysisResult {
        analysis: stored.analysis.clone(),
        loop_start_checkpoint: None,
        loop_end_checkpoint: None,
        loop_state: None,
        authoritative: stored.authoritative,
    };
    if stored.analysis.loop_start.is_none() {
        return Ok(Some(result));
    }
    let Some(state) = &stored.loop_state else {
        return Ok(None);
    };
    let Some(checkpoint) = restore_state(bytes, stored.region, song, state)? else {
        return Ok(None);
    };
    result.loop_start_checkpoint = Some(checkpoint);
    result.loop_state = Some(state.clone());
    Ok(Some(result))
}

/// Rebuilds the analysis result of a saved payload: decodes the loop-start state, or
/// fast-forwards to the loop start when the state is missing or does not restore.
pub(crate) fn restore_result(
    bytes: &[u8],
    song: u8,
    stored: &StoredAnalysis,
    cancelled: &AtomicBool,
) -> Result<AnalysisResult, EngineError> {
    if let Some(result) = try_restore_saved(bytes, song, stored)? {
        return Ok(result);
    }
    let mut result = AnalysisResult {
        analysis: stored.analysis.clone(),
        loop_start_checkpoint: None,
        loop_end_checkpoint: None,
        loop_state: None,
        authoritative: stored.authoritative,
    };
    let Some(start) = stored.analysis.loop_start else {
        return Ok(result);
    };
    let checkpoint =
        seek_checkpoint_cancellable(bytes, stored.region, song, start, None, Some(cancelled))
            .map_err(|error| match error {
                EngineError::SeekCancelled => EngineError::AnalysisCancelled,
                other => other,
            })?
            .checkpoint;
    let (checkpoint, state) = align_loop_start(bytes, stored.region, song, checkpoint)?;
    result.loop_start_checkpoint = Some(checkpoint);
    result.loop_state = state;
    Ok(result)
}

/// Steps `checkpoint` to the next instruction boundary within its play tick and encodes it.
/// Returns the checkpoint unchanged with no state when no boundary is reached.
fn align_loop_start(
    bytes: &[u8],
    region: Region,
    song: u8,
    checkpoint: NsfMachineCheckpoint,
) -> Result<(NsfMachineCheckpoint, Option<Vec<u8>>), EngineError> {
    let file = nsf_format::parse(bytes).map_err(EngineError::Parse)?;
    let mut machine = NsfMachine::new(&file, region).map_err(EngineError::Machine)?;
    machine
        .restore(&checkpoint, &mut NullEventSink)
        .map_err(EngineError::Checkpoint)?;
    let Some(snapshot) = step_to_boundary(&mut machine) else {
        return Ok((checkpoint, None));
    };
    let Some(baseline) = track_start_snapshot(&file, region, song)?.map(|(_, base)| base) else {
        return Ok((checkpoint, None));
    };
    let state = encode_state(&baseline, &snapshot);
    match restore_state(bytes, region, song, &state)? {
        Some(normalized) => Ok((normalized, Some(state))),
        None => Ok((checkpoint, None)),
    }
}

/// The machine checkpoint encoded in `state`, or `None` when it does not decode or restore.
fn restore_state(
    bytes: &[u8],
    region: Region,
    song: u8,
    state: &[u8],
) -> Result<Option<NsfMachineCheckpoint>, EngineError> {
    let file = nsf_format::parse(bytes).map_err(EngineError::Parse)?;
    let Some((mut machine, baseline)) = track_start_snapshot(&file, region, song)? else {
        return Ok(None);
    };
    let Some(snapshot) = decode_state(&baseline, state) else {
        return Ok(None);
    };
    if machine
        .restore_snapshot(&snapshot, &mut NullEventSink)
        .is_err()
    {
        return Ok(None);
    }
    Ok(Some(machine.checkpoint()))
}

/// A machine right after track start and its snapshot at the first instruction boundary.
fn track_start_snapshot(
    file: &nsf_format::NsfFile,
    region: Region,
    song: u8,
) -> Result<Option<(NsfMachine, NsfMachineSnapshot)>, EngineError> {
    let mut machine = NsfMachine::new(file, region).map_err(EngineError::Machine)?;
    machine
        .start_track(file, song, &mut NullEventSink)
        .map_err(EngineError::Machine)?;
    Ok(step_to_boundary(&mut machine).map(|snapshot| (machine, snapshot)))
}

/// Clocks the machine until a snapshot can be taken, without starting another play tick.
fn step_to_boundary(machine: &mut NsfMachine) -> Option<NsfMachineSnapshot> {
    let tick = machine.play_ticks_started();
    for _ in 0..=MAX_ALIGN_CYCLES {
        if let Some(snapshot) = machine.snapshot() {
            return Some(snapshot);
        }
        machine.clock_cpu_cycle(&mut NullEventSink).ok()?;
        if machine.play_ticks_started() != tick {
            return None;
        }
    }
    None
}

fn encode_state(baseline: &NsfMachineSnapshot, snapshot: &NsfMachineSnapshot) -> Vec<u8> {
    let base = serialize(baseline);
    let raw = serialize(snapshot);
    let mut out = Writer::default();
    out.u32(u32::try_from(raw.len()).unwrap_or(u32::MAX));
    out.u64(fnv1a(&raw));
    let delta: Vec<u8> = raw
        .iter()
        .enumerate()
        .map(|(index, byte)| byte ^ base.get(index).copied().unwrap_or(0))
        .collect();
    zero_rle_encode(&delta, &mut out.0);
    out.0
}

fn decode_state(baseline: &NsfMachineSnapshot, state: &[u8]) -> Option<NsfMachineSnapshot> {
    let mut input = Reader::new(state);
    let raw_len = usize::try_from(input.u32()?).ok()?;
    let hash = input.u64()?;
    if raw_len > MAX_STATE_BYTES {
        return None;
    }
    let base = serialize(baseline);
    let mut raw = zero_rle_decode(input.rest(), raw_len)?;
    for (index, byte) in raw.iter_mut().enumerate() {
        *byte ^= base.get(index).copied().unwrap_or(0);
    }
    if fnv1a(&raw) != hash {
        return None;
    }
    let mut reader = Reader::new(&raw);
    let snapshot = read_machine(&mut reader)?;
    reader.finish()?;
    Some(snapshot)
}

/// Runs of zero bytes become `(zero_count, literal_count, literals)` varint-prefixed tokens.
fn zero_rle_encode(data: &[u8], out: &mut Vec<u8>) {
    let mut index = 0;
    while index < data.len() {
        let zeros_start = index;
        while index < data.len() && data[index] == 0 {
            index += 1;
        }
        let zeros = index - zeros_start;
        let literals_start = index;
        while index < data.len()
            && !(data[index] == 0 && data.get(index + 1).is_none_or(|&b| b == 0))
        {
            index += 1;
        }
        write_varint(out, zeros as u64);
        write_varint(out, (index - literals_start) as u64);
        out.extend_from_slice(&data[literals_start..index]);
    }
}

fn zero_rle_decode(mut input: &[u8], len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    while !input.is_empty() {
        let zeros = usize::try_from(read_varint(&mut input)?).ok()?;
        let literals = usize::try_from(read_varint(&mut input)?).ok()?;
        if zeros > len - out.len() || literals > input.len() {
            return None;
        }
        out.resize(out.len() + zeros, 0);
        if literals > len - out.len() {
            return None;
        }
        out.extend_from_slice(&input[..literals]);
        input = &input[literals..];
    }
    (out.len() == len).then_some(out)
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn read_varint(input: &mut &[u8]) -> Option<u64> {
    let mut value = 0_u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = input.split_first()?;
        *input = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn region_id(region: Region) -> u8 {
    match region {
        Region::Ntsc => 0,
        Region::Pal => 1,
    }
}

fn region_from_id(id: u8) -> Option<Region> {
    match id {
        0 => Some(Region::Ntsc),
        1 => Some(Region::Pal),
        _ => None,
    }
}

fn routine_id(routine: Option<PlayerRoutine>) -> u8 {
    match routine {
        None => 0,
        Some(PlayerRoutine::Init) => 1,
        Some(PlayerRoutine::Play) => 2,
    }
}

fn routine_from_id(id: u8) -> Option<Option<PlayerRoutine>> {
    match id {
        0 => Some(None),
        1 => Some(Some(PlayerRoutine::Init)),
        2 => Some(Some(PlayerRoutine::Play)),
        _ => None,
    }
}

fn serialize(snapshot: &NsfMachineSnapshot) -> Vec<u8> {
    let mut out = Writer::default();
    write_machine(&mut out, snapshot);
    out.0
}

fn write_machine(out: &mut Writer, s: &NsfMachineSnapshot) {
    write_cpu(out, &s.cpu);
    write_apu(out, &s.apu);
    write_dma(out, &s.dma);
    write_memory(out, &s.memory);
    out.u64(s.cpu_cycles);
    out.u64(s.apu_cycles);
    out.u8(s.open_bus);
    out.u8(routine_id(s.active_call));
    out.bool(s.player_vectors.is_some());
    for vector in s.player_vectors.unwrap_or_default() {
        out.u16(vector);
    }
    out.bool(s.vector_overlay);
    out.u16(s.irq_vector);
    out.bool(s.nsf2_non_returning_init);
    out.u8(match s.nsf2_init_stage {
        None => 0,
        Some(Nsf2InitStage::First) => 1,
        Some(Nsf2InitStage::Second) => 2,
    });
    out.u16(s.nsf2_init_address);
    out.u8(s.nsf2_entry_a);
    out.u8(s.nsf2_entry_x);
    out.bool(s.nsf2_play_suppressed);
    out.bool(s.nmi_enabled);
    out.bool(s.nsf2_play_active);
    out.u8(routine_id(s.nsf2_interrupted_call));
    out.u16(s.play_address);
    out.u16(s.play_rate_us);
    out.bool(s.play_schedule.is_some());
    if let Some(schedule) = &s.play_schedule {
        out.u64(schedule.origin.0);
        out.u32(schedule.period_micros);
        out.u8(region_id(schedule.profile.region));
    }
    out.u64(s.next_play_deadline);
    out.bool(s.pending_play);
    out.u64(s.play_ticks_started);
    out.u64(s.dropped_play_deadlines);
    out.u64(s.scheduled_play_calls);
}

fn read_machine(input: &mut Reader<'_>) -> Option<NsfMachineSnapshot> {
    Some(NsfMachineSnapshot {
        cpu: read_cpu(input)?,
        apu: read_apu(input)?,
        dma: read_dma(input)?,
        memory: read_memory(input)?,
        cpu_cycles: input.u64()?,
        apu_cycles: input.u64()?,
        open_bus: input.u8()?,
        active_call: routine_from_id(input.u8()?)?,
        player_vectors: {
            let present = input.bool()?;
            let vectors = [input.u16()?, input.u16()?, input.u16()?];
            present.then_some(vectors)
        },
        vector_overlay: input.bool()?,
        irq_vector: input.u16()?,
        nsf2_non_returning_init: input.bool()?,
        nsf2_init_stage: match input.u8()? {
            0 => None,
            1 => Some(Nsf2InitStage::First),
            2 => Some(Nsf2InitStage::Second),
            _ => return None,
        },
        nsf2_init_address: input.u16()?,
        nsf2_entry_a: input.u8()?,
        nsf2_entry_x: input.u8()?,
        nsf2_play_suppressed: input.bool()?,
        nmi_enabled: input.bool()?,
        nsf2_play_active: input.bool()?,
        nsf2_interrupted_call: routine_from_id(input.u8()?)?,
        play_address: input.u16()?,
        play_rate_us: input.u16()?,
        play_schedule: if input.bool()? {
            let origin = MasterTick(input.u64()?);
            let period_micros = input.u32()?;
            let profile = ClockProfile::for_region(region_from_id(input.u8()?)?);
            Some(DeadlineSchedule::new(origin, period_micros, profile))
        } else {
            None
        },
        next_play_deadline: input.u64()?,
        pending_play: input.bool()?,
        play_ticks_started: input.u64()?,
        dropped_play_deadlines: input.u64()?,
        scheduled_play_calls: input.u64()?,
    })
}

fn write_cpu(out: &mut Writer, s: &CpuSnapshot) {
    let r = &s.registers;
    out.u16(r.pc);
    out.bytes(&[r.a, r.x, r.y, r.sp, r.p]);
    out.u8(s.low);
    out.u16(s.address);
    out.u16(s.provisional);
    out.u8(s.value);
    out.bool(s.pins.nmi);
    out.bool(s.pins.irq);
    out.bool(s.pins.reset);
    out.bool(s.pins.rdy);
    out.bool(s.pending_nmi);
    out.bool(s.nmi_poll);
    out.bool(s.irq_poll);
    out.bool(s.branch_interrupt);
    out.bool(s.indexed_stalled);
    out.bool(s.interrupt_brk);
    out.u16(s.vector);
}

fn read_cpu(input: &mut Reader<'_>) -> Option<CpuSnapshot> {
    Some(CpuSnapshot {
        registers: nsf_system::snapshot::Registers {
            pc: input.u16()?,
            a: input.u8()?,
            x: input.u8()?,
            y: input.u8()?,
            sp: input.u8()?,
            p: input.u8()?,
        },
        low: input.u8()?,
        address: input.u16()?,
        provisional: input.u16()?,
        value: input.u8()?,
        pins: nsf_system::snapshot::CpuPins {
            nmi: input.bool()?,
            irq: input.bool()?,
            reset: input.bool()?,
            rdy: input.bool()?,
        },
        pending_nmi: input.bool()?,
        nmi_poll: input.bool()?,
        irq_poll: input.bool()?,
        branch_interrupt: input.bool()?,
        indexed_stalled: input.bool()?,
        interrupt_brk: input.bool()?,
        vector: input.u16()?,
    })
}

fn write_envelope(out: &mut Writer, s: &EnvelopeSnapshot) {
    out.bool(s.start);
    out.bool(s.constant_volume);
    out.bytes(&[s.divider, s.decay_level, s.volume]);
}

fn read_envelope(input: &mut Reader<'_>) -> Option<EnvelopeSnapshot> {
    Some(EnvelopeSnapshot {
        start: input.bool()?,
        constant_volume: input.bool()?,
        divider: input.u8()?,
        decay_level: input.u8()?,
        volume: input.u8()?,
    })
}

fn write_length(out: &mut Writer, s: &LengthSnapshot) {
    out.bool(s.enabled);
    out.bool(s.halt);
    out.bool(s.pending_halt);
    out.bytes(&[s.counter, s.pending_reload, s.counter_at_load]);
}

fn read_length(input: &mut Reader<'_>) -> Option<LengthSnapshot> {
    Some(LengthSnapshot {
        enabled: input.bool()?,
        halt: input.bool()?,
        pending_halt: input.bool()?,
        counter: input.u8()?,
        pending_reload: input.u8()?,
        counter_at_load: input.u8()?,
    })
}

fn write_published(out: &mut Writer, s: &PublishedSnapshot) {
    out.u8(s.duty);
    out.u16(s.period);
    out.u8(s.volume);
    out.bool(s.gate);
    out.bool(s.short_mode);
    out.u8(s.level);
    out.bool(s.phase_reset);
}

fn read_published(input: &mut Reader<'_>) -> Option<PublishedSnapshot> {
    Some(PublishedSnapshot {
        duty: input.u8()?,
        period: input.u16()?,
        volume: input.u8()?,
        gate: input.bool()?,
        short_mode: input.bool()?,
        level: input.u8()?,
        phase_reset: input.bool()?,
    })
}

fn write_pulse(out: &mut Writer, s: &PulseSnapshot) {
    out.bytes(&[s.duty, s.sequence_position]);
    out.u16(s.period);
    out.u16(s.timer_reload);
    out.u16(s.timer);
    write_envelope(out, &s.envelope);
    write_length(out, &s.length);
    let sweep = &s.sweep;
    out.bool(sweep.enabled);
    out.bool(sweep.negate);
    out.bytes(&[sweep.divider_period, sweep.shift]);
    out.bool(sweep.reload);
    out.u8(sweep.divider);
    out.u16(sweep.target);
    write_published(out, &s.published);
}

fn read_pulse(input: &mut Reader<'_>) -> Option<PulseSnapshot> {
    Some(PulseSnapshot {
        duty: input.u8()?,
        sequence_position: input.u8()?,
        period: input.u16()?,
        timer_reload: input.u16()?,
        timer: input.u16()?,
        envelope: read_envelope(input)?,
        length: read_length(input)?,
        sweep: SweepSnapshot {
            enabled: input.bool()?,
            negate: input.bool()?,
            divider_period: input.u8()?,
            shift: input.u8()?,
            reload: input.bool()?,
            divider: input.u8()?,
            target: input.u16()?,
        },
        published: read_published(input)?,
    })
}

fn write_apu(out: &mut Writer, s: &ApuSnapshot) {
    out.u8(s.last_frame_register);
    out.bool(s.between_apu_cycles);
    for pulse in &s.pulses {
        write_pulse(out, pulse);
    }
    let t = &s.triangle;
    out.u16(t.period);
    out.u16(t.timer);
    out.bytes(&[
        t.sequence_position,
        t.linear_counter,
        t.linear_counter_reload,
    ]);
    out.bool(t.linear_reload_flag);
    out.bool(t.linear_control);
    write_length(out, &t.length);
    write_published(out, &t.published);
    let n = &s.noise;
    out.u16(n.period);
    out.u16(n.timer);
    out.u16(n.shift_register);
    out.bool(n.short_mode);
    write_envelope(out, &n.envelope);
    write_length(out, &n.length);
    write_published(out, &n.published);
    let d = &s.dmc;
    for value in [
        d.period,
        d.timer,
        d.sample_address,
        d.sample_length,
        d.next_sample_address,
        d.bytes_remaining,
    ] {
        out.u16(value);
    }
    out.u8(d.output);
    out.bool(d.irq_enabled);
    out.bool(d.irq_flag);
    out.bool(d.looping);
    out.bool(d.sample_buffer.is_some());
    out.u8(d.sample_buffer.unwrap_or(0));
    out.bytes(&[d.shift_register, d.bits_remaining]);
    out.bool(d.silence);
    out.bytes(&[d.transfer_start_delay, d.disable_delay, d.fetch_delay]);
    out.bool(d.fetch_pending.is_some());
    out.u16(d.fetch_pending.unwrap_or(0));
    write_published(out, &d.published);
    let f = &s.frame;
    out.bool(f.five_step);
    out.u8(f.step);
    out.u32(f.cycle);
    out.bool(f.pending.is_some());
    out.u8(f.pending.unwrap_or(0));
    out.u8(f.delay);
    out.bool(f.irq_inhibit);
    out.u8(f.blocked);
    out.bool(f.irq_flag);
    out.bool(f.irq_line);
    out.bool(f.irq_line_follow);
    out.u8(f.clear_delay);
}

fn read_apu(input: &mut Reader<'_>) -> Option<ApuSnapshot> {
    Some(ApuSnapshot {
        last_frame_register: input.u8()?,
        between_apu_cycles: input.bool()?,
        pulses: [read_pulse(input)?, read_pulse(input)?],
        triangle: TriangleSnapshot {
            period: input.u16()?,
            timer: input.u16()?,
            sequence_position: input.u8()?,
            linear_counter: input.u8()?,
            linear_counter_reload: input.u8()?,
            linear_reload_flag: input.bool()?,
            linear_control: input.bool()?,
            length: read_length(input)?,
            published: read_published(input)?,
        },
        noise: NoiseSnapshot {
            period: input.u16()?,
            timer: input.u16()?,
            shift_register: input.u16()?,
            short_mode: input.bool()?,
            envelope: read_envelope(input)?,
            length: read_length(input)?,
            published: read_published(input)?,
        },
        dmc: DmcSnapshot {
            period: input.u16()?,
            timer: input.u16()?,
            sample_address: input.u16()?,
            sample_length: input.u16()?,
            next_sample_address: input.u16()?,
            bytes_remaining: input.u16()?,
            output: input.u8()?,
            irq_enabled: input.bool()?,
            irq_flag: input.bool()?,
            looping: input.bool()?,
            sample_buffer: input.opt_u8()?,
            shift_register: input.u8()?,
            bits_remaining: input.u8()?,
            silence: input.bool()?,
            transfer_start_delay: input.u8()?,
            disable_delay: input.u8()?,
            fetch_delay: input.u8()?,
            fetch_pending: input.opt_u16()?,
            published: read_published(input)?,
        },
        frame: FrameSnapshot {
            five_step: input.bool()?,
            step: input.u8()?,
            cycle: input.u32()?,
            pending: input.opt_u8()?,
            delay: input.u8()?,
            irq_inhibit: input.bool()?,
            blocked: input.u8()?,
            irq_flag: input.bool()?,
            irq_line: input.bool()?,
            irq_line_follow: input.bool()?,
            clear_delay: input.u8()?,
        },
    })
}

fn dma_phase_id(phase: DmcDmaPhase) -> u8 {
    match phase {
        DmcDmaPhase::Halt => 0,
        DmcDmaPhase::Dummy => 1,
        DmcDmaPhase::Align => 2,
        DmcDmaPhase::Get => 3,
    }
}

fn write_dma(out: &mut Writer, s: &DmaUnitSnapshot) {
    out.bool(s.get_cycle);
    out.bool(s.dmc_halt_on_opcode);
    out.bool(s.dmc.is_some());
    let (request, phase) = s
        .dmc
        .unwrap_or((DmcFetchRequest { address: 0 }, DmcDmaPhase::Halt));
    out.u16(request.address);
    out.u8(dma_phase_id(phase));
    out.bool(s.dmc_abort_pending);
    out.bool(s.oam_read_pending);
    out.bool(s.halted_cpu_address.is_some());
    out.u16(s.halted_cpu_address.unwrap_or(0));
}

fn read_dma(input: &mut Reader<'_>) -> Option<DmaUnitSnapshot> {
    Some(DmaUnitSnapshot {
        get_cycle: input.bool()?,
        dmc_halt_on_opcode: input.bool()?,
        dmc: {
            let present = input.bool()?;
            let address = input.u16()?;
            let phase = match input.u8()? {
                0 => DmcDmaPhase::Halt,
                1 => DmcDmaPhase::Dummy,
                2 => DmcDmaPhase::Align,
                3 => DmcDmaPhase::Get,
                _ => return None,
            };
            present.then_some((DmcFetchRequest { address }, phase))
        },
        dmc_abort_pending: input.bool()?,
        oam_read_pending: input.bool()?,
        halted_cpu_address: input.opt_u16()?,
    })
}

fn write_memory(out: &mut Writer, s: &NsfMemorySnapshot) {
    out.bytes(&s.ram);
    for area in [&s.prg_ram, &s.chr_ram, &s.nametable_ram] {
        out.u32(u32::try_from(area.len()).unwrap_or(u32::MAX));
        out.bytes(area);
    }
    let m = &s.mapper;
    out.bytes(&m.banks);
    out.bytes(&m.fds_ram_banks);
    out.u16(m.irq_reload);
    out.u32(m.irq_count);
    out.bool(m.irq_active);
    out.bool(m.irq_pending);
    #[cfg(feature = "vrc6")]
    {
        out.bool(m.vrc6_audio.is_some());
        if let Some(vrc6) = &m.vrc6_audio {
            vrc6_state::write(out, vrc6);
        }
    }
    #[cfg(not(feature = "vrc6"))]
    out.bool(false);
}

fn read_memory(input: &mut Reader<'_>) -> Option<NsfMemorySnapshot> {
    let mut ram = [0; 0x800];
    ram.copy_from_slice(input.take(0x800)?);
    let mut areas = Vec::with_capacity(3);
    for _ in 0..3 {
        let len = usize::try_from(input.u32()?).ok()?;
        areas.push(input.take(len)?.to_vec());
    }
    let nametable_ram = areas.pop()?;
    let chr_ram = areas.pop()?;
    let prg_ram = areas.pop()?;
    let mut banks = [0; 8];
    banks.copy_from_slice(input.take(8)?);
    let mut fds_ram_banks = [0; 2];
    fds_ram_banks.copy_from_slice(input.take(2)?);
    let irq_reload = input.u16()?;
    let irq_count = input.u32()?;
    let irq_active = input.bool()?;
    let irq_pending = input.bool()?;
    let has_vrc6 = input.bool()?;
    #[cfg(feature = "vrc6")]
    let vrc6_audio = if has_vrc6 {
        Some(vrc6_state::read(input)?)
    } else {
        None
    };
    #[cfg(not(feature = "vrc6"))]
    if has_vrc6 {
        return None;
    }
    Some(NsfMemorySnapshot {
        ram,
        prg_ram,
        chr_ram,
        nametable_ram,
        mapper: NsfMapperSnapshot {
            banks,
            fds_ram_banks,
            irq_reload,
            irq_count,
            irq_active,
            irq_pending,
            #[cfg(feature = "vrc6")]
            vrc6_audio,
        },
    })
}

#[cfg(feature = "vrc6")]
mod vrc6_state {
    use nsf_system::snapshot::{
        PulseRegisters, SawRegisters, Vrc6AudioSnapshot, Vrc6PublishedSnapshot, Vrc6PulseSnapshot,
        Vrc6Registers, Vrc6SawSnapshot,
    };

    use super::{Reader, Writer};

    fn write_pulse_registers(out: &mut Writer, r: &PulseRegisters) {
        out.bytes(&[r.volume, r.duty]);
        out.bool(r.ignore_duty);
        out.u16(r.period);
        out.bool(r.enabled);
    }

    fn read_pulse_registers(input: &mut Reader<'_>) -> Option<PulseRegisters> {
        Some(PulseRegisters {
            volume: input.u8()?,
            duty: input.u8()?,
            ignore_duty: input.bool()?,
            period: input.u16()?,
            enabled: input.bool()?,
        })
    }

    fn write_saw_registers(out: &mut Writer, r: &SawRegisters) {
        out.u8(r.accumulator_rate);
        out.u16(r.period);
        out.bool(r.enabled);
    }

    fn read_saw_registers(input: &mut Reader<'_>) -> Option<SawRegisters> {
        Some(SawRegisters {
            accumulator_rate: input.u8()?,
            period: input.u16()?,
            enabled: input.bool()?,
        })
    }

    pub(super) fn write(out: &mut Writer, s: &Vrc6AudioSnapshot) {
        for pulse in &s.registers.pulses {
            write_pulse_registers(out, pulse);
        }
        write_saw_registers(out, &s.registers.saw);
        out.u8(s.registers.frequency_shift);
        out.bool(s.registers.halt_audio);
        for pulse in &s.pulses {
            write_pulse_registers(out, &pulse.registers);
            out.u16(pulse.timer);
            out.bytes(&[pulse.step, pulse.output]);
        }
        write_saw_registers(out, &s.saw.registers);
        out.u16(s.saw.timer);
        out.bytes(&[s.saw.step, s.saw.accumulator, s.saw.output]);
        for pending in s.phase_reset_pending {
            out.bool(pending);
        }
        for p in &s.published {
            out.u8(p.duty);
            out.bool(p.ignore_duty);
            out.u16(p.register_period);
            out.u32(p.period);
            out.bytes(&[p.volume, p.rate]);
            out.bool(p.gate);
            out.u8(p.level);
            out.u16(p.timer);
            out.bytes(&[p.step, p.accumulator, p.frequency_shift]);
            out.bool(p.halt_audio);
        }
        out.bool(s.registers_published);
    }

    fn read_pulse(input: &mut Reader<'_>) -> Option<Vrc6PulseSnapshot> {
        Some(Vrc6PulseSnapshot {
            registers: read_pulse_registers(input)?,
            timer: input.u16()?,
            step: input.u8()?,
            output: input.u8()?,
        })
    }

    fn read_published(input: &mut Reader<'_>) -> Option<Vrc6PublishedSnapshot> {
        Some(Vrc6PublishedSnapshot {
            duty: input.u8()?,
            ignore_duty: input.bool()?,
            register_period: input.u16()?,
            period: input.u32()?,
            volume: input.u8()?,
            rate: input.u8()?,
            gate: input.bool()?,
            level: input.u8()?,
            timer: input.u16()?,
            step: input.u8()?,
            accumulator: input.u8()?,
            frequency_shift: input.u8()?,
            halt_audio: input.bool()?,
        })
    }

    pub(super) fn read(input: &mut Reader<'_>) -> Option<Vrc6AudioSnapshot> {
        Some(Vrc6AudioSnapshot {
            registers: Vrc6Registers {
                pulses: [read_pulse_registers(input)?, read_pulse_registers(input)?],
                saw: read_saw_registers(input)?,
                frequency_shift: input.u8()?,
                halt_audio: input.bool()?,
            },
            pulses: [read_pulse(input)?, read_pulse(input)?],
            saw: Vrc6SawSnapshot {
                registers: read_saw_registers(input)?,
                timer: input.u16()?,
                step: input.u8()?,
                accumulator: input.u8()?,
                output: input.u8()?,
            },
            phase_reset_pending: [input.bool()?, input.bool()?, input.bool()?],
            published: [
                read_published(input)?,
                read_published(input)?,
                read_published(input)?,
            ],
            registers_published: input.bool()?,
        })
    }
}

#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn bytes(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn bool(&mut self, value: bool) {
        self.0.push(u8::from(value));
    }

    fn u16(&mut self, value: u16) {
        self.bytes(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    fn opt_u64(&mut self, value: Option<u64>) {
        self.bool(value.is_some());
        self.u64(value.unwrap_or(0));
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        if len > self.bytes.len() {
            return None;
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Some(head)
    }

    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.bytes)
    }

    fn finish(&self) -> Option<()> {
        self.bytes.is_empty().then_some(())
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    fn bool(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn opt_u8(&mut self) -> Option<Option<u8>> {
        let present = self.bool()?;
        let value = self.u8()?;
        Some(present.then_some(value))
    }

    fn opt_u16(&mut self) -> Option<Option<u16>> {
        let present = self.bool()?;
        let value = self.u16()?;
        Some(present.then_some(value))
    }

    fn opt_u64(&mut self) -> Option<Option<u64>> {
        let present = self.bool()?;
        let value = self.u64()?;
        Some(present.then_some(value))
    }
}
