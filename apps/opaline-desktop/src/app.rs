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

/// Everything needed to keep the runtime alive and reachable.
struct Wiring {
    control: ConversationControl,
    events: std_mpsc::Receiver<GuiEvent>,
    permission_rx: std_mpsc::Receiver<Arc<PermissionRequest>>,
    engine: PermissionEngine,
    _tokio: tokio::runtime::Runtime,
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

    pub fn new(workspace: PathBuf, provider_config: ProviderConfig) -> Self {
        OpalineApp {
            wiring: None,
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

        let tokio_rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
        let (perm_tx, perm_rx) = std_mpsc::channel();

        let handler = Arc::new(GuiPermissionHandler {
            requests: perm_tx,
            wake: Box::new({
                let wake = wake.clone();
                move || wake()
            }),
        });

        let workspace = self.workspace.clone();
        let config = self.provider_config.clone();

        let engine = PermissionEngine::new(self.mode);
        let engine_for_app = engine.clone();
        // `run` spawns the driver and returns immediately, so a brief
        // block_on here never stalls the UI — and the control handle arrives
        // synchronously, no handoff needed.
        let startup = tokio_rt.block_on(async move {
            let store = opaline_storage::Store::open(&workspace)?;
            let session_id = format!("gui-{}", now_id());
            let _ = opaline_core::SessionStore::new(store.clone()).create_session(
                &session_id,
                &workspace.display().to_string(),
                &config.model,
                "ask",
            );
            let provider: Arc<dyn opaline_providers::Provider> = Arc::new(
                opaline_providers::OpenAiCompatible::new(config.base_url.clone(), config.api_key.clone()),
            );
            let runtime = Arc::new(AgentRuntime::new(
                provider,
                opaline_tools::default_tools(),
                store,
                engine,
                handler,
                config.model.clone(),
                workspace.clone(),
            ));
            Ok::<_, anyhow::Error>(runtime.run(session_id, system_prompt(), events_tx).await)
        });
        let events = spawn_forwarder(tokio_rt.handle(), events_rx, wake);
        match startup {
            Ok((control, _handle)) => {
                self.wiring = Some(Wiring {
                    control,
                    events,
                    permission_rx: perm_rx,
                    engine: engine_for_app,
                    _tokio: tokio_rt,
                });
            }
            Err(e) => {
                self.startup_failed = true;
                self.items.push(DisplayItem::System { text: format!("startup failed: {e}") });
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
                self.turn_active = false;
                self.usage.input += usage.input;
                self.usage.output += usage.output;
                self.usage.cache_read += usage.cache_read;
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
        if let Some(wiring) = &self.wiring {
            wiring.control.send(text.clone());
            self.items.push(DisplayItem::User { text });
            self.input.clear();
        }
    }
}

impl App for OpalineApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.ensure_wiring(ui);
        self.drain_events();

        // Header: mode selector + usage stats.
        ui.row().w_fill().p(8).gap(12).children(|ui| {
            ui.heading("opaline");
            ui.separator();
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
            ui.text(format_args!(
                "токены: {} in / {} out (кэш {})",
                self.usage.input, self.usage.output, self.usage.cache_read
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
            if let Some(wiring) = &self.wiring {
                wiring.control.interrupt();
            }
        }
        if submitted || send_clicked {
            self.send_input();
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

fn now_id() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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
