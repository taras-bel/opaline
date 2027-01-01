//! The Opaline desktop application on cpui.
//!
//! The app owns the view model; the agent runtime lives on tokio tasks in
//! the background and never touches UI state directly. Each frame drains the
//! event channel into the view model first, then declares the interface —
//! immediate mode means the view is a pure function of that model.

use crate::bridge::GuiEvent;
use crate::settings::{self, SettingsState};
use crate::preview::{Preview, PreviewJob};
use crate::transcript::{DisplayItem, ToolStatus};
use cpui::{App, Ui};
use opaline_core::config::OpalineConfig;
use opaline_core::subscriptions::{parse_provider_kind, ProviderPreset};
use opaline_core::{PermissionMode, RuntimeEvent};
use opaline_fleet::{Repo, Workspace};
use opaline_providers::Usage;
use std::path::PathBuf;
use std::sync::Arc;

/// One file the user attached, in its processing lifecycle. The parse runs
/// in an isolated worker process — see preview.rs — so `Processing` is the
/// common state for a moment, and `Failed` is a normal outcome for hostile
/// files rather than a bug.
#[derive(Clone)]
pub struct PendingAttachment {
    pub path: std::path::PathBuf,
    pub file_name: String,
    pub status: AttachmentStatus,
    /// Decoded once when the worker reports ready — the chip and later the
    /// transcript share this one small bitmap.
    pub thumb: Option<cpui::Bitmap>,
}

#[derive(Clone)]
pub enum AttachmentStatus {
    Processing,
    Ready(Box<Preview>),
    Failed(String),
}

/// How an attachment appears in the transcript after sending — the display
/// keeps the thumbnail (already small), never the full wire payload.
#[derive(Clone)]
pub struct AttachmentRef {
    pub file_name: String,
    pub note: String,
    pub thumb: Option<cpui::Bitmap>,
}

/// The custom-area tag of the design studio's shot surface. Painted by
/// [`App::paint`] with the composited pixels — shot plus annotation
/// badges — so what the user sees IS what the agent receives.
pub const SHOT_AREA_TAG: u32 = 77;

/// The work surface a workspace owns besides chat. Ordinary code and game
/// workspaces use the IDE; each studio kind that has a native workbench
/// replaces it with its own surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceSurface {
    Code,
    Design,
    Video,
    Game3d,
}

/// The ways to look at a workspace. Chat exists everywhere; the second
/// surface depends on what the workspace IS — code gets the IDE, a design
/// studio project gets the design surface, a video project the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Chat,
    Editor,
    Design,
    Video,
    Game3d,
}

impl ViewMode {
    fn allowed(self, surface: WorkspaceSurface) -> bool {
        match self {
            ViewMode::Chat => true,
            ViewMode::Editor => surface == WorkspaceSurface::Code,
            ViewMode::Design => surface == WorkspaceSurface::Design,
            ViewMode::Video => surface == WorkspaceSurface::Video,
            ViewMode::Game3d => surface == WorkspaceSurface::Game3d,
        }
    }
}

pub struct OpalineApp {
    pub(crate) wiring: Option<crate::wiring::Wiring>,
    /// One host per opened fleet workspace — the parallel-execution unit.
    pub(crate) hosts: std::collections::HashMap<String, crate::wiring::WorkspaceHost>,
    /// Fleet id of the workspace in view; empty before bootstrap.
    pub(crate) active_workspace: String,
    /// Registry rows, refreshed on fleet mutations.
    pub(crate) fleet_workspaces: Vec<Workspace>,
    pub(crate) fleet_repos: Vec<Repo>,
    /// Where the app was launched — imported as a Local workspace on first
    /// run so existing sessions survive the fleet upgrade.
    pub(crate) launch_dir: PathBuf,
    /// Test/dev override of the fleet registry location.
    pub fleet_dir: Option<PathBuf>,
    /// Filesystem path of the active workspace — where mentions expand
    /// and the driver is rooted.
    pub(crate) workspace_path: PathBuf,
    /// State of the workspace-creation dialog.
    pub(crate) ws_dialog: crate::ws_dialog::WsDialogState,
    /// Command palette (ctrl+k): filter and selection. None = closed.
    pub palette: Option<crate::shell::PaletteState>,
    /// The user's explicit inspector / sidebar choice; None follows the
    /// window width (the shell steps panels aside as space runs out).
    pub inspector_pref: Option<bool>,
    pub sidebar_pref: Option<bool>,
    /// The appearance last pushed to cpui — set only on change.
    pub(crate) appearance_applied: Option<cpui::Appearance>,
    /// When run scripts were last swept — the sweep is throttled.
    pub(crate) run_swept_at: Option<std::time::Instant>,
    /// OPALINE_FPS=1: frame timing shown in the top bar — the honest way
    /// to judge the renderer on this machine, in this build.
    pub(crate) fps_text: Option<String>,
    /// Chat, IDE, or design layout for the active workspace.
    pub view_mode: ViewMode,
    /// A studio page in the main column (hub or review); None = workspace.
    pub studio: Option<crate::studio_view::StudioPage>,
    pub studio_state: crate::studio_view::StudioState,
    pub editor: crate::editor::EditorState,
    pub video_editor: crate::video_editor::VideoEditorState,
    pub game3d: crate::game3d_editor::Game3dEditorState,
    /// The workspace's studio kind is immutable after project creation, so
    /// the probe runs once per path — never as per-frame filesystem IO.
    pub(crate) workspace_surface_cache: Option<(PathBuf, WorkspaceSurface)>,
    /// Last badge count pushed to the OS — badge updates only on change.
    pub badge_shown: usize,
    pub(crate) session_id: String,
    pub(crate) sessions: Vec<opaline_core::SessionSummary>,
    /// (outputs spilled, bytes kept out of context) for the current session.
    pub(crate) spill_stats: (u64, u64),
    pub(crate) items: Vec<DisplayItem>,
    /// Per-author open streaming bubble: author cell ("a"/"b"/label or ""
    /// for solo) → index into items. Concurrent voices append to their OWN
    /// bubble wherever it sits — a foreign lane's items sliding in below
    /// never shatter the monologue. The index is validated at every use
    /// (items are only ever appended during streaming, so a valid index
    /// stays exact; wholesale rebuilds invalidate it and the voice simply
    /// opens a fresh bubble).
    pub(crate) open_bubbles: std::collections::HashMap<String, usize>,
    /// (session, author cell) → display label memo for duo attribution —
    /// see duo_label_of for why this exists.
    pub(crate) duo_labels: std::collections::HashMap<(String, String), String>,
    pub(crate) input: String,
    pub(crate) mode: PermissionMode,
    pub(crate) pending_permission: Option<Arc<crate::bridge::PermissionRequest>>,
    pub(crate) usage: Usage,
    pub(crate) turn_active: bool,
    /// Duo runs two turns at once — the bool derives from this count.
    /// Saturating because error paths can end a turn without its finish
    /// event; the next turn always re-establishes the truth.
    pub(crate) open_turns: usize,
    pub(crate) config: OpalineConfig,
    /// (provider id, model) of the current session — per the product rule
    /// that every session owns its model/provider.
    pub(crate) selection: Option<(String, String)>,
    pub(crate) settings: SettingsState,
    /// Test-only seam: when set, the devin key flow writes mcp.json here
    /// instead of the user's real ~/.opaline/mcp.json. Production leaves
    /// it None; anything else means a test can clobber the user's keys.
    pub mcp_path_override: Option<std::path::PathBuf>,
    /// Test seam for install enforcement: re-probing the machine on
    /// every consent click is right in production, but tests cannot
    /// depend on what the host has installed — they inject the probes
    /// the enforcement evaluates instead.
    pub mcp_probes_override: Option<opaline_tools::mcp_setup::RuntimeProbes>,
    pub(crate) settings_rx: std::sync::mpsc::Receiver<settings::SettingsEvent>,
    pub(crate) settings_tx: std::sync::mpsc::Sender<settings::SettingsEvent>,
    pub(crate) update: crate::update::UpdateState,
    pub(crate) update_rx: std::sync::mpsc::Receiver<crate::update::UpdateState>,
    pub(crate) update_tx: std::sync::mpsc::Sender<crate::update::UpdateState>,
    pub(crate) update_spawned: bool,
    pub(crate) status_line: String,
    pub(crate) startup_failed: bool,
    /// Once-gate for the first-launch mcp-setup scan — same discipline
    /// as update_spawned: drain_events runs per frame, spawning must not.
    pub(crate) mcp_setup_scan_spawned: bool,
    pub(crate) scroll_needed: bool,
    /// Fixture-only: render the real input card without a driver.
    pub force_ready: bool,
    pub(crate) attachments: Vec<PendingAttachment>,
    /// A send waiting on its attachment: the text flies the moment every
    /// chip leaves Processing. The annotation submit rides this — the
    /// annotated shot is written to disk, attached, and the structured
    /// feedback follows automatically instead of dying on the "still
    /// processing" refusal.
    pub(crate) deferred_send: Option<String>,
    pub(crate) preview_jobs: Vec<PreviewJob>,
    /// Worker binary for preview parsing. `None` = this very executable —
    /// production. Tests point it at the real built binary, because the
    /// test-runner exe does not implement --preview-one.
    pub preview_exe: Option<std::path::PathBuf>,
    /// View copy of the active host's input queue — the strip renders
    /// this; the canonical state lives in the host because the driver
    /// (and its queue) survives switching away.
    pub(crate) queued: Vec<String>,
    /// Reasoning effort of the current session — "" means provider default,
    /// persisted on the session row like provider and model.
    pub(crate) effort: String,
    /// What the running driver was built with — the difference is how a
    /// selector change is detected.
    pub(crate) effort_in_driver: String,
    /// The vault view: fleet knowledge visible to the human. `vault_open`
    /// is the mode switch — the main column shows knowledge instead of
    /// the transcript while it is true.
    pub vault: crate::vault_view::VaultView,
    pub vault_open: bool,
    /// Query text as of the last scan — the change detector that retriggers
    /// search without rescanning on every frame.
    pub(crate) vault_query_applied: String,
    /// Detected editors, probed once — installations don't appear
    /// mid-session in any reality the UI needs to track, and probing PATH
    /// is filesystem IO that has no business running per frame.
    pub(crate) editors: Option<Vec<opaline_fleet::editor::Editor>>,
    /// Mentor CLIs detected on PATH (claude/codex/opencode/gemini),
    /// probed once — same discipline as editors.
    pub(crate) cli_mentors: Option<Vec<opaline_core::mentor::CliMentor>>,
    /// What the running driver was built with — the composer select
    /// compares against this to detect a change needing a driver rebuild.
    pub(crate) mentor_in_driver: opaline_core::config::MentorSelection,
    /// The orchestration arrangement of the active session, synced from
    /// its row on every switch — the mode switcher's display state.
    pub(crate) arrangement: opaline_core::orchestra::Arrangement,
}

impl OpalineApp {
    pub fn new(workspace: PathBuf, config: OpalineConfig) -> Self {
        let (settings_tx, settings_rx) = std::sync::mpsc::channel();
        let (update_tx, update_rx) = std::sync::mpsc::channel();
        let mentor_in_driver = config.mentor.clone();
        OpalineApp {
            wiring: None,
            hosts: std::collections::HashMap::new(),
            active_workspace: String::new(),
            fleet_workspaces: Vec::new(),
            fleet_repos: Vec::new(),
            launch_dir: workspace.clone(),
            fleet_dir: None,
            workspace_path: workspace.clone(),
            ws_dialog: crate::ws_dialog::WsDialogState::new(),
            palette: None,
            inspector_pref: None,
            sidebar_pref: None,
            appearance_applied: None,
            run_swept_at: None,
            fps_text: None,
            view_mode: ViewMode::Chat,
            studio: None,
            studio_state: crate::studio_view::StudioState::default(),
            editor: crate::editor::EditorState::default(),
            video_editor: crate::video_editor::VideoEditorState::default(),
            game3d: crate::game3d_editor::Game3dEditorState::default(),
            workspace_surface_cache: None,
            badge_shown: 0,
            session_id: String::new(),
            sessions: Vec::new(),
            spill_stats: (0, 0),
            items: Vec::new(),
            open_bubbles: std::collections::HashMap::new(),
            duo_labels: std::collections::HashMap::new(),
            input: String::new(),
            mode: PermissionMode::Ask,
            pending_permission: None,
            usage: Usage::default(),
            turn_active: false,
            open_turns: 0,
            config,
            selection: None,
            settings: SettingsState::new(),
            mcp_path_override: None,
            mcp_probes_override: None,
            settings_rx,
            settings_tx,
            update: crate::update::UpdateState::Unknown,
            update_rx,
            update_tx,
            update_spawned: false,
            status_line: "готов".into(),
            startup_failed: false,
            mcp_setup_scan_spawned: false,
            force_ready: false,
            attachments: Vec::new(),
            deferred_send: None,
            preview_jobs: Vec::new(),
            preview_exe: None,
            queued: Vec::new(),
            effort: String::new(),
            effort_in_driver: String::new(),
            vault: crate::vault_view::VaultView::default(),
            vault_open: false,
            vault_query_applied: String::new(),
            editors: None,
            cli_mentors: None,
            mentor_in_driver,
            arrangement: opaline_core::orchestra::Arrangement::default(),
            scroll_needed: true,
        }
    }

