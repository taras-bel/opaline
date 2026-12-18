//! Frontend tests: real widgets rendered headlessly through egui_kittest and
//! compared against committed PNG snapshots (tests/snapshots).
//!
//! Snapshots render through wgpu, so a machine without a usable GPU adapter
//! can skip them with OPALINE_SKIP_UI_SNAPSHOTS=1. Regenerate after an
//! intentional visual change with UPDATE_SNAPSHOTS=1.

use egui::Vec2;
use opaline_client::{Message, SessionInfo};
use opaline_gui::{app, canvas::CanvasState, design::DesignState};

fn harness(size: Vec2, draw: impl FnMut(&mut egui::Ui) + 'static) -> egui_kittest::Harness<'static> {
    let mut draw = draw;
    let mut h = egui_kittest::Harness::builder()
        .with_size(size)
        .wgpu()
        .build_ui(move |ui| {
            app::apply_theme(ui.ctx());
            draw(ui);
        });
    h.run();
    h
}

fn skip() -> bool {
    std::env::var("OPALINE_SKIP_UI_SNAPSHOTS").is_ok()
}

static SNAP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One wgpu harness at a time: several snapshot contexts in parallel are a
/// known source of driver crashes on this machine.
fn lock() -> std::sync::MutexGuard<'static, ()> {
    SNAP_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn design_panel_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let mut design = DesignState::default();
    design.doc.elements.push(opaline_gui::design::Element {
        id: 1,
        kind: opaline_gui::design::ElementKind::Rect,
        x: 40.0,
        y: 40.0,
        w: 240.0,
        h: 120.0,
        fill: egui::Color32::from_rgb(0x2f, 0x6f, 0xed),
        text: String::new(),
        font_size: 14.0,
        radius: 8.0,
    });
    design.doc.elements.push(opaline_gui::design::Element {
        id: 2,
        kind: opaline_gui::design::ElementKind::Text,
        x: 60.0,
        y: 180.0,
        w: 260.0,
        h: 40.0,
        fill: egui::Color32::WHITE,
        text: "Hello design".into(),
        font_size: 20.0,
        radius: 0.0,
    });
    let mut h = harness(egui::vec2(1000.0, 700.0), move |ui| {
        let _ = design.ui(ui);
    });
    h.snapshot("design_panel");
}

#[test]
fn canvas_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    // Far-future timestamps: the cards show "0s ago" forever, so the
    // snapshot does not drift with the calendar.
    let sessions: Vec<SessionInfo> = serde_json::from_value(serde_json::json!([
        {"id": "ses_1", "title": "Fix parser bug", "time": {"created": 1, "updated": 9999999999999i64}},
        {"id": "ses_2", "title": "Write memory docs", "time": {"created": 1, "updated": 9999999999999i64}},
        {"id": "ses_3", "title": "Review git diff", "time": {"created": 1, "updated": 9999999999999i64}}
    ]))
    .unwrap();
    let mut canvas = CanvasState::default();
    let files: Vec<String> = vec![
        "src/main.rs".into(),
        "src/app.rs".into(),
        "src/canvas.rs".into(),
    ];
    let links = vec![
        ("src/main.rs".to_string(), "src/app.rs".to_string()),
        ("src/app.rs".to_string(), "src/canvas.rs".to_string()),
    ];
    let mut h = harness(egui::vec2(1000.0, 700.0), move |ui| {
        let _ = canvas.ui(ui, &sessions, Some("ses_1"), &files, &links);
    });
    h.snapshot("canvas");
}

#[test]
fn highlighted_code_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let code = r#"// Batch decode over paged KV
pub fn decode_step(engine: &mut Engine, rows: &[BatchRow]) -> Result<Vec<Vec<f32>>> {
    let logits = engine.forward_mixed(rows, &[0, 1])?;
    let used = rows.iter().map(|r| r.pos + 1).sum::<usize>();
    if used > engine.ctx {
        return Err(anyhow!("context exhausted: {used} > {}", engine.ctx));
    }
    Ok(logits)
}
"#;
    let mut h = harness(egui::vec2(1000.0, 380.0), move |ui| {
        opaline_gui::app::highlighted_text(ui, "decode.rs", code);
    });
    h.snapshot("highlighted_code");
}

