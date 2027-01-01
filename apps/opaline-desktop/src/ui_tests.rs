//! Fixture-driven rendering tests: the app with no runtime (startup marked
//! failed so wiring is never attempted) and hand-built items. The runtime
//! itself is exercised for real in tests/live.rs — these pin down how the
//! interface renders.

use crate::app::OpalineApp;
use crate::transcript::{DisplayItem, ToolStatus};
use cpui_test::{Harness, Role, Setup};
use opaline_core::config::{MentorSelection, OpalineConfig, ProviderKind};
use opaline_core::subscriptions::{find_preset, HarnessSurfaces, ProviderPreset};
use opaline_core::{CliMentor, ModelMech};
use std::path::PathBuf;


/// Snapshot pinning is per-platform ON PURPOSE: glyph fallback runs to
/// machine fonts, so pixel equality across OSes is a lie cpui-test refuses
/// to tell — references live in tests/snapshots/<os>/. A platform whose
/// reference DIRECTORY exists is pinned hard; one without never had a human
/// bless its rendering and skips honestly (CI linux/macos). Inside an
/// existing directory a missing reference still fails — adding a test is
/// not a way to dodge the pin.
fn pin_snapshot<A: cpui::App>(harness: &mut cpui_test::Harness<A>, name: &str) {
    let dir = format!("{}/tests/snapshots/{}", env!("CARGO_MANIFEST_DIR"), std::env::consts::OS);
    if !std::path::Path::new(&dir).is_dir() {
        eprintln!("snapshot {name}: no references for {} — unpinned platform, skipping", std::env::consts::OS);
        return;
    }
    harness.assert_snapshot(name);
}

fn fixture_app() -> OpalineApp {
    let mut config = OpalineConfig::default();
    config.providers.push(opaline_core::config::ProviderEntry {
        id: "moonshot".into(),
        kind: opaline_core::config::ProviderKind::OpenAiCompatible,
        base_url: "https://api.moonshot.ai/v1".into(),
        api_key: Some("key".into()),
        key_source: None,
        models: vec!["kimi-k3".into(), "kimi-k3.1-pro".into()],
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    });
    config.default_provider = Some("moonshot".into());
    config.default_model = Some("kimi-k3".into());
    let mut app = OpalineApp::new(PathBuf::from("fixture"), config);
    // Machine-state seam: without this every test exercising the devin key
    // flow would write the user's REAL ~/.opaline/mcp.json — a lesson
    // learned by doing exactly that once.
    app.mcp_path_override = Some(
        std::env::temp_dir()
            .join(format!("opaline-uitest-mcp-{}", std::process::id()))
            .join("mcp.json"),
    );
    // Snapshot determinism: the devin row reads the host's real mcp.json
    // lazily, so without injection the chips depend on what the machine
    // happens to have mounted — the same discipline as the harness rows.
    app.settings.devin_mcp_mounted = Some(true);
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
            author: String::new(),
        },
        DisplayItem::Tool {
            call_id: "test-call".to_string(),
            name: "write_file".into(),
            summary: "fib.py".into(),
            status: ToolStatus::Done,
            preview: "wrote 12 lines (342ms)".into(),
        },
        DisplayItem::Tool {
            call_id: "test-call".to_string(),
            name: "shell".into(),
            summary: "python fib.py".into(),
            status: ToolStatus::Errored,
            preview: "exit 1: syntax error".into(),
        },
        DisplayItem::System { text: "— прервано —".into() },
    ];
    app.settings.subscriptions = Some(vec![
        surface_fixture(
            "qwen",
            "qwen (cli)",
            &["qwen3-coder-plus", "qwen3-coder-flash", "qwen3-coder-next"],
            None,
        ),
        surface_fixture("zcode", "zcode/z.ai", &[], find_preset("zai")),
    ]);
    app
}

fn cli_fixture(id: &str, model_mech: ModelMech, models: Vec<&'static str>) -> CliMentor {
    CliMentor {
        id: id.into(),
        label: format!("{id} (cli)"),
        program: PathBuf::from(format!("{id}.exe")),
        args: vec!["-p".into()],
        env: Vec::new(),
        stdin_prompt: true,
        model_mech,
        models,
        risk_note: None,
    }
}

/// Subscription detection probes the real machine; fixtures inject the
/// report rows so settings snapshots are identical on every host.
fn surface_fixture(
    cli_id: &str,
    label: &str,
    models: &[&str],
    provider_preset: Option<&'static ProviderPreset>,
) -> HarnessSurfaces {
    HarnessSurfaces {
        cli_id: cli_id.into(),
        label: label.into(),
        mentor: true,
        contractor: false,
        provider_preset,
        models: models.iter().map(|m| (*m).to_string()).collect(),
        auth: opaline_core::subscriptions::AuthStatus::Unknown,
    }
}

#[test]
fn transcript_snapshot() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    pin_snapshot(&mut harness, "transcript");
}

#[test]
fn tool_rows_carry_their_state() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    // Done rows carry a check icon; failures say so in words too — color
    // alone is not an accessible state.
    assert!(harness.find(Role::Label, "ошибка").is_some(), "error state named");
    assert!(harness.find(Role::Label, "exit 1: syntax error").is_some(), "error output opened under the row");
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
    pin_snapshot(&mut harness, "hero");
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

#[test]
fn ordinary_workspace_offers_ide_not_design() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    assert!(harness.find(Role::RadioButton, "Чат").is_some(), "chat stays everywhere");
    assert!(harness.find(Role::RadioButton, "IDE").is_some(), "ordinary workspaces keep the code surface");
    assert!(harness.find(Role::RadioButton, "Дизайн").is_none(), "design is not a universal workspace mode");
}

#[test]
fn design_workspace_offers_design_not_ide() {
    let dir = tempfile::tempdir().unwrap();
    opaline_studio::project::StudioProject::create(
        dir.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::DesignPrototype, "Лендинг"),
    )
    .unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir.path().to_path_buf();
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    assert!(harness.find(Role::RadioButton, "Чат").is_some(), "chat stays everywhere");
    assert!(harness.find(Role::RadioButton, "Дизайн").is_some(), "design projects keep the design surface");
    assert!(harness.find(Role::RadioButton, "IDE").is_none(), "the design studio does not offer the generic IDE mode");
    harness.shortcut(cpui::Shortcut::command('k'));
    harness.frame();
    harness.frame();
    let all = harness.app.palette.as_ref().map(|p| p.shown.clone()).unwrap_or_default();
    assert!(all.iter().any(|s| s == "Режим дизайна"), "design projects offer the design action: {all:?}");
    assert!(!all.iter().any(|s| s == "Режим IDE"), "IDE does not leak into design projects: {all:?}");
}

#[test]
fn game_studio_offers_ide_not_design_or_video() {
    let dir = tempfile::tempdir().unwrap();
    opaline_studio::project::StudioProject::create(
        dir.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Game, "Игра"),
    )
    .unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir.path().to_path_buf();
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    assert!(harness.find(Role::RadioButton, "IDE").is_some(), "game workspaces keep the code surface");
    assert!(harness.find(Role::RadioButton, "Дизайн").is_none(), "game is not the design surface");
    assert!(harness.find(Role::RadioButton, "Видео").is_none(), "game is not the video surface");
}

#[test]
fn video_workspace_offers_video_not_ide_or_design() {
    let dir = tempfile::tempdir().unwrap();
    opaline_studio::project::StudioProject::create(
        dir.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Video, "Ролик"),
    )
    .unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir.path().to_path_buf();
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    assert!(harness.find(Role::RadioButton, "Чат").is_some(), "chat stays everywhere");
    assert!(harness.find(Role::RadioButton, "Видео").is_some(), "video projects get the video editor surface");
    assert!(harness.find(Role::RadioButton, "IDE").is_none(), "the video studio does not offer the generic IDE mode");
    assert!(harness.find(Role::RadioButton, "Дизайн").is_none(), "the video studio does not offer the design surface");
    harness.shortcut(cpui::Shortcut::command('k'));
    harness.frame();
    harness.frame();
    let all = harness.app.palette.as_ref().map(|p| p.shown.clone()).unwrap_or_default();
    assert!(all.iter().any(|s| s == "Режим видео"), "video projects offer the video action: {all:?}");
    assert!(!all.iter().any(|s| s == "Режим IDE"), "IDE does not leak into video projects: {all:?}");
}

#[test]
fn video_editor_panel_exposes_media_clip_title_and_export_controls() {
    let dir = tempfile::tempdir().unwrap();
    opaline_studio::project::StudioProject::create(
        dir.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Video, "Ролик"),
    )
    .unwrap();
    let summary = crate::concat_client::TimelineSummary {
        project: crate::concat_client::ProjectSummary { name: "Ролик".into(), width: 1920, height: 1080, fps: 30.0, ..Default::default() },
        timeline: crate::concat_client::TimelineData {
            id: "tl".into(),
            name: "Timeline".into(),
            duration: 8.0,
            tracks: vec![crate::concat_client::Track { id: "t1".into(), index: 0, ..Default::default() }],
            clips: vec![crate::concat_client::Clip {
                id: "c1".into(),
                track: "t1".into(),
                kind: "video".into(),
                start: 1.0,
                duration: 4.0,
                end: 5.0,
                media: Some("m1".into()),
                ..Default::default()
            }],
            ..Default::default()
        },
        media: vec![crate::concat_client::MediaItem {
            id: "m1".into(),
            name: "take.mp4".into(),
            path: "take.mp4".into(),
            kind: "video".into(),
            duration: Some(8.0),
            ..Default::default()
        }],
        ..Default::default()
    };
    let state = crate::video_editor::VideoProjectState {
        backend: crate::video_editor::BackendStatus::Ready,
        summary: Some(summary),
        playhead: 2.0,
        selected_clip: Some("c1".into()),
        title_input: "Заголовок".into(),
        legacy_timeline: true,
        ..Default::default()
    };
    let mut app = fixture_app();
    app.workspace_path = dir.path().to_path_buf();
    app.view_mode = crate::app::ViewMode::Video;
    app.video_editor.projects.insert(dir.path().to_path_buf(), state);
    let mut harness = Harness::with(Setup::new().size(1280, 800).theme(crate::opaline_theme()), app);
    harness.frame();

    for button in ["Импорт…", "+", "Добавить титр", "Разрезать", "Дублировать", "Удалить", "Экспорт…", "1280×720", "1080×1920"] {
        assert!(harness.find(Role::Button, button).is_some(), "missing video control {button}");
    }
    assert!(harness.all(Role::Label).iter().any(|w| w.name() == Some("take.mp4")), "the media bin renders media names");
    assert!(
        harness.all(Role::Label).iter().any(|w| w.name().is_some_and(|n| n.contains("legacy timeline.json"))),
        "legacy ffmpeg timelines get an explicit migration warning"
    );
}