    /// Test fixture: fleet registry in a tempdir — tests must never
    /// write to the user's real fleet.
    pub fn with_fleet_dir(mut self, dir: PathBuf) -> Self {
        self.fleet_dir = Some(dir);
        self
    }

    /// Builder-style initial permission mode (the selector changes it live
    /// afterwards; this only sets where the session starts).
    pub fn with_mode(mut self, mode: PermissionMode) -> Self {
        self.mode = mode;
        self
    }

    /// Test fixture: pre-set the reasoning effort before wiring — the first
    /// session inherits it, exercising the same path the selector drives.
    pub fn with_effort_setting(mut self, effort: &str) -> Self {
        self.effort = effort.to_string();
        self
    }

    /// Which work surface the active workspace owns. The answer is cached
    /// per path: project kind is immutable after creation, and the top bar
    /// asks every frame.
    pub(crate) fn active_workspace_surface(&mut self) -> WorkspaceSurface {
        if let Some((root, surface)) = &self.workspace_surface_cache {
            if root == &self.workspace_path {
                return *surface;
            }
        }
        let surface = opaline_studio::project::StudioProject::open(&self.workspace_path)
            .map(|p| match p.manifest.kind {
                opaline_studio::project::ProjectKind::DesignPrototype | opaline_studio::project::ProjectKind::DesignSystem => WorkspaceSurface::Design,
                opaline_studio::project::ProjectKind::Video => WorkspaceSurface::Video,
                opaline_studio::project::ProjectKind::Game3d => WorkspaceSurface::Game3d,
                opaline_studio::project::ProjectKind::Game => WorkspaceSurface::Code,
            })
            .unwrap_or(WorkspaceSurface::Code);
        self.workspace_surface_cache = Some((self.workspace_path.clone(), surface));
        surface
    }

    /// Mode validity is workspace-shaped: IDE in a studio project would
    /// hide its workbench, Design/Video anywhere else is an empty promise.
    /// Invalid states fall back to Chat rather than rendering a dead mode.
    pub(crate) fn normalize_view_mode(&mut self) {
        let surface = self.active_workspace_surface();
        if !self.view_mode.allowed(surface) {
            self.view_mode = ViewMode::Chat;
        }
    }

    /// Current session id — tests assert against persisted state.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Test/debug view of attachment states: "name:status" per chip.
    pub fn debug_attachments(&self) -> Vec<String> {
        self.attachments
            .iter()
            .map(|a| {
                let s = match &a.status {
                    AttachmentStatus::Processing => "processing".to_string(),
                    AttachmentStatus::Ready(p) => format!("ready:{}", p.note),
                    AttachmentStatus::Failed(e) => format!("failed:{e}"),
                };
                format!("{}:{}", a.file_name, s)
            })
            .collect()
    }

