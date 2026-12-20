//! The Opaline desktop application on cpui.
//!
//! The app owns the view model; the agent runtime lives on tokio tasks in
//! the background and never touches UI state directly. Each frame drains the
//! event channel into the view model first, then declares the interface —
//! immediate mode means the view is a pure function of that model.

use crate::bridge::GuiEvent;
use crate::settings::{self, SettingsState};
use crate::preview::{Preview, PreviewJob};
use crate::transcript::{render_item, DisplayItem, ToolStatus};
use cpui::{App, Ui};
use opaline_core::config::OpalineConfig;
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
    /// Quick-switch palette (ctrl+k): filter text. None = closed.
    pub quick_switch: Option<String>,
    /// Last badge count pushed to the OS — badge updates only on change.
    pub badge_shown: usize,
    pub(crate) session_id: String,
    pub(crate) sessions: Vec<opaline_core::SessionSummary>,
    /// (outputs spilled, bytes kept out of context) for the current session.
    pub(crate) spill_stats: (u64, u64),
    pub(crate) items: Vec<DisplayItem>,
    pub(crate) input: String,
    pub(crate) mode: PermissionMode,
    pub(crate) pending_permission: Option<Arc<crate::bridge::PermissionRequest>>,
    pub(crate) usage: Usage,
    pub(crate) turn_active: bool,
    pub(crate) config: OpalineConfig,
    /// (provider id, model) of the current session — per the product rule
    /// that every session owns its model/provider.
    pub(crate) selection: Option<(String, String)>,
    pub(crate) settings: SettingsState,
    pub(crate) settings_rx: std::sync::mpsc::Receiver<settings::SettingsEvent>,
    pub(crate) settings_tx: std::sync::mpsc::Sender<settings::SettingsEvent>,
    pub(crate) status_line: String,
    pub(crate) startup_failed: bool,
    pub(crate) scroll_needed: bool,
    /// Fixture-only: render the real input card without a driver.
    pub force_ready: bool,
    pub(crate) attachments: Vec<PendingAttachment>,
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
}

