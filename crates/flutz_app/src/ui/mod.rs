pub mod loop_detection_controls;
pub(crate) mod metadata_popup;
pub(crate) mod playlist_window;
mod theme;

#[cfg(debug_assertions)]
mod debug;
#[cfg(not(debug_assertions))]
mod release;

pub(crate) use theme::apply_dracula_theme;
#[cfg(not(debug_assertions))]
pub(crate) use theme::{DRACULA_PANEL_FILL, DRACULA_PANEL_STROKE};

#[cfg(debug_assertions)]
pub use debug::{apply_theme, draw_app, UiRefreshPolicy};
#[cfg(not(debug_assertions))]
pub use release::{apply_theme, draw_app, draw_release_loop_controls, UiRefreshPolicy};
