//! The Opaline desktop application on cpui.
//!
//! The app owns the view model; the agent runtime lives on tokio tasks in
//! the background and never touches UI state directly. Each frame drains the
//! event channel into the view model first, then declares the interface —
//! immediate mode means the view is a pure function of that model.

use crate::bridge::GuiEvent;
use crate::settings::{self, SettingsState};
use crate::transcript::{render_item, DisplayItem, ToolStatus};
use cpui::{App, Ui};
use opaline_core::config::OpalineConfig;
use opaline_core::{ConversationControl, PermissionMode, RuntimeEvent};
use opaline_providers::Usage;
use std::path::PathBuf;
use std::sync::Arc;

pub struct OpalineApp {
    pub(crate) wiring: Option<crate::wiring::Wiring>,
    pub(crate) control: Option<ConversationControl>,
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
    pub(crate) workspace: PathBuf,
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
}

impl OpalineApp {
    pub fn new(workspace: PathBuf, config: OpalineConfig) -> Self {
        let (settings_tx, settings_rx) = std::sync::mpsc::channel();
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
            config,
            selection: None,
            settings: SettingsState::new(),
            settings_rx,
            settings_tx,
            status_line: "готов".into(),
            startup_failed: false,
            force_ready: false,
            scroll_needed: true,
        }
    }

    /// Builder-style initial permission mode (the selector changes it live
    /// afterwards; this only sets where the session starts).
    pub fn with_mode(mut self, mode: PermissionMode) -> Self {
        self.mode = mode;
        self
    }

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

    /// A driver exists for the current session — false during onboarding
    /// and when the chosen provider is unusable.
    pub fn driver_ready(&self) -> bool {
        self.control.is_some()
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
        let mut perms = Vec::new();
        let mut settings_events = Vec::new();
        if let Some(wiring) = &self.wiring {
            while let Ok(event) = wiring.events.try_recv() {
                pending.push(event);
            }
            while let Ok(req) = wiring.permission_rx.try_recv() {
                perms.push(req);
            }
        }
        while let Ok(ev) = self.settings_rx.try_recv() {
            settings_events.push(ev);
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
        for event in settings_events {
            self.apply_settings_event(event);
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
                        if self.control.is_none() && !self.session_id.is_empty() {
                            let id = self.session_id.clone();
                            self.switch_session(id);
                        }
                    }
                    Err(e) => {
                        self.settings.status.insert(provider_id, format!("не удалось загрузить модели: {e}"));
                    }
                }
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
            // Mentions expand for the model; the transcript shows what the
            // human actually typed.
            let expanded = opaline_core::mentions::expand(&self.workspace, &text);
            control.send(expanded);
            self.items.push(DisplayItem::User { text });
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
}

impl App for OpalineApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.ensure_wiring(ui);
        self.drain_events();

        // Interactions inside the closures set intent flags; state changes
        // happen after the declarations, when no borrows are live.
        let mut clicked_session: Option<String> = None;
        let mut new_session_clicked = false;
        let mut open_settings = false;
        let mut selection_clicked: Option<(String, String)> = None;
        let mut send_clicked = false;
        let mut submitted = false;
        let mut stop_clicked = false;
        let mut answered: Option<bool> = None;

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
        let no_driver = self.control.is_none() && !self.force_ready;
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
                if empty_chat {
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
                            ui.column().w_fill().max_w(720).pt(12).children(|ui| {
                                input_card(
                                    ui,
                                    &self.config,
                                    &mut self.input,
                                    &mut self.mode,
                                    &providers,
                                    &selected_provider,
                                    &models,
                                    &selected_model,
                                    no_driver,
                                    turn_active,
                                    &mut selection_clicked,
                                    &mut send_clicked,
                                    &mut submitted,
                                    &mut stop_clicked,
                                    &mut open_settings,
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

                    // Permission approval as an inline card above the input.
                    if let Some(req) = &self.pending_permission {
                        ui.row().w_fill().justify_center().children(|ui| {
                            ui.column().w_fill().max_w(720).m(8).p(12).gap(6).bg_muted().rounded_lg().children(|ui| {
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
                        ui.column().w_fill().max_w(720).px(8).children(|ui| {
                            input_card(
                                ui,
                                &self.config,
                                &mut self.input,
                                &mut self.mode,
                                &providers,
                                &selected_provider,
                                &models,
                                &selected_model,
                                no_driver,
                                turn_active,
                                &mut selection_clicked,
                                &mut send_clicked,
                                &mut submitted,
                                &mut stop_clicked,
                                &mut open_settings,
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

        // Apply intents after every declaration.
        if let Some(granted) = answered {
            if let Some(req) = self.pending_permission.take() {
                req.answer(granted);
            }
        }
        if stop_clicked {
            if let Some(control) = &self.control {
                control.interrupt();
            }
        }
        if submitted || send_clicked {
            self.send_input();
        }
        if open_settings && !ui.is_dialog_open(settings::DIALOG_KEY) {
            ui.open_dialog(settings::DIALOG_KEY);
        }
        if new_session_clicked {
            self.new_session();
        }
        if let Some(id) = clicked_session {
            if id != self.session_id {
                self.switch_session(id);
            }
        }
        if let Some((provider, model)) = selection_clicked {
            self.apply_selection(provider, model);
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
        if let Some(id) = intents.save_key {
            let key = self.settings.edit_keys.get(&id).cloned().unwrap_or_default();
            if !key.is_empty() {
                if let Some(entry) = self.config.providers.iter_mut().find(|p| p.id == id) {
                    entry.api_key = Some(key);
                    let _ = self.config.save();
                    self.settings.status.insert(id.clone(), "ключ сохранён".into());
                    if self.control.is_none() && !self.session_id.is_empty() {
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
    providers: &[(String, String)],
    selected_provider: &str,
    models: &[(String, String)],
    selected_model: &str,
    no_driver: bool,
    turn_active: bool,
    selection_clicked: &mut Option<(String, String)>,
    send_clicked: &mut bool,
    submitted: &mut bool,
    stop_clicked: &mut bool,
    open_settings: &mut bool,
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
        *submitted = ui
            .textarea(input)
            .placeholder("Сообщение opaline…")
            .multiline(1)
            .max_rows(8)
            .unframed()
            .w_fill()
            .submitted();
        ui.row().w_fill().gap(8).items_center().children(|ui| {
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
            ui.spacer();
            if turn_active {
                if ui.button("Stop").danger().clicked() {
                    *stop_clicked = true;
                }
            }
            *send_clicked = ui.button("Send").primary().clicked();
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
    }
}

pub(crate) fn system_prompt() -> String {
    "You are opaline, an agentic development tool operating in a workspace directory.

Working discipline:
- Prefer tools over guessing: read files before editing them, run tests to verify changes.
- Tool outputs are capped; when you need more of a truncated output use evidence_fetch or evidence_search — do not re-read whole files.
- edit_file requires exact strings: include enough surrounding context for uniqueness.
- Use the shell for builds, tests, git and data processing. Process data with scripts rather than reading large files into your context.
- Be concise in your final answers: report what changed and what you verified."
        .into()
}
