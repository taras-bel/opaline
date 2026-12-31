//! Provider and model management: the settings dialog.
//!
//! The product is multi-provider by definition — OpenAI-compatible covers
//! most vendors, Anthropic and Gemini have their own wires. The user must
//! never edit a config file or an environment variable to use the app:
//! providers are added, keyed, tested and listed right here.

use cpui::Ui;
use opaline_core::config::{OpalineConfig, ProviderEntry, ProviderKind};
use opaline_core::subscriptions::{HarnessSurfaces, ProviderPreset};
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
    /// Local inference servers discovered on this machine — free models
    /// the user can add in one click instead of knowing ports by heart.
    pub local_candidates: Vec<LocalCandidate>,
    /// The probe runs once per dialog opening; probing again is a click.
    pub probe_done: bool,
    pub probing: bool,
    /// Detected subscription harnesses, cached after the first scan —
    /// detection probes the filesystem and must never run per frame.
    /// Tests inject the rows because the host machine's installs are not
    /// snapshot-stable data.
    pub subscriptions: Option<Vec<HarnessSurfaces>>,
    /// Set by the preset action; the next declaration scrolls the existing
    /// add-provider form into view instead of opening a parallel one.
    pub scroll_form_pending: bool,
    /// The devin key being typed in the subscriptions row — one cog_ token
    /// feeds BOTH surfaces (windsurf swe models + the devin mcp server), so
    /// the row writes both rather than making the user understand that.
    pub devin_key: String,
    /// Whether ~/.opaline/mcp.json carries the devin server — filesystem
    /// truth cached once per dialog opening, never read per frame.
    pub devin_mcp_mounted: Option<bool>,
    /// The mcp-setup scan: catalog entries evaluated against this
    /// machine, delivered once per scan over the wake channel. None
    /// means the scan has not completed — in tests it never starts,
    /// which keeps snapshots host-independent by construction.
    pub mcp_scan: Option<Vec<(&'static opaline_tools::mcp_setup::CatalogEntry, opaline_tools::mcp_setup::OfferState)>>,
    pub mcp_scanning: bool,
    /// Context weight of the currently warm MCP mount (O6-04), refreshed
    /// by the wiring while this dialog is open — never read per frame
    /// here. None means the pool is cold (servers not yet connected in
    /// the active workspace) and the surface says exactly that.
    pub mcp_weight: Option<(Vec<opaline_tools::mcp_client::ServerWeight>, usize)>,
    /// O5-02 budget inputs — raw text because empty means "unbudgeted"
    /// and a numeric widget cannot say that. Prefilled on dialog open.
    pub budget_tokens_input: String,
    pub budget_wall_input: String,
}

/// A local OpenAI-compatible server found alive on a well-known port:
/// Docker Model Runner, Ollama, llama-server, LM Studio. Inference on
/// these costs the user nothing — discovery is what makes them visible.
#[derive(Debug, Clone)]
pub struct LocalCandidate {
    /// Suggested provider id in the config: "dmr", "ollama".
    pub id: String,
    pub title: String,
    pub base_url: String,
    pub models: Vec<String>,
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
            local_candidates: Vec::new(),
            probe_done: false,
            probing: false,
            subscriptions: None,
            scroll_form_pending: false,
            devin_key: String::new(),
            devin_mcp_mounted: None,
            mcp_scan: None,
            mcp_scanning: false,
            mcp_weight: None,
            budget_tokens_input: String::new(),
            budget_wall_input: String::new(),
        }
    }
}

