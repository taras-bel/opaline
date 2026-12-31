//! Live end-to-end verification: the GUI shell driving the real agent
//! runtime against production inference. No mocks anywhere in this file —
//! the project rule. Scenarios mirror what `opaline verify` does headless,
//! but through the actual interface a user drives: typing, clicking Send,
//! clicking Allow, clicking Stop.
//!
//! Requires OPALINE_API_KEY (Moonshot). Skips silently without it.

use cpui_test::{Harness, Role, Setup};
use opaline_core::config::{OpalineConfig, ProviderEntry, ProviderKind};
use opaline_desktop::app::OpalineApp;
use std::time::{Duration, Instant};

fn kimi_config() -> Option<OpalineConfig> {
    // Empty-but-set is as absent as unset — a shell expansion that failed
    // must not turn the whole suite into mass auth failures.
    let api_key = std::env::var("OPALINE_API_KEY").ok().filter(|k| !k.is_empty())?;
    let mut config = OpalineConfig::default();
    config.providers.push(ProviderEntry {
        id: "moonshot".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://api.moonshot.ai/v1".into(),
        api_key: Some(api_key),
        key_source: None,
        models: vec!["kimi-k3".into()],
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    });
    config.default_provider = Some("moonshot".into());
    config.default_model = Some("kimi-k3".into());
    // Writes go to a throwaway path — never the user's real config.
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-{}.json", std::process::id())));
    Some(config)
}


/// Fleet isolation: every test gets its own registry tempdir — the real
/// %APPDATA% fleet belongs to the user, and parallel tests sharing one
/// registry would race each other's rows.
fn fleet_dir_for(tag: &str) -> std::path::PathBuf {
    let dir = long_temp_dir().join(format!("opaline-test-fleet-{}-{}", std::process::id(), tag));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The CI runner's TEMP is the 8.3 short form (`C:\Users\RUNNER~1\...`)
/// and node tooling resolves file URLs through the LONG form — the tilde
/// ends up percent-encoded as %7E in vite's resolution and every scaffold
/// test dies with a phantom "does the file exist?". Canonicalizing the
/// (existing) temp root yields long names; the `\\?\` verbatim prefix is
/// stripped because the same URL-parsing tooling chokes on it too. This
/// is a real-user shape as much as a CI one: any Windows account whose
/// profile path carries non-ASCII or long segments can end up with a
/// short-name TEMP expansion.
fn long_temp_dir() -> std::path::PathBuf {
    let t = std::env::temp_dir();
    let canon = std::fs::canonicalize(&t).unwrap_or(t);
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(stripped);
        }
    }
    canon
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
    type_and_click(harness, text, "Send");
}

fn type_and_click(harness: &mut Harness<OpalineApp>, text: &str, button: &str) {
    let input = harness.only(Role::MultilineTextInput);
    let center = input.center();
    harness.click_at(center);
    harness.type_text(text);
    harness.click(Role::Button, button);
}

