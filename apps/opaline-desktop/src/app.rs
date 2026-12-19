//! The Opaline desktop application on cpui.
//!
//! The app owns the view model; the agent runtime lives on tokio tasks in
//! the background and never touches UI state directly. Each frame drains the
//! event channel into the view model first, then declares the interface —
//! immediate mode means the view is a pure function of that model.

use crate::bridge::{spawn_forwarder, GuiEvent, GuiPermissionHandler, PermissionRequest};
use crate::markdown::{self, Block, Run};
use cpui::{App, Ui};
use opaline_core::{AgentRuntime, ConversationControl, PermissionEngine, PermissionMode, RuntimeEvent};
use opaline_providers::Usage;
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;

/// App-lifetime infrastructure. Drivers come and go with sessions; the
/// tokio runtime, store and provider are shared. `events`/`permission_rx`
/// are swapped on every session switch — each driver gets its own channels
/// so a winding-down previous turn can never leak events into the freshly
/// opened transcript.
struct Wiring {
    tokio: tokio::runtime::Runtime,
    store: opaline_storage::Store,
    provider: Arc<dyn opaline_providers::Provider>,
    engine: PermissionEngine,
    events: std_mpsc::Receiver<GuiEvent>,
    permission_rx: std_mpsc::Receiver<Arc<PermissionRequest>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ToolStatus {
    Running,
    Done,
    Errored,
    Denied,
}

enum DisplayItem {
    User { text: String },
    Assistant { text: String, done: bool },
    Reasoning { text: String },
    Tool { name: String, summary: String, status: ToolStatus, preview: String },
    System { text: String },
}

pub struct OpalineApp {
    wiring: Option<Wiring>,
    control: Option<ConversationControl>,
    session_id: String,
    sessions: Vec<opaline_core::SessionSummary>,
    /// (outputs spilled, bytes kept out of context) for the current session.
    spill_stats: (u64, u64),
    items: Vec<DisplayItem>,
    input: String,
    mode: PermissionMode,
    pending_permission: Option<Arc<PermissionRequest>>,
    usage: Usage,
    turn_active: bool,
    workspace: PathBuf,
    provider_config: ProviderConfig,
    status_line: String,
    startup_failed: bool,
    scroll_needed: bool,
}

#[derive(Clone)]
pub struct ProviderConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
}

