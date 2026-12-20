//! Opaline desktop — library half of the GUI shell, so integration tests
//! can drive the app through cpui-test harnesses.

pub mod app;
pub mod bridge;
pub mod markdown;
pub mod preview;
pub mod settings;
pub mod transcript;
pub mod vault_view;
pub mod wiring;
pub mod ws_dialog;

#[cfg(test)]
mod ui_tests;

/// One look, dark only for now: near-black zinc, opalescent violet accent,
/// generous radius. Light theme is a deliberate later task — the references
/// the design follows (kimi/chatgpt/devin) are all dark-first.
pub fn opaline_theme() -> cpui::Theme {
    cpui::Theme::dark()
        .with_accent(cpui::Color::hex(0x8b7cf6))
        .with_font_size(15.0)
        .with_radius(10.0)
}
