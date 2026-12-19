//! Opaline desktop — library half of the GUI shell, so integration tests
//! can drive the app through cpui-test harnesses.

pub mod app;
pub mod bridge;
pub mod markdown;
pub mod settings;
pub mod transcript;
pub mod wiring;

#[cfg(test)]
mod ui_tests;