    /// Test/debug view of the display items: one-line summaries, stable
    /// enough for assertions in harness-driven tests.
    pub fn debug_items(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|item| match item {
                DisplayItem::User { text, .. } => format!("user: {}", text.lines().next().unwrap_or("")),
                DisplayItem::Assistant { text, done, .. } => format!("assistant{}: {}", if *done { "" } else { "…" }, text.lines().next().unwrap_or("")),
                DisplayItem::Reasoning { text } => format!("reasoning: {}", text.lines().next().unwrap_or("")),
                DisplayItem::Tool { name, status, .. } => format!("tool:{name}:{}", match status {
                    ToolStatus::Running => "running",
                    ToolStatus::Done => "done",
                    ToolStatus::Errored => "error",
                    ToolStatus::Denied => "denied",
                }),
                DisplayItem::System { text } => format!("system: {text}"),
                DisplayItem::Todos { items } => format!("todos: {} items", items.len()),
                DisplayItem::Delegation { nested, status, .. } => format!("delegation:{}:{}", match status {
                    ToolStatus::Running => "running",
                    ToolStatus::Done => "done",
                    ToolStatus::Errored => "error",
                    ToolStatus::Denied => "denied",
                }, nested.len()),
            })
            .collect()
    }

    /// Fleet state for tests and diagnostics: one tuple per registry row —
    /// (id, name, kind, status, path, turn_active, unread, needs_input).
    pub fn debug_workspaces(&self) -> Vec<(String, String, String, String, String, bool, bool, bool)> {
        self.fleet_workspaces
            .iter()
            .map(|w| {
                let host = self.hosts.get(&w.id);
                (
                    w.id.clone(),
                    w.name.clone(),
                    w.kind.name().to_string(),
                    w.status.name().to_string(),
                    w.path.clone(),
                    host.map(|h| h.turn_active).unwrap_or(false),
                    host.map(|h| h.unread).unwrap_or(w.unread),
                    host.map(|h| h.needs_input).unwrap_or(false),
                )
            })
            .collect()
    }

    /// Terminal panel content of the active workspace — test surface for
    /// the run-scripts pipeline.
    pub fn debug_terminal_output(&self) -> String {
        self.hosts
            .get(&self.active_workspace)
            .map(|h| h.run_snapshot.iter().map(|(_, _, out)| out.clone()).collect::<Vec<_>>().join("
"))
            .unwrap_or_default()
    }

    /// The run panel's actions for the active workspace — the test surface
    /// for the scaffold's opaline.json contract.
    pub fn debug_run_actions(&self) -> Vec<String> {
        self.hosts
            .get(&self.active_workspace)
            .map(|h| h.project_config.scripts.run.iter().map(|a| a.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Count of alive script processes across the active workspace.
    pub fn debug_active_scripts(&self) -> usize {
        self.hosts
            .get(&self.active_workspace)
            .map(|h| h.run_snapshot.iter().filter(|(_, alive, _)| *alive).count())
            .unwrap_or(0)
    }

    /// The sidebar ship action for the active workspace — the inspector's
    /// verdict as rendered.
    pub fn debug_ship_action_label(&self) -> Option<String> {
        let state = self.hosts.get(&self.active_workspace)?.ship.clone()?;
        opaline_fleet::ship::next_action(&state).map(|a| a.label().to_string())
    }

    /// Raw ship state of the active workspace — diagnostics.
    pub fn debug_ship_state(&self) -> String {
        match self.hosts.get(&self.active_workspace).and_then(|h| h.ship.clone()) {
            None => "none".into(),
            Some(s) => format!("dirty={} ahead={} behind={} never_pushed={} pr={} shippable={}", s.dirty, s.ahead, s.behind, s.never_pushed, s.pr.is_some(), s.shippable),
        }
    }

    /// Force a ship-state refresh — tests can't wait the staleness window.
    pub fn debug_force_ship_refresh(&mut self) {
        let ws = self.active_workspace.clone();
        self.maybe_refresh_ship(&ws, true);
    }

    /// Active workspace display name — test surface for navigation.
    pub fn debug_workspace_path(&self) -> PathBuf {
        self.workspace_path.clone()
    }

    pub fn debug_workspace_name(&self) -> String {
        self.fleet_workspaces
            .iter()
            .find(|w| w.id == self.active_workspace)
            .map(|w| w.name.clone())
            .unwrap_or_default()
    }

    pub fn active_workspace_id(&self) -> &str {
        &self.active_workspace
    }

    pub fn pending_permission_tool(&self) -> Option<String> {
        self.pending_permission.as_ref().map(|r| r.tool.clone())
    }

    pub fn is_turn_active(&self) -> bool {
        self.turn_active
    }

    /// A driver exists for the current session — false during onboarding
    /// and when the chosen provider is unusable.
    pub fn driver_ready(&self) -> bool {
        self.active_control().is_some()
    }

    /// Configured provider ids — debug/test surface.
    pub fn provider_models(&self, id: &str) -> Vec<String> {
        self.config.provider(id).map(|p| p.models.clone()).unwrap_or_default()
    }

    /// The session's orchestration topology — solo, or who drives and who
    /// executes. Tests assert the seeding; the composer reads the field.
    pub fn arrangement(&self) -> &opaline_core::orchestra::Arrangement {
        &self.arrangement
    }

    pub fn usage(&self) -> (u64, u64) {
        (self.usage.input, self.usage.output)
    }

    pub(crate) fn drain_events(&mut self) {
        // Collect first, apply after — the receiver borrow must end before
        // the events mutate self.
        let mut pending: Vec<GuiEvent> = Vec::new();
        let mut settings_events = Vec::new();
        if let Some(wiring) = &self.wiring {
            while let Ok(event) = wiring.events.try_recv() {
                pending.push(event);
            }
        }
        while let Ok(ev) = self.settings_rx.try_recv() {
            settings_events.push(ev);
        }
        while let Ok(state) = self.update_rx.try_recv() {
            self.update = state;
        }
        self.maybe_spawn_update_check();
        self.maybe_spawn_mcp_setup_scan();
        for event in pending {
            match event {
                GuiEvent::Runtime { workspace, session, event } => {
                    self.route_runtime_event(&workspace, &session, event);
                }
                GuiEvent::Permission { workspace, session, request } => {
                    self.route_permission(&workspace, &session, request);
                }
                GuiEvent::Ship { workspace, state } => {
                    if let Some(host) = self.hosts.get_mut(&workspace) {
                        host.ship = Some(*state);
                        host.ship_busy = false;
                        host.ship_fetched = opaline_fleet::model::now_millis();
                    }
                }
                GuiEvent::ShipActionDone { workspace, outcome } => {
                    if let Some(host) = self.hosts.get_mut(&workspace) {
                        host.ship_busy = false;
                    }
                    let visible = workspace == self.active_workspace;
                    if visible {
                        match &outcome {
                            Ok(()) => self.items.push(DisplayItem::System { text: "ship: действие завершено".into() }),
                            Err(e) => self.items.push(DisplayItem::System { text: format!("ship: {e}") }),
                        }
                        self.scroll_needed = true;
                    }
                    // Either way the state changed — force a re-read.
                    self.maybe_refresh_ship(&workspace, true);
                }
                GuiEvent::RuntimeEnded { workspace, session, error } => {
                    self.handle_runtime_ended(&workspace, &session, error);
                }
                GuiEvent::ToolsReady { workspace, session } => {
                    // The deferred MCP build's retry trigger. Valid only
                    // while everything it assumes still holds: same
                    // workspace in front, same session, and still no
                    // driver — a driver that materialized meanwhile (the
                    // user navigated and something else built one) makes
                    // the event stale, and re-entering would retire a
                    // live driver for no reason. control=None means no
                    // turn can have started — the composer is dead
                    // without a driver — so the rebuild interrupts
                    // nothing, structurally.
                    let current = workspace == self.active_workspace && session == self.session_id;
                    let driverless = self
                        .hosts
                        .get(&workspace)
                        .map(|h| h.control.is_none())
                        .unwrap_or(false);
                    if current && driverless {
                        self.switch_session(session);
                    }
                }
            }
        }
        for event in settings_events {
            self.apply_settings_event(event);
        }
    }

    /// The driver's death certificate. Rides the same FIFO channel as
    /// the driver's own events, so every event the dying driver ever
    /// emitted is necessarily drained before this — which is exactly
    /// what makes it a safe spawn trigger for the O9-15 deferred
    /// switch: nothing stale can arrive afterward.
    pub(crate) fn handle_runtime_ended(&mut self, workspace: &str, session: &str, error: Option<String>) {
        let visible = workspace == self.active_workspace && session == self.session_id;
        if visible {
            self.items.push(DisplayItem::System {
                text: format!("runtime ended{}", error.map(|e| format!(": {e}")).unwrap_or_default()),
            });
        }
        if let Some(host) = self.hosts.get_mut(workspace) {
            if host.active_session == session {
                host.turn_active = false;
                // The driver is DEAD — its control handle is a
                // letter box with nobody behind it. Keeping it
                // meant driver_ready() stayed true, the composer
                // stayed editable, and every message typed after
                // death went silently into a channel whose
                // receiver was gone. Drop the handle so the UI
                // re-enters the no-driver state honestly; a
                // fresh driver spawns on the next send intent.
                host.control = None;
            }
        }
        if visible {
            self.turn_active = false;
        }
        // O9-15: the deferred spawn fires NOW — the workspace's old
        // driver is certifiably dead, so the replacement cannot
        // execute tools concurrently with it. Two cases by where the
        // user is: still in the workspace means a plain re-entry of
        // switch_session; elsewhere means the spawn parks for return
        // — building the driver through the active-workspace lens
        // would construct it in the WRONG workspace, which is worse
        // than the old bug, not better.
        let deferred = self
            .hosts
            .get_mut(workspace)
            .and_then(|h| h.deferred_session.take());
        if let Some(target) = deferred {
            if self.active_workspace == workspace {
                self.switch_session(target);
            } else if let Some(host) = self.hosts.get_mut(workspace) {
                host.spawn_on_return = Some(target);
            }
        }
    }

    /// Whether the tagged event concerns what the user is looking at.
    fn is_visible(&self, workspace: &str, session: &str) -> bool {
        workspace == self.active_workspace && session == self.session_id
    }

    /// Re-read the session's task list from the store and upsert the
    /// single Todos transcript item — update-in-place semantics because
    /// the list is current state, not history: twenty todo_write calls in
    /// a turn must not produce twenty checklist entries.
    pub(crate) fn refresh_todos_item(&mut self) {
        let workspace = self.active_workspace.clone();
        let session = self.session_id.clone();
        let payload = self
            .hosts
            .get(&workspace)
            .and_then(|h| opaline_storage::todos::TodoStore::new(h.store.clone()).get(&session).ok().flatten());
        let items: Vec<(String, String)> = payload
            .and_then(|p| serde_json::from_str::<Vec<serde_json::Value>>(&p).ok())
            .unwrap_or_default()
            .iter()
            .filter_map(|v| {
                Some((v.get("content")?.as_str()?.to_string(), v.get("status")?.as_str()?.to_string()))
            })
            .collect();
        // An emptied list removes the item — state, not history.
        let existing = self.items.iter().position(|i| matches!(i, DisplayItem::Todos { .. }));
        match (existing, items.is_empty()) {
            (Some(pos), true) => {
                self.items.remove(pos);
                // Removal shifts every later index — the per-author open
                // bubbles ride positions, so they shift with it. (A bubble
                // can never BE the removed row: Todos is not Assistant.)
                for idx in self.open_bubbles.values_mut() {
                    if *idx > pos {
                        *idx -= 1;
                    }
                }
            }
            (Some(pos), false) => {
                self.items[pos] = DisplayItem::Todos { items };
            }
            (None, false) => {
                self.items.push(DisplayItem::Todos { items });
            }
            (None, true) => {}
        }
    }

    /// Answer the displayed permission card and drain the session's FIFO:
    /// the next parked question surfaces immediately. The queue deepens in
    /// practice exactly when the user navigates back and forth — the
    /// re-park path feeding it — so draining on ANSWER, not only on
    /// navigation, is what makes the queue real.
    pub(crate) fn answer_pending_permission(&mut self, granted: bool) {
        if let Some(req) = self.pending_permission.take() {
            req.answer(granted);
        } else {
            return;
        }
        let workspace = self.active_workspace.clone();
        let session = self.session_id.clone();
        if let Some(host) = self.hosts.get_mut(&workspace) {
            if let Some(mut queue) = host.parked_permissions.remove(&session) {
                if !queue.is_empty() {
                    let next = queue.remove(0);
                    self.pending_permission = Some(next);
                    if !queue.is_empty() {
                        host.parked_permissions.insert(session.clone(), queue);
                    }
                }
            }
            // needs-input ends only when nothing is left for any session
            // of this workspace.
            host.needs_input = host.parked_permissions.values().any(|q| !q.is_empty());
        }
    }

    /// Permission routing: visible session surfaces the card immediately;
    /// anything else parks in the host and lights the needs-input state —
    /// the control tower's whole reason to exist. FIFO per session, so
    /// questions answer in the order the agent asked them.
    pub(crate) fn route_permission(&mut self, workspace: &str, session: &str, request: Arc<crate::bridge::PermissionRequest>) {
        if self.is_visible(workspace, session) && self.pending_permission.is_none() {
            self.pending_permission = Some(request);
            return;
        }
        if let Some(host) = self.hosts.get_mut(workspace) {
            host.needs_input = true;
            host.parked_permissions
                .entry(session.to_string())
                .or_default()
                .push(request);
        }
    }

    /// The two-track update every runtime event gets: host state ALWAYS
    /// (the sidebar's truth), the visible transcript ONLY when the user is
    /// looking at this exact session. A background turn finishing is an
    /// unread marker, not a leak.
    pub(crate) fn route_runtime_event(&mut self, workspace: &str, session: &str, event: RuntimeEvent) {
        // Visibility first — the mutable host borrow below must not fight it.
        let visible = self.is_visible(workspace, session);
        // Host bookkeeping first.
        // Contract enforcement is a TurnFinished-only obligation — an
        // interrupted turn means the user seized control (enforcement then
        // is a machine fighting its owner) and an errored turn never
        // honestly completed.
        let mut contract_due = false;
        if let Some(host) = self.hosts.get_mut(workspace) {
            if host.active_session == session {
                match &event {
                    RuntimeEvent::TurnStarted { .. } => {
                        host.turn_active = true;
                        host.queued.clear();
                    }
                    RuntimeEvent::TurnFinished { .. } | RuntimeEvent::Interrupted | RuntimeEvent::Error(_) => {
                        let was_active = host.turn_active;
                        host.turn_active = false;
                        if matches!(&event, RuntimeEvent::Interrupted | RuntimeEvent::Error(_)) {
                            host.queued.clear();
                        }
                        if matches!(&event, RuntimeEvent::TurnFinished { .. }) {
                            contract_due = true;
                        }
                        // Finished while unwatched — exactly the unread
                        // semantics the control tower promises.
                        if was_active && !visible {
                            host.unread = true;
                            if let Some(wiring) = &self.wiring {
                                let _ = wiring.fleet.set_unread(workspace, true);
                            }
                            self.refresh_fleet();
                        }
                    }
                    RuntimeEvent::InputQueued { text } => {
                        host.queued.push(text.clone());
                    }
                    _ => {}
                }
            }
        }
        if contract_due {
            self.enforce_skill_contracts(workspace, session);
        }

        if !visible {
            return;
        }
        // The visible track: keep the strip mirrored from the host so
        // switching back shows the queue exactly as the driver holds it.
        if let Some(host) = self.hosts.get(workspace) {
            self.queued = host.queued.clone();
        }
        self.apply_runtime_event(event);
    }

    /// Skill-contract enforcement for the GUI (O7-05): whatever the session
    /// activated declared machine-checkable outputs, and the machine checks
    /// them at turn end — the same contract the CLI enforces, because a
    /// contract that only exists in one frontend is a convention, not a
    /// contract. Exactly one confrontation per unique missing-report per
    /// session, durable across restarts: the turn that ENDS the
    /// confrontation re-enters this very function, and without the durable
    /// dedup an unmet contract would loop machine turns forever — a nag,
    /// not enforcement.
    fn enforce_skill_contracts(&mut self, workspace: &str, session: &str) {
        // The driver is the only way in — a session without one cannot be
        // confronted at all, and pretending otherwise is silent death.
        let Some(host) = self.hosts.get(workspace) else { return };
        if host.active_session != session {
            return;
        }
        let Some(control) = host.control.clone() else { return };
        let visible = self.is_visible(workspace, session);

        let Some(ws_row) = self.fleet_workspaces.iter().find(|w| w.id == workspace).cloned() else { return };
        let path = std::path::PathBuf::from(&ws_row.path);
        let activated = opaline_skills::activated_slugs(&path, session);
        if activated.is_empty() {
            return;
        }
        let repo_path = self
            .wiring
            .as_ref()
            .and_then(|wiring| wiring.fleet.repo(&ws_row.repo_id).ok().flatten())
            .map(|r| std::path::PathBuf::from(r.path));
        let skills_dir = opaline_tools::skill::skills_dir_for_workspace(&path, repo_path.as_deref());
        // A scan failure skips enforcement rather than killing the turn's
        // epilogue — same discipline as the CLI: the confrontation loop
        // must never be why finished work reports failure.
        let catalog = opaline_skills::scan(&skills_dir).unwrap_or_default();
        let mut missing_report = Vec::new();
        for slug in &activated {
            if let Some(skill) = catalog.iter().find(|s| &s.slug == slug) {
                let missing = opaline_skills::missing_requires(&path, &skill.requires);
                if !missing.is_empty() {
                    missing_report.push(format!("skill '{slug}' requires missing: {}", missing.join(", ")));
                }
            }
        }
        if missing_report.is_empty() {
            return;
        }
        let report_text = missing_report.join("\n");
        // THE loop guard, durable: this exact report already cost its one
        // confrontation — re-firing would be the machine nagging.
        if opaline_skills::confrontation_already_sent(&path, session, &report_text) {
            return;
        }
        let confront = format!(
            "CONTRACT CHECK — machine enforcement, not a request:\n{report_text}\n\n\
             You activated these skills and their mandatory outputs do not exist in the workspace. \
             Either produce them now (the usual case — finish the procedure), or state precisely \
             why the requirement does not apply to this task. One of the two — the turn does not \
             pass on silence."
        );
        // The record rides ONLY a delivered confrontation: a send into a
        // dead channel is no confrontation, and recording it would kill
        // the contract silently — the next real turn retries instead.
        if !control.send(confront) {
            return;
        }
        opaline_skills::record_confronted_report(&path, session, &report_text);
        // Honesty in the visible transcript: a machine turn the user never
        // typed is indistinguishable from a possession unless it says what
        // it is. Background sessions need nothing here — the turn's own
        // events already drive their unread bookkeeping.
        if visible {
            self.items.push(DisplayItem::System {
                text: format!(
                    "контракт скиллов: обязательные результаты не существуют — машинный confrontation-ход\n{report_text}"
                ),
            });
            self.scroll_needed = true;
        }
    }

    fn apply_settings_event(&mut self, event: settings::SettingsEvent) {
        match event {
            settings::SettingsEvent::PingResult { provider_id, outcome } => {
                let text = match outcome {
                    Ok(n) => format!("соединение есть, моделей видно: {n}"),
                    Err(e) => format!("ошибка соединения: {e}"),
                };
                self.settings.status.insert(provider_id, text);
            }
            settings::SettingsEvent::Models { provider_id, outcome } => {
                match outcome {
                    Ok(models) => {
                        if let Some(entry) = self.config.providers.iter_mut().find(|p| p.id == provider_id) {
                            entry.models = models.clone();
                            let _ = self.config.save();
                        }
                        self.settings
                            .status
                            .insert(provider_id, format!("модели загружены: {}", models.len()));
                        // A session waiting driverless since startup gets
                        // its driver now — configuration unblocked it.
                        if self.active_control().is_none() && !self.session_id.is_empty() {
                            let id = self.session_id.clone();
                            self.switch_session(id);
                        }
                    }
                    Err(e) => {
                        self.settings.status.insert(provider_id, format!("не удалось загрузить модели: {e}"));
                    }
                }
            }
            settings::SettingsEvent::Probe { outcome } => {
                self.settings.probing = false;
                self.settings.probe_done = true;
                self.settings.local_candidates = outcome;
            }
            settings::SettingsEvent::McpScan { outcome } => {
                self.settings.mcp_scanning = false;
                self.settings.mcp_scan = Some(outcome);
            }
        }
    }

    /// Map a duo chair ("a"/"b") to the model label the transcript
    /// displays. Reads the session arrangement once per event — cheap
    /// enough at event rates, honest when the arrangement never changes.
    fn duo_label_of(&mut self, author: &str) -> String {
        // Memoized per session: an arrangement never changes mid-session,
        // and the uncached read cost a SQLite roundtrip on EVERY streaming
        // delta — hundreds of point queries per second on the UI thread.
        let key = self.session_id.clone();
        if let Some(cached) = self.duo_labels.get(&(key.clone(), author.to_string())) {
            return cached.clone();
        }
        let resolved = {
            let ws_id = self.active_workspace.clone();
            let cell = self
                .hosts
                .get(&ws_id)
                .and_then(|host| {
                    opaline_core::SessionStore::new(host.store.clone())
                        .arrangement_cell(&self.session_id)
                        .ok()
                        .flatten()
                })
                .unwrap_or_default();
            match (opaline_core::orchestra::Arrangement::from_column(&cell), author) {
                (opaline_core::orchestra::Arrangement::Duo { a, .. }, "a") => a.model,
                (opaline_core::orchestra::Arrangement::Duo { b, .. }, "b") => b.model,
                _ => author.to_string(),
            }
        };
        self.duo_labels.insert((key, author.to_string()), resolved.clone());
        resolved
    }

    pub(crate) fn apply_runtime_event(&mut self, event: RuntimeEvent) {
        // Duo streams arrive wrapped — peel the chair tag off and thread
        // it through as raw authorship. Solo events are bare; their
        // author is empty and every arm below behaves exactly as before.
        let (author, event) = match event {
            RuntimeEvent::Authored(author, inner) => (self.duo_label_of(&author), *inner),
            bare => (String::new(), bare),
        };
        self.scroll_needed = true;
        match event {
            RuntimeEvent::Authored(..) => unreachable!("peeled above"),
            RuntimeEvent::TextDelta(delta) => {
                // Concurrent voices append to their OWN open bubble
                // wherever it sits in the transcript — never to a bubble
                // of another author, never a new bubble just because the
                // partner's rows interleaved. Strict lane alternation used
                // to shatter each voice into one bubble per lane-switch:
                // 1-9 characters apiece, both lanes lossless yet completely
                // unreadable (reproduced in duo_streaming_never_loses_a_delta).
                // A bubble closes only at its OWN lane's boundaries —
                // its tool calls, its turn end — never at foreign ones.
                let open = self.open_bubbles.get(&author).copied().and_then(|idx| {
                    match self.items.get(idx) {
                        Some(DisplayItem::Assistant { author: a, done: false, .. }) if *a == author => Some(idx),
                        _ => None,
                    }
                });
                if let Some(idx) = open {
                    if let Some(DisplayItem::Assistant { text, .. }) = self.items.get_mut(idx) {
                        text.push_str(&delta);
                    }
                } else {
                    self.items.push(DisplayItem::Assistant { text: delta, done: false, author: author.clone() });
                    self.open_bubbles.insert(author.clone(), self.items.len() - 1);
                }
            }
            RuntimeEvent::ReasoningDelta(delta) => match self.items.last_mut() {
                Some(DisplayItem::Reasoning { text }) => text.push_str(&delta),
                _ => self.items.push(DisplayItem::Reasoning { text: delta }),
            },
            RuntimeEvent::ToolCallStarted { id, name, args } => {
                // A tool boundary closes the bubble of the lane that acts,
                // not whatever bubble happens to sit last — the partner's
                // monologue is not interrupted by this lane's hands.
                if let Some(idx) = self.open_bubbles.remove(&author) {
                    if let Some(DisplayItem::Assistant { done, .. }) = self.items.get_mut(idx) {
                        *done = true;
                    }
                }
                if author.is_empty() {
                    if let Some(DisplayItem::Assistant { done, .. }) = self.items.last_mut() {
                        *done = true;
                    }
                }
                let summary = crate::transcript::summarize_args(&args);
                self.items.push(DisplayItem::Tool { call_id: id, name, summary, status: ToolStatus::Running, preview: String::new() });
            }
            RuntimeEvent::ToolCompleted { id, name, preview, is_error, millis } => {
                // Pairing is by the provider's tool-call id, not position
                // or name: parallel read batches and duo lanes interleave
                // same-name completions in any order, and only the id
                // survives the shuffle. The name-match fallback covers
                // rows rebuilt from history, which never run anyway.
                let row = self.items.iter_mut().rev().find(|it| {
                    matches!(it, DisplayItem::Tool { call_id: c, status: ToolStatus::Running, .. } if *c == id)
                    || matches!(it, DisplayItem::Tool { call_id: c, name: n, status: ToolStatus::Running, .. } if c.is_empty() && *n == name)
                });
                if let Some(DisplayItem::Tool { status, preview: p, .. }) = row {
                    *status = if is_error { ToolStatus::Errored } else { ToolStatus::Done };
                    *p = format!("{} ({}ms)", preview.lines().next().unwrap_or(""), millis);
                }
                if name == "todo_write" && !is_error {
                    self.refresh_todos_item();
                }
                if name == "delegate" && !is_error {
                    // The ward finished — its segment is persisted now, so
                    // the bare tool row becomes the nested block without
                    // waiting for a session rebuild.
                    let ws_id = self.active_workspace.clone();
                    if let Some(host) = self.hosts.get(&ws_id) {
                        let sessions = opaline_core::SessionStore::new(host.store.clone());
                        let ward = sessions
                            .load_messages(&format!("{}-ward", self.session_id))
                            .unwrap_or_default();
                        crate::transcript::stitch_delegations(&mut self.items, &ward);
                    }
                }
            }
            RuntimeEvent::ToolDenied { id, name, reason } => {
                // A denial resolves the Running row the Started event
                // already opened (execute_one announces the call before
                // adjudication) — without this the row spun forever and a
                // second row duplicated it. Only when no such row exists
                // (events replayed, or a denial without a start) does the
                // denial stand alone.
                let row = self.items.iter_mut().rev().find(|it| {
                    matches!(it, DisplayItem::Tool { call_id: c, status: ToolStatus::Running, .. } if *c == id)
                });
                if let Some(DisplayItem::Tool { status, preview, .. }) = row {
                    *status = ToolStatus::Denied;
                    *preview = reason;
                } else {
                    self.items.push(DisplayItem::Tool { call_id: id, name, summary: String::new(), status: ToolStatus::Denied, preview: reason });
                }
            }
            RuntimeEvent::ToolPermissionAsked { .. } => {}
            RuntimeEvent::TurnStarted { seq } => {
                self.open_turns = self.open_turns.saturating_add(1);
                self.turn_active = true;
                self.queued.clear();
                self.status_line = format!("turn {seq} — работаю");
            }
            RuntimeEvent::TurnFinished { usage, stop_reason, .. } => {
                self.refresh_sessions();
                self.open_turns = self.open_turns.saturating_sub(1);
                self.turn_active = self.open_turns > 0;
                self.usage.input += usage.input;
                self.usage.output += usage.output;
                self.usage.cache_read += usage.cache_read;
                self.usage.cache_write += usage.cache_write;
                self.status_line = format!("готов — {stop_reason}");
                if let Some(idx) = self.open_bubbles.remove(&author) {
                    if let Some(DisplayItem::Assistant { done, .. }) = self.items.get_mut(idx) {
                        *done = true;
                    }
                }
                if author.is_empty() {
                    if let Some(DisplayItem::Assistant { done, .. }) = self.items.last_mut() {
                        *done = true;
                    }
                }
                // The studio's live loop: browser previews reload and the
                // design panel re-shoots in the agent's rhythm. No-op for
                // non-studio workspaces by construction inside.
                self.studio_after_turn();
            }
            RuntimeEvent::SystemNote(text) => {
                self.items.push(DisplayItem::System { text });
            }
            RuntimeEvent::Interrupted => {
                self.items.push(DisplayItem::System { text: "— прервано —".into() });
                self.open_turns = 0;
                self.turn_active = false;
                // Interrupt discards the queue in the core — the strip
                // reflects that honestly instead of promising work that
                // will never run.
                self.queued.clear();
            }
            RuntimeEvent::InputQueued { text } => {
                // Host state already updated by the router; the view copy
                // was refreshed there too — nothing to do but keep the
                // event consumed. (Kept explicit for the reader.)
                let _ = text;
            }
            RuntimeEvent::SteeringInjected { text } => {
                self.items.push(DisplayItem::System { text: format!("steering: {text}") });
            }
            RuntimeEvent::Error(e) => {
                self.items.push(DisplayItem::System { text: format!("ошибка: {e}") });
                self.open_turns = self.open_turns.saturating_sub(1);
                self.turn_active = self.open_turns > 0;
            }
            RuntimeEvent::Compacted { before_messages, after_messages } => {
                self.items.push(DisplayItem::System {
                    text: format!("контекст уплотнён: {before_messages}→{after_messages} сообщений"),
                });
            }
        }
    }

    /// Attach files: enqueue the chips immediately and spawn one worker
    /// process per file. Parsing anything untrusted in the UI process is
    /// not on the table — the worker isolation is the design, not a detail.
    pub fn attach_paths(&mut self, paths: Vec<std::path::PathBuf>) {
        let exe = self.preview_exe.clone().or_else(|| std::env::current_exe().ok());
        for path in paths {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            self.attachments.push(PendingAttachment {
                path: path.clone(),
                file_name,
                status: AttachmentStatus::Processing,
                thumb: None,
            });
            // One worker per distinct path: a duplicate attachment's chip
            // resolves through the job already in flight — its outcome
            // applies to every chip of the path (see apply_preview_outcome).
            let already_running = self.preview_jobs.iter().any(|j| j.path() == path);
            if let Some(exe) = &exe {
                if !already_running {
                    match PreviewJob::spawn(exe, path.clone()) {
                        Ok(job) => self.preview_jobs.push(job),
                        Err(e) => {
                            if let Some(last) = self.attachments.last_mut() {
                                last.status = AttachmentStatus::Failed(format!("воркер не запустился: {e}"));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Non-blocking sweep of preview workers; called once per frame. While
    /// any job is still running the caller asks for another frame soon —
    /// the chips animate themselves without a timer thread.
    fn poll_previews(&mut self) -> bool {
        let mut any_pending = false;
        let mut outcomes = Vec::new();
        for job in &mut self.preview_jobs {
            match job.poll() {
                Some(outcome) => outcomes.push(outcome),
                None => any_pending = true,
            }
        }
        self.preview_jobs.retain(|j| outcomes.iter().all(|(p, _)| p != j.path()));
        for (path, result) in outcomes {
            self.apply_preview_outcome(&path, result);
        }
        any_pending
    }

    /// Apply one worker outcome to the chips. EVERY chip carrying this
    /// path resolves — attaching the same file twice is odd but legal,
    /// and resolving only the first was how the second chip stayed
    /// Processing forever, which zалипало every later send behind the
    /// not-ready gate (O9-17). The outcome is identical for identical
    /// paths by construction, so cloning per chip is the honest cost.
    pub(crate) fn apply_preview_outcome(&mut self, path: &std::path::Path, result: Result<crate::preview::Preview, String>) {
        for att in self.attachments.iter_mut().filter(|a| a.path == path) {
            match &result {
                Ok(preview) => {
                    att.thumb = preview.image_base64.as_ref().and_then(|b64| {
                        use base64::Engine;
                        base64::engine::general_purpose::STANDARD
                            .decode(b64)
                            .ok()
                            .and_then(|jpeg| crate::preview::bitmap_from_jpeg(&jpeg))
                    });
                    att.status = AttachmentStatus::Ready(Box::new(preview.clone()));
                }
                Err(e) => att.status = AttachmentStatus::Failed(e.clone()),
            }
        }
    }

    pub(crate) fn send_input(&mut self, steer: bool) {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        // Attachments still being parsed must not fly half-ready: the send
        // waits for them, loudly, instead of silently dropping context the
        // user believes they attached.
        if self.attachments.iter().any(|a| matches!(a.status, AttachmentStatus::Processing)) {
            self.items.push(DisplayItem::System {
                text: "вложения ещё обрабатываются — дождитесь превью или удалите их".into(),
            });
            self.scroll_needed = true;
            return;
        }
        let control = self.active_control().cloned();
        if let Some(control) = control.as_ref() {
            // Mentions expand for the model; the transcript shows what the
            // human actually typed.
            let mut expanded = opaline_core::mentions::expand(&self.workspace_path, &text);
            let mut images = Vec::new();
            let mut refs = Vec::new();
            for att in self.attachments.drain(..) {
                match att.status {
                    AttachmentStatus::Ready(preview) => {
                        if let (Some(b64), Some(mime)) = (&preview.image_base64, &preview.image_mime) {
                            images.push((mime.clone(), b64.clone()));
                        } else if let Some(excerpt) = &preview.excerpt {
                            expanded.push_str(&format!(
                                "\n\n[вложение: {} — {}]\n{}",
                                att.file_name, preview.note, excerpt
                            ));
                        } else {
                            expanded.push_str(&format!(
                                "\n\n[вложение: {} — {}, содержимое не извлекается в текст; путь: {}]",
                                att.file_name,
                                preview.note,
                                att.path.display()
                            ));
                        }
                        refs.push(AttachmentRef {
                            file_name: att.file_name,
                            note: preview.note.clone(),
                            thumb: att.thumb.clone(),
                        });
                    }
                    AttachmentStatus::Failed(e) => {
                        expanded.push_str(&format!("\n\n[вложение {} не прочиталось: {}]", att.file_name, e));
                        refs.push(AttachmentRef {
                            file_name: att.file_name,
                            note: format!("ошибка: {e}"),
                            thumb: None,
                        });
                    }
                    AttachmentStatus::Processing => unreachable!("pending attachments block the send"),
                }
            }
            let delivered = if steer || !self.turn_active {
                control.send_with_images(expanded, images)
            } else {
                // Queue mode: the input waits for the running turn instead
                // of redirecting it. Images ride along when the turn forms.
                control.inbox.send(opaline_core::UserInput {
                    text: expanded,
                    images,
                    mode: opaline_core::InputMode::Queue,
                }).is_ok()
                // The strip is fed exclusively by the core's InputQueued
                // events — one source of truth. An input sent in the seam
                // between turns skips the strip and becomes the next turn
                // directly, which is the truth of what happened to it.
            };
            if delivered {
                self.items.push(DisplayItem::User { text, attachments: refs });
                self.input.clear();
            } else {
                // The driver is dead and the channel is closed — showing the
                // bubble here is how the message used to VANISH: the user
                // saw their text in the transcript and no agent ever read
                // it. Keep the draft in the input box instead, say so, and
                // surface the death; re-sending is one Enter away once a
                // driver exists again.
                self.items.push(DisplayItem::System {
                    text: "драйвер мёртв — сообщение не доставлено и сохранено в поле ввода; отправьте снова после перезапуска сессии".into(),
                });
                self.scroll_needed = true;
            }
        } else {
            // No driver at all — O6-02 makes this reachable in the wild:
            // during the deferred-MCP window the composer is replaced by
            // the connecting panel, but a send intent can still arrive
            // through a stale frame. Without this branch the message
            // vanished silently: no bubble, no error, no delivery.
            self.items.push(DisplayItem::System {
                text: "инструменты ещё подключаются — сообщение сохранено в поле ввода; отправьте снова, когда драйвер появится".into(),
            });
            self.scroll_needed = true;
        }
    }

    /// One upstream-update check per app run, on its own thread — a
    /// blocking ureq GET must not sit on the wiring runtime's workers.
    /// Opt-out through config; builds without a git stamp never check.
    /// Failures resolve to nothing: the absence of a chip IS the answer.
    /// The first-launch half of mcp-setup: scan the machine once,
    /// silently — probing versions of the user's own tools is read-only
    /// and consent-free; CONSENT governs installing, never looking.
    /// The scan doubles as the settings dialog's data, so a user who
    /// opens the section later sees it already filled. Runs only while
    /// the offer was never answered — after that, scanning is the
    /// dialog's explicit button.
    fn maybe_spawn_mcp_setup_scan(&mut self) {
        if self.mcp_setup_scan_spawned {
            return;
        }
        self.mcp_setup_scan_spawned = true;
        if self.config.mcp_setup_prompted.unwrap_or(false) {
            return;
        }
        if self.wiring.is_some() {
            self.spawn_mcp_scan();
        }
    }

    fn maybe_spawn_update_check(&mut self) {
        if self.update_spawned {
            return;
        }
        self.update_spawned = true;
        if !self.config.update_check.unwrap_or(true) {
            return;
        }
        let Some(sha) = crate::update::build_sha() else { return };
        if !matches!(self.update, crate::update::UpdateState::Unknown) {
            return;
        }
        let tx = self.update_tx.clone();
        let sha = sha.to_string();
        std::thread::spawn(move || {
            if let Some(state) = crate::update::check_upstream(&sha) {
                let _ = tx.send(state);
            }
        });
    }

    /// Spawn the async ping/fetch work on the tokio runtime — never on the
    /// UI thread. Results come back through the settings channel.
    fn spawn_settings_work(&mut self, provider_id: String, fetch_models: bool) {
        let Some(entry) = self.config.provider(&provider_id).cloned() else { return };
        let Some(wiring) = &self.wiring else { return };
        let tx = self.settings_tx.clone();
        let wake = wiring.wake.clone();
        self.settings.status.insert(provider_id.clone(), "проверяю…".into());
        wiring.tokio.spawn(async move {
            let outcome = opaline_providers::registry::fetch_models_for_kind(entry.kind.wire_key(), &entry.base_url, entry.api_key.as_deref())
                .await
                .map_err(|e| format!("{e:#}"));
            let event = if fetch_models {
                settings::SettingsEvent::Models { provider_id, outcome }
            } else {
                settings::SettingsEvent::PingResult { provider_id, outcome: outcome.map(|m| m.len()) }
            };
            let _ = tx.send(event);
            wake();
        });
    }

    /// One click → the detached updater takes over: wait for this process
    /// to exit, pull, rebuild the release binaries, relaunch. This process
    /// must be gone before the build starts (cargo cannot relink a
    /// running exe) — quitting is the caller's move on success.
    fn begin_self_update(&mut self) -> Result<(), String> {
        let repo = crate::update::self_update_repo().ok_or_else(|| {
            "рядом с исполняемым файлом нет git-копии — установленная копия обновляется установщиком".to_string()
        })?;
        crate::update::spawn_self_update(&repo)
            .map(|_| ())
            .map_err(|e| format!("{e:#}"))
    }

    /// Scan the machine for the curated MCP catalog: runtime probes
    /// (node/uvx/docker/git/chrome) plus the configured-name set, then
    /// per-entry evaluation. The probes spawn `--version` processes —
    /// blocking work, so the scan rides a blocking task off the UI
    /// thread exactly like the local-inference probe rides async IO.
    fn spawn_mcp_scan(&mut self) {
        let Some(wiring) = &self.wiring else { return };
        if self.settings.mcp_scanning {
            return;
        }
        self.settings.mcp_scanning = true;
        let tx = self.settings_tx.clone();
        let wake = wiring.wake.clone();
        let path_override = self.mcp_path_override.clone();
        let probes_override = self.mcp_probes_override.clone();
        wiring.tokio.spawn(async move {
            let outcome = tokio::task::spawn_blocking(move || {
                let probes = probes_override.unwrap_or_else(opaline_tools::mcp_setup::probe_runtimes);
                let configured = match &path_override {
                    Some(p) => opaline_tools::mcp_setup::configured_server_names_at(p),
                    None => opaline_tools::mcp_setup::configured_server_names(),
                };
                opaline_tools::mcp_setup::evaluate_offers(&probes, &configured)
            })
            .await
            .unwrap_or_default();
            let _ = tx.send(settings::SettingsEvent::McpScan { outcome });
            wake();
        });
    }

    /// Apply one catalog entry after its per-server consent click.
    /// The click is rare and the probes are a handful of fast `--version`
    /// spawns — synchronous is honest here, exactly like the devin
    /// key save doing file IO inline. The enforcement re-evaluates
    /// requirements inside apply_selection_at: a stale scan row cannot
    /// install onto a machine that no longer qualifies.
    fn install_mcp_entry(&mut self, id: &str) {
        let key = format!("mcp:{id}");
        let Some(entry) = opaline_tools::mcp_setup::catalog().iter().find(|e| e.id == id) else {
            self.settings.status.insert(key, "неизвестная запись каталога".into());
            return;
        };
        let probes = opaline_tools::mcp_setup::probe_runtimes();
        let write = match &self.mcp_path_override {
            Some(path) => opaline_tools::mcp_setup::apply_selection_at(&[entry], path, &probes),
            None => opaline_tools::mcp_setup::apply_selection(&[entry]),
        };
        match write {
            Ok(_) => {
                self.settings.status.insert(
                    key,
                    "установлено — сервер подключится после перезапуска".into(),
                );
                // The row flips to installed immediately — the write
                // already succeeded, so waiting for a rescan would be
                // pretending uncertainty we do not have.
                if let Some(offers) = &mut self.settings.mcp_scan {
                    for (e, state) in offers.iter_mut() {
                        if e.id == id {
                            *state = opaline_tools::mcp_setup::OfferState::AlreadyConfigured;
                        }
                    }
                }
            }
            Err(e) => {
                self.settings.status.insert(key, format!("не установился: {e:#}"));
            }
        }
    }

    /// Probe the well-known local inference servers. Dead ports on
    /// loopback refuse instantly, so the scan is cheap; live ones answer
    /// GET /models, which doubles as the model-list source. Inference on
    /// these servers is free — that is the entire reason this exists.
    fn spawn_local_probe(&mut self) {
        let Some(wiring) = &self.wiring else { return };
        if self.settings.probing {
            return;
        }
        self.settings.probing = true;
        let tx = self.settings_tx.clone();
        let wake = wiring.wake.clone();
        wiring.tokio.spawn(async move {
            let mut found = Vec::new();
            for (id, title, base_url) in LOCAL_CANDIDATES {
                let probe = opaline_providers::registry::fetch_models_with_hint(base_url, None);
                if let Ok(Ok((models, hint))) =
                    tokio::time::timeout(std::time::Duration::from_secs(3), probe).await
                {
                    if !models.is_empty() {
                        found.push(settings::LocalCandidate {
                            id: id.into(),
                            // The server's own announcement wins over the
                            // port guess — that is how an engine on a
                            // custom port is still named right.
                            title: hint.unwrap_or(title).to_string(),
                            base_url: base_url.into(),
                            models,
                        });
                    }
                }
            }
            // Onyxine (formerly TensorHive) picks the first free port in
            // 8489..=8509 when its GUI spawns the engine, so one fixed URL
            // cannot find it. Dead loopback ports refuse instantly; the
            // short timeout guards a port that accepts but never answers.
            // Existing user configs keyed on the legacy "tensorhive" id are
            // NOT broken by this rename: a configured provider carries its
            // own base_url, the id is only a label — the scan merely offers
            // the canonical name to new configurations.
            for port in 8489u16..=8509 {
                let base_url = format!("http://127.0.0.1:{port}/v1");
                let probe = opaline_providers::registry::fetch_models(&base_url, None);
                if let Ok(Ok(models)) =
                    tokio::time::timeout(std::time::Duration::from_millis(800), probe).await
                {
                    if !models.is_empty() {
                        found.push(settings::LocalCandidate {
                            id: "onyxine".into(),
                            title: "Onyxine".into(),
                            base_url,
                            models,
                        });
                        break;
                    }
                }
            }
            let _ = tx.send(settings::SettingsEvent::Probe { outcome: found });
            wake();
        });
    }
}

/// The well-known local inference endpoints the probe scans, in scan
/// order — every documented default port the ecosystem actually uses.
/// Port → title is the GUESS; a server that announces itself through
/// `owned_by` in its own /models response overrides it (see
/// `registry::engine_hint`), so a nonstandard port is still named right.
/// Shared ports carry both names: 8080 is the legacy llama.cpp default
/// AND Strata's model-server default; 8000 is vLLM's default, under which
/// disk-streaming engines (Colibri) and Kolibri setups usually serve.
/// llama.cpp carries both of its own defaults: 9931 since v0.7.0 — what
/// the Microsoft Store "llama.cpp Server" build and any fresh download
/// serve — and 8080 for older builds still in the wild. Onyxine is
/// scanned separately over its dynamic range (8489..=8509).
pub(crate) const LOCAL_CANDIDATES: [(&str, &str, &str); 12] = [
    ("dmr", "Docker Model Runner", "http://127.0.0.1:12434/engines/v1"),
    ("ollama", "Ollama", "http://127.0.0.1:11434/v1"),
    ("lm-studio", "LM Studio", "http://127.0.0.1:1234/v1"),
    ("jan", "Jan", "http://127.0.0.1:1337/v1"),
    ("llama.cpp", "llama.cpp", "http://127.0.0.1:9931/v1"),
    ("llama.cpp", "llama.cpp / Strata", "http://127.0.0.1:8080/v1"),
    ("vllm", "vLLM", "http://127.0.0.1:8000/v1"),
    ("koboldcpp", "KoboldCpp", "http://127.0.0.1:5001/v1"),
    ("text-gen-webui", "text-generation-webui", "http://127.0.0.1:5000/v1"),
    ("gpt4all", "GPT4All", "http://127.0.0.1:4891/v1"),
    ("litellm", "LiteLLM", "http://127.0.0.1:4000/v1"),
    ("sglang", "SGLang", "http://127.0.0.1:30000/v1"),
];

impl App for OpalineApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.ensure_wiring(ui);
        self.drain_events();

        // Ship inspector: keep the active workspace's state fresh without
        // a timer thread — frames are constant anyway while the app runs.
        if !self.active_workspace.is_empty() {
            let ws = self.active_workspace.clone();
            self.maybe_refresh_ship(&ws, false);
        }

        // Application badge: how many workspaces wait on the human —
        // the tower's count on the taskbar icon itself.
        let waiting = self
            .hosts
            .values()
            .filter(|h| h.unread || h.needs_input)
            .count();
        if waiting != self.badge_shown {
            if waiting == 0 {
                ui.clear_badge();
            } else {
                ui.set_badge(waiting);
            }
            self.badge_shown = waiting;
        }

        // Attention edges: a background workspace finishing or needing
        // input asks the taskbar to flash once. Edge-triggered — asking
        // every frame would re-flash forever after the user already saw it.
        // State lives on the host so a repeated needs-input doesn't spam.
        for (wid, host) in self.hosts.iter_mut() {
            if wid != &self.active_workspace {
                if host.needs_input && !host.attention_asked_input {
                    ui.request_attention(cpui::Attention::Critical);
                    host.attention_asked_input = true;
                }
                if !host.needs_input {
                    host.attention_asked_input = false;
                }
                if host.unread && !host.attention_asked_unread {
                    ui.request_attention(cpui::Attention::Informational);
                    host.attention_asked_unread = true;
                }
                if !host.unread {
                    host.attention_asked_unread = false;
                }
            }
        }

        // Run-script sweep: refresh the plain-data snapshots rendering
        // reads, and keep frames coming while anything is alive — process
        // output has no events of its own in the GUI world.
        // Throttled: the sweep probes every process and copies its output;
        // at hundreds of frames per second (pointer motion alone drives
        // frames) that was the app's own work dwarfing the drawing. Ten
        // sweeps a second is faster than anyone reads a log.
        let sweep_due = self.run_swept_at.map(|t| t.elapsed() >= std::time::Duration::from_millis(100)).unwrap_or(true);
        if sweep_due {
            self.run_swept_at = Some(std::time::Instant::now());
            for host in self.hosts.values_mut() {
                host.run_snapshot = host.run_table.snapshot();
            }
        }
        let any_script_alive = self.hosts.values().any(|h| h.run_snapshot.iter().any(|(_, alive, _)| *alive));
        if any_script_alive {
            ui.request_repaint_after(std::time::Duration::from_millis(300));
        }

        // Preview workers: sweep finished jobs; while any parse is still
        // running keep the frames coming so the chips update themselves.
        if self.poll_previews() {
            ui.request_repaint_after(std::time::Duration::from_millis(120));
        }
        // The deferred send fires when its attachments are ready — never
        // while any chip is still Processing (send_input would refuse),
        // never without a session to carry it.
        if self.deferred_send.is_some()
            && !self.attachments.iter().any(|a| matches!(a.status, AttachmentStatus::Processing))
            && self.active_control().is_some()
        {
            let text = self.deferred_send.take().unwrap_or_default();
            if !text.is_empty() {
                self.input = text;
                self.send_input(false);
            }
        }
        if let Some(paths) = ui.file_dialog_result("attach") {
            let paths: Vec<std::path::PathBuf> = paths.to_vec();
            self.attach_paths(paths);
        }

        if std::env::var_os("OPALINE_FPS").is_some() {
            if self.fps_text.is_none() {
                ui.profile_frames(true);
                self.fps_text = Some(String::new());
            }
            let times = ui.frame_times();
            if !times.is_empty() {
                let avg = times.iter().map(|t| t.total.as_secs_f64()).sum::<f64>() / times.len() as f64 * 1000.0;
                let worst = times.iter().map(|t| t.total.as_secs_f64()).fold(0.0, f64::max) * 1000.0;
                self.fps_text = Some(format!("кадр {avg:.2} мс · худший {worst:.1} мс · ≈{:.0} fps", 1000.0 / avg.max(0.001)));
            }
        }

        // Runaway-height guard: on Windows the window has been observed to
        // come back from a programmatic resize 65535 px tall (the system's
        // clamp), which pushes the composer off the bottom of the screen —
        // "everything slides away" outside fullscreen. Whatever the platform
        // path, a window taller than its monitor's work area is never what
        // anyone wants: fit it back.
        if let Some(monitor) = ui.window_monitor() {
            let (w, h) = ui.window_size();
            let area = monitor.work_area;
            if h > area.h + 64.0 || w > area.w + 64.0 {
                ui.set_window_size(w.min(area.w * 0.9), h.min(area.h * 0.9));
                ui.set_window_position(area.x + area.w * 0.05, area.y + area.h * 0.05);
            }
        }

        self.poll_studio();
        if self.poll_game3d() {
            ui.request_repaint_after(std::time::Duration::from_millis(120));
        }
        if self.poll_video() {
            ui.request_repaint_after(std::time::Duration::from_millis(120));
        }

        // Interactions inside the views set intents; state changes happen
        // after the declarations, when no borrows are live.
        let mut it = crate::shell::Intents::default();
        if self.editors.is_none() {
            self.editors = Some(opaline_fleet::editor::detect_editors());
        }

        self.normalize_view_mode();

        // Responsive shell: the inspector steps aside first, then the
        // sidebar folds to a rail; explicit choices win over the width.
        let (win_w, _) = ui.window_size();
        let design_mode = self.view_mode == ViewMode::Design && !self.vault_open && self.studio.is_none();
        let editor_mode = self.view_mode == ViewMode::Editor && !self.vault_open && self.studio.is_none();
        let video_mode = self.view_mode == ViewMode::Video && !self.vault_open && self.studio.is_none();
        let game3d_mode = self.view_mode == ViewMode::Game3d && !self.vault_open && self.studio.is_none();
        let docked_mode = design_mode || editor_mode || video_mode || game3d_mode;
        let inspector_open = self.inspector_pref.unwrap_or(win_w >= crate::theme::AUTO_INSPECTOR_MIN)
            && !self.vault_open
            && !docked_mode;
        // The docked work surfaces want width: below 1500px they fold the
        // sidebar to the rail on their own, unless the user chose otherwise.
        let rail_threshold = if docked_mode { 1500.0 } else { crate::theme::AUTO_RAIL_MAX };
        let rail = !self.sidebar_pref.unwrap_or(win_w > rail_threshold);
        let empty_chat = self
            .items
            .iter()
            .all(|i| matches!(i, DisplayItem::System { .. }))
            && !self.turn_active;

        let bg = ui.theme().background;
        ui.row().w_fill().h_fill().bg(bg).children(|ui| {
            if rail {
                crate::shell::rail(ui, self, &mut it);
            } else {
                crate::shell::sidebar(ui, self, &mut it);
            }
            let border = ui.theme().border;
            ui.column().w(1).h_fill().bg(border).children(|_| {});
            ui.column().w_fill().h_fill().children(|ui| {
                crate::shell::topbar(ui, self, &mut it, inspector_open);
                ui.row().w_fill().h_fill().children(|ui| {
                    ui.column().w_fill().h_fill().children(|ui| {
                        if self.vault_open {
                            it.vault = crate::vault_view::vault_ui(&mut self.vault, ui);
                        } else if let Some(page) = self.studio {
                            crate::studio_view::studio_page(ui, self, &mut it, page);
                        } else if editor_mode {
                            crate::editor::editor_view(ui, self, &mut it);
                        } else if design_mode {
                            crate::design::design_view(ui, self, &mut it);
                        } else if video_mode {
                            crate::video_editor::video_view(ui, self, &mut it);
                        } else if game3d_mode {
                            crate::game3d_editor::game3d_view(ui, self, &mut it);
                        } else if empty_chat {
                            crate::shell::hero(ui, self, &mut it);
                        } else {
                            crate::shell::conversation(ui, self, &mut it);
                        }
                    });
                    if inspector_open {
                        crate::shell::inspector(ui, self, &mut it);
                    }
                });
            });
        });

        // The settings dialog lives outside the layout rows — it is modal.
        // O6-04: the context-weight surface reads the warm pool — a peek
        // is a hashmap lookup plus a microsecond estimator pass, cheap
        // enough per frame while the dialog is open and honest by
        // construction (cold pool renders as cold pool, never as zero).
        if ui.is_dialog_open(settings::DIALOG_KEY) && !self.workspace_path.as_os_str().is_empty() {
            let weight = self.wiring.as_ref().and_then(|wiring| {
                let specs = self.mcp_specs_for(&self.workspace_path);
                wiring
                    .mcp_pool
                    .peek_in(&specs, Some(&self.workspace_path))
                    .map(|mount| opaline_tools::mcp_client::mount_context_weight(&mount))
            });
            self.settings.mcp_weight = weight;
        }
        let intents = settings::render_dialog(ui, &self.config, &mut self.settings);
        if intents.close {
            ui.close_dialog(settings::DIALOG_KEY);
        }

        // Workspace creation, also modal.
        let ws_repos = self.fleet_repos.clone();
        let ws_existing = self.fleet_workspaces.clone();
        let ws_intents = crate::ws_dialog::render_dialog(ui, &mut self.ws_dialog, &ws_repos, &ws_existing);
        if ws_intents.close {
            ui.close_dialog(crate::ws_dialog::DIALOG_KEY);
        }
        if ws_intents.add_repo {
            let path = std::path::PathBuf::from(self.ws_dialog.new_repo_path.trim());
            if opaline_fleet::git::is_repo(&path) {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("repo").to_string();
                if let Some(wiring) = &self.wiring {
                    let rid = format!("repo-{}", now_id());
                    match wiring.fleet.add_repo(&rid, &name, &path) {
                        Ok(_) => {
                            self.ws_dialog.status = "репозиторий добавлен".to_string();
                            self.ws_dialog.repo_id = rid;
                            self.ws_dialog.new_repo_path.clear();
                            self.refresh_fleet();
                        }
                        Err(e) => self.ws_dialog.status = format!("ошибка: {e:#}"),
                    }
                }
            } else {
                self.ws_dialog.status = "не git-репозиторий".into();
            }
        }
        if ws_intents.create {
            let kind = self.ws_dialog.kind;
            let name = self.ws_dialog.name.clone();
            let repo_id = if self.ws_dialog.repo_id.is_empty() {
                self.fleet_repos.first().map(|r| r.id.clone()).unwrap_or_default()
            } else {
                self.ws_dialog.repo_id.clone()
            };
            let parent_id = self.ws_dialog.parent_id.clone();
            self.ws_dialog.name.clear();
            self.ws_dialog.status.clear();
            self.ws_dialog.parent_id.clear();
            ui.close_dialog(crate::ws_dialog::DIALOG_KEY);
            self.create_workspace(&repo_id, &name, kind, &parent_id);
        }

        if let Some(choice) = intents.appearance {
            it.appearance = Some(choice);
        }

        // Update confirmation — modal, exactly like the settings dialog.
        // Confirm hands off to the detached updater and exits this
        // process; the build needs the exe unlocked, and the new copy
        // relaunches itself when ready.
        if it.update_ask && !ui.is_dialog_open(crate::update::DIALOG_KEY) {
            ui.open_dialog(crate::update::DIALOG_KEY);
        }
        let behind_count = match &self.update {
            crate::update::UpdateState::Behind { count, .. } => Some(*count),
            _ => None,
        };
        if let Some(count) = behind_count {
            let upd = crate::update::render_confirm(ui, count);
            if upd.close || ui.dialog_dismissed(crate::update::DIALOG_KEY) {
                ui.close_dialog(crate::update::DIALOG_KEY);
            }
            if upd.install {
                ui.close_dialog(crate::update::DIALOG_KEY);
                match self.begin_self_update() {
                    Ok(()) => ui.quit(),
                    Err(e) => {
                        self.items.push(DisplayItem::System {
                            text: format!("обновление не запустилось: {e} — открываю GitHub"),
                        });
                        self.scroll_needed = true;
                        if let crate::update::UpdateState::Behind { url, .. } = &self.update {
                            crate::markdown::open_url(url);
                        }
                    }
                }
            }
        } else if ui.is_dialog_open(crate::update::DIALOG_KEY) {
            // The chip exists only while an update is known; if the state
            // moved on while the dialog sat open, close it rather than
            // leave a confirm for a phantom update.
            ui.close_dialog(crate::update::DIALOG_KEY);
        }

        // Command palette (ctrl+k) — fast travel and common actions.
        crate::shell::palette(ui, self, &mut it);

        // Appearance: applied live, remembered with the rest of the config.
        if let Some(choice) = it.appearance {
            self.config.appearance = choice.to_string();
            let _ = self.config.save();
        }
        let wanted = match self.config.appearance.as_str() {
            "light" => cpui::Appearance::Light,
            "dark" => cpui::Appearance::Dark,
            _ => cpui::Appearance::System,
        };
        if self.appearance_applied != Some(wanted) {
            ui.set_appearance(wanted);
            self.appearance_applied = Some(wanted);
        }
        if let Some(page) = it.studio_page.take() {
            self.studio = if self.studio == Some(page) { None } else { Some(page) };
            self.vault_open = false;
            if page == crate::studio_view::StudioPage::Hub {
                self.studio_state.loaded = false;
            }
        }
        if let Some(mode) = it.view_mode.take() {
            self.view_mode = mode;
            self.studio = None;
            self.vault_open = false;
        }
        if it.toggle_inspector {
            self.inspector_pref = Some(!inspector_open);
        }
        if it.toggle_sidebar {
            self.sidebar_pref = Some(rail);
        }
        if let Some((wid, lane)) = it.lane_set.take() {
            if let Some(wiring) = &self.wiring {
                let _ = wiring.fleet.set_lane(&wid, lane);
                self.refresh_fleet();
            }
        }

        // Apply intents after every declaration.
        // The mode select writes self.mode through the widget — propagate
        // to the shared engine cell so enforcement changes live, mid-turn
        // included. Without this the selector was cosmetic.
        if let Some(wiring) = &self.wiring {
            if wiring.engine.mode() != self.mode {
                wiring.engine.set_mode(self.mode);
            }
        }
        if it.attach {
            ui.show_file_dialog(
                "attach",
                cpui::FileDialog::open_files().title("Вложение"),
            );
        }
        if let Some(i) = it.remove_attachment {
            if i < self.attachments.len() {
                self.attachments.remove(i);
            }
        }
        if let Some(granted) = it.answered {
            self.answer_pending_permission(granted);
        }
        if it.stop {
            if let Some(control) = self.active_control().cloned() {
                control.interrupt();
            }
        }
        if it.steer {
            self.send_input(true);
        } else if it.submitted || it.send {
            // Enter and the primary button share semantics: queue while a
            // turn runs, plain send when idle.
            self.send_input(false);
        }
        if it.mcp_setup_answered {
            self.config.mcp_setup_prompted = Some(true);
            let _ = self.config.save();
        }
        if it.open_settings && !ui.is_dialog_open(settings::DIALOG_KEY) {
            ui.open_dialog(settings::DIALOG_KEY);
            // O5-02: prefill the budget inputs from the live config —
            // empty fields mean unbudgeted, so absence must render empty.
            let budget = opaline_core::config::subagent_budget_from_user_config();
            self.settings.budget_tokens_input = budget.max_tokens_total.map(|n| n.to_string()).unwrap_or_default();
            self.settings.budget_wall_input = budget.max_wall_secs.map(|n| n.to_string()).unwrap_or_default();
            // The probe runs on opening rather than on a timer: the scan
            // is cheap, but the user should never wait for it unprompted.
            if !self.settings.probe_done {
                self.spawn_local_probe();
            }
            if self.settings.mcp_scan.is_none() && !self.settings.mcp_scanning {
                self.spawn_mcp_scan();
            }
        }
        if it.new_session {
            self.new_session();
        }
        if let Some(id) = it.clicked_workspace.take() {
            if id != self.active_workspace {
                self.switch_workspace(&id);
            }
            self.vault_open = false;
            self.studio = None;
        }
        if let Some(id) = it.clicked_session.take() {
            if id != self.session_id {
                self.switch_session(id);
            }
            self.vault_open = false;
            self.studio = None;
        }
        // Open-in-editor: the active workspace's path in the preferred
        // editor. Failure is loud in the status line — a silent no-op is
        // how integrations rot.
        if it.open_editor {
            if let Some(editor) = self.editors.as_ref().and_then(|v| v.first()) {
                match editor.open(&self.workspace_path.clone()) {
                    Ok(()) => self.status_line = format!("открыто в {}", editor.name),
                    Err(e) => self.status_line = format!("редактор не запустился: {e:#}"),
                }
            }
        }
        // Vault mode: toggle, close, scan, select. The vault belongs to the
        // REPO of the active workspace — every lane of the fleet shares one
        // memory — with the launch dir as the honest fallback for a fleet
        // of loose local folders.
        if it.vault_toggle {
            self.vault_open = !self.vault_open;
            self.studio = None;
        }
        if it.vault.close {
            self.vault_open = false;
        }
        if self.vault_open {
            let root = self
                .fleet_workspaces
                .iter()
                .find(|w| w.id == self.active_workspace)
                .and_then(|w| self.fleet_repos.iter().find(|r| r.id == w.repo_id))
                .map(|r| PathBuf::from(&r.path))
                .unwrap_or_else(|| self.launch_dir.clone());
            let query_changed = self.vault.query != self.vault_query_applied;
            if !self.vault.scanned || it.vault.refresh || query_changed {
                self.vault.scan(&root);
                self.vault_query_applied = self.vault.query.clone();
            }
            if let Some(path) = it.vault.select.take() {
                self.vault.select(&root, &path);
            }
        }
        if it.new_ws && !ui.is_dialog_open(crate::ws_dialog::DIALOG_KEY) {
            ui.open_dialog(crate::ws_dialog::DIALOG_KEY);
        }
        if let Some(action) = it.ship {
            let ws = self.active_workspace.clone();
            self.ship_dispatch(&ws, action);
        }
        if let Some(name) = it.run_start.take() {
            let ws = self.active_workspace.clone();
            self.run_action_start(&ws, &name);
        }
        if let Some(name) = it.run_stop.take() {
            let ws = self.active_workspace.clone();
            self.run_action_stop(&ws, &name);
        }
        if let Some(name) = it.terminal_focus.take() {
            let ws = self.active_workspace.clone();
            if let Some(host) = self.hosts.get_mut(&ws) {
                host.terminal_focus = Some(name);
                host.terminal_open = true;
            }
        }
        if let Some((wid, pinned)) = it.pin.take() {
            if let Some(wiring) = &self.wiring {
                let _ = wiring.fleet.set_pinned(&wid, pinned);
                self.refresh_fleet();
            }
        }
        if it.terminal_close {
            let ws = self.active_workspace.clone();
            if let Some(host) = self.hosts.get_mut(&ws) {
                host.terminal_open = false;
            }
        }
        if let Some((provider, model)) = it.selection.take() {
            self.apply_selection(provider, model);
        }
        // The design view's actions — scaffold, shot, quick actions, system
        // switch — ride the same post-declaration application pass.
        if it.scaffold_design {
            self.scaffold_design_project();
        }
        if it.design_shot {
            let root = self.workspace_path.clone();
            self.design_shot(&root);
        }
        if let Some(text) = it.quick_action.take() {
            self.input = text;
            if self.active_control().is_some() {
                self.send_input(false);
            }
        }
        if it.design_annotate_submit {
            self.submit_annotations();
        }
        if let Some(id) = it.switch_system.take() {
            self.switch_design_system(&id);
        }
        // Mentor change: persisted in the user config, then the driver
        // rebuilds — the consult tool and its prompt section are baked in
        // at assembly, exactly like provider/model/effort.
        if let Some(sel) = it.mentor.take() {
            if sel != self.mentor_in_driver {
                self.config.mentor = sel.clone();
                let _ = self.config.save();
                self.mentor_in_driver = sel;
                if !self.session_id.is_empty() {
                    let session = self.session_id.clone();
                    self.switch_session(session);
                }
            }
        }
        // Arrangement change: the session row is the truth, the config
        // remembers the choice for future new sessions, the driver
        // rebuilds — the topology is baked into the assembly exactly like
        // provider/model/effort.
        if let Some(arr) = it.arrangement.take() {
            self.apply_arrangement(arr);
        }
        // Effort follows the same rule as provider/model: the session row
        // remembers, the driver rebuilds — a resume must not silently
        // change how the session thinks.
        if self.effort != self.effort_in_driver {
            let ws_id = self.active_workspace.clone();
            if let Some(host) = self.hosts.get(&ws_id) {
                let sessions = opaline_core::SessionStore::new(host.store.clone());
                let _ = sessions.update_effort(&self.session_id, &self.effort);
            }
            self.apply_effort();
        }
        if let Some(preset) = intents.prefill_provider {
            self.prefill_provider_form(preset);
        }
        if intents.add {
            self.add_provider_from_form();
        }
        if let Some(id) = intents.delete {
            self.config.providers.retain(|p| p.id != id);
            let _ = self.config.save();
        }
        if let Some(id) = intents.ping {
            self.spawn_settings_work(id, false);
        }
        if let Some(id) = intents.fetch_models {
            self.spawn_settings_work(id, true);
        }
        if intents.reprobe {
            self.settings.probe_done = false;
            self.spawn_local_probe();
        }
        if intents.save_devin_key {
            self.save_devin_key_everywhere();
        }
        if intents.rescan_mcp {
            self.settings.mcp_scan = None;
            self.spawn_mcp_scan();
        }
        if let Some(id) = intents.install_mcp {
            self.install_mcp_entry(id);
        }
        if intents.save_subagent_budget {
            // Parse honestly: garbage is a status message, not a silent
            // zero and never a panic. Empty is the documented "unbudgeted".
            let parse = |s: &str| -> Result<Option<u64>, String> {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Ok(None);
                }
                match trimmed.parse::<u64>() {
                    Err(_) => Err(format!("«{trimmed}» — не число")),
                    Ok(0) => Err("ноль не означает лимит — оставьте пустым".into()),
                    Ok(n) => Ok(Some(n)),
                }
            };
            match (parse(&self.settings.budget_tokens_input), parse(&self.settings.budget_wall_input)) {
                (Ok(tokens), Ok(wall)) => {
                    match opaline_core::config::write_subagent_budget_to_user_config(tokens, wall) {
                        Ok(()) => {
                            self.settings.status.insert(
                                "subagent_budget".into(),
                                match (tokens, wall) {
                                    (None, None) => "лимиты сняты — делегирование без потолка".into(),
                                    _ => "сохранено — действует на новые делегирования".into(),
                                },
                            );
                        }
                        Err(e) => {
                            self.settings.status.insert("subagent_budget".into(), format!("не записалось: {e:#}"));
                        }
                    }
                }
                (Err(a), _) | (_, Err(a)) => {
                    self.settings.status.insert("subagent_budget".into(), a);
                }
            }
        }
        if let Some(idx) = intents.add_local {
            if let Some(cand) = self.settings.local_candidates.get(idx).cloned() {
                // Id collision means the user already has a provider with
                // this slug — fall back to a suffixed one rather than
                // failing the one-click path.
                let mut id = cand.id.clone();
                let mut n = 2;
                while self.config.provider(&id).is_some() {
                    id = format!("{}-{n}", cand.id);
                    n += 1;
                }
                self.config.providers.push(opaline_core::config::ProviderEntry {
                    id: id.clone(),
                    kind: opaline_core::config::ProviderKind::OpenAiCompatible,
                    base_url: cand.base_url,
                    api_key: None,
                    key_source: None,
                    models: cand.models,
                    free_models: Vec::new(),
                    paid_models: Vec::new(),
                    enabled: true,
                    text_tools: false, context_window_tokens: None,
                    fallbacks: Vec::new(),
                });
                if self.config.default_provider.is_none() {
                    self.config.default_provider = Some(id.clone());
                }
                let _ = self.config.save();
                self.settings.status.insert(id, "добавлен — локальный инференс бесплатный".into());
                // A session waiting driverless since startup gets its
                // driver now — configuration unblocked it.
                if self.active_control().is_none() && !self.session_id.is_empty() {
                    let session = self.session_id.clone();
                    self.switch_session(session);
                }
            }
        }
        if let Some(id) = intents.save_key {
            let key = self.settings.edit_keys.get(&id).cloned().unwrap_or_default();
            if !key.is_empty() {
                if let Some(entry) = self.config.providers.iter_mut().find(|p| p.id == id) {
                    entry.api_key = Some(key);
                    let _ = self.config.save();
                    self.settings.status.insert(id.clone(), "ключ сохранён".into());
                    if self.active_control().is_none() && !self.session_id.is_empty() {
                        let session = self.session_id.clone();
                        self.switch_session(session);
                    }
                }
            }
        }
    }

    /// The shot surface of the design studio: base pixels composited
    /// with the annotation badges, resized for the panel once per
    /// revision and cached — scrolling repaints must never recompress
    /// a megapixel image per frame.
    fn paint(&mut self, tag: u32, frame: &mut cpui::Frame<'_>, rect: cpui::Rect) {
        if tag != SHOT_AREA_TAG {
            return;
        }
        let Some((root, bmp)) = &self.studio_state.shot else { return };
        if root != &self.workspace_path {
            return;
        }
        let (img_w, img_h) = bmp.size();
        let disp_w = rect.w.max(1.0).round() as u32;
        let disp_h = rect.h.max(1.0).round() as u32;
        // Browse mode shows the page, not the marks: annotations pin to
        // image pixels, and a live page scrolls under them — burned-in
        // badges over scrolled content are coordinates lying in plain
        // sight. They come back in annotate mode, where the freeze
        // doctrine keeps the page still under them. The slice feeds the
        // hash too: hidden marks compose to the exact pixels of no marks,
        // so the shared cache entry is pixel-truth, not a collision.
        let anns: &[crate::annotate::Annotation] = if self.studio_state.browse_mode && self.studio_state.live.is_some() {
            &[]
        } else {
            &self.studio_state.annotations
        };
        let rev = crate::annotate::composite_revision(
            self.studio_state.shot_generation,
            anns,
            rect.w,
            rect.h,
        );
        // The streaming law, measured: a Triangle resample of one
        // megapixel frame costs 442ms — two fps, the scroll lag the user
        // measured. Stream frames are video-like content: exact match
        // blits directly, any mismatch scales nearest through cpui (the
        // optimized crate — memcpy-scale cost, single-digit ms). The
        // Triangle path below survives ONLY for annotated pixels, which
        // are rare and revision-cached — never per stream frame.
        if anns.is_empty() {
            let clip = frame.bounds();
            if disp_w == img_w && disp_h == img_h {
                frame.pixels((rect.x, rect.y), img_w, img_h, bmp.rgba(), clip);
            } else {
                frame.pixels_scaled(rect, img_w, img_h, bmp.rgba(), clip);
            }
        } else {
        let hit = self.studio_state.ann_composite.as_ref().map(|(r, _, _, _)| *r == rev).unwrap_or(false);
        if !hit {
            let base = bmp.rgba();
            let composited = crate::annotate::render_annotations(
                base,
                img_w as usize,
                img_h as usize,
                anns,
            );
            // Downscale with a real filter — pixels_scaled is unfiltered
            // nearest, which reads as noise on a halved screenshot. The
            // resize cost is paid once per revision, not per frame.
            let pixels = (|| {
                let src = image::RgbaImage::from_raw(img_w, img_h, composited)?;
                let dst = image::imageops::resize(&src, disp_w, disp_h, image::imageops::FilterType::Triangle);
                Some(dst.into_raw())
            })();
            if let Some(pixels) = pixels {
                self.studio_state.ann_composite = Some((rev, pixels, disp_w, disp_h));
            }
        }
        if let Some((_, pixels, w, h)) = &self.studio_state.ann_composite {
            let clip = frame.bounds();
            frame.pixels((rect.x, rect.y), *w, *h, pixels, clip);
        }
        }
        // Vector overlays — everything that moves at pointer rate. The
        // pixel composite is stable across a drag; these strokes are
        // the honest live feedback without a megapixel reburn per frame.
        let sx = rect.w / img_w.max(1) as f32;
        let sy = rect.h / img_h.max(1) as f32;
        let to_panel = |x: f32, y: f32| (rect.x + x * sx, rect.y + y * sy);
        let accent = cpui::Color::hex(0xff7828);
        if let Some(drag) = self.studio_state.ann_drag {
            // The stroke helper: one rectangle as four thin fills.
            let stroke = |frame: &mut cpui::Frame<'_>, ax: f32, ay: f32, bx: f32, by: f32, t: f32, c: cpui::Color| {
                let (w, h) = ((bx - ax).max(1.0), (by - ay).max(1.0));
                frame.rect(cpui::Rect::new(ax, ay, w, t), c);
                frame.rect(cpui::Rect::new(ax, by - t, w, t), c);
                frame.rect(cpui::Rect::new(ax, ay, t, h), c);
                frame.rect(cpui::Rect::new(bx - t, ay, t, h), c);
            };
            match drag {
                crate::annotate::AnnDrag::Region { start, cur } => {
                    let (ax, ay) = to_panel(start.0.min(cur.0), start.1.min(cur.1));
                    let (bx, by) = to_panel(start.0.max(cur.0), start.1.max(cur.1));
                    stroke(frame, ax, ay, bx, by, 2.0, accent);
                }
                crate::annotate::AnnDrag::Move { rect, start, cur } => {
                    // The explode preview: the ghost stays where the
                    // element was (thin, half strength reads as dimmer),
                    // the live copy rides the pointer displaced exactly
                    // by the gesture.
                    let dx = cur.0 - start.0;
                    let dy = cur.1 - start.1;
                    let (gx, gy) = to_panel(rect.0, rect.1);
                    let (gx2, gy2) = to_panel(rect.2, rect.3);
                    stroke(frame, gx, gy, gx2, gy2, 1.0, accent);
                    let (ax, ay) = to_panel(rect.0 + dx, rect.1 + dy);
                    let (bx, by) = to_panel(rect.2 + dx, rect.3 + dy);
                    stroke(frame, ax, ay, bx, by, 2.0, accent);
                }
            }
        }
        // The smart-select hover: the candidate under the pointer,
        // outlined thicker — the precision the user is about to grab.
        if let Some((x1, y1, x2, y2)) = self.studio_state.smart_hover {
            let (ax, ay) = to_panel(x1, y1);
            let (bx, by) = to_panel(x2, y2);
            let (w, h) = ((bx - ax).max(1.0), (by - ay).max(1.0));
            let t = 3.0;
            let hover = cpui::Color::hex(0x4da3ff);
            frame.rect(cpui::Rect::new(ax, ay, w, t), hover);
            frame.rect(cpui::Rect::new(ax, by - t, w, t), hover);
            frame.rect(cpui::Rect::new(ax, ay, t, h), hover);
            frame.rect(cpui::Rect::new(bx - t, ay, t, h), hover);
        }
    }
}

impl OpalineApp {
    /// The annotation strip's submit: the annotated shot is written to
    /// disk at IMAGE resolution (the agent can re-read the file, the
    /// attachment carries the vision), the structured feedback rides as
    /// text — deferred behind the attachment's worker so the send never
    /// dies on the still-processing refusal. Annotations clear at submit:
    /// they live in the message now, and the auto-shot freeze lifts for
    /// the agent's next turn.
    pub(crate) fn submit_annotations(&mut self) {
        if self.studio_state.annotations.is_empty() {
            return;
        }
        let Some((root, bmp)) = &self.studio_state.shot else { return };
        if root != &self.workspace_path {
            return;
        }
        let (img_w, img_h) = bmp.size();
        let composited = crate::annotate::render_annotations(
            bmp.rgba(),
            img_w as usize,
            img_h as usize,
            &self.studio_state.annotations,
        );
        let dir = self.workspace_path.join(".opaline").join("shots");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.items.push(DisplayItem::System { text: format!("разметка: каталог снимков не создан: {e}") });
            self.scroll_needed = true;
            return;
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = dir.join(format!("annotated-{stamp}.png"));
        let written = image::RgbaImage::from_raw(img_w, img_h, composited)
            .map(|img| img.save(&path));
        match written {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                self.items.push(DisplayItem::System { text: format!("разметка: снимок не записан: {e}") });
                self.scroll_needed = true;
                return;
            }
            None => {
                self.items.push(DisplayItem::System { text: "разметка: пиксели снимка повреждены".into() });
                self.scroll_needed = true;
                return;
            }
        }
        let viewport = self.studio_state.design_viewport;
        let mut text = crate::annotate::compile_feedback(&self.studio_state.annotations, viewport);
        text.push_str(&format!("
Размеченный снимок: {} — приложен картинкой и лежит файлом, можно перечитать.", path.display()));
        self.studio_state.annotations.clear();
        self.studio_state.ann_drag = None;
        self.attach_paths(vec![path]);
        self.deferred_send = Some(text);
    }

    /// Fill the ordinary add-provider form from a subscription preset.
    /// The write still belongs to `add_provider_from_form` — this action
    /// only saves the user the kind/base-url transcription, never creates
    /// a provider behind their back.
    fn prefill_provider_form(&mut self, preset: &ProviderPreset) {
        let Some(kind) = parse_provider_kind(preset.kind) else {
            self.settings
                .status
                .insert("form".into(), format!("в шаблоне {} неизвестный тип {}", preset.id, preset.kind));
            self.settings.scroll_form_pending = true;
            return;
        };
        self.settings.form_id = preset.id.to_string();
        self.settings.form_kind = kind;
        self.settings.form_url = preset.base_url.to_string();
        self.settings.form_key.clear();
        self.settings
            .status
            .insert("form".into(), format!("вставьте ключ: {}", preset.api_key_hint));
        self.settings.scroll_form_pending = true;
    }

    /// One cog_ token, two surfaces: the windsurf provider entry (swe
    /// models as a first-class driver) and the devin MCP server (cloud
    /// session delegation). The settings row must never make the user
    /// understand that split — the save writes both, and both success and
    /// failure are reported in one status line.
    fn save_devin_key_everywhere(&mut self) {
        let key = self.settings.devin_key.trim().to_string();
        if key.is_empty() {
            self.settings.status.insert("devin".into(), "ключ пустой".into());
            return;
        }
        if !key.starts_with("cog_") {
            self.settings.status.insert("devin".into(), "похоже, не тот ключ — devin выдаёт cog_…".into());
            return;
        }

        // Surface 1: the windsurf provider entry — create or rekey.
        if let Some(entry) = self.config.providers.iter_mut().find(|p| p.kind == opaline_core::config::ProviderKind::Windsurf) {
            entry.api_key = Some(key.clone());
        } else {
            self.config.providers.push(opaline_core::config::ProviderEntry {
                id: "windsurf".into(),
                kind: opaline_core::config::ProviderKind::Windsurf,
                base_url: "https://server.codeium.com".into(),
                api_key: Some(key.clone()),
                key_source: None,
                models: Vec::new(),
                free_models: Vec::new(),
                paid_models: Vec::new(),
                enabled: true,
                text_tools: false, context_window_tokens: None,
                fallbacks: Vec::new(),
            });
        }
        let _ = self.config.save();

        // Surface 2: the devin MCP server — the delegation core plus the
        // deepwiki research four; the other 23 tools are org-admin noise
        // that costs prompt context on every turn.
        let spec = opaline_tools::mcp_client::McpServerSpec {
            url: Some("https://mcp.devin.ai/mcp".into()),
            headers: [("Authorization".to_string(), format!("Bearer {key}"))].into_iter().collect(),
            timeout_secs: Some(600),
            tools: [
                "devin_session_create",
                "devin_session_interact",
                "devin_session_events",
                "devin_session_gather",
                "devin_session_search",
                "ask_wiki_question",
                "read_wiki_contents",
                "read_wiki_structure",
                "list_wiki_repos",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            ..Default::default()
        };
        let mut lines = Vec::new();
        let write = match &self.mcp_path_override {
            Some(path) => opaline_tools::mcp_client::upsert_mcp_server_at(path, "devin", &spec),
            None => opaline_tools::mcp_client::upsert_user_mcp_server("devin", &spec),
        };
        match write {
            Ok(()) => {
                self.settings.devin_mcp_mounted = Some(true);
                lines.push("mcp — после перезапуска".to_string());
            }
            Err(e) => lines.push(format!("mcp.json не записался: {e:#}")),
        }
        lines.push("swe — каталог обновляется…".to_string());
        self.settings.status.insert("devin".into(), lines.join("; "));
        self.settings.devin_key.clear();
        // The catalog fetch doubles as the live key check — a bad key
        // surfaces in the provider row status within seconds.
        self.spawn_settings_work("windsurf".into(), true);
    }

    fn add_provider_from_form(&mut self) {
        let id = self.settings.form_id.trim().to_string();
        let url = self.settings.form_url.trim().to_string();
        // Windsurf's and opencode's hosts are fixed — an empty url means
        // "the default cloud", so demanding one would be pure confusion.
        let needs_url = !matches!(
            self.settings.form_kind,
            opaline_core::config::ProviderKind::Windsurf | opaline_core::config::ProviderKind::OpenCode
        );
        if id.is_empty() || (needs_url && url.is_empty()) {
            self.settings.status.insert("form".into(), "нужны id и base url".into());
            return;
        }
        if self.config.provider(&id).is_some() {
            self.settings.status.insert("form".into(), "такой id уже есть".into());
            return;
        }
        let key = self.settings.form_key.trim().to_string();
        self.config.providers.push(opaline_core::config::ProviderEntry {
            id: id.clone(),
            kind: self.settings.form_kind,
            base_url: url,
            api_key: if key.is_empty() { None } else { Some(key) },
            key_source: None,
            models: Vec::new(),
            free_models: Vec::new(),
            paid_models: Vec::new(),
            enabled: true,
            text_tools: false, context_window_tokens: None,
            fallbacks: Vec::new(),
        });
        if self.config.default_provider.is_none() {
            self.config.default_provider = Some(id.clone());
        }
        let _ = self.config.save();
        self.settings.status.remove("form");
        self.settings.form_id.clear();
        self.settings.form_url.clear();
        self.settings.form_key.clear();
        // Offer the obvious next step immediately.
        self.spawn_settings_work(id, true);
    }
}

/// Depth of a workspace inside its stack: roots are 0, their children 1,
/// and so on — the sidebar's indent unit. Broken or cyclic parent links
/// degrade to 0 rather than hanging the paint loop.
pub(crate) fn stack_depth(workspaces: &[opaline_fleet::Workspace], ws: &opaline_fleet::Workspace) -> usize {
    let mut depth = 0;
    let mut current = ws;
    for _ in 0..64 {
        if current.parent_id.is_empty() {
            break;
        }
        match workspaces.iter().find(|w| w.id == current.parent_id) {
            Some(parent) => {
                depth += 1;
                current = parent;
            }
            None => break,
        }
    }
    depth
}

pub(crate) fn now_id() -> u128 {
    // Nanoseconds: two sessions created in the same second must never
    // collide — a fast user (or a test) clicks "new session" quicker than
    // one second.
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}


pub(crate) fn compact_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} МБ", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} КБ", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} Б")
    }
}

pub(crate) fn mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "ask",
        PermissionMode::Auto => "auto",
        PermissionMode::ReadOnly => "readonly",
        PermissionMode::FullAuto => "full-auto",
        PermissionMode::Plan => "plan",
    }
}

// The system prompt is authored ONCE in opaline_core::prompt — both
// frontends consume it, because a behavioral contract in two copies is a
// drift race. Sessions are composed in wiring.rs.

impl Drop for OpalineApp {
    fn drop(&mut self) {
        // Concat backends own child processes whose stdin/stdout tasks live
        // on the app runtime. They must be dropped BEFORE the wiring field's
        // runtime teardown begins, or concat.exe can hold the pipes open and
        // turn application/test shutdown into a permanent wait.
        self.video_editor.projects.clear();
        self.video_editor.backend_pool.shutdown_blocking();
        // Same ordering for the game studio's editors: the shared pool holds
        // pulsar_engine processes (each hundreds of MB) that kill_on_drop
        // cannot reap once the runtime is gone — synchronous start_kill is
        // the only kill that lands here.
        opaline_game3d::supervise::shared_pool().shutdown_blocking();
    }
}
