//! opaline-setup — the one-file installer. Two modes:
//!   no args              → the cpui wizard
//!   --install-to <dir>   → headless install for scripted smoke tests
//!     [--no-shortcuts] [--no-path] [--tools]
//!
//! Build (in order):
//!   cargo build --release -p opaline-cli -p opaline-desktop   (repo root)
//!   cd installer && cargo build --release                     (this file)

mod app;
#[cfg(windows)]
mod browse;
mod install;
#[allow(dead_code)]
#[path = "../../apps/opaline-desktop/src/theme.rs"]
mod theme;
#[allow(dead_code)]
#[path = "../../apps/opaline-desktop/src/widgets.rs"]
mod widgets;

fn main() -> Result<(), cpui::Error> {
    // Headless install for scripted smoke tests:
    //   opaline-setup --install-to <dir> [--no-shortcuts] [--no-path] [--tools]
    if let Some(pos) = std::env::args().position(|a| a == "--install-to") {
        let dir = std::env::args().nth(pos + 1).expect("--install-to <dir>");
        let has = |f: &str| std::env::args().any(|a| a == f);
        let tools = has("--tools");
        let opts = install::Options {
            dir: dir.into(),
            shortcuts: !has("--no-shortcuts"),
            add_to_path: !has("--no-path"),
            tool_browser: tools,
            tool_ffmpeg: tools,
            tool_tensorhive: tools,
        };
        let summary = install::run(&opts, &mut |l| match l {
            install::Log::Step(s) => eprintln!("▸ {s}"),
            install::Log::Ok(s) => eprintln!("  ✓ {s}"),
            install::Log::Warn(s) => eprintln!("  ! {s}"),
            install::Log::Err(s) => eprintln!("  ✗ {s}"),
        });
        std::process::exit(if summary.errors.is_empty() { 0 } else { 1 });
    }
    cpui::run(
        cpui::Options::new("opaline-setup")
            .size(640, 600)
            .min_size(560, 520)
            .themes(theme::light(), theme::dark()),
        app::Installer::new(),
    )
}
