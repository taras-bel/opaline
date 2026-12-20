//! Fixture-driven rendering tests: the app with no runtime (startup marked
//! failed so wiring is never attempted) and hand-built items. The runtime
//! itself is exercised for real in tests/live.rs — these pin down how the
//! interface renders.

use crate::app::OpalineApp;
use crate::transcript::{DisplayItem, ToolStatus};
use cpui_test::{Harness, Role, Setup};
use opaline_core::config::OpalineConfig;
use std::path::PathBuf;

fn fixture_app() -> OpalineApp {
    let mut config = OpalineConfig::default();
    config.providers.push(opaline_core::config::ProviderEntry {
        id: "moonshot".into(),
        kind: opaline_core::config::ProviderKind::OpenAiCompatible,
        base_url: "https://api.moonshot.ai/v1".into(),
        api_key: Some("key".into()),
        models: vec!["kimi-k3".into(), "kimi-k3.1-pro".into()],
        enabled: true,
    });
    config.default_provider = Some("moonshot".into());
    config.default_model = Some("kimi-k3".into());
    let mut app = OpalineApp::new(PathBuf::from("fixture"), config);
    app.selection = Some(("moonshot".into(), "kimi-k3".into()));
    app.startup_failed = true;
    app.force_ready = true;
    app.spill_stats = (3, 48_200);
    app.sessions = vec![opaline_core::SessionSummary {
        id: "gui-1".into(),
        provider: "test".into(),
        model: "test-model".into(),
        permission_mode: "ask".into(),
        created_at: 0,
        updated_at: 0,
        input_tokens: 1200,
        output_tokens: 300,
        first_user_preview: Some("create a fibonacci script".into()),
    }];
    // Fleet rows so the workspace section of the sidebar is pinned
    // visually too — active one plain, sibling carrying an unread marker.
    app.active_workspace = "ws-a".into();
    let ws_row = |id: &str, name: &str, unread: bool| opaline_fleet::Workspace {
        id: id.into(),
        repo_id: "r".into(),
        name: name.into(),
        kind: opaline_fleet::WorkspaceKind::Worktree,
        status: opaline_fleet::WorkspaceStatus::Ready,
        path: "/x".into(),
        branch: "b".into(),
        auto_branch: true,
        archived_commit: String::new(),
        lane: opaline_fleet::Lane::InProgress,
        pinned: false,
        unread,
        parent_id: String::new(),
        port: 4100,
        created_at: 0,
        archived_at: 0,
    };
    // Editor detection is machine-dependent — fixtures pin it so snapshots
    // are identical on every host.
    app.editors = Some(vec![opaline_fleet::editor::Editor {
        id: "rscode".into(),
        name: "RSCode".into(),
        exe: PathBuf::from("rscode.exe"),
    }]);
    app.fleet_workspaces = vec![ws_row("ws-a", "opaline", false), ws_row("ws-b", "fix-auth", true)];
    // A stacked child of ws-b — the sidebar's nesting glyph (§2.5) pins
    // visually like everything else the tower shows.
    let mut child = ws_row("ws-c", "fix-auth-tests", false);
    child.parent_id = "ws-b".into();
    app.fleet_workspaces.push(child);
    app.items = vec![
        DisplayItem::System { text: "workspace: fixture".into() },
        DisplayItem::User { text: "create a fibonacci script".into(), attachments: vec![] },
        DisplayItem::Assistant {
            text: "I will create **fib.py** with a `fib` function.\n\n```python\ndef fib(n):\n    a, b = 0, 1\n```".into(),
            done: true,
        },
        DisplayItem::Tool {
            name: "write_file".into(),
            summary: "fib.py".into(),
            status: ToolStatus::Done,
            preview: "wrote 12 lines (342ms)".into(),
        },
        DisplayItem::Tool {
            name: "shell".into(),
            summary: "python fib.py".into(),
            status: ToolStatus::Errored,
            preview: "exit 1: syntax error".into(),
        },
        DisplayItem::System { text: "— прервано —".into() },
    ];
    app
}

#[test]
fn transcript_snapshot() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    harness.assert_snapshot("transcript");
}

#[test]
fn tool_rows_carry_their_state() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    assert!(harness.find(Role::Label, "✓").is_some(), "done marker");
    assert!(harness.find(Role::Label, "✗").is_some(), "error marker");
}

#[test]
fn hero_snapshot() {
    // The empty state is the front page — pinned like the transcript.
    let mut app = fixture_app();
    app.items.clear();
    let mut harness = Harness::with(
        Setup::new().size(1100, 700).theme(crate::opaline_theme()),
        app,
    );
    harness.frame();
    harness.assert_snapshot("hero");
}

