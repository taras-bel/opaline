//! The design view — the workspace as a design workspace, after
//! OpenDesign's layout grammar: the PREVIEW is the main surface (a real
//! screenshot of the running site at a chosen device width), the design
//! system and its checks sit beside it, quick actions fire the chat, and
//! the conversation docks right. There is no file tree here on purpose —
//! the code surface is the agent's job and RSCode's handoff; this view is
//! the result, the verdict, and the next instruction.

use crate::app::OpalineApp;
use crate::shell::Intents;
use crate::theme::tokens;
use crate::widgets::{self, section_label};
use cpui::{IconName, Ui};
use opaline_design::stack::API_PORT;
use opaline_studio::project::{ProjectKind, StudioProject};

/// The viewport widths the preview switcher offers — phone, tablet,
/// desktop. 390 is the craft floor's contract; 1280 is the workbench.
pub const VIEWPORTS: [u32; 3] = [390, 768, 1280];

pub fn design_view(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let root = app.workspace_path.clone();
    // The system switcher reads the catalog — loaded once, like the hub.
    if !app.studio_state.loaded {
        let ws_root = app.wiring.as_ref().map(|w| w.workspaces_root.clone());
        app.studio_state.load(ws_root.as_deref());
    }
    let project = StudioProject::open(&root).ok();
    let tk = tokens(ui);
    let t = ui.theme();

    ui.row().w_fill().h_fill().children(|ui| {
        // ── Left: the project's state and its verdict ──
        ui.column().w(300).h_fill().bg(tk.sidebar).children(|ui| {
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().p(12).gap(4).children(|ui| {
                    match &project {
                        Some(p) if matches!(p.manifest.kind, ProjectKind::DesignPrototype | ProjectKind::DesignSystem) => {
                            project_panel(ui, app, it, p);
                        }
                        _ => {
                            section_label(ui, "Дизайн");
                            card(ui, |ui| {
                                ui.text("Здесь нет студийного проекта")
                                    .text_sm()
                                    .font_semibold();
                                ui.text(
                                    "Режим дизайна работает на студийном workspace — создайте проект в Студиях, и здесь появятся превью, проверки и система.",
                                )
                                .text_size(12)
                                .text_color(tk.faint)
                                .line_height(18);
                                if ui.button("Открыть Студии").icon(IconName::Palette).small().primary().clicked() {
                                    it.studio_page = Some(crate::studio_view::StudioPage::Hub);
                                }
                            });
                        }
                    }
                });
            });
        });

        ui.column().w(1).h_fill().bg(t.border).children(|_| {});

        // ── Center: the preview canvas ──
        ui.column().w_fill().h_fill().bg(t.background).children(|ui| {
            match &project {
                Some(p) if matches!(p.manifest.kind, ProjectKind::DesignPrototype | ProjectKind::DesignSystem) => {
                    preview_panel(ui, app, it, p);
                }
                _ => {
                    ui.column().w_fill().h_fill().justify_center().items_center().children(|ui| {
                        ui.icon(IconName::Palette).size(28).text_color(tk.faint);
                        ui.text("Нечего показывать — проект не выбран").text_color(tk.faint);
                    });
                }
            }
        });

        // ── Right: the conversation, docked ──
        ui.column().w(400).h_fill().children(|ui| {
            crate::shell::conversation(ui, app, it);
        });
    });
}

fn card<R>(ui: &mut Ui<'_>, f: impl FnOnce(&mut Ui<'_>) -> R) -> R {
    let t = ui.theme();
    ui.column().w_fill().p(12).gap(10).rounded(10).bg(t.surface).border(1, t.border).children(f)
}

