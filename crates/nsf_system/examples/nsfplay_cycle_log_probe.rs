//! Validate NSFPlay's patched CPU-cycle annotations as an independent, instruction-granular
//! playback cross-check. It does not treat NSFPlay as a cycle-accuracy oracle.

#[path = "support/nsfplay.rs"]
mod nsfplay;
#[path = "support/probe_run.rs"]
mod probe_run;

use nsfplay::{parse_log, parse_timed_log, Render, TimedCpuLogEvent, Tool};
use probe_run::ProbeRun;
use std::{path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    let root = nsfplay::repo_root();
    let mut tests = root.join("_local").join("nsf-tests");
    let mut output = None;
    let mut run_name = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let Some(value) = args.next() else {
            eprintln!("{arg} needs a value");
            return ExitCode::from(2);
        };
        match arg.as_str() {
            "--tests" => tests = PathBuf::from(value),
            "--out" => output = Some(PathBuf::from(value)),
            "--run" => run_name = Some(value),
            other => {
                eprintln!("unknown argument {other}");
                return ExitCode::from(2);
            }
        }
    }

    let mut run = match ProbeRun::start("nsfplay-cpu-cycles", &root, output, run_name) {
        Ok(run) => run,
        Err(error) => {
            eprintln!("FAIL: {error}");
            return ExitCode::from(2);
        }
    };
    let legacy_log = "BEGIN(\"legacy\")\nINIT(01,00)\nWRITE(4000,01)\nPLAY(0)\nWRITE(4015,0F)\n";
    match parse_log(legacy_log) {
        Ok(groups) if groups == [vec![(0x4000, 0x01)], vec![(0x4015, 0x0f)]] => run.pass(
            "nsfplay/legacy-log-compatibility",
            "untimed NSFPlay log accepted",
        ),
        Ok(groups) => run.fail(
            "nsfplay/legacy-log-compatibility",
            format!("unexpected parsed groups: {groups:?}"),
        ),
        Err(error) => run.fail("nsfplay/legacy-log-compatibility", error),
    }

    let nsf = tests.join("at").join("nsf2_irq.nsf");
    let nsf_bytes = match std::fs::metadata(&nsf) {
        Ok(metadata) => metadata.len(),
        Err(error) => {
            run.fail("nsfplay/cycle-log", format!("{}: {error}", nsf.display()));
            return run.finish();
        }
    };
    let log = run.dir.join("cpu.log");
    let wav = run.dir.join("reference.wav");
    let config = ["LOG_CPU=3".to_owned()];
    let tool = match Tool::open(nsfplay::default_tool_path()) {
        Ok(tool) => tool,
        Err(error) => {
            run.fail("nsfplay/cycle-log", error);
            return run.finish();
        }
    };
    match tool.render(&Render {
        nsf: &nsf,
        track: 1,
        ms: 100,
        mask: None,
        log: Some(&log),
        config: &config,
        wav: &wav,
    }) {
        Err(error) => run.fail("nsfplay/cycle-log", error),
        Ok(()) => match std::fs::read_to_string(&log)
            .map_err(|error| format!("{}: {error}", log.display()))
            .and_then(|text| parse_timed_log(&text))
        {
            Err(error) => run.fail("nsfplay/cycle-log", error),
            Ok(entries) => {
                let mut writes = 0usize;
                let mut reads = 0usize;
                let mut play_ticks = 0usize;
                let mut previous_cycle = 0;
                let mut first_is_init = false;
                let mut monotonic = true;
                for (index, entry) in entries.iter().enumerate() {
                    if index == 0 {
                        first_is_init = matches!(&entry.event, TimedCpuLogEvent::Init { .. });
                    }
                    monotonic &= entry.cycle >= previous_cycle;
                    previous_cycle = entry.cycle;
                    match &entry.event {
                        TimedCpuLogEvent::Init { song, region } => {
                            run.set("init_song", serde_json::json!(*song));
                            run.set("init_region", serde_json::json!(*region));
                        }
                        TimedCpuLogEvent::Play { tick } => {
                            play_ticks += 1;
                            if *tick != play_ticks - 1 {
                                monotonic = false;
                            }
                        }
                        TimedCpuLogEvent::Write { .. } => {
                            writes += 1;
                        }
                        TimedCpuLogEvent::Read { .. } => {
                            reads += 1;
                        }
                    }
                }
                if first_is_init && monotonic && writes > 0 && reads > 0 && play_ticks > 0 {
                    run.pass(
                        "nsfplay/cycle-log",
                        format!(
                            "{} timed events, {writes} writes, {reads} reads, {play_ticks} PLAY ticks; last CPU clock {previous_cycle}",
                            entries.len()
                        ),
                    );
                } else {
                    run.fail(
                        "nsfplay/cycle-log",
                        format!(
                            "invalid timing log: first INIT={first_is_init}, monotonic={monotonic}, writes={writes}, reads={reads}, PLAY ticks={play_ticks}"
                        ),
                    );
                }
                run.set(
                    "inputs",
                    serde_json::json!({
                        "nsf": nsf.display().to_string(),
                        "nsf_bytes": nsf_bytes,
                        "nsfplay_fingerprint_fnv1a64": format!("{:016x}", tool.hash),
                        "log_level": 3,
                        "render_ms": 100,
                        "cycle_semantics": "bus accesses use instruction-entry clocks and may share timestamps within an instruction; INIT/PLAY markers use the current player clock"
                    }),
                );
            }
        },
    }
    run.finish()
}
