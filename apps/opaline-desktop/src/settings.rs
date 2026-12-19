//! Provider and model management: the settings dialog.
//!
//! The product is multi-provider by definition — OpenAI-compatible covers
//! most vendors, Anthropic and Gemini have their own wires. The user must
//! never edit a config file or an environment variable to use the app:
//! providers are added, keyed, tested and listed right here.

use cpui::Ui;
use opaline_core::config::{OpalineConfig, ProviderEntry, ProviderKind};
use std::collections::HashMap;

pub struct SettingsState {
    pub form_id: String,
    pub form_kind: ProviderKind,
    pub form_url: String,
    pub form_key: String,
    /// Per-provider status lines: ping and fetch outcomes, errors verbatim.
    pub status: HashMap<String, String>,
    /// The key being replaced on an existing provider, per provider id.
    pub edit_keys: HashMap<String, String>,
}

impl SettingsState {
    pub fn new() -> Self {
        SettingsState {
            form_id: String::new(),
            form_kind: ProviderKind::OpenAiCompatible,
            form_url: String::new(),
            form_key: String::new(),
            status: HashMap::new(),
            edit_keys: HashMap::new(),
        }
    }
}

/// Async outcomes of ping/fetch work, back over the wake channel.
pub enum SettingsEvent {
    PingResult { provider_id: String, outcome: Result<usize, String> },
    Models { provider_id: String, outcome: Result<Vec<String>, String> },
}

pub const DIALOG_KEY: &str = "settings";

/// One row per configured provider, then the add form. Everything the
/// dialog mutates goes through the intent bag the caller applies after the
/// declarations — borrows inside immediate-mode closures stay shallow.
pub struct Intents {
    pub add: bool,
    pub delete: Option<String>,
    pub ping: Option<String>,
    pub fetch_models: Option<String>,
    pub save_key: Option<String>,
    pub close: bool,
}

impl Intents {
    fn new() -> Self {
        Intents { add: false, delete: None, ping: None, fetch_models: None, save_key: None, close: false }
    }
}

pub fn render_dialog(
    ui: &mut Ui<'_>,
    config: &OpalineConfig,
    state: &mut SettingsState,
) -> Intents {
    let mut intents = Intents::new();
    ui.dialog(DIALOG_KEY).title("Провайдеры и модели").children(|ui| {
        ui.scroll().w(560).h(420).children(|ui| {
            if config.providers.is_empty() {
                ui.text("Провайдеров пока нет. Добавьте первого ниже: для большинства вендоров \
                         подходит тип openai-compatible — Moonshot, OpenRouter, DeepSeek, Mistral, \
                         xAI, Ollama, LM Studio, llama-server.")
                    .text_sm()
                    .muted();
            }
            for provider in &config.providers {
                render_provider_row(ui, provider, state, &mut intents);
                ui.separator();
            }

            ui.text("Добавить провайдера").text_sm();
            ui.column().w_fill().gap(6).children(|ui| {
                ui.field("id — например moonshot").children(|ui| {
                    ui.text_input(&mut state.form_id).w_fill();
                });
                let kinds = [
                    (ProviderKind::OpenAiCompatible, "openai-compatible"),
                    (ProviderKind::Anthropic, "anthropic"),
                    (ProviderKind::Gemini, "gemini"),
                ];
                ui.field("тип").children(|ui| {
                    ui.select(&mut state.form_kind, &kinds);
                });
                ui.field("base url — https://api.moonshot.ai/v1").children(|ui| {
                    ui.text_input(&mut state.form_url).w_fill();
                });
                ui.field("api ключ").children(|ui| {
                    ui.text_input(&mut state.form_key).w_fill().password();
                });
                if ui.button("Добавить").primary().clicked() {
                    intents.add = true;
                }
            });
        });
        ui.row().gap(8).children(|ui| {
            if ui.button("Закрыть").clicked() {
                intents.close = true;
            }
        });
    });
    intents
}

fn render_provider_row(
    ui: &mut Ui<'_>,
    provider: &ProviderEntry,
    state: &mut SettingsState,
    intents: &mut Intents,
) {
    ui.column().w_fill().gap(4).p(6).children(|ui| {
        ui.row().gap(8).children(|ui| {
            ui.rich_text::<()>(|t| {
                t.bold(provider.id.as_str());
            });
            ui.text(kind_name(provider.kind)).muted().text_sm();
            if provider.api_key.is_some() {
                ui.text("ключ задан").muted().text_sm();
            } else {
                ui.text("ключа нет").text_sm();
            }
        });
        ui.text(&provider.base_url).muted().text_sm();
        ui.text(format_args!("моделей: {}", provider.models.len())).muted().text_sm();
        if let Some(status) = state.status.get(&provider.id) {
            ui.text(status).text_sm();
        }
        ui.row().gap(8).children(|ui| {
            if ui.button("проверить").clicked() {
                intents.ping = Some(provider.id.clone());
            }
            if ui.button("загрузить модели").clicked() {
                intents.fetch_models = Some(provider.id.clone());
            }
            if ui.button("удалить").danger().clicked() {
                intents.delete = Some(provider.id.clone());
            }
        });
        // Key replacement — the common operation after expiry.
        let key_entry = state.edit_keys.entry(provider.id.clone()).or_default();
        ui.row().gap(8).children(|ui| {
            ui.text_input(key_entry).placeholder("заменить ключ…").password();
            if ui.button("сохранить ключ").clicked() {
                intents.save_key = Some(provider.id.clone());
            }
        });
    });
}

pub fn kind_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAiCompatible => "openai-compatible",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
    }
}

pub fn kind_wire_name(kind: ProviderKind) -> &'static str {
    // The wire identifier the providers registry understands.
    kind_name(kind)
}
