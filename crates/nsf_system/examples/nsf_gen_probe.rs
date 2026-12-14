//! Generates the deterministic NSF fixture families (fixture matrix Section 7) and checks them.
//!
//! Output: `_local/runtime-tests/nsf-gen/<family>/<name>.nsf` with a `<name>.expect.json`
//! sidecar, plus `manifest.json`. Checks per file:
//! - generation is deterministic (two builds are byte-identical);
//! - the header fields round-trip;
//! - decoding the file bytes through the driver's own stub table reproduces the expected
//!   `LOG_CPU=1` write log exactly;
//! - the expected log is non-empty and every group fits well inside one play tick.
//!
//! Files that pass every check are also added to the central local NSF collection,
//! `_local/nsf-collection/generated/<family>/<name>.<fnv8>.nsf` (plus `.expect.json`), and listed
//! in `generated/index.json`. The collection only grows: a changed generator output gets a new
//! hash-versioned file beside the old ones, and nothing is removed.
//!
//! Usage: `cargo run -p nsf_system --example nsf_gen_probe -- [--out DIR] [--family NAME]...
//! [--collection DIR] [--no-collect]`

#[path = "support/apu_scenario.rs"]
mod apu_scenario;
#[path = "support/nsf_gen.rs"]
mod nsf_gen;
#[path = "support/nsfplay.rs"]
mod nsfplay;
#[path = "support/probe_run.rs"]
mod probe_run;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn default_out() -> PathBuf {
    nsfplay::repo_root()
        .join("_local")
        .join("runtime-tests")
        .join("nsf-gen")
}

/// Adds a verified file to the collection unless that exact output is already there.
fn collect(
    collection: &Path,
    g: &nsf_gen::Generated,
    index: &mut Vec<serde_json::Value>,
) -> Result<bool, String> {
    let fnv = nsfplay::fnv1a(0, &g.bytes);
    let stem = format!("{}.{:08x}", g.name, fnv >> 32);
    let dir = collection.join(g.family);
    let nsf = dir.join(format!("{stem}.nsf"));
    if nsf.exists() {
        return Ok(false);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let json = serde_json::to_string_pretty(&g.expect).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(format!("{stem}.expect.json")), json).map_err(|e| e.to_string())?;
    std::fs::write(&nsf, &g.bytes).map_err(|e| format!("{}: {e}", nsf.display()))?;
    index.push(serde_json::json!({
        "nsf": format!("{}/{stem}.nsf", g.family),
        "family": g.family,
        "name": g.name,
        "fnv1a64": format!("{fnv:016x}"),
        "collected_utc": probe_run::timestamp(),
    }));
    Ok(true)
}

fn check(generated: &nsf_gen::Generated, again: &nsf_gen::Generated) -> Vec<String> {
    let mut problems = Vec::new();
    let name = &generated.name;
    if generated.bytes != again.bytes || generated.expect != again.expect {
        problems.push(format!("{name}: generation is not deterministic"));
    }
    let b = &generated.bytes;
    let header = &generated.expect["header"];
    let hex16 = |at: usize| format!("${:04X}", u16::from_le_bytes([b[at], b[at + 1]]));
    for (field, at) in [("load", 0x08), ("init", 0x0A), ("play", 0x0C)] {
        if header[field] != serde_json::json!(hex16(at)) {
            problems.push(format!("{name}: header {field} does not round-trip"));
        }
    }
    if header["data_bytes"] != serde_json::json!(b.len() - 0x80) {
        problems.push(format!("{name}: data length does not round-trip"));
    }
    if header["chips"] != serde_json::json!(b[0x7B]) {
        problems.push(format!("{name}: expansion-chip flags do not round-trip"));
    }
    if header["region_byte"] != serde_json::json!(b[0x7A]) {
        problems.push(format!("{name}: header region byte does not round-trip"));
    }
    match nsf_gen::decode_groups(b) {
        Ok(groups) if groups == generated.expected_groups => {}
        Ok(groups) => problems.push(format!(
            "{name}: decoded log differs from expectation ({} vs {} groups)",
            groups.len(),
            generated.expected_groups.len()
        )),
        Err(e) => problems.push(format!("{name}: decode failed: {e}")),
    }
    if generated.expected_groups.iter().all(Vec::is_empty) {
        problems.push(format!("{name}: expected log is empty"));
    }
    problems
}