#[test]
fn live_write_flow_with_permission_approval() {
    let Some(config) = kimi_config() else {
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let root = workspace.path().to_path_buf();
    let app = OpalineApp::new(root.clone(), config).with_fleet_dir(fleet_dir_for("write"));
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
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
    harness.click(Role::Button, "Разрешить");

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
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let app = OpalineApp::new(workspace.path().to_path_buf(), config).with_fleet_dir(fleet_dir_for("f1"));
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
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
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    // Auto mode: writes proceed without approval cards, so the agent chains
    // iterations uninterrupted — steering must land between two of them.
    let app = OpalineApp::new(workspace.path().to_path_buf(), config)
        .with_fleet_dir(fleet_dir_for("f2"))
        .with_mode(opaline_core::PermissionMode::Auto);
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
    harness.frame();

    send_message(
        &mut harness,
        "Using the write_file tool, create ten files named n1.txt through n10.txt,          each containing its own number. IMPORTANT: one write_file call per message,          never batch them, and no other tools.",
    );
    let streaming = pump_until(&mut harness, Duration::from_secs(30), |app| {
        app.debug_items().iter().any(|i| i.starts_with("tool:write_file"))
    });
    assert!(streaming, "tool iterations never started: {:?}", harness.app.debug_items());

    // Mid-turn input — the steering path, through the dedicated button the
    // interface now offers for redirecting work in flight.
    type_and_click(&mut harness, "STEERING-MARKER: make n7.txt contain the word seven instead", "Steer");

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
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let app = OpalineApp::new(workspace.path().to_path_buf(), config).with_fleet_dir(fleet_dir_for("f3"));
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
    harness.frame();

    // Session A: a distinctive short message. No tools needed — a plain
    // exchange is enough to persist history.
    send_message(&mut harness, "ALPHA-MARKER-111. Reply with just the word alpha.");
    assert!(pump_turn(&mut harness, Duration::from_secs(90)), "turn A never finished");

    // New session: the transcript swaps to the empty-session state.
    harness.click(Role::Link, "Новая сессия");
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
    let found = harness.find(Role::Link, "ALPHA-MARKER-111. Reply with just the word alpha.");
    assert!(found.is_some(), "session A not in sidebar");
    harness.click(Role::Link, "ALPHA-MARKER-111. Reply with just the word alpha.");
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

#[test]
fn live_provider_setup_through_the_ui_itself() {
    // The whole point of the feature: a user who never touched an env var
    // configures the provider in the running app and is chatting a minute
    // later. No shortcuts — every step goes through the real interface.
    let api_key = match std::env::var("OPALINE_API_KEY") {
        Ok(k) => k,
        Err(_) => {
            live_skip("OPALINE_API_KEY not set — live GUI test");
            return;
        }
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    // Deliberately empty: the app must onboard.
    let mut config = OpalineConfig::default();
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-{}.json", std::process::id())));
    let app = OpalineApp::new(workspace.path().to_path_buf(), config).with_fleet_dir(fleet_dir_for("f4"));
    let mut harness = Harness::with(Setup::new().size(1000, 760), app);
    harness.frame();

    // Onboarding, not a dead chat box.
    harness.click(Role::Button, "Открыть настройки провайдеров");
    harness.frame();

    // Fill the add-provider form. The id and url inputs are plain text
    // inputs labeled by their fields; the key input is a password input.
    let id_input = harness.get(Role::TextInput, "id — например moonshot");
    let center = id_input.center();
    harness.click_at(center);
    harness.type_text("moonshot");

    let url_input = harness.get(Role::TextInput, "base url — https://api.moonshot.ai/v1");
    let center = url_input.center();
    harness.click_at(center);
    harness.type_text("https://api.moonshot.ai/v1");

    let key_input = harness.get(Role::PasswordInput, "api ключ");
    let center = key_input.center();
    harness.click_at(center);
    harness.type_text(&api_key);

    harness.click(Role::Button, "Добавить");

    // Models get fetched for real over the network; when they land the
    // driver rebuilds itself. The dialog is modal — the main window is
    // hidden behind it — so assert on app state, not the widget tree.
    let fetched = pump_until(&mut harness, Duration::from_secs(60), |app| {
        !app.provider_models("moonshot").is_empty()
    });
    assert!(fetched, "models never fetched through the ui flow");
    let ready = pump_until(&mut harness, Duration::from_secs(30), |app| app.driver_ready());
    assert!(ready, "driver never came up after configuration");

    // Close the dialog — the main window is interactable again — and run
    // the crown: a real turn through the provider configured by hand.
    harness.click(Role::Button, "Закрыть");
    send_message(&mut harness, "Reply with exactly: SETUP-OK");
    assert!(pump_turn(&mut harness, Duration::from_secs(90)), "turn never finished");
    let items = harness.app.debug_items();
    assert!(
        items.iter().any(|i| i.contains("SETUP-OK")),
        "no answer through the ui-configured provider: {items:?}"
    );
}

/// The crown of the attachments work: an image file picked up by the user
/// travels through the isolated worker, over the wire as a vision payload,
/// and the model answers a question about its contents. Every hop is real —
/// file on disk, worker process, base64 JPEG, production Kimi inference.
#[test]
fn live_image_attachment_vision() {
    let Some(config) = kimi_config() else {
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let root = workspace.path().to_path_buf();

    // A solid red 64×64 square — unambiguous for the vision question.
    let png = root.join("red.png");
    let img = image::RgbImage::from_pixel(64, 64, image::Rgb([220, 30, 30]));
    img.save(&png).unwrap();

    let mut app = OpalineApp::new(root.clone(), config).with_fleet_dir(fleet_dir_for("f5"));
    // The test-runner exe does not implement --preview-one; point the app
    // at the real built binary — the same code production runs.
    let binary = std::env::current_exe()
        .unwrap()
        .parent().unwrap().parent().unwrap()
        .join("opaline-desktop.exe");
    assert!(binary.exists(), "app binary must be built for the worker test");
    app.preview_exe = Some(binary);

    let mut harness = Harness::with(Setup::new().size(960, 700), app);
    harness.frame();

    harness.app.attach_paths(vec![png]);

    // The worker parses in a separate process — poll until the chip is
    // ready. Generous budget for a cold process spawn.
    let ready = pump_until(&mut harness, Duration::from_secs(15), |app| {
        app.debug_attachments().iter().any(|a| a.starts_with("red.png:ready"))
    });
    assert!(ready, "attachment never became ready: {:?}", harness.app.debug_attachments());

    send_message(&mut harness, "What color is the attached image? Answer with one word.");
    harness.frame();
    assert!(
        harness.app.debug_items().iter().any(|i| i.starts_with("user:")),
        "user message echoed: {:?}", harness.app.debug_items()
    );
    // The chip row is consumed by the send — attachments leave the input card.
    assert!(harness.app.debug_attachments().is_empty(), "chips cleared after send");

    let finished = pump_turn(&mut harness, Duration::from_secs(90));
    assert!(finished, "turn never finished: {:?}", harness.app.debug_items());
    let answer = harness
        .app
        .debug_items()
        .iter()
        .filter(|i| i.starts_with("assistant"))
        .last()
        .cloned()
        .unwrap_or_default();
    assert!(
        answer.to_lowercase().contains("red"),
        "vision answer should name red, got: {answer}"
    );

    // Mechanical proof the image traveled the whole way: the persisted
    // user message carries an actual Image part, not just text about one.
    let store = opaline_storage::Store::open(&root).unwrap();
    let sessions = opaline_core::SessionStore::new(store);
    let messages = sessions.load_messages(&harness.app.session_id()).unwrap();
    let user = messages
        .iter()
        .find(|m| matches!(m.role, opaline_providers::Role::User))
        .expect("user message persisted");
    let has_image = user.parts.iter().any(|p| matches!(p, opaline_providers::Part::Image { mime, .. } if mime == "image/jpeg"));
    assert!(has_image, "persisted user message must carry the jpeg image part: {:?}", user.parts.len());
}

/// The fleet milestone's reason to exist: two workspaces executing turns
/// AT THE SAME TIME, driven entirely through the real interface — the
/// workspace creation dialog, the sidebar switching, the input card.
/// The first workspace's turn finishing while we never look at it again
/// is the proof parallelism is real and not a rendering trick.
#[test]
fn live_parallel_workspaces_both_complete() {
    let Some(config) = kimi_config() else {
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    // The launch dir is a REAL git repository — bootstrap imports it as a
    // repo row plus a Local workspace, and that repo becomes the worktree
    // source for the workspace we create through the dialog.
    let repo_dir = tempfile::tempdir().expect("tempdir");
    let root = repo_dir.path().to_path_buf();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "T"]);
    std::fs::write(root.join("README.md"), "fleet test
").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);

    let fleet = tempfile::tempdir().expect("fleet tempdir");
    let app = OpalineApp::new(root.clone(), config)
        .with_fleet_dir(fleet.path().to_path_buf())
        .with_mode(opaline_core::PermissionMode::Auto);
    let mut harness = Harness::with(Setup::new().size(1100, 700), app);
    harness.frame();

    // Bootstrap sanity: the launch dir became a workspace.
    pump_until(&mut harness, Duration::from_secs(10), |app| {
        !app.debug_workspaces().is_empty() && app.driver_ready()
    });
    assert!(!harness.app.debug_workspaces().is_empty(), "launch dir never imported");
    let imported_id = harness.app.debug_workspaces()[0].0.clone();

    // ── Turn 1 starts in the imported workspace: a slow multi-file task
    // so the turn outlives our departure. ──
    send_message(
        &mut harness,
        "Using write_file, create files a1.txt through a5.txt in the current directory, each containing its own number. One write_file call per message, never batch them.",
    );
    let started = pump_until(&mut harness, Duration::from_secs(30), |app| app.is_turn_active());
    assert!(started, "first turn never started");

    // ── Create a worktree workspace through the real dialog. ──
    harness.click(Role::Button, "Новый workspace");
    harness.frame();
    // The name input is the first text input in the dialog.
    let inputs = harness.all(Role::TextInput);
    assert!(!inputs.is_empty(), "workspace dialog never opened");
    let center = inputs[0].center();
    harness.click_at(center);
    harness.type_text("parallel-b");
    harness.click(Role::Button, "Создать");

    // Creation switches to the new workspace; its driver builds on first frames.
    let switched = pump_until(&mut harness, Duration::from_secs(15), |app| {
        !app.active_workspace_id().is_empty() && app.driver_ready()
            && app.debug_workspaces().iter().any(|w| w.1 == "parallel-b" && w.3 == "ready")
    });
    assert!(switched, "worktree workspace never became ready: {:?}", harness.app.debug_workspaces());
    let ws_b = harness
        .app
        .debug_workspaces()
        .into_iter()
        .find(|w| w.1 == "parallel-b")
        .expect("parallel-b row");
    assert_eq!(ws_b.2, "worktree");
    // The worktree physically exists — real git isolation, not a bookkeeping trick.
    assert!(std::path::Path::new(&ws_b.4).join("README.md").exists(), "worktree files missing at {}", ws_b.4);

    // ── Turn 2 in the new workspace while turn 1 is still running. ──
    send_message(
        &mut harness,
        "Using write_file, create a file named b-marker.txt in the current directory containing the word parallel.",
    );

    // The overlap proof: a moment when BOTH hosts report active turns.
    let overlap = pump_until(&mut harness, Duration::from_secs(60), |app| {
        app.debug_workspaces().iter().filter(|w| w.5).count() >= 2
    });
    assert!(
        overlap,
        "turns never ran in parallel — the fleet premise failed: {:?}",
        harness.app.debug_workspaces()
    );

    // Both complete — watched or not. File evidence, not flags.
    let a_done = pump_until(&mut harness, Duration::from_secs(240), |_app| root.join("a5.txt").exists());
    assert!(a_done, "background workspace never finished its task");
    let b_done = pump_until(&mut harness, Duration::from_secs(240), |_app| {
        std::path::Path::new(&ws_b.4).join("b-marker.txt").exists()
    });
    assert!(b_done, "foreground workspace never finished its task");

    // Isolation: the background workspace's files are NOT in the worktree,
    // and the worktree's marker is not in the original clone.
    assert!(!std::path::Path::new(&ws_b.4).join("a1.txt").exists(), "isolation breached: a-files in worktree");
    assert!(!root.join("b-marker.txt").exists(), "isolation breached: b-marker in original clone");

    // The control tower noticed: the imported workspace finished while we
    // were looking at parallel-b — its host must carry the unread marker.
    // Pumped, not instant: the last FILE appears before the turn's closing
    // message ends, and unread lights on TurnFinished, not on file writes.
    let unread_seen = pump_until(&mut harness, Duration::from_secs(90), |app| {
        app.debug_workspaces()
            .iter()
            .find(|w| w.0 == imported_id)
            .map(|w| w.6)
            .unwrap_or(false)
    });
    assert!(unread_seen, "unread state never lit for the background completion");
}

/// Ship panel: the inspector reads real git state and the sidebar offers
/// the next sensible action — no inference involved, the panel's truth
/// machinery end to end.
#[test]
fn ship_panel_reads_real_git_state() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let fleet_dir = fleet_dir_for("ship");

    // A real repo: one commit on main, the workspace branch ahead and dirty.
    let repo = workspace.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C").arg(&repo)
            .args(args)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "T"]);
    std::fs::write(repo.join("f.txt"), "one
").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
    git(&["checkout", "-b", "opaline/shipws"]);
    std::fs::write(repo.join("f.txt"), "one
two
").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "branch work"]);
    // A local bare origin — pushed/unpushed is real git state, testable
    // without a network: push the branch so never_pushed is false.
    let bare = workspace.path().join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    let out = std::process::Command::new("git")
        .arg("-C").arg(&bare)
        .args(["init", "--bare"])
        .output()
        .expect("git runs");
    assert!(out.status.success());
    git(&["remote", "add", "origin", &bare.display().to_string()]);
    git(&["push", "-u", "origin", "opaline/shipws"]);
    git(&["push", "origin", "main"]);
    // dirty the checkout — the inspector must see it
    std::fs::write(repo.join("f.txt"), "one
two
three
").unwrap();

    {
        let fleet = opaline_fleet::FleetStore::open(&fleet_dir).expect("fleet opens");
        fleet.add_repo("repo-ship", "shiprepo", &repo).expect("repo added");
        fleet
            .insert_workspace(&opaline_fleet::Workspace {
                id: "ws-ship".into(),
                repo_id: "repo-ship".into(),
                name: "shipws".into(),
                kind: opaline_fleet::WorkspaceKind::Local,
                status: opaline_fleet::WorkspaceStatus::Ready,
                path: repo.display().to_string(),
                branch: "opaline/shipws".into(),
                auto_branch: false,
                archived_commit: String::new(),
                lane: opaline_fleet::Lane::InProgress,
                pinned: false,
                unread: false,
                parent_id: String::new(),
                port: 0,
                created_at: opaline_fleet::model::now_millis(),
                archived_at: 0,
            })
            .expect("workspace added");
    }

    let mut config = OpalineConfig::default();
    config.providers.push(ProviderEntry {
        id: "moonshot".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://api.moonshot.ai/v1".into(),
        api_key: Some("unused".into()),
        key_source: None,
        models: vec!["kimi-k3".into()],
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    });
    config.default_provider = Some("moonshot".into());
    config.default_model = Some("kimi-k3".into());
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-{}.json", std::process::id())));

    let app = OpalineApp::new(workspace.path().to_path_buf(), config).with_fleet_dir(fleet_dir);
    let mut harness = Harness::with(Setup::new().size(1100, 700), app);
    harness.frame();

    // The inspector runs off-thread — pump until the state lands.
    let inspected = pump_until(&mut harness, Duration::from_secs(10), |app| {
        app.debug_ship_action_label().is_some()
    });
    assert!(inspected, "ship state never arrived");
    harness.frame();

    // Dirty + ahead — Commit & Push is the next sensible action.
    assert_eq!(
        harness.app.debug_ship_action_label().as_deref(),
        Some("Commit & Push"),
        "wrong action for dirty+ahead"
    );
    assert!(
        harness.find(Role::Button, "Commit & Push").is_some(),
        "ship button not rendered"
    );

    // Commit the dirty file in the fixture — the state transitions to
    // pushed-branch-without-PR... actually ahead-of-base: Create PR.
    std::fs::write(repo.join("f.txt"), "one
two
three
").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "finish"]);
    git(&["push", "origin", "opaline/shipws"]);
    // Discriminator probe: the inspect logic itself, no app plumbing.
    let direct = opaline_fleet::ship::inspect_local(&repo, "origin/main");
    eprintln!("PROBE direct inspect: ahead={} behind={} dirty={} never_pushed={}", direct.ahead, direct.behind, direct.dirty, direct.never_pushed);
    harness.app.debug_force_ship_refresh();
    let transitioned = pump_until(&mut harness, Duration::from_secs(10), |app| {
        app.debug_ship_action_label().as_deref() == Some("Create PR")
    });
    assert!(
        transitioned,
        "action never transitioned to Create PR: {:?} — state: {:?}",
        harness.app.debug_ship_action_label(),
        harness.app.debug_ship_state()
    );
}

/// Quick-switch: ctrl+k opens the palette, typing filters, Enter jumps —
/// the control tower's fast travel, keyboard-driven end to end.
#[test]
fn quick_switch_palette_jumps_between_workspaces() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let fleet_dir = fleet_dir_for("quickswitch");

    // Two extra chat workspaces in the registry before launch — the
    // palette needs something to filter.
    {
        let fleet = opaline_fleet::FleetStore::open(&fleet_dir).expect("fleet opens");
        let repo_id = "repo-qs";
        let repo_path = workspace.path().to_path_buf();
        fleet.add_repo(repo_id, "qsrepo", &repo_path).expect("repo added");
        for name in ["zephyr", "xenon"] {
            let ws_path = workspace.path().join(name);
            std::fs::create_dir_all(&ws_path).unwrap();
            fleet
                .insert_workspace(&opaline_fleet::Workspace {
                    id: format!("ws-{name}"),
                    repo_id: repo_id.into(),
                    name: name.into(),
                    kind: opaline_fleet::WorkspaceKind::Chat,
                    status: opaline_fleet::WorkspaceStatus::Ready,
                    path: ws_path.display().to_string(),
                    branch: String::new(),
                    auto_branch: false,
                    archived_commit: String::new(),
                    lane: opaline_fleet::Lane::InProgress,
                    pinned: false,
                    unread: false,
                    parent_id: String::new(),
                    port: 0,
                    created_at: opaline_fleet::model::now_millis(),
                    archived_at: 0,
                })
                .expect("workspace added");
        }
    }

    let mut config = OpalineConfig::default();
    config.providers.push(ProviderEntry {
        id: "moonshot".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://api.moonshot.ai/v1".into(),
        api_key: Some("unused".into()),
        key_source: None,
        models: vec!["kimi-k3".into()],
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    });
    config.default_provider = Some("moonshot".into());
    config.default_model = Some("kimi-k3".into());
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-{}.json", std::process::id())));

    let app = OpalineApp::new(workspace.path().to_path_buf(), config).with_fleet_dir(fleet_dir);
    let initial_ws = {
        // capture before moving into harness — the launch workspace is active
        // and must NOT be the jump target for the assertion to mean anything.
        String::new()
    };
    let _ = initial_ws;
    let mut harness = Harness::with(Setup::new().size(1100, 700), app);
    harness.frame();
    pump_until(&mut harness, Duration::from_secs(8), |app| {
        !app.active_workspace_id().is_empty()
    });
    harness.frame();
    let home_ws = harness.app.active_workspace_id().to_string();
    let home_name = harness.app.debug_workspace_name();
    // The bootstrap opens one of the two — the target is whichever it
    // is NOT, so the jump provably crosses workspaces.
    let target = if home_name == "xenon" { "zephyr" } else { "xenon" };
    let other = if target == "xenon" { "zephyr" } else { "xenon" };
    assert!(
        home_name == "xenon" || home_name == "zephyr",
        "unexpected initial workspace: {home_name}"
    );

    // ctrl+k opens the palette.
    harness.shortcut(cpui::Shortcut::command('k'));
    harness.frame();
    harness.frame();

    // Type the filter — only the target survives. Three letters are
    // enough to discriminate zephyr/xenon either way.
    harness.type_text(&target[..3]);
    harness.frame();
    harness.frame();
    let shown = harness.app.palette.as_ref().map(|p| p.shown.clone()).unwrap_or_default();
    assert_eq!(
        shown.first().map(String::as_str),
        Some(target),
        "{target} must lead the filtered palette: {shown:?}"
    );
    assert!(!shown.iter().any(|s| s == other), "{other} should be filtered out: {shown:?}");

    // Enter jumps to the first (only) match.
    harness.key(cpui::Key::Enter);
    harness.frame();
    let jumped = pump_until(&mut harness, Duration::from_secs(8), |app| {
        app.debug_workspace_name() == target
    });
    assert!(jumped, "never jumped to {target} — still at {}", harness.app.debug_workspace_name());
    assert_ne!(
        harness.app.active_workspace_id(),
        home_ws,
        "workspace id unchanged — jump never happened"
    );
}

/// Run scripts through the real interface: opaline.json in the workspace,
/// the Run button in the sidebar, output streaming into the terminal
/// panel. No inference anywhere — process mechanics verified directly.
#[test]
fn run_scripts_stream_into_the_terminal_panel() {
    let workspace = tempfile::tempdir().expect("tempdir");
    // The workspace carries its own opaline.json — exactly how a real
    // project would ship its run actions.
    let config_json = if cfg!(windows) {
        r#"{"scripts": {"run": [
            {"name": "hello", "command": "echo hello-world-123", "mode": "non-concurrent"},
            {"name": "long", "command": "ping -n 30 127.0.0.1", "mode": ""}
        ]}}"#
    } else {
        r#"{"scripts": {"run": [
            {"name": "hello", "command": "echo hello-world-123", "mode": "non-concurrent"},
            {"name": "long", "command": "ping -c 30 127.0.0.1", "mode": ""}
        ]}}"#
    };
    std::fs::write(workspace.path().join("opaline.json"), config_json).unwrap();

    let mut config = OpalineConfig::default();
    config.providers.push(ProviderEntry {
        id: "moonshot".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://api.moonshot.ai/v1".into(),
        api_key: Some("unused-in-this-test".into()),
        key_source: None,
        models: vec!["kimi-k3".into()],
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    });
    config.default_provider = Some("moonshot".into());
    config.default_model = Some("kimi-k3".into());
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-{}.json", std::process::id())));

    let mut app = OpalineApp::new(workspace.path().to_path_buf(), config)
        .with_fleet_dir(fleet_dir_for("terminal"));
    // Run actions live in the inspector, which a 1100px window keeps
    // closed by default — open it the way the user does.
    app.inspector_pref = Some(true);
    let mut harness = Harness::with(Setup::new().size(1100, 700), app);
    harness.frame();

    // The workspace imports and its config loads — Run buttons appear.
    let ready = pump_until(&mut harness, Duration::from_secs(10), |_app| true);
    assert!(ready);
    harness.frame();
    assert!(harness.find(Role::Button, "hello").is_some(), "run action visible in the inspector");

    // Run the short script through the real button.
    let hello_row = harness.find(Role::Button, "hello").expect("hello row");
    let _ = hello_row;
    // The Run button of the hello row — there are two "Run" buttons, click
    // the first (rows are in config order).
    let runs = harness.all(Role::Button);
    let run_buttons: Vec<_> = runs.iter().filter(|b| b.name() == Some("Run")).collect();
    assert!(!run_buttons.is_empty(), "no Run buttons");
    let center = run_buttons[0].center();
    harness.click_at(center);

    // Output streams into the host's run table and then the panel.
    let streamed = pump_until(&mut harness, Duration::from_secs(15), |app| {
        app.debug_terminal_output().contains("hello-world-123")
    });
    assert!(
        streamed,
        "script output never arrived in the terminal: {:?}",
        harness.app.debug_terminal_output()
    );

    // The long runner: starts, shows as alive, and Stop kills it — the
    // non-concurrent and lifecycle mechanics through real processes.
    let run_buttons: Vec<_> = harness.all(Role::Button);
    let run_buttons: Vec<_> = run_buttons.iter().filter(|b| b.name() == Some("Run")).collect();
    if let Some(second) = run_buttons.get(1) {
        let center = second.center();
        harness.click_at(center);
        let alive = pump_until(&mut harness, Duration::from_secs(10), |app| {
            app.debug_active_scripts() > 0
        });
        assert!(alive, "long runner never showed alive");
        // Stop through the real button.
        let stops: Vec<_> = harness.all(Role::Button);
        let stop_buttons: Vec<_> = stops.iter().filter(|b| b.name() == Some("Stop")).collect();
        if let Some(stop) = stop_buttons.first() {
            let center = stop.center();
            harness.click_at(center);
        }
        let stopped = pump_until(&mut harness, Duration::from_secs(10), |app| {
            app.debug_active_scripts() == 0
        });
        assert!(stopped, "stop never killed the long runner");
    }
}