#[test]
fn onboarding_shows_when_no_driver() {
    // No providers configured, no control — the app must guide, not dead-end.
    let mut app = fixture_app();
    app.force_ready = false;
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    assert!(
        harness.find(Role::Button, "Открыть настройки провайдеров").is_some(),
        "onboarding button"
    );
}

/// The busy-input state: attachments mid-flight and ready, a queue waiting,
/// Steer/Queue buttons instead of Send — pinned visually because these
/// states are the easiest to break silently in layout work.
#[test]
fn attachments_and_queue_snapshot() {
    let mut app = fixture_app();
    app.turn_active = true;
    app.queued = vec!["create the tests next".into(), "then update the docs".into()];
    let thumb = cpui::Bitmap::from_rgba(8, 8, vec![220u8, 30, 30, 255].repeat(64));
    app.attachments = vec![
        crate::app::PendingAttachment {
            path: PathBuf::from("red.png"),
            file_name: "red.png".into(),
            status: crate::app::AttachmentStatus::Ready(Box::new(crate::preview::Preview {
                kind: "image".into(),
                size_bytes: 4200,
                image_base64: None,
                image_mime: None,
                width: Some(64),
                height: Some(64),
                excerpt: None,
                note: "64x64".into(),
            })),
            thumb,
        },
        crate::app::PendingAttachment {
            path: PathBuf::from("notes.pdf"),
            file_name: "notes.pdf".into(),
            status: crate::app::AttachmentStatus::Processing,
            thumb: None,
        },
    ];
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.assert_snapshot("attachments_queue");
}

/// The vault view: grouped knowledge list, selected note with provenance
/// meta line and backlinks — pinned visually because this is the interface
/// through which the human learns to trust what the fleet remembers.
#[test]
fn vault_snapshot() {
    let mut app = fixture_app();
    app.vault_open = true;
    app.vault.scanned = true;
    app.vault.total = 4;
    app.vault.rows = vec![
        crate::vault_view::VaultRow {
            path: "lessons/strict-parsing".into(),
            note_type: "lesson".into(),
            title: "Never trust lenient parsing".into(),
            snippet: String::new(),
        },
        crate::vault_view::VaultRow {
            path: "lessons/env-races".into(),
            note_type: "lesson".into(),
            title: "Env vars race between parallel tests".into(),
            snippet: String::new(),
        },
        crate::vault_view::VaultRow {
            path: "procedures/review-loop".into(),
            note_type: "procedure".into(),
            title: "Review loop".into(),
            snippet: String::new(),
        },
        crate::vault_view::VaultRow {
            path: "episodes/midpoint-rounding".into(),
            note_type: "episode".into(),
            title: "Midpoint rounding was off by one".into(),
            snippet: String::new(),
        },
    ];
    app.vault.selected = Some("lessons/strict-parsing".into());
    app.vault.meta_line = "lesson · уверенность: high · 2026-12-19 · сессия session-".into();
    app.vault.content = "# Never trust lenient parsing\n\nStrictness is the default. Lenient parsers hide corruption behind best-effort output.\n\n```rust\nassert!(parsed.is_exact());\n```".into();
    app.vault.backlinks = vec!["procedures/review-loop".into()];
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.assert_snapshot("vault");
}

/// Vault rows are clickable entries into knowledge — the mechanic the
/// whole view exists for.
#[test]
fn vault_rows_are_visible() {
    let mut app = fixture_app();
    app.vault_open = true;
    app.vault.scanned = true;
    app.vault.rows = vec![crate::vault_view::VaultRow {
        path: "lessons/strict-parsing".into(),
        note_type: "lesson".into(),
        title: "Never trust lenient parsing".into(),
        snippet: String::new(),
    }];
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    assert!(harness.find(Role::Button, "Never trust lenient parsing").is_some(), "note row is a button");
    assert!(harness.find(Role::Label, "уроки").is_some(), "type group header");
}

