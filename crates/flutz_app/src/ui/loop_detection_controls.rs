use eframe::egui;

use crate::app::{FlutzDesktopApp, LoopDetectionStatus};

#[derive(Clone)]
struct LoopPairIndexEditState {
    content_generation: u64,
    text: String,
    focused: bool,
}

pub struct LoopDetectionControlsResponse {
    pub detect: egui::Response,
    pub index: egui::Response,
    pub previous: egui::Response,
    pub next: egui::Response,
}

/// Draws `[Detect] [index] N [<] [>]` inline in the caller's horizontal row.
pub fn draw_loop_detection_controls(
    ui: &mut egui::Ui,
    app: &mut FlutzDesktopApp,
) -> LoopDetectionControlsResponse {
    let pairs = app.loop_pair_list();
    let pair_count = pairs.map_or(0, |list| {
        flutz_autoloop::retained_pair_prefix(&list.pairs).len()
    });
    let selected_index = pairs.and_then(|list| list.selected_index).filter(|index| {
        usize::try_from(*index)
            .ok()
            .is_some_and(|index| index < pair_count)
    });
    let has_saved_list = pairs.is_some();
    let busy = matches!(
        app.loop_detection_status(),
        LoopDetectionStatus::Running | LoopDetectionStatus::ValidatingSavedList
    );
    let committed_text = selected_index
        .map(|index| index.to_string())
        .unwrap_or_else(|| {
            if has_saved_list {
                String::new()
            } else {
                "0".to_owned()
            }
        });
    let text_id = egui::Id::new("decoded_loop_pair_index_text");
    let content_generation = app.loop_detection_content_generation();
    let previous_edit_state = ui
        .ctx()
        .data(|data| data.get_temp::<LoopPairIndexEditState>(text_id))
        .filter(|state| state.content_generation == content_generation);
    let was_focused = previous_edit_state
        .as_ref()
        .is_some_and(|state| state.focused);
    let mut index_text = previous_edit_state
        .filter(|_| was_focused)
        .map(|state| state.text)
        .unwrap_or_else(|| committed_text.clone());

    ui.add_space(4.0);
    let detect = ui
        .add_enabled(!busy, egui::Button::new("Detect"))
        .on_hover_text("Find loop pairs in the decoded source audio");
    if detect.clicked() {
        app.start_loop_detection();
    }

    let index_enabled = pair_count > 0 && !busy;
    let index_width =
        ((pair_count.saturating_sub(1).to_string().len() * 8 + 12) as f32).clamp(34.0, 96.0);
    let index = ui
        .add_enabled(
            index_enabled,
            egui::TextEdit::singleline(&mut index_text)
                .desired_width(index_width)
                .hint_text("0"),
        )
        .on_hover_text(if has_saved_list && selected_index.is_none() {
            "No pair selected; Start and End remain manual"
        } else if has_saved_list {
            "Enter a zero-based loop-pair index"
        } else {
            "Run detection to create selectable loop pairs"
        });
    let enter_pressed = index.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
    let commit_index = index_enabled && (index.lost_focus() || enter_pressed);
    if commit_index {
        match index_text.trim().parse::<usize>() {
            Ok(index) if index < pair_count => match u64::try_from(index) {
                Ok(index) => {
                    if let Err(error) = app.select_detected_loop_pair(index) {
                        app.set_status(format!("Could not select loop pair: {error}"));
                    }
                }
                Err(_) => app.set_status("Loop-pair index exceeds the supported range"),
            },
            _ => app.set_status(format!(
                "Loop-pair index must be a whole number from 0 to {}",
                pair_count.saturating_sub(1)
            )),
        }
        index_text = app
            .loop_pair_list()
            .and_then(|list| list.selected_index)
            .map(|index| index.to_string())
            .unwrap_or_default();
    }
    // Read focus before `data_mut`: both take the context write lock, and nesting them deadlocks.
    let focused = index_enabled && index.has_focus() && !commit_index;
    ui.ctx().data_mut(|data| {
        data.insert_temp(
            text_id,
            LoopPairIndexEditState {
                content_generation,
                text: index_text,
                focused,
            },
        );
    });

    ui.label(pair_count.to_string())
        .on_hover_text("Number of detected loop pairs");
    let navigation_enabled = pair_count > 0 && !busy;
    let previous = ui
        .add_enabled(navigation_enabled, egui::Button::new("<"))
        .on_hover_text("Previous loop pair");
    if previous.clicked() {
        if let Err(error) = app.navigate_detected_loop_pair(false) {
            app.set_status(format!("Could not select previous loop pair: {error}"));
        }
    }
    let next = ui
        .add_enabled(navigation_enabled, egui::Button::new(">"))
        .on_hover_text("Next loop pair");
    if next.clicked() {
        if let Err(error) = app.navigate_detected_loop_pair(true) {
            app.set_status(format!("Could not select next loop pair: {error}"));
        }
    }
    if busy {
        ui.spinner();
    } else if let LoopDetectionStatus::Failed(message) | LoopDetectionStatus::Unsupported(message) =
        app.loop_detection_status()
    {
        ui.label("!")
            .on_hover_text(message)
            .on_hover_text(app.status());
    }
    LoopDetectionControlsResponse {
        detect,
        index,
        previous,
        next,
    }
}
