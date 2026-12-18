//! Opaline GUI library: the shell, panels and worker behind the `opaline`
//! binary. Split from `main.rs` so frontend widgets can be exercised headless
//! by integration tests (egui_kittest snapshots).

pub mod app;
pub mod attention;
pub mod board;
pub mod canvas;
pub mod design;
pub mod diff;
pub mod graph;
pub mod highlight;
pub mod markdown;
pub mod providers;
pub mod settings;
pub mod vt;
pub mod worker;
