//! FAM/NES panel shown beside the chiptune master section for NSF, NSFe and FNS files. The Song
//! tab sets subsong looping, render mode, region and board filter; the Chips tab shows the
//! decoded state of every hardware channel for the audio being heard. Subsong selection lives
//! in the transport bar ([`draw_chiptune_subsong_cluster`]).

use flutz_chiptune::{BoardProfile, Region, RenderMode};

use crate::playback::{
    ChiptuneChannelDisplay, ChiptuneLoopDefaults, ChiptuneTransportMetadata,
    CHIPTUNE_SILENCE_TIMEOUT_MAX_MS,
};

use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NsfPanelTab {
    #[default]
    Song,
    Chips,
}

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// The Chips tab re-reads channel state at most this often (4 times per second); every frame
/// in between redraws the same rows. It is a status view, not a debug trace.
const CHIPS_REFRESH_SECONDS: f64 = 0.25;

/// Chips-tab columns after the channel label: heading, width in characters, right-aligned.
/// Cells are padded to these widths in the embedded monospace font so the grid's column widths
/// never change while values update; egui repaints immediately whenever a grid's widths change.
/// Period fits N163's 18-bit maximum (`0x3FFFF`); DAC fits `u16`.
const CHIPS_COLUMNS: [(&str, usize, bool); 6] = [
    ("Note", 9, false),
    ("Period", 7, true),
    ("Vol", 3, true),
    ("Shape", 10, false),
    ("Gate", 4, false),
    ("DAC", 5, true),
];

#[derive(Clone, Default)]
struct ChipsTabRows {
    refreshed_at: f64,
    source: Option<(std::path::PathBuf, u8)>,
    label_width: usize,
    rows: Vec<ChipsTabRow>,
}

#[derive(Clone)]
struct ChipsTabRow {
    label: String,
    cells: [String; 6],
    dim: bool,
}

