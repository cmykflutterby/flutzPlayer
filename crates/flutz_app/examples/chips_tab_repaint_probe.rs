//! Phase 12.3 probe: the NSF panel's Chips tab must not drive the UI faster than the app's
//! repaint policy. Runs the real release `FlutzDesktopApp` headlessly through `egui_kittest`,
//! plays an NSF, then compares frames that request an immediate repaint on the Song tab
//! (baseline) against the Chips tab. Also reports per-frame UI update cost for both tabs.
//!
//! Run with `--release`: the NSF panel only exists in the release UI.
//! Usage: `cargo run --release -p flutzplayer --example chips_tab_repaint_probe [file.nsf]`

use std::{
    collections::BTreeMap,
    env, fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use egui_kittest::{kittest::Queryable, Harness};
use flutz_app::app::{AppStartupConfig, DatStartupSummary, FlutzDesktopApp};
use flutz_media_controls::NoopMediaControlsBackend;

const FRAME: Duration = Duration::from_millis(16);
const SETTLE_FRAMES: usize = 30;
const MEASURE_FRAMES: usize = 240;
/// Immediate-repaint frames the Chips tab may add over the Song-tab baseline.
const ALLOWED_EXTRA_IMMEDIATE: usize = 2;

struct TabSample {
    immediate: usize,
    policy_delays: usize,
    mean_update_ms: f64,
    max_update_ms: f64,
    causes: BTreeMap<String, usize>,
}

impl TabSample {
    fn cause_lines(&self, tab: &str) -> String {
        let mut causes: Vec<_> = self.causes.iter().collect();
        causes.sort_by(|left, right| right.1.cmp(left.1));
        causes
            .iter()
            .map(|(cause, count)| format!("{tab} repaint_cause count={count} at={cause}\n"))
            .collect()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if cfg!(debug_assertions) {
        return Err("run with --release; the NSF panel is part of the release UI".into());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let nsf_path = env::args().nth(1).map(PathBuf::from).unwrap_or_else(|| {
        root.join("_local")
            .join("nsf-examples")
            .join("Dr. Mario (1990-07-27)(Nintendo R&D1)(Nintendo).nsf")
    });
    let out_dir = root
        .join("_local")
        .join("runtime-tests")
        .join("chips_tab_repaint_probe");
    let data_dir = out_dir.join("data");
    fs::create_dir_all(&data_dir)?;

    let mut harness = Harness::builder()
        .with_size(egui::vec2(1400.0, 1000.0))
        .with_step_dt(FRAME.as_secs_f32())
        .build_eframe(|cc| {
            flutz_app::ui::apply_theme(&cc.egui_ctx);
            FlutzDesktopApp::new_with_context(
                &cc.egui_ctx,
                AppStartupConfig {
                    data_dir,
                    dat_summary: DatStartupSummary::Unavailable(
                        "probe runs without DAT files".into(),
                    ),
                    audio_backend: Default::default(),
                    debug_memory: false,
                    debug_latency: false,
                    debug_analyzer: false,
                    debug_render_errors: false,
                    launch_open_path: None,
                },
                Box::new(NoopMediaControlsBackend::default()),
            )
        });

    {
        let app = harness.state_mut();
        app.open_project_path(nsf_path.clone());
        check(app.chiptune_loaded(), "the app loads the NSF")?;
        if !app.release_edit_mode() {
            app.toggle_release_edit_mode();
        }
        check(
            !app.release_editor_panels_collapsed(),
            "the FAM/NES panel starts open in edit view",
        )?;
        app.play();
    }
    step_frames(&mut harness, SETTLE_FRAMES);
    check(
        !harness.state().chiptune_channel_display().is_empty(),
        "the playing NSF exposes channel display rows",
    )?;

    let song = measure(&mut harness);

    harness.get_by_label("Chips").click();
    step_frames(&mut harness, SETTLE_FRAMES);
    check(
        harness
            .query_all_by(|node| node.value().is_some_and(|value| value.trim() == "Period"))
            .next()
            .is_some(),
        "the Chips tab is showing (Period column heading present)",
    )?;
    let chips = measure(&mut harness);

    let report = format!(
        "file={}\nframes_per_tab={MEASURE_FRAMES}\n\
         song_tab immediate_repaints={} policy_delays={} mean_update_ms={:.3} max_update_ms={:.3}\n\
         chips_tab immediate_repaints={} policy_delays={} mean_update_ms={:.3} max_update_ms={:.3}\n",
        nsf_path.display(),
        song.immediate,
        song.policy_delays,
        song.mean_update_ms,
        song.max_update_ms,
        chips.immediate,
        chips.policy_delays,
        chips.mean_update_ms,
        chips.max_update_ms,
    ) + &song.cause_lines("song_tab")
        + &chips.cause_lines("chips_tab");
    print!("{report}");
    fs::write(out_dir.join("report.txt"), &report)?;

    check(
        chips.immediate <= song.immediate + ALLOWED_EXTRA_IMMEDIATE,
        format!(
            "the Chips tab adds no immediate repaints over the Song tab ({} vs {})",
            chips.immediate, song.immediate
        ),
    )?;
    check(
        chips.policy_delays * 10 >= MEASURE_FRAMES * 9,
        format!(
            "at least 90% of Chips-tab frames wait for the repaint policy ({} of {MEASURE_FRAMES})",
            chips.policy_delays
        ),
    )?;
    println!("chips_tab_repaint_probe status=ok");
    Ok(())
}

fn step_frames(harness: &mut Harness<'_, FlutzDesktopApp>, frames: usize) {
    for _ in 0..frames {
        step_like_window(harness);
        thread::sleep(FRAME);
    }
}

/// One frame, then applies any `InnerSize` request the way a native window would, so the app's
/// viewport sync settles instead of re-requesting a size the headless harness never adopts.
fn step_like_window(harness: &mut Harness<'_, FlutzDesktopApp>) {
    harness.step();
    let requested = harness
        .output()
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .and_then(|viewport| {
            viewport
                .commands
                .iter()
                .rev()
                .find_map(|command| match command {
                    egui::ViewportCommand::InnerSize(size) => Some(*size),
                    _ => None,
                })
        });
    if let Some(size) = requested {
        harness.set_size(size);
    }
}

fn measure(harness: &mut Harness<'_, FlutzDesktopApp>) -> TabSample {
    let mut sample = TabSample {
        immediate: 0,
        policy_delays: 0,
        mean_update_ms: 0.0,
        max_update_ms: 0.0,
        causes: BTreeMap::new(),
    };
    let mut total_ms = 0.0;
    for _ in 0..MEASURE_FRAMES {
        let started = Instant::now();
        step_like_window(harness);
        let update_ms = started.elapsed().as_secs_f64() * 1_000.0;
        total_ms += update_ms;
        sample.max_update_ms = sample.max_update_ms.max(update_ms);
        let delay = harness
            .output()
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |viewport| viewport.repaint_delay);
        if delay.is_zero() {
            sample.immediate += 1;
            for cause in harness.ctx.repaint_causes() {
                *sample.causes.entry(cause.to_string()).or_default() += 1;
            }
        } else if delay <= Duration::from_millis(250) {
            sample.policy_delays += 1;
        }
        thread::sleep(FRAME);
    }
    sample.mean_update_ms = total_ms / MEASURE_FRAMES as f64;
    sample
}

fn check(condition: bool, message: impl Into<String>) -> Result<(), Box<dyn std::error::Error>> {
    let message = message.into();
    if condition {
        println!("check {message} status=ok");
        Ok(())
    } else {
        Err(format!("check failed: {message}").into())
    }
}