fn check_vrc6_mapper24(scenario: &apu_scenario::Scenario) -> Result<(), String> {
    let rom = &scenario.rom;
    if rom.len() != 16 + 0x8000 || &rom[..4] != b"NES\x1A" {
        return Err(format!(
            "{}: mapper-24 image has an unexpected size/header",
            scenario.name
        ));
    }
    let mapper = u16::from(rom[6] >> 4) | u16::from(rom[7] & 0xF0);
    if mapper != 24 {
        return Err(format!(
            "{}: expected mapper 24, got {mapper}",
            scenario.name
        ));
    }
    let prg = &rom[16..];
    if prg[..8] != [0; 8] || prg[0x6000] != 0x88 {
        return Err(format!(
            "{}: program is not located at the fixed $E000-$FFFF bank",
            scenario.name
        ));
    }
    for (offset, expected) in [(0x7FFA, 0xE007_u16), (0x7FFC, 0xE008), (0x7FFE, 0xE007)] {
        let actual = u16::from_le_bytes([prg[offset], prg[offset + 1]]);
        if actual != expected {
            return Err(format!(
                "{}: vector at ${:04X} points to ${actual:04X}, expected ${expected:04X}",
                scenario.name,
                0x8000 + offset
            ));
        }
    }
    if scenario
        .tick_heads
        .iter()
        .any(|head| !(0xE000..0xFFFA).contains(head))
    {
        return Err(format!(
            "{}: tick entry is outside the fixed PRG bank",
            scenario.name
        ));
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut out = default_out();
    let mut families: Vec<String> = Vec::new();
    let mut collection = Some(
        nsfplay::repo_root()
            .join("_local")
            .join("nsf-collection")
            .join("generated"),
    );
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = PathBuf::from(args.next().expect("--out needs a directory")),
            "--family" => families.push(args.next().expect("--family needs a name")),
            "--collection" => {
                collection = Some(PathBuf::from(
                    args.next().expect("--collection needs a directory"),
                ))
            }
            "--no-collect" => collection = None,
            other => {
                eprintln!("unknown argument {other}");
                return ExitCode::from(2);
            }
        }
    }
    if families.is_empty() {
        families = nsf_gen::FAMILIES.iter().map(|s| s.to_string()).collect();
    }

    let mut problems = Vec::new();
    let mut manifest = Vec::new();
    let mut total_files = 0;
    let mut collected = 0;
    let index_path = collection.as_ref().map(|c| c.join("index.json"));
    let mut index: Vec<serde_json::Value> = index_path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    for family in &families {
        if !nsf_gen::FAMILIES.contains(&family.as_str()) {
            eprintln!("unknown family {family}");
            return ExitCode::from(2);
        }
        let dir = out.join(family);
        std::fs::create_dir_all(&dir).expect("create family directory");
        let specs = nsf_gen::family(family);
        let again = nsf_gen::family(family);
        let mut family_ticks = 0;
        for (spec, spec_again) in specs.into_iter().zip(again) {
            let name = spec.name.clone();
            let mapper24 = if family == "vrc6" {
                match apu_scenario::build_vrc6_mapper24(&spec, apu_scenario::Region::Ntsc) {
                    Ok(scenario) => Some(scenario),
                    Err(error) => {
                        problems.push(format!("{name}: mapper-24 scenario: {error}"));
                        continue;
                    }
                }
            } else {
                None
            };
            let (generated, generated_again) =
                match (nsf_gen::generate(spec), nsf_gen::generate(spec_again)) {
                    (Ok(a), Ok(b)) => (a, b),
                    (Err(e), _) | (_, Err(e)) => {
                        problems.push(e);
                        continue;
                    }
                };
            let file_problems = check(&generated, &generated_again);
            if file_problems.is_empty() {
                if let Some(c) = &collection {
                    match collect(c, &generated, &mut index) {
                        Ok(true) => collected += 1,
                        Ok(false) => {}
                        Err(e) => problems.push(format!("{name}: collection: {e}")),
                    }
                }
            }
            problems.extend(file_problems);
            let nsf_path = dir.join(format!("{name}.nsf"));
            std::fs::write(&nsf_path, &generated.bytes).expect("write nsf");
            let json =
                serde_json::to_string_pretty(&generated.expect).expect("serialize expectation");
            std::fs::write(dir.join(format!("{name}.expect.json")), json)
                .expect("write expectation");
            let mapper24_path = mapper24.as_ref().map(|scenario| {
                let path = dir.join(format!("{name}.mapper24.nes"));
                if let Err(error) = check_vrc6_mapper24(scenario) {
                    problems.push(format!("{name}: mapper-24 validation: {error}"));
                }
                if let Err(error) = std::fs::write(&path, &scenario.rom) {
                    problems.push(format!(
                        "{name}: write mapper-24 image {}: {error}",
                        path.display()
                    ));
                }
                path
            });
            let writes: usize = generated.expected_groups.iter().map(Vec::len).sum();
            println!(
                "{family:>8}/{name:<20} {:>6} bytes  {:>4} play ticks  {:>5} logged writes  max {:>2} records/group  {} us{}",
                generated.bytes.len(),
                generated.play_ticks,
                writes,
                generated.max_records_per_group,
                generated.play_period_us,
                if generated.played_as_pal { " PAL" } else { "" }
            );
            family_ticks += generated.play_ticks;
            total_files += 1;
            manifest.push(serde_json::json!({
                "family": family,
                "name": name,
                "nsf": format!("{family}/{name}.nsf"),
                "expect": format!("{family}/{name}.expect.json"),
                "mapper24_cart": mapper24_path.as_ref().map(|path| format!("{family}/{}", path.file_name().unwrap().to_string_lossy())),
                "play_ticks": generated.play_ticks,
                "play_period_us": generated.play_period_us,
                "played_as": if generated.played_as_pal { "pal" } else { "ntsc" },
                "min_render_ms": generated.min_render_ms,
                "logged_writes": writes,
            }));
        }
        println!("{family}: {} play ticks total", family_ticks);
    }

    let manifest = serde_json::json!({ "generator": "nsf_gen 1", "files": manifest });
    std::fs::create_dir_all(&out).expect("create output directory");
    std::fs::write(
        out.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("manifest"),
    )
    .expect("write manifest");

    if let Some(p) = &index_path {
        if collected > 0 {
            std::fs::write(p, serde_json::to_string_pretty(&index).expect("index"))
                .expect("write collection index");
        }
        println!(
            "collection: {collected} added, {} total in {}",
            index.len(),
            p.parent().unwrap().display()
        );
    }
    println!(
        "output: {}",
        std::path::absolute(&out).unwrap_or(out.clone()).display()
    );
    if problems.is_empty() {
        println!("PASS: {total_files} files generated and verified");
        ExitCode::SUCCESS
    } else {
        for p in &problems {
            eprintln!("FAIL: {p}");
        }
        eprintln!("FAIL: {} problem(s)", problems.len());
        ExitCode::FAILURE
    }
}
