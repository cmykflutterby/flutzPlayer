//! Mixer panel for chiptune files: one row of hardware-channel strips. Enhanced strips carry
//! volume, pan, FX and mute/solo; Authentic strips carry volume and mute/solo only, because
//! Authentic output is one hardware-mixed stream whose pan and FX live on the master section.

use flutz_chiptune::{ChipStrip, RenderMode};

use crate::playback::chiptune_channel_label;

use super::*;

const STRIP_WIDTH: f32 = 76.0;
const CONTENT_WIDTH: f32 = 68.0;
const LABEL_BLOCK_HEIGHT: f32 = 34.0;
const CONTROL_HEIGHT: f32 = 128.0;
const BUTTON_ROW_HEIGHT: f32 = 20.0;
const COLLAPSED_HEIGHT: f32 = 205.0;
const EXPANDED_HEIGHT: f32 = 595.0;

pub(super) fn draw_chiptune_mixer(ui: &mut egui::Ui, app: &mut FlutzDesktopApp) {
    let Some(mut config) = app.chiptune_mixer_config() else {
        return;
    };
    let original = config.clone();
    let mode = config.mode();
    let open = app.chiptune_mixer_open();
    let fx_expanded = chiptune_fx_expanded(app, mode);
    let mut strips = config.strips();
    let mut toggle_fx_expansion = false;
    let mut toggle_open = false;

    egui::Frame::default()
        .fill(RELEASE_PANEL_FILL)
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());

            ui.horizontal(|ui| {
                ui.heading("Mixer");
                toggle_open = ui
                    .add_sized(
                        [22.0, 20.0],
                        egui::Button::new(if open { "▼" } else { "▶" }),
                    )
                    .on_hover_text(if open {
                        "Collapse mixer"
                    } else {
                        "Expand mixer"
                    })
                    .clicked();
                if !open {
                    return;
                }
                ui.separator();
                if ui.button("CS").clicked() {
                    for strip in &mut strips {
                        strip.controls.solo = false;
                    }
                }
                if ui.button("CM").clicked() {
                    for strip in &mut strips {
                        strip.controls.mute = false;
                    }
                }
                if ui
                    .add(egui::Button::new("HW").selected(original.is_hardware_default()))
                    .on_hover_text("Restore hardware defaults for this render mode")
                    .clicked()
                {
                    config.reset_to_defaults();
                    strips = config.strips();
                }
                ui.separator();
                ui.label(app.playback_summary());
            });
            if !open {
                return;
            }
            ui.separator();

            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        for strip in &mut strips {
                            let meter = app.chiptune_meter_level(strip.channel);
                            toggle_fx_expansion |=
                                draw_chip_strip(ui, strip, meter, mode, fx_expanded);
                        }
                    });
                });
        });

    if toggle_open {
        app.set_chiptune_mixer_open(!open);
    }
    if toggle_fx_expansion {
        app.set_mixer_fx_expanded(!app.mixer_fx_expanded());
    }
    for strip in strips {
        // Strips come from this config, so every channel is known.
        let _ = config.set_controls(strip.channel, strip.controls);
    }
    if config != original {
        app.set_chiptune_mixer_config(config);
    }
}

/// FX controls exist only on Enhanced strips, so Authentic always uses the short row.
pub(super) fn chiptune_fx_expanded(app: &FlutzDesktopApp, mode: RenderMode) -> bool {
    mode == RenderMode::Enhanced && app.mixer_fx_expanded()
}

fn draw_chip_strip(
    ui: &mut egui::Ui,
    strip: &mut ChipStrip,
    meter: f32,
    mode: RenderMode,
    fx_expanded: bool,
) -> bool {
    let mut toggle_fx_expansion = false;
    let strip_height = if fx_expanded {
        EXPANDED_HEIGHT
    } else {
        COLLAPSED_HEIGHT
    };
    let (strip_rect, _) =
        ui.allocate_exact_size(egui::vec2(STRIP_WIDTH, strip_height), egui::Sense::hover());
    let mut strip_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(strip_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    egui::Frame::group(strip_ui.style())
        .inner_margin(egui::Margin::same(4))
        .show(&mut strip_ui, |ui| {
            ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                ui.set_width(CONTENT_WIDTH);
                ui.set_max_width(CONTENT_WIDTH);

                fixed_centered_small(
                    ui,
                    CONTENT_WIDTH,
                    LABEL_BLOCK_HEIGHT,
                    &chiptune_channel_label(strip.channel),
                );
                ui.add_space(4.0);

                // Authentic has no per-channel signal after the hardware mix, so its lane is
                // drawn as disabled rather than as an idle meter. Enhanced lanes show the
                // channel's share of the mix on a dB scale whose top is the clip level.
                let lane = match mode {
                    RenderMode::Authentic => MeterLane::Disabled,
                    RenderMode::Enhanced => MeterLane::Level(meter),
                };
                draw_chip_volume_lane(ui, strip, lane);
                ui.add_space(4.0);

                let fx_label = match mode {
                    RenderMode::Enhanced if fx_expanded => Some("FX v"),
                    RenderMode::Enhanced => Some("FX >"),
                    RenderMode::Authentic => None,
                };
                toggle_fx_expansion = draw_chip_mute_solo_row(ui, strip, fx_label);

                if fx_expanded {
                    ui.add_space(6.0);
                    fixed_centered_checkbox(
                        ui,
                        CONTENT_WIDTH,
                        20.0,
                        &mut strip.controls.limiter.enabled,
                        "Limiter",
                    );
                    ui.add_space(4.0);
                    draw_chip_fx_grid(ui, strip);
                }
            });
        });
    toggle_fx_expansion
}