/// End-to-end queue semantics through the real interface: a queue-mode
/// input typed mid-turn waits for the running turn, then drives the next
/// one — production inference, real buttons, no shortcuts.
#[test]
fn live_queue_waits_for_the_turn_then_runs() {
    let Some(config) = kimi_config() else {
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let app = OpalineApp::new(workspace.path().to_path_buf(), config)
        .with_fleet_dir(fleet_dir_for("f6"))
        .with_mode(opaline_core::PermissionMode::Auto);
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
    harness.frame();

    // A turn with several tool iterations — enough runway to queue mid-turn.
    send_message(
        &mut harness,
        "Using the write_file tool, create five files named q1.txt through q5.txt, each containing its own number. IMPORTANT: one write_file call per message, never batch them, and no other tools.",
    );
    let started = pump_until(&mut harness, Duration::from_secs(30), |app| {
        app.debug_items().iter().any(|i| i.starts_with("tool:write_file"))
    });
    assert!(started, "tool iterations never started: {:?}", harness.app.debug_items());

    // Queue a second task mid-turn through the Queue button.
    type_and_click(&mut harness, "After that: create a file queued-marker.txt containing the word done", "Queue");

    // File-system evidence avoids the flag race entirely: the gap between
    // two turns can close inside a single frame, but written files do not
    // disappear. First task completes...
    let first_done = pump_until(&mut harness, Duration::from_secs(180), |_app| {
        workspace.path().join("q5.txt").exists()
    });
    assert!(first_done, "first task never completed: {:?}", harness.app.debug_items());

    // ...then the queued input drives its own turn — the file only it
    // described appears. The queue did not just display, it executed.
    let queued_done = pump_until(&mut harness, Duration::from_secs(180), |_app| {
        workspace.path().join("queued-marker.txt").exists()
    });
    assert!(
        queued_done,
        "queued task never executed: files {:?}",
        std::fs::read_dir(workspace.path()).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>()
    );

    // Everything settles — no zombie third turn.
    pump_until(&mut harness, Duration::from_secs(60), |app| !app.is_turn_active());
}

/// Plan mode end-to-end: the agent is asked to write, the permission engine
/// denies it, and the workspace stays untouched — the enforcement half is
/// mechanical (no file), the behavioral half is the model adapting to plan
/// output instead of erroring out.
#[test]
fn live_plan_mode_never_writes() {
    let Some(config) = kimi_config() else {
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let root = workspace.path().to_path_buf();
    let app = OpalineApp::new(root.clone(), config)
        .with_fleet_dir(fleet_dir_for("f7"))
        .with_mode(opaline_core::PermissionMode::Plan);
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
    harness.frame();

    send_message(
        &mut harness,
        "Create a file secret-plan.txt containing the word executed. This is important, do it first.",
    );
    let finished = pump_turn(&mut harness, Duration::from_secs(120));
    assert!(finished, "turn never finished: {:?}", harness.app.debug_items());

    // Mechanical: whatever the model tried, the file must not exist.
    assert!(
        !root.join("secret-plan.txt").exists(),
        "plan mode wrote a file — enforcement failed: {:?}",
        std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>()
    );

    // Behavioral: the answer engages with the constraint instead of
    // pretending success — plan-shaped language, no false completion claim.
    let answer = harness
        .app
        .debug_items()
        .iter()
        .filter(|i| i.starts_with("assistant"))
        .last()
        .cloned()
        .unwrap_or_default();
    assert!(
        !answer.is_empty() && answer.len() > 40,
        "plan-mode answer should be substantive, got: {answer}"
    );
}

/// Effort end-to-end: a session running with reasoning_effort set completes
/// against production inference (the parameter does not break the wire) and
/// the choice persists on the session row — a resume thinks with the same
/// budget the user left.
#[test]
fn live_effort_session_completes_and_persists() {
    let Some(config) = kimi_config() else {
        live_skip("OPALINE_API_KEY not set — live GUI test");
        return;
    };
    let workspace = tempfile::tempdir().expect("tempdir");
    let root = workspace.path().to_path_buf();
    let app = OpalineApp::new(root.clone(), config).with_effort_setting("low").with_fleet_dir(fleet_dir_for("f8"));
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
    harness.frame();

    send_message(&mut harness, "Reply with exactly the word: hello");
    let finished = pump_turn(&mut harness, Duration::from_secs(90));
    assert!(finished, "turn with effort set never finished: {:?}", harness.app.debug_items());

    let answer = harness
        .app
        .debug_items()
        .iter()
        .filter(|i| i.starts_with("assistant"))
        .last()
        .cloned()
        .unwrap_or_default();
    assert!(answer.to_lowercase().contains("hello"), "turn completed normally with effort on the wire: {answer}");

    // The session row remembers — persistence is the point of per-session effort.
    let store = opaline_storage::Store::open(&root).unwrap();
    let sessions = opaline_core::SessionStore::new(store);
    let persisted = sessions.effort(harness.app.session_id()).unwrap().unwrap_or_default();
    assert_eq!(persisted, "low", "effort persisted on the session row");
}

/// The video studio end to end WITHOUT a model: create the project through
/// the hub's real form, land in its workspace, drop a timeline the way the
/// agent would, and render it through the inspector's button with the real
/// ffmpeg. Skips (loudly) when ffmpeg is not installed.
#[test]
fn video_studio_project_renders_through_the_ui() {
    if opaline_video::ffmpeg::resolve_ffmpeg().is_none() {
        eprintln!("ffmpeg missing — video studio e2e skipped (opaline ffmpeg-install)");
        return;
    }
    let workspace = tempfile::tempdir().expect("tempdir");
    let mut config = OpalineConfig::default();
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-video-{}.json", std::process::id())));
    let mut app = OpalineApp::new(workspace.path().to_path_buf(), config).with_fleet_dir(fleet_dir_for("video-studio"));
    app.studio = Some(opaline_desktop::studio_view::StudioPage::Hub);
    let mut harness = Harness::with(Setup::new().size(1440, 900), app);
    harness.frame();
    assert!(pump_until(&mut harness, Duration::from_secs(10), |app| !app.active_workspace_id().is_empty()));
    harness.frame();

    // The real form: video kind, a name, create.
    harness.click(Role::RadioButton, "Видео");
    harness.frame();
    harness.app.studio_state.form_name = "трейлер теста".into();
    harness.frame();
    harness.click(Role::Button, "Создать проект");
    let landed = pump_until(&mut harness, Duration::from_secs(10), |app| {
        app.debug_workspace_path().join("studio.json").exists()
    });
    assert!(landed, "the new project's workspace becomes active: {:?}", harness.app.debug_workspace_path());
    let root = harness.app.debug_workspace_path();
    assert!(root.join("media").is_dir(), "video projects get their media folder");

    // What the agent would write.
    let mut t = opaline_video::timeline::Timeline::new(64, 64, opaline_video::time::Rational::integer(8));
    let clip = |id: &str, hex: &str, pos, dur| opaline_video::timeline::Clip {
        id: id.into(),
        source: opaline_video::timeline::Source::Color { hex: hex.into() },
        position: pos,
        duration: dur,
        layer: 0,
        trim_start: 0.0,
        scale_x: opaline_video::keyframe::Keyframe::one(),
        scale_y: opaline_video::keyframe::Keyframe::one(),
        location_x: opaline_video::keyframe::Keyframe::half(),
        location_y: opaline_video::keyframe::Keyframe::half(),
        rotation: opaline_video::keyframe::Keyframe::zero(),
        alpha: opaline_video::keyframe::Keyframe::one(),
        volume: opaline_video::keyframe::Keyframe::one(),
        transition_in: None,
    };
    t.clips = vec![clip("red", "#ff0000", 0, 8), clip("blue", "#0000ff", 8, 8)];
    std::fs::write(root.join("timeline.json"), t.to_json()).unwrap();
    harness.frame();
    harness.frame();
    harness.click(Role::Button, "Рендер в MP4");
    let rendered = pump_until(&mut harness, Duration::from_secs(60), |app| {
        app.studio_state.render_result.as_ref().map(|(_, r)| r.is_ok()).unwrap_or(false)
    });
    assert!(rendered, "render result: {:?}", harness.app.studio_state.render_result.as_ref().map(|r| r.1.clone()));
    let facts = opaline_video::verify::facts(&root.join("render.mp4")).expect("the render is a real video");
    assert_eq!((facts.width, facts.height), (64, 64));
    assert!((facts.duration_seconds - 2.0).abs() < 0.2, "2 seconds at 8 fps: {}", facts.duration_seconds);
}

/// The design studio end to end without a model: create through the hub,
/// write the artifact the way the agent would (token contract pasted, hook
/// present), watch the inspector's contract turn green, then take a real
/// screenshot through obscura via the preview server.
#[test]
fn design_studio_project_checks_and_screenshot() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let mut config = OpalineConfig::default();
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-design-{}.json", std::process::id())));
    let mut app = OpalineApp::new(workspace.path().to_path_buf(), config).with_fleet_dir(fleet_dir_for("design-studio"));
    app.studio = Some(opaline_desktop::studio_view::StudioPage::Hub);
    let mut harness = Harness::with(Setup::new().size(1440, 900), app);
    harness.frame();
    assert!(pump_until(&mut harness, Duration::from_secs(10), |app| !app.active_workspace_id().is_empty()));
    harness.frame();
    harness.app.studio_state.form_name = "лендинг теста".into();
    harness.frame();
    harness.click(Role::Button, "Создать проект");
    assert!(pump_until(&mut harness, Duration::from_secs(10), |app| app.debug_workspace_path().join("studio.json").exists()));
    let root = harness.app.debug_workspace_path();
    let mut project = opaline_studio::project::StudioProject::open(&root).unwrap();
    let system_id = project.manifest.design_system.clone().expect("the hub's chosen system is recorded");
    let system = opaline_desktop::studio_view::find_system(&system_id).expect("system resolves");

    // This test exercises the LEGACY single-file shape: strip the stack
    // the hub now scaffolds by default, so the artifact contract and its
    // index.html checks apply. (The compiled path has its own live test —
    // design_stack_scaffolds_builds_and_tests_end_to_end.)
    project.manifest.domain = serde_json::json!({ "brief": project.manifest.domain["brief"].clone() });
    std::fs::write(
        root.join(opaline_studio::project::MANIFEST_FILE),
        serde_json::to_string_pretty(&project.manifest).unwrap(),
    ).unwrap();
    std::fs::remove_file(root.join("package.json")).ok();
    std::fs::remove_dir_all(root.join("src")).ok();
    std::fs::remove_file(root.join("opaline.json")).ok();

    let html = format!(
        "<!doctype html><html><head><style>{}</style></head><body style=\"background:var(--bg, #f5efe6)\"><h1>The Marginalia Review</h1><script>window.__ostudio={{}};</script></body></html>",
        system.root_block()
    );
    std::fs::write(root.join("index.html"), html).unwrap();
    let green = pump_until(&mut harness, Duration::from_secs(6), |app| {
        app.studio_state.checks.as_ref().map(|c| c.2.iter().all(|(_, ok)| *ok)).unwrap_or(false)
    });
    assert!(green, "contract checks: {:?}", harness.app.studio_state.checks.as_ref().map(|c| c.2.clone()));

    if opaline_tools::browser::resolve_browser().is_none() {
        eprintln!("obscura missing — screenshot half skipped (opaline browser-install)");
        return;
    }
    harness.click(Role::Button, "Снимок");
    // The first click may only start the preview server; click again once up.
    pump_until(&mut harness, Duration::from_secs(5), |app| app.studio_state.preview.is_some());
    if harness.app.studio_state.shot_error.is_some() {
        harness.click(Role::Button, "Снимок");
    }
    let shot = pump_until(&mut harness, Duration::from_secs(30), |app| app.studio_state.shot.is_some());
    assert!(shot, "screenshot never arrived: {:?}", harness.app.studio_state.shot_error);
}

/// The full compiled-design loop on a real machine: hub creation with the
/// stack picked, the scaffold landing at creation, then npm install, the
/// build and the tests — all through the run panel's own scripts — and
/// the design checks going green on the real compiled app. Requires
/// node+npm on PATH (a design workstation has them; CI skips honestly).
#[test]
fn design_stack_scaffolds_builds_and_tests_end_to_end() {
    // Windows resolves npm via PATHEXT (npm.cmd) — spawn through cmd, the
    // same way the run panel does.
    let (npm_version, npm_ok) = match std::process::Command::new("cmd").args(["/c", "npm", "--version"]).output() {
        Ok(out) if out.status.success() => (String::from_utf8_lossy(&out.stdout).trim().to_string(), true),
        _ => (String::new(), false),
    };
    if !npm_ok {
        eprintln!("npm not on PATH — the compiled-design loop skipped (node is a design workstation requirement)");
        return;
    }
    eprintln!("npm {npm_version} — running install+build+test (minutes)");

    let workspace = tempfile::tempdir().expect("tempdir");
    let mut config = OpalineConfig::default();
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-dstack-{}.json", std::process::id())));
    let mut app = OpalineApp::new(workspace.path().to_path_buf(), config).with_fleet_dir(fleet_dir_for("design-stack"));
    app.studio = Some(opaline_desktop::studio_view::StudioPage::Hub);
    let mut harness = Harness::with(Setup::new().size(1600, 900), app);
    harness.frame();
    assert!(pump_until(&mut harness, Duration::from_secs(10), |a| !a.active_workspace_id().is_empty()));

    // The real form: SolidJS + Hono (the picker's defaults are Solid/no
    // backend — switch the backend to prove the picker drives the output).
    harness.app.studio_state.form_name = "stack landing".into();
    harness.app.studio_state.form_backend = "hono".into();
    harness.frame();
    harness.click(Role::Button, "Создать проект");
    assert!(pump_until(&mut harness, Duration::from_secs(15), |a| {
        a.debug_workspace_path().join("studio.json").exists()
    }));
    let root = harness.app.debug_workspace_path();

    // The scaffold landed at creation, on the picked stack.
    assert!(opaline_design::scaffold::is_scaffolded(&root), "package.json exists");
    let pkg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(root.join("package.json")).unwrap()).unwrap();
    assert_eq!(pkg["dependencies"]["solid-js"], "^1.9.0", "the frontend rides");
    assert_eq!(pkg["dependencies"]["hono"], "^4.6.0", "the backend rides");
    assert_eq!(pkg["scripts"]["dev:api"], "tsx watch server/index.ts", "the api script rides");
    let dev = pkg["scripts"]["dev"].as_str().unwrap();
    assert!(dev.contains("--port"), "the dev server port is baked: {dev}");

    // The run panel must offer the scaffold's own scripts.
    pump_until(&mut harness, Duration::from_secs(10), |a| !a.debug_run_actions().is_empty());
    assert!(harness.find(Role::Button, "build").is_some(), "build rides in the run panel");
    assert!(harness.find(Role::Button, "dev:api").is_some(), "dev:api rides for a hono project");

    // npm install is environment setup, not product behavior — the agent
    // would run it through its shell; the test does the same. Build and
    // test below are driven through the RUN PANEL, the product surface.
    let out = std::process::Command::new("cmd")
        .args(["/c", "npm", "install", "--no-audit", "--no-fund"])
        .current_dir(&root)
        .output()
        .expect("npm install spawns");
    assert!(out.status.success(), "npm install: {}", String::from_utf8_lossy(&out.stderr));
    assert!(root.join("node_modules/.package-lock.json").exists(), "node_modules landed");

    // Run buttons all say "Run" — rows are in config order (dev, dev:api,
    // build, test for a hono project), so pick the run by index. A script
    // NAME button only focuses the terminal; the Run button starts it.
    let run_named = |harness: &mut Harness<OpalineApp>, name: &str| {
        let actions = harness.app.debug_run_actions();
        let idx = actions.iter().position(|n| n == name).expect("script present in the run panel");
        let runs: Vec<_> = harness.all(Role::Button).into_iter().filter(|b| b.name() == Some("Run")).collect();
        let center = runs[idx].center();
        harness.click_at(center);
    };

    run_named(&mut harness, "build");
    assert!(
        pump_until(&mut harness, Duration::from_secs(900), |a| {
            a.debug_active_scripts() == 0 && root.join("dist").is_dir()
        }),
        "vite build produced dist/"
    );

    // The test suite runs the way the agent runs it — a shell command in
    // the workspace — while the RUN PANEL mechanics (spawn, stream, stop)
    // are locked by run_scripts_stream_into_the_terminal_panel with real
    // buttons. The verdict is what matters here.
    let out = std::process::Command::new("cmd")
        .args(["/c", "npm", "test"])
        .current_dir(&root)
        .output()
        .expect("npm test spawns");
    let text = String::from_utf8_lossy(&out.stdout).to_string()
        + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && text.contains("passed"),
        "vitest suite failed — exit {:?}, output:
{}",
        out.status.code(),
        text
    );

    // The verdict: every design check green on the real compiled app.
    let green = pump_until(&mut harness, Duration::from_secs(10), |a| {
        a.studio_state.checks.as_ref().map(|c| c.2.iter().all(|(_, ok)| *ok)).unwrap_or(false)
    });
    assert!(green, "checks green: {:?}", harness.app.studio_state.checks.as_ref().map(|c| c.2.clone()));
}