/// The left panel: stack (chips or the picker before scaffolding), the
/// design system with a one-click switch, checks, quick actions.
fn project_panel(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents, project: &StudioProject) {
    let tk = tokens(ui);
    let root = project.root.clone();
    let stacked = opaline_design::stack::StackSpec::from_domain(&project.manifest.domain);

    section_label(ui, "Проект");
    card(ui, |ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.icon(IconName::Palette).size(14).text_color(tk.accent);
            ui.text(&project.manifest.name).text_sm().font_semibold().truncate();
        });
        match stacked {
            Some(stack) => {
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    widgets::icon_chip(ui, IconName::Code, stack.frontend.label(), None);
                    widgets::icon_chip(ui, IconName::Layers, stack.backend.label(), None);
                });
            }
            None => {
                // Not scaffolded yet: the picker IS the call to action.
                let st = &mut app.studio_state;
                ui.text("Стек приложения").text_size(12).text_color(tk.faint);
                let mut fe = st.form_frontend.clone();
                let options: Vec<(String, String)> = opaline_design::stack::StackSpec::FRONTENDS
                    .iter()
                    .map(|f| (f.slug().to_string(), f.label().to_string()))
                    .collect();
                ui.select(&mut fe, &options).small().w_fill();
                let mut be = st.form_backend.clone();
                let be_options: Vec<(String, String)> = opaline_design::stack::StackSpec::BACKENDS
                    .iter()
                    .map(|b| (b.slug().to_string(), b.label().to_string()))
                    .collect();
                ui.select(&mut be, &be_options).small().w_fill();
                st.form_frontend = fe;
                st.form_backend = be;
                if ui.button("Поднять проект").icon(IconName::Sparkle).primary().w_fill().clicked() {
                    it.scaffold_design = true;
                }
                ui.text("npm install запускается первой командой в терминале проекта — после него dev, build и тесты живут в панели «Запуск».")
                    .text_size(12)
                    .text_color(tk.faint)
                    .line_height(18);
            }
        }
    });

    // The design system — the switcher re-skins a scaffolded app by
    // rewriting src/tokens.css from the new system's contract.
    section_label(ui, "Система");
    card(ui, |ui| {
        let current = project.manifest.design_system.clone().unwrap_or_default();
        let st = &mut app.studio_state;
        let options: Vec<(String, String)> = st
            .systems
            .iter()
            .map(|s| (s.id.clone(), s.name.clone()))
            .chain(std::iter::once((current.clone(), format!("{current} (не найдена)")))
                .filter(|(id, _)| !id.is_empty() && !st.systems.iter().any(|s| s.id == *id)))
            .collect();
        let mut picked = if current.is_empty() {
            st.systems.first().map(|s| s.id.clone()).unwrap_or_default()
        } else {
            current.clone()
        };
        ui.text("Дизайн-система").text_size(12).text_color(tk.faint);
        if options.is_empty() {
            ui.text("Пакетов не найдено — studios/design-systems.").text_size(12).text_color(tk.warning);
        } else {
            ui.select(&mut picked, &options).small().w_fill();
        }
        let changed_to = if picked != current && !picked.is_empty() { Some(picked.clone()) } else { None };
        if let Some(id) = changed_to {
            it.switch_system = Some(id);
        }
        if let Some(swatches) = st.systems.iter().find(|s| s.id == picked).map(|s| s.swatches.clone()) {
            ui.row().gap(4).children(|ui| {
                for c in swatches {
                    ui.canvas(18, 18).paint(move |p| {
                        p.rounded(cpui::Rect::new(0.0, 0.0, 18.0, 18.0), 5.0, c);
                    });
                }
            });
        }
    });

    // The verdict: the studio's checks, computed fresh.
    section_label(ui, "Проверки");
    card(ui, |ui| {
        let stale = app
            .studio_state
            .checks
            .as_ref()
            .map(|(r, at, _)| r != &root || at.elapsed() > std::time::Duration::from_secs(2))
            .unwrap_or(true);
        if stale {
            let sys = project.manifest.design_system.as_deref().and_then(crate::studio_view::find_system);
            let stacked = opaline_design::stack::StackSpec::from_domain(&project.manifest.domain);
            app.studio_state.checks = Some((
                root.clone(),
                std::time::Instant::now(),
                crate::studio_view::design_checks(&root, sys.as_ref(), stacked.as_ref()),
            ));
        }
        let fg = ui.theme().foreground;
        for (label, ok) in app.studio_state.checks.as_ref().map(|c| c.2.clone()).unwrap_or_default() {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ok {
                    ui.icon(IconName::Check).size(13).text_color(tk.success);
                } else {
                    ui.icon(IconName::Circle).size(13).text_color(tk.faint);
                }
                ui.text(label).text_size(12).text_color(if ok { fg } else { tk.faint });
            });
        }
        // Browser probes — MEASURED truth about the rendered page, riding
        // the latest shot. The grammar differs deliberately: a failing
        // static check is a todo (circle), a failing probe is a verified
        // breakage (ban, danger) — the page was rendered and found broken.
        let probes = app
            .studio_state
            .probes
            .as_ref()
            .filter(|(r, _)| r == &root)
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default();
        if !probes.is_empty() {
            ui.row().w_fill().pt(6).children(|ui| {
                ui.text("в браузере").text_size(10).text_color(tk.faint);
            });
            for (label, ok) in probes {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ok {
                        ui.icon(IconName::Check).size(13).text_color(tk.success);
                    } else {
                        ui.icon(IconName::Ban).size(13).text_color(tk.danger);
                    }
                    ui.text(label).text_size(12).text_color(if ok { fg } else { tk.danger });
                });
            }
        }
    });

    // Quick actions — the OpenDesign "browser use" idea: one-click
    // instructions that ride into the chat as ordinary user input.
    section_label(ui, "Быстрые задачи");
    card(ui, |ui| {
        for (label, prompt) in QUICK_ACTIONS {
            if ui.button(label).small().outline().w_fill().clicked() {
                it.quick_action = Some((*prompt).to_string());
            }
        }
    });
}