impl OpalineApp {
    /// Test/debug view of the display items: one-line summaries, stable
    /// enough for assertions in harness-driven tests.
    pub fn debug_items(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|item| match item {
                DisplayItem::User { text } => format!("user: {}", text.lines().next().unwrap_or("")),
                DisplayItem::Assistant { text, done } => format!("assistant{}: {}", if *done { "" } else { "…" }, text.lines().next().unwrap_or("")),
                DisplayItem::Reasoning { text } => format!("reasoning: {}", text.lines().next().unwrap_or("")),
                DisplayItem::Tool { name, status, .. } => format!("tool:{name}:{}", match status {
                    ToolStatus::Running => "running",
                    ToolStatus::Done => "done",
                    ToolStatus::Errored => "error",
                    ToolStatus::Denied => "denied",
                }),
                DisplayItem::System { text } => format!("system: {text}"),
            })
            .collect()
    }

    pub fn pending_permission_tool(&self) -> Option<String> {
        self.pending_permission.as_ref().map(|r| r.tool.clone())
    }

    pub fn is_turn_active(&self) -> bool {
        self.turn_active
    }

    pub fn usage(&self) -> (u64, u64) {
        (self.usage.input, self.usage.output)
    }

    /// Builder-style initial permission mode (the selector changes it live
    /// afterwards; this only sets where the session starts).
    pub fn with_mode(mut self, mode: PermissionMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn new(workspace: PathBuf, provider_config: ProviderConfig) -> Self {
        OpalineApp {
            wiring: None,
            control: None,
            session_id: String::new(),
            sessions: Vec::new(),
            spill_stats: (0, 0),
            items: vec![DisplayItem::System {
                text: format!("workspace: {}", workspace.display()),
            }],
            input: String::new(),
            mode: PermissionMode::Ask,
            pending_permission: None,
            usage: Usage::default(),
            turn_active: false,
            workspace,
            provider_config,
            status_line: "готов".into(),
            startup_failed: false,
            scroll_needed: true,
        }
    }

    /// First-frame initialization: the waker only exists inside `ui()`, so
    /// the runtime wiring happens lazily here. A failed startup is terminal
    /// for the session — retrying every frame would spawn runtimes endlessly.
    fn ensure_wiring(&mut self, ui: &mut Ui<'_>) {
        if self.wiring.is_some() || self.startup_failed {
            return;
        }
        let waker = ui.waker();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || waker.wake());

        let workspace = self.workspace.clone();
        let config = self.provider_config.clone();
        let result = (|| -> anyhow::Result<Wiring> {
            let tokio_rt = tokio::runtime::Runtime::new()?;
            let store = opaline_storage::Store::open(&workspace)?;
            let provider: Arc<dyn opaline_providers::Provider> = Arc::new(
                opaline_providers::OpenAiCompatible::new(config.base_url.clone(), config.api_key.clone()),
            );
            // Placeholder receivers — the real ones arrive with the first
            // driver below.
            let (_etx, events_rx) = tokio::sync::mpsc::unbounded_channel();
            let (_ptx, perm_rx) = std_mpsc::channel();
            let events = spawn_forwarder(tokio_rt.handle(), events_rx, wake.clone());
            Ok(Wiring {
                tokio: tokio_rt,
                store,
                provider,
                engine: PermissionEngine::new(self.mode),
                events,
                permission_rx: perm_rx,
                wake,
            })
        })();
        match result {
            Ok(wiring) => {
                self.wiring = Some(wiring);
                // Resume the most recent session when one exists — the app
                // remembers — else start fresh.
                let existing = self
                    .wiring
                    .as_ref()
                    .and_then(|w| opaline_core::SessionStore::new(w.store.clone()).list_sessions().ok())
                    .and_then(|mut list| if list.is_empty() { None } else { Some(list.remove(0)) });
                match existing {
                    Some(summary) => self.switch_session(summary.id),
                    None => self.new_session(),
                }
            }
            Err(e) => {
                self.startup_failed = true;
                self.items.push(DisplayItem::System { text: format!("startup failed: {e:#}") });
            }
        }
    }

    /// Start a driver for `session_id` (creating the row if needed), wire
    /// its channels into the app, and rebuild the transcript from storage.
    /// Any previous driver winds down on its own: its inbox closes when the
    /// old control drops, and its events die in the replaced channels.
    fn switch_session(&mut self, session_id: String) {
        let Some(wiring) = &mut self.wiring else { return };

        let sessions = opaline_core::SessionStore::new(wiring.store.clone());
        let _ = sessions.create_session(
            &session_id,
            &self.workspace.display().to_string(),
            &self.provider_config.model,
            mode_name(self.mode),
        );

        // Fresh channels for the fresh driver.
        let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
        let (perm_tx, perm_rx) = std_mpsc::channel();
        let events = spawn_forwarder(wiring.tokio.handle(), events_rx, wiring.wake.clone());
        wiring.events = events;
        wiring.permission_rx = perm_rx;

        let handler = Arc::new(GuiPermissionHandler {
            requests: perm_tx,
            wake: Box::new({
                let wake = wiring.wake.clone();
                move || wake()
            }),
        });
        let runtime = Arc::new(AgentRuntime::new(
            wiring.provider.clone(),
            opaline_tools::default_tools(),
            wiring.store.clone(),
            wiring.engine.clone(),
            handler,
            self.provider_config.model.clone(),
            self.workspace.clone(),
        ));
        let session_for_driver = session_id.clone();
        // `run` only spawns and returns — block_on is instant here.
        let (control, _handle) = wiring
            .tokio
            .block_on(async move { runtime.run(session_for_driver, system_prompt(), events_tx).await });
        self.control = Some(control);
        self.session_id = session_id.clone();
        self.pending_permission = None;
        self.turn_active = false;
        self.usage = Usage::default();
        self.rebuild_transcript(&session_id);
        self.refresh_sessions();
    }

    fn new_session(&mut self) {
        let id = format!("gui-{}", now_id());
        self.items.clear();
        self.switch_session(id);
    }

    /// The transcript is a view over the database, not the source of truth:
    /// rebuilding it from persisted messages is what makes session switching
    /// and crash recovery the same code path.
    fn rebuild_transcript(&mut self, session_id: &str) {
        self.items.clear();
        let Some(wiring) = &self.wiring else { return };
        let sessions = opaline_core::SessionStore::new(wiring.store.clone());
        let messages = sessions.load_messages(session_id).unwrap_or_default();
        if messages.is_empty() {
            self.items.push(DisplayItem::System { text: format!("сессия {session_id} — пусто, начните диалог") });
            return;
        }
        for message in &messages {
            append_historical(&mut self.items, message);
        }
        self.items.push(DisplayItem::System { text: "— история восстановлена из базы —".into() });
        self.scroll_needed = true;
    }

    fn refresh_sessions(&mut self) {
        if let Some(wiring) = &self.wiring {
            self.sessions = opaline_core::SessionStore::new(wiring.store.clone())
                .list_sessions()
                .unwrap_or_default();
            if !self.session_id.is_empty() {
                self.spill_stats = opaline_storage::evidence::EvidenceStore::new(wiring.store.clone())
                    .stats(&self.session_id)
                    .unwrap_or((0, 0));
            }
        }
    }

    fn drain_events(&mut self) {
        // Collect first, apply after — the receiver borrow must end before
        // the events mutate self.
        let mut pending: Vec<GuiEvent> = Vec::new();
        let mut perms = Vec::new();
        if let Some(wiring) = &self.wiring {
            while let Ok(event) = wiring.events.try_recv() {
                pending.push(event);
            }
            while let Ok(req) = wiring.permission_rx.try_recv() {
                perms.push(req);
            }
        }
        for event in pending {
            match event {
                GuiEvent::Runtime(ev) => self.apply_runtime_event(ev),
                GuiEvent::Permission(req) => {
                    if self.pending_permission.is_none() {
                        self.pending_permission = Some(req);
                    }
                }
                GuiEvent::RuntimeEnded(err) => {
                    self.items.push(DisplayItem::System {
                        text: format!("runtime ended{}", err.map(|e| format!(": {e}")).unwrap_or_default()),
                    });
                }
            }
        }
        for req in perms {
            if self.pending_permission.is_none() {
                self.pending_permission = Some(req);
            }
        }
    }

    fn apply_runtime_event(&mut self, event: RuntimeEvent) {
        self.scroll_needed = true;
        match event {
            RuntimeEvent::TextDelta(delta) => {
                match self.items.last_mut() {
                    Some(DisplayItem::Assistant { text, .. }) => text.push_str(&delta),
                    _ => self.items.push(DisplayItem::Assistant { text: delta, done: false }),
                }
            }
            RuntimeEvent::ReasoningDelta(delta) => {
                match self.items.last_mut() {
                    Some(DisplayItem::Reasoning { text }) => text.push_str(&delta),
                    _ => self.items.push(DisplayItem::Reasoning { text: delta }),
                }
            }
            RuntimeEvent::ToolCallStarted { name, args } => {
                if let Some(DisplayItem::Assistant { done, .. }) = self.items.last_mut() {
                    *done = true;
                }
                let summary = summarize_args(&args);
                self.items.push(DisplayItem::Tool { name, summary, status: ToolStatus::Running, preview: String::new() });
            }
            RuntimeEvent::ToolCompleted { name, preview, is_error, millis } => {
                if let Some(DisplayItem::Tool { status, preview: p, .. }) = self.items.last_mut() {
                    *status = if is_error { ToolStatus::Errored } else { ToolStatus::Done };
                    *p = format!("{} ({}ms)", preview.lines().next().unwrap_or(""), millis);
                }
                let _ = name;
            }
            RuntimeEvent::ToolDenied { name, reason } => {
                self.items.push(DisplayItem::Tool { name, summary: String::new(), status: ToolStatus::Denied, preview: reason });
            }
            RuntimeEvent::ToolPermissionAsked { .. } => {}
            RuntimeEvent::TurnStarted { seq } => {
                self.turn_active = true;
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

    fn send_input(&mut self) {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Some(control) = &self.control {
            control.send(text.clone());
            self.items.push(DisplayItem::User { text });
            self.input.clear();
        }
    }
}

impl App for OpalineApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.ensure_wiring(ui);
        self.drain_events();

        // Layout: sessions sidebar + the conversation column. Interactions
        // inside the closures set intent flags; session switching happens
        // after the declarations, when no borrows are live.
        let mut clicked_session: Option<String> = None;
        let mut new_session_clicked = false;
        ui.row().w_fill().h_fill().children(|ui| {
            ui.column().w(220).h_fill().p(8).gap(6).children(|ui| {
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
                        let label = if session.id == current {
                            format!("→ {label}")
                        } else {
                            label
                        };
                        if ui.button(label).w_fill().ghost().clicked() {
                            clicked_session = Some(session.id.clone());
                        }
                        ui.text(format_args!("{} токенов", session.input_tokens + session.output_tokens))
                            .muted()
                            .text_sm();
                    }
                });

                // Context inspector: what the caps and the evidence store
                // saved this session, in bytes and money-adjacent tokens.
                ui.separator();
                ui.column().w_fill().children(|ui| {
                    ui.text("инспектор контекста").text_sm();
                    let (spills, bytes) = self.spill_stats;
                    if spills == 0 {
                        ui.text("усечений не было — весь вывод инструментов помещался в капы")
                            .muted()
                            .text_sm();
                    } else {
                        ui.text(format_args!(
                            "вне контекста удержано: {} за {} усеч.",
                            human_bytes(bytes),
                            spills
                        ))
                        .text_sm();
                        ui.text("полные выводы — в evidence, читаются по индексу")
                            .muted()
                            .text_sm();
                    }
                });
            });
            ui.vertical_separator();
            ui.column().w_fill().h_fill().children(|ui| {

        // Header: mode selector + usage stats.
        ui.row().w_fill().p(8).gap(12).children(|ui| {
            ui.heading("opaline");
            ui.vertical_separator();
            let modes = [
                (PermissionMode::Ask, "ask"),
                (PermissionMode::Auto, "auto"),
                (PermissionMode::ReadOnly, "readonly"),
                (PermissionMode::FullAuto, "full-auto"),
            ];
            if ui.select(&mut self.mode, &modes).changed() {
                if let Some(wiring) = &self.wiring {
                    wiring.engine.set_mode(self.mode);
                }
            }
            let cost = opaline_providers::pricing::pricing_for(&self.provider_config.model)
                .map(|p| p.cost(&self.usage));
            let cost_text = match cost {
                Some(c) => format!(" — ${:.3}", c),
                None => String::new(),
            };
            ui.text(format_args!(
                "токены: {} in / {} out (кэш {}){}",
                self.usage.input, self.usage.output, self.usage.cache_read, cost_text
            ))
            .muted();
            ui.text(&self.status_line).muted();
        });

        ui.separator();

        // Message stream.
        let items = &self.items;
        let mut anchor = None;
        ui.scroll().w_fill().h_fill().p(12).children(|ui| {
            for item in items {
                render_item(ui, item);
            }
            if self.turn_active {
                ui.spinner();
            }
            anchor = Some(ui.text(" ").text_sm().response());
        });
        if self.scroll_needed {
            if let Some(anchor) = anchor {
                ui.scroll_into_view(&anchor);
            }
            self.scroll_needed = false;
        }

        ui.separator();

        // Permission approval as an inline card above the input: visible in
        // context, never steals focus, and both answers are explicit clicks —
        // a dismissed dialog could never mean "deny" here.
        let mut answered: Option<bool> = None;
        if let Some(req) = &self.pending_permission {
            ui.column().w_fill().p(10).bg_muted().rounded_lg().children(|ui| {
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
        }
        if let Some(granted) = answered {
            if let Some(req) = self.pending_permission.take() {
                req.answer(granted);
            }
        }

        // Input row. Interaction results are only valid on the first run of
        // a frame; capture them into locals inside the closure (which
        // borrows self.input) and act once the borrow ends.
        let mut submitted = false;
        let mut send_clicked = false;
        let mut stop_clicked = false;
        ui.row().w_fill().p(8).gap(8).children(|ui| {
            submitted = ui
                .textarea(&mut self.input)
                .placeholder("Сообщение агенту…")
                .multiline(1)
                .max_rows(6)
                .w_fill()
                .submitted();
            send_clicked = ui.button("Send").primary().clicked();
            if self.turn_active {
                if ui.button("Stop").danger().clicked() {
                    stop_clicked = true;
                }
            }
        });
        if stop_clicked {
            if let Some(control) = &self.control {
                control.interrupt();
            }
        }
        if submitted || send_clicked {
            self.send_input();
        }
            });
        });
        if new_session_clicked {
            self.new_session();
        }
        if let Some(id) = clicked_session {
            if id != self.session_id {
                self.switch_session(id);
            }
        }
    }
}