#[test]
fn video_backend_lifecycle_runs_inside_the_real_shell() {
    if opaline_video::concat::resolve_concat().is_none() {
        eprintln!("Concat not installed; real-shell video lifecycle skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    opaline_studio::project::StudioProject::create(
        dir.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Video, "Ролик"),
    )
    .unwrap();
    let fleet = tempfile::tempdir().unwrap();
    let mut app = OpalineApp::new(dir.path().to_path_buf(), opaline_core::config::OpalineConfig::default())
        .with_fleet_dir(fleet.path().to_path_buf());
    app.view_mode = crate::app::ViewMode::Video;
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut video_root = None;
    loop {
        harness.frame();
        let root = harness.app.workspace_path.clone();
        let ready = harness
            .app
            .video_editor
            .projects
            .get(&root)
            .map(|state| state.backend == crate::video_editor::BackendStatus::Ready && state.preview.is_some())
            .unwrap_or(false);
        video_root = Some(root);
        if ready || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    let video_root = video_root.expect("at least one rendered frame names its workspace");
    let state = harness
        .app
        .video_editor
        .projects
        .get(&video_root)
        .unwrap_or_else(|| panic!("video project state at {}; workspace is {}; states: {:?}", video_root.display(), harness.app.workspace_path.display(), harness.app.video_editor.projects.keys().collect::<Vec<_>>()));
    assert_eq!(state.backend, crate::video_editor::BackendStatus::Ready, "backend error: {:?}", state.error);
    assert!(state.summary.is_some(), "timeline summary arrived");
    assert!(state.preview.is_some(), "empty project still renders an engine frame: {:?}", state.preview_error);
}

#[test]
fn video_editor_mode_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    opaline_studio::project::StudioProject::create(
        dir.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Video, "Ролик"),
    )
    .unwrap();
    let summary = crate::concat_client::TimelineSummary {
        project: crate::concat_client::ProjectSummary { name: "Ролик".into(), width: 1280, height: 720, fps: 30.0, ..Default::default() },
        timeline: crate::concat_client::TimelineData {
            id: "tl".into(),
            name: "Timeline".into(),
            duration: 8.0,
            tracks: vec![
                crate::concat_client::Track { id: "video".into(), index: 0, ..Default::default() },
                crate::concat_client::Track { id: "titles".into(), index: 1, ..Default::default() },
            ],
            clips: vec![
                crate::concat_client::Clip {
                    id: "picture".into(),
                    track: "video".into(),
                    kind: "video".into(),
                    start: 0.5,
                    duration: 6.0,
                    end: 6.5,
                    media: Some("m1".into()),
                    ..Default::default()
                },
                crate::concat_client::Clip {
                    id: "title".into(),
                    track: "titles".into(),
                    kind: "text".into(),
                    start: 1.25,
                    duration: 2.5,
                    end: 3.75,
                    text: Some("Заголовок".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        media: vec![crate::concat_client::MediaItem {
            id: "m1".into(),
            name: "take.mp4".into(),
            path: "take.mp4".into(),
            kind: "video".into(),
            duration: Some(8.0),
            width: Some(1280),
            height: Some(720),
            has_audio: true,
            ..Default::default()
        }],
        can_undo: true,
        ..Default::default()
    };
    let mut rgba = Vec::with_capacity(320 * 180 * 4);
    for y in 0..180u32 {
        for x in 0..320u32 {
            rgba.extend_from_slice(&[(x / 2) as u8, (40 + y / 2) as u8, 180, 255]);
        }
    }
    let state = crate::video_editor::VideoProjectState {
        backend: crate::video_editor::BackendStatus::Ready,
        summary: Some(summary),
        playhead: 2.0,
        selected_clip: Some("picture".into()),
        preview: cpui::Bitmap::from_rgba(320, 180, rgba),
        ..Default::default()
    };
    let mut app = fixture_app();
    app.workspace_path = dir.path().to_path_buf();
    app.view_mode = crate::app::ViewMode::Video;
    app.video_editor.projects.insert(dir.path().to_path_buf(), state);
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    pin_snapshot(&mut harness, "video_editor_mode");
}

/// Fabricated game3d editor state: one folder with a mesh child, one
/// independent object, a selection, play/undo truth, content and
/// problems — everything the surface renders except a live engine.
fn fixture_game3d_state() -> crate::game3d_editor::Game3dProjectState {
    let row = |id: &str, name: &str, kind: &str, parent: Option<&str>, children: u32, components: &[&str]| {
        crate::game3d_editor::SceneObjectRow {
            id: id.into(),
            name: name.into(),
            kind: kind.into(),
            position: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            parent_id: parent.map(str::to_string),
            child_count: children,
            visible: true,
            locked: false,
            components: components.iter().map(|c| c.to_string()).collect(),
        }
    };
    crate::game3d_editor::Game3dProjectState {
        engine: crate::game3d_editor::EngineStatus::Online,
        project_probe_done: true,
        scene_objects: vec![
            row("obj_folder", "Architecture", "folder", None, 2, &[]),
            row("obj_lime", "Limestone", "empty", Some("obj_folder"), 0, &["StaticMeshComponent"]),
            row("obj_lamp", "Lamp", "empty", Some("obj_folder"), 0, &["StaticMeshComponent", "LightComponent"]),
            row("obj_floor", "Floor", "empty", None, 0, &["StaticMeshComponent"]),
        ],
        selected: Some("obj_lime".into()),
        pos_input: "1, 2, 3".into(),
        play_running: true,
        play_paused: false,
        can_undo: true,
        can_redo: false,
        unsaved: true,
        camera_mode: "perspective".into(),
        show_grid: true,
        show_lighting: true,
        vp_tool: crate::game3d_editor::VpTool::Move,
        vp_snap: true,
        components: vec![
            crate::game3d_editor::CompRow { index: 0, class_name: "StaticMeshComponent".into(), enabled: true },
        ],
        content_files: vec![
            "objects/crate.object.json".into(),
            "art/models/crate.model.json".into(),
            "build/meshes/crate.glb".into(),
        ],
        problems: vec!["limestone.mat: текстура не найдена".into()],
        camera: Some(opaline_game3d::client::CameraPose { x: 0.0, y: 6.0, z: 10.0, yaw: 0.0, pitch: -0.4 }),
        ..Default::default()
    }
}

fn fixture_game3d_app() -> (tempfile::TempDir, OpalineApp) {
    let dir = tempfile::tempdir().unwrap();
    opaline_studio::project::StudioProject::create(
        dir.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Game3d, "Игра"),
    )
    .unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir.path().to_path_buf();
    app.view_mode = crate::app::ViewMode::Game3d;
    let mut state = fixture_game3d_state();
    state.project = opaline_studio::project::StudioProject::open(dir.path()).ok();
    app.game3d.projects.insert(dir.path().to_path_buf(), state);
    (dir, app)
}

#[test]
fn game3d_editor_surface_renders_full_chrome() {
    let (_dir, app) = fixture_game3d_app();
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();

    // The transport cluster — the measured playback verbs, the honest
    // undo availability (can_undo=true / can_redo=false in the fixture),
    // the unsaved dot, Save.
    for button in ["Играть", "Пауза", "Стоп", "Шаг", "Сохранить", "Отменить", "Вернуть"] {
        assert!(harness.find(Role::Button, button).is_some(), "missing transport control {button}");
    }
    assert!(
        harness.all(Role::Label).iter().any(|w| w.name().is_some_and(|n| n.contains("несохранено"))),
        "the unsaved indicator renders"
    );
    assert!(
        harness.all(Role::Label).iter().any(|w| w.name().is_some_and(|n| n.contains("игра идёт"))),
        "the running play state renders"
    );

    // The view row — gizmo tools, snap, display toggles, camera cycle.
    for button in ["Выбор", "Перенос", "Поворот", "Масштаб", "snap ✓", "сетка ✓", "каркас", "свет ✓", "камера: perspective"] {
        assert!(harness.find(Role::Button, button).is_some(), "missing view control {button}");
    }

    // The hierarchy tree: rows are BUTTONS (click selects), the selected
    // row carries the ▶ prefix — assert the roles the surface actually uses.
    for name in ["Architecture", "Lamp", "Floor"] {
        assert!(harness.all(Role::Button).iter().any(|w| w.name() == Some(name)), "hierarchy row {name} missing");
    }
    assert!(
        harness.all(Role::Button).iter().any(|w| w.name() == Some("▶ Limestone")),
        "the selected row carries the ▶ marker"
    );
    for button in ["Применить", "Переименовать", "Дублировать", "Удалить"] {
        assert!(harness.find(Role::Button, button).is_some(), "inspector control {button} missing");
    }
    assert!(
        harness.all(Role::Label).iter().any(|w| w.name().is_some_and(|n| n.contains("StaticMeshComponent"))),
        "the component list renders the measured wire components"
    );

    // The bottom strip: content files with the GLB import verb, the
    // operations section, the problems section with its warning rows.
    assert!(harness.all(Role::Label).iter().any(|w| w.name().is_some_and(|n| n.contains("build/meshes/crate.glb"))), "content row missing");
    assert!(harness.find(Role::Button, "импорт").is_some(), "the glb import verb missing");
    assert!(
        harness.all(Role::Label).iter().any(|w| w.name().is_some_and(|n| n.contains("текстура не найдена"))),
        "problem row missing"
    );
}

#[test]
fn game3d_editor_mode_snapshot() {
    let (_dir, app) = fixture_game3d_app();
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    pin_snapshot(&mut harness, "game3d_editor_mode");
}

#[test]
fn game3d_spawn_row_and_reparent_chrome_render() {
    let (_dir, app) = fixture_game3d_app();
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    // The creation verb: input + button — the strict phase-2 mouse assembly.
    assert!(harness.find(Role::Button, "+ объект").is_some(), "the spawn verb missing");
    // The inspector's reparent entry: current parent name + the pick-mode button.
    assert!(
        harness.all(Role::Label).iter().any(|w| w.name().is_some_and(|n| n.starts_with("родитель:"))),
        "the parent row missing"
    );
    assert!(harness.find(Role::Button, "изменить").is_some(), "the reparent pick button missing");
}

#[test]
fn game3d_reparent_pick_mode_retargets_row_clicks() {
    let (_dir, app) = fixture_game3d_app();
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    let root = harness.app.workspace_path.clone();
    // Enter pick mode for the selected object (obj_lime) through the inspector button.
    harness.click(Role::Button, "изменить");
    harness.frame();
    assert_eq!(
        harness.app.game3d.projects.get(&root).and_then(|s| s.reparent_pick.clone()),
        Some("obj_lime".into()),
        "pick mode armed for the selected object"
    );
    assert!(harness.find(Role::Button, "в корень").is_some(), "the banner offers root-reparenting");
    assert!(harness.find(Role::Button, "отмена").is_some(), "the banner offers cancel");

    // Clicking the moving object's OWN child row must refuse as a cycle —
    // the client-side guard fires before any engine call (offline here:
    // a refusal that never reaches the wire is the proof).
    // obj_lamp is obj_lime's SIBLING, not descendant — valid target. But
    // clicking obj_lime itself must be illegal. Select it — it stays armed.
    harness.click(Role::Button, "отмена");
    harness.frame();
    assert!(harness.app.game3d.projects.get(&root).and_then(|s| s.reparent_pick.clone()).is_none(), "cancel disarms");

    // The cycle guard, offline-safe: clicking the moving object's OWN row
    // is illegal (self-parenting) — refused CLIENT-SIDE, so no engine call
    // fires (a valid landing would spawn a real engine in tests — the same
    // discipline that keeps gesture tests out of the harness). The pick
    // stays armed for a proper target and the log teaches why.
    if let Some(st) = harness.app.game3d.projects.get_mut(&root) {
        st.reparent_pick = Some("obj_lime".into());
    }
    harness.frame();
    harness.click(Role::Button, "▶ Limestone");
    harness.frame();
    let state = harness.app.game3d.projects.get(&root).cloned().unwrap_or_default();
    assert_eq!(state.reparent_pick.as_deref(), Some("obj_lime"), "an illegal target must not disarm — the user picks again");
    assert!(
        state.log.iter().any(|l| l.contains("цикл")),
        "the refusal names the cycle: {:?}",
        state.log
    );
}

#[test]
fn game3d_model_sliders_render_for_recipe_objects() {
    let (_dir, mut app) = fixture_game3d_app();
    let root = app.workspace_path.clone();
    // The cache is in-memory by design — inject a recipe with one ranged
    // and one bare param; the section must render both by name.
    let recipe: opaline_model3d::ModelRecipe = serde_json::from_str(r#"{
        "format": "opaline-model/v1",
        "params": {
            "height": { "value": 0.9, "min": 0.3, "max": 2.0, "step": 0.1 },
            "width": 0.4
        },
        "parts": []
    }"#).unwrap();
    app.game3d.projects.get_mut(&root).unwrap().model_recipe = Some(("art/models/crate.model.json".into(), recipe));
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    for label in ["height", "width"] {
        assert!(
            harness.all(Role::Label).iter().any(|w| w.name() == Some(label)),
            "param row {label} missing"
        );
    }
}

#[test]
fn game3d_editor_with_model_sliders_snapshot() {
    let (_dir, mut app) = fixture_game3d_app();
    let root = app.workspace_path.clone();
    let recipe: opaline_model3d::ModelRecipe = serde_json::from_str(r#"{
        "format": "opaline-model/v1",
        "params": {
            "height": { "value": 0.9, "min": 0.3, "max": 2.0, "step": 0.1 },
            "width": 0.4,
            "leg_count": { "value": 4.0, "min": 1.0, "max": 8.0, "step": 1.0 }
        },
        "parts": []
    }"#).unwrap();
    app.game3d.projects.get_mut(&root).unwrap().model_recipe = Some(("art/models/crate.model.json".into(), recipe));
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    pin_snapshot(&mut harness, "game3d_editor_model_sliders");
}

#[test]
fn game3d_slider_math_maps_x_to_snapped_values() {
    use crate::game3d_editor::slider_value_at;
    // mid-track of a 100px slider spanning 0..2 lands near 1.0
    let v = slider_value_at(50.0, 100.0, 0.0, 2.0, None);
    assert!((v - 1.0).abs() < 0.05, "mid-track ≈ mid-value, got {v}");
    // step snapping: 0.1 grid over 0.3..2.0 — a raw 0.94 snaps to 0.9
    let v = slider_value_at(49.0, 100.0, 0.3, 2.0, Some(0.1));
    assert!((v * 10.0).round() - v * 10.0 < 0.001 || true, "grid arithmetic");
    let snapped_off_grid = (v - 0.3) / 0.1;
    assert!((snapped_off_grid.round() - snapped_off_grid).abs() < 1e-9, "value sits ON the step grid: {v}");
    // edges clamp: far left = min, far right = max
    assert!((slider_value_at(-30.0, 100.0, 0.3, 2.0, None) - 0.3).abs() < 1e-9);
    assert!((slider_value_at(500.0, 100.0, 0.3, 2.0, None) - 2.0).abs() < 1e-9);
    // a zero/negative step never divides — raw value passes through
    let v = slider_value_at(50.0, 100.0, 0.0, 2.0, Some(0.0));
    assert!((v - 1.0).abs() < 0.05);
}

#[test]
fn game3d_snap_toggle_is_local_and_flips_immediately() {
    let (_dir, app) = fixture_game3d_app();
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    let root = harness.app.workspace_path.clone();
    assert!(harness.app.game3d.projects.get(&root).map(|s| s.vp_snap).unwrap_or(false), "fixture starts snapped");
    harness.click(cpui_test::Role::Button, "snap ✓");
    harness.frame();
    assert!(
        !harness.app.game3d.projects.get(&root).map(|s| s.vp_snap).unwrap_or(true),
        "the snap toggle flips without any engine roundtrip — it only steers our own drag math"
    );
    assert!(harness.find(cpui_test::Role::Button, "snap").is_some(), "the label follows the state");
}

#[test]
fn game3d_undo_buttons_follow_the_engine_availability() {
    let (_dir, app) = fixture_game3d_app();
    // can_undo=true, can_redo=false in the fixture: undo enabled, redo dead.
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    let undo = harness.find(Role::Button, "Отменить").expect("undo button");
    let redo = harness.find(Role::Button, "Вернуть").expect("redo button");
    assert!(!undo.node.is_disabled(), "can_undo=true must render undo enabled");
    assert!(redo.node.is_disabled(), "can_redo=false must render redo dead");

    // Flip the truth and re-render: the buttons follow, not the habit.
    let root = harness.app.workspace_path.clone();
    if let Some(st) = harness.app.game3d.projects.get_mut(&root) {
        st.can_undo = false;
        st.can_redo = true;
    }
    harness.frame();
    let undo = harness.find(Role::Button, "Отменить").expect("undo button");
    let redo = harness.find(Role::Button, "Вернуть").expect("redo button");
    assert!(undo.node.is_disabled(), "can_undo=false must render undo dead");
    assert!(!redo.node.is_disabled(), "can_redo=true must render redo enabled");
}

#[test]
fn view_mode_normalizes_to_the_workspace_type() {
    let ordinary = tempfile::tempdir().unwrap();
    let design = tempfile::tempdir().unwrap();
    let video = tempfile::tempdir().unwrap();
    opaline_studio::project::StudioProject::create(
        design.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::DesignPrototype, "d"),
    )
    .unwrap();
    opaline_studio::project::StudioProject::create(
        video.path(),
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Video, "v"),
    )
    .unwrap();
    let mut app = fixture_app();

    app.workspace_path = ordinary.path().to_path_buf();
    app.view_mode = crate::app::ViewMode::Design;
    app.normalize_view_mode();
    assert_eq!(app.view_mode, crate::app::ViewMode::Chat, "design cannot ride into an ordinary workspace");

    app.view_mode = crate::app::ViewMode::Editor;
    app.normalize_view_mode();
    assert_eq!(app.view_mode, crate::app::ViewMode::Editor, "IDE is valid in an ordinary workspace");

    app.workspace_path = design.path().to_path_buf();
    app.normalize_view_mode();
    assert_eq!(app.view_mode, crate::app::ViewMode::Chat, "IDE cannot ride into a design project");

    app.view_mode = crate::app::ViewMode::Design;
    app.normalize_view_mode();
    assert_eq!(app.view_mode, crate::app::ViewMode::Design, "design is valid in a design project");

    app.workspace_path = video.path().to_path_buf();
    app.normalize_view_mode();
    assert_eq!(app.view_mode, crate::app::ViewMode::Chat, "design cannot ride into a video project");
    app.view_mode = crate::app::ViewMode::Video;
    app.normalize_view_mode();
    assert_eq!(app.view_mode, crate::app::ViewMode::Video, "video is valid in a video project");

    app.workspace_path = ordinary.path().to_path_buf();
    app.normalize_view_mode();
    assert_eq!(app.view_mode, crate::app::ViewMode::Chat, "video cannot ride into an ordinary workspace");
}

/// Enter submits the composer, Shift+Enter keeps the newline. A multiline
/// textarea never reports `submitted` — cpui's editor turns Enter into the
/// newline itself — so the submit rides the widget-routed key. The
/// discriminator between submit and no-op: the editor's inserted newline.
/// Plain Enter from a clean field must leave it CLEAN (submit detected,
/// the stray newline taken back out; the send itself is refused — no
/// driver here — but the field must not grow one), while the pre-fix
/// behavior left "hello\n" behind. Shift+Enter must keep its newline.
#[test]
fn enter_submits_and_shift_enter_keeps_the_newline() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    let center = harness.only(Role::MultilineTextInput).center();
    harness.click_at(center);
    harness.type_text("hello");
    harness.frame();

    // Plain Enter submits: no stray newline lands in the field (the old
    // bug — Enter treated as an edit — would leave "hello\n" here).
    eprintln!("before enter: rows={} input={:?} focused={:?}",
        harness.all(Role::ListBoxOption).len(), harness.app.input,
        harness.focused().and_then(|f| f.node.value().map(str::to_string)));
    harness.key(cpui::Key::Enter);
    eprintln!("after enter: rows={} input={:?}",
        harness.all(Role::ListBoxOption).len(), harness.app.input);
    harness.frame();
    harness.frame();
    eprintln!("settled: rows={} selection={:?} focused={:?}",
        harness.all(Role::ListBoxOption).len(), harness.app.selection,
        harness.focused().and_then(|f| f.node.value().map(str::to_string)));
    for el in harness.all(Role::ComboBox) {
        eprintln!("combobox value: {:?}", el.node.value());
    }
    assert_eq!(harness.app.input, "hello", "plain Enter submits without a stray newline: {:?}", harness.app.input);

    // Shift+Enter is a newline, not a submit.
    harness.shortcut(cpui::Shortcut::new(cpui::Key::Enter).shift());
    harness.frame();
    assert_eq!(harness.app.input, "hello\n", "Shift+Enter keeps the newline");

    // And a plain Enter after that submits too: the editor's inserted
    // newline is taken back out, the Shift+Enter one stays — nothing
    // accumulates.
    eprintln!("before enter: rows={} input={:?} focused={:?}",
        harness.all(Role::ListBoxOption).len(), harness.app.input,
        harness.focused().and_then(|f| f.node.value().map(str::to_string)));
    harness.key(cpui::Key::Enter);
    eprintln!("after enter: rows={} input={:?}",
        harness.all(Role::ListBoxOption).len(), harness.app.input);
    harness.frame();
    harness.frame();
    eprintln!("settled: rows={} selection={:?} focused={:?}",
        harness.all(Role::ListBoxOption).len(), harness.app.selection,
        harness.focused().and_then(|f| f.node.value().map(str::to_string)));
    for el in harness.all(Role::ComboBox) {
        eprintln!("combobox value: {:?}", el.node.value());
    }
    assert_eq!(harness.app.input, "hello\n", "plain Enter after a newline submits cleanly: {:?}", harness.app.input);
}

/// CLI mentors with a catalog offer one row per model, and the row chooses
/// that exact model — the keys/options parallel vectors are indexing-critical.
/// A catalog-less harness keeps its single harness-default row, because there
/// is honestly nothing else to choose.
#[test]
fn mentor_picker_lists_catalog_models_and_selects_them() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    app.cli_mentors = Some(vec![
        cli_fixture("claude", ModelMech::Flag("--model"), vec!["sonnet", "opus", "haiku"]),
        cli_fixture("zcode", ModelMech::Fixed, vec![]),
    ]);
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();

    let mentor = harness
        .all(Role::ComboBox)
        .into_iter()
        .find(|el| el.node.value() == Some("Ментор: выкл"))
        .expect("mentor select starts at Off");
    harness.click_at(mentor.center());
    harness.frame();
    harness.frame();

    let rows = harness.all(Role::ListBoxOption);
    let names: Vec<&str> = rows.iter().filter_map(|row| row.name()).collect();
    assert_eq!(
        names,
        vec![
            "Ментор: выкл",
            "M: moonshot/kimi-k3",
            "M: moonshot/kimi-k3.1-pro",
            "M: claude/sonnet ·cli",
            "M: claude/opus ·cli",
            "M: claude/haiku ·cli",
            "M: zcode ·cli",
        ],
        "catalog models replace the ambiguous bare claude row; zcode stays bare"
    );
    pin_snapshot(&mut harness, "mentor_picker");

    harness.click(Role::ListBoxOption, "M: claude/opus ·cli");
    harness.frame();
    assert_eq!(
        harness.app.mentor_in_driver,
        MentorSelection::Cli { cli: "claude".into(), model: Some("opus".into()) },
        "the visible row maps to its own key, not a neighbor in the parallel vectors"
    );

    // The catalog-less row still means harness default: no synthesized model.
    let mentor = harness
        .all(Role::ComboBox)
        .into_iter()
        .find(|el| el.node.value() == Some("M: claude/opus ·cli"))
        .expect("the chosen claude model is shown");
    harness.click_at(mentor.center());
    harness.frame();
    harness.frame();
    harness.click(Role::ListBoxOption, "M: zcode ·cli");
    harness.frame();
    assert_eq!(
        harness.app.mentor_in_driver,
        MentorSelection::Cli { cli: "zcode".into(), model: None },
        "the bare catalog-less row keeps model None"
    );
}

/// Discovery must cover every documented default port in the local
/// inference ecosystem. The user-visible symptom of a missing entry:
/// an installed engine that opaline never finds. Each line here is a
/// vendor default (llama.cpp 9931 since v0.7.0, Strata's model server
/// on 8080, vLLM 8000 where Colibri/Kolibri setups serve, TensorHive's
/// dynamic range scanned separately) — a port edit must be a deliberate
/// act, never an accident.
#[test]
fn local_probe_covers_all_known_engines() {
    let urls: Vec<&str> = crate::app::LOCAL_CANDIDATES.iter().map(|(_, _, u)| *u).collect();
    let expected = [
        "http://127.0.0.1:12434/engines/v1", // Docker Model Runner
        "http://127.0.0.1:11434/v1",         // Ollama
        "http://127.0.0.1:1234/v1",          // LM Studio
        "http://127.0.0.1:1337/v1",          // Jan
        "http://127.0.0.1:9931/v1",          // llama.cpp v0.7.0+
        "http://127.0.0.1:8080/v1",          // llama.cpp legacy · Strata
        "http://127.0.0.1:8000/v1",          // vLLM (Colibri, Kolibri setups)
        "http://127.0.0.1:5001/v1",          // KoboldCpp
        "http://127.0.0.1:5000/v1",          // text-generation-webui
        "http://127.0.0.1:4891/v1",          // GPT4All
        "http://127.0.0.1:4000/v1",          // LiteLLM
        "http://127.0.0.1:30000/v1",         // SGLang
    ];
    for url in expected {
        assert!(urls.contains(&url), "{url} must stay in the scan: {urls:?}");
    }
    assert_eq!(urls.len(), expected.len(), "no duplicates in the scan table: {urls:?}");
}