#[test]
fn markdown_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let md = r#"# Fixing the parser

The parser failed on **nested** lists. I changed three things:

- the tokenizer keeps `*` inside strings
- the stack is rebuilt after a mismatch
- tests cover the empty input

## Code

```rust
fn parse(input: &str) -> Vec<Token> {
    // ...
    tokenize(input)
}
```

> Note: the old behavior is preserved for ASCII input.

---
Apply the same fix to the formatter."#;
    let mut h = harness(egui::vec2(900.0, 640.0), move |ui| {
        opaline_gui::markdown::markdown_ui(ui, md);
    });
    h.snapshot("markdown");
}

#[test]
fn diff_hunks_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let patch = opaline_gui::diff::parse_patch(
        "src/lib.rs",
        "@@ -1,5 +1,6 @@\n fn main() {\n-    let a = 1;\n+    let a = 2;\n+    let b = 3;\n     println!(\"{a}\");\n }\n@@ -10,3 +11,3 @@ fn tail() {\n keep\n-old\n+new\n end\n",
    );
    let mut decisions = vec![true, false];
    let mut h = harness(egui::vec2(900.0, 420.0), move |ui| {
        opaline_gui::app::diff_hunks_ui(ui, &patch, &mut decisions);
    });
    h.snapshot("diff_hunks");
}

#[test]
fn board_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let sessions: Vec<SessionInfo> = serde_json::from_value(serde_json::json!([
        {"id": "ses_1", "title": "Fix parser bug", "time": {"created": 1, "updated": 9999999999999i64}},
        {"id": "ses_2", "title": "Write memory docs", "time": {"created": 1, "updated": 9999999999999i64}},
        {"id": "ses_3", "title": "Review git diff", "time": {"created": 1, "updated": 9999999999999i64, "busy": 1}},
        {"id": "ses_4", "title": "Ship persistent terminals", "time": {"created": 1, "updated": 9999999999999i64}}
    ]))
    .unwrap();
    let mut board = opaline_gui::board::BoardState::default();
    board.place("ses_1", opaline_gui::board::Column::Ready);
    board.place("ses_4", opaline_gui::board::Column::Done);
    let mut h = harness(egui::vec2(1250.0, 460.0), move |ui| {
        let waiting: std::collections::HashSet<String> =
            ["ses_2".to_string()].into_iter().collect();
        let _ = board.ui(ui, &sessions, &waiting, Some("ses_1"));
    });
    h.snapshot("board");
}

#[test]
fn graph_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let sessions: Vec<SessionInfo> = serde_json::from_value(serde_json::json!([
        {"id": "ses_1", "title": "Fix parser", "location": {"directory": "D:/work/one"}, "time": {"updated": 1}},
        {"id": "ses_2", "title": "Parser tests", "parentID": "ses_1", "location": {"directory": "D:/work/one"}, "time": {"updated": 2}},
        {"id": "ses_3", "title": "Docs", "location": {"directory": "D:/work/two"}, "time": {"updated": 3}}
    ]))
    .unwrap();
    let skills: Vec<opaline_client::SkillInfo> = serde_json::from_value(serde_json::json!([
        {"id": "report", "name": "report", "path": "C:/cfg/skills/report/SKILL.md"}
    ]))
    .unwrap();
    let refs: Vec<opaline_client::ReferenceInfo> = serde_json::from_value(serde_json::json!([
        {"name": "files", "path": "C:/data/files", "source": {"type": "local"}}
    ]))
    .unwrap();
    let attention = vec![("ses_2".to_string(), "permission".to_string())];
    let graph = opaline_gui::graph::build(&sessions, &skills, &refs, &attention);
    let mut state = opaline_gui::graph::GraphState::default();
    state.selected = Some("session:ses_2".into());
    let mut h = harness(egui::vec2(1200.0, 700.0), move |ui| {
        let _ = state.ui(ui, &graph);
    });
    h.snapshot("graph");
}