/// Async outcomes of ping/fetch work, back over the wake channel.
pub enum SettingsEvent {
    PingResult { provider_id: String, outcome: Result<usize, String> },
    Models { provider_id: String, outcome: Result<Vec<String>, String> },
    Probe { outcome: Vec<LocalCandidate> },
    McpScan {
        outcome: Vec<(&'static opaline_tools::mcp_setup::CatalogEntry, opaline_tools::mcp_setup::OfferState)>,
    },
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
    pub add_local: Option<usize>,
    pub reprobe: bool,
    /// A subscription preset whose values go into the existing add form —
    /// the action never writes a provider entry itself.
    pub prefill_provider: Option<&'static ProviderPreset>,
    pub close: bool,
    /// "system" | "light" | "dark" — the appearance picker's choice.
    pub appearance: Option<&'static str>,
    /// The devin row's key save — writes both the windsurf provider entry
    /// and the mcp.json server in one action.
    pub save_devin_key: bool,
    /// Install one mcp-setup catalog entry by id — the per-server
    /// opt-in click that is the entire consent model of the feature.
    pub install_mcp: Option<&'static str>,
    pub rescan_mcp: bool,
    /// O5-02: write the subagent/ward budget inputs into the user config.
    pub save_subagent_budget: bool,
}

impl Intents {
    fn new() -> Self {
        Intents {
            add: false,
            delete: None,
            ping: None,
            fetch_models: None,
            save_key: None,
            add_local: None,
            reprobe: false,
            prefill_provider: None,
            close: false,
            appearance: None,
            save_devin_key: false,
            install_mcp: None,
            rescan_mcp: false,
            save_subagent_budget: false,
        }
    }
}

pub fn render_dialog(
    ui: &mut Ui<'_>,
    config: &OpalineConfig,
    state: &mut SettingsState,
) -> Intents {
    let mut intents = Intents::new();
    let tk = crate::theme::tokens(ui);
    let t = ui.theme();
    ui.dialog(DIALOG_KEY).title("Настройки").children(|ui| {
        let (_, settings_scroll) = ui.scroll().w_fill().h(460).children_with_response(|ui| {
            ui.column().w_fill().gap(10).pr(6).children(|ui| {
                // ── Appearance ──
                crate::widgets::section_label(ui, "Оформление");
                let mut appearance = match config.appearance.as_str() {
                    "light" => "light",
                    "dark" => "dark",
                    _ => "system",
                };
                let changed = ui.segmented(&mut appearance).w_fill().aria_label("Тема").children(|g| {
                    g.item("system", "Как в системе").icon(cpui::IconName::Monitor);
                    g.item("light", "Светлая").icon(cpui::IconName::Sun);
                    g.item("dark", "Тёмная").icon(cpui::IconName::Moon);
                });
                if changed {
                    intents.appearance = Some(appearance);
                }

                // ── Subscriptions ──
                // Detection is the mentor scan plus fixed-install probes:
                // cheap, but filesystem IO all the same. Cache it exactly
                // like the mentor picker does — never per frame.
                crate::widgets::section_label(ui, "Подписки");
                {
                    let subscriptions = state
                        .subscriptions
                        .get_or_insert_with(opaline_core::subscriptions::detect_subscriptions);
                    if subscriptions.is_empty() {
                        ui.text("CLI-агенты не найдены. Установленные claude, codex, qwen, zcode и другие появятся здесь автоматически.")
                            .text_size(12)
                            .text_color(tk.faint)
                            .line_height(18);
                    }
                    for harness in subscriptions.iter() {
                        render_subscription_row(ui, harness, config, &mut intents);
                    }
                }

                // ── Devin: one cog_ token, two surfaces ──
                // The windsurf provider (swe models) and the devin MCP
                // server share the same personal access token. The row
                // exists whether or not anything is configured yet —
                // unlike harness rows, there is nothing to detect: the
                // subscription is the account, not an install.
                {
                    let mcp_mounted = *state
                        .devin_mcp_mounted
                        .get_or_insert_with(|| opaline_tools::mcp_client::user_mcp_server_spec("devin").is_some());
                    let swe_configured = config.providers.iter().any(|p| p.kind == ProviderKind::Windsurf);
                    ui.row()
                        .w_fill()
                        .p(10)
                        .gap(10)
                        .items_center()
                        .rounded(10)
                        .border(1, t.border)
                        .children(|ui| {
                            ui.icon(cpui::IconName::Zap).size(16).text_color(tk.accent);
                            ui.column().w_fill().gap(2).children(|ui| {
                                ui.text("Devin — swe-модели + облачные сессии").text_sm().font_semibold();
                                ui.text("один cog_ ключ открывает и провайдера windsurf (swe-2.1 бесплатно), и mcp-инструменты devin. Минтится в Devin → Settings → Devin API.")
                                    .text_size(12)
                                    .text_color(tk.faint)
                                    .line_height(16);
                            });
                            if swe_configured {
                                crate::widgets::icon_chip(ui, cpui::IconName::Check, "swe", Some(tk.success));
                            }
                            if mcp_mounted {
                                crate::widgets::icon_chip(ui, cpui::IconName::Check, "mcp", Some(tk.success));
                            }
                        });
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        ui.text_input(&mut state.devin_key).w_fill().placeholder("cog_ ключ — пишется в оба места разом…").password();
                        if ui.button("сохранить").small().primary().clicked() {
                            intents.save_devin_key = true;
                        }
                    });
                    if let Some(status) = state.status.get("devin") {
                        ui.text(status).text_size(12).text_color(tk.warning);
                    }
                }

                // ── MCP servers for this machine ──
                // The mcp-setup scan: curated offers evaluated against
                // what the probes found. Consent is per-server by click
                // — silent installation would contradict the trust
                // model the mount layer enforces. Text stays honest
                // about overlap and risk; that is the feature.
                ui.row().w_fill().items_center().children(|ui| {
                    crate::widgets::section_label(ui, "MCP-серверы");
                    if ui.button("Сканировать").icon(cpui::IconName::Refresh).small().ghost().clicked() {
                        intents.rescan_mcp = true;
                    }
                });
                if state.mcp_scanning {
                    ui.row().gap(8).items_center().children(|ui| {
                        ui.spinner().size(13);
                        ui.text("сканирую окружение…").text_size(12).text_color(tk.faint);
                    });
                } else if let Some(offers) = &state.mcp_scan {
                    if offers.is_empty() {
                        ui.text("Каталог пуст или всё уже установлено.")
                            .text_size(12)
                            .text_color(tk.faint);
                    }
                    for (entry, offer_state) in offers.iter() {
                        ui.row()
                            .w_fill()
                            .p(10)
                            .gap(10)
                            .items_start()
                            .rounded(10)
                            .border(1, t.border)
                            .children(|ui| {
                                ui.icon(cpui::IconName::Plug).size(16).text_color(tk.accent);
                                ui.column().w_fill().gap(3).children(|ui| {
                                    ui.text(entry.title).text_sm().font_semibold();
                                    ui.text(entry.capabilities)
                                        .text_size(12)
                                        .text_color(tk.faint)
                                        .line_height(16);
                                    ui.text(format!("Риски: {}", entry.consent_note))
                                        .text_size(12)
                                        .text_color(tk.warning)
                                        .line_height(16);
                                    match offer_state {
                                        opaline_tools::mcp_setup::OfferState::Blocked(reason) => {
                                            ui.text(format!("недоступно: {reason}"))
                                                .text_size(12)
                                                .text_color(tk.faint)
                                                .line_height(16);
                                        }
                                        _ => {}
                                    }
                                    if let Some(status) = state.status.get(&format!("mcp:{}", entry.id)) {
                                        ui.text(status).text_size(12).text_color(tk.warning);
                                    }
                                });
                                match offer_state {
                                    opaline_tools::mcp_setup::OfferState::Ready => {
                                        if ui.button("установить").small().primary().clicked() {
                                            intents.install_mcp = Some(entry.id);
                                        }
                                    }
                                    opaline_tools::mcp_setup::OfferState::AlreadyConfigured => {
                                        crate::widgets::icon_chip(ui, cpui::IconName::Check, "установлено", Some(tk.success));
                                    }
                                    opaline_tools::mcp_setup::OfferState::Blocked(_) => {}
                                }
                            });
                    }
                } else {
                    ui.text("Сканирование ещё не запускалось — откроется автоматически или по кнопке.")
                        .text_size(12)
                        .text_color(tk.faint)
                        .line_height(16);
                }

                // ── MCP context weight (O6-04) ──
                // The honest number: what every mounted server costs on
                // EVERY turn. Crude by design (chars/4) — it exists to
                // warn, not to bill. Cold pool is stated as cold pool,
                // never as zero.
                match &state.mcp_weight {
                    Some((weights, total)) if !weights.is_empty() => {
                        ui.column()
                            .w_fill()
                            .p(10)
                            .gap(6)
                            .rounded(10)
                            .border(1, t.border)
                            .children(|ui| {
                                let over_warn = *total >= opaline_tools::mcp_client::CONTEXT_WEIGHT_WARN_TOKENS;
                                let color = if over_warn { tk.warning } else { tk.faint };
                                ui.text(format!(
                                    "Вес контекста: ~{total} токенов инструментов MCP — на каждом ходу каждой сессии",
                                ))
                                .text_size(12)
                                .font_semibold()
                                .text_color(color)
                                .line_height(16);
                                for w in weights {
                                    ui.text(format!("{} — {} инструментов, ~{} токенов", w.server, w.tools, w.tokens))
                                        .text_size(12)
                                        .text_color(tk.faint)
                                        .line_height(15);
                                }
                                if over_warn {
                                    ui.text("Много. Обрежьте список в .opaline/mcp.json: tools — разрешённые (префикс с *), exclude_tools — исключения, они сильнее.")
                                        .text_size(12)
                                        .text_color(tk.warning)
                                        .line_height(16);
                                }
                            });
                    }
                    _ => {
                        ui.text("Вес контекста MCP появится после первого подключения серверов в этом workspace — считается по живому маунту, не по конфигу.")
                            .text_size(12)
                            .text_color(tk.faint)
                            .line_height(16);
                    }
                }

                // ── Subagent budgets (O5-02) ──
                crate::widgets::section_label(ui, "Субагенты и ward — бюджеты");
                ui.column()
                    .w_fill()
                    .p(12)
                    .gap(8)
                    .rounded(10)
                    .bg(t.surface)
                    .border(1, t.border)
                    .children(|ui| {
                        ui.text("Жёсткий потолок на одно делегирование (task/ward): суммарные токены и секунды. Пусто — без лимита. Сработавший бюджет честно помечает отчёт как PARTIAL, а не выдаёт урезанный прогон за успех.")
                            .text_size(12)
                            .text_color(tk.faint)
                            .line_height(17);
                        ui.field("максимум токенов суммарно — например 250000").children(|ui| {
                            ui.text_input(&mut state.budget_tokens_input).w_fill().placeholder("пусто — без лимита…");
                        });
                        ui.field("максимум секунд — например 1800").children(|ui| {
                            ui.text_input(&mut state.budget_wall_input).w_fill().placeholder("пусто — без лимита…");
                        });
                        if let Some(status) = state.status.get("subagent_budget") {
                            ui.text(status).text_size(12).text_color(tk.warning);
                        }
                        ui.row().w_fill().children(|ui| {
                            ui.spacer();
                            if ui.button("Сохранить").small().primary().clicked() {
                                intents.save_subagent_budget = true;
                            }
                        });
                    });

                // ── Providers ──
                crate::widgets::section_label(ui, "Провайдеры");
                if config.providers.is_empty() {
                    ui.text("Провайдеров пока нет. Найдите локальные ниже или добавьте свой: тип openai-compatible подходит Moonshot, OpenRouter, DeepSeek, Mistral, xAI, Ollama, LM Studio, llama-server.")
                        .text_size(12)
                        .text_color(tk.faint)
                        .line_height(18);
                }
                for provider in &config.providers {
                    render_provider_row(ui, provider, state, &mut intents);
                }

                // ── Local free inference ──
                // Servers discovered on this machine. Inference on these
                // costs nothing — the user should never need to know ports.
                ui.row().w_fill().items_center().children(|ui| {
                    crate::widgets::section_label(ui, "Локальные — бесплатно");
                    if ui.button("Сканировать").icon(cpui::IconName::Refresh).small().ghost().clicked() {
                        intents.reprobe = true;
                    }
                });
                if state.probing {
                    ui.row().gap(8).items_center().children(|ui| {
                        ui.spinner().size(13);
                        ui.text("сканирую порты…").text_size(12).text_color(tk.faint);
                    });
                } else if state.probe_done && state.local_candidates.is_empty() {
                    ui.text("Ничего не найдено. Docker Model Runner, Ollama, llama-server, LM Studio и TensorHive появляются здесь, когда запущены — ни портов, ни id моделей знать не нужно.")
                        .text_size(12)
                        .text_color(tk.faint)
                        .line_height(18);
                }
                for (idx, cand) in state.local_candidates.iter().enumerate() {
                    let already = config.providers.iter().any(|p| p.base_url == cand.base_url);
                    ui.row()
                        .w_fill()
                        .p(10)
                        .gap(10)
                        .items_center()
                        .rounded(10)
                        .border(1, t.border)
                        .children(|ui| {
                            ui.icon(cpui::IconName::Cpu).size(16).text_color(tk.success);
                            ui.column().w_fill().gap(2).children(|ui| {
                                ui.text(&cand.title).text_sm().font_medium();
                                ui.text(format!("{} · моделей: {}", cand.base_url, cand.models.len()))
                                    .text_size(12)
                                    .text_color(tk.faint)
                                    .truncate();
                            });
                            if already {
                                crate::widgets::icon_chip(ui, cpui::IconName::Check, "добавлен", Some(tk.success));
                            } else if ui.button("добавить").small().primary().clicked() {
                                intents.add_local = Some(idx);
                            }
                        });
                }

                // ── Add form ──
                crate::widgets::section_label(ui, "Добавить провайдера");
                ui.column()
                    .w_fill()
                    .p(12)
                    .gap(8)
                    .rounded(10)
                    .bg(t.surface)
                    .border(1, t.border)
                    .children(|ui| {
                        ui.field("id — например moonshot").children(|ui| {
                            ui.text_input(&mut state.form_id).w_fill();
                        });
                        let kinds = [
                            (ProviderKind::OpenAiCompatible, "openai-compatible"),
                            (ProviderKind::Anthropic, "anthropic"),
                            (ProviderKind::Gemini, "gemini"),
                            (ProviderKind::Windsurf, "windsurf — swe (devin token)"),
                            (ProviderKind::OpenCode, "opencode — go subscription"),
                        ];
                        ui.field("тип").children(|ui| {
                            ui.select(&mut state.form_kind, &kinds).w_fill();
                        });
                        ui.field("base url — https://api.moonshot.ai/v1").children(|ui| {
                            ui.text_input(&mut state.form_url).w_fill();
                        });
                        ui.field("api ключ").children(|ui| {
                            ui.text_input(&mut state.form_key).w_fill().password();
                        });
                        if let Some(status) = state.status.get("form") {
                            ui.text(status).text_size(12).text_color(tk.warning);
                        }
                        ui.row().w_fill().children(|ui| {
                            ui.spacer();
                            if ui.button("Добавить").icon(cpui::IconName::Plus).primary().clicked() {
                                intents.add = true;
                            }
                        });
                    });
            });
        });
        if state.scroll_form_pending {
            ui.scroll_to_end(&settings_scroll);
            state.scroll_form_pending = false;
        }
        ui.row().w_fill().pt(10).children(|ui| {
            ui.spacer();
            if ui.button("Закрыть").outline().clicked() {
                intents.close = true;
            }
        });
    });
    intents
}

