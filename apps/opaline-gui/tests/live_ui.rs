//! End-to-end walkthrough of the real shell against a live OpenCode server.
//!
//! Skipped unless `OPENCODE_SERVER` is set (with optional `OPENCODE_PASSWORD`
//! and `OPENCODE_DIRECTORY`). Unlike the snapshot tests this drives the actual
//! `App` through egui_kittest: it clicks every tab, opens a session, types into
//! the composer, opens the palette with the keyboard and checks the rendered
//! accessibility tree after each step. Rendered frames are written to
//! `%TEMP%\opaline-ui\` for visual inspection, and frame times are measured.

use egui_kittest::kittest::Queryable;
use opaline_gui::app::App;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn wait_for(h: &mut egui_kittest::Harness<'static>, needle: &str, tries: usize) -> bool {
    for _ in 0..tries {
        h.step();
        if h.query_by_label_contains(needle).is_some() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

fn shot(h: &mut egui_kittest::Harness<'static>, name: &str) {
    let dir = std::env::temp_dir().join("opaline-ui");
    std::fs::create_dir_all(&dir).unwrap();
    let img = h.render().expect("render frame");
    img.save(dir.join(format!("{name}.png"))).unwrap();
}

/// The largest multiline text input on screen: the composer.
fn composer<'a>(h: &'a egui_kittest::Harness<'static>) -> egui_kittest::Node<'a> {
    let inputs: Vec<_> = h.query_all_by_role(egui::Role::MultilineTextInput).collect();
    let mut inputs = inputs;
    inputs.sort_by_key(|n| std::cmp::Reverse(n.rect().area() as i64));
    match inputs.into_iter().next() {
        Some(n) => n,
        None => h.get_by_role(egui::Role::TextInput),
    }
}

/// Run one command-palette entry by typing a filter and pressing Enter.
fn palette_run(h: &mut egui_kittest::Harness<'static>, filter: &str) {
    h.key_press_modifiers(
        egui::Modifiers { command: true, shift: true, ..Default::default() },
        egui::Key::P,
    );
    h.step();
    let field = h
        .query_all_by_role(egui::Role::TextInput)
        .find(|n| n.is_focused())
        .expect("palette field is not focused");
    field.type_text(filter);
    h.step();
    h.key_press(egui::Key::Enter);
    h.step();
    h.step();
}

#[test]
fn live_ui_walkthrough() {
    let Some(server) = env("OPENCODE_SERVER") else { return };
    let password = env("OPENCODE_PASSWORD");
    let directory = env("OPENCODE_DIRECTORY");
    // Isolate local state (settings, board, canvas, notes) from the real user.
    let appdata = std::env::temp_dir().join(format!("opaline-ui-appdata-{}", std::process::id()));
    std::fs::create_dir_all(&appdata).unwrap();
    unsafe { std::env::set_var("APPDATA", &appdata) };

    // A session with one shell message, so the chat has real content.
    let client = opaline_client::Client::new(&server, password.clone(), directory.clone()).unwrap();
    let title = format!("ui walkthrough {}", std::process::id());
    let session = client.create_session(Some(&title)).unwrap();
    client.shell(&session.id, "echo hello-from-the-ui-test").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline
        && client.messages(&session.id, Some(5)).unwrap().is_empty()
    {
        std::thread::sleep(std::time::Duration::from_millis(300));
    }

    let mut app = App::new(server.clone(), directory.clone(), password.clone());
    let mut h = egui_kittest::Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        // Server data may contain emoji the bundled fonts cannot draw: the
        // app shows tofu (its default), the harness would panic.
        .allow_missing_glyphs()
        .wgpu()
        .build_ui(move |ui| app.shell(ui));
    h.step();

    // ---- the session is listed and opens ----
    assert!(wait_for(&mut h, &title, 100), "session {title} not in the sidebar");
    h.get_by_label_contains(&title).click();
    h.step();
    assert!(
        wait_for(&mut h, "echo hello-from-the-ui-test", 100),
        "chat did not show the shell message"
    );
    shot(&mut h, "01-chat");

    // ---- every tab renders its own content ----
    for (tab, filter, marker) in [
        ("Design", "open design", "Inspector"),
        ("Notes", "open notes", "Reload"),
        ("Board", "open board", "Backlog"),
        ("Graph", "open graph", "Knowledge graph"),
        ("Terminal", "open terminal", "Detach"),
        ("Compare", "open compare", "vs"),
        ("Review", "open review", "Send comments to agent"),
        ("Attention", "open attention", "Needs attention"),
        ("Log", "open event log", "Event log"),
    ] {
        // Secondary views are opened through the command palette (the More
        // menu popup is not exposed in the accessibility tree).
        palette_run(&mut h, filter);
        assert!(
            h.query_by_label_contains(marker).is_some(),
            "tab {tab}: '{marker}' is not on screen"
        );
        shot(&mut h, &format!("tab-{tab}"));
    }
    // Canvas has no textual content; it must render without panicking and
    // without leaving the previous view's marker behind.
    palette_run(&mut h, "open canvas");
    assert!(h.query_by_label_contains("Inspector").is_none(), "design panel still visible");
    shot(&mut h, "tab-Canvas");
    // Files panel toggles the right side.
    h.get_by_role_and_label(egui::Role::Button, "Files").click();
    // The panel is drawn before the tab bar, so it appears one frame later.
    h.step();
    h.step();
    assert!(h.query_by_label_contains("location root").is_some(), "files panel did not open");
    shot(&mut h, "files-panel");
    h.get_by_role_and_label(egui::Role::Button, "Files").click();
    h.step();

    // ---- back to the chat, type a draft ----
    h.get_by_label("Chat").click();
    h.step();
    let c = composer(&h);
    c.focus();
    c.type_text("ui draft message");
    h.step();
    let c = composer(&h);
    assert!(
        c.value().unwrap_or_default().contains("ui draft message"),
        "composer did not keep the typed text: {:?}",
        c.value()
    );
    shot(&mut h, "02-composer");

    // ---- Tools window: MCP, skills, providers, references ----
    h.get_by_role_and_label(egui::Role::Button, "Tools").click();
    assert!(wait_for(&mut h, "MCP servers", 50), "tools window did not open");
    for marker in ["Skills", "Manage providers", "References", "Session memory"] {
        assert!(
            h.query_by_label_contains(marker).is_some(),
            "tools window misses '{marker}'"
        );
    }
    shot(&mut h, "03-tools");
    h.get_by_role_and_label(egui::Role::Button, "Tools").click();
    h.step();

    // ---- context inspector ----
    h.get_by_label("Context").click();
    assert!(wait_for(&mut h, "Context inspector", 50), "context window did not open");
    assert!(
        wait_for(&mut h, "part(s)", 50),
        "context parts never loaded from the server"
    );
    shot(&mut h, "04-context");

    // ---- command palette from the keyboard ----
    h.key_press_modifiers(
        egui::Modifiers { command: true, shift: true, ..Default::default() },
        egui::Key::P,
    );
    h.step();
    assert!(h.query_by_label_contains("Command palette").is_some(), "palette did not open");
    let field = h
        .query_all_by_role(egui::Role::TextInput)
        .find(|n| n.is_focused())
        .expect("palette field is not focused");
    field.type_text("graph");
    h.step();
    h.key_press(egui::Key::Enter);
    h.step();
    h.step();
    assert!(
        h.query_by_label_contains("Knowledge graph").is_some(),
        "palette did not open the graph view"
    );
    shot(&mut h, "05-palette-graph");
    // Escape closes a second palette.
    h.key_press_modifiers(
        egui::Modifiers { command: true, shift: true, ..Default::default() },
        egui::Key::P,
    );
    h.step();
    h.key_press(egui::Key::Escape);
    h.step();
    assert!(h.query_by_label_contains("Command palette").is_none(), "escape did not close the palette");

    // ---- frame time (chat view, session loaded) ----
    h.get_by_label("Chat").click();
    h.step();
    let start = std::time::Instant::now();
    for _ in 0..120 {
        h.step();
    }
    let per_frame = start.elapsed().as_secs_f64() * 1000.0 / 120.0;
    println!("frame time: {per_frame:.2} ms (120 frames, wgpu harness)");
    assert!(per_frame < 250.0, "frames are too slow: {per_frame:.1} ms");

    // ---- providers window (last: it floats over everything) ----
    h.get_by_role_and_label(egui::Role::Button, "Tools").click();
    h.step();
    h.get_by_label_contains("Manage providers").click();
    h.step();
    h.step();
    assert!(
        wait_for(&mut h, "Configured providers", 100),
        "providers window did not load"
    );
    for marker in ["Stored credentials", "Integrations", "Configured providers"] {
        assert!(
            h.query_by_label_contains(marker).is_some(),
            "providers window misses '{marker}'"
        );
    }
    shot(&mut h, "06-providers");

    client.delete_session(&session.id).unwrap();
    let _ = std::fs::remove_dir_all(&appdata);
}