impl OpalineApp {
    pub fn new(workspace: PathBuf, config: OpalineConfig) -> Self {
        let (settings_tx, settings_rx) = std::sync::mpsc::channel();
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
            quick_switch: None,
            badge_shown: 0,
            session_id: String::new(),
            sessions: Vec::new(),
            spill_stats: (0, 0),
            items: Vec::new(),
            input: String::new(),
            mode: PermissionMode::Ask,
            pending_permission: None,
            usage: Usage::default(),
            turn_active: false,
            config,
            selection: None,
            settings: SettingsState::new(),
            settings_rx,
            settings_tx,
            status_line: "готов".into(),
            startup_failed: false,
            force_ready: false,
            attachments: Vec::new(),
            preview_jobs: Vec::new(),
            preview_exe: None,
            queued: Vec::new(),
            effort: String::new(),
            effort_in_driver: String::new(),
            vault: crate::vault_view::VaultView::default(),
            vault_open: false,
            vault_query_applied: String::new(),
            editors: None,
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
                DisplayItem::Assistant { text, done } => format!("assistant{}: {}", if *done { "" } else { "…" }, text.lines().next().unwrap_or("")),
                DisplayItem::Reasoning { text } => format!("reasoning: {}", text.lines().next().unwrap_or("")),
                DisplayItem::Tool { name, status, .. } => format!("tool:{name}:{}", match status {
                    ToolStatus::Running => "running",
                    ToolStatus::Done => "done",
                    ToolStatus::Errored => "error",
                    ToolStatus::Denied => "denied",
                }),
                DisplayItem::System { text } => format!("system: {text}"),
                DisplayItem::Todos { items } => format!("todos: {} items", items.len()),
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
                    let visible = workspace == self.active_workspace && session == self.session_id;
                    if visible {
                        self.items.push(DisplayItem::System {
                            text: format!("runtime ended{}", error.map(|e| format!(": {e}")).unwrap_or_default()),
                        });
                    }
                    if let Some(host) = self.hosts.get_mut(&workspace) {
                        if host.active_session == session {
                            host.turn_active = false;
                        }
                    }
                    if visible {
                        self.turn_active = false;
                    }
                }
            }
        }
        for event in settings_events {
            self.apply_settings_event(event);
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
    fn route_runtime_event(&mut self, workspace: &str, session: &str, event: RuntimeEvent) {
        // Visibility first — the mutable host borrow below must not fight it.
        let visible = self.is_visible(workspace, session);
        // Host bookkeeping first.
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
        }
    }

    fn apply_runtime_event(&mut self, event: RuntimeEvent) {
        self.scroll_needed = true;
        match event {
            RuntimeEvent::TextDelta(delta) => match self.items.last_mut() {
                Some(DisplayItem::Assistant { text, .. }) => text.push_str(&delta),
                _ => self.items.push(DisplayItem::Assistant { text: delta, done: false }),
            },
            RuntimeEvent::ReasoningDelta(delta) => match self.items.last_mut() {
                Some(DisplayItem::Reasoning { text }) => text.push_str(&delta),
                _ => self.items.push(DisplayItem::Reasoning { text: delta }),
            },
            RuntimeEvent::ToolCallStarted { name, args } => {
                if let Some(DisplayItem::Assistant { done, .. }) = self.items.last_mut() {
                    *done = true;
                }
                let summary = crate::transcript::summarize_args(&args);
                self.items.push(DisplayItem::Tool { name, summary, status: ToolStatus::Running, preview: String::new() });
            }
            RuntimeEvent::ToolCompleted { name, preview, is_error, millis } => {
                if let Some(DisplayItem::Tool { status, preview: p, .. }) = self.items.last_mut() {
                    *status = if is_error { ToolStatus::Errored } else { ToolStatus::Done };
                    *p = format!("{} ({}ms)", preview.lines().next().unwrap_or(""), millis);
                }
                if name == "todo_write" && !is_error {
                    self.refresh_todos_item();
                }
            }
            RuntimeEvent::ToolDenied { name, reason } => {
                self.items.push(DisplayItem::Tool { name, summary: String::new(), status: ToolStatus::Denied, preview: reason });
            }
            RuntimeEvent::ToolPermissionAsked { .. } => {}
            RuntimeEvent::TurnStarted { seq } => {
                self.turn_active = true;
                self.queued.clear();
                self.status_line = format!("turn {seq} — работаю");
            }
            RuntimeEvent::TurnFinished { usage, stop_reason, .. } => {
                self.refresh_sessions();
                self.turn_active = false;
                self.usage.input += usage.input;
                self.usage.output += usage.output;
                self.usage.cache_read += usage.cache_read;
                self.usage.cache_write += usage.cache_write;
                self.status_line = format!("готов — {stop_reason}");
                if let Some(DisplayItem::Assistant { done, .. }) = self.items.last_mut() {
                    *done = true;
                }
            }
            RuntimeEvent::Interrupted => {
                self.items.push(DisplayItem::System { text: "— прервано —".into() });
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
                self.turn_active = false;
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
            if let Some(exe) = &exe {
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
            if let Some(att) = self.attachments.iter_mut().find(|a| a.path == path) {
                match result {
                    Ok(preview) => {
                        att.thumb = preview.image_base64.as_ref().and_then(|b64| {
                            use base64::Engine;
                            base64::engine::general_purpose::STANDARD
                                .decode(b64)
                                .ok()
                                .and_then(|jpeg| crate::preview::bitmap_from_jpeg(&jpeg))
                        });
                        att.status = AttachmentStatus::Ready(Box::new(preview));
                    }
                    Err(e) => att.status = AttachmentStatus::Failed(e),
                }
            }
        }
        any_pending
    }

    fn send_input(&mut self, steer: bool) {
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
            if steer || !self.turn_active {
                control.send_with_images(expanded, images);
            } else {
                // Queue mode: the input waits for the running turn instead
                // of redirecting it. Images ride along when the turn forms.
                let _ = control.inbox.send(opaline_core::UserInput {
                    text: expanded,
                    images,
                    mode: opaline_core::InputMode::Queue,
                });
                // The strip is fed exclusively by the core's InputQueued
                // events — one source of truth. An input sent in the seam
                // between turns skips the strip and becomes the next turn
                // directly, which is the truth of what happened to it.
            }
            self.items.push(DisplayItem::User { text, attachments: refs });
            self.input.clear();
        }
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
            let outcome = opaline_providers::registry::fetch_models(&entry.base_url, entry.api_key.as_deref())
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
            let candidates = [
                ("dmr", "Docker Model Runner", "http://127.0.0.1:12434/engines/v1"),
                ("ollama", "Ollama", "http://127.0.0.1:11434/v1"),
                ("llama-server", "llama-server (llama.cpp)", "http://127.0.0.1:8080/v1"),
                ("lm-studio", "LM Studio", "http://127.0.0.1:1234/v1"),
            ];
            let mut found = Vec::new();
            for (id, title, base_url) in candidates {
                let probe = opaline_providers::registry::fetch_models(base_url, None);
                if let Ok(Ok(models)) = tokio::time::timeout(std::time::Duration::from_secs(3), probe).await {
                    if !models.is_empty() {
                        found.push(settings::LocalCandidate {
                            id: id.into(),
                            title: title.into(),
                            base_url: base_url.into(),
                            models,
                        });
                    }
                }
            }
            let _ = tx.send(settings::SettingsEvent::Probe { outcome: found });
            wake();
        });
    }
}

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
        let mut any_script_alive = false;
        for host in self.hosts.values_mut() {
            host.run_snapshot = host.run_table.snapshot();
            if host.run_snapshot.iter().any(|(_, alive, _)| *alive) {
                any_script_alive = true;
            }
        }
        if any_script_alive {
            ui.request_repaint_after(std::time::Duration::from_millis(300));
        }

        // Preview workers: sweep finished jobs; while any parse is still
        // running keep the frames coming so the chips update themselves.
        if self.poll_previews() {
            ui.request_repaint_after(std::time::Duration::from_millis(120));
        }
        if let Some(paths) = ui.file_dialog_result("attach") {
            let paths: Vec<std::path::PathBuf> = paths.to_vec();
            self.attach_paths(paths);
        }

        // Interactions inside the closures set intent flags; state changes
        // happen after the declarations, when no borrows are live.
        let mut clicked_session: Option<String> = None;
        let mut clicked_workspace: Option<String> = None;
        let mut new_ws_clicked = false;
        let mut ship_clicked: Option<opaline_fleet::ship::ShipAction> = None;
        let mut run_start_clicked: Option<String> = None;
        let mut run_stop_clicked: Option<String> = None;
        let mut terminal_focus_clicked: Option<String> = None;
        let mut terminal_close_clicked = false;
        let mut lane_advance_clicked: Option<String> = None;
        let mut pin_clicked: Option<(String, bool)> = None;
        let mut new_session_clicked = false;
        let mut open_settings = false;
        let mut selection_clicked: Option<(String, String)> = None;
        let mut send_clicked = false;
        let mut submitted = false;
        let mut stop_clicked = false;
        let mut steer_clicked = false;
        let mut attach_clicked = false;
        let mut remove_attachment: Option<usize> = None;
        let mut answered: Option<bool> = None;
        let mut open_editor_clicked = false;
        let mut vault_toggle_clicked = false;
        let mut vault_intents = crate::vault_view::VaultIntents::default();

        // Everything the input card needs, pulled out before closures so the
        // borrow checker sees disjoint locals instead of overlapping selfs.
        let providers: Vec<(String, String)> = self
            .config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| (p.id.clone(), p.id.clone()))
            .collect();
        let selected_provider = self
            .selection
            .as_ref()
            .map(|(p, _)| p.clone())
            .or_else(|| providers.first().map(|(id, _)| id.clone()))
            .unwrap_or_default();
        let models: Vec<(String, String)> = self
            .config
            .provider(&selected_provider)
            .map(|p| p.models.iter().map(|m| (m.clone(), m.clone())).collect())
            .unwrap_or_default();
        let selected_model = self
            .selection
            .as_ref()
            .map(|(_, m)| m.clone())
            .filter(|m| models.iter().any(|(v, _)| v == m))
            .or_else(|| models.first().map(|(v, _)| v.clone()))
            .unwrap_or_default();
        let cost = opaline_providers::pricing::pricing_for(&selected_model)
            .map(|p| p.cost(&self.usage));
        let cost_text = match cost {
            Some(c) => format!(" · ${:.3}", c),
            None => String::new(),
        };
        let usage_text = format!(
            "{}/{} ток{}",
            compact_count(self.usage.input),
            compact_count(self.usage.output),
            cost_text
        );
        let attachments = self.attachments.clone();
        let queued_snapshot = self.queued.clone();
        let no_driver = self.active_control().is_none() && !self.force_ready;
        let empty_chat = self
            .items
            .iter()
            .all(|i| matches!(i, DisplayItem::System { .. }))
            && !self.turn_active;
        let turn_active = self.turn_active;

        ui.row().w_fill().h_fill().children(|ui| {
            // Sidebar
            ui.column().w(232).h_fill().p(10).gap(6).children(|ui| {
                ui.row().w_fill().items_center().children(|ui| {
                    ui.heading("opaline");
                    ui.spacer();
                    if ui.button("\u{2699}").ghost().clicked() {
                        open_settings = true;
                    }
                });
                // Vault: what the fleet has learned, visible to the human.
                // The mode switch lives in the sidebar because knowledge is
                // a first-class place to BE, not a panel inside chat.
                {
                    let open = self.vault_open;
                    let b = ui.button(if open { "vault ✓" } else { "vault" }).w_fill();
                    let b = if open { b } else { b.ghost() };
                    if b.clicked() {
                        vault_toggle_clicked = true;
                    }
                }
                // ── Fleet: workspaces with control-tower states ──
                ui.row().w_fill().items_center().children(|ui| {
                    ui.text("workspaces").text_sm().muted();
                    ui.spacer();
                    if ui.button("+ новый").small().ghost().clicked() {
                        new_ws_clicked = true;
                    }
                });
                // Control tower lanes: workspaces grouped by where the work
                // stands in the human's head (§2.7), pinned first inside
                // each lane. Archived rows leave the tower entirely.
                let active_ws = self.active_workspace.clone();
                let lanes = [
                    opaline_fleet::Lane::InProgress,
                    opaline_fleet::Lane::Review,
                    opaline_fleet::Lane::Backlog,
                    opaline_fleet::Lane::Done,
                    opaline_fleet::Lane::Canceled,
                ];
                for lane in lanes {
                    let mut rows: Vec<&opaline_fleet::Workspace> = self
                        .fleet_workspaces
                        .iter()
                        .filter(|w| w.status != opaline_fleet::WorkspaceStatus::Archived && w.lane == lane)
                        .collect();
                    if rows.is_empty() {
                        continue;
                    }
                    rows.sort_by_key(|w| (std::cmp::Reverse(w.pinned), std::cmp::Reverse(w.created_at)));
                    ui.text(lane.name()).text_sm().muted();
                    for w in rows {
                        let wid = w.id.clone();
                        let current_one = wid == active_ws;
                        let host = self.hosts.get(&wid);
                        let mut label = w.name.clone();
                        // Stacked layers wear their nesting (§2.5): the
                        // depth in the chain is the indent, one pair of
                        // spaces per layer down from the stack root.
                        if !w.parent_id.is_empty() {
                            let depth = stack_depth(&self.fleet_workspaces, w);
                            label = format!("{}↳ {}", "  ".repeat(depth.saturating_sub(1)), label);
                        }
                        if w.pinned {
                            label.push_str(" @");
                        }
                        if host.map(|h| h.run_snapshot.iter().any(|(_, alive, _)| *alive)).unwrap_or(false) {
                            label.push_str(" »");
                        }
                        if host.map(|h| h.turn_active).unwrap_or(false) {
                            label.push_str(" *");
                        }
                        if host.map(|h| h.needs_input).unwrap_or(false) {
                            label.push_str(" ?");
                        }
                        if host.map(|h| h.unread).unwrap_or(w.unread) {
                            label.push_str(" !");
                        }
                        ui.row().w_fill().items_center().children(|ui| {
                            let b = ui.button(label).w_fill().small();
                            let b = if current_one { b } else { b.ghost() };
                            if b.clicked() {
                                clicked_workspace = Some(wid.clone());
                            }
                            // Lane advance — the kanban move, one step at a
                            // time. Cycles in tower order; tiny and honest.
                            if ui.button("→").small().ghost().clicked() {
                                lane_advance_clicked = Some(wid.clone());
                            }
                            // Pin toggle.
                            let pin_label = if w.pinned { "unpin" } else { "pin" };
                            if ui.button(pin_label).small().ghost().clicked() {
                                pin_clicked = Some((wid.clone(), !w.pinned));
                            }
                        });
                    }
                }
                ui.separator();

                if ui.button("+ Новая сессия").w_fill().clicked() {
                    new_session_clicked = true;
                }
                ui.separator();
                let sessions = &self.sessions;
                let current = self.session_id.clone();
                ui.scroll().w_fill().h_fill().children(|ui| {
                    for session in sessions {
                        let label = session
                            .first_user_preview
                            .clone()
                            .unwrap_or_else(|| session.id.clone());
                        let current_one = session.id == current;
                        let b = ui.button(label).w_fill();
                        let b = if current_one { b } else { b.ghost() };
                        if b.clicked() {
                            clicked_session = Some(session.id.clone());
                        }
                    }
                });
                ui.separator();
                // ── Ship: the inspector's one next sensible action ──
                ui.column().w_fill().gap(3).children(|ui| {
                    ui.text("ship").text_sm().muted();
                    let ws_id = self.active_workspace.clone();
                    let ship = self.hosts.get(&ws_id).and_then(|h| h.ship.clone());
                    match ship {
                        None => {
                            ui.text("читаю состояние…").text_sm().muted();
                        }
                        Some(state) if !state.shippable => {
                            ui.text("не git-workspace").text_sm().muted();
                        }
                        Some(state) => {
                            let mut bits = Vec::new();
                            if state.dirty { bits.push("есть изменения".to_string()); }
                            if state.ahead > 0 { bits.push(format!("+{}", state.ahead)); }
                            if state.behind > 0 { bits.push(format!("−{}", state.behind)); }
                            if let Some(pr) = &state.pr {
                                bits.push(format!("PR #{} {}", pr.number, pr.checks));
                            }
                            if !bits.is_empty() {
                                ui.text(bits.join(" ")).text_sm().muted();
                            }
                            match opaline_fleet::ship::next_action(&state) {
                                Some(action) => {
                                    if ui.button(action.label()).small().w_fill().clicked() {
                                        ship_clicked = Some(action);
                                    }
                                    // Open PR sits next to the primary action when one exists.
                                    if state.pr.is_some() {
                                        if ui.button("Open PR").small().ghost().w_fill().clicked() {
                                            ship_clicked = Some(opaline_fleet::ship::ShipAction::OpenPr);
                                        }
                                    }
                                }
                                None => {
                                    ui.text("всё чисто").text_sm().muted();
                                }
                            }
                        }
                    }
                });
                ui.separator();
                // ── Editor: the workspace handed over to a real editor — where
                // the human reviews what the agent actually wrote. Hidden
                // entirely when no known editor exists: an absent capability
                // is not a disabled button.
                {
                    if self.editors.is_none() {
                        self.editors = Some(opaline_fleet::editor::detect_editors());
                    }
                    if let Some(editor) = self.editors.as_ref().and_then(|v| v.first()) {
                        ui.column().w_fill().gap(3).children(|ui| {
                            ui.text("редактор").text_sm().muted();
                            if ui.button(format!("открыть в {}", editor.name)).small().w_fill().clicked() {
                                open_editor_clicked = true;
                            }
                        });
                        ui.separator();
                    }
                }
                // ── Run: opaline.json scripts, streamed in the terminal panel ──
                ui.column().w_fill().gap(3).children(|ui| {
                    ui.text("run").text_sm().muted();
                    let ws_id = self.active_workspace.clone();
                    let actions: Vec<String> = self
                        .hosts
                        .get(&ws_id)
                        .map(|h| h.project_config.scripts.run.iter().map(|a| a.name.clone()).collect())
                        .unwrap_or_default();
                    let snapshot: Vec<(String, bool, String)> = self
                        .hosts
                        .get(&ws_id)
                        .map(|h| h.run_snapshot.clone())
                        .unwrap_or_default();
                    if actions.is_empty() {
                        ui.text("нет opaline.json").text_sm().muted();
                    }
                    for name in actions {
                        let alive = snapshot.iter().any(|(n, a, _)| n == &name && *a);
                        ui.row().w_fill().gap(4).items_center().children(|ui| {
                            let label = if alive { format!("{} ●", name) } else { name.clone() };
                            if ui.button(label).small().ghost().clicked() {
                                terminal_focus_clicked = Some(name.clone());
                            }
                            ui.spacer();
                            if alive {
                                if ui.button("Stop").small().clicked() {
                                    run_stop_clicked = Some(name.clone());
                                }
                            } else if ui.button("Run").small().outline().clicked() {
                                run_start_clicked = Some(name.clone());
                            }
                        });
                    }
                });
                ui.separator();
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text("инспектор контекста").text_sm().muted();
                    let (spills, bytes) = self.spill_stats;
                    if spills == 0 {
                        ui.text("весь вывод инструментов в капах")
                            .muted()
                            .text_sm();
                    } else {
                        ui.text(format_args!(
                            "{} удержано вне контекста · {} усеч.",
                            human_bytes(bytes),
                            spills
                        ))
                        .text_sm();
                    }
                });
            });
            ui.vertical_separator();

            // Main column
            ui.column().w_fill().h_fill().children(|ui| {
                if self.vault_open {
                    vault_intents = crate::vault_view::vault_ui(&mut self.vault, ui);
                } else if empty_chat {
                    // Hero: the empty state is the product's front page —
                    // centered title, one line of orientation, input card
                    // right under it, like the references the design follows.
                    ui.column()
                        .w_fill()
                        .h_fill()
                        .p(24)
                        .gap(14)
                        .justify_center()
                        .items_center()
                        .children(|ui| {
                            ui.text("opaline").text_size(38).font_light();
                            ui.text("агентная разработка: провайдеры и модели — ваши, сессии и память — локальные")
                                .muted();
                            ui.column().w_fill().max_w(780).pt(12).children(|ui| {
                                input_card(
                                    ui,
                                    &self.config,
                                    &mut self.input,
                                    &mut self.mode,
                                    &mut self.effort,
                                    &providers,
                                    &selected_provider,
                                    &models,
                                    &selected_model,
                                    no_driver,
                                    turn_active,
                                    &attachments,
                                    &queued_snapshot,
                                    &mut selection_clicked,
                                    &mut send_clicked,
                                    &mut steer_clicked,
                                    &mut submitted,
                                    &mut stop_clicked,
                                    &mut open_settings,
                                    &mut attach_clicked,
                                    &mut remove_attachment,
                                );
                            });
                        });
                } else {
                    // Active chat: slim status line, centered transcript,
                    // permission card and input docked at the bottom.
                    ui.row().w_fill().px(16).pt(8).pb(4).items_center().children(|ui| {
                        ui.text(&usage_text).muted().text_sm();
                        ui.spacer();
                        if turn_active {
                            ui.text("ход выполняется").muted().text_sm();
                        }
                    });

                    let items = &self.items;
                    let mut anchor = None;
                    ui.scroll().w_fill().h_fill().p(12).items_center().children(|ui| {
                        ui.column().w_fill().max_w(760).gap(4).children(|ui| {
                            for item in items {
                                render_item(ui, item);
                            }
                            if turn_active {
                                ui.spinner();
                            }
                            anchor = Some(ui.text(" ").text_sm().response());
                        });
                    });
                    if self.scroll_needed {
                        if let Some(anchor) = anchor {
                            ui.scroll_into_view(&anchor);
                        }
                        self.scroll_needed = false;
                    }

                    // Terminal panel: run-script output, monospace, streaming.
                    let terminal = self.hosts.get(&self.active_workspace).and_then(|h| {
                        if !h.terminal_open {
                            return None;
                        }
                        let focus = h.terminal_focus.clone()?;
                        h.run_snapshot
                            .iter()
                            .find(|(n, _, _)| n == &focus)
                            .map(|(n, alive, out)| (n.clone(), *alive, out.clone()))
                    });
                    if let Some((script_name, alive, output)) = terminal {
                        ui.row().w_fill().justify_center().children(|ui| {
                            ui.column().w_fill().max_w(780).m(8).p(10).gap(4).bg(cpui::Color::hex(0x0a0a10)).rounded_lg().children(|ui| {
                                ui.row().w_fill().items_center().children(|ui| {
                                    ui.text(format!("{} {}", script_name, if alive { "· работает" } else { "· завершён" })).text_sm().mono();
                                    ui.spacer();
                                    if ui.button("×").small().ghost().clicked() {
                                        terminal_close_clicked = true;
                                    }
                                });
                                let tail: String = output
                                    .lines()
                                    .rev()
                                    .take(24)
                                    .collect::<Vec<_>>()
                                    .into_iter()
                                    .rev()
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                ui.column().w_fill().h(180).children(|ui| {
                                    ui.text(tail).text_sm().mono();
                                });
                            });
                        });
                    }

                    // Permission approval as an inline card above the input.
                    if let Some(req) = &self.pending_permission {
                        ui.row().w_fill().justify_center().children(|ui| {
                            ui.column().w_fill().max_w(780).m(8).p(12).gap(6).bg_muted().rounded_lg().children(|ui| {
                                ui.rich_text::<()>(|t| {
                                    t.bold("Разрешить ");
                                    t.bold(req.tool.as_str());
                                    t.text("?");
                                });
                                ui.text(&req.explanation).text_sm();
                                ui.row().gap(8).children(|ui| {
                                    if ui.button("Allow").primary().clicked() {
                                        answered = Some(true);
                                    }
                                    if ui.button("Deny").outline().clicked() {
                                        answered = Some(false);
                                    }
                                });
                            });
                        });
                    }

                    ui.row().w_fill().justify_center().pb(12).children(|ui| {
                        ui.column().w_fill().max_w(780).px(8).children(|ui| {
                            input_card(
                                ui,
                                &self.config,
                                &mut self.input,
                                &mut self.mode,
                                &mut self.effort,
                                &providers,
                                &selected_provider,
                                &models,
                                &selected_model,
                                no_driver,
                                turn_active,
                                &attachments,
                                &queued_snapshot,
                                &mut selection_clicked,
                                &mut send_clicked,
                                &mut steer_clicked,
                                &mut submitted,
                                &mut stop_clicked,
                                &mut open_settings,
                                &mut attach_clicked,
                                &mut remove_attachment,
                            );
                        });
                    });
                }
            });
        });

        // The settings dialog lives outside the layout rows — it is modal.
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
                            self.ws_dialog.status = format!("репозиторий добавлен");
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

        // ── Quick-switch palette (ctrl+k) — the tower's fast travel ──
        if self.quick_switch.is_none() && ui.shortcut_pressed(cpui::Shortcut::command('k')) {
            self.quick_switch = Some(String::new());
            ui.open_dialog("quick-switch");
        }
        let mut qs_jump: Option<String> = None;
        let mut qs_close = false;
        if self.quick_switch.is_some() {
            if ui.key_pressed(cpui::Key::Escape) {
                qs_close = true;
            }
            let needle = self.quick_switch.clone().unwrap_or_default().to_lowercase();
            let mut matches: Vec<(String, String, String)> = self
                .fleet_workspaces
                .iter()
                .filter(|w| w.status != opaline_fleet::WorkspaceStatus::Archived)
                .filter(|w| needle.is_empty() || w.name.to_lowercase().contains(&needle))
                .map(|w| {
                    let host = self.hosts.get(&w.id);
                    let mut glyphs = String::new();
                    if host.map(|h| h.turn_active).unwrap_or(false) {
                        glyphs.push_str(" *");
                    }
                    if host.map(|h| h.unread).unwrap_or(w.unread) {
                        glyphs.push_str(" !");
                    }
                    (w.id.clone(), w.name.clone(), format!("{}{}", w.lane.name(), glyphs))
                })
                .collect();
            matches.sort_by_key(|(_, name, _)| name.clone());
            matches.truncate(8);
            let mut enter = false;
            if let Some(filter) = self.quick_switch.as_mut() {
                ui.dialog("quick-switch").title("перейти к workspace").children(|ui| {
                    ui.column().w(440).p(4).gap(6).children(|ui| {
                        // Keyboard-first is the palette's whole point —
                        // focus lands in the filter the frame it appears.
                        // Enter is the input's own submission — asking the
                        // frame for the key instead would lose to the input
                        // consuming it first.
                        if ui.text_input(filter).w_fill().autofocus().submitted() {
                            enter = true;
                        }
                        if matches.is_empty() {
                            ui.text("ничего не найдено").text_sm().muted();
                        }
                        for (i, (wid, wname, meta)) in matches.iter().enumerate() {
                            let row = ui.button(format!("{}  ·  {}", wname, meta)).w_fill().small().ghost();
                            if row.clicked() || (enter && i == 0) {
                                qs_jump = Some(wid.clone());
                            }
                        }
                    });
                });
            }
        }
        if let Some(wid) = qs_jump {
            self.quick_switch = None;
            ui.close_dialog("quick-switch");
            clicked_workspace = Some(wid);
        } else if qs_close {
            self.quick_switch = None;
            ui.close_dialog("quick-switch");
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
        if attach_clicked {
            ui.show_file_dialog(
                "attach",
                cpui::FileDialog::open_files().title("Вложение"),
            );
        }
        if let Some(i) = remove_attachment {
            if i < self.attachments.len() {
                self.attachments.remove(i);
            }
        }
        if let Some(granted) = answered {
            self.answer_pending_permission(granted);
        }
        if stop_clicked {
            if let Some(control) = self.active_control().cloned() {
                control.interrupt();
            }
        }
        if steer_clicked {
            self.send_input(true);
        } else if submitted || send_clicked {
            // Enter and the primary button share semantics: queue while a
            // turn runs, plain send when idle.
            self.send_input(false);
        }
        if open_settings && !ui.is_dialog_open(settings::DIALOG_KEY) {
            ui.open_dialog(settings::DIALOG_KEY);
            // The probe runs on opening rather than on a timer: the scan
            // is cheap, but the user should never wait for it unprompted.
            if !self.settings.probe_done {
                self.spawn_local_probe();
            }
        }
        if new_session_clicked {
            self.new_session();
        }
        if let Some(id) = clicked_workspace {
            if id != self.active_workspace {
                self.switch_workspace(&id);
            }
            self.vault_open = false;
        }
        if let Some(id) = clicked_session {
            if id != self.session_id {
                self.switch_session(id);
            }
            self.vault_open = false;
        }
        // Open-in-editor: the active workspace's path in the preferred
        // editor. Failure is loud in the status line — a silent no-op is
        // how integrations rot.
        if open_editor_clicked {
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
        if vault_toggle_clicked {
            self.vault_open = !self.vault_open;
        }
        if vault_intents.close {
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
            if !self.vault.scanned || vault_intents.refresh || query_changed {
                self.vault.scan(&root);
                self.vault_query_applied = self.vault.query.clone();
            }
            if let Some(path) = vault_intents.select {
                self.vault.select(&root, &path);
            }
        }
        if new_ws_clicked && !ui.is_dialog_open(crate::ws_dialog::DIALOG_KEY) {
            ui.open_dialog(crate::ws_dialog::DIALOG_KEY);
        }
        if let Some(action) = ship_clicked {
            let ws = self.active_workspace.clone();
            self.ship_dispatch(&ws, action);
        }
        if let Some(name) = run_start_clicked {
            let ws = self.active_workspace.clone();
            self.run_action_start(&ws, &name);
        }
        if let Some(name) = run_stop_clicked {
            let ws = self.active_workspace.clone();
            self.run_action_stop(&ws, &name);
        }
        if let Some(name) = terminal_focus_clicked {
            let ws = self.active_workspace.clone();
            if let Some(host) = self.hosts.get_mut(&ws) {
                host.terminal_focus = Some(name);
                host.terminal_open = true;
            }
        }
        if let Some(wid) = lane_advance_clicked {
            if let Some(wiring) = &self.wiring {
                if let Some(w) = self.fleet_workspaces.iter().find(|w| w.id == wid) {
                    let next = match w.lane {
                        opaline_fleet::Lane::InProgress => opaline_fleet::Lane::Review,
                        opaline_fleet::Lane::Review => opaline_fleet::Lane::Done,
                        opaline_fleet::Lane::Done => opaline_fleet::Lane::Backlog,
                        opaline_fleet::Lane::Backlog => opaline_fleet::Lane::InProgress,
                        opaline_fleet::Lane::Canceled => opaline_fleet::Lane::InProgress,
                    };
                    let _ = wiring.fleet.set_lane(&wid, next);
                    self.refresh_fleet();
                }
            }
        }
        if let Some((wid, pinned)) = pin_clicked {
            if let Some(wiring) = &self.wiring {
                let _ = wiring.fleet.set_pinned(&wid, pinned);
                self.refresh_fleet();
            }
        }
        if terminal_close_clicked {
            let ws = self.active_workspace.clone();
            if let Some(host) = self.hosts.get_mut(&ws) {
                host.terminal_open = false;
            }
        }
        if let Some((provider, model)) = selection_clicked {
            self.apply_selection(provider, model);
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
                    models: cand.models,
                    enabled: true,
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
}

/// The rounded input card — the visual center of the app in both states
/// (hero and docked). Textarea on top, controls underneath: provider, model,
/// permission mode, send/stop. Pure declaration: interactions are reported
/// through the out-parameters because `Response` is only valid mid-frame.
#[allow(clippy::too_many_arguments)]
fn input_card(
    ui: &mut Ui<'_>,
    config: &opaline_core::config::OpalineConfig,
    input: &mut String,
    mode: &mut PermissionMode,
    effort: &mut String,
    providers: &[(String, String)],
    selected_provider: &str,
    models: &[(String, String)],
    selected_model: &str,
    no_driver: bool,
    turn_active: bool,
    attachments: &[PendingAttachment],
    queued: &[String],
    selection_clicked: &mut Option<(String, String)>,
    send_clicked: &mut bool,
    steer_clicked: &mut bool,
    submitted: &mut bool,
    stop_clicked: &mut bool,
    open_settings: &mut bool,
    attach_clicked: &mut bool,
    remove_attachment: &mut Option<usize>,
) {
    if no_driver {
        ui.column().w_fill().p(14).gap(8).bg_surface().rounded_lg().bordered().children(|ui| {
            ui.text("Настройте провайдера, чтобы начать — нужны base url, ключ и список моделей. Для большинства вендоров подходит тип openai-compatible.")
                .text_sm();
            if ui.button("Открыть настройки провайдеров").primary().clicked() {
                *open_settings = true;
            }
        });
        return;
    }
    ui.column().w_fill().p(8).gap(6).bg_surface().rounded_lg().bordered().children(|ui| {
        if !attachments.is_empty() {
            let chip_bg = ui.theme().muted;
            ui.row().w_fill().gap(6).children(|ui| {
                for (i, att) in attachments.iter().enumerate() {
                    ui.row().gap(6).items_center().p(4).px(8).bg(chip_bg).rounded_md().children(|ui| {
                        if let Some(thumb) = &att.thumb {
                            ui.image(thumb).size(40, 28).alt(att.file_name.as_str());
                        }
                        let (label, note) = match &att.status {
                            AttachmentStatus::Processing => (att.file_name.clone(), "обрабатываю…".to_string()),
                            AttachmentStatus::Ready(p) => (att.file_name.clone(), p.note.clone()),
                            AttachmentStatus::Failed(_) => (att.file_name.clone(), "не читается".to_string()),
                        };
                        ui.column().children(|ui| {
                            ui.text(label).text_sm();
                            ui.text(note).muted().text_sm();
                        });
                        if ui.button("×").small().ghost().clicked() {
                            *remove_attachment = Some(i);
                        }
                    });
                }
            });
        }
        if !queued.is_empty() {
            ui.column().w_fill().gap(2).children(|ui| {
                for (i, q) in queued.iter().enumerate() {
                    ui.text(format!("{}︎ в очереди: {}", i + 1, q)).muted().text_sm();
                }
            });
        }
        *submitted = ui
            .textarea(input)
            .placeholder("Сообщение opaline…")
            .multiline(1)
            .max_rows(8)
            .unframed()
            .w_fill()
            .submitted();
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if ui.button("+").small().ghost().clicked() {
                *attach_clicked = true;
            }
            if !providers.is_empty() {
                let mut current_provider = selected_provider.to_string();
                let before = current_provider.clone();
                ui.select(&mut current_provider, providers);
                if current_provider != before {
                    if let Some(model) = config
                        .provider(&current_provider)
                        .and_then(|p| p.models.first())
                    {
                        *selection_clicked = Some((current_provider.clone(), model.clone()));
                    }
                }
                if !models.is_empty() {
                    let mut current_model = selected_model.to_string();
                    let before_model = current_model.clone();
                    ui.select(&mut current_model, models);
                    if current_model != before_model {
                        *selection_clicked = Some((current_provider.clone(), current_model.clone()));
                    }
                }
            }
            let modes = [
                (PermissionMode::Ask, "ask"),
                (PermissionMode::Auto, "auto"),
                (PermissionMode::ReadOnly, "readonly"),
                (PermissionMode::FullAuto, "full-auto"),
            ];
            ui.select(mode, &modes);
            // Compact labels: the control row carries five widgets during a
            // turn and every pixel is width the card does not have at small
            // window sizes. The default entry names the control itself so
            // the purpose is visible exactly when nothing is chosen yet.
            let efforts = [
                (String::new(), "effort"),
                ("low".to_string(), "low"),
                ("medium".to_string(), "medium"),
                ("high".to_string(), "high"),
            ];
            ui.select(effort, &efforts);
            ui.spacer();
            if turn_active {
                // Small variants — the row carries five controls during a
                // turn and a full-size trio would overflow the card.
                if ui.button("Stop").small().danger().clicked() {
                    *stop_clicked = true;
                }
                // Mid-turn input is a choice: redirect the work in flight
                // (steer) or wait its end (queue — the safe default, the
                // primary button and what Enter means).
                *steer_clicked = ui.button("Steer").small().clicked();
                *send_clicked = ui.button("Queue").small().primary().clicked();
            } else {
                *send_clicked = ui.button("Send").primary().clicked();
            }
        });
    });
}

