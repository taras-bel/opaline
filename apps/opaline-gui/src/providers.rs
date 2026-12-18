//! Provider and integration browser: connect model providers (and other
//! services) through the server's integration API.
//!
//! The server owns every secret: this module only collects an API key (kept in
//! memory, never persisted), drives OAuth/command attempts, and lists what is
//! connected. Credential *values* returned by the server are deliberately not
//! rendered.

use eframe::egui;
use serde_json::Value;
use std::time::{Duration, Instant};

/// One OAuth attempt the user is going through.
#[derive(Debug, Clone)]
pub struct OauthAttempt {
    pub integration: String,
    pub attempt: String,
    pub url: String,
    pub instructions: String,
    /// An `auto` attempt also accepts the redirect URL pasted from the browser.
    pub paste: bool,
    pub mode: String,
    pub notice: Option<String>,
    /// Redirect URL or code typed by the user.
    pub code: String,
    pub status: String,
    pub message: Option<String>,
    pub last_poll: Instant,
}

/// One command-based login attempt (runs a CLI on the server).
#[derive(Debug, Clone)]
pub struct CommandAttempt {
    pub integration: String,
    pub attempt: String,
    pub status: String,
    pub message: Option<String>,
    pub last_poll: Instant,
}

/// What the browser asks the shell to do.
#[derive(Debug, Clone, PartialEq)]
pub enum ProvidersAction {
    Refresh,
    ConnectKey { integration: String, key: String },
    ConnectExternal { integration: String, method: String },
    StartOauth { integration: String, method: String },
    PollOauth { integration: String, attempt: String },
    CompleteOauth { integration: String, attempt: String, code: Option<String> },
    CancelOauth { integration: String, attempt: String },
    StartCommand { integration: String, method: String },
    PollCommand { integration: String, attempt: String },
    CancelCommand { integration: String, attempt: String },
    Activate(String),
    RemoveCredential(String),
}

/// Poll delay of the OAuth/command attempts.
pub const POLL: Duration = Duration::from_secs(2);

/// One-click filters for the model-provider families (label, search term).
/// The term is matched against integration ids and names.
pub const FAMILIES: [(&str, &str); 12] = [
    ("Kimi", "moonshot"),
    ("GLM", "zai"),
    ("Zhipu", "zhipu"),
    ("DeepSeek", "deepseek"),
    ("MiniMax", "minimax"),
    ("MiMo", "xiaomi"),
    ("Qwen", "alibaba"),
    ("Doubao", "volcengine"),
    ("Tencent", "tencent"),
    ("SiliconFlow", "siliconflow"),
    ("StepFun", "stepfun"),
    ("SenseNova", "sensenova"),
];

