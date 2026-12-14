//! Master section for chiptune files: the MIDI master rows plus master pan, edited for the
//! active render mode. In Authentic this is the only place pan and FX apply.

use super::chiptune_mixer::update_if_changed;
use super::*;

pub(super) fn draw_chiptune_master_panel(
    ui: &mut egui::Ui,
    app: &mut FlutzDesktopApp,
    panel_rect: egui::Rect,
) {
    let content_rect = draw_panel_shell(ui, panel_rect);
    let mut panel_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(content_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    panel_ui.set_width(content_rect.width());
    panel_ui.set_min_height(content_rect.height());
    panel_ui.spacing_mut().item_spacing.y = 3.0;

    let collapsed = app.release_editor_panels_collapsed();
    panel_ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Master").size(16.0));
        if ui
            .add_sized(
                [22.0, 20.0],
                egui::Button::new(if collapsed { "▶" } else { "▼" }),
            )
            .clicked()
        {
            app.toggle_release_editor_panels_collapsed();
        }
    });
    if collapsed {
        return;
    }
    let Some(mut config) = app.chiptune_mixer_config() else {
        return;
    };
    panel_ui.add_space(4.0);

    let mut master = config.master();
    let controls = &mut master.controls;
    let mut rows = crate::app::MasterControls {
        volume_db: controls.volume_db as f32,
        limiter_enabled: controls.limiter.enabled,
        limiter_amount: controls.limiter.amount as f32,
        reverb: controls.reverb as f32,
        chorus: controls.chorus as f32,
        eq_low: controls.eq_low_db as f32,
        eq_mid: controls.eq_mid_db as f32,
        eq_high: controls.eq_high_db as f32,
    };
    let mut pan = master.pan as f32;

    draw_master_slider_row(
        &mut panel_ui,
        "Volume",
        &mut rows.volume_db,
        -60.0..=MASTER_VOLUME_MAX_DB,
        " dB",
    );
    draw_master_pan_row(&mut panel_ui, &mut pan);
    draw_master_slider_row(&mut panel_ui, "Reverb", &mut rows.reverb, 0.0..=100.0, " %");
    draw_master_slider_row(&mut panel_ui, "Chorus", &mut rows.chorus, 0.0..=100.0, " %");
    draw_master_slider_row(
        &mut panel_ui,
        "EQ Low",
        &mut rows.eq_low,
        -24.0..=24.0,
        " dB",
    );
    draw_master_slider_row(
        &mut panel_ui,
        "EQ Mid",
        &mut rows.eq_mid,
        -24.0..=24.0,
        " dB",
    );
    draw_master_slider_row(
        &mut panel_ui,
        "EQ High",
        &mut rows.eq_high,
        -24.0..=24.0,
        " dB",
    );
    panel_ui.add_space(8.0);
    draw_master_limiter_row(&mut panel_ui, &mut rows);

    update_if_changed(&mut controls.volume_db, rows.volume_db);
    controls.limiter.enabled = rows.limiter_enabled;
    update_if_changed(&mut controls.limiter.amount, rows.limiter_amount);
    update_if_changed(&mut controls.reverb, rows.reverb);
    update_if_changed(&mut controls.chorus, rows.chorus);
    update_if_changed(&mut controls.eq_low_db, rows.eq_low);
    update_if_changed(&mut controls.eq_mid_db, rows.eq_mid);
    update_if_changed(&mut controls.eq_high_db, rows.eq_high);
    update_if_changed(&mut master.pan, pan);
    if master != config.master() {
        config.set_master(master);
        app.set_chiptune_mixer_config(config);
    }
}

/// Same geometry as [`draw_master_slider_row`], with a drag speed suited to the -1..=1 range.
fn draw_master_pan_row(ui: &mut egui::Ui, value: &mut f32) {
    let row_width = ui.available_width();
    let (row_rect, _) = ui.allocate_exact_size(egui::vec2(row_width, 22.0), egui::Sense::hover());
    let label_rect = egui::Rect::from_min_size(
        row_rect.left_top() + egui::vec2(4.0, 1.0),
        egui::vec2(86.0, 20.0),
    );
    let value_rect = egui::Rect::from_min_size(
        egui::pos2(row_rect.right() - 96.0, row_rect.top() + 1.0),
        egui::vec2(96.0, 20.0),
    );
    let slider_rect = egui::Rect::from_min_max(
        egui::pos2(label_rect.right() + 18.0, row_rect.top() + 2.0),
        egui::pos2(value_rect.left() - 18.0, row_rect.bottom() - 2.0),
    );

    ui.put(label_rect, egui::Label::new("Pan"));
    if slider_rect.width() >= 64.0 {
        let mut slider_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(slider_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        slider_ui.spacing_mut().slider_width = slider_rect.width();
        slider_ui.add_sized(
            slider_rect.size(),
            egui::Slider::new(value, -1.0..=1.0).show_value(false),
        );
    }
    ui.put(
        value_rect,
        egui::DragValue::new(value)
            .range(-1.0..=1.0)
            .speed(0.01)
            .fixed_decimals(2),
    );
}