#[derive(Clone, Copy)]
enum MeterLane {
    Level(f32),
    Disabled,
}

fn draw_meter_lane(ui: &mut egui::Ui, lane: MeterLane) {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(9.0, CONTROL_HEIGHT), egui::Sense::hover());
    let painter = ui.painter();
    match lane {
        MeterLane::Level(level) => {
            painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(12, 13, 15));
            if level > f32::EPSILON {
                let filled = egui::Rect::from_min_max(
                    egui::pos2(rect.left(), rect.bottom() - rect.height() * level),
                    rect.right_bottom(),
                );
                painter.rect_filled(filled, 3.0, egui::Color32::from_rgb(80, 210, 120));
            }
        }
        MeterLane::Disabled => {
            painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(44, 45, 48));
            let hatch = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(70, 72, 76));
            let painter = painter.with_clip_rect(rect);
            let mut y = rect.top() - rect.width();
            while y < rect.bottom() {
                painter.line_segment(
                    [
                        egui::pos2(rect.left(), y + rect.width()),
                        egui::pos2(rect.right(), y),
                    ],
                    hatch,
                );
                y += 5.0;
            }
            response.on_hover_text(
                "No per-channel meter in Authentic mode: the chip mixes its channels in \
                 hardware, so only the master output is metered.",
            );
        }
    }
}

fn draw_chip_volume_lane(ui: &mut egui::Ui, strip: &mut ChipStrip, lane: MeterLane) {
    ui.allocate_ui_with_layout(
        egui::vec2(CONTENT_WIDTH, CONTROL_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Min),
        |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            draw_meter_lane(ui, lane);

            ui.add_space(4.0);
            ui.allocate_ui_with_layout(
                egui::vec2(24.0, CONTROL_HEIGHT),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut volume = strip.controls.volume as f32;
                    if ui
                        .add_sized(
                            [10.0, CONTROL_HEIGHT - 16.0],
                            egui::Slider::new(&mut volume, 0.0..=2.5)
                                .vertical()
                                .show_value(false),
                        )
                        .changed()
                    {
                        strip.controls.volume = f64::from(volume);
                    }
                    fixed_value_text(ui, 24.0, 16.0, &signed_value_text(volume, 2));
                },
            );
        },
    );
}

/// Mute and solo, plus the FX expander when the strip has FX controls.
fn draw_chip_mute_solo_row(
    ui: &mut egui::Ui,
    strip: &mut ChipStrip,
    fx_label: Option<&str>,
) -> bool {
    let mut fx_clicked = false;
    ui.allocate_ui_with_layout(
        egui::vec2(CONTENT_WIDTH, BUTTON_ROW_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(if fx_label.is_some() { 5.0 } else { 18.0 });
            if ui
                .add_sized(
                    [16.0, 18.0],
                    egui::Button::new("M").selected(strip.controls.mute),
                )
                .clicked()
            {
                strip.controls.mute = !strip.controls.mute;
            }
            if ui
                .add_sized(
                    [16.0, 18.0],
                    egui::Button::new("S").selected(strip.controls.solo),
                )
                .clicked()
            {
                strip.controls.solo = !strip.controls.solo;
            }
            if let Some(fx_label) = fx_label {
                if ui
                    .add_sized([26.0, 18.0], egui::Button::new(fx_label))
                    .clicked()
                {
                    fx_clicked = true;
                }
            }
        },
    );
    fx_clicked
}

fn draw_chip_fx_grid(ui: &mut egui::Ui, strip: &mut ChipStrip) {
    let controls = &mut strip.controls;
    let mut limiter_amount = controls.limiter.amount as f32;
    let mut gain_db = controls.gain_db as f32;
    let mut pan = controls.pan as f32;
    let mut reverb = controls.reverb as f32;
    let mut chorus = controls.chorus as f32;
    ui.allocate_ui_with_layout(
        egui::vec2(CONTENT_WIDTH, 345.0),
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            draw_fx_slider_pair(
                ui,
                (&mut limiter_amount, 0.0..=1.0, "Lmt"),
                Some((&mut gain_db, -24.0..=24.0, "db")),
            );
            draw_horizontal_pan_slider(ui, &mut pan);
            draw_fx_slider_pair(
                ui,
                (&mut reverb, 0.0..=100.0, "Rev"),
                Some((&mut chorus, 0.0..=100.0, "Chor")),
            );
        },
    );
    update_if_changed(&mut controls.limiter.amount, limiter_amount);
    update_if_changed(&mut controls.gain_db, gain_db);
    update_if_changed(&mut controls.pan, pan);
    update_if_changed(&mut controls.reverb, reverb);
    update_if_changed(&mut controls.chorus, chorus);
}

/// Writes an edited `f32` widget value back without disturbing untouched `f64` settings
/// through a lossy round trip.
pub(super) fn update_if_changed(target: &mut f64, edited: f32) {
    if edited != *target as f32 {
        *target = f64::from(edited);
    }
}
