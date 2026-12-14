//! Human A/B comparison sets (frame from plan step 2.5; completed for the base APU in step 8.4).
//!
//! Renders a level-matched WAV set for one file, subsong, play-tick range and isolation into
//! `_local/runtime-tests/listen/<run>/`: flutzPlayer Authentic, flutzPlayer Enhanced and
//! NSFPlay. `--set base-apu` generates the Phase 8.6 Authentic, Enhanced, Mesen and NSFPlay set
//! under `_local/runtime-tests/mesen-wav/base-apu/`. The isolation is applied identically to
//! every renderer. When a renderer cannot
//! apply it (for NSFPlay, a missing patch toggle), the probe fails and names the missing
//! toggle instead of rendering a mismatched set. Listening never gates work; this probe only
//! makes suspect behavior easy to hear.
//!
//! Usage: `cargo run -p nsf_system --example listen_compare_probe -- --file PATH [--song N]
//! [--ticks A..B] [--isolate KIND:NAME] [--renderers authentic,enhanced,nsfplay]
//! [--level-dbfs DB] [--run NAME] [--out DIR] [--tool PATH]`
//! `cargo run --release -p nsf_system --example listen_compare_probe -- --set base-apu`
//! Sets default to the AC-coupled `--board famicom`, like the references; `--board raw` keeps DC.
//! `--only triangle_tone,dac-tnd0,tri-silence,pulse1_tone` selects a diagnostic subset.
//!
//! Isolation kinds: `channel`, `chip`, `generator`, `effect`, `stage`, `mixer`.

#[cfg(windows)]
#[path = "support/listen_set.rs"]
mod listen_set;
#[cfg(windows)]
#[path = "support/mesen.rs"]
mod mesen;
#[cfg(windows)]
#[path = "support/nsf_gen.rs"]
mod nsf_gen;
#[path = "support/nsfplay.rs"]
mod nsfplay;
#[path = "support/probe_run.rs"]
mod probe_run;

use nsfplay::{NsfHeader, Render, Tool, CHANNELS, SAMPLE_RATE};
use probe_run::ProbeRun;
use std::path::PathBuf;
use std::process::ExitCode;

const RENDERERS: [&str; 3] = ["authentic", "enhanced", "nsfplay"];
const ISOLATION_KINDS: [&str; 6] = ["channel", "chip", "generator", "effect", "stage", "mixer"];
const DEFAULT_TICKS: u32 = 600;

struct Options {
    set: Option<String>,
    only: Option<String>,
    board: Option<nes_render_authentic::BoardProfile>,
    file: PathBuf,
    song: Option<u32>,
    ticks: (u32, u32),
    isolate: Option<(String, String)>,
    renderers: Vec<String>,
    level_dbfs: f64,
    run: Option<String>,
    out: Option<PathBuf>,
    tool: PathBuf,
}