#[test]
fn providers_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let mut st = opaline_gui::providers::ProvidersState::default();
    st.set_integrations(
        vec![
            serde_json::json!({"id": "anthropic", "name": "Anthropic",
                "methods": [{"type": "key"}, {"type": "oauth", "id": "m1", "label": "Claude Pro"}],
                "connections": []}),
            serde_json::json!({"id": "openai", "name": "OpenAI",
                "methods": [{"type": "key"}, {"type": "env", "names": ["OPENAI_API_KEY"]}],
                "connections": [{"id": "conn_1"}]}),
            serde_json::json!({"id": "opencode", "name": "OpenCode",
                "methods": [{"type": "key"}], "connections": []}),
        ],
        vec![serde_json::json!({"id": "cred_1", "integrationID": "openai", "label": "work",
            "active": true, "value": {"type": "key", "key": "sk-not-shown"}})],
        vec![
            serde_json::json!({"id": "opencode", "name": "OpenCode", "activation": "enabled"}),
            serde_json::json!({"id": "llamacpp", "name": "llama.cpp", "activation": "auto"}),
        ],
    );
    st.selected = Some("anthropic".into());
    let mut h = harness(egui::vec2(1000.0, 720.0), move |ui| {
        let _ = st.ui(ui);
    });
    h.snapshot("providers");
}

#[test]
fn event_log_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let lines: Vec<String> = vec![
        "01:02:03  server.connected                                {}",
        "01:02:04  session.created (ses_1)                         {\"info\":{\"id\":\"ses_1\",\"title\":\"Fix parser\"}}",
        "01:02:09  session.execution.started (ses_1)               {\"sessionID\":\"ses_1\"}",
        "01:02:12  message.updated (ses_1)                         {\"messageID\":\"msg_2\",\"role\":\"assistant\"}",
        "01:02:20  session.execution.succeeded (ses_1)             {\"sessionID\":\"ses_1\"}",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let mut h = harness(egui::vec2(1100.0, 420.0), move |ui| {
        opaline_gui::app::log_ui(ui, &lines);
    });
    h.snapshot("event_log");
}

#[test]
fn terminal_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let mut vt = opaline_gui::vt::Vt::new(20, 90);
    vt.feed("PS D:\\rust_projects\\opaline> cargo test --workspace\r\n");
    vt.feed("\u{1b}[32mrunning 67 tests\u{1b}[0m\r\n");
    vt.feed("test result: ok. 67 passed; 0 failed\r\n");
    vt.feed("PS D:\\rust_projects\\opaline> ");
    let mut h = harness(egui::vec2(1000.0, 480.0), move |ui| {
        app::terminal_ui(ui, &vt);
    });
    h.snapshot("terminal");
}

#[test]
fn message_cards_snapshot() {
    if skip() {
        return;
    }
    let _g = lock();
    let msgs: Vec<Message> = serde_json::from_value(serde_json::json!([
        {"id": "m1", "type": "user", "text": "Add a test for the parser"},
        {"id": "m2", "type": "assistant", "agent": "build", "content": [
            {"type": "text", "text": "I added the test and it passes."},
            {"type": "tool", "tool": "bash", "state": {"status": "completed", "output": "cargo test\nok"}},
            {"type": "reasoning", "text": "internal reasoning"}
        ]},
        {"id": "m3", "type": "idle"}
    ]))
    .unwrap();
    let mut h = harness(egui::vec2(900.0, 600.0), move |ui| {
        for m in &msgs {
            app::message_ui(ui, m);
        }
    });
    h.snapshot("message_cards");
}