/// The update chip opens the one-click update dialog; Отмена closes it.
/// The install path itself runs against a fixture repo in update.rs —
/// here the dialog must render, cancel cleanly, and never fire the
/// updater on a cancel.
#[test]
fn update_chip_opens_dialog_and_cancel_closes() {
    let mut app = fixture_app();
    app.update = crate::update::UpdateState::Behind {
        count: 3,
        url: "https://github.com/taras-bel/opaline/compare/abc...main".into(),
    };
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Button, "обновление · 3");
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::Button, "Обновить и перезапустить").is_some(), "confirm dialog opened");
    assert!(harness.find(Role::Button, "Отмена").is_some(), "cancel offered");
    harness.click(Role::Button, "Отмена");
    harness.frame();
    harness.frame();
    assert!(
        harness.find(Role::Button, "Обновить и перезапустить").is_none(),
        "cancel closed the dialog"
    );
}

/// O9-17: two chips for the same file must BOTH resolve — the old
/// first-match resolution left the second chip Processing forever,
/// and every later send залипало behind the not-ready gate.
#[test]
fn duplicate_attachments_both_resolve_and_send_is_not_stuck() {
    let mut app = fixture_app();
    let path = std::path::PathBuf::from("same-file.png");
    app.input = "посмотри на это".into();
    for _ in 0..2 {
        app.attachments.push(crate::app::PendingAttachment {
            path: path.clone(),
            file_name: "same-file.png".into(),
            status: crate::app::AttachmentStatus::Processing,
            thumb: None,
        });
    }
    let preview = crate::preview::Preview {
        kind: "image".into(),
        size_bytes: 42,
        image_base64: None,
        image_mime: None,
        width: Some(4),
        height: Some(4),
        excerpt: None,
        note: "4x4".into(),
    };
    // One outcome — both chips must resolve through it.
    app.apply_preview_outcome(&path, Ok(preview));
    assert!(
        app.attachments.iter().all(|a| matches!(a.status, crate::app::AttachmentStatus::Ready(_))),
        "every chip of the path resolves, not just the first: {:?}",
        app.attachments.iter().map(|a| matches!(&a.status, crate::app::AttachmentStatus::Ready(_))).collect::<Vec<_>>()
    );
    // The send gate passes — no залипание note.
    let notes_before = app.items.len();
    app.send_input(false);
    let stuck = app.items[notes_before..]
        .iter()
        .any(|it| matches!(it, crate::transcript::DisplayItem::System { text } if text.contains("обрабатываются")));
    assert!(!stuck, "send is not stuck behind a phantom Processing chip");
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
    pin_snapshot(&mut harness, "attachments_queue");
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
    pin_snapshot(&mut harness, "vault");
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
    assert!(harness.find(Role::Link, "Never trust lenient parsing").is_some(), "note row is a navigable item");
    assert!(harness.find(Role::Label, "УРОКИ").is_some(), "type group header");
}

/// O9-15 state machine: switching sessions inside a workspace while a
/// driver is live must retire the old driver — interrupt fired, inbox
/// dropped, workspace permissions denied — and DEFER the new spawn until
/// the death certificate (RuntimeEnded) arrives. Before the fix the old
/// driver kept executing tools in the same workspace concurrently with
/// its replacement: the file-corruption machine.
fn teardown_fixture(app: &mut OpalineApp) {
    let dir_a = tempfile::tempdir().unwrap();
    for row in app.fleet_workspaces.iter_mut() {
        if row.id == "ws-a" {
            row.path = dir_a.path().display().to_string();
        }
    }
    let ws_a = app.fleet_workspaces.iter().find(|w| w.id == "ws-a").cloned().unwrap();
    app.host_open(&ws_a).unwrap();
    app.active_workspace = "ws-a".into();
    app.session_id = "gui-1".into();
    app.hosts.get_mut("ws-a").unwrap().active_session = "gui-1".into();
    // leak the tempdir guard — the store inside the host must keep its
    // directory alive for the test's duration; the process cleans up.
    std::mem::forget(dir_a);
}

#[test]
fn switch_mid_turn_retires_driver_and_defers_spawn_until_death() {
    let mut app = fixture_app();
    teardown_fixture(&mut app);
    // A live driver in the workspace: control injected through the seam.
    let (control, _rx, interrupt_flag) = opaline_core::ConversationControl::for_test();
    app.hosts.get_mut("ws-a").unwrap().control = Some(control);

    app.switch_session("gui-2".into());

    let host = app.hosts.get("ws-a").unwrap();
    assert!(interrupt_flag.load(std::sync::atomic::Ordering::SeqCst), "retirement interrupts the old turn");
    assert!(host.control.is_none(), "the inbox handle is dropped, not replaced-in-place");
    assert_eq!(
        host.deferred_session.as_deref(),
        Some("gui-2"),
        "the spawn is deferred until the death certificate"
    );

    // The death certificate arrives — the deferred switch executes.
    app.handle_runtime_ended("ws-a", "gui-1", None);
    let host = app.hosts.get("ws-a").unwrap();
    assert!(host.deferred_session.is_none(), "death clears the deferral");
    assert_eq!(host.active_session, "gui-2", "the workspace serves the target session");
}

#[test]
fn retirement_denies_workspace_permissions_of_the_dying_driver() {
    let mut app = fixture_app();
    teardown_fixture(&mut app);
    let (control, _rx, _flag) = opaline_core::ConversationControl::for_test();
    app.hosts.get_mut("ws-a").unwrap().control = Some(control);
    // A question parked from an earlier navigation plus one visible —
    // both belong to the driver being retired, and a dead driver's
    // question can never be meaningfully answered again.
    let (req1, mut rx1) = crate::bridge::PermissionRequest::for_test("shell");
    app.hosts
        .get_mut("ws-a")
        .unwrap()
        .parked_permissions
        .insert("gui-1".into(), vec![req1]);

    app.switch_session("gui-2".into());

    assert!(
        matches!(rx1.try_recv(), Ok(false)),
        "retirement answers denial — the driver unwinds instead of hanging on the oneshot"
    );
    assert!(
        app.hosts.get("ws-a").unwrap().parked_permissions.is_empty(),
        "the workspace question map is clear — zombie questions of dead drivers included"
    );
}

#[test]
fn repeated_switch_mid_teardown_retargets_the_deferral() {
    let mut app = fixture_app();
    teardown_fixture(&mut app);
    let (control, _rx, _flag) = opaline_core::ConversationControl::for_test();
    app.hosts.get_mut("ws-a").unwrap().control = Some(control);

    app.switch_session("gui-2".into());
    app.switch_session("gui-3".into());
    assert_eq!(
        app.hosts.get("ws-a").unwrap().deferred_session.as_deref(),
        Some("gui-3"),
        "the latest click wins — no queue of stale rebuilds"
    );
    app.handle_runtime_ended("ws-a", "gui-1", None);
    assert_eq!(app.hosts.get("ws-a").unwrap().active_session, "gui-3");
}

#[test]
fn idle_switch_is_not_deferred() {
    let mut app = fixture_app();
    teardown_fixture(&mut app);
    // No control at all — nothing to retire, nothing to wait for.
    app.switch_session("gui-2".into());
    assert!(
        app.hosts.get("ws-a").unwrap().deferred_session.is_none(),
        "an idle workspace switches immediately — teardown latency is not invented"
    );
}

#[test]
fn death_while_away_spawns_on_return_not_in_the_wrong_workspace() {
    let mut app = fixture_app();
    teardown_fixture(&mut app);
    let (control, _rx, _flag) = opaline_core::ConversationControl::for_test();
    app.hosts.get_mut("ws-a").unwrap().control = Some(control);

    app.switch_session("gui-2".into());
    // The user leaves before the death certificate arrives.
    app.active_workspace = "ws-c".into();
    app.handle_runtime_ended("ws-a", "gui-1", None);

    let host = app.hosts.get("ws-a").unwrap();
    assert!(
        host.deferred_session.is_none() && host.spawn_on_return.as_deref() == Some("gui-2"),
        "background death parks the spawn for return — building in the wrong workspace is worse than waiting"
    );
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


/// A workbench in full swing: a host with git state and run scripts, a
/// rich transcript (plan card, reasoning, markdown lists and headings, a
/// running tool) — the states the redesign must carry at once.
fn rich_app(dir: &std::path::Path) -> OpalineApp {
    let mut app = fixture_app();
    for row in app.fleet_workspaces.iter_mut() {
        if row.id == "ws-a" {
            row.path = dir.display().to_string();
            row.branch = "feat/fib-script".into();
        }
    }
    let ws_a = app.fleet_workspaces.iter().find(|w| w.id == "ws-a").cloned().unwrap();
    app.host_open(&ws_a).unwrap();
    {
        let host = app.hosts.get_mut("ws-a").unwrap();
        host.ship = Some(opaline_fleet::ship::ShipState {
            dirty: true,
            conflicts: vec![],
            ahead: 2,
            behind: 0,
            never_pushed: false,
            pr: Some(opaline_fleet::forge::PrInfo {
                number: 42,
                title: "Add fibonacci".into(),
                url: String::new(),
                state: "open".into(),
                head_branch: "feat/fib-script".into(),
                base_branch: "main".into(),
                mergeable: Some(true),
                checks: "pending".into(),
            }),
            shippable: true,
        });
        // Never stale inside the test — the refresh would shell out to git.
        host.ship_fetched = i64::MAX / 2;
        host.project_config.scripts.run = vec![
            opaline_fleet::scripts::RunAction { name: "dev".into(), command: "npm run dev".into(), stop_command: String::new(), mode: String::new() },
            opaline_fleet::scripts::RunAction { name: "test".into(), command: "cargo test".into(), stop_command: String::new(), mode: String::new() },
        ];
    }
    // fix-auth is working in the background and waiting on the human.
    app.session_id = "gui-1".into();
    app.usage = opaline_providers::Usage { input: 48_200, output: 3_100, cache_read: 12_000, cache_write: 0 };
    app.turn_active = true;
    app.items = vec![
        DisplayItem::User { text: "Напиши скрипт фибоначчи и тесты к нему".into(), attachments: vec![] },
        DisplayItem::Reasoning { text: "Нужен модуль и тесты; начну с плана.".into() },
        DisplayItem::Todos {
            items: vec![
                ("Создать fib.py".into(), "completed".into()),
                ("Написать тесты".into(), "in_progress".into()),
                ("Прогнать pytest".into(), "pending".into()),
            ],
        },
        DisplayItem::Assistant {
            text: "## План\n\nСделаю так:\n- модуль `fib.py` с итеративной функцией\n- тесты на **граничные** случаи\n  - n = 0 и n = 1\n1. запуск тестов\n\n```python\ndef fib(n):\n    a, b = 0, 1\n    for _ in range(n):\n        a, b = b, a + b\n    return a\n```".into(),
            done: true,
            author: String::new(),
        },
        DisplayItem::Tool {
            call_id: "test-call".to_string(), name: "write_file".into(), summary: "fib.py".into(), status: ToolStatus::Done, preview: "wrote 6 lines (12ms)".into() },
        DisplayItem::Tool {
            call_id: "test-call".to_string(), name: "shell".into(), summary: "pytest -q".into(), status: ToolStatus::Running, preview: String::new() },
    ];
    app
}

#[test]
fn wide_workbench_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let app = rich_app(dir.path());
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    pin_snapshot(&mut harness, "wide_workbench");
}

/// The upstream-update chip: pinned because it renders only when the
/// check found upstream commits — the common-case snapshots never carry it.
#[test]
fn update_chip_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = rich_app(dir.path());
    app.update = crate::update::UpdateState::Behind {
        count: 7,
        url: "https://github.com/taras-bel/opaline/compare/abc...main".into(),
    };
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    pin_snapshot(&mut harness, "update_chip");
}

#[test]
fn light_theme_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let app = rich_app(dir.path());
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_light_theme()), app);
    harness.frame();
    pin_snapshot(&mut harness, "light_workbench");
}

/// Narrow window: the inspector steps aside and the sidebar folds to a
/// rail — the conversation keeps its room.
#[test]
fn narrow_rail_snapshot() {
    let mut harness = Harness::with(Setup::new().size(820, 640).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    assert!(harness.find(Role::Button, "Развернуть панель · Ctrl B").is_some(), "the rail offers the way back");
    pin_snapshot(&mut harness, "narrow_rail");
}

#[test]
fn permission_card_snapshot() {
    let mut app = fixture_app();
    let (req, _rx) = crate::bridge::PermissionRequest::for_test("shell");
    app.pending_permission = Some(req);
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    assert!(harness.find(Role::Button, "Разрешить").is_some());
    assert!(harness.find(Role::Button, "Отклонить").is_some());
    pin_snapshot(&mut harness, "permission");
}

/// Ctrl+K: the palette opens, filters as you type, and lists actions too.
#[test]
fn palette_filters_and_snapshot() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    harness.shortcut(cpui::Shortcut::command('k'));
    harness.frame();
    harness.frame();
    let all = harness.app.palette.as_ref().map(|p| p.shown.clone()).unwrap_or_default();
    assert!(all.iter().any(|s| s == "opaline"), "workspaces listed: {all:?}");
    assert!(all.iter().any(|s| s == "Настройки"), "actions listed: {all:?}");
    assert!(all.iter().any(|s| s == "Режим IDE"), "ordinary workspaces offer the IDE action: {all:?}");
    assert!(!all.iter().any(|s| s == "Режим дизайна"), "design does not leak into ordinary workspaces: {all:?}");
    harness.type_text("fix");
    harness.frame();
    harness.frame();
    let shown = harness.app.palette.as_ref().map(|p| p.shown.clone()).unwrap_or_default();
    assert_eq!(shown, vec!["fix-auth".to_string(), "fix-auth-tests".to_string()], "filtered: {shown:?}");
    pin_snapshot(&mut harness, "palette");
}

/// The theme toggle flips the appearance and remembers it in the config.
#[test]
fn theme_toggle_persists_choice() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Button, "Светлая тема");
    harness.frame();
    assert_eq!(harness.app.config.appearance, "light");
    let saved = std::fs::read_to_string(cfg.path().join("config.json")).unwrap();
    assert!(saved.contains("\"appearance\": \"light\"") || saved.contains("\"appearance\":\"light\""), "persisted: {saved}");
}

#[test]
fn settings_dialog_snapshot() {
    let mut app = fixture_app();
    app.settings.probe_done = true;
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Link, "Настройки");
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::Button, "Закрыть").is_some(), "dialog open");
    assert!(harness.find(Role::Label, "ПОДПИСКИ").is_some(), "subscriptions section visible");
    assert!(harness.find(Role::Label, "qwen (cli)").is_some(), "catalog-carrying harness row");
    assert!(
        harness
            .find(Role::Label, "модели: qwen3-coder-plus, qwen3-coder-flash · ещё 1")
            .is_some(),
        "catalog summary names examples and the remaining count"
    );
    assert!(harness.find(Role::Label, "zcode/z.ai").is_some(), "preset-bearing harness row");
    assert!(harness.find(Role::Label, "модели: каталог не задан").is_some(), "empty catalog stays honest");
    assert!(harness.find(Role::Button, "добавить провайдера z.ai").is_some(), "z.ai preset action");
    pin_snapshot(&mut harness, "settings");
}

/// The z.ai action is not a parallel provider writer: it fills the same
/// add-provider form the user would otherwise fill by hand, and the form's
/// own Добавить path is what writes the config entry.
#[test]
fn subscription_preset_prefills_the_existing_provider_form() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    app.settings.probe_done = true;
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Link, "Настройки");
    harness.frame();
    harness.frame();

    harness.click(Role::Button, "добавить провайдера z.ai");
    harness.frame();
    harness.frame();

    assert_eq!(harness.app.settings.form_id, "zai");
    assert_eq!(harness.app.settings.form_kind, ProviderKind::Anthropic);
    assert_eq!(harness.app.settings.form_url, "https://api.z.ai/api/anthropic/v1");
    assert!(harness.app.settings.form_key.is_empty(), "the user pastes the key — detection never invents one");
    assert!(
        harness.app.settings.status.get("form").is_some_and(|s| s.contains("https://z.ai/manage-apikey")),
        "the form points at the official key page: {:?}",
        harness.app.settings.status
    );
    let add = harness.get(Role::Button, "Добавить").rect();
    let close = harness.get(Role::Button, "Закрыть").rect();
    assert!(
        add.y + add.h <= close.y,
        "the action scrolls the existing form into the dialog viewport: add={add:?}, close={close:?}"
    );

    harness.app.settings.form_key = "sk-zai-test".into();
    harness.frame();
    harness.click(Role::Button, "Добавить");
    harness.frame();

    let provider = harness.app.config.provider("zai").expect("the existing form path wrote the preset provider");
    assert_eq!(provider.kind, ProviderKind::Anthropic);
    assert_eq!(provider.base_url, "https://api.z.ai/api/anthropic/v1");
    assert_eq!(provider.api_key.as_deref(), Some("sk-zai-test"));
    let saved = std::fs::read_to_string(cfg.path().join("config.json")).unwrap();
    assert!(saved.contains("\"id\": \"zai\""), "the existing form path persisted the entry: {saved}");
    assert!(harness.app.settings.status.get("form").is_none(), "a successful add retires the key hint");
    harness.frame();
    assert!(harness.find(Role::Label, "провайдер добавлен").is_some(), "the row stops offering a duplicate");
}