fn parse_args() -> Result<Options, String> {
    let mut o = Options {
        set: None,
        only: None,
        board: None,
        file: PathBuf::new(),
        song: None,
        ticks: (0, DEFAULT_TICKS),
        isolate: None,
        renderers: RENDERERS.iter().map(|s| s.to_string()).collect(),
        level_dbfs: -20.0,
        run: None,
        out: None,
        tool: nsfplay::default_tool_path(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--set" => o.set = Some(value("--set")?),
            "--only" => o.only = Some(value("--only")?),
            "--board" => {
                o.board = Some(match value("--board")?.as_str() {
                    "raw" => nes_render_authentic::BoardProfile::Raw,
                    "famicom" => nes_render_authentic::BoardProfile::Famicom,
                    "nes001" => nes_render_authentic::BoardProfile::Nes001,
                    _ => return Err("--board requires raw, famicom or nes001".into()),
                });
            }
            "--file" => o.file = PathBuf::from(value("--file")?),
            "--song" => {
                o.song = Some(
                    value("--song")?
                        .parse()
                        .map_err(|_| "--song needs a number")?,
                )
            }
            "--ticks" => {
                let v = value("--ticks")?;
                let (a, b) = v.split_once("..").ok_or("--ticks needs A..B")?;
                let (a, b): (u32, u32) = (
                    a.parse().map_err(|_| "bad --ticks start")?,
                    b.parse().map_err(|_| "bad --ticks end")?,
                );
                if a >= b {
                    return Err("--ticks needs A < B".into());
                }
                o.ticks = (a, b);
            }
            "--isolate" => {
                let v = value("--isolate")?;
                let (k, n) = v.split_once(':').ok_or("--isolate needs KIND:NAME")?;
                if !ISOLATION_KINDS.contains(&k) || n.is_empty() {
                    return Err(format!(
                        "unknown isolation `{v}` (kinds: {})",
                        ISOLATION_KINDS.join(", ")
                    ));
                }
                o.isolate = Some((k.into(), n.into()));
            }
            "--renderers" => {
                o.renderers = value("--renderers")?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .collect();
                if let Some(bad) = o
                    .renderers
                    .iter()
                    .find(|r| !RENDERERS.contains(&r.as_str()))
                {
                    return Err(format!("unknown renderer {bad} ({})", RENDERERS.join(", ")));
                }
            }
            "--level-dbfs" => {
                o.level_dbfs = value("--level-dbfs")?
                    .parse()
                    .map_err(|_| "bad --level-dbfs")?
            }
            "--run" => o.run = Some(value("--run")?),
            "--out" => o.out = Some(PathBuf::from(value("--out")?)),
            "--tool" => o.tool = PathBuf::from(value("--tool")?),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if o.set.is_none() && o.file.as_os_str().is_empty() {
        return Err("--file is required".into());
    }
    if o.set.is_some() && !o.file.as_os_str().is_empty() {
        return Err("--set and --file cannot be used together".into());
    }
    if o.only.is_some() && o.set.is_none() {
        return Err("--only requires --set".into());
    }
    if o.board.is_some() && o.set.is_none() {
        return Err("--board requires --set".into());
    }
    if o.level_dbfs >= 0.0 {
        return Err("--level-dbfs must be below 0".into());
    }
    Ok(o)
}

/// How NSFPlay applies an isolation, or the patch toggle it is missing.
fn nsfplay_isolation(isolate: &Option<(String, String)>) -> Result<Option<u32>, String> {
    match isolate {
        None => Ok(None),
        Some((kind, name)) if kind == "channel" => match CHANNELS.iter().position(|c| c == name) {
            Some(i) => Ok(Some(nsfplay::solo_mask(i))),
            None => Err(format!("no MASK bit for channel `{name}` yet; grow the channel map (base APU: {})", CHANNELS.join(", "))),
        },
        Some((kind, name)) => Err(format!("nsfplay-cli.patch has no toggle for {kind}:{name}; add one before comparing this isolation")),
    }
}

/// Gain that brings the RMS to `dbfs` without clipping the peak.
fn level_gain(st: &nsfplay::WavStats, dbfs: f64) -> f64 {
    if st.rms == 0.0 {
        return 1.0;
    }
    let target = 32768.0 * 10f64.powf(dbfs / 20.0);
    (target / st.rms).min(32767.0 / st.peak.max(1) as f64)
}

fn main() -> ExitCode {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    if let Some(set) = o.set.as_deref() {
        if set != "base-apu" {
            eprintln!("unknown set `{set}` (available: base-apu)");
            return ExitCode::from(2);
        }
        #[cfg(windows)]
        return match listen_set::run(&o) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
        #[cfg(not(windows))]
        {
            eprintln!("the Mesen 2 WAV capture requires Windows");
            return ExitCode::from(2);
        }
    }
    let bytes = match std::fs::read(&o.file) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{}: {e}", o.file.display());
            return ExitCode::from(2);
        }
    };
    let header = match NsfHeader::read(&bytes) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{}: {e}", o.file.display());
            return ExitCode::from(2);
        }
    };
    let song = o.song.unwrap_or(header.start);
    if song == 0 || song > header.songs {
        eprintln!("--song {song} is outside 1..={}", header.songs);
        return ExitCode::from(2);
    }

    let root = nsfplay::repo_root();
    let mut run = match ProbeRun::start("listen", &root, o.out.clone(), o.run.clone()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let period = header.play_period_us() as u64;
    let sample_at = |tick: u32| (tick as u64 * period * SAMPLE_RATE as u64 / 1_000_000) as usize;
    let (first, end) = (sample_at(o.ticks.0), sample_at(o.ticks.1));
    println!(
        "listen run {}: {} song {song}, play ticks {}..{}",
        run.name,
        o.file.display(),
        o.ticks.0,
        o.ticks.1
    );
    run.set(
        "file",
        serde_json::json!(std::path::absolute(&o.file)
            .unwrap_or(o.file.clone())
            .display()
            .to_string()),
    );
    run.set(
        "file_fnv1a64",
        serde_json::json!(format!("{:016x}", nsfplay::fnv1a(0, &bytes))),
    );
    run.set(
        "subsong",
        serde_json::json!({ "song": song, "of": header.songs }),
    );
    run.set(
        "played_as",
        serde_json::json!(if header.plays_pal() { "pal" } else { "ntsc" }),
    );
    run.set("play_period_us", serde_json::json!(header.play_period_us()));
    run.set("play_ticks", serde_json::json!({ "from": o.ticks.0, "to": o.ticks.1, "first_sample": first, "end_sample": end }));
    run.set(
        "isolation",
        serde_json::json!(o.isolate.as_ref().map(|(k, n)| format!("{k}:{n}"))),
    );
    run.set("settings", serde_json::json!({ "sample_rate": SAMPLE_RATE, "channels": 1, "level_rms_dbfs": o.level_dbfs }));
    run.set(
        "nsfplay_commit",
        serde_json::json!(nsfplay::nsfplay_commit()),
    );

    let mut renderers = Vec::new();
    for r in RENDERERS
        .iter()
        .filter(|r| o.renderers.iter().any(|w| w == *r))
    {
        let check = format!("render/{r}");
        if *r != "nsfplay" {
            run.skip(check, "flutzPlayer renderers arrive in plan step 8.4");
            renderers.push(serde_json::json!({ "renderer": r, "status": "pending" }));
            continue;
        }
        let mask = match nsfplay_isolation(&o.isolate) {
            Ok(m) => m,
            Err(missing) => {
                run.fail(check, missing.clone());
                renderers.push(serde_json::json!({ "renderer": r, "status": "missing-toggle", "detail": missing }));
                continue;
            }
        };
        let result = Tool::open(o.tool.clone()).and_then(|tool| {
            let raw = run.dir.join("nsfplay.raw.wav");
            let ms = (o.ticks.1 as u64 * period).div_ceil(1000) as u32 + 20;
            tool.render(&Render {
                nsf: &o.file,
                track: song,
                ms,
                mask,
                log: None,
                config: &[],
                wav: &raw,
            })?;
            let samples = nsfplay::read_wav(&raw)?;
            let _ = std::fs::remove_file(&raw);
            if samples.len() < end {
                return Err(format!(
                    "nsf2wav produced {} samples, need {end}",
                    samples.len()
                ));
            }
            let clip = &samples[first..end];
            let before = nsfplay::stats(clip);
            let gain = level_gain(&before, o.level_dbfs);
            let leveled: Vec<i16> = clip
                .iter()
                .map(|&s| (s as f64 * gain).round().clamp(-32768.0, 32767.0) as i16)
                .collect();
            nsfplay::write_wav(&run.dir.join("nsfplay.wav"), &leveled)?;
            Ok((tool, before, gain, mask))
        });
        match result {
            Ok((tool, st, gain, mask)) => {
                let detail = if st.peak == 0 {
                    "silent in this range".to_string()
                } else {
                    format!("gain {:.2} dB", 20.0 * gain.log10())
                };
                run.pass(check, detail);
                renderers.push(serde_json::json!({
                    "renderer": r, "status": "rendered", "wav": "nsfplay.wav",
                    "isolation_applied": mask.map(|m| format!("MASK={m}")),
                    "source_peak": st.peak, "source_rms": (st.rms * 10.0).round() / 10.0, "gain": gain,
                    "tool_fnv1a64": format!("{:016x}", tool.hash),
                }));
            }
            Err(e) => {
                run.fail(check, e.clone());
                renderers
                    .push(serde_json::json!({ "renderer": r, "status": "error", "detail": e }));
            }
        }
    }
    run.set("renderers", serde_json::json!(renderers));
    run.finish()
}