pub(super) fn draw_nsf_panel(ui: &mut egui::Ui, app: &mut FlutzDesktopApp, panel_rect: egui::Rect) {
    let content_rect = draw_panel_shell(ui, panel_rect);
    let mut panel_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(content_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    panel_ui.set_width(content_rect.width());
    panel_ui.spacing_mut().item_spacing.y = 4.0;

    let tab_id = panel_ui.id().with("nsf_panel_tab");
    let mut tab = panel_ui
        .data(|data| data.get_temp::<NsfPanelTab>(tab_id))
        .unwrap_or_default();
    let collapsed = app.release_editor_panels_collapsed();
    panel_ui.horizontal(|ui| {
        ui.label(egui::RichText::new("FAM/NES").size(16.0));
        if ui
            .add_sized(
                [22.0, 20.0],
                egui::Button::new(if collapsed { "▶" } else { "▼" }),
            )
            .on_hover_text(if collapsed {
                "Expand FAM/NES panel"
            } else {
                "Collapse FAM/NES panel"
            })
            .clicked()
        {
            app.toggle_release_editor_panels_collapsed();
        }
        if !collapsed {
            ui.separator();
            ui.selectable_value(&mut tab, NsfPanelTab::Song, "Song");
            ui.selectable_value(&mut tab, NsfPanelTab::Chips, "Chips");
        }
    });
    panel_ui.data_mut(|data| data.insert_temp(tab_id, tab));
    if collapsed {
        return;
    }
    let Some(transport) = app.chiptune_transport_metadata() else {
        return;
    };
    panel_ui.separator();
    match tab {
        NsfPanelTab::Song => draw_song_tab(&mut panel_ui, app, &transport),
        NsfPanelTab::Chips => draw_chips_tab(&mut panel_ui, app, &transport),
    }
}

fn draw_song_tab(
    ui: &mut egui::Ui,
    app: &mut FlutzDesktopApp,
    transport: &ChiptuneTransportMetadata,
) {
    // Pass count shown while looping forever, so switching back to fixed restores it.
    let passes_id = ui.id().with("nsf_panel_loop_passes");
    let mut passes = match transport.loop_passes {
        Some(passes) => u8::try_from(passes.clamp(1, 255)).unwrap_or(u8::MAX),
        None => ui
            .data(|data| data.get_temp::<u8>(passes_id))
            .unwrap_or(ChiptuneLoopDefaults::default().iterations),
    };
    let infinite = transport.loop_passes.is_none();
    let mut loop_request = None;
    let mut silence_request = None;
    ui.horizontal(|ui| {
        ui.label("Loop");
        if ui
            .selectable_label(!infinite, "Fixed")
            .on_hover_text("Play each subsong this many times, then move on")
            .clicked()
            && infinite
        {
            loop_request = Some(Some(passes));
        }
        let drag = ui.add_enabled(
            !infinite,
            egui::DragValue::new(&mut passes)
                .range(1..=255)
                .suffix(" ×"),
        );
        if drag.changed() {
            loop_request = Some(Some(passes));
        }
        if ui
            .selectable_label(infinite, "∞")
            .on_hover_text("Repeat the current subsong until stopped")
            .clicked()
            && !infinite
        {
            loop_request = Some(None);
        }
        ui.separator();
        ui.label("Silence end");
        let mut silence_ms = transport.silence_timeout_ms;
        let silence = ui
            .add(
                egui::DragValue::new(&mut silence_ms)
                    .range(0..=CHIPTUNE_SILENCE_TIMEOUT_MAX_MS)
                    .speed(10.0)
                    .suffix(" ms"),
            )
            .on_hover_text(
                "After a subsong has made sound, this much continuous silence ends it \
                 (∞ restarts it instead). 0 = never cut silence; otherwise at least 500 ms. \
                 Applies to this file.",
            );
        if silence.changed() {
            silence_request = Some(silence_ms);
        }
    });
    ui.data_mut(|data| data.insert_temp(passes_id, passes));

    let mut mode = transport.render_mode;
    ui.horizontal(|ui| {
        ui.label("Render");
        ui.selectable_value(&mut mode, RenderMode::Authentic, "Authentic")
            .on_hover_text("Stepped hardware output through the board filter");
        ui.selectable_value(&mut mode, RenderMode::Enhanced, "Enhanced")
            .on_hover_text("Smooth per-channel rendering through the mixer");
    });

    let mut region = transport.region;
    ui.horizontal(|ui| {
        ui.label("Region");
        for (value, label) in [(Region::Ntsc, "NTSC"), (Region::Pal, "PAL")] {
            let native = app.chiptune_region_is_native(value);
            let text = if native {
                format!("{label} (native)")
            } else {
                label.to_owned()
            };
            ui.selectable_value(&mut region, value, text)
                .on_hover_text(if native {
                    "Region declared by the file"
                } else {
                    "Not declared by the file; forcing it changes pitch and tempo"
                });
        }
    });

    let mut board = transport.board;
    ui.horizontal(|ui| {
        ui.label("Filter");
        for (value, label) in [
            (BoardProfile::Famicom, "Famicom"),
            (BoardProfile::Nes001, "NES-001"),
            (BoardProfile::Raw, "Raw"),
        ] {
            ui.selectable_value(&mut board, value, label)
                .on_hover_text("Board output filter; applies to Authentic output");
        }
    });

    let mut rescan = false;
    let mut reanalyze = false;
    ui.horizontal(|ui| {
        ui.label("Analysis");
        rescan = ui
            .button("Rescan")
            .on_hover_text(
                "Whole file: analyse every subsong again (length, loop points, silence). \
                 Replaces all saved results; a found loop also replaces declared lengths.",
            )
            .clicked();
        reanalyze = ui
            .button("Reanalyze")
            .on_hover_text(
                "Current subsong only: analyse it again (length, loop points, silence). \
                 Replaces its saved result; a found loop also replaces a declared length.",
            )
            .clicked();
        let (known, total) = transport.analyzed_subsongs;
        let status = if transport.analysis_active {
            "active"
        } else {
            "idle"
        };
        ui.label(format!("[{status}] {known}/{total}"))
            .on_hover_text("Analysis status, and subsongs with known analysis data out of all subsongs");
    });

    for chip in app.chiptune_sidestepped_chips() {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("⚠ {chip} is not emulated yet; its channels are silent"),
        );
    }

    match loop_request {
        Some(Some(passes)) => app.set_chiptune_loop_passes(passes),
        Some(None) => app.set_chiptune_loop_infinite(),
        None => {}
    }
    if let Some(timeout_ms) = silence_request {
        app.set_chiptune_silence_timeout_ms(timeout_ms);
    }
    if mode != transport.render_mode {
        app.set_chiptune_render_mode(mode);
    }
    if region != transport.region {
        app.set_chiptune_region(region);
    }
    if board != transport.board {
        app.set_chiptune_board_profile(board);
    }
    if rescan {
        app.rescan_chiptune_file();
    } else if reanalyze {
        app.reanalyze_chiptune_subsong();
    }
}