#[derive(Debug, Default)]
pub struct ProvidersState {
    pub search: String,
    pub selected: Option<String>,
    /// API key being typed: in memory only, cleared when sent.
    pub key: String,
    pub integrations: Vec<Value>,
    pub credentials: Vec<Value>,
    pub providers: Vec<Value>,
    pub oauth: Option<OauthAttempt>,
    pub command: Option<CommandAttempt>,
    /// Last error or result of an auth flow.
    pub notice: Option<String>,
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

/// Match of an integration against the search text.
pub fn matches(search: &str, name: &str, id: &str) -> bool {
    let needle = search.trim().to_lowercase();
    needle.is_empty()
        || name.to_lowercase().contains(&needle)
        || id.to_lowercase().contains(&needle)
}

/// Auth method types of one integration, in server order.
pub fn method_kinds(info: &Value) -> Vec<String> {
    info.get("methods")
        .and_then(|m| m.as_array())
        .map(|a| a.iter().map(|m| s(m, "type").to_string()).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default()
}

/// One line describing a credential without its secret value.
pub fn credential_line(c: &Value) -> String {
    let label = s(c, "label");
    let label = if label.is_empty() { s(c, "integrationID") } else { label };
    let kind = c.get("value").map(|v| s(v, "type")).unwrap_or("");
    let kind = if kind.is_empty() { "credential" } else { kind };
    let active = c.get("active").and_then(|a| a.as_bool()).unwrap_or(false);
    format!("{label} ({kind}){}", if active { " · active" } else { "" })
}

impl ProvidersState {
    pub fn set_integrations(&mut self, integrations: Vec<Value>, credentials: Vec<Value>, providers: Vec<Value>) {
        self.integrations = integrations;
        self.credentials = credentials;
        self.providers = providers;
    }

    pub fn oauth_started(&mut self, integration: &str, info: &Value) {
        let attempt = s(info, "attemptID").to_string();
        if attempt.is_empty() {
            self.notice = Some(format!("oauth start returned no attempt: {info}"));
            return;
        }
        self.oauth = Some(OauthAttempt {
            integration: integration.to_string(),
            attempt,
            url: s(info, "url").to_string(),
            instructions: s(info, "instructions").to_string(),
            paste: info.get("paste").and_then(|p| p.as_bool()).unwrap_or(false),
            mode: s(info, "mode").to_string(),
            notice: info.get("notice").and_then(|n| n.as_str()).map(String::from),
            code: String::new(),
            status: "pending".into(),
            message: None,
            last_poll: Instant::now(),
        });
    }

    pub fn oauth_status(&mut self, status: &str, message: Option<&str>) {
        if let Some(o) = &mut self.oauth {
            o.status = status.to_string();
            o.message = message.map(String::from);
            o.last_poll = Instant::now();
            if status != "pending" {
                self.notice = Some(format!("oauth {status}{}", message.map(|m| format!(": {m}")).unwrap_or_default()));
            }
        }
    }

    pub fn command_started(&mut self, integration: &str, info: &Value) {
        let attempt = s(info, "attemptID").to_string();
        if attempt.is_empty() {
            self.notice = Some(format!("command start returned no attempt: {info}"));
            return;
        }
        self.command = Some(CommandAttempt {
            integration: integration.to_string(),
            attempt,
            status: "pending".into(),
            message: None,
            last_poll: Instant::now(),
        });
    }

    pub fn command_status(&mut self, status: &str, message: Option<&str>) {
        if let Some(c) = &mut self.command {
            c.status = status.to_string();
            c.message = message.map(String::from);
            c.last_poll = Instant::now();
            if status != "pending" {
                self.notice = Some(format!("login {status}{}", message.map(|m| format!(": {m}")).unwrap_or_default()));
            }
        }
    }

    /// Draw the browser; returns the actions to perform.
    pub fn ui(&mut self, ui: &mut egui::Ui) -> Vec<ProvidersAction> {
        let mut actions = Vec::new();
        ui.horizontal_wrapped(|ui| {
            ui.strong("Providers");
            ui.small(format!(
                "{} integrations · {} credentials · {} providers",
                self.integrations.len(),
                self.credentials.len(),
                self.providers.len()
            ));
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("search by name or id")
                    .desired_width(200.0),
            );
            if ui.button("Refresh").clicked() {
                actions.push(ProvidersAction::Refresh);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.small("families:");
            for (label, term) in FAMILIES {
                let on = self.search == term;
                if ui.selectable_label(on, label).on_hover_text(format!("filter: {term}")).clicked() {
                    // Clicking the active chip clears the filter.
                    self.search = if on { String::new() } else { term.to_string() };
                }
            }
        });
        if let Some(n) = &self.notice {
            ui.small(egui::RichText::new(n).color(crate::app::MUTED));
        }
        ui.separator();
        ui.columns(2, |cols| {
            cols[0].strong("Integrations");
            egui::ScrollArea::vertical()
                .id_salt("providers-list")
                .max_height(380.0)
                .auto_shrink([false, false])
                .show(&mut cols[0], |ui| {
                    for i in &self.integrations {
                        let id = s(i, "id");
                        let name = s(i, "name");
                        if !matches(&self.search, name, id) {
                            continue;
                        }
                        let connected = i
                            .get("connections")
                            .and_then(|c| c.as_array())
                            .map(|a| !a.is_empty())
                            .unwrap_or(false);
                        let kinds = method_kinds(i).join(",");
                        let label = format!(
                            "{}{}   [{kinds}]",
                            name,
                            if connected { "  connected" } else { "" }
                        );
                        if ui
                            .selectable_label(self.selected.as_deref() == Some(id), label)
                            .on_hover_text(id)
                            .clicked()
                        {
                            self.selected = Some(id.to_string());
                        }
                    }
                });

            cols[1].strong("Connection");
            egui::ScrollArea::vertical()
                .id_salt("providers-detail")
                .max_height(380.0)
                .auto_shrink([false, false])
                .show(&mut cols[1], |ui| {
                    let Some(selected) = self.selected.clone() else {
                        ui.small("Pick an integration on the left.");
                        return;
                    };
                    let Some(info) = self.integrations.iter().find(|i| s(i, "id") == selected).cloned() else {
                        ui.small("The integration disappeared; refresh.");
                        return;
                    };
                    ui.heading(s(&info, "name"));
                    ui.monospace(&selected);
                    let methods = info.get("methods").and_then(|m| m.as_array()).cloned().unwrap_or_default();
                    let mut shown_key = false;
                    for m in &methods {
                        match s(m, "type") {
                            "key" => {
                                shown_key = true;
                                ui.horizontal(|ui| {
                                    ui.label("API key");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.key)
                                            .password(true)
                                            .hint_text("API key")
                                            .desired_width(220.0),
                                    );
                                    if ui
                                        .add_enabled(!self.key.trim().is_empty(), egui::Button::new("Connect"))
                                        .clicked()
                                    {
                                        actions.push(ProvidersAction::ConnectKey {
                                            integration: selected.clone(),
                                            key: std::mem::take(&mut self.key),
                                        });
                                    }
                                });
                                if let Some(form) = m.get("form").filter(|f| !f.is_null()) {
                                    ui.small(format!("extra form fields: {form}"));
                                }
                            }
                            "env" => {
                                let names = m
                                    .get("names")
                                    .and_then(|n| n.as_array())
                                    .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
                                    .unwrap_or_default();
                                ui.small(format!("or set the environment variable: {names}"));
                            }
                            "oauth" => {
                                let method = s(m, "id").to_string();
                                let label = s(m, "label");
                                if ui.button(format!("Sign in with OAuth{}", if label.is_empty() { String::new() } else { format!(" ({label})") })).clicked() {
                                    actions.push(ProvidersAction::StartOauth { integration: selected.clone(), method });
                                }
                            }
                            "command" => {
                                let method = s(m, "id").to_string();
                                let label = s(m, "label");
                                if ui.button(format!("Run login command{}", if label.is_empty() { String::new() } else { format!(" ({label})") })).clicked() {
                                    actions.push(ProvidersAction::StartCommand { integration: selected.clone(), method });
                                }
                            }
                            "external" => {
                                let method = s(m, "id").to_string();
                                let label = s(m, "label");
                                if ui.button(format!("Use external credentials{}", if label.is_empty() { String::new() } else { format!(" ({label})") })).clicked() {
                                    actions.push(ProvidersAction::ConnectExternal { integration: selected.clone(), method });
                                }
                            }
                            other => {
                                ui.small(format!("method: {other}"));
                            }
                        }
                    }
                    let _ = shown_key;

                    // ---- OAuth flow ----
                    let mut clear_oauth = false;
                    if let Some(o) = self.oauth.as_mut().filter(|o| o.integration == selected) {
                        ui.separator();
                        ui.strong("OAuth");
                        if !o.instructions.is_empty() {
                            ui.label(&o.instructions);
                        }
                        if !o.url.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.monospace(&o.url);
                                if ui.small_button("Copy").clicked() {
                                    ui.ctx().copy_text(o.url.clone());
                                }
                                if ui.small_button("Open").clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(&o.url));
                                }
                            });
                        }
                        if let Some(n) = &o.notice {
                            ui.small(n);
                        }
                        if o.paste || o.mode == "code" {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut o.code)
                                        .hint_text(if o.paste { "redirect URL from the browser" } else { "code" })
                                        .desired_width(260.0),
                                );
                                if ui.button("Complete").clicked() {
                                    let code = o.code.trim();
                                    actions.push(ProvidersAction::CompleteOauth {
                                        integration: o.integration.clone(),
                                        attempt: o.attempt.clone(),
                                        code: if code.is_empty() { None } else { Some(code.to_string()) },
                                    });
                                }
                            });
                        }
                        ui.horizontal(|ui| {
                            ui.small(format!("status: {}", o.status));
                            if let Some(m) = &o.message {
                                ui.small(m);
                            }
                            if ui.small_button("Cancel").clicked() {
                                actions.push(ProvidersAction::CancelOauth {
                                    integration: o.integration.clone(),
                                    attempt: o.attempt.clone(),
                                });
                                clear_oauth = true;
                            }
                        });
                        if o.status == "pending" && o.last_poll.elapsed() > POLL {
                            o.last_poll = Instant::now();
                            actions.push(ProvidersAction::PollOauth {
                                integration: o.integration.clone(),
                                attempt: o.attempt.clone(),
                            });
                        }
                    }
                    if clear_oauth {
                        self.oauth = None;
                    }

                    // ---- command login ----
                    let mut clear_command = false;
                    if let Some(cmd) = self.command.as_mut().filter(|c| c.integration == selected) {
                        ui.separator();
                        ui.strong("Login command");
                        ui.horizontal(|ui| {
                            ui.small(format!("status: {}", cmd.status));
                            if let Some(m) = &cmd.message {
                                ui.small(m);
                            }
                            if ui.small_button("Cancel").clicked() {
                                actions.push(ProvidersAction::CancelCommand {
                                    integration: cmd.integration.clone(),
                                    attempt: cmd.attempt.clone(),
                                });
                                clear_command = true;
                            }
                        });
                        if cmd.status == "pending" && cmd.last_poll.elapsed() > POLL {
                            cmd.last_poll = Instant::now();
                            actions.push(ProvidersAction::PollCommand {
                                integration: cmd.integration.clone(),
                                attempt: cmd.attempt.clone(),
                            });
                        }
                    }
                    if clear_command {
                        self.command = None;
                    }
                });
        });

        ui.separator();
        ui.strong("Stored credentials");
        let creds = self.credentials.clone();
        if creds.is_empty() {
            ui.small("None yet. Connect an integration above.");
        }
        for c in &creds {
            let id = s(c, "id").to_string();
            ui.horizontal(|ui| {
                ui.label(credential_line(c));
                ui.small(s(c, "integrationID"));
                let active = c.get("active").and_then(|a| a.as_bool()).unwrap_or(false);
                if !active && ui.small_button("Activate").clicked() {
                    actions.push(ProvidersAction::Activate(id.clone()));
                }
                if ui.small_button("Remove").clicked() {
                    actions.push(ProvidersAction::RemoveCredential(id.clone()));
                }
            });
        }

        ui.separator();
        ui.strong("Configured providers");
        egui::ScrollArea::vertical().id_salt("providers-models").max_height(160.0).show(ui, |ui| {
            for p in &self.providers {
                let id = s(p, "id");
                let name = s(p, "name");
                if !matches(&self.search, name, id) {
                    continue;
                }
                ui.horizontal(|ui| {
                    ui.label(if name.is_empty() { id } else { name });
                    ui.small(id);
                    ui.small(s(p, "activation"));
                });
            }
        });
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn search_matches_name_and_id() {
        assert!(matches("", "Anthropic", "anthropic"));
        assert!(matches("anth", "Anthropic", "anthropic"));
        assert!(matches("ANTH", "Anthropic", "anthropic"));
        assert!(matches("opena", "OpenAI", "openai"));
        assert!(!matches("zzz", "Anthropic", "anthropic"));
    }

    #[test]
    fn family_presets_are_lowercase_terms() {
        for (label, term) in FAMILIES {
            assert!(!label.is_empty());
            assert_eq!(term, term.to_lowercase());
            assert!(!term.contains(' '));
        }
        // The terms hit the families they name.
        assert!(matches("moonshot", "Moonshot AI", "moonshotai"));
        assert!(matches("zai", "Z.AI", "zai"));
        assert!(matches("xiaomi", "Xiaomi", "xiaomi-token-plan-cn"));
        assert!(matches("alibaba", "Alibaba (China)", "alibaba-cn"));
    }

    #[test]
    fn method_kinds_reads_all_methods() {
        let info = json!({"methods": [{"type": "key"}, {"type": "env", "names": ["X"]}, {"type": "oauth", "id": "m"}]});
        assert_eq!(method_kinds(&info), vec!["key", "env", "oauth"]);
        assert!(method_kinds(&json!({})).is_empty());
    }

    #[test]
    fn credential_line_never_shows_the_secret() {
        let c = json!({"id": "cred_1", "integrationID": "anthropic", "label": "work",
                       "active": true, "value": {"type": "key", "key": "sk-super-secret"}});
        let line = credential_line(&c);
        assert!(line.contains("work") && line.contains("key") && line.contains("active"));
        assert!(!line.contains("sk-super-secret"), "{line}");
        let c = json!({"id": "cred_2", "integrationID": "openai", "value": {"type": "oauth"}});
        assert_eq!(credential_line(&c), "openai (oauth)");
    }

    #[test]
    fn oauth_lifecycle_keeps_the_attempt_until_done() {
        let mut st = ProvidersState::default();
        st.oauth_started("anthropic", &json!({"attemptID": "con_1", "url": "https://x", "instructions": "sign in", "mode": "auto", "paste": true}));
        let o = st.oauth.as_ref().unwrap();
        assert_eq!(o.attempt, "con_1");
        assert!(o.paste);
        st.oauth_status("pending", None);
        assert_eq!(st.oauth.as_ref().unwrap().status, "pending");
        st.oauth_status("complete", None);
        assert_eq!(st.oauth.as_ref().unwrap().status, "complete");
        assert!(st.notice.as_deref().unwrap_or("").contains("complete"));
        // A start without an attempt id is reported, not stored.
        st.oauth = None;
        st.oauth_started("x", &json!({}));
        assert!(st.oauth.is_none());
        assert!(st.notice.as_deref().unwrap_or("").contains("no attempt"));
    }

    #[test]
    fn command_lifecycle() {
        let mut st = ProvidersState::default();
        st.command_started("openai", &json!({"attemptID": "con_2"}));
        assert_eq!(st.command.as_ref().unwrap().status, "pending");
        st.command_status("failed", Some("bad code"));
        let c = st.command.as_ref().unwrap();
        assert_eq!(c.status, "failed");
        assert_eq!(c.message.as_deref(), Some("bad code"));
    }
}