fn render_subscription_row(
    ui: &mut Ui<'_>,
    harness: &HarnessSurfaces,
    config: &OpalineConfig,
    intents: &mut Intents,
) {
    let tk = crate::theme::tokens(ui);
    let t = ui.theme();
    ui.column()
        .w_fill()
        .p(10)
        .gap(7)
        .rounded(10)
        .bg(t.surface)
        .border(1, t.border)
        .children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.icon(cpui::IconName::CreditCard).size(15).text_color(tk.accent);
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text(harness.label.as_str()).text_sm().font_semibold().truncate();
                    ui.text(catalog_summary(&harness.models)).text_size(12).text_color(tk.faint).truncate();
                });
                if harness.mentor {
                    crate::widgets::icon_chip(ui, cpui::IconName::Check, "ментор", Some(tk.success));
                }
                // Honest sign-in grading (O4-05): "credential file present"
                // is evidence, "unknown" is never an accusation — keychain
                // and env-var sign-ins are invisible to a file probe.
                match harness.auth {
                    opaline_core::subscriptions::AuthStatus::Authenticated => {
                        crate::widgets::icon_chip(ui, cpui::IconName::Check, "вход выполнен", Some(tk.success));
                    }
                    opaline_core::subscriptions::AuthStatus::Unknown => {
                        crate::widgets::icon_chip(ui, cpui::IconName::Info, "вход неизвестен", None);
                    }
                }
            });
            if let Some(preset) = harness.provider_preset {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(preset.label).text_size(12).text_color(tk.faint).truncate();
                    ui.spacer();
                    if config.providers.iter().any(|p| p.id == preset.id) {
                        crate::widgets::icon_chip(ui, cpui::IconName::Check, "провайдер добавлен", Some(tk.success));
                    } else if ui.button("добавить провайдера z.ai").icon(cpui::IconName::Plus).small().primary().clicked() {
                        intents.prefill_provider = Some(preset);
                    }
                });
            }
        });
}

