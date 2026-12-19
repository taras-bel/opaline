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
        let no_driver = self.control.is_none();
        let empty_chat = self.items.is_empty() && !self.turn_active;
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
                        let label = if session.id == current {
                            format!("● {label}")
                        } else {
                            label
                        };
                        if ui.button(label).w_fill().ghost().clicked() {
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
                            ui.title("opaline");
                            ui.text("агентная разработка: провайдеры и модели — ваши, сессии и память — локальные")
                                .muted();
                            ui.column().w_fill().max_w(720).pt(12).children(|ui| {
                                input_card(
                                    ui,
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
            .w_fill()
            .submitted();
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            if !providers.is_empty() {
                let mut current_provider = selected_provider.to_string();
                let before = current_provider.clone();
                ui.select(&mut current_provider, providers);
                if current_provider != before {
                    if let Some(model) = models.first() {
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

