//! Opaline desktop — library half of the GUI shell, so integration tests
//! can drive the app through cpui-test harnesses.

pub mod annotate;
pub mod smart_select;
pub mod app;
pub mod bridge;
pub mod cascade;
pub mod concat_client;
pub mod design;
pub mod editor;
pub mod game3d_tools;
pub mod highlight;
pub mod markdown;
pub mod preview;
pub mod settings;
pub mod game3d_client;
pub mod game3d_editor;
pub mod shell;
pub mod studio_view;
pub mod theme;
pub mod transcript;
pub mod transcript_view;
pub mod update;
pub mod vault_view;
pub mod video_editor;
pub mod video_tools;
pub mod wiring;
pub mod widgets;
pub mod ws_dialog;

#[cfg(test)]
mod ui_tests;

/// The dark theme — kept as the single-theme entry point for callers that
/// predate the light/dark pair (tests pin snapshots through it).
pub fn opaline_theme() -> cpui::Theme {
    theme::dark()
}

pub fn opaline_light_theme() -> cpui::Theme {
    theme::light()
}