/// Transport-bar subsong selector `[◀][▶] n/max`, shown only while a chiptune is loaded.
pub(super) fn draw_chiptune_subsong_cluster(ui: &mut egui::Ui, app: &mut FlutzDesktopApp) {
    if !app.chiptune_loaded() {
        return;
    }
    let Some(transport) = app.chiptune_transport_metadata() else {
        return;
    };
    let songs = transport.songs.max(1);
    let current = transport.subsong.min(songs - 1);
    let mut request = None;
    ui.add_space(8.0);
    if ui
        .add_enabled(current > 0, egui::Button::new("◀"))
        .on_hover_text("Previous subsong")
        .clicked()
    {
        request = Some(current - 1);
    }
    if ui
        .add_enabled(current + 1 < songs, egui::Button::new("▶"))
        .on_hover_text("Next subsong")
        .clicked()
    {
        request = Some(current + 1);
    }
    ui.label(egui::RichText::new(format!("{}/{}", u16::from(current) + 1, songs)).monospace())
        .on_hover_text("Subsong");
    if let Some(index) = request {
        app.select_chiptune_subsong(index);
    }
}

fn draw_chips_tab(ui: &mut egui::Ui, app: &FlutzDesktopApp, transport: &ChiptuneTransportMetadata) {
    let rows_id = ui.id().with("nsf_panel_chips_rows");
    let now = ui.input(|input| input.time);
    let source = (transport.path.clone(), transport.subsong);
    let mut cached = ui
        .data(|data| data.get_temp::<ChipsTabRows>(rows_id))
        .unwrap_or_default();
    let elapsed = now - cached.refreshed_at;
    if cached.source.as_ref() != Some(&source) || !(0.0..CHIPS_REFRESH_SECONDS).contains(&elapsed) {
        cached = chips_tab_rows(&app.chiptune_channel_display(), now, source);
        let stored = cached.clone();
        ui.data_mut(|data| data.insert_temp(rows_id, stored));
    }

    let mono = |text: String, dim: bool| {
        let text = egui::RichText::new(text).monospace();
        if dim {
            text.weak()
        } else {
            text
        }
    };
    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Grid::new("nsf_panel_chips")
                .striped(true)
                .spacing([10.0, 2.0])
                .show(ui, |ui| {
                    ui.label(
                        mono(fixed_cell("Channel", cached.label_width, false), false).strong(),
                    );
                    for (heading, width, right) in CHIPS_COLUMNS {
                        ui.label(mono(fixed_cell(heading, width, right), false).strong());
                    }
                    ui.end_row();
                    for row in &cached.rows {
                        ui.label(mono(row.label.clone(), row.dim));
                        for cell in &row.cells {
                            ui.label(mono(cell.clone(), row.dim));
                        }
                        ui.end_row();
                    }
                });
        });
}

fn chips_tab_rows(
    channels: &[ChiptuneChannelDisplay],
    now: f64,
    source: (std::path::PathBuf, u8),
) -> ChipsTabRows {
    let labels: Vec<String> = channels.iter().map(ChiptuneChannelDisplay::label).collect();
    let label_width = labels
        .iter()
        .map(|label| label.chars().count())
        .chain(std::iter::once("Channel".len()))
        .max()
        .unwrap_or(0);
    let rows = channels
        .iter()
        .zip(labels)
        .map(|(display, label)| {
            let state = &display.state;
            let snapshot = &state.snapshot;
            let values = [
                display
                    .frequency_hz
                    .map_or_else(|| "—".to_owned(), note_label),
                format!("{:#05X}", snapshot.period),
                snapshot.volume.to_string(),
                display.shape_label(),
                if snapshot.gate { "on" } else { "off" }.to_owned(),
                snapshot.dac_level.to_string(),
            ];
            let cells = std::array::from_fn(|index| {
                let (_, width, right) = CHIPS_COLUMNS[index];
                fixed_cell(&values[index], width, right)
            });
            ChipsTabRow {
                label: fixed_cell(&label, label_width, false),
                cells,
                dim: !snapshot.gate,
            }
        })
        .collect();
    ChipsTabRows {
        refreshed_at: now,
        source: Some(source),
        label_width,
        rows,
    }
}

/// `text` truncated or padded to exactly `width` characters.
fn fixed_cell(text: &str, width: usize, right: bool) -> String {
    let text: String = text.chars().take(width).collect();
    if right {
        format!("{text:>width$}")
    } else {
        format!("{text:<width$}")
    }
}

/// Nearest equal-tempered note (A4 = 440 Hz) and the offset from it in cents.
fn note_label(frequency_hz: f64) -> String {
    if !frequency_hz.is_finite() || frequency_hz <= 0.0 {
        return "—".to_owned();
    }
    let semitones = 69.0 + 12.0 * (frequency_hz / 440.0).log2();
    let nearest = semitones.round();
    let cents = ((semitones - nearest) * 100.0).round() as i32;
    let note = nearest as i64;
    let name = NOTE_NAMES[note.rem_euclid(12) as usize];
    let octave = note.div_euclid(12) - 1;
    format!("{name}{octave} {cents:+03}¢")
}