/// Catalogs are advisory data: show enough examples to recognize the
/// family and keep the count honest, instead of dumping a drifting vendor
/// list into a settings row.
fn catalog_summary(models: &[String]) -> String {
    if models.is_empty() {
        return "модели: каталог не задан".into();
    }
    let shown = models
        .iter()
        .take(2)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let rest = models.len().saturating_sub(2);
    if rest == 0 {
        format!("модели: {shown}")
    } else {
        format!("модели: {shown} · ещё {rest}")
    }
}

fn render_provider_row(
    ui: &mut Ui<'_>,
    provider: &ProviderEntry,
    state: &mut SettingsState,
    intents: &mut Intents,
) {
    let tk = crate::theme::tokens(ui);
    let t = ui.theme();
    ui.column()
        .w_fill()
        .p(12)
        .gap(8)
        .rounded(10)
        .bg(t.surface)
        .border(1, t.border)
        .children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.icon(cpui::IconName::Plug).size(15).text_color(tk.accent);
                ui.text(provider.id.as_str()).text_sm().font_semibold();
                crate::widgets::chip(ui, kind_name(provider.kind), None);
                ui.spacer();
                if provider.api_key.is_some() {
                    crate::widgets::icon_chip(ui, cpui::IconName::Key, "ключ задан", Some(tk.success));
                } else {
                    crate::widgets::icon_chip(ui, cpui::IconName::Key, "без ключа", None);
                }
            });
            ui.text(&provider.base_url).mono().text_size(12).text_color(tk.faint).truncate();
            ui.text(format!("моделей: {}", provider.models.len())).text_size(12).text_color(tk.faint);
            if let Some(status) = state.status.get(&provider.id) {
                ui.text(status).text_size(12).text_color(t.muted_foreground);
            }
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                if ui.button("проверить").icon(cpui::IconName::Zap).small().outline().clicked() {
                    intents.ping = Some(provider.id.clone());
                }
                if ui.button("загрузить модели").icon(cpui::IconName::Download).small().outline().clicked() {
                    intents.fetch_models = Some(provider.id.clone());
                }
                ui.spacer();
                if ui.button("удалить").icon(cpui::IconName::Trash).small().ghost().clicked() {
                    intents.delete = Some(provider.id.clone());
                }
            });
            // Key replacement — the common operation after expiry.
            let key_entry = state.edit_keys.entry(provider.id.clone()).or_default();
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text_input(key_entry).w_fill().placeholder("заменить ключ…").password();
                if ui.button("сохранить ключ").small().clicked() {
                    intents.save_key = Some(provider.id.clone());
                }
            });
        });
}

pub fn kind_name(kind: ProviderKind) -> &'static str {
    // One source of truth: the enum's own wire key in opaline-core. This
    // used to be a parallel match — exactly the duplication that lets a
    // new kind compile here and silently not dispatch at runtime.
    kind.wire_key()
}

pub fn kind_wire_name(kind: ProviderKind) -> &'static str {
    // The wire identifier the providers registry understands.
    kind_name(kind)
}
