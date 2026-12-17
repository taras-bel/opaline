//! Opaline: native graphical client for OpenCode servers.
//!
//! A port of the OpenCode desktop shell to a self-contained Rust UI stack
//! (egui/eframe) without the upstream Rune framework. The OpenCode server
//! keeps doing the agent work; this binary is the client.

mod app;
mod canvas;
mod design;
mod worker;

use opaline_client::Client;

struct Args {
    server: String,
    directory: Option<String>,
    password: Option<String>,
    /// Headless mode: list sessions and exit (useful for smoke tests).
    probe: bool,
}

fn parse_args() -> Args {
    let mut args = Args {
        server: std::env::var("OPENCODE_SERVER").unwrap_or_else(|_| "http://127.0.0.1:4096".into()),
        directory: std::env::var("OPENCODE_DIRECTORY").ok(),
        password: std::env::var("OPENCODE_PASSWORD").ok(),
        probe: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--server" => {
                if let Some(v) = it.next() {
                    args.server = v;
                }
            }
            "--directory" | "--dir" => args.directory = it.next(),
            "--password" => args.password = it.next(),
            "--probe" => args.probe = true,
            "-h" | "--help" => {
                println!(
                    "opaline [--server URL] [--directory PATH] [--password PW] [--probe]\n\
                     \n\
                     Native GUI for an OpenCode server. Environment defaults:\n\
                     OPENCODE_SERVER, OPENCODE_DIRECTORY, OPENCODE_PASSWORD."
                );
                std::process::exit(0);
            }
            other => {
                eprintln!("unknown argument: {other} (try --help)");
                std::process::exit(2);
            }
        }
    }
    args
}

fn main() {
    let args = parse_args();
    if args.probe {
        match probe(&args) {
            Ok(()) => return,
            Err(e) => {
                eprintln!("probe failed: {e:#}");
                std::process::exit(1);
            }
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([720.0, 480.0])
            .with_title("Opaline"),
        ..Default::default()
    };
    let app = app::App::new(args.server, args.directory, args.password);
    if let Err(e) = eframe::run_native(
        "Opaline",
        options,
        Box::new(move |_cc| Ok(Box::new(app))),
    ) {
        eprintln!("opaline failed: {e}");
        std::process::exit(1);
    }
}

fn probe(args: &Args) -> anyhow::Result<()> {
    let c = Client::new(&args.server, args.password.clone(), args.directory.clone())?;
    let sessions = c.sessions(Some(20))?;
    println!("server {} reachable", args.server);
    println!("{} sessions:", sessions.len());
    for s in sessions {
        println!(
            "  {}  {}{}",
            s.id,
            s.title_or_id(),
            s.directory().map(|d| format!("  [{d}]")).unwrap_or_default()
        );
    }
    Ok(())
}