impl OpalineApp {
    fn add_provider_from_form(&mut self) {
        let id = self.settings.form_id.trim().to_string();
        let url = self.settings.form_url.trim().to_string();
        if id.is_empty() || url.is_empty() {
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
            models: Vec::new(),
            enabled: true,
        });
        if self.config.default_provider.is_none() {
            self.config.default_provider = Some(id.clone());
        }
        let _ = self.config.save();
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

pub(crate) fn system_prompt(mode: PermissionMode) -> String {
    let base = "You are opaline, an agentic development tool operating in a workspace directory.

Working discipline:
- Prefer tools over guessing: read files before editing them, run tests to verify changes.
- Tool outputs are capped; when you need more of a truncated output use evidence_fetch or evidence_search — do not re-read whole files.
- Exploring unfamiliar code: start with code_gather or code_search — they understand the codebase semantically and through the call graph, replacing grep chains and sequential file reads. Use code_impact before editing a function anything else calls.
- edit_file requires exact strings: include enough surrounding context for uniqueness.
- Use the shell for builds, tests, git and data processing. Process data with scripts rather than reading large files into your context.
- Be concise in your final answers: report what changed and what you verified.";
    if mode == PermissionMode::Plan {
        format!("{base}

Plan mode is active. The session is read-only: write and destructive tools are denied by the permission engine. Your job is to explore — read files, search, run read-only shell commands — and produce a concrete, step-by-step implementation plan as your final answer. Do not attempt writes; when a step would require one, describe it in the plan instead. The plan should name exact files, exact changes, and verification commands, so executing it later is mechanical.")
    } else {
        base.into()
    }
}