fn render_item(ui: &mut Ui<'_>, item: &DisplayItem) {
    match item {
        DisplayItem::User { text } => {
            ui.column().max_w(640).p(10).bg_muted().rounded_lg().children(|ui| {
                ui.text(text);
            });
            ui.column().h(8).children(|_| {});
        }
        DisplayItem::Assistant { text, .. } => {
            let blocks = markdown::parse(text);
            ui.column().max_w(720).p(4).children(|ui| {
                for block in &blocks {
                    match block {
                        Block::Paragraph(runs) => {
                            ui.rich_text::<()>(|t| {
                                for run in runs {
                                    match run {
                                        Run::Text(s) => t.text(s),
                                        Run::Bold(s) => t.bold(s),
                                        Run::Italic(s) => t.italic(s),
                                        Run::Code(s) => t.code(s),
                                        Run::Link { text, .. } => t.text(text),
                                    };
                                }
                            });
                        }
                        Block::Code { text, .. } => {
                            ui.column().w_fill().p(8).bg_muted().rounded_md().children(|ui| {
                                ui.text(text).mono();
                            });
                        }
                    }
                }
            });
        }
        DisplayItem::Reasoning { text } => {
            ui.collapsible("рассуждения").children(|ui| {
                ui.text(text).muted().text_sm();
            });
        }
        DisplayItem::Tool { name, summary, status, preview } => {
            let (mark, label) = match status {
                ToolStatus::Running => ("…", "выполняется"),
                ToolStatus::Done => ("✓", "готово"),
                ToolStatus::Errored => ("✗", "ошибка"),
                ToolStatus::Denied => ("⊘", "запрещено"),
            };
            ui.row().gap(8).children(|ui| {
                ui.text(format_args!("{mark}")).muted();
                ui.rich_text::<()>(|t| {
                    t.bold(name.as_str());
                });
                if !summary.is_empty() {
                    ui.text(truncate(summary, 60)).muted().text_sm();
                }
                ui.text(label).muted().text_sm();
            });
            if !preview.is_empty() {
                ui.text(truncate(preview, 120)).muted().text_sm();
            }
        }
        DisplayItem::System { text } => {
            ui.text(text).muted().text_sm();
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

fn summarize_args(args: &serde_json::Value) -> String {
    if let Some(cmd) = args.get("command").and_then(serde_json::Value::as_str) {
        return cmd.chars().take(80).collect();
    }
    if let Some(path) = args.get("path").and_then(serde_json::Value::as_str) {
        return path.to_string();
    }
    serde_json::to_string(args).unwrap_or_default().chars().take(80).collect()
}

fn now_id() -> u128 {
    // Nanoseconds: two sessions created in the same second must never
    // collide — a fast user (or a test) clicks "new session" quicker than
    // one second.
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}


/// Rebuild one persisted message into display items. Tool rows are marked
/// done — history only knows finished outcomes.
fn append_historical(items: &mut Vec<DisplayItem>, message: &opaline_providers::Message) {
    use opaline_providers::{Part, Role};
    let text_of = |parts: &[Part]| -> String {
        parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    match message.role {
        Role::User => {
            let text = text_of(&message.parts);
            if !text.is_empty() {
                items.push(DisplayItem::User { text });
            }
        }
        Role::Assistant => {
            let text = text_of(&message.parts);
            if !text.is_empty() {
                items.push(DisplayItem::Assistant { text, done: true });
            }
            for part in &message.parts {
                if let Part::ToolCall { name, arguments, .. } = part {
                    items.push(DisplayItem::Tool {
                        name: name.clone(),
                        summary: summarize_args(arguments),
                        status: ToolStatus::Done,
                        preview: String::new(),
                    });
                }
            }
        }
        Role::Tool | Role::System => {}
    }
}


fn human_bytes(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} МБ", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} КБ", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} Б")
    }
}

fn mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "ask",
        PermissionMode::Auto => "auto",
        PermissionMode::ReadOnly => "readonly",
        PermissionMode::FullAuto => "full-auto",
    }
}