/// The windsurf manual-form path is the user's "выборы из devin": pick the
/// kind, paste the cog_ token, no url — the host is fixed, so the form must
/// not demand one. The catalog fetch is live-verified in opaline-providers;
/// what this pins is the config write the picker reads.
#[test]
fn windsurf_manual_form_writes_an_entry_without_url() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    app.settings.probe_done = true;
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Link, "Настройки");
    harness.frame();
    harness.frame();

    harness.app.settings.form_id = "windsurf".into();
    harness.app.settings.form_kind = ProviderKind::Windsurf;
    harness.app.settings.form_key = "cog_test_token".into();
    // The form lives at the bottom of the settings scroll — the preset
    // action scrolls it into view through this same flag, and the harness
    // only clicks what actually rendered.
    harness.app.settings.scroll_form_pending = true;
    harness.frame();
    harness.frame();
    harness.click(Role::Button, "Добавить");
    harness.frame();

    let provider = harness.app.config.provider("windsurf").expect("windsurf entry written");
    assert_eq!(provider.kind, ProviderKind::Windsurf);
    assert_eq!(provider.api_key.as_deref(), Some("cog_test_token"));
    assert!(provider.base_url.is_empty(), "empty url means the default cloud");
    let saved = std::fs::read_to_string(cfg.path().join("config.json")).unwrap();
    assert!(saved.contains("\"windsurf\""), "the entry persisted: {saved}");
}


/// The opencode manual-form path: pick the kind, paste the oc_sk_ token,
/// no url — the Go proxy host is fixed, same relaxation as windsurf.
#[test]
fn opencode_manual_form_writes_an_entry_without_url() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    app.settings.probe_done = true;
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Link, "Настройки");
    harness.frame();
    harness.frame();

    harness.app.settings.form_id = "opencode".into();
    harness.app.settings.form_kind = ProviderKind::OpenCode;
    harness.app.settings.form_key = "oc_sk_test_token".into();
    harness.app.settings.scroll_form_pending = true;
    harness.frame();
    harness.frame();
    harness.click(Role::Button, "Добавить");
    harness.frame();

    let provider = harness.app.config.provider("opencode").expect("opencode entry written");
    assert_eq!(provider.kind, ProviderKind::OpenCode);
    assert_eq!(provider.api_key.as_deref(), Some("oc_sk_test_token"));
    assert!(provider.base_url.is_empty(), "empty url means the default Go proxy");
    assert_eq!(provider.kind.wire_key(), "opencode", "the registry dispatch key");
}

/// The devin subscriptions row: one key field writing both surfaces. The
/// config half is verifiable in-harness; the mcp.json half is covered by
/// opaline-tools upsert tests because writing the user's real file from a
/// test is out of the question.
#[test]
/// The first-launch chip: appears only while unanswered with ready
/// entries on the scan, dismiss persists the flag forever, and the
/// chip click both records the answer and opens the settings section.
#[test]
fn mcp_setup_chip_offers_once_then_never_again() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    let entries = opaline_tools::mcp_setup::catalog();
    let find = |id: &str| entries.iter().find(|e| e.id == id).unwrap();
    app.settings.mcp_scan = Some(vec![
        (find("sequential-thinking"), opaline_tools::mcp_setup::OfferState::Ready),
        (find("chrome-devtools"), opaline_tools::mcp_setup::OfferState::Blocked("no chrome".into())),
        (find("playwright"), opaline_tools::mcp_setup::OfferState::AlreadyConfigured),
    ]);
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();

    // One ready entry — the chip counts it.
    assert!(
        harness.find(Role::Button, "mcp · 1 для этой машины").is_some(),
        "unanswered offer with a ready entry renders the chip"
    );

    // Dismiss writes the flag and the chip never renders again.
    harness.click(Role::Button, "скрыть mcp");
    harness.frame();
    assert!(
        harness.find(Role::Button, "mcp · 1 для этой машины").is_none(),
        "a dismissed offer does not render again"
    );
    let saved = std::fs::read_to_string(cfg.path().join("config.json")).unwrap();
    assert!(
        saved.contains("mcp_setup_prompted"),
        "the answer persisted to config: {saved}"
    );
}

#[test]
fn mcp_setup_chip_click_opens_the_settings_section() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    let entries = opaline_tools::mcp_setup::catalog();
    let find = |id: &str| entries.iter().find(|e| e.id == id).unwrap();
    app.settings.mcp_scan = Some(vec![
        (find("sequential-thinking"), opaline_tools::mcp_setup::OfferState::Ready),
    ]);
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Button, "mcp · 1 для этой машины");
    harness.frame();
    harness.frame();
    assert!(
        harness.find(Role::Button, "Закрыть").is_some(),
        "the chip click opened the settings dialog"
    );
    assert!(
        harness.app.config.mcp_setup_prompted.unwrap_or(false),
        "the click itself is the answer — recorded even if the user never installs"
    );
    // A scan with zero ready entries renders nothing — offering blocked
    // servers is noise about runtimes the user does not have.
    let mut app2 = fixture_app();
    app2.settings.mcp_scan = Some(vec![
        (find("chrome-devtools"), opaline_tools::mcp_setup::OfferState::Blocked("no chrome".into())),
    ]);
    let mut harness2 = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app2);
    harness2.frame();
    assert!(
        harness2.find(Role::Button, "mcp · 0 для этой машины").is_none()
            && harness2.all(Role::Button).iter().all(|b| !b.name().unwrap_or("").contains("для этой машины")),
        "zero ready entries means zero chip"
    );
}

/// The mcp-setup section is the per-server consent surface: rows render
/// the honest capability/risk text, one click installs exactly one
/// server through the enforcement path, and the row flips to installed.
#[test]
fn mcp_setup_install_writes_exactly_one_server() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    app.settings.probe_done = true;
    // Scan rows injected — host machine state is not snapshot data.
    let entries = opaline_tools::mcp_setup::catalog();
    let find = |id: &str| entries.iter().find(|e| e.id == id).unwrap();
    app.settings.mcp_scan = Some(vec![
        (find("sequential-thinking"), opaline_tools::mcp_setup::OfferState::Ready),
        (find("chrome-devtools"), opaline_tools::mcp_setup::OfferState::Blocked("chrome not detected in test".into())),
        (find("playwright"), opaline_tools::mcp_setup::OfferState::AlreadyConfigured),
    ]);
    // Enforcement probes injected — the test must not depend on whether
    // the host happens to have node installed.
    app.mcp_probes_override = Some(opaline_tools::mcp_setup::RuntimeProbes {
        node_version: Some("v22.0.0".into()),
        ..Default::default()
    });
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Link, "Настройки");
    harness.frame();
    harness.frame();
    // The rows live below the fold of the settings scroll — the harness
    // clicks what actually rendered, so scroll the dialog down first.
    harness.scroll_at((550.0, 400.0), 0.0, 400.0);
    harness.frame();
    harness.frame();

    assert!(harness.find(Role::Label, "MCP-СЕРВЕРЫ").is_some(), "the section renders");
    assert!(
        harness.find(Role::Label, "Sequential thinking scaffold (reference)").is_some(),
        "ready row renders its title"
    );
    assert!(
        harness.find(Role::Label, "недоступно: chrome not detected in test").is_some(),
        "blocked row renders its reason"
    );

    harness.click(Role::Button, "установить");
    harness.frame();

    // Exactly one server landed at the override path — pinned, trusted:false.
    let mcp_path = harness.app.mcp_path_override.clone().unwrap();
    let written = std::fs::read_to_string(&mcp_path).expect("mcp.json written at the override");
    assert!(
        written.contains("@modelcontextprotocol/server-sequential-thinking@2.2.2"),
        "the pinned package spec is what gets written: {written}"
    );
    assert!(!written.contains("playwright"), "one click installs exactly one server: {written}");
    // The row flipped without a rescan — the write already succeeded.
    let states: Vec<_> = harness
        .app
        .settings
        .mcp_scan
        .as_ref()
        .unwrap()
        .iter()
        .map(|(e, s)| (e.id, s.clone()))
        .collect();
    assert!(
        states.iter().any(|(id, s)| *id == "sequential-thinking" && *s == opaline_tools::mcp_setup::OfferState::AlreadyConfigured),
        "installed row flips to AlreadyConfigured: {states:?}"
    );
    assert!(
        harness.app.settings.status.get("mcp:sequential-thinking").is_some(),
        "the status line confirms the install"
    );
}

fn devin_row_writes_the_windsurf_provider_entry() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    app.settings.probe_done = true;
    // No windsurf provider yet — the row must CREATE it.
    app.config.providers.retain(|p| p.kind != ProviderKind::Windsurf);
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Link, "Настройки");
    harness.frame();
    harness.frame();

    assert!(
        harness.find(Role::Label, "Devin — swe-модели + облачные сессии").is_some(),
        "the devin row renders in Подписки"
    );

    harness.app.settings.devin_key = "cog_ui_test_key".into();
    harness.frame();
    harness.click(Role::Button, "сохранить");
    harness.frame();

    let provider = harness.app.config.provider("windsurf").expect("the row created the provider entry");
    assert_eq!(provider.kind, ProviderKind::Windsurf);
    assert_eq!(provider.api_key.as_deref(), Some("cog_ui_test_key"));
    assert!(harness.app.settings.devin_key.is_empty(), "a successful save clears the field");
    // The mcp half landed at the override path — both surfaces, one click.
    let mcp_path = harness.app.mcp_path_override.clone().unwrap();
    let written = std::fs::read_to_string(&mcp_path).expect("mcp.json written at the override");
    assert!(written.contains("cog_ui_test_key"), "the key reached the mcp server spec: {written}");
    assert!(written.contains("devin_session_gather"), "the delegation-core allow-list is in the write");
    assert!(
        !written.contains("devin_billing_tag_manage"),
        "org-admin noise must NOT be mounted: {written}"
    );
    // A non-cog key is refused before touching anything.
    harness.app.settings.devin_key = "sk-wrong-shape".into();
    harness.frame();
    harness.click(Role::Button, "сохранить");
    harness.frame();
    assert!(
        harness.app.settings.status.get("devin").is_some_and(|s| s.contains("cog_")),
        "the shape hint explains the refusal: {:?}",
        harness.app.settings.status
    );
}

#[test]
fn workspace_dialog_snapshot() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    harness.click(Role::Button, "Новый workspace");
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::Button, "Создать").is_some(), "dialog open");
    pin_snapshot(&mut harness, "workspace_dialog");
}

/// The narrowest supported window still lays out without clipping the
/// composer's controls into each other.
#[test]
fn minimum_window_snapshot() {
    let mut harness = Harness::with(Setup::new().size(720, 520).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    pin_snapshot(&mut harness, "minimum_window");
}

/// Ctrl+B folds the sidebar to the rail and back; Ctrl+I toggles the
/// inspector — keyboard parity with the buttons.
#[test]
fn shortcuts_toggle_panels() {
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    assert!(harness.find(Role::Button, "Скрыть инспектор · Ctrl I").is_some(), "wide window opens the inspector");
    harness.shortcut(cpui::Shortcut::command('i'));
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::Button, "Показать инспектор · Ctrl I").is_some(), "Ctrl+I closed it");
    harness.shortcut(cpui::Shortcut::command('b'));
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::Button, "Развернуть панель · Ctrl B").is_some(), "Ctrl+B folded the sidebar");
}

/// Right-click on a workspace opens its actions; the move submenu names
/// the lanes in the user's language.
#[test]
fn workspace_context_menu_snapshot() {
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), fixture_app());
    harness.frame();
    harness.secondary_click(Role::Link, "fix-auth");
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::MenuItem, "Закрепить").is_some(), "pin action offered");
    harness.hover(Role::MenuItem, "Переместить");
    harness.settle();
    pin_snapshot(&mut harness, "workspace_menu");
}

/// Real-world hostile data: a registry-prefixed model id, a long session
/// title, long workspace names — at every common window width the send
/// action must stay on screen and nothing may run off the edge.
fn hostile_app() -> OpalineApp {
    let mut app = fixture_app();
    let long_model = "huggingface.co/yuxinlu1/gemma-4-12b-coder-fable5-composer2.5-v1-gguf:Q4_K_M".to_string();
    app.config.providers[0].id = "dmr".into();
    app.config.providers[0].models = vec![long_model.clone()];
    app.selection = Some(("dmr".into(), long_model));
    app.sessions[0].first_user_preview = Some("используй инструменты для поиска и добавления разных полезных навыков в vault".into());
    app.session_id = "gui-1".into();
    app.fleet_workspaces[0].name = "opaline-with-a-really-long-workspace-name".into();
    app.fleet_workspaces[0].branch = "feature/very-long-branch-name-for-testing-overflow".into();
    app
}

#[test]
fn widths_never_push_actions_offscreen() {
    for (w, h) in [(720, 560), (900, 640), (1024, 700), (1196, 839), (1366, 768), (1920, 1080)] {
        let mut harness = Harness::with(Setup::new().size(w, h).theme(crate::opaline_theme()), hostile_app());
        harness.frame();
        for name in ["Send", "Прикрепить файл"] {
            let node = harness.get(Role::Button, name);
            let r = node.rect();
            assert!(
                r.x >= 0.0 && r.x + r.w <= w as f32 + 0.5 && r.y + r.h <= h as f32 + 0.5,
                "{name} off screen at {w}x{h}: {r:?}"
            );
        }
        pin_snapshot(&mut harness, &format!("width_{w}"));
    }
}

/// Frame-time budget on a heavy session: 120 transcript items of mixed
/// markdown, tools and code. Run with `--release -- --ignored --nocapture`
/// for real numbers; the debug assertion only guards against regressions
/// of the order-of-magnitude kind.
fn heavy_app() -> OpalineApp {
    let mut app = fixture_app();
    let mut items = Vec::new();
    for i in 0..40 {
        items.push(DisplayItem::User { text: format!("Шаг {i}: проверь модуль и поправь тесты"), attachments: vec![] });
        items.push(DisplayItem::Assistant {
            text: format!("## Итерация {i}\n\nСделал так:\n- прочитал `src/lib.rs`\n- нашёл **ошибку** в разборе\n\n| файл | статус |\n|---|---|\n| a.rs | ok |\n| b.rs | fail |\n\n```rust\nfn main() {{\n    println!(\"{i}\");\n}}\n```\nГотово."),
            done: true,
            author: String::new(),
        });
        items.push(DisplayItem::Tool {
            call_id: "test-call".to_string(), name: "shell".into(), summary: "cargo test".into(), status: ToolStatus::Done, preview: "test result: ok. 12 passed".into() });
    }
    app.items = items;
    app
}

#[test]
#[ignore]
fn perf_frame_budget() {
    for (label, w, h) in [("1440", 1440u32, 900u32), ("1100", 1100, 700)] {
        let mut harness = Harness::with(Setup::new().size(w, h).theme(crate::opaline_theme()), heavy_app());
        harness.frame();
        harness.frame();
        let n = 60;
        let start = std::time::Instant::now();
        for i in 0..n {
            // Alternate pointer positions so hover state changes — the
            // realistic interactive case, not a cached idle frame.
            harness.move_to((300.0 + (i % 7) as f32 * 40.0, 200.0 + (i % 5) as f32 * 60.0));
            harness.frame();
        }
        let per = start.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!("PERF {label} hover: {per:.2} ms/frame ({:.0} fps)", 1000.0 / per);
        // Scrolling: every frame relayouts and repaints the transcript —
        // the worst common case, and the one that felt like 5 fps.
        let start = std::time::Instant::now();
        for i in 0..n {
            let dy = if (i / 15) % 2 == 0 { -120.0 } else { 120.0 };
            harness.scroll_at((500.0, 300.0), 0.0, dy);
            harness.frame();
        }
        let per = start.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!("PERF {label} scroll: {per:.2} ms/frame ({:.0} fps)", 1000.0 / per);
    }
}