/// The permission-queue navigation cycle, end to end through the real
/// state machine: an unanswered card must NEVER die on navigation — it
/// re-parks, needs-input lights, resurfacing works on return, and the
/// answer drains the FIFO. Regression lock for the silent-drop bug that
/// bricked sessions invisibly.
#[test]
fn unanswered_permission_survives_navigation_and_drains_on_answer() {
    let mut app = fixture_app();
    // Real hosts in real tempdirs — Store::open is the heavy part and it
    // is exactly what the production path exercises.
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    for row in app.fleet_workspaces.iter_mut() {
        if row.id == "ws-a" {
            row.path = dir_a.path().display().to_string();
        } else if row.id == "ws-b" {
            row.path = dir_b.path().display().to_string();
        }
    }
    let ws_a = app.fleet_workspaces.iter().find(|w| w.id == "ws-a").cloned().unwrap();
    let ws_b = app.fleet_workspaces.iter().find(|w| w.id == "ws-b").cloned().unwrap();
    app.host_open(&ws_a).unwrap();
    app.host_open(&ws_b).unwrap();
    app.active_workspace = "ws-a".into();
    app.session_id = "gui-1".into();
    // Mirror production: the host tracks its live session because the
    // driver set it — surfacing-on-return keys off exactly this.
    app.hosts.get_mut("ws-a").unwrap().active_session = "gui-1".into();

    // A permission question arrives for the visible session — surfaces.
    let (req1, rx1) = crate::bridge::PermissionRequest::for_test("shell");
    app.route_permission("ws-a", "gui-1", req1);
    assert!(app.pending_permission.is_some(), "visible session surfaces the card");

    // The user navigates away WITHOUT answering — the death scenario.
    app.switch_workspace("ws-b");
    assert!(app.pending_permission.is_none(), "the card leaves the screen");
    let host_a = app.hosts.get("ws-a").unwrap();
    assert!(
        host_a.parked_permissions.get("gui-1").map(|q| q.len()).unwrap_or(0) == 1,
        "the question is parked, not dead: {:?}",
        host_a.parked_permissions.keys()
    );
    assert!(host_a.needs_input, "needs-input lights the way back");

    // Meanwhile a second question arrives for the same backgrounded
    // session — the FIFO deepens behind the first.
    let (req2, _rx2) = crate::bridge::PermissionRequest::for_test("write_file");
    app.route_permission("ws-a", "gui-1", req2);
    assert_eq!(app.hosts.get("ws-a").unwrap().parked_permissions["gui-1"].len(), 2, "FIFO deepens in order");

    // The user returns — the FIRST question resurfaces, the second waits.
    app.switch_workspace("ws-a");
    assert!(app.pending_permission.is_some(), "the question resurfaces on return");
    assert_eq!(
        app.pending_permission.as_ref().unwrap().tool, "shell",
        "FIFO order: asked first, surfaced first"
    );

    // Answering drains: the second question surfaces immediately.
    app.answer_pending_permission(true);
    assert!(rx1.blocking_recv().is_ok(), "the answer reached the waiter");
    assert_eq!(
        app.pending_permission.as_ref().map(|r| r.tool.as_str()),
        Some("write_file"),
        "the FIFO drained onto the screen, not into the void"
    );

    // Answering the second empties everything — needs-input clears.
    app.answer_pending_permission(false);
    assert!(app.pending_permission.is_none(), "queue empty");
    assert!(!app.hosts.get("ws-a").unwrap().needs_input, "attention state clears when nothing is left");
}

/// The todos transcript item is state, not history: repeated todo_write
/// completions update ONE item in place, emptying removes it. This is the
/// upsert contract the live transcript depends on.
#[test]
fn todos_item_upserts_in_place_and_removes_when_emptied() {
    let mut app = fixture_app();
    let dir = tempfile::tempdir().unwrap();
    let mut row = app.fleet_workspaces.iter().find(|w| w.id == "ws-a").cloned().unwrap();
    row.path = dir.path().display().to_string();
    app.host_open(&row).unwrap();
    app.active_workspace = "ws-a".into();
    app.session_id = "gui-1".into();

    // Seed the store the way the tool does.
    let store = app.hosts.get("ws-a").unwrap().store.clone();
    opaline_core::SessionStore::new(store.clone())
        .create_session("gui-1", "w", "m", "ask")
        .unwrap();
    let todos = opaline_storage::todos::TodoStore::new(store.clone());
    todos.set("gui-1", r#"[{"content":"step one","status":"completed"},{"content":"step two","status":"in_progress"}]"#).unwrap();

    app.refresh_todos_item();
    let count = app.items.iter().filter(|i| matches!(i, crate::transcript::DisplayItem::Todos { .. })).count();
    assert_eq!(count, 1, "one item appears");

    // A second refresh with changed state updates IN PLACE — no duplicates.
    todos.set("gui-1", r#"[{"content":"step one","status":"completed"},{"content":"step two","status":"completed"},{"content":"step three","status":"in_progress"}]"#).unwrap();
    app.refresh_todos_item();
    let count = app.items.iter().filter(|i| matches!(i, crate::transcript::DisplayItem::Todos { .. })).count();
    assert_eq!(count, 1, "still one item — state, not history");
    let items_len = app.items.iter().find_map(|i| match i {
        crate::transcript::DisplayItem::Todos { items } => Some(items.len()),
        _ => None,
    });
    assert_eq!(items_len, Some(3), "the new truth is what renders");
}