const QUICK_ACTIONS: [(&str, &str); 5] = [
    ("Мобильный вид", "Проверь страницу на 390px и почини всё, что ломается: переносы, обрезания, горизонтальный скролл."),
    ("Сетка и отступы", "Проверь сетку и отступы по контрактам дизайн-системы (8px ритм), покажи что расходится и исправь."),
    ("Контраст", "Проверь контраст текста по WCAG AA для всех пар фон/текст и исправь нарушения."),
    ("Видео-секция", "Добавь секцию с видео: возьми render.mp4 из видеостудии (public/media), покажи его в плеере системы."),
    ("3D-вставка", "Добавь секцию с 3D: procedural-сцена через three.js или модель из public/models/*.glb."),
];

/// The center: the preview canvas — screenshot at the chosen viewport,
/// device switcher, refresh, open-in-browser. What OpenDesign renders as
/// a live iframe, cpui renders as the honest bitmap of a real browser.
fn preview_panel(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents, project: &StudioProject) {
    let tk = tokens(ui);
    let t = ui.theme();
    let stacked = opaline_design::stack::StackSpec::from_domain(&project.manifest.domain).is_some();
    ui.row().w_fill().px(12).py(8).gap(8).items_center().children(|ui| {
        ui.text("Превью").text_sm().font_semibold();
        ui.spacer();
        let st = &mut app.studio_state;
        let mut vp = st.design_viewport;
        let changed = ui.segmented(&mut vp).small().aria_label("Устройство").children(|g| {
            g.item(VIEWPORTS[0], "390").icon(IconName::Smartphone);
            g.item(VIEWPORTS[1], "768").icon(IconName::Tablet);
            g.item(VIEWPORTS[2], "1280").icon(IconName::Monitor);
        });
        if changed {
            st.design_viewport = vp;
            it.design_shot = true;
        }
        if ui.button("Снимок").icon(IconName::Camera).small().outline().loading(app.studio_state.shot_busy).clicked() {
            it.design_shot = true;
        }
    });
    ui.column().w_fill().h(1).bg(t.border).children(|_| {});

    let dev_alive = app
        .hosts
        .get(&app.active_workspace)
        .map(|h| h.run_snapshot.iter().any(|(n, alive, _)| n == "dev" && *alive))
        .unwrap_or(false);
    let has_dev_script = app
        .hosts
        .get(&app.active_workspace)
        .map(|h| h.project_config.scripts.run.iter().any(|a| a.name == "dev"))
        .unwrap_or(false);
    let dev_down = stacked && !dev_alive;
    ui.scroll().w_fill().h_fill().children(|ui| {
        ui.row().w_fill().justify_center().py(16).children(|ui| {
            match &app.studio_state.shot {
                Some((root, bmp)) if root == &app.workspace_path => {
                    let (w, h) = bmp.size();
                    // Fit within the canvas, keep the device's aspect.
                    let max_w = ui.available_width() - 48.0;
                    let max_h = 640.0;
                    let scale = (max_w / w.max(1) as f32).min(max_h / h.max(1) as f32).min(1.0);
                    ui.column().items_center().gap(8).children(|ui| {
                        ui.image(bmp).size(w as f32 * scale, h as f32 * scale).alt("превью проекта");
                        if dev_down {
                            ui.text("dev-сервер остановлен — снимок показывает прошлое состояние, не текущее")
                                .text_size(11)
                                .text_color(tk.warning);
                        }
                    });
                }
                _ if dev_down => {
                    // The honest card: the preview is a live dev server
                    // and there is nothing to shoot until it runs. The
                    // button rides the run panel's own machinery; the
                    // post-start shot is automatic (the empty-state loop
                    // fires the moment the snapshot flips alive).
                    ui.column().w(340.0).gap(10).items_center().py(24).children(|ui| {
                        ui.icon(IconName::Terminal).size(24).text_color(tk.faint);
                        ui.text("dev-сервер не работает").text_sm().font_semibold();
                        ui.text("Превью снимается с живого dev-сервера проекта. Запустите его — снимок сделается сам, как только сервер поднимется.")
                            .text_size(12)
                            .text_color(tk.faint)
                            .line_height(18);
                        if has_dev_script {
                            if ui.button("Запустить dev").icon(IconName::Play).primary().clicked() {
                                it.run_start = Some("dev".into());
                            }
                        } else {
                            ui.text("Скрипт «dev» не объявлен в opaline.json этого проекта.")
                                .text_size(12)
                                .text_color(tk.warning)
                                .line_height(18);
                        }
                    });
                }
                _ => {
                    // The panel should never sit empty when there is
                    // something honest to shoot: opening the view IS the
                    // request. Skips are silent — the dev-down card and
                    // the manual button own the messaging.
                    {
                        let proj = StudioProject::open(&app.workspace_path).ok();
                        let stacked = proj
                            .as_ref()
                            .and_then(|p| opaline_design::stack::StackSpec::from_domain(&p.manifest.domain))
                            .is_some();
                        let dev_alive = app
                            .hosts
                            .get(&app.active_workspace)
                            .map(|h| h.run_snapshot.iter().any(|(n, alive, _)| n == "dev" && *alive))
                            .unwrap_or(false);
                        let decision = crate::studio_view::auto_shot_decision(
                            stacked,
                            dev_alive,
                            app.studio_state.preview.is_some(),
                            app.studio_state.shot_busy,
                        );
                        // Edge-triggered: fire on the TRANSITION into
                        // Shoot — dev flipping alive, the server arriving,
                        // the view opening. A steady Shoot never refires:
                        // a broken setup shows its one honest error below
                        // instead of storming subprocesses per frame.
                        use crate::studio_view::AutoShot;
                        // The entry edges only: view-open (None), dev
                        // flipping alive (DevDown), server arriving
                        // (NoPreview). Busy→Shoot is deliberately NOT an
                        // edge — it is how a FAILED shot ends, and treating
                        // it as one would retry a broken setup forever.
                        let edge = decision == AutoShot::Shoot
                            && matches!(
                                app.studio_state.last_auto_decision,
                                None | Some(AutoShot::DevDown) | Some(AutoShot::NoPreview)
                            );
                        app.studio_state.last_auto_decision = Some(decision);
                        if edge {
                            it.design_shot = true;
                        } else if app.studio_state.preview.is_none() {
                            // No server yet — start it so the Preview-arrival
                            // path can fire the first shot when it lands.
                            app.ensure_preview();
                        }
                    }
                    ui.column().gap(8).items_center().children(|ui| {
                        ui.icon(IconName::Camera).size(22).text_color(tk.faint);
                        ui.text(if app.studio_state.shot_busy { "снимаю…" } else { "Снимка ещё нет — нажмите «Снимок»" })
                            .text_size(12)
                            .text_color(tk.faint);
                        if let Some(err) = &app.studio_state.shot_error {
                            ui.text(err).text_size(12).text_color(tk.warning).line_height(18);
                        }
                    });
                }
            }
        });
    });

    ui.row().w_fill().px(12).pb(10).gap(8).items_center().children(|ui| {
        let port = app
            .fleet_workspaces
            .iter()
            .find(|w| w.id == app.active_workspace)
            .map(|w| w.port)
            .unwrap_or(0);
        let dev_url = format!("http://127.0.0.1:{port}/");
        if ui.button("Открыть в браузере").icon(IconName::Globe).small().outline().clicked() {
            crate::wiring::open_in_browser(&dev_url);
        }
        if stacked {
            ui.text(format!("dev: {dev_url} · api: :{API_PORT}")).text_size(11).text_color(tk.faint).mono();
        } else {
            ui.text("прототип — превью через сервер студии").text_size(11).text_color(tk.faint);
        }
    });
}

