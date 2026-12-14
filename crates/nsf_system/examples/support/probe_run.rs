//! Shared run directory, check list and pass/fail report for the `nsf_system` probes.
//! Included with `#[path]`; not a cargo target.
//!
//! A run lives in `_local/runtime-tests/<kind>/<run>/` and ends with `manifest.json` (inputs,
//! settings and every check) and `report.txt` (one line per check). The exit code is 0 when no
//! check failed, 1 otherwise.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    /// Not run: the input is missing or the check arrives in a later phase.
    Skip,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Skip => "SKIP",
        }
    }
}

pub struct Check {
    pub name: String,
    pub status: Status,
    pub detail: String,
}

pub struct ProbeRun {
    pub kind: &'static str,
    pub name: String,
    pub dir: PathBuf,
    pub checks: Vec<Check>,
    pub manifest: serde_json::Map<String, serde_json::Value>,
}

/// UTC `YYYYMMDD-HHMMSS` for default run names.
pub fn timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// Run names become directory names, so keep them to a safe character set.
pub fn valid_run_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        && !name.starts_with('.')
}

impl ProbeRun {
    /// Creates (or empties) `<root>/_local/runtime-tests/<kind>/<name>` unless `out` overrides
    /// the `<kind>` directory.
    pub fn start(
        kind: &'static str,
        root: &Path,
        out: Option<PathBuf>,
        name: Option<String>,
    ) -> Result<ProbeRun, String> {
        let name = name.unwrap_or_else(timestamp);
        if !valid_run_name(&name) {
            return Err(format!(
                "invalid run name `{name}` (letters, digits, `-`, `_`, `.`)"
            ));
        }
        let base = out.unwrap_or_else(|| root.join("_local").join("runtime-tests").join(kind));
        let dir = base.join(&name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut manifest = serde_json::Map::new();
        manifest.insert("probe".into(), serde_json::json!(kind));
        manifest.insert("run".into(), serde_json::json!(name));
        Ok(ProbeRun {
            kind,
            name,
            dir,
            checks: Vec::new(),
            manifest,
        })
    }

    pub fn record(&mut self, name: impl Into<String>, status: Status, detail: impl Into<String>) {
        let check = Check {
            name: name.into(),
            status,
            detail: detail.into(),
        };
        println!(
            "  {} {}{}",
            status.name(),
            check.name,
            if check.detail.is_empty() {
                String::new()
            } else {
                format!(": {}", check.detail)
            }
        );
        self.checks.push(check);
    }

    pub fn pass(&mut self, name: impl Into<String>, detail: impl Into<String>) {
        self.record(name, Status::Pass, detail);
    }

    pub fn fail(&mut self, name: impl Into<String>, detail: impl Into<String>) {
        self.record(name, Status::Fail, detail);
    }

    pub fn skip(&mut self, name: impl Into<String>, detail: impl Into<String>) {
        self.record(name, Status::Skip, detail);
    }

    pub fn set(&mut self, key: &str, value: serde_json::Value) {
        self.manifest.insert(key.into(), value);
    }

    fn count(&self, status: Status) -> usize {
        self.checks.iter().filter(|c| c.status == status).count()
    }

    /// Writes `manifest.json` and `report.txt`, prints the summary and returns the exit code.
    pub fn finish(mut self) -> ExitCode {
        let (pass, fail, skip) = (
            self.count(Status::Pass),
            self.count(Status::Fail),
            self.count(Status::Skip),
        );
        let result = if fail == 0 { "pass" } else { "fail" };
        let checks: Vec<_> = self
            .checks
            .iter()
            .map(|c| serde_json::json!({ "name": c.name, "status": c.status.name().to_lowercase(), "detail": c.detail }))
            .collect();
        self.manifest
            .insert("result".into(), serde_json::json!(result));
        self.manifest.insert(
            "counts".into(),
            serde_json::json!({ "pass": pass, "fail": fail, "skip": skip }),
        );
        self.manifest
            .insert("checks".into(), serde_json::json!(checks));
        let mut report = format!(
            "{} run {}: {}\n",
            self.kind,
            self.name,
            result.to_uppercase()
        );
        for c in &self.checks {
            report.push_str(&format!(
                "{} {}{}\n",
                c.status.name(),
                c.name,
                if c.detail.is_empty() {
                    String::new()
                } else {
                    format!(": {}", c.detail)
                }
            ));
        }
        report.push_str(&format!("{pass} passed, {fail} failed, {skip} skipped\n"));
        let manifest = serde_json::to_string_pretty(&serde_json::Value::Object(std::mem::take(
            &mut self.manifest,
        )))
        .unwrap();
        let written = std::fs::write(self.dir.join("manifest.json"), manifest)
            .and_then(|_| std::fs::write(self.dir.join("report.txt"), &report));
        println!("run directory: {}", self.dir.display());
        println!("{pass} passed, {fail} failed, {skip} skipped");
        if let Err(e) = written {
            eprintln!("FAIL: writing the report: {e}");
            return ExitCode::FAILURE;
        }
        if fail == 0 {
            println!("PASS");
            ExitCode::SUCCESS
        } else {
            eprintln!("FAIL");
            ExitCode::FAILURE
        }
    }
}