fn system_prompt() -> String {
    "You are opaline, an agentic development tool operating in a workspace directory.

Working discipline:
- Prefer tools over guessing: read files before editing them, run tests to verify changes.
- Tool outputs are capped; when you need more of a truncated output use evidence_fetch or evidence_search — do not re-read whole files.
- edit_file requires exact strings: include enough surrounding context for uniqueness.
- Use the shell for builds, tests, git and data processing. Process data with scripts rather than reading large files into your context.
- Be concise in your final answers: report what changed and what you verified."
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui_test::{Harness, Setup};

    /// Fixture-driven rendering: the app with no runtime (startup marked
    /// failed so wiring is never attempted) and hand-built items. The
    /// runtime itself is exercised for real in tests/live.rs — here we pin
    /// down how the transcript renders.
    fn fixture_app() -> OpalineApp {
        let mut app = OpalineApp::new(
            PathBuf::from("fixture"),
            ProviderConfig { base_url: String::new(), model: "test-model".into(), api_key: None },
        );
        app.startup_failed = true;
        app.spill_stats = (3, 48_200);
        app.sessions = vec![opaline_core::SessionSummary {
            id: "gui-1".into(),
            model: "test-model".into(),
            permission_mode: "ask".into(),
            created_at: 0,
            updated_at: 0,
            input_tokens: 1200,
            output_tokens: 300,
            first_user_preview: Some("create a fibonacci script".into()),
        }];
        app.items = vec![
            DisplayItem::System { text: "workspace: fixture".into() },
            DisplayItem::User { text: "create a fibonacci script".into() },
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
        let mut harness = Harness::with(Setup::new().size(800, 600), fixture_app());
        harness.frame();
        harness.assert_snapshot("transcript");
    }

    #[test]
    fn tool_rows_carry_their_state() {
        let mut harness = Harness::with(Setup::new().size(800, 600), fixture_app());
        harness.frame();
        // States are visible to assistive technology as text markers.
        assert!(harness.find(cpui_test::Role::Label, "✓").is_some(), "done marker");
        assert!(harness.find(cpui_test::Role::Label, "✗").is_some(), "error marker");
    }

    #[test]
    fn markdown_splits_code_into_mono_blocks() {
        let blocks = markdown::parse("intro **bold**\n\n```python\nx = 1\n```");
        assert_eq!(blocks.len(), 2);
    }
}