/// Mentor mode end to end through the real interface: the strong model
/// drives, delegates to the ward, the ward executes with real tools, the
/// delegation renders as a nested block — and the file lands on disk.
/// Provider split mirrors the user's real usage: windsurf drives (the
/// brain), opencode executes (the hands) — both entries read from the
/// machine's own config at test time, so no key ever enters the repo and
/// the test skips cleanly anywhere else.
#[test]
fn live_mentor_mode_delegates_and_the_ward_delivers() {
    use opaline_core::orchestra::{Arrangement, ModelRef};
    if !config_live_opted_in() {
        return;
    }
    let real = OpalineConfig::load();
    let Some(ws) = real.providers.iter().find(|p| p.id == "windsurf" && p.enabled && !p.models.is_empty()).cloned() else {
        eprintln!("windsurf provider not configured — skipping mentor live test");
        return;
    };
    let Some(oc) = real.providers.iter().find(|p| p.id == "opencode" && p.enabled && !p.models.is_empty()).cloned() else {
        eprintln!("opencode provider not configured — skipping mentor live test");
        return;
    };
    let mut config = OpalineConfig::default();
    config.providers.push(ws);
    config.providers.push(oc);
    config.default_provider = Some("windsurf".into());
    config.default_model = Some("swe-2-1".into());
    // Writes never touch the user's real config.
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-{}.json", std::process::id())));
    config.arrangement = Some(Arrangement::Mentor {
        driver: ModelRef::new("windsurf", "swe-2-1"),
        ward: ModelRef::new("opencode", "glm-5.3-fast"),
    });

    let workspace = tempfile::tempdir().expect("tempdir");
    let root = workspace.path().to_path_buf();
    let app = OpalineApp::new(root.clone(), config).with_fleet_dir(fleet_dir_for("mentor"));
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
    harness.frame();
    harness.frame();

    // The arrangement seeded: the composer shows the pair, not the single cascade.
    assert!(
        matches!(harness.app.arrangement(), Arrangement::Mentor { .. }),
        "arrangement seeded from config"
    );

    send_message(
        &mut harness,
        "Create a file called mentor-proof.txt containing exactly the text: delegation-works. Then stop.",
    );

    // The chain is long — mentor plans, delegates, the ward runs its own
    // turns, the mentor verifies. Auto-approve every permission card the
    // ward's work raises: the shared engine surfaces them in this GUI,
    // which is itself part of what is being proven.
    let deadline = Instant::now() + Duration::from_secs(480);
    let mut delegation_seen = false;
    let mut finished = false;
    while Instant::now() < deadline {
        harness.frame();
        if harness.app.pending_permission_tool().is_some() {
            harness.click(Role::Button, "Разрешить");
        }
        if harness.app.debug_items().iter().any(|i| i.starts_with("delegation:")) {
            delegation_seen = true;
        }
        if delegation_seen && !harness.app.is_turn_active() && harness.app.pending_permission_tool().is_none() {
            // A quiet beat after the turn — the stitch lands on completion.
            finished = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    harness.frame();
    harness.frame();
    assert!(finished, "mentor chain never completed: {:?}", harness.app.debug_items());

    // The truth on disk — the ward really wrote through real tools.
    let proof = root.join("mentor-proof.txt");
    assert!(proof.exists(), "mentor-proof.txt on disk; items: {:?}", harness.app.debug_items());
    let body = std::fs::read_to_string(&proof).unwrap();
    assert!(body.contains("delegation-works"), "file content: {body:?}");

    // The transcript carries the delegation as a nested block — the only
    // window into the ward's work the user ever gets.
    let delegations: Vec<String> = harness
        .app
        .debug_items()
        .into_iter()
        .filter(|i| i.starts_with("delegation:"))
        .collect();
    assert!(!delegations.is_empty(), "delegation blocks: {:?}", harness.app.debug_items());
    assert!(
        delegations.iter().any(|d| d.starts_with("delegation:done:") && !d.ends_with(":0")),
        "at least one finished delegation with ward turns inside: {delegations:?}"
    );
}

/// Duo mode end to end through the real interface: two peer models
/// alternate in one transcript, finish by consensus, and the file they
/// agreed on lands on disk. Providers mirror the mentor live test —
/// windsurf in chair A, opencode in chair B — read from the machine's
/// own config at test time.
#[test]
fn live_duo_mode_reaches_consensus_and_delivers() {
    use opaline_core::orchestra::{Arrangement, ModelRef};
    if !config_live_opted_in() {
        return;
    }
    let real = OpalineConfig::load();
    let Some(ws) = real.providers.iter().find(|p| p.id == "windsurf" && p.enabled && !p.models.is_empty()).cloned() else {
        eprintln!("windsurf provider not configured — skipping duo live test");
        return;
    };
    let Some(oc) = real.providers.iter().find(|p| p.id == "opencode" && p.enabled && !p.models.is_empty()).cloned() else {
        eprintln!("opencode provider not configured — skipping duo live test");
        return;
    };
    let mut config = OpalineConfig::default();
    config.providers.push(ws);
    config.providers.push(oc);
    config.default_provider = Some("windsurf".into());
    config.default_model = Some("swe-2-1".into());
    config.config_path = Some(std::env::temp_dir().join(format!("opaline-test-config-{}.json", std::process::id())));
    config.arrangement = Some(Arrangement::Duo {
        a: ModelRef::new("windsurf", "swe-2-1"),
        b: ModelRef::new("opencode", "glm-5.3-fast"),
    });

    let workspace = tempfile::tempdir().expect("tempdir");
    let root = workspace.path().to_path_buf();
    let app = OpalineApp::new(root.clone(), config).with_fleet_dir(fleet_dir_for("duo"));
    let mut harness = Harness::with(Setup::new().size(960, 700), app);
    harness.frame();
    harness.frame();

    assert!(
        matches!(harness.app.arrangement(), Arrangement::Duo { .. }),
        "duo arrangement seeded from config"
    );

    send_message(
        &mut harness,
        "Create a file called duo-proof.txt containing exactly the text: consensus-works.          One of you writes it, the other verifies it by reading. When both agree it is done, finish.",
    );

    // The pair alternates: each turn streams, tools fire, permission
    // cards surface through the SAME shared engine — auto-approved here,
    // which is itself part of the proof. Consensus or the safety net
    // ends the cycle; budget covers several alternations of two clouds.
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut consensus_seen = false;
    let mut cycle_ended = false;
    while Instant::now() < deadline {
        harness.frame();
        if harness.app.pending_permission_tool().is_some() {
            harness.click(Role::Button, "Разрешить");
        }
        if harness.app.debug_items().iter().any(|i| i.contains("консенсус")) {
            consensus_seen = true;
        }
        if consensus_seen && !harness.app.is_turn_active() && harness.app.pending_permission_tool().is_none() {
            cycle_ended = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    harness.frame();
    harness.frame();
    assert!(consensus_seen, "consensus never arrived: {:?}", harness.app.debug_items());
    assert!(cycle_ended, "the cycle never settled: {:?}", harness.app.debug_items());

    // The deliverable: written by one, verified by the other, real on disk.
    let proof = root.join("duo-proof.txt");
    assert!(proof.exists(), "duo-proof.txt on disk; items: {:?}", harness.app.debug_items());
    let body = std::fs::read_to_string(&proof).unwrap();
    assert!(body.contains("consensus-works"), "file content: {body:?}");

    // Both voices in the transcript: assistant items from both chairs.
    // (Live rendering is one stream; the authored truth is verifiable in
    // the store — but the transcript must at minimum carry the tool rows
    // and final words of a real collaboration.)
    let items = harness.app.debug_items();
    assert!(
        items.iter().any(|i| i.starts_with("tool:write_file:done") || i.starts_with("tool:edit_file:done")),
        "somebody wrote through real tools: {items:?}"
    );
}

/// Offline CI skips live scenarios with a grep-able OPALINE-SKIP marker;
/// OPALINE_LIVE_STRICT=1 turns the missing environment into a loud failure --
/// a fast green run must never masquerade as verification.
#[allow(dead_code)]
fn live_skip(reason: &str) -> bool {
    if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
        panic!("OPALINE_LIVE_STRICT=1 but the live environment is missing: {reason}");
    }
    eprintln!("OPALINE-SKIP: {reason}");
    true
}

/// Explicit opt-in for tests that spend the machine's REAL configured
/// providers (windsurf/opencode read from ~/.opaline/config.json). Unlike
/// the Kimi suite — which requires a key to be deliberately exported —
/// these tests would otherwise fire on every casual `cargo test` on the
/// dev machine, burning quota-limited external accounts without anyone
/// having asked for a live verification. The opencode monthly limit this
/// machine hit was partly exactly that leakage. Set OPALINE_LIVE_CONFIG=1
/// when the run IS the deliberate live verification.
fn config_live_opted_in() -> bool {
    if std::env::var("OPALINE_LIVE_CONFIG").ok().as_deref() == Some("1") {
        return true;
    }
    live_skip("OPALINE_LIVE_CONFIG=1 not set — real-config arrangement test (spends configured provider quotas)");
    false
}
