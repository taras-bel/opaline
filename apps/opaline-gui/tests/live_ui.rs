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

/// Wait until at least `min` nodes contain `needle` (a user message and the
/// assistant reply both carry the marker, so counting proves the reply).
fn wait_for_count(
    h: &mut egui_kittest::Harness<'static>,
    needle: &str,
    min: usize,
    tries: usize,
) -> bool {
    for _ in 0..tries {
        h.step();
        if h.query_all_by_label_contains(needle).count() >= min {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

fn wait_for(h: &mut egui_kittest::Harness<'static>, needle: &str, tries: usize) -> bool {
    for _ in 0..tries {
        h.step();
        if h.query_all_by_label_contains(needle).count() >= 1 {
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

    // Give the session a real model so the chat test talks to one (Kimi
    // when it is connected, else the first listed model).
    let models = client.models().unwrap();
    let pick = models
        .iter()
        .find(|m| m.provider_id == "moonshotai" && m.id.to_lowercase().contains("kimi"))
        .or_else(|| models.iter().find(|m| m.id.to_lowercase().contains("kimi")))
        .or_else(|| models.first());
    if let Some(m) = pick {
        client.switch_model(&session.id, &m.provider_id, &m.id).unwrap();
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
    h.query_all_by_label_contains(&title).next().unwrap().click();
    h.step();
    assert!(
        wait_for(&mut h, "echo hello-from-the-ui-test", 100),
        "chat did not show the shell message"
    );
    shot(&mut h, "01-chat");

    // ---- a real chat turn through the GUI (model on the server) ----
    let marker = "PONG";
    let c = composer(&h);
    c.focus();
    c.type_text(&format!("Reply with exactly the word {marker} and nothing else."));
    h.step();
    h.key_press(egui::Key::Enter);
    h.step();
    // The prompt contains the marker once; the assistant reply adds another.
    if !wait_for_count(&mut h, marker, 2, 1800) {
        // Distinguish a slow model from a GUI that drops the reply.
        let msgs = client.messages(&session.id, Some(20)).unwrap_or_default();
        let tail: Vec<String> = msgs
            .iter()
            .rev()
            .take(3)
            .map(|m| format!("{}: {}", m.kind, m.text.clone().unwrap_or_else(|| m.output_text())))
            .collect();
        panic!("no assistant reply in the GUI; server timeline tail: {tail:?}");
    }
    shot(&mut h, "08-chat-reply");
    // Paging: older history can be loaded when the server has a cursor.
    if h.query_by_label_contains("Load older messages").is_some() {
        h.get_by_label_contains("Load older messages").click();
        h.step();
        h.step();
    }

    // ---- every tab renders its own content ----
    for (key, marker) in [
        (egui::Key::Num1, "Inspector"),
        (egui::Key::Num2, "Reload"),
        (egui::Key::Num4, "Backlog"),
        (egui::Key::Num5, "Knowledge graph"),
        (egui::Key::Num6, "Detach"),
        (egui::Key::Num7, "vs"),
        (egui::Key::Num8, "Send comments to agent"),
        (egui::Key::Num9, "Needs attention"),
        (egui::Key::Num0, "Event log"),
    ] {
        // Ctrl+<n> switches the view (the More menu shows the same mapping).
        h.key_press_modifiers(egui::Modifiers { command: true, ..Default::default() }, key);
        h.step();
        h.step();
        shot(&mut h, &format!("view-{}", marker.replace([' ', ':', '.'], "-")));
        assert!(
            h.query_by_label_contains(marker).is_some(),
            "view {key:?}: '{marker}' is not on screen"
        );
    }
    // Canvas has no textual content; it must render without panicking and
    // without leaving the previous view's marker behind.
    h.key_press_modifiers(egui::Modifiers { command: true, ..Default::default() }, egui::Key::Num3);
    h.step();
    h.step();
    assert!(h.query_by_label_contains("Inspector").is_none(), "design panel still visible");
    shot(&mut h, "tab-Canvas");

    // ---- files: open README.md from the panel, then quick open ----
    h.get_by_role_and_label(egui::Role::Button, "Files").click();
    h.step();
    h.step();
    assert!(h.query_by_label_contains("location root").is_some(), "files panel did not open");
    let readme = h
        .query_all_by_label("README.md")
        .next()
        .expect("README.md is not listed in the files panel");
    readme.click();
    h.step();
    h.step();
    assert!(
        wait_for(&mut h, "opaline sandbox", 50),
        "README.md content did not open in a viewer tab"
    );
    shot(&mut h, "09-file-viewer");
    // Quick open (Ctrl+P): the README is found and reopened.
    h.key_press_modifiers(egui::Modifiers { command: true, ..Default::default() }, egui::Key::P);
    h.step();
    h.step();
    let field = h
        .query_all_by_role(egui::Role::TextInput)
        .find(|n| n.is_focused())
        .expect("quick open field is not focused");
    field.type_text("README");
    h.step();
    h.step();
    assert!(
        h.query_all_by_label_contains("README.md").count() >= 1,
        "quick open found no README"
    );
    h.key_press(egui::Key::Enter);
    h.step();
    h.step();
    shot(&mut h, "10-quick-open");
    // Close the quick-open window if it is still up (empty results at Enter).
    h.key_press(egui::Key::Escape);
    h.step();

    // ---- back to the chat, type a draft ----
    h.get_by_label("Chat").click();
    h.step();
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
    shot(&mut h, "11-before-context");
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
    // Two frames: the palette requests the focus in the frame it opens, and
    // the focus takes effect on the next one (the composer may hold it).
    h.step();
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
    // Two frames: the palette requests the focus in the frame it opens, and
    // the focus takes effect on the next one (the composer may hold it).
    h.step();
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
