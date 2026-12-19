//! Live end-to-end verification: the GUI shell driving the real agent
//! runtime against production inference. No mocks anywhere in this file —
//! the project rule. Scenarios mirror what `opaline verify` does headless,
//! but through the actual interface a user drives: typing, clicking Send,
//! clicking Allow, clicking Stop.
//!
//! Requires OPALINE_API_KEY (Moonshot). Skips silently without it.

use cpui_test::{Harness, Role, Setup};
use opaline_desktop::app::{OpalineApp, ProviderConfig};
use std::time::{Duration, Instant};

fn kimi_config() -> Option<ProviderConfig> {
    let api_key = std::env::var("OPALINE_API_KEY").ok()?;
    Some(ProviderConfig {
        base_url: "https://api.moonshot.ai/v1".into(),
        model: "kimi-k3".into(),
        api_key: Some(api_key),
    })
}

/// Pump frames while real time passes, until the condition holds or the
/// budget runs out. The agent lives on background tokio threads; frames
/// drain its events into the view model.
fn pump_until(harness: &mut Harness<OpalineApp>, budget: Duration, condition: impl Fn(&OpalineApp) -> bool) -> bool {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        harness.frame();
        if condition(&harness.app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    condition(&harness.app)
}


/// Wait for a turn to start and then finish — checking only for the end
/// races the TurnStarted event and can pass vacuously before anything ran.
fn pump_turn(harness: &mut Harness<OpalineApp>, budget: Duration) -> bool {
    let started = pump_until(harness, Duration::from_secs(30), |app| app.is_turn_active());
    if !started {
        return false;
    }
    pump_until(harness, budget, |app| !app.is_turn_active())
}

fn send_message(harness: &mut Harness<OpalineApp>, text: &str) {
    let input = harness.only(Role::MultilineTextInput);
    let center = input.center();
    harness.click_at(center);
    harness.type_text(text);
    harness.click(Role::Button, "Send");
}

#[test]
fn live_write_flow_with_permission_approval() {
    let Some(config) = kimi_config() else {
        eprintln!("OPALINE_API_KEY not set — skipping live test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let root = workspace.path().to_path_buf();
    let app = OpalineApp::new(root.clone(), config);
    let mut harness = Harness::with(Setup::new().size(900, 700), app);
    harness.frame();

    // The runtime must be wired: one frame ran, so the agent driver exists.
    send_message(
        &mut harness,
        "Create a file called answer.txt containing exactly the text: forty-two. Then stop.",
    );

    // The user's message is echoed immediately.
    harness.frame();
    assert!(
        harness.app.debug_items().iter().any(|i| i.starts_with("user: Create a file")),
        "user message in transcript: {:?}",
        harness.app.debug_items()
    );

    // write_file is a Write-risk tool: in ask mode the approval card must
    // appear. Budget covers model latency plus a few tool-less iterations.
    let asked = pump_until(&mut harness, Duration::from_secs(90), |app| {
        app.pending_permission_tool().is_some()
    });
    assert!(asked, "permission card never appeared: {:?}", harness.app.debug_items());
    assert_eq!(harness.app.pending_permission_tool().as_deref(), Some("write_file"));

    // Approve through the real button.
    harness.click(Role::Button, "Allow");

    // The agent finishes: tool done, turn inactive, file on disk for real.
    let finished = pump_until(&mut harness, Duration::from_secs(120), |app| {
        !app.is_turn_active()
            && app.debug_items().iter().any(|i| i.starts_with("tool:write_file:done"))
    });
    assert!(finished, "turn never finished: {:?}", harness.app.debug_items());
    let written = std::fs::read_to_string(root.join("answer.txt")).expect("answer.txt on disk");
    assert!(written.contains("forty-two"), "file content: {written:?}");

    // Tokens were counted — the header's source data.
    let (input, output) = harness.app.usage();
    assert!(input > 0 && output > 0, "usage: {input}/{output}");
}

#[test]
fn live_interruption_stops_the_turn() {
    let Some(config) = kimi_config() else {
        eprintln!("OPALINE_API_KEY not set — skipping live test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let app = OpalineApp::new(workspace.path().to_path_buf(), config);
    let mut harness = Harness::with(Setup::new().size(900, 700), app);
    harness.frame();

    send_message(
        &mut harness,
        "Write a very long detailed essay about the history of computing, at least 3000 words. Do not use any tools, just write.",
    );

    // Wait for streaming to actually start, then interrupt mid-turn.
    let streaming = pump_until(&mut harness, Duration::from_secs(30), |app| app.is_turn_active());
    assert!(streaming, "turn never started");
    std::thread::sleep(Duration::from_millis(1500));
    harness.click(Role::Button, "Stop");

    let interrupted = pump_until(&mut harness, Duration::from_secs(20), |app| {
        app.debug_items().iter().any(|i| i == "system: — прервано —")
    });
    assert!(interrupted, "never interrupted: {:?}", harness.app.debug_items());
    assert!(!harness.app.is_turn_active());
}

#[test]
fn live_steering_reaches_the_agent_mid_turn() {
    let Some(config) = kimi_config() else {
        eprintln!("OPALINE_API_KEY not set — skipping live test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    // Auto mode: writes proceed without approval cards, so the agent chains
    // iterations uninterrupted — steering must land between two of them.
    let app = OpalineApp::new(workspace.path().to_path_buf(), config)
        .with_mode(opaline_core::PermissionMode::Auto);
    let mut harness = Harness::with(Setup::new().size(900, 700), app);
    harness.frame();

    send_message(
        &mut harness,
        "Using the write_file tool, create ten files named n1.txt through n10.txt,          each containing its own number. IMPORTANT: one write_file call per message,          never batch them, and no other tools.",
    );
    let streaming = pump_until(&mut harness, Duration::from_secs(30), |app| {
        app.debug_items().iter().any(|i| i.starts_with("tool:write_file"))
    });
    assert!(streaming, "tool iterations never started: {:?}", harness.app.debug_items());

    // Mid-turn input — the steering path, sent through the same input box.
    send_message(&mut harness, "STEERING-MARKER: make n7.txt contain the word seven instead");

    // The runtime reports the injection — mechanically verifiable in the
    // transcript regardless of what the model does with it.
    let injected = pump_until(&mut harness, Duration::from_secs(60), |app| {
        app.debug_items().iter().any(|i| i.contains("steering: STEERING-MARKER"))
    });
    assert!(injected, "steering never injected: {:?}", harness.app.debug_items());

    // And the turn still completes normally.
    let finished = pump_until(&mut harness, Duration::from_secs(180), |app| !app.is_turn_active());
    assert!(finished, "turn never finished after steering");
}

#[test]
fn live_sessions_switch_and_resume_history() {
    let Some(config) = kimi_config() else {
        eprintln!("OPALINE_API_KEY not set — skipping live test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let app = OpalineApp::new(workspace.path().to_path_buf(), config);
    let mut harness = Harness::with(Setup::new().size(900, 700), app);
    harness.frame();

    // Session A: a distinctive short message. No tools needed — a plain
    // exchange is enough to persist history.
    send_message(&mut harness, "ALPHA-MARKER-111. Reply with just the word alpha.");
    assert!(pump_turn(&mut harness, Duration::from_secs(90)), "turn A never finished");

    // New session: the transcript swaps to the empty-session state.
    harness.click(Role::Button, "+ Новая сессия");
    harness.frame();
    assert!(
        harness.app.debug_items().iter().any(|i| i.contains("пусто, начните диалог")),
        "new session transcript: {:?}",
        harness.app.debug_items()
    );

    // Session B: a different distinctive message.
    send_message(&mut harness, "BRAVO-MARKER-222. Reply with just the word bravo.");
    assert!(pump_turn(&mut harness, Duration::from_secs(90)), "turn B never finished");

    // Switch back: clicking session A in the sidebar rebuilds its transcript
    // from SQLite. The button label is the first user message preview.
    let found = harness.find(Role::Button, "ALPHA-MARKER-111. Reply with just the word alpha.");
    assert!(found.is_some(), "session A not in sidebar");
    harness.click(Role::Button, "ALPHA-MARKER-111. Reply with just the word alpha.");
    harness.frame();
    let items = harness.app.debug_items();
    assert!(
        items.iter().any(|i| i.contains("user: ALPHA-MARKER-111")),
        "session A transcript not restored: {items:?}"
    );
    assert!(
        items.iter().any(|i| i.contains("история восстановлена")),
        "no rebuild marker: {items:?}"
    );
    assert!(
        !items.iter().any(|i| i.contains("BRAVO-MARKER")),
        "session B leaked into session A: {items:?}"
    );
}