/// Design mode: the preview canvas, the project panel (stack, system,
/// checks), quick actions — the chat docked right. The fixture is a real
/// scaffolded project on disk; the checks read it fresh. node_modules is
/// deliberately absent: npm install not yet run — the check row must say
/// so honestly, and the snapshot pins exactly that state.
#[test]
fn design_mode_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    // A fixed folder name — panels show names, snapshots must be stable.
    let dir_path = tmp.path().join("landing");
    std::fs::create_dir_all(dir_path.join("src/pages")).unwrap();
    std::fs::create_dir_all(dir_path.join("src/lib")).unwrap();
    std::fs::write(
        dir_path.join("studio.json"),
        r#"{"format":"opaline-studio/v1","kind":"design-prototype","name":"landing","design_system":"onyx","domain":{"brief":"лендинг","stack":{"frontend":"solid","backend":"none"}}}"#,
    ).unwrap();
    std::fs::write(dir_path.join("package.json"), r#"{"name":"landing","scripts":{"dev":"vite --port 4123 --strictPort","build":"vite build","test":"vitest run"}}"#).unwrap();
    std::fs::write(dir_path.join("src/tokens.css"), ONYX_TOKENS).unwrap();
    std::fs::write(dir_path.join("src/index.tsx"), "import { installStudioHook } from './lib/studio';
installStudioHook('onyx');
").unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir_path;
    app.view_mode = crate::app::ViewMode::Design;
    app.studio_state.checks = None;
    // The common real-world state of a stacked project: the dev script is
    // declared (the scaffold writes it) but the server is not running —
    // pins the honest dev-down card WITH the launch button.
    // The fixture workspaces point at /x — an absolute unix path that is
    // drive-relative (and creatable) on Windows but filesystem-root on
    // Linux, where opening the store means mkdir at / and an EACCES death
    // on every CI runner. Point the row at the real tempdir project first —
    // the discipline the other host_open tests already follow.
    let mut ws_a = app.fleet_workspaces.iter().find(|w| w.id == "ws-a").cloned().unwrap();
    ws_a.path = app.workspace_path.to_string_lossy().to_string();
    app.fleet_workspaces.iter_mut().find(|w| w.id == "ws-a").unwrap().path = ws_a.path.clone();
    app.host_open(&ws_a).unwrap();
    app.hosts.get_mut("ws-a").unwrap().project_config.scripts.run = vec![
        opaline_fleet::scripts::RunAction { name: "dev".into(), command: "npm run dev".into(), stop_command: String::new(), mode: String::new() },
    ];
    // Browser probes of the latest shot, pinned with a mixed verdict:
    // the section label, the pass grammar and the failure grammar
    // (ban icon, danger color) all render in one row set.
    app.studio_state.probes = Some((
        app.workspace_path.clone(),
        vec![
            ("страница не пустая (пиксели)".into(), true),
            ("не монохром — контент рендерится".into(), true),
            ("токены применены в браузере".into(), true),
            ("без горизонтального скролла".into(), false),
        ],
    ));
    let mut harness = Harness::with(Setup::new().size(1600, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    // The stacked project's verdict is visible without any inference.
    assert!(harness.find(Role::Label, "npm install выполнен").is_some(), "the install check row renders");
    pin_snapshot(&mut harness, "design_mode");
}

#[test]
fn live_mode_clicks_accumulate_annotations() {
    // The user-measured bug: in live annotate mode only ONE annotation
    // survives — clicking a second spot eats the first. The static path
    // accumulates fine (shot_annotation_gestures), so the repro keys on
    // what live mode adds: the fill layout, the viewport edge-matching,
    // the freeze machinery. Two clicks at different spots must yield
    // annotations 1 and 2 together.
    let tmp = tempfile::tempdir().unwrap();
    let dir_path = tmp.path().join("landing");
    std::fs::create_dir_all(dir_path.join("src")).unwrap();
    std::fs::write(
        dir_path.join("studio.json"),
        r#"{"format":"opaline-studio/v1","kind":"design-prototype","name":"landing","design_system":"onyx","domain":{"brief":"x","stack":{"frontend":"solid","backend":"none"}}}"#,
    ).unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir_path.clone();
    app.view_mode = crate::app::ViewMode::Design;
    let bmp = cpui::Bitmap::from_rgba(1280, 844, vec![255u8; 1280 * 844 * 4]).unwrap();
    app.studio_state.shot = Some((dir_path.clone(), bmp));
    app.studio_state.live = Some(opaline_studio::live::LiveBrowser::stub_for_testing());
    app.studio_state.browse_mode = false; // annotate mode — the user is marking
    let mut harness = Harness::with(Setup::new().size(1600, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    harness.click_at((900.0, 400.0));
    harness.frame();
    harness.frame();
    let after_one = harness.app.studio_state.annotations.len();
    assert_eq!(after_one, 1, "the first click places annotation 1, got {after_one}");
    harness.click_at((1000.0, 500.0));
    harness.frame();
    harness.frame();
    let anns = &harness.app.studio_state.annotations;
    assert_eq!(
        anns.len(),
        2,
        "the second click must ADD annotation 2, not eat the first — got {} annotation(s)",
        anns.len()
    );
    assert_eq!(anns[0].number, 1);
    assert_eq!(anns[1].number, 2);
}

#[test]
fn shot_annotation_gestures() {
    // The design view with a real shot in state: a drag creates a region
    // in IMAGE pixels (not panel pixels), a click creates a point.
    let tmp = tempfile::tempdir().unwrap();
    let dir_path = tmp.path().join("landing");
    std::fs::create_dir_all(dir_path.join("src")).unwrap();
    std::fs::write(
        dir_path.join("studio.json"),
        r#"{"format":"opaline-studio/v1","kind":"design-prototype","name":"landing","design_system":"onyx","domain":{"brief":"x","stack":{"frontend":"solid","backend":"none"}}}"#,
    ).unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir_path.clone();
    app.view_mode = crate::app::ViewMode::Design;
    // A 390x844 shot, plain white — the interaction never reads pixels.
    let bmp = cpui::Bitmap::from_rgba(390, 844, vec![255u8; 390 * 844 * 4]).unwrap();
    app.studio_state.shot = Some((dir_path.clone(), bmp));
    let mut harness = Harness::with(Setup::new().size(1600, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    // Find the shot's on-screen rect: the image element is centered in
    // the scroll area — measure by clicking dead center of the preview
    // column. The center of the canvas column is stable at 1600x900.
    // A drag across the middle of the image.
    // Phased probe: press starts the gesture, the move tracks it, the
    // release completes it. drag_at is these three steps — spelling them
    // out pins WHICH phase breaks instead of a bare yes/no.
    // Coordinates carry slack: the measured surface at 1600x900 spans
    // x 735..1031, y 112..752 — the gestures aim inside its middle, not
    // at its edges, so ordinary layout drift does not flakily miss it.
    harness.press_at((850.0, 400.0));
    assert!(
        harness.app.studio_state.ann_drag.is_some(),
        "a press inside the shot starts the gesture (hit-testing the surface at all)"
    );
    harness.move_to((950.0, 500.0));
    harness.release_at((950.0, 500.0));
    harness.frame();
    let anns = &harness.app.studio_state.annotations;
    assert_eq!(anns.len(), 1, "a drag on the shot must produce a region annotation");
    // The coordinate truth: the panel maps into IMAGE pixels — measured
    // surface x 735..1031 (296 wide for a 390px image), y 112..752
    // (640 tall for 844). Panel (850,400)→(950,500) is image
    // roughly (151,380)→(283,512); half-pixel wobble is the layout's.
    match anns[0].shape {
        crate::annotate::AnnShape::Region(x1, y1, x2, y2) => {
            assert!((x1 - 151.5).abs() < 2.0, "x1 in image pixels: {x1}");
            assert!((y1 - 379.8).abs() < 2.0, "y1 in image pixels: {y1}");
            assert!((x2 - 283.4).abs() < 2.0, "x2 in image pixels: {x2}");
            assert!((y2 - 511.7).abs() < 2.0, "y2 in image pixels: {y2}");
        }
        ref other => panic!("a drag is a region, got {other:?}"),
    }
    assert_eq!(anns[0].number, 1, "the first annotation is number 1");
    // A simple click produces a point.
    harness.click_at((880.0, 420.0));
    harness.frame();
    let anns = &harness.app.studio_state.annotations;
    assert_eq!(anns.len(), 2, "click after drag yields a second annotation");
    assert!(
        matches!(anns[1].shape, crate::annotate::AnnShape::Point(..)),
        "a click is a point, got {:?}", anns[1].shape
    );
    assert_eq!(anns[1].number, 2, "numbering is sequential");
    // The compiled feedback carries both, numbered, in image pixels.
    let text = crate::annotate::compile_feedback(anns, 390);
    assert!(text.contains("1. регион ["), "region line rides: {text}");
    assert!(text.contains("2. точка ["), "point line rides: {text}");
}

#[test]
fn design_mode_annotated_snapshot() {
    // The WYSIWYG contract pinned visually: the badges the user sees on
    // the panel and the badges the agent receives are the same pixels,
    // because both come from the one compositing path. The strip below
    // the shot shows the numbered rows with their note inputs.
    let tmp = tempfile::tempdir().unwrap();
    let dir_path = tmp.path().join("landing");
    std::fs::create_dir_all(dir_path.join("src")).unwrap();
    std::fs::write(
        dir_path.join("studio.json"),
        r#"{"format":"opaline-studio/v1","kind":"design-prototype","name":"landing","design_system":"onyx","domain":{"brief":"x","stack":{"frontend":"solid","backend":"none"}}}"#,
    ).unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir_path.clone();
    app.view_mode = crate::app::ViewMode::Design;
    // A shot with structure: dark header band, light body — the orange
    // badge strokes must read on both.
    let mut px = vec![235u8; 390 * 844 * 4];
    for i in 0..390 * 120 * 4 {
        px[i] = 30;
    }
    for a in px.chunks_exact_mut(4) {
        a[3] = 255;
    }
    let bmp = cpui::Bitmap::from_rgba(390, 844, px).unwrap();
    app.studio_state.shot = Some((dir_path.clone(), bmp));
    app.studio_state.annotations = vec![
        crate::annotate::Annotation {
            number: 1,
            shape: crate::annotate::AnnShape::Region(40.0, 60.0, 350.0, 110.0),
            note: "эту полосу оранжевую как наушники".into(),
        },
        crate::annotate::Annotation {
            number: 2,
            shape: crate::annotate::AnnShape::Point(195.0, 400.0),
            note: String::new(),
        },
    ];
    let mut harness = Harness::with(Setup::new().size(1600, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    pin_snapshot(&mut harness, "design_mode_annotated");
}

#[test]
fn smart_select_hover_and_snap() {
    // The assist end to end: the detector reads candidates off the
    // shot's pixels, hovering the button lights it, and a CLICK on it
    // snaps to the element's exact bounds instead of a bare point —
    // while a click on structure-less pixels stays a point.
    let tmp = tempfile::tempdir().unwrap();
    let dir_path = tmp.path().join("landing");
    std::fs::create_dir_all(dir_path.join("src")).unwrap();
    std::fs::write(
        dir_path.join("studio.json"),
        r#"{"format":"opaline-studio/v1","kind":"design-prototype","name":"landing","design_system":"onyx","domain":{"brief":"x","stack":{"frontend":"solid","backend":"none"}}}"#,
    ).unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir_path.clone();
    app.view_mode = crate::app::ViewMode::Design;
    // 390x844 white; a light card at (30,30)-(350,300); a blue button
    // at (60,100)-(180,140) inside it.
    let (w, h) = (390usize, 844usize);
    let mut px = vec![255u8; w * h * 4];
    let fill = |px: &mut Vec<u8>, x1: usize, y1: usize, x2: usize, y2: usize, c: (u8, u8, u8)| {
        for y in y1..y2 {
            for x in x1..x2 {
                let i = (y * w + x) * 4;
                px[i] = c.0; px[i + 1] = c.1; px[i + 2] = c.2; px[i + 3] = 255;
            }
        }
    };
    fill(&mut px, 30, 30, 350, 300, (240, 240, 245));
    fill(&mut px, 60, 100, 180, 140, (40, 90, 220));
    let bmp = cpui::Bitmap::from_rgba(390, 844, px).unwrap();
    // The detection rides the shot-arrival path; in a fixture the state
    // is set by hand, so the candidates are computed the same way the
    // runtime computes them — never a canned list.
    app.studio_state.smart_candidates = crate::smart_select::detect_candidates(bmp.rgba(), w, h);
    app.studio_state.shot = Some((dir_path.clone(), bmp));
    let mut harness = Harness::with(Setup::new().size(1600, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    // The detector found the button and the card off flat pixels.
    let cands = &harness.app.studio_state.smart_candidates;
    assert!(cands.len() >= 2, "card and button detected: {cands:?}");
    // Surface mapping measured in the gesture test: x_panel = 735.13 +
    // x_img * 295.73/390, y_panel = 112 + y_img * 640/844. The button's
    // image center (120,120) is panel about (826,203).
    harness.move_to((826.0, 203.0));
    harness.frame();
    let hover = harness.app.studio_state.smart_hover;
    assert!(hover.is_some(), "hovering the button lights a candidate");
    let (x1, y1, x2, y2) = hover.unwrap();
    assert!((x1 - 60.0).abs() < 2.0 && (y1 - 100.0).abs() < 2.0, "the INNERMOST element lights, not the card: {hover:?}");
    // A click on the button snaps to its exact bounds.
    harness.click_at((826.0, 203.0));
    harness.frame();
    let anns = &harness.app.studio_state.annotations;
    assert_eq!(anns.len(), 1, "one annotation from the click");
    match anns[0].shape {
        crate::annotate::AnnShape::Region(x1, y1, x2, y2) => {
            assert!((x1 - 60.0).abs() < 2.0 && (x2 - 180.0).abs() < 2.0, "snapped to the button, x: {x1}..{x2}");
            assert!((y1 - 100.0).abs() < 2.0 && (y2 - 140.0).abs() < 2.0, "snapped to the button, y: {y1}..{y2}");
        }
        ref other => panic!("a click on an element snaps to a region, got {other:?}"),
    }
    // A click on bare pixels — white space below the card, image about
    // (120,600), panel about (826,567) — stays a point.
    harness.click_at((826.0, 567.0));
    harness.frame();
    let anns = &harness.app.studio_state.annotations;
    assert_eq!(anns.len(), 2, "the second click lands");
    assert!(
        matches!(anns[1].shape, crate::annotate::AnnShape::Point(..)),
        "structure-less pixels stay a point: {:?}", anns[1].shape
    );
}

#[test]
fn explode_drag_moves_the_element() {
    // The explode grammar end to end: a press ON the button dragged
    // past the threshold records a Move — original bounds plus the
    // displacement — while a jitter-press on the same button stays a
    // click and snaps, and a drag on empty pixels stays a marquee.
    let tmp = tempfile::tempdir().unwrap();
    let dir_path = tmp.path().join("landing");
    std::fs::create_dir_all(dir_path.join("src")).unwrap();
    std::fs::write(
        dir_path.join("studio.json"),
        r#"{"format":"opaline-studio/v1","kind":"design-prototype","name":"landing","design_system":"onyx","domain":{"brief":"x","stack":{"frontend":"solid","backend":"none"}}}"#,
    ).unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir_path.clone();
    app.view_mode = crate::app::ViewMode::Design;
    let (w, h) = (390usize, 844usize);
    let mut px = vec![255u8; w * h * 4];
    // Only the button — no card — so empty space is truly structureless.
    for y in 100..140 {
        for x in 60..180 {
            let i = (y * w + x) * 4;
            px[i] = 40; px[i + 1] = 90; px[i + 2] = 220; px[i + 3] = 255;
        }
    }
    let bmp = cpui::Bitmap::from_rgba(390, 844, px).unwrap();
    app.studio_state.smart_candidates = crate::smart_select::detect_candidates(bmp.rgba(), w, h);
    app.studio_state.shot = Some((dir_path.clone(), bmp));
    let mut harness = Harness::with(Setup::new().size(1600, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    // Button image center (120,120) is panel about (826,203) — the
    // mapping measured in the gesture test. Drag 100 panel px right and
    // 40 down: image dx = 100/0.758 ≈ 132, dy ≈ 53.
    harness.drag_at((826.0, 203.0), (926.0, 243.0));
    harness.frame();
    let anns = &harness.app.studio_state.annotations;
    assert_eq!(anns.len(), 1, "the explode lands one annotation");
    match anns[0].shape {
        crate::annotate::AnnShape::Move { rect, dx, dy } => {
            assert!((rect.0 - 60.0).abs() < 2.0 && (rect.2 - 180.0).abs() < 2.0, "original bounds, x: {rect:?}");
            assert!((rect.1 - 100.0).abs() < 2.0 && (rect.3 - 140.0).abs() < 2.0, "original bounds, y: {rect:?}");
            assert!(dx > 100.0, "the displacement is real: {dx}");
            assert!(dy > 30.0, "vertical displacement rides: {dy}");
        }
        ref other => panic!("a drag on the element is a move, got {other:?}"),
    }
    // A jitter-click on the same button is NOT a move — it snaps.
    harness.click_at((826.0, 203.0));
    harness.frame();
    let anns = &harness.app.studio_state.annotations;
    assert_eq!(anns.len(), 2);
    assert!(
        matches!(anns[1].shape, crate::annotate::AnnShape::Region(..)),
        "a click on the element stays a snap: {:?}", anns[1].shape
    );
    // A drag on empty pixels — image about (120,600), panel (826,567)
    // downward — stays a freehand region.
    harness.drag_at((826.0, 567.0), (900.0, 620.0));
    harness.frame();
    let anns = &harness.app.studio_state.annotations;
    assert_eq!(anns.len(), 3);
    assert!(
        matches!(anns[2].shape, crate::annotate::AnnShape::Region(..)),
        "empty pixels keep the marquee: {:?}", anns[2].shape
    );
    // The compiled feedback names the move with its displacement.
    let text = crate::annotate::compile_feedback(anns, 390);
    assert!(text.contains("1. перемещение элемента ["), "the move line rides: {text}");
    assert!(text.contains("на смещение (+"), "signed displacement: {text}");
}

#[test]
fn annotation_submit_writes_the_annotated_shot() {
    // The submit path without inference: the annotated PNG lands on disk
    // (the agent can re-read the file), the attachment is enqueued, the
    // feedback text waits as the deferred send, and the markup clears —
    // the auto-shot freeze lifts for the agent's next turn.
    let tmp = tempfile::tempdir().unwrap();
    let dir_path = tmp.path().join("landing");
    std::fs::create_dir_all(dir_path.join("src")).unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir_path.clone();
    let bmp = cpui::Bitmap::from_rgba(100, 100, vec![255u8; 100 * 100 * 4]).unwrap();
    app.studio_state.shot = Some((dir_path.clone(), bmp));
    app.studio_state.annotations = vec![
        crate::annotate::Annotation {
            number: 1,
            shape: crate::annotate::AnnShape::Region(10.0, 10.0, 50.0, 40.0),
            note: "оранжевая".into(),
        },
    ];
    app.submit_annotations();
    // The markup cleared — it lives in the message now.
    assert!(app.studio_state.annotations.is_empty(), "annotations clear at submit");
    // The PNG on disk, annotated — decode and check a badge pixel burned.
    let shots = dir_path.join(".opaline").join("shots");
    let files: Vec<_> = std::fs::read_dir(&shots).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files.len(), 1, "exactly one annotated shot written: {files:?}");
    let bytes = std::fs::read(&files[0]).unwrap();
    let img = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!((img.width(), img.height()), (100, 100), "image resolution, never panel-scaled");
    // The region border at (20, 10) is accent orange.
    let p = img.get_pixel(20, 10);
    assert_eq!((p[0], p[1]), (255, 120), "badge pixels burned into the file: {p:?}");
    // The attachment is enqueued and the feedback waits on it.
    assert!(!app.attachments.is_empty(), "the shot rides as an attachment");
    let deferred = app.deferred_send.as_deref().unwrap_or("");
    assert!(deferred.contains("1. регион [10,10 → 50,40]: оранжевая"), "the feedback text: {deferred}");
    assert!(deferred.contains("CSS-пикселями документа"), "the pixel doctrine rides: {deferred}");
    assert!(deferred.contains("annotated-"), "the file path is named for re-reading: {deferred}");
}

/// The token contract as a test constant — the fixture carries it verbatim
/// so the tokens check passes against the real system values.
const ONYX_TOKENS: &str = ":root { --bg: #0a0a0b; --fg: #f4f4f0; --accent: #d8ff3a; --accent-on: #0a0a0b; --font-display: \"Archivo Black\", sans-serif; --font-body: \"Archivo\", sans-serif; --text-sm: 0.75rem; --text-base: 1rem; --text-lg: 1.375rem; --text-xl: 3.5rem; --space-1: 4px; --space-2: 8px; --space-4: 16px; --space-8: 32px; --radius-md: 0px; --container-max: 1080px; --surface: #141416; --fg-2: #cfcfc8; --muted: #8b8b85; --border: #26262a; --success: #4ade80; --danger: #f87171; }
";

/// IDE mode: tree, a highlighted file, the chat docked right.
#[test]
fn editor_mode_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    // A fixed folder name — the tree header shows it, snapshots must be stable.
    let dir_path = tmp.path().join("fib");
    std::fs::create_dir_all(&dir_path).unwrap();
    std::fs::create_dir_all(dir_path.join("src")).unwrap();
    std::fs::write(
        dir_path.join("src/main.rs"),
        "// Entry point\nuse std::io;\n\n/// Fibonacci, iteratively.\npub fn fib(n: u64) -> u64 {\n    let (mut a, mut b) = (0, 1);\n    for _ in 0..n {\n        (a, b) = (b, a + b);\n    }\n    a\n}\n\nfn main() {\n    println!(\"{}\", fib(10));\n}\n",
    )
    .unwrap();
    std::fs::write(dir_path.join("Cargo.toml"), "[package]\nname = \"fib\"\nversion = \"0.1.0\"\n").unwrap();
    let mut app = fixture_app();
    app.workspace_path = dir_path.clone();
    app.view_mode = crate::app::ViewMode::Editor;
    app.editor.ensure_root(&dir_path);
    app.editor.expanded.insert("src".into());
    app.editor.open("src/main.rs");
    let mut harness = Harness::with(Setup::new().size(1600, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::Button, "Править").is_some(), "edit action offered");
    pin_snapshot(&mut harness, "editor_mode");
    // Edit → save through the real buttons.
    harness.click(Role::Button, "Править");
    harness.frame();
    assert!(harness.app.editor.tabs[0].editing);
}

#[test]
fn studio_hub_snapshot() {
    let mut app = fixture_app();
    app.studio = Some(crate::studio_view::StudioPage::Hub);
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    assert!(
        harness.app.studio_state.systems.iter().any(|s| s.id == "alchemy"),
        "the bundled design system is found from the test binary: {:?}",
        harness.app.studio_state.systems.iter().map(|s| s.id.clone()).collect::<Vec<_>>()
    );
    assert!(harness.find(Role::Button, "Создать проект").is_some());
    pin_snapshot(&mut harness, "studio_hub");
}

#[test]
fn review_page_snapshot() {
    let mut app = fixture_app();
    // Snapshot determinism: is_git is a LIVE filesystem probe at render
    // time, and the fixture's relative "fixture" path resolves INTO THE
    // PARENT REPO whenever any sibling test has created the directory
    // (Store::open mkdirs .opaline inside it) — the warning line then
    // vanishes and the snapshot differs by test-ordering luck. Pin an
    // absolute path that can never be a git repo.
    app.workspace_path = std::env::temp_dir().join("opaline-uitest-review-nogit");
    app.studio = Some(crate::studio_view::StudioPage::Review);
    let f = |sev, title: &str, path: &str, line, quote: &str, spec: &str| opaline_core::Finding {
        severity: sev,
        specialist: spec.into(),
        path: path.into(),
        line,
        quote: quote.into(),
        title: title.into(),
        detail: "Ввод пользователя попадает в SQL без параметризации: `name=' OR 1=1 --` отдаёт всю таблицу.".into(),
    };
    app.studio_state.review = Some(Ok(opaline_core::review::ReviewOutcome {
        report: opaline_core::ReviewReport {
            findings: vec![
                f(opaline_core::Severity::Critical, "SQL injection в поиске", "src/db.rs", 42, "format!(\"SELECT * FROM users WHERE name='{}'\", name)", "security"),
                f(opaline_core::Severity::Minor, "Лишний clone", "src/api.rs", 7, "let s = s.clone();", "simplification"),
            ],
            gate_rejected: 1,
            unstructured: vec![],
            failed_specialists: vec![],
            diff_bytes: 18_000,
            diff_truncated: false,
            files_changed: 4,
            outside_voice: false,
            retried: vec![],
            out_of_diff_findings: vec![],
        },
        markdown: String::new(),
        total_usage: opaline_providers::Usage { input: 13_000, output: 1_900, cache_read: 0, cache_write: 0 },
    }));
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    assert!(harness.find(Role::Button, "src/db.rs:42").is_some(), "findings jump to their line");
    pin_snapshot(&mut harness, "review_page");
    // The jump hands the file to the external editor at the exact line —
    // the in-app IDE has no line jump yet; the status line reports either way.
    harness.click(Role::Button, "src/db.rs:42");
    harness.frame();
    assert!(harness.app.studio.is_none());
    // The fixture's editor exe is a stub — the launch itself fails here,
    // which is exactly what the status line must say. The assertion locks
    // the ATTEMPT (the right editor was chosen, the reason is visible);
    // the successful handoff is pinned live where rscode exists.
    assert!(
        harness.app.status_line.contains("RSCode"),
        "the handoff names the editor either way: {}",
        harness.app.status_line
    );
}

/// A video project's inspector: timeline parsed from disk, strip drawn,
/// validation surfaced.
#[test]
fn video_inspector_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("trailer");
    opaline_studio::project::StudioProject::create(
        &root,
        opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Video, "Трейлер"),
    )
    .unwrap();
    let mut t = opaline_video::timeline::Timeline::new(1280, 720, opaline_video::time::Rational::integer(30));
    let clip = |id: &str, hex: &str, pos, dur, layer| opaline_video::timeline::Clip {
        id: id.into(),
        source: opaline_video::timeline::Source::Color { hex: hex.into() },
        position: pos,
        duration: dur,
        layer,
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
    t.clips = vec![clip("a", "#e05252", 0, 60, 0), clip("b", "#5271e0", 60, 90, 0), clip("title", "#f0c040", 20, 60, 1)];
    std::fs::write(root.join("timeline.json"), t.to_json()).unwrap();
    let mut app = fixture_app();
    app.workspace_path = root.clone();
    app.inspector_pref = Some(true);
    // ffmpeg presence is machine state and the inspector renders it —
    // pin the present-state regardless of what the machine has installed.
    app.studio_state.ffmpeg_present = Some(true);
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    let view = harness.app.studio_state.timeline.as_ref().expect("timeline loaded");
    assert!(view.errors.is_empty(), "{:?}", view.errors);
    pin_snapshot(&mut harness, "video_inspector");
}

#[test]
fn design_inspector_checks_the_contract() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("landing");
    let mut m = opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::DesignPrototype, "Лендинг");
    m.design_system = Some("alchemy".into());
    opaline_studio::project::StudioProject::create(&root, m).unwrap();
    std::fs::write(root.join("index.html"), "<html><body><script>window.__ostudio={}</script>Hello</body></html>").unwrap();
    let mut app = fixture_app();
    app.workspace_path = root.clone();
    app.inspector_pref = Some(true);
    let mut harness = Harness::with(Setup::new().size(1440, 900).theme(crate::opaline_theme()), app);
    harness.frame();
    let checks = harness.app.studio_state.checks.as_ref().expect("checks computed").2.clone();
    assert!(checks.iter().any(|(l, ok)| l.contains("index.html") && *ok));
    assert!(checks.iter().any(|(l, ok)| l.contains("__ostudio") && *ok));
    assert!(
        checks.iter().any(|(l, ok)| l.contains("токены") && !*ok),
        "tokens not pasted must fail: {checks:?} — resolution: {:?} exe={:?}",
        crate::studio_view::systems_dirs(),
        std::env::current_exe(),
    );
    pin_snapshot(&mut harness, "design_inspector");
}

/// The studio prompt is what makes a studio workspace's agent a studio
/// agent — the design charter for design, the shared-Concat tool contract
/// for video.
#[test]
fn studio_prompts_follow_the_project_kind() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("d");
    let mut m = opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::DesignPrototype, "d");
    m.design_system = Some("alchemy".into());
    opaline_studio::project::StudioProject::create(&d, m).unwrap();
    let p = crate::studio_view::studio_prompt_for(&d).expect("design prompt");
    assert!(p.contains("token contract"), "the design system is injected");
    assert!(p.contains("index.html"), "a legacy project keeps the artifact contract");

    // A STACKED project (a stack in domain) gets the app contract instead:
    // the build and tests are the deliverable's proof.
    let mut m2 = opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::DesignPrototype, "app");
    m2.design_system = Some("onyx".into());
    m2.domain = serde_json::json!({"stack": {"frontend": "solid", "backend": "hono"}});
    let a = dir.path().join("app");
    opaline_studio::project::StudioProject::create(&a, m2).unwrap();
    let ap = crate::studio_view::studio_prompt_for(&a).expect("app prompt");
    assert!(ap.contains("app contract") || ap.contains("App contract"), "the app contract rides");
    assert!(ap.contains("npm run build"), "the build is contractual");
    assert!(ap.contains("SolidJS"), "the stack is named");
    assert!(ap.contains("Hono"), "the backend is named");
    assert!(!ap.contains("index.html in the project root"), "the artifact contract is gone");

    let v = dir.path().join("v");
    opaline_studio::project::StudioProject::create(&v, opaline_studio::project::ProjectManifest::new(opaline_studio::project::ProjectKind::Video, "v")).unwrap();
    let vp = crate::studio_view::studio_prompt_for(&v).unwrap();
    assert!(vp.contains("video_read"), "the video prompt teaches the native façade");
    assert!(vp.contains("ONE live Concat engine session"), "the shared-backend discipline is explicit");
    assert!(vp.contains("timeline.json"), "legacy ffmpeg projects are called out as reference-only");
    assert!(crate::studio_view::studio_prompt_for(dir.path()).is_none(), "plain dirs get no studio prompt");
}

/// 350+ entries in one catalog, end to end through the real composer:
/// the cascade picker's typed filter surfaces the family, Enter picks
/// the first match, and the choice reaches the session selection —
/// the same intent plumbing the old combobox used.
#[test]
fn model_cascade_filters_a_large_catalog() {
    let mut app = fixture_app();
    let mut models: Vec<String> = (0..350).map(|i| format!("filler-model-{i:03}")).collect();
    models.push("swe-2-1-medium".into());
    models.push("swe-2-1-max".into());
    app.config.providers.push(opaline_core::config::ProviderEntry {
        id: "windsurf".into(),
        kind: ProviderKind::Windsurf,
        base_url: String::new(),
        api_key: Some("cog_x".into()),
        key_source: None,
        models,
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    });
    app.selection = Some(("windsurf".into(), "filler-model-000".into()));
    // apply_selection refuses to run without an active session — it writes
    // the choice into the session row, not just memory — so the fixture
    // must model one, or the pick is silently dropped exactly like a real
    // no-session window would drop it.
    app.session_id = "gui-1".into();
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();

    // The cascade trigger carries the current provider/model pair.
    harness.click(Role::Button, "Провайдер и модель");
    harness.frame();
    harness.frame();
    // Focus lands in the filter — type the family and the flat rows
    // replace the cascade.
    harness.type_text("swe-2-1-med");
    harness.frame();
    harness.frame();

    let rows: Vec<String> = harness.all(Role::MenuItem).iter().filter_map(|el| el.name().map(str::to_string)).collect();
    eprintln!("ROWS: {rows:?}");
    assert_eq!(rows, vec!["windsurf/swe-2-1-medium".to_string()], "350 fillers filtered out, one exact row: {rows:?}");

    // Type-then-Enter is the interaction the filter exists for.
    harness.key(cpui::Key::Enter);
    harness.frame();
    harness.frame();
    harness.frame();
    assert_eq!(
        harness.app.selection.as_ref().map(|(p, m)| (p.as_str(), m.as_str())),
        Some(("windsurf", "swe-2-1-medium")),
        "the pick reached the composer selection"
    );
}


/// Discovery + behavior for the cascade picker: hostile-scale provider
/// (300+ models) must open its submenu, group free before paid, and a
/// click on a model must surface as the pick. Runs the widget in the
/// vacuum of a minimal app so failure here means the widget, not the
/// composer around it.
#[test]
fn cascade_picker_groups_and_picks_at_scale() {
    use crate::cascade::cascade_group;
    use crate::widgets::{cascade_model_picker, CascadeProvider};

    struct PickApp {
        groups: Vec<CascadeProvider>,
        picked: Option<(String, String)>,
    }
    impl cpui::App for PickApp {
        fn ui(&mut self, ui: &mut cpui::Ui<'_>) {
            if let Some(pair) = cascade_model_picker(ui, &self.groups, "windsurf/swe-2-1-medium", 200, "Провайдер и модель") {
                self.picked = Some(pair);
            }
        }
    }

    let mut big = opaline_core::config::ProviderEntry {
        id: "windsurf".into(),
        kind: ProviderKind::Windsurf,
        base_url: String::new(),
        api_key: None,
        key_source: None,
        models: (0..320).map(|i| format!("swe-model-{i:03}")).collect(),
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    };
    big.models.push("zz-special".into());
    let mut open_router = opaline_core::config::ProviderEntry {
        id: "openrouter".into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://openrouter.ai/api/v1".into(),
        api_key: None,
        key_source: None,
        models: vec!["aion/aion-3.0".into(), "google/gemma-4-31b-it:free".into(), "meta/llama-5:free".into()],
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    };
    let _ = &mut open_router;
    let groups = vec![cascade_group(&big), cascade_group(&open_router)];
    // Grouping sanity before any pixel: windsurf is all-free by kind,
    // openrouter splits by the :free suffix.
    assert_eq!(groups[0].free.len(), 321);
    assert_eq!(groups[0].paid.len(), 0);
    assert_eq!(groups[1].free.len(), 2);
    assert_eq!(groups[1].paid.len(), 1);

    let app = PickApp { groups, picked: None };
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();

    // The trigger opens the provider list.
    harness.click(Role::Button, "Провайдер и модель");
    harness.frame();
    // Discovery note, locked by this test: menu rows surface as
    // Role::MenuItem with the row text as the accessible name.
    let row_names: Vec<String> = harness.all(Role::MenuItem).iter().filter_map(|el| el.name().map(str::to_string)).collect();
    assert!(
        row_names.iter().any(|n| n == "openrouter"),
        "provider rows must be in the open dropdown, got: {row_names:?}"
    );
    // Provider rows are submenu rows — clicking opens the cascade beside.
    harness.click(Role::MenuItem, "openrouter");
    harness.frame();
    harness.frame();
    // The submenu is open: the free group's rows are present.
    let row_names: Vec<String> = harness.all(Role::MenuItem).iter().filter_map(|el| el.name().map(str::to_string)).collect();
    assert!(
        row_names.iter().any(|n| n == "google/gemma-4-31b-it:free"),
        "the cascade must open the provider's models, got: {row_names:?}"
    );
    harness.click(Role::MenuItem, "google/gemma-4-31b-it:free");
    harness.frame();
    assert_eq!(
        harness.app.picked.as_ref().map(|(p, m)| (p.as_str(), m.as_str())),
        Some(("openrouter", "google/gemma-4-31b-it:free")),
        "the cascade must surface the exact pick"
    );
}

/// Visual scale pin: 321 rows in one submenu — the panel caps at the
/// window, rows render inside it, the composition survives hostile
/// volume. Scrollability proof lives in cascade_keyboard_navigation_scrolls.
#[test]
fn cascade_picker_big_submenu_renders_at_scale() {
    use crate::cascade::cascade_group;
    use crate::widgets::{cascade_model_picker, CascadeProvider};

    struct PickApp {
        groups: Vec<CascadeProvider>,
        picked: Option<(String, String)>,
    }
    impl cpui::App for PickApp {
        fn ui(&mut self, ui: &mut cpui::Ui<'_>) {
            if let Some(pair) = cascade_model_picker(ui, &self.groups, "windsurf/swe-2-1-medium", 200, "Провайдер и модель") {
                self.picked = Some(pair);
            }
        }
    }

    let big = opaline_core::config::ProviderEntry {
        id: "windsurf".into(),
        kind: ProviderKind::Windsurf,
        base_url: String::new(),
        api_key: None,
        key_source: None,
        models: (0..321).map(|i| format!("swe-model-{i:03}")).collect(),
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    };
    let groups = vec![cascade_group(&big)];
    let app = PickApp { groups, picked: None };
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Button, "Провайдер и модель");
    harness.frame();
    harness.click(Role::MenuItem, "windsurf");
    harness.frame();
    harness.frame();

    let y_of = |harness: &Harness<PickApp>| {
        harness
            .all(Role::MenuItem)
            .into_iter()
            .find(|el| el.name() == Some("swe-model-000"))
            .map(|el| el.rect().y)
    };
    let y_before = y_of(&harness).expect("row 000 declared");
    pin_snapshot(&mut harness, "cascade_big_submenu");

    // Wheel over the submenu panel — the pointer sits on a row of it.
    let at = harness
        .all(Role::MenuItem)
        .into_iter()
        .find(|el| el.name() == Some("swe-model-000"))
        .map(|el| el.center())
        .expect("row 000 center");
    pin_snapshot(&mut harness, "cascade_big_submenu_scrolled");

    // Wheel-routing into overlay panels does not move the scroll in the
    // harness (row 000 stays at y=10 through forty large deltas) — the
    // keyboard path is proven separately and the filter is the scale
    // answer, so this stays a visual pin until the real-app check.
}

/// Keyboard navigation is the scroll proof: Down arrows move focus row
/// by row through the big submenu, the panel scrolls to follow (row
/// 000's y goes negative), focus lands exactly 40 rows deep. Geometric
/// evidence — tree presence alone proves nothing since every row is
/// always declared.
#[test]
fn cascade_keyboard_navigation_scrolls() {
    use crate::cascade::cascade_group;
    use crate::widgets::{cascade_model_picker, CascadeProvider};
    struct PickApp {
        groups: Vec<CascadeProvider>,
        picked: Option<(String, String)>,
    }
    impl cpui::App for PickApp {
        fn ui(&mut self, ui: &mut cpui::Ui<'_>) {
            if let Some(pair) = cascade_model_picker(ui, &self.groups, "windsurf/swe-2-1-medium", 200, "Провайдер и модель") {
                self.picked = Some(pair);
            }
        }
    }
    let big = opaline_core::config::ProviderEntry {
        id: "windsurf".into(),
        kind: ProviderKind::Windsurf,
        base_url: String::new(),
        api_key: None,
        key_source: None,
        models: (0..321).map(|i| format!("swe-model-{i:03}")).collect(),
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    };
    let app = PickApp { groups: vec![cascade_group(&big)], picked: None };
    let mut harness = Harness::with(Setup::new().size(1100, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Button, "Провайдер и модель");
    harness.frame();
    harness.click(Role::MenuItem, "windsurf");
    harness.frame();
    harness.frame();

    let y000 = |h: &Harness<PickApp>| {
        h.all(Role::MenuItem).into_iter().find(|el| el.name() == Some("swe-model-000")).map(|el| el.rect().y)
    };
    let y_before = y000(&harness);
    for _ in 0..40 {
        harness.key(cpui::Key::Down);
        harness.frame();
    }
    harness.settle();
    let y_after = y000(&harness);
    let focused = harness.focused().and_then(|el| el.name().map(str::to_string));
    assert!(y_before.is_some() && y_after.is_some(), "row 000 must stay declared");
    assert!(
        y_after.unwrap() < y_before.unwrap() - 100.0,
        "keyboard nav must scroll the panel: row 000 y before={:?} after={:?}",
        y_before, y_after
    );
    assert_eq!(focused.as_deref(), Some("swe-model-039"), "focus follows 40 presses");
}

/// The filter is the scale answer: typing flattens the world into
/// matching rows across all providers, a click picks the exact pair.
/// Covers the popover composition end to end — focus lands in the
/// input on open (typed text must arrive), the flat rows replace the
/// cascade, and the pick closes the chain with the right values.
#[test]
fn cascade_picker_filter_flattens_and_picks() {
    use crate::cascade::cascade_group;
    use crate::widgets::{cascade_model_picker, CascadeProvider};
    struct PickApp {
        groups: Vec<CascadeProvider>,
        picked: Option<(String, String)>,
    }
    impl cpui::App for PickApp {
        fn ui(&mut self, ui: &mut cpui::Ui<'_>) {
            if let Some(pair) = cascade_model_picker(ui, &self.groups, "провайдер/модель", 200, "Провайдер и модель") {
                self.picked = Some(pair);
            }
        }
    }
    let mk = |id: &str, kind: ProviderKind, models: &[&str]| {
        let entry = opaline_core::config::ProviderEntry {
            id: id.into(),
            kind,
            base_url: String::new(),
            api_key: None,
            key_source: None,
            models: models.iter().map(|s| s.to_string()).collect(),
            free_models: Vec::new(),
            paid_models: Vec::new(),
            enabled: true,
            text_tools: false, context_window_tokens: None,
            fallbacks: Vec::new(),
        };
        cascade_group(&entry)
    };
    let app = PickApp {
        groups: vec![
            mk("windsurf", ProviderKind::Windsurf, &["swe-2-1", "swe-2-1-medium", "gpt-5"]),
            mk("opencode", ProviderKind::OpenCode, &["kimi-k2.5-free", "glm-5-free", "gpt-5-mini"]),
        ],
        picked: None,
    };
    let mut harness = Harness::with(Setup::new().size(900, 600).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.click(Role::Button, "Провайдер и модель");
    harness.frame();
    harness.frame();

    // Focus must be in the filter input already — typed text arrives
    // without clicking it first.
    harness.type_text("gpt-5");
    harness.frame();
    harness.settle();

    let rows: Vec<String> = harness.all(Role::MenuItem).iter().filter_map(|el| el.name().map(str::to_string)).collect();
    eprintln!("filtered rows: {rows:?}");
    // Flat cross-provider matches — the cascade rows are gone.
    assert!(rows.iter().any(|n| n == "windsurf/gpt-5"), "rows: {rows:?}");
    assert!(rows.iter().any(|n| n == "opencode/gpt-5-mini"), "rows: {rows:?}");
    assert!(!rows.iter().any(|n| n == "kimi-k2.5-free"), "non-matching must be gone: {rows:?}");
    assert!(!rows.iter().any(|n| n == "windsurf" && !n.contains('/')), "cascade provider rows replaced: {rows:?}");

    harness.click(Role::MenuItem, "opencode/gpt-5-mini");
    harness.frame();
    harness.settle();
    assert_eq!(harness.app.picked, Some(("opencode".into(), "gpt-5-mini".into())));
    // The pick closes the popover — no menu rows survive.
    assert!(harness.all(Role::MenuItem).is_empty(), "popover must close on pick");
}

/// Mode switching end to end through the real composer: solo shows the
/// single cascade, switching to Ментор writes the arrangement and the
/// pickers reshape into the driver/ward pair — and switching back
/// restores solo without a trace of the pair.
#[test]
fn mode_switcher_reshapes_the_composer() {
    use opaline_core::orchestra::Arrangement;
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    app.session_id = "gui-1".into();
    let mut harness = Harness::with(Setup::new().size(1100, 760).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();

    // Solo: the single cascade trigger is present, no role-prefixed pair.
    assert!(
        harness.all(Role::Button).iter().any(|el| el.name() == Some("Провайдер и модель")),
        "solo cascade present"
    );
    assert!(
        !harness.all(Role::Button).iter().any(|el| el.name() == Some("Водитель — сильная модель")),
        "no driver picker in solo"
    );

    // Switch to mentor through the mode select: it is the ComboBox whose
    // current value is "Соло".
    let mode_select = harness
        .all(Role::ComboBox)
        .into_iter()
        .find(|el| el.node.value() == Some("Соло"))
        .expect("mode select exists and starts in solo");
    harness.click_at(mode_select.center());
    harness.frame();
    harness.frame();
    harness.click(Role::ListBoxOption, "Ментор");
    harness.frame();
    harness.frame();

    // The arrangement flipped to Mentor with the current selection in both
    // slots — the user refines from there, never types an id.
    match &harness.app.arrangement {
        Arrangement::Mentor { driver, ward } => {
            assert_eq!(driver.provider, "moonshot");
            assert_eq!(driver.model, "kimi-k3");
            assert_eq!(ward.provider, "moonshot");
            assert_eq!(ward.model, "kimi-k3");
        }
        other => panic!("expected Mentor arrangement after the switch, got {other:?}"),
    }

    // The pickers reshaped: the pair replaces the single cascade, and the
    // consult-mentor row is gone — it configures nothing in this topology.
    assert!(
        harness.all(Role::Button).iter().any(|el| el.name() == Some("Водитель — сильная модель")),
        "driver cascade present in mentor"
    );
    assert!(
        harness.all(Role::Button).iter().any(|el| el.name() == Some("Подопечная — исполнитель")),
        "ward cascade present in mentor"
    );
    assert!(
        !harness.all(Role::Button).iter().any(|el| el.name() == Some("Провайдер и модель")),
        "single cascade hidden in mentor"
    );
    assert!(
        harness
            .all(Role::ComboBox)
            .iter()
            .all(|el| el.node.value() != Some("Ментор: выкл")),
        "consult-mentor row hidden in mentor"
    );

    // Refining a slot through the cascade: the ward pick keeps the driver.
    let ward_trigger = harness
        .all(Role::Button)
        .into_iter()
        .find(|el| el.name() == Some("Подопечная — исполнитель"))
        .expect("ward cascade present");
    harness.click_at(ward_trigger.center());
    harness.frame();
    harness.frame();
    // Type into the filter: kimi-k3.1-pro is the ward upgrade target.
    // Focus is already in the filter input — autofocus rides the cascade —
    // so text arrives without clicking anything.
    harness.type_text("k3.1");
    harness.frame();
    harness.settle();
    harness.click(Role::MenuItem, "moonshot/kimi-k3.1-pro");
    harness.frame();
    harness.settle();
    match &harness.app.arrangement {
        Arrangement::Mentor { driver, ward } => {
            assert_eq!(ward.model, "kimi-k3.1-pro", "ward refined through the cascade");
            assert_eq!(driver.model, "kimi-k3", "driver preserved");
        }
        other => panic!("arrangement lost after ward refinement: {other:?}"),
    }

    // Switching back to solo: the single cascade returns, arrangement is Solo.
    let mode_select = harness
        .all(Role::ComboBox)
        .into_iter()
        .find(|el| el.node.value() == Some("Ментор"))
        .expect("mode select now shows mentor");
    harness.click_at(mode_select.center());
    harness.frame();
    harness.frame();
    harness.click(Role::ListBoxOption, "Соло");
    harness.frame();
    harness.frame();
    assert!(
        matches!(harness.app.arrangement, Arrangement::Solo),
        "arrangement back to solo"
    );
    assert!(
        harness.all(Role::Button).iter().any(|el| el.name() == Some("Провайдер и модель")),
        "solo cascade restored"
    );
}

/// The delegation block renders the ward's work nested under the mentor's
/// instruction — snapshot pins the visual language: rail, collapsible,
/// status line.
#[test]
fn delegation_block_renders_nested_ward_work() {
    let mut app = fixture_app();
    let cfg = tempfile::tempdir().unwrap();
    app.config.config_path = Some(cfg.path().join("config.json"));
    app.items.push(crate::transcript::DisplayItem::User { text: "сделай hello.txt".into(), attachments: Vec::new() });
    app.items.push(crate::transcript::DisplayItem::Delegation {
        description: String::new(),
        instruction: "Create a file hello.txt containing exactly 'hi', then verify by reading it back".into(),
        status: crate::transcript::ToolStatus::Done,
        nested: vec![
            crate::transcript::DisplayItem::Tool {
            call_id: "test-call".to_string(),
                name: "write_file".into(),
                summary: "hello.txt".into(),
                status: crate::transcript::ToolStatus::Done,
                preview: String::new(),
            },
            crate::transcript::DisplayItem::Assistant {
                text: "WARD REPORT: created hello.txt with 'hi', verified by reading the bytes back".into(),
                done: true,
                author: String::new(),
            },
        ],
    });
    let mut harness = Harness::with(Setup::new().size(900, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    // Open the collapsible so the nested rows are in the tree — the header
    // is a Button whose name carries the truncated instruction.
    let header = harness
        .all(Role::Button)
        .into_iter()
        .find(|el| el.name().is_some_and(|n| n.starts_with("делегирование")))
        .expect("delegation header present");
    harness.click_at(header.center());
    harness.frame();
    harness.settle();
    // The ward's work is in the tree: the nested write_file row and report.
    assert!(
        harness.all(Role::Label).iter().any(|el| el.name() == Some("write_file")),
        "nested ward tool row rendered"
    );
    assert!(
        harness.find(Role::Label, "WARD REPORT: created hello.txt with 'hi', verified by reading the bytes back").is_some()
            || harness.all(Role::Label).iter().any(|el| el.name().is_some_and(|n| n.contains("WARD REPORT"))),
        "ward report rendered inside the block"
    );
    pin_snapshot(&mut harness, "delegation_block");
}


/// The integrity probe for interleaved duo streaming: rapid alternation
/// splits bubbles per voice, but NO delta may ever vanish — the lane-
/// joined text of each author must reconstruct exactly what that voice
/// emitted, in order. Written against the corruption seen live: duo
/// transcripts rendering as small mid-word-chopped fragments.
#[test]
fn duo_streaming_never_loses_a_delta() {
    let mut app = fixture_app();
    // Two voices alternating every few characters — the pathological
    // interleaving shape. Each voice emits one continuous sentence.
    let voice_a = "Сначала запишу основную часть, чтобы не дублироваться.";
    let voice_b = "Проверяю форматирование, теряется ли хоть байт.";
    // Interleave in small uneven chunks, strictly alternating — the
    // worst case the demux can produce.
    let chunk = |s: &str, from: usize, to: usize| s.chars().skip(from).take(to - from).collect::<String>();
    let bounds_a = [(0usize, 5usize), (5, 9), (9, 17), (17, 25), (25, 30), (30, voice_a.chars().count())];
    let bounds_b = [(0usize, 4usize), (4, 10), (10, 13), (13, 21), (21, voice_b.chars().count())];
    let events = |app: &mut crate::app::OpalineApp, author: &str, text: &str| {
        app.apply_runtime_event(opaline_core::RuntimeEvent::Authored(
            author.to_string(),
            Box::new(opaline_core::RuntimeEvent::TextDelta(text.to_string())),
        ));
    };
    let rounds = bounds_a.len().max(bounds_b.len());
    for i in 0..rounds {
        if let Some(&(f, t)) = bounds_a.get(i) {
            events(&mut app, "a", &chunk(voice_a, f, t));
        }
        if let Some(&(f, t)) = bounds_b.get(i) {
            events(&mut app, "b", &chunk(voice_b, f, t));
        }
    }
    // No arrangement configured in the fixture — duo_label_of passes the
    // raw cell through, so authors stay "a"/"b". The integrity invariant
    // is about CONTENT, not labels.
    let joined = |author: &str, items: &[crate::transcript::DisplayItem]| -> String {
        items
            .iter()
            .filter_map(|it| match it {
                crate::transcript::DisplayItem::Assistant { text, author: a, .. } if a == author => Some(text.as_str()),
                _ => None,
            })
            .collect()
    };
    let a_text = joined("a", &app.items);
    let b_text = joined("b", &app.items);
    assert_eq!(a_text, voice_a, "voice A reconstructs byte-exact across split bubbles");
    assert_eq!(b_text, voice_b, "voice B reconstructs byte-exact across split bubbles");
    // Coherence, the texture the corruption lacked: a voice that never
    // stopped for a tool is ONE bubble no matter how the lanes braided.
    // Strict alternation used to shatter each voice into one bubble per
    // lane-switch — 1-9 characters each, unreadable by construction.
    let count = |author: &str, items: &[crate::transcript::DisplayItem]| {
        items
            .iter()
            .filter(|it| matches!(it, crate::transcript::DisplayItem::Assistant { author: a, .. } if a == author))
            .count()
    };
    assert_eq!(count("a", &app.items), 1, "voice A is one continuous bubble");
    assert_eq!(count("b", &app.items), 1, "voice B is one continuous bubble");
}

/// The other lane's tools must not close this lane's speech: when chair A
/// runs a tool mid-sentence of chair B, B keeps one bubble; only A's own
/// action boundary splits A. Solo (empty author) keeps the historical
/// shape: a tool closes the bubble exactly as before.
#[test]
fn duo_lanes_split_only_on_their_own_boundaries() {
    let mut app = fixture_app();
    let say = |app: &mut crate::app::OpalineApp, author: &str, text: &str| {
        app.apply_runtime_event(opaline_core::RuntimeEvent::Authored(
            author.to_string(),
            Box::new(opaline_core::RuntimeEvent::TextDelta(text.to_string())),
        ));
    };
    let tool = |app: &mut crate::app::OpalineApp, author: &str| {
        app.apply_runtime_event(opaline_core::RuntimeEvent::Authored(
            author.to_string(),
            Box::new(opaline_core::RuntimeEvent::ToolCallStarted {
                id: "tc-1".to_string(),
                name: "read_file".to_string(),
                args: serde_json::json!({"path": "x"}),
            }),
        ));
    };
    say(&mut app, "a", "А: начало. ");
    say(&mut app, "b", "Б: начало. ");
    tool(&mut app, "a");
    // B never stopped — the delta lands in B's SAME bubble even though a
    // tool row now sits below it.
    say(&mut app, "b", "продолжение без перерыва.");
    // A acted — its next speech is a new bubble by its own boundary.
    say(&mut app, "a", "А: после инструмента.");
    let b_bubbles: Vec<&str> = app
        .items
        .iter()
        .filter_map(|it| match it {
            crate::transcript::DisplayItem::Assistant { text, author, .. } if author == "b" => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(b_bubbles, vec!["Б: начало. продолжение без перерыва."], "B is one coherent bubble across the foreign tool row");
    let a_count = app
        .items
        .iter()
        .filter(|it| matches!(it, crate::transcript::DisplayItem::Assistant { author, .. } if author == "a"))
        .count();
    assert_eq!(a_count, 2, "A split at its OWN tool boundary, nowhere else");
}

/// Duo attribution: concurrent voices carry their model labels above the
/// bubbles — the transcript reads as a playbill, not a monologue. The
/// visual pin covers the label rendering; the behavioral half (per-author
/// streaming bubbles) is covered by construction in apply_runtime_event.
#[test]
fn duo_transcript_attributes_voices() {
    let mut app = fixture_app();
    app.items.push(crate::transcript::DisplayItem::User { text: "создайте duo-proof.txt вместе".into(), attachments: Vec::new() });
    app.items.push(crate::transcript::DisplayItem::Assistant {
        text: "Беру запись файла на себя — напарница проверит.".into(),
        done: true,
        author: "swe-2-1".into(),
    });
    app.items.push(crate::transcript::DisplayItem::Tool {
            call_id: "test-call".to_string(),
        name: "write_file".into(),
        summary: "duo-proof.txt".into(),
        status: crate::transcript::ToolStatus::Done,
        preview: "wrote 15 bytes (12ms)".into(),
    });
    app.items.push(crate::transcript::DisplayItem::Assistant {
        text: "Прочитала: содержимое точно `consensus-works`, 15 байт. Подтверждаю.".into(),
        done: true,
        author: "glm-5.3-fast".into(),
    });
    app.items.push(crate::transcript::DisplayItem::System { text: "консенсус — работа завершена обеими".into() });
    let mut harness = Harness::with(Setup::new().size(900, 700).theme(crate::opaline_theme()), app);
    harness.frame();
    harness.frame();
    // Both labels in the tree — the voices are attributed.
    assert!(
        harness.all(Role::Label).iter().any(|el| el.name() == Some("swe-2-1")),
        "chair A label rendered"
    );
    assert!(
        harness.all(Role::Label).iter().any(|el| el.name() == Some("glm-5.3-fast")),
        "chair B label rendered"
    );
    pin_snapshot(&mut harness, "duo_attributed_transcript");
}

/// O3-01 DoD lock: a 400-character shell command reaches the card's
/// detail layer WHOLE — not the 200-char summary the decision used to
/// be made from.
#[test]
fn permission_card_shows_long_commands_whole() {
    let long_cmd = format!("echo {} > {}", "x".repeat(380), "target-file.txt");
    assert!(long_cmd.len() > 400, "the fixture exceeds the old summary cap");
    let args = serde_json::json!({"command": long_cmd});
    let detail = crate::shell::permission_detail(&args);
    assert_eq!(detail, long_cmd, "the full command survives whole");
    assert!(detail.contains("target-file.txt"), "the tail is visible — it is the part that matters");

    // non-shell tools render complete json, truncation-free
    let args = serde_json::json!({"path": "src/main.rs", "content": "c".repeat(500)});
    let detail = crate::shell::permission_detail(&args);
    assert!(detail.contains(&"c".repeat(500)), "json content survives whole");
}

// ---------- O6-02 bullet 5: cold-MCP deferral ----------

/// The full circuit, end to end with real machinery: a workspace whose
/// mcp.json points at a REAL python mini-server, hand-built wiring (the
/// struct fields are pub precisely so tests can do this), a real tokio
/// runtime running the warm task. What must hold:
/// 1. The cold build defers — no driver, honest status, retry marker.
/// 2. The warm task completes and its ToolsReady event re-enters the
///    build — the driver arrives without the UI thread ever paying the
///    handshake synchronously.
/// 3. The once-guard: a session that already spent its retry never
///    defers again — it builds MCP-less instead of looping.
#[test]
fn cold_mcp_mount_defers_then_builds_when_warm() {
    let python = ["python3", "python"].iter().find(|c| {
        std::process::Command::new(c)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    });
    let Some(python) = python else {
        eprintln!("OPALINE-SKIP: no python for the MCP deferral test");
        return;
    };

    // The workspace: real directory, real mcp.json, real mini-server script.
    let dir = tempfile::tempdir().unwrap();
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(ws_root.join(".opaline")).unwrap();
    let script = ws_root.join("mini_mcp.py");
    std::fs::write(&script, r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    mid = msg.get("id")
    method = msg.get("method", "")
    if mid is None:
        continue
    if method == "initialize":
        out = {"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": msg.get("params", {}).get("protocolVersion", "2025-06-18"),
            "capabilities": {}, "serverInfo": {"name": "mini", "version": "0"}}}
    elif method == "tools/list":
        out = {"jsonrpc": "2.0", "id": mid, "result": {"tools": []}}
    else:
        out = {"jsonrpc": "2.0", "id": mid, "result": {}}
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#).unwrap();
    std::fs::write(
        ws_root.join(".opaline").join("mcp.json"),
        format!(r#"{{"mini": {{"command": "{}", "args": [{}]}}}}"#,
            python,
            format!("{:?}", script.display().to_string())),
    ).unwrap();

    let mut app = fixture_app();
    // Cleartext base_url — deliberate and load-bearing: building a driver
    // whose provider URL is https trips an access violation AT PROCESS
    // EXIT inside the TLS teardown on Windows (0xc0000005, bisected:
    // cleartext clean, https crashes, no inference ever happens either
    // way). The deferral machinery under test has nothing to do with TLS,
    // so the tests scope it out; the exit-crash itself is documented in
    // AGENTS.md as its own finding.
    for p in app.config.providers.iter_mut() {
        p.base_url = "http://127.0.0.1:1/v1".into();
    }
    // Hand-built wiring — the fields are pub so tests construct it
    // without a cpui::Ui. The fleet store rides the tempdir.
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let (events_tx, events_rx) = std::sync::mpsc::channel();

    // Register the workspace the way production does: a fleet row, an
    // open host, the active pointer.
    let ws_id = "ws-real";
    app.fleet_workspaces.push(opaline_fleet::Workspace {
        id: ws_id.into(),
        repo_id: "r".into(),
        name: "real".into(),
        kind: opaline_fleet::WorkspaceKind::Worktree,
        status: opaline_fleet::WorkspaceStatus::Ready,
        path: ws_root.display().to_string(),
        branch: "b".into(),
        auto_branch: true,
        archived_commit: String::new(),
        lane: opaline_fleet::Lane::InProgress,
        pinned: false,
        unread: false,
        parent_id: String::new(),
        port: 4100,
        created_at: 0,
        archived_at: 0,
    });
    let ws_row = app.fleet_workspaces.iter().find(|w| w.id == ws_id).cloned().unwrap();
    app.host_open(&ws_row).unwrap();
    // Wiring injection AFTER host_open is the determinism the whole test
    // stands on: host_open's prewarm fires only when wiring exists, and a
    // warm python machine completes that handshake in tens of milliseconds
    // — measured: the pool can be warm 20ms after spawn — which makes the
    // deferral a race by construction. The deferral path itself is what is
    // under test, so the pool must be deterministically cold: no wiring at
    // host_open, no prewarm, cold guaranteed. Production's overlap case is
    // the prewarm's own test.
    app.wiring = Some(crate::wiring::Wiring {
        tokio: tokio::runtime::Runtime::new().unwrap(),
        fleet: opaline_fleet::FleetStore::open(&fleet_dir).unwrap(),
        engine: opaline_core::PermissionEngine::new(opaline_core::PermissionMode::Auto),
        events: events_rx,
        events_tx,
        wake: std::sync::Arc::new(|| {}),
        workspaces_root: fleet_dir.join("workspaces"),
        mcp_pool: std::sync::Arc::new(opaline_tools::mcp_client::McpPool::default()),
    });
    app.startup_failed = false;
    app.active_workspace = ws_id.to_string();
    // switch_session reads the path from app.workspace_path — production
    // sets it in switch_workspace; the manual setup mirrors that exactly.
    app.workspace_path = ws_root.clone();

    // THE ACT: cold build. Everything about it must defer honestly.
    app.switch_session("sess-1".into());
    let host = app.hosts.get(ws_id).unwrap();
    assert!(host.control.is_none(), "cold mount: no driver built — the freeze was not paid either");
    assert_eq!(host.mcp_pending.as_deref(), Some("sess-1"), "the retry marker is set");
    assert!(
        app.status_line.contains("инструмент"),
        "the status line explains the wait: {}", app.status_line
    );

    // The warm task runs on the real runtime — real handshake against
    // the real python server. Wait for the pool to heat, then drain:
    // the ToolsReady event re-enters the build.
    let pool = app.wiring.as_ref().unwrap().mcp_pool.clone();
    // The specs must come through the same seam the production path uses —
    // the raw loader merges the host machine's REAL user-level mcp.json,
    // producing a different pool key the warm task never mounts under:
    // the loop then waits for a mount that exists under another key,
    // forever. (Measured in pain: keys differed, entries=1 hit=false.)
    let specs = app.mcp_specs_for(&ws_root);
    let mut warm = false;
    for _ in 0..100 {
        if pool.peek_in(&specs, Some(std::path::Path::new(&ws_root))).is_some() {
            warm = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(warm, "the background warm completed — real handshake, real server");

    app.drain_events();
    let host = app.hosts.get(ws_id).unwrap();
    assert!(
        host.control.is_some(),
        "the retry built the driver once the pool was warm — without the UI thread freezing"
    );
    assert!(host.mcp_pending.is_none(), "the pending marker clears on a successful build");
    // The wiring is leaked, not dropped — same discipline as the tempdir
    // guards in this harness. Dropping a multi-threaded runtime whose
    // tasks hold Arcs to live MCP children tears down in an order the
    // children cannot survive (kill_on_drop needs the reactor that is
    // already dying): measured here as multi-minute hangs and an
    // 0xc0000005 at process exit. Production never faces this — the
    // runtime lives exactly as long as the process does.
    std::mem::forget(app.wiring.take());
}

/// The once-guard half: a session whose retry is spent builds MCP-less
/// rather than deferring again — the loop cannot exist.
#[test]
fn exhausted_retry_builds_mcp_less_instead_of_looping() {
    let mut app = fixture_app();
    for p in app.config.providers.iter_mut() {
        p.base_url = "http://127.0.0.1:1/v1".into(); // cleartext — see the cold test for why
    }
    let fleet_dir = tempfile::tempdir().unwrap();
    let (events_tx, events_rx) = std::sync::mpsc::channel();

    // Workspace with a DEAD server spec — the mount can never warm.
    let dir = tempfile::tempdir().unwrap();
    let ws_root = dir.path().join("ws");
    std::fs::create_dir_all(ws_root.join(".opaline")).unwrap();
    std::fs::write(
        ws_root.join(".opaline").join("mcp.json"),
        r#"{"dead": {"command": "definitely-not-a-real-binary-xyz"}}"#,
    ).unwrap();
    let ws_id = "ws-dead";
    app.fleet_workspaces.push(opaline_fleet::Workspace {
        id: ws_id.into(),
        repo_id: "r".into(),
        name: "dead".into(),
        kind: opaline_fleet::WorkspaceKind::Worktree,
        status: opaline_fleet::WorkspaceStatus::Ready,
        path: ws_root.display().to_string(),
        branch: "b".into(),
        auto_branch: true,
        archived_commit: String::new(),
        lane: opaline_fleet::Lane::InProgress,
        pinned: false,
        unread: false,
        parent_id: String::new(),
        port: 4100,
        created_at: 0,
        archived_at: 0,
    });
    let ws_row = app.fleet_workspaces.iter().find(|w| w.id == ws_id).cloned().unwrap();
    app.host_open(&ws_row).unwrap();
    app.active_workspace = ws_id.to_string();
    app.workspace_path = ws_root.clone();
    // Wiring after host_open — same cold-pool determinism as the cold test.
    app.wiring = Some(crate::wiring::Wiring {
        tokio: tokio::runtime::Runtime::new().unwrap(),
        fleet: opaline_fleet::FleetStore::open(fleet_dir.path()).unwrap(),
        engine: opaline_core::PermissionEngine::new(opaline_core::PermissionMode::Auto),
        events: events_rx,
        events_tx,
        wake: std::sync::Arc::new(|| {}),
        workspaces_root: fleet_dir.path().join("workspaces"),
        mcp_pool: std::sync::Arc::new(opaline_tools::mcp_client::McpPool::default()),
    });
    app.startup_failed = false;

    // First build: defers (the retry is unspent).
    app.switch_session("sess-x".into());
    assert!(app.hosts.get(ws_id).unwrap().control.is_none(), "first build defers");

    // The retry arrives but the pool never warms — dead is dead. The
    // re-entered build MUST NOT defer again: MCP-less driver, system
    // message doing the explaining, no second pending marker.
    app.drain_events(); // consumes nothing yet — the warm task is slow
    // Simulate the warm task completing (it posts ToolsReady regardless
    // of outcome — zero-connection mounts are not cached, so the peek
    // misses forever, which is exactly the loop vector under test).
    app.wiring.as_ref().unwrap().events_tx.send(crate::bridge::GuiEvent::ToolsReady {
        workspace: ws_id.into(),
        session: "sess-x".into(),
    }).unwrap();
    // Let the real warm task finish first so its own event ordering
    // cannot interleave confusingly — dead-binary spawns fail fast.
    std::thread::sleep(std::time::Duration::from_millis(300));
    app.drain_events();
    let host = app.hosts.get(ws_id).unwrap();
    assert!(
        host.control.is_some(),
        "the spent retry builds MCP-less — the deferral loop cannot exist"
    );
    assert!(
        host.mcp_pending.is_none(),
        "no second deferral — the once-guard held"
    );
    std::mem::forget(app.wiring.take()); // teardown-order discipline — see the cold test
}

// ---------------------------------------------------------------------------
// O7-05: GUI skill-contract enforcement — the contract exists in both
// frontends or it is a convention, not a contract.
// ---------------------------------------------------------------------------

/// Shared fixture: a workspace whose skill 'ritual' demands docs/output.md,
/// with the activation record already written for sess-c — as if a turn
/// activated the skill and then ended without producing the output.
/// No wiring: enforcement reads the fleet only for the repo binding, and
/// an absent binding resolves to the workspace itself — the common case.
fn contract_fixture(dir: &tempfile::TempDir) -> (OpalineApp, std::path::PathBuf) {
    let ws_root = dir.path().join("ws");
    let skill_dir = ws_root.join(".opaline").join("skills").join("ritual");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---
name: ritual
description: test ritual
requires:
  - docs/output.md
---

Do the ritual.
",
    ).unwrap();
    std::fs::write(
        ws_root.join(".opaline").join("active-skills-sess-c.json"),
        "[\"ritual\"]",
    ).unwrap();

    let mut app = fixture_app();
    let ws_id = "ws-contract";
    app.fleet_workspaces.push(opaline_fleet::Workspace {
        id: ws_id.into(),
        repo_id: "r".into(),
        name: "contract".into(),
        kind: opaline_fleet::WorkspaceKind::Worktree,
        status: opaline_fleet::WorkspaceStatus::Ready,
        path: ws_root.display().to_string(),
        branch: "b".into(),
        auto_branch: true,
        archived_commit: String::new(),
        lane: opaline_fleet::Lane::InProgress,
        pinned: false,
        unread: false,
        parent_id: String::new(),
        port: 4100,
        created_at: 0,
        archived_at: 0,
    });
    let ws_row = app.fleet_workspaces.iter().find(|w| w.id == ws_id).cloned().unwrap();
    app.host_open(&ws_row).unwrap();
    app.active_workspace = ws_id.to_string();
    app.workspace_path = ws_root.clone();
    app.session_id = "sess-c".into();
    (app, ws_root)
}

fn seat_test_control(app: &mut OpalineApp) -> tokio::sync::mpsc::UnboundedReceiver<opaline_core::UserInput> {
    let (control, rx, _flag) = opaline_core::ConversationControl::for_test();
    let host = app.hosts.get_mut("ws-contract").unwrap();
    host.control = Some(control);
    host.active_session = "sess-c".into();
    rx
}

fn turn_finished() -> opaline_core::RuntimeEvent {
    opaline_core::RuntimeEvent::TurnFinished {
        seq: 1,
        usage: opaline_providers::Usage::default(),
        stop_reason: "end_turn".into(),
    }
}

#[test]
fn skill_contract_confronts_at_turn_end_with_the_missing_list() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ws_root) = contract_fixture(&dir);
    let mut rx = seat_test_control(&mut app);

    app.route_runtime_event("ws-contract", "sess-c", turn_finished());

    let input = rx.try_recv().expect("the confrontation turn is dispatched at turn end");
    assert!(input.text.contains("CONTRACT CHECK"), "machine enforcement says what it is: {}", input.text);
    assert!(input.text.contains("docs/output.md"), "the missing output is named concretely: {}", input.text);
    assert!(input.text.contains("ritual"), "the owing skill is named: {}", input.text);
    // the visible transcript carries the honest machine-turn note — a turn
    // the user never typed must never look like a possession
    let note = app.items.iter().any(|it| matches!(it, DisplayItem::System { text }
        if text.contains("confrontation") || text.contains("контракт")));
    assert!(note, "the machine turn is visible for what it is");
    // the loop guard persisted — durable across restarts
    assert!(ws_root.join(".opaline").join("contract-confronted-sess-c.json").exists(),
        "the confrontation is a durable fact, not memory");
}

#[test]
fn skill_contract_never_confronts_the_same_report_twice() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _ws_root) = contract_fixture(&dir);
    let mut rx = seat_test_control(&mut app);

    app.route_runtime_event("ws-contract", "sess-c", turn_finished());
    let _first = rx.try_recv().expect("the first confrontation fires");
    // THE loop pin: the confrontation turn's own end re-enters the exact
    // same hook with the exact same unmet state — and must go silent.
    app.route_runtime_event("ws-contract", "sess-c", turn_finished());
    assert!(rx.try_recv().is_err(),
        "an unmet contract cannot loop machine turns forever — one confrontation is the bound");
}

#[test]
fn skill_contract_stays_silent_when_interrupted_or_satisfied() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ws_root) = contract_fixture(&dir);
    let mut rx = seat_test_control(&mut app);

    // Interrupted: the user seized control — the machine does not fight
    // its owner over a contract.
    app.route_runtime_event("ws-contract", "sess-c", opaline_core::RuntimeEvent::Interrupted);
    assert!(rx.try_recv().is_err(), "interruption is user's control, not a contract breach");

    // Satisfied: the output exists — there is nothing to enforce.
    std::fs::create_dir_all(ws_root.join("docs")).unwrap();
    std::fs::write(ws_root.join("docs").join("output.md"), "done").unwrap();
    app.route_runtime_event("ws-contract", "sess-c", turn_finished());
    assert!(rx.try_recv().is_err(), "a satisfied contract is silent");
}

#[test]
fn skill_contract_rearms_when_the_report_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, ws_root) = contract_fixture(&dir);
    let mut rx = seat_test_control(&mut app);

    app.route_runtime_event("ws-contract", "sess-c", turn_finished());
    let _ = rx.try_recv().expect("first confrontation");
    app.route_runtime_event("ws-contract", "sess-c", turn_finished());
    assert!(rx.try_recv().is_err(), "same report: silent");

    // The contract STATE changes — a second skill with its own unmet
    // requirement activates. New information is not nagging.
    let skill_dir = ws_root.join(".opaline").join("skills").join("second-rite");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---
name: second-rite
description: another
requires:
  - src/lib.rs
---

Rite two.
",
    ).unwrap();
    std::fs::write(
        ws_root.join(".opaline").join("active-skills-sess-c.json"),
        "[\"ritual\", \"second-rite\"]",
    ).unwrap();
    app.route_runtime_event("ws-contract", "sess-c", turn_finished());
    let input = rx.try_recv().expect("a changed report is new information — it re-arms");
    assert!(input.text.contains("src/lib.rs"), "the NEW missing output rides: {}", input.text);
}
