//! The window shell: sidebar, top bar, inspector, permission card,
//! composer, hero and command palette.
//!
//! The layout follows what the strongest agent workbenches converged on
//! (Codex app, Conductor, Zed's agent panel): projects on the left with
//! their threads nested under them and status as colored glyphs; the
//! conversation in the middle at reading width; the work product — git,
//! runs, context — in an inspector on the right. Everything adapts to the
//! window: the inspector steps aside first, then the sidebar folds to a
//! rail, and the reading column keeps its measure as long as it can.
//!
//! Views only declare and record intents; `OpalineApp::ui` applies them
//! after the frame's declarations, when no borrows are live.

use crate::app::{AttachmentStatus, OpalineApp};
use crate::theme::{self, tokens};
use crate::transcript::DisplayItem;
use crate::widgets::{self, icon_button, section_label, Dot};
use cpui::{IconName, Ui};
use opaline_core::PermissionMode;
use opaline_fleet::{Lane, WorkspaceStatus};

/// Everything a frame's interactions asked for.
#[derive(Default)]
pub struct Intents {
    pub clicked_session: Option<String>,
    pub clicked_workspace: Option<String>,
    pub new_ws: bool,
    pub ship: Option<opaline_fleet::ship::ShipAction>,
    pub run_start: Option<String>,
    pub run_stop: Option<String>,
    pub terminal_focus: Option<String>,
    pub terminal_close: bool,
    pub lane_set: Option<(String, Lane)>,
    pub pin: Option<(String, bool)>,
    pub new_session: bool,
    pub open_settings: bool,
    pub selection: Option<(String, String)>,
    pub mentor: Option<opaline_core::config::MentorSelection>,
    pub arrangement: Option<opaline_core::orchestra::Arrangement>,
    pub send: bool,
    pub submitted: bool,
    pub stop: bool,
    pub steer: bool,
    pub attach: bool,
    pub remove_attachment: Option<usize>,
    pub answered: Option<bool>,
    pub open_editor: bool,
    pub vault_toggle: bool,
    pub vault: crate::vault_view::VaultIntents,
    pub toggle_inspector: bool,
    pub toggle_sidebar: bool,
    pub appearance: Option<&'static str>,
    pub open_palette: bool,
    pub studio_page: Option<crate::studio_view::StudioPage>,
    pub view_mode: Option<crate::app::ViewMode>,
    pub update_ask: bool,
    /// The mcp-setup offer was answered — either the chip click (which
    /// also opens settings) or the dismiss x. One offer, one decision.
    pub mcp_setup_answered: bool,
    /// The design view's actions: scaffold the project on the picked
    /// stack, take a preview shot, fire a quick action into the chat,
    /// switch the design system.
    pub scaffold_design: bool,
    pub design_shot: bool,
    pub quick_action: Option<String>,
    /// The annotation strip's submit: compile the feedback, attach the
    /// annotated shot, send — the whole visual-feedback round in one intent.
    pub design_annotate_submit: bool,
    pub switch_system: Option<String>,
}

pub const LANES: [Lane; 5] = [Lane::InProgress, Lane::Review, Lane::Backlog, Lane::Done, Lane::Canceled];

pub fn lane_label(lane: Lane) -> &'static str {
    match lane {
        Lane::InProgress => "В работе",
        Lane::Review => "На ревью",
        Lane::Backlog => "Бэклог",
        Lane::Done => "Готово",
        Lane::Canceled => "Отменено",
    }
}

/// The status a workspace row shows — the most urgent state wins: a
/// question waiting on the human beats work in motion beats news.
fn workspace_dot(app: &OpalineApp, w: &opaline_fleet::Workspace) -> (Dot, &'static str) {
    let host = app.hosts.get(&w.id);
    if host.map(|h| h.needs_input).unwrap_or(false) {
        (Dot::NeedsInput, "ждёт ответа")
    } else if host.map(|h| h.turn_active).unwrap_or(false) {
        (Dot::Running, "работает")
    } else if host.map(|h| h.unread).unwrap_or(w.unread) {
        (Dot::Unread, "новое")
    } else if w.lane == Lane::Done {
        (Dot::Done, "")
    } else {
        (Dot::Idle, "")
    }
}

fn session_title(s: &opaline_core::SessionSummary) -> String {
    s.first_user_preview
        .clone()
        .map(|p| p.lines().next().unwrap_or("").to_string())
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| "Новая сессия".into())
}

// ───────────────────────────── sidebar ─────────────────────────────

pub fn sidebar(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    let t = ui.theme();
    ui.column()
        .w(theme::SIDEBAR_W)
        .h_fill()
        .bg(tk.sidebar)
        .children(|ui| {
            // Brand row.
            ui.row().w_fill().px(14).pt(14).pb(10).gap(10).items_center().children(|ui| {
                widgets::logo(ui, 22.0);
                ui.text("opaline").text_size(15).font_semibold().letter_spacing(0.2);
                ui.spacer();
                if icon_button(ui, IconName::SidebarCollapsed, "Свернуть панель · Ctrl B") {
                    it.toggle_sidebar = true;
                }
            });

            // Search / jump — the palette is the fast path everywhere.
            ui.row().w_fill().px(10).pb(6).children(|ui| {
                let (_, resp) = ui
                    .row()
                    .w_fill()
                    .h(32)
                    .px(10)
                    .gap(8)
                    .items_center()
                    .rounded(8)
                    .bg(t.background)
                    .border(1, t.border)
                    .hover(|s| s.border(1, t.border_strong))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Search).size(14).text_color(tk.faint);
                        ui.text("Поиск и переход").text_sm().text_color(tk.faint);
                        ui.spacer();
                        ui.kbd("Ctrl K");
                    });
                if resp.hovered() {
                    ui.set_cursor(cpui::CursorIcon::Pointer);
                }
                if resp.clicked() {
                    it.open_palette = true;
                }
            });

            ui.column().w_fill().px(8).gap(1).children(|ui| {
                use crate::studio_view::StudioPage;
                let mut nav = if app.vault_open {
                    1
                } else {
                    match app.studio {
                        Some(StudioPage::Hub) => 2,
                        Some(StudioPage::Review) => 3,
                        None => 0,
                    }
                };
                if ui.sidebar_item(&mut nav, 99, "Новая сессия").icon(IconName::Edit).badge("Ctrl N").clicked() {
                    it.new_session = true;
                }
                if ui.sidebar_item(&mut nav, 2, "Студии").icon(IconName::Palette).clicked() {
                    it.studio_page = Some(StudioPage::Hub);
                }
                if ui.sidebar_item(&mut nav, 3, "Ревью").icon(IconName::ShieldCheck).clicked() {
                    it.studio_page = Some(StudioPage::Review);
                }
                if ui.sidebar_item(&mut nav, 1, "Знания").icon(IconName::Lightbulb).clicked() {
                    it.vault_toggle = true;
                }
            });

            // Workspaces with their threads.
            ui.row().w_fill().pr(10).items_center().children(|ui| {
                section_label(ui, "Workspaces");
                if icon_button(ui, IconName::Plus, "Новый workspace") {
                    it.new_ws = true;
                }
            });
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().px(8).pb(8).gap(1).children(|ui| workspace_tree(ui, app, it));
            });

            // Footer: settings + appearance.
            ui.column().w_fill().h(1).bg(t.border).children(|_| {});
            ui.row().w_fill().px(8).py(8).gap(4).items_center().children(|ui| {
                ui.column().w_fill().children(|ui| {
                    let mut none = 0;
                    if ui.sidebar_item(&mut none, 1, "Настройки").icon(IconName::Settings).clicked() {
                        it.open_settings = true;
                    }
                });
                let dark = tk.dark;
                let (icon, label, next) = if dark {
                    (IconName::Sun, "Светлая тема", "light")
                } else {
                    (IconName::Moon, "Тёмная тема", "dark")
                };
                if icon_button(ui, icon, label) {
                    it.appearance = Some(next);
                }
            });
        });
}

fn workspace_tree(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    let active_ws = app.active_workspace.clone();
    let visible: Vec<opaline_fleet::Workspace> = app
        .fleet_workspaces
        .iter()
        .filter(|w| w.status != WorkspaceStatus::Archived)
        .cloned()
        .collect();
    if visible.is_empty() {
        ui.column().w_fill().px(10).py(8).gap(8).children(|ui| {
            ui.text("Пока нет workspace. Создайте первый — это изолированная ветка для задачи.")
                .text_size(12)
                .text_color(tk.faint)
                .line_height(18);
            if ui.button("Создать workspace").icon(IconName::Plus).small().outline().clicked() {
                it.new_ws = true;
            }
        });
        return;
    }
    let lanes_used = LANES.iter().filter(|l| visible.iter().any(|w| w.lane == **l)).count();
    for lane in LANES {
        let mut rows: Vec<&opaline_fleet::Workspace> = visible.iter().filter(|w| w.lane == lane).collect();
        if rows.is_empty() {
            continue;
        }
        rows.sort_by_key(|w| (std::cmp::Reverse(w.pinned), std::cmp::Reverse(w.created_at)));
        // One lane only: its header is noise. Several: the tower's columns.
        if lanes_used > 1 {
            ui.row().w_fill().px(10).pt(8).pb(2).gap(6).items_center().children(|ui| {
                ui.text(lane_label(lane)).text_size(12).font_medium().text_color(tk.faint);
                ui.text(format!("{}", rows.len())).text_size(11).text_color(tk.faint).tabular_nums(true);
            });
        }
        for w in rows {
            let depth = if w.parent_id.is_empty() {
                0
            } else {
                crate::app::stack_depth(&app.fleet_workspaces, w)
            };
            let (dot, state) = workspace_dot(app, w);
            let bitmap = widgets::dot_bitmap(ui, dot);
            let mut current = active_ws.clone();
            let badge = if w.pinned && state.is_empty() { "закреплён" } else { state };
            let resp = ui
                .row()
                .w_fill()
                .pl(depth as f32 * 14.0)
                .children(|ui| {
                    ui.sidebar_item(&mut current, w.id.clone(), &w.name)
                        .icon(&bitmap)
                        .badge(badge)
                        .response()
                });
            if resp.clicked() {
                it.clicked_workspace = Some(w.id.clone());
            }
            ui.context_menu(&resp).children(|ui| workspace_menu(ui, w, it));

            // Threads of the active workspace, nested — projects and
            // threads must never read as the same kind of row.
            if w.id == active_ws {
                session_rows(ui, app, it, depth);
            }
        }
    }
}

/// The actions on a workspace — shared by the row's context menu and the
/// top bar's "more" menu.
pub fn workspace_menu(ui: &mut Ui<'_>, w: &opaline_fleet::Workspace, it: &mut Intents) {
    let pin_label = if w.pinned { "Открепить" } else { "Закрепить" };
    if ui.menu_item(pin_label).icon(if w.pinned { IconName::PinOff } else { IconName::Pin }).clicked() {
        it.pin = Some((w.id.clone(), !w.pinned));
    }
    ui.submenu("Переместить").icon(IconName::Move).children(|ui| {
        for lane in LANES {
            if lane != w.lane && ui.menu_item(lane_label(lane)).clicked() {
                it.lane_set = Some((w.id.clone(), lane));
            }
        }
    });
}

fn session_rows(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents, depth: usize) {
    let tk = tokens(ui);
    let now = widgets::now_ms();
    let current = app.session_id.clone();
    ui.column().w_fill().pl(18.0 + depth as f32 * 14.0).gap(1).children(|ui| {
        if app.sessions.is_empty() {
            ui.row().px(10).py(4).children(|ui| {
                ui.text("нет сессий").text_size(12).text_color(tk.faint);
            });
        }
        for s in app.sessions.iter().take(12) {
            let mut cur = current.clone();
            let when = widgets::relative_time(s.updated_at, now);
            if ui
                .sidebar_item(&mut cur, s.id.clone(), session_title(s))
                .icon(IconName::MessageSquare)
                .badge(when)
                .clicked()
            {
                it.clicked_session = Some(s.id.clone());
            }
        }
        if app.sessions.len() > 12 {
            ui.row().px(10).py(2).children(|ui| {
                ui.text(format!("ещё {} — Ctrl K", app.sessions.len() - 12))
                    .text_size(12)
                    .text_color(tk.faint);
            });
        }
    });
}

/// The folded sidebar: icons only, every action still one click away.
pub fn rail(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    let t = ui.theme();
    ui.column()
        .w(theme::SIDEBAR_RAIL_W)
        .h_fill()
        .bg(tk.sidebar)
        .py(12)
        .gap(6)
        .items_center()
        .children(|ui| {
            widgets::logo(ui, 24.0);
            ui.column().h(8).children(|_| {});
            if icon_button(ui, IconName::SidebarCollapsed, "Развернуть панель · Ctrl B") {
                it.toggle_sidebar = true;
            }
            if icon_button(ui, IconName::Search, "Поиск и переход") {
                it.open_palette = true;
            }
            if icon_button(ui, IconName::Edit, "Новая сессия") {
                it.new_session = true;
            }
            if icon_button(ui, IconName::Palette, "Студии") {
                it.studio_page = Some(crate::studio_view::StudioPage::Hub);
            }
            if icon_button(ui, IconName::ShieldCheck, "Ревью") {
                it.studio_page = Some(crate::studio_view::StudioPage::Review);
            }
            if icon_button(ui, IconName::Lightbulb, "Знания") {
                it.vault_toggle = true;
            }
            ui.column().w(28).h(1).bg(t.border).children(|_| {});
            let rows: Vec<opaline_fleet::Workspace> = app
                .fleet_workspaces
                .iter()
                .filter(|w| w.status != WorkspaceStatus::Archived)
                .cloned()
                .collect();
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().gap(4).items_center().children(|ui| {
                    for w in &rows {
                        let (dot, _) = workspace_dot(app, w);
                        let bitmap = widgets::dot_bitmap(ui, dot);
                        let b = ui.button(&w.name).icon(&bitmap).icon_only().small().tooltip(&w.name);
                        let b = if w.id == app.active_workspace { b } else { b.ghost() };
                        if b.clicked() {
                            it.clicked_workspace = Some(w.id.clone());
                        }
                    }
                });
            });
            if icon_button(ui, IconName::Settings, "Настройки") {
                it.open_settings = true;
            }
        });
}

// ───────────────────────────── top bar ─────────────────────────────

pub fn topbar(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents, inspector_open: bool) {
    let tk = tokens(ui);
    let t = ui.theme();
    let ws = app.fleet_workspaces.iter().find(|w| w.id == app.active_workspace).cloned();
    let title = if app.vault_open {
        "Знания".to_string()
    } else if let Some(page) = app.studio {
        match page {
            crate::studio_view::StudioPage::Hub => "Студии".to_string(),
            crate::studio_view::StudioPage::Review => "Ревью".to_string(),
        }
    } else {
        app.sessions
            .iter()
            .find(|s| s.id == app.session_id)
            .map(session_title)
            .unwrap_or_else(|| "Новая сессия".into())
    };
    ui.row()
        .w_fill()
        .h(52)
        .px(16)
        .gap(10)
        .items_center()
        .children(|ui| {
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text(&title).text_size(14).font_semibold().truncate();
                ui.row().gap(12).items_center().children(|ui| {
                    if let Some(w) = &ws {
                        ui.row().gap(5).items_center().children(|ui| {
                            ui.icon(IconName::Worktree).size(12).text_color(tk.faint);
                            ui.text(&w.name).text_size(12).text_color(tk.faint).truncate();
                        });
                        if !w.branch.is_empty() {
                            ui.row().gap(5).items_center().children(|ui| {
                                ui.icon(IconName::GitBranch).size(12).text_color(tk.faint);
                                ui.text(&w.branch).text_size(12).text_color(tk.faint).mono().truncate();
                            });
                        }
                    } else {
                        ui.text(app.workspace_path.display().to_string()).text_size(12).text_color(tk.faint).truncate();
                    }
                });
            });

            // Chat plus the workspace's own work surface: code gets the
            // IDE, a studio project gets its native workbench. Offering
            // another surface would open a dead/foreign view.
            if !app.vault_open && app.studio.is_none() {
                let surface = app.active_workspace_surface();
                let mut mode = app.view_mode;
                let changed = ui.segmented(&mut mode).small().aria_label("Вид").children(|g| {
                    g.item(crate::app::ViewMode::Chat, "Чат").icon(IconName::MessageSquare);
                    match surface {
                        crate::app::WorkspaceSurface::Design => {
                            g.item(crate::app::ViewMode::Design, "Дизайн").icon(IconName::Palette);
                        }
                        crate::app::WorkspaceSurface::Video => {
                            g.item(crate::app::ViewMode::Video, "Видео").icon(IconName::Film);
                        }
                        crate::app::WorkspaceSurface::Game3d => {
                            g.item(crate::app::ViewMode::Game3d, "Игра").icon(IconName::Package);
                        }
                        crate::app::WorkspaceSurface::Code => {
                            g.item(crate::app::ViewMode::Editor, "IDE").icon(IconName::Code);
                        }
                    }
                });
                if changed {
                    it.view_mode = Some(mode);
                }
            }
            if let Some(fps) = app.fps_text.as_deref().filter(|s| !s.is_empty()) {
                widgets::chip(ui, fps, Some(tk.success));
            }
            // Upstream commits this build lacks — one click away from
            // being installed: the chip opens the confirm dialog and the
            // detached updater pulls, rebuilds and relaunches on its own.
            // Only source builds offer this (there must be a repo above
            // the exe); an installed copy still goes to the compare page.
            if let crate::update::UpdateState::Behind { count, url } = &app.update {
                let label = format!("обновление · {count}");
                if ui
                    .button(&label)
                    .icon(IconName::ArrowUp)
                    .small()
                    .outline()
                    .tooltip(format!("Обновить: {count} нов. коммитов — pull, сборка и перезапуск автоматически"))
                    .clicked()
                {
                    if crate::update::self_update_repo().is_some() {
                        it.update_ask = true;
                    } else {
                        crate::markdown::open_url(url);
                    }
                }
            }
            // The mcp-setup first-launch offer: one chip, shown only
            // while the offer is unanswered AND the scan found at least
            // one installable server. Click opens the settings section
            // (scan rows already filled); the x dismisses. Both write
            // the prompted flag — nothing nags twice.
            if !app.config.mcp_setup_prompted.unwrap_or(false) {
                let ready = app
                    .settings
                    .mcp_scan
                    .as_ref()
                    .map(|offers| {
                        offers
                            .iter()
                            .filter(|(_, s)| *s == opaline_tools::mcp_setup::OfferState::Ready)
                            .count()
                    })
                    .unwrap_or(0);
                if ready > 0 {
                    let label = format!("mcp · {ready} для этой машины");
                    if ui
                        .button(&label)
                        .icon(IconName::Plug)
                        .small()
                        .outline()
                        .tooltip("На машине есть всё для MCP-серверов из каталога — посмотреть и включить выборочно в настройках")
                        .clicked()
                    {
                        it.mcp_setup_answered = true;
                        it.open_settings = true;
                    }
                    if ui
                        .button("скрыть mcp")
                        .icon(IconName::Close)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("Скрыть — раздел остаётся в настройках навсегда")
                        .clicked()
                    {
                        it.mcp_setup_answered = true;
                    }
                }
            }
            if app.turn_active {
                widgets::icon_chip(ui, IconName::Loader, "работает", Some(tk.accent));
            }

            // The one next sensible git action, where the eye already is —
            // in the bar only while the inspector (which carries it) is closed.
            let ship = app.hosts.get(&app.active_workspace).and_then(|h| h.ship.clone());
            if let Some(state) = ship.filter(|s| s.shippable && !inspector_open) {
                if let Some(action) = opaline_fleet::ship::next_action(&state) {
                    if ui.button(action.label()).icon(IconName::GitPullRequest).small().outline().clicked() {
                        it.ship = Some(action);
                    }
                }
            }
            if let Some(editor) = app.editors.as_ref().and_then(|v| v.first()) {
                if ui
                    .button(format!("Открыть в {}", editor.name))
                    .icon(IconName::ExternalLink)
                    .icon_only()
                    .ghost()
                    .small()
                    .tooltip(format!("Открыть в {}", editor.name))
                    .clicked()
                {
                    it.open_editor = true;
                }
            }
            if let Some(w) = &ws {
                let more = ui.button("Действия").icon(IconName::More).icon_only().ghost().small().tooltip("Действия").response();
                ui.dropdown_menu(&more).children(|ui| workspace_menu(ui, w, it));
            }
            let (icon, label) = if inspector_open {
                (IconName::PanelRight, "Скрыть инспектор · Ctrl I")
            } else {
                (IconName::PanelRightCollapsed, "Показать инспектор · Ctrl I")
            };
            if icon_button(ui, icon, label) {
                it.toggle_inspector = true;
            }
        });
    ui.column().w_fill().h(1).bg(t.border).children(|_| {});
}

// ───────────────────────────── inspector ─────────────────────────────

fn card<R>(ui: &mut Ui<'_>, f: impl FnOnce(&mut Ui<'_>) -> R) -> R {
    let t = ui.theme();
    ui.column()
        .w_fill()
        .p(12)
        .gap(10)
        .rounded(10)
        .bg(t.surface)
        .border(1, t.border)
        .children(f)
}

fn kv(ui: &mut Ui<'_>, key: &str, value: &str) {
    let tk = tokens(ui);
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        ui.text(key).text_size(12).text_color(tk.faint);
        ui.spacer();
        ui.text(value).text_size(12).font_medium().tabular_nums(true).truncate();
    });
}

pub fn inspector(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    let t = ui.theme();
    ui.row().h_fill().children(|ui| {
        ui.column().w(1).h_fill().bg(t.border).children(|_| {});
        ui.column().w(theme::INSPECTOR_W).h_fill().bg(tk.sidebar).children(|ui| {
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().p(12).gap(4).children(|ui| {
                    crate::studio_view::studio_inspector(ui, app);
                    git_section(ui, app, it);
                    run_section(ui, app, it);
                    context_section(ui, app);
                });
            });
        });
    });
}

fn git_section(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    section_label(ui, "Изменения");
    let ws = app.fleet_workspaces.iter().find(|w| w.id == app.active_workspace).cloned();
    let ship = app.hosts.get(&app.active_workspace).and_then(|h| h.ship.clone());
    card(ui, |ui| match ship {
        None => {
            ui.row().gap(8).items_center().children(|ui| {
                ui.spinner().size(13);
                ui.text("читаю состояние git…").text_sm().text_color(tk.faint);
            });
        }
        Some(state) if !state.shippable => {
            ui.text("Не git-workspace — отправлять нечего.").text_sm().text_color(tk.faint);
        }
        Some(state) => {
            if let Some(w) = &ws {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.icon(IconName::GitBranch).size(14).text_color(tk.accent);
                    ui.text(if w.branch.is_empty() { "—" } else { &w.branch }).text_sm().mono().font_medium().truncate();
                });
            }
            ui.flow().w_fill().gap(6).children(|ui| {
                if state.dirty {
                    widgets::icon_chip(ui, IconName::Edit, "есть изменения", Some(tk.warning));
                }
                if state.ahead > 0 {
                    widgets::icon_chip(ui, IconName::ArrowUp, &state.ahead.to_string(), Some(tk.info));
                }
                if state.behind > 0 {
                    widgets::icon_chip(ui, IconName::ArrowDown, &state.behind.to_string(), Some(tk.warning));
                }
                if !state.conflicts.is_empty() {
                    widgets::icon_chip(ui, IconName::Warning, &format!("конфликты: {}", state.conflicts.len()), Some(tk.danger));
                }
                if state.never_pushed {
                    widgets::chip(ui, "не отправлена", None);
                }
                if !state.dirty && state.ahead == 0 && state.behind == 0 && state.conflicts.is_empty() {
                    widgets::icon_chip(ui, IconName::Check, "всё чисто", Some(tk.success));
                }
            });
            if let Some(pr) = &state.pr {
                let checks_color = match pr.checks.as_str() {
                    c if c.contains("fail") => tk.danger,
                    c if c.contains("pass") || c.contains("success") => tk.success,
                    _ => tk.warning,
                };
                let checks_label = match pr.checks.as_str() {
                    "success" => "CI пройден",
                    "failure" => "CI упал",
                    "pending" => "CI идёт",
                    "" => "CI н/д",
                    other => other,
                };
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.icon(IconName::GitPullRequest).size(14).text_color(tk.accent);
                    ui.text(format!("PR #{}", pr.number)).text_sm().font_medium();
                    ui.text(&pr.title).text_size(12).text_color(tk.faint).truncate();
                    ui.spacer();
                    widgets::chip(ui, checks_label, Some(checks_color));
                });
            }
            let next = opaline_fleet::ship::next_action(&state);
            if let Some(action) = next {
                if ui.button(action.label()).primary().w_fill().clicked() {
                    it.ship = Some(action);
                }
            }
            if state.pr.is_some() && next != Some(opaline_fleet::ship::ShipAction::OpenPr) {
                if ui.button("Open PR").icon(IconName::ExternalLink).outline().w_fill().clicked() {
                    it.ship = Some(opaline_fleet::ship::ShipAction::OpenPr);
                }
            }
        }
    });
}

fn run_section(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    section_label(ui, "Запуск");
    let host = app.hosts.get(&app.active_workspace);
    let actions: Vec<String> = host
        .map(|h| h.project_config.scripts.run.iter().map(|a| a.name.clone()).collect())
        .unwrap_or_default();
    let snapshot: Vec<(String, bool, String)> = host.map(|h| h.run_snapshot.clone()).unwrap_or_default();
    let terminal = host.and_then(|h| {
        if !h.terminal_open {
            return None;
        }
        let focus = h.terminal_focus.clone()?;
        snapshot.iter().find(|(n, _, _)| *n == focus).cloned()
    });
    card(ui, |ui| {
        if actions.is_empty() {
            ui.text("Добавьте скрипты в opaline.json — dev-сервер, тесты, сборка запускаются отсюда.")
                .text_size(12)
                .text_color(tk.faint)
                .line_height(18);
            return;
        }
        for name in &actions {
            let alive = snapshot.iter().any(|(n, a, _)| n == name && *a);
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                let bitmap = widgets::dot_bitmap(ui, if alive { Dot::Done } else { Dot::Idle });
                if ui.button(name.as_str()).icon(&bitmap).ghost().small().clicked() {
                    it.terminal_focus = Some(name.clone());
                }
                ui.spacer();
                if alive {
                    if ui.button("Stop").icon(IconName::Stop).small().outline().clicked() {
                        it.run_stop = Some(name.clone());
                    }
                } else if ui.button("Run").icon(IconName::Play).small().outline().clicked() {
                    it.run_start = Some(name.clone());
                }
            });
        }
        if let Some((script, alive, output)) = &terminal {
            ui.column()
                .w_fill()
                .rounded(8)
                .bg(tk.code)
                .border(1, tk.code_border)
                .children(|ui| {
                    ui.row().w_fill().px(10).py(4).gap(6).items_center().children(|ui| {
                        ui.icon(IconName::Terminal).size(12).text_color(tk.faint);
                        ui.text(script.as_str()).text_size(12).mono().font_medium();
                        ui.text(if *alive { "работает" } else { "завершён" }).text_size(11).text_color(tk.faint);
                        ui.spacer();
                        if icon_button(ui, IconName::Close, "Закрыть терминал") {
                            it.terminal_close = true;
                        }
                    });
                    let tail: Vec<&str> = output.lines().rev().take(40).collect();
                    let tail = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
                    ui.scroll().w_fill().h(220).stick_to_end().children(|ui| {
                        ui.column().w_fill().px(10).pb(8).children(|ui| {
                            ui.text(if tail.is_empty() { "…".to_string() } else { tail })
                                .mono()
                                .text_size(11)
                                .line_height(16)
                                .selectable();
                        });
                    });
                });
        }
    });
}

fn context_section(ui: &mut Ui<'_>, app: &mut OpalineApp) {
    section_label(ui, "Контекст");
    let model = app.selection.as_ref().map(|(_, m)| m.clone()).unwrap_or_default();
    let cost = opaline_providers::pricing::pricing_for(&model).map(|p| p.cost(&app.usage));
    let (spills, bytes) = app.spill_stats;
    card(ui, |ui| {
        if let Some((provider, m)) = &app.selection {
            kv(ui, "Модель", &format!("{provider} · {}", short_model(m)));
        }
        kv(ui, "Режим", mode_label(app.mode));
        kv(ui, "Токены: вход", &crate::app::compact_count(app.usage.input));
        kv(ui, "Токены: выход", &crate::app::compact_count(app.usage.output));
        if app.usage.cache_read > 0 {
            kv(ui, "Из кэша", &crate::app::compact_count(app.usage.cache_read));
        }
        kv(ui, "Стоимость", &cost.map(|c| format!("${c:.3}")).unwrap_or_else(|| "бесплатно / н/д".into()));
        kv(
            ui,
            "Вне контекста",
            &if spills == 0 {
                "—".to_string()
            } else {
                format!("{} · {} выводов", crate::app::human_bytes(bytes), spills)
            },
        );
    });
}

pub fn mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "Спрашивать",
        PermissionMode::Auto => "Авто",
        PermissionMode::ReadOnly => "Только чтение",
        PermissionMode::FullAuto => "Полный доступ",
        PermissionMode::Plan => "План",
    }
}

// ───────────────────────────── permission ─────────────────────────────

pub fn permission_card(ui: &mut Ui<'_>, req: &crate::bridge::PermissionRequest, it: &mut Intents) {
    let tk = tokens(ui);
    let t = ui.theme();
    ui.column()
        .w_fill()
        .p(14)
        .gap(10)
        .rounded(14)
        .bg(t.surface)
        .border(1, tk.warning.alpha(0.55))
        .shadow_md()
        .children(|ui| {
            ui.row().w_fill().gap(10).items_center().children(|ui| {
                ui.row().p(6).rounded(8).bg(tk.warning.alpha(0.14)).children(|ui| {
                    ui.icon(IconName::Shield).size(16).text_color(tk.warning);
                });
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.rich_text::<()>(|r| {
                        r.text("Разрешить ").font_bold();
                        r.code(req.tool.as_str());
                        r.text("?").font_bold();
                    });
                    ui.text("Агент ждёт вашего решения").text_size(12).text_color(tk.faint);
                });
            });
            if !req.explanation.is_empty() {
                ui.column().w_fill().px(10).py(8).rounded(8).bg(tk.code).border(1, tk.code_border).children(|ui| {
                    ui.text(&req.explanation).mono().text_size(12).line_height(18).selectable();
                });
            }
            // The full action, always (O3-01): shell commands whole —
            // hidden tails are how a truncated rendering rides an allow —
            // other tools as complete pretty JSON. Bounded height with
            // scroll so a 400-line command does not eat the window, but
            // nothing is ever elided from reach.
            let full_detail = permission_detail(&req.args);
            if !full_detail.is_empty() && full_detail != req.explanation {
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text(if req.args.get("command").is_some() { "Полная команда" } else { "Полные аргументы" })
                        .text_size(11)
                        .text_color(tk.faint);
                    // Height tracks content up to the cap — a two-line
                    // command must not render as a void, a 400-line one
                    // must not eat the window.
                    let lines = full_detail.lines().count().max(1) as f32;
                    let detail_h = (lines * 17.0 + 16.0).min(140.0);
                    ui.column().w_fill().rounded(8).bg(tk.code).border(1, tk.code_border).children(|ui| {
                        ui.scroll().w_fill().h(detail_h).children(|ui| {
                            ui.column().w_fill().px(10).py(8).children(|ui| {
                                ui.text(&full_detail).mono().text_size(12).line_height(17).selectable();
                            });
                        });
                    });
                });
            }
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.spacer();
                if ui.button("Отклонить").outline().clicked() {
                    it.answered = Some(false);
                }
                if ui.button("Разрешить").icon(IconName::Check).primary().clicked() {
                    it.answered = Some(true);
                }
            });
        });
}

/// What the permission card shows beyond the summary: the shell command
/// WHOLE, or the complete pretty-printed arguments for other tools.
/// Never truncated — the summary exists for scanning, this exists for
/// deciding, and a hidden tail is how truncation rides an allow (O3-01).
pub(crate) fn permission_detail(args: &serde_json::Value) -> String {
    args.get("command")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| serde_json::to_string_pretty(args).unwrap_or_default())
}

// ───────────────────────────── composer ─────────────────────────────

const MODES: [(PermissionMode, &str); 5] = [
    (PermissionMode::Plan, "План"),
    (PermissionMode::Ask, "Спрашивать"),
    (PermissionMode::Auto, "Авто"),
    (PermissionMode::ReadOnly, "Только чтение"),
    (PermissionMode::FullAuto, "Полный доступ"),
];

pub fn composer(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    let t = ui.theme();
    let no_driver = app.active_control().is_none() && !app.force_ready;
    if no_driver {
        // O6-02: a host whose driver is deferred behind a cold MCP mount is
        // NOT onboarding — the provider is configured, the tools are simply
        // connecting. The onboarding copy ("plug in a model") would be an
        // active lie during those seconds, so the pending state gets its
        // own honest panel.
        let pending_tools = app
            .hosts
            .get(&app.active_workspace)
            .and_then(|h| h.mcp_pending.as_ref())
            .is_some();
        if pending_tools {
            connecting_tools(ui);
        } else {
            onboarding(ui, it);
        }
        return;
    }
    let providers: Vec<(String, String)> = app
        .config
        .providers
        .iter()
        .filter(|p| p.enabled)
        .map(|p| (p.id.clone(), p.id.clone()))
        .collect();
    let selected_provider = app
        .selection
        .as_ref()
        .map(|(p, _)| p.clone())
        .or_else(|| providers.first().map(|(id, _)| id.clone()))
        .unwrap_or_default();
    // The combobox label is the FULL id, not short_model: filtering matches
    // against the label, and a truncated label would hide any model whose
    // distinguishing middle got cut — a real failure mode at 300+ entries.
    // Sorted so families cluster when browsing the unfiltered list.
    let models: Vec<(String, String)> = app
        .config
        .provider(&selected_provider)
        .map(|p| {
            let mut v: Vec<(String, String)> = p.models.iter().map(|m| (m.clone(), m.clone())).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        })
        .unwrap_or_default();
    let selected_model = app
        .selection
        .as_ref()
        .map(|(_, m)| m.clone())
        .filter(|m| models.iter().any(|(v, _)| v == m))
        .or_else(|| models.first().map(|(v, _)| v.clone()))
        .unwrap_or_default();
    let turn_active = app.turn_active;

    ui.column()
        .w_fill()
        .px(12)
        .pt(10)
        .pb(8)
        .gap(6)
        .rounded(16)
        .bg(t.surface)
        .border(1, t.border_strong)
        .shadow_md()
        .focus_within(|s| s.border(1, tk.accent.alpha(0.7)))
        .children(|ui| {
            if !app.attachments.is_empty() {
                ui.flow().w_fill().gap(6).children(|ui| {
                    for (i, att) in app.attachments.iter().enumerate() {
                        ui.row()
                            .gap(8)
                            .items_center()
                            .p(4)
                            .pr(6)
                            .rounded(10)
                            .bg(t.muted)
                            .border(1, t.border)
                            .children(|ui| {
                                match &att.thumb {
                                    Some(thumb) => {
                                        ui.image(thumb).size(36, 28).alt(att.file_name.as_str());
                                    }
                                    None => {
                                        ui.row().w(36).h(28).justify_center().items_center().children(|ui| {
                                            ui.icon(IconName::File).size(16).text_color(t.muted_foreground);
                                        });
                                    }
                                }
                                let note = match &att.status {
                                    AttachmentStatus::Processing => "обрабатываю…".to_string(),
                                    AttachmentStatus::Ready(p) => p.note.clone(),
                                    AttachmentStatus::Failed(_) => "не читается".to_string(),
                                };
                                ui.column().children(|ui| {
                                    ui.text(&att.file_name).text_size(12).font_medium();
                                    ui.row().gap(4).items_center().children(|ui| {
                                        if matches!(att.status, AttachmentStatus::Processing) {
                                            ui.spinner().size(10);
                                        }
                                        let color = if matches!(att.status, AttachmentStatus::Failed(_)) { tk.danger } else { tk.faint };
                                        ui.text(note).text_size(11).text_color(color);
                                    });
                                });
                                if ui.button("Убрать вложение").icon(IconName::Close).icon_only().ghost().small().tooltip("Убрать вложение").clicked() {
                                    it.remove_attachment = Some(i);
                                }
                            });
                    }
                });
            }
            if !app.queued.is_empty() {
                ui.column().w_fill().gap(4).children(|ui| {
                    for (i, q) in app.queued.iter().enumerate() {
                        ui.row().w_fill().gap(8).px(8).py(4).rounded(8).bg(tk.accent_soft).items_center().children(|ui| {
                            ui.icon(IconName::Clock).size(12).text_color(tk.accent);
                            ui.text(format!("в очереди {}", i + 1)).text_size(11).font_medium().text_color(tk.accent);
                            ui.text(crate::transcript::truncate(q, 120)).text_size(12).truncate();
                        });
                    }
                });
            }
            let placeholder = if turn_active {
                "Добавьте указание — оно встанет в очередь или направит текущий ход…"
            } else {
                "Опишите задачу… @ — упомянуть файл"
            };
            // A multiline textarea never reports `submitted` — cpui's editor
            // turns Enter into the newline itself and claims the key, so the
            // global key_pressed is silent too. The submit is read off the
            // widget-routed Enter instead: plain Enter sends, Shift+Enter
            // keeps the newline the hint line promises.
            let before = app.input.clone();
            let area = ui
                .textarea(&mut app.input)
                .placeholder(placeholder)
                .multiline(2)
                .max_rows(10)
                .unframed()
                .w_fill();
            let resp = area.response();
            let enter = ui.key_pressed_on(&resp, cpui::Key::Enter) && !ui.input().shift;
            it.submitted = resp.submitted() || enter;
            if enter {
                // The editor has already inserted the newline at the caret.
                // On send the field is cleared anyway; when the send is
                // refused (empty text) or the caret sat mid-text, the stray
                // newline must not survive into what the user sees or sends.
                // Undo it only when it is exactly the one '\n' the key added.
                let after = std::mem::take(&mut app.input);
                let common = before
                    .bytes()
                    .zip(after.bytes())
                    .take_while(|(b, a)| b == a)
                    .count();
                let mut restored = after.clone();
                restored.replace_range(common..common + 1, "");
                if after.len() == before.len() + 1 && restored == before {
                    app.input = restored;
                } else {
                    app.input = after;
                }
            }
            // Controls wrap in their own area; the send/stop cluster sits
            // outside it, so no model name — however long — can push the
            // primary action off the card.
            ui.row().w_fill().gap(6).items_end().children(|ui| {
              ui.flow().w_fill().gap(6).children(|ui| {
                if icon_button(ui, IconName::Paperclip, "Прикрепить файл") {
                    it.attach = true;
                }
                // The orchestration mode switcher: one select, and the
                // pickers after it reshape to the topology — solo keeps
                // the single cascade, mentor replaces it with the driver
                // and ward pair, duo with the two peer chairs.
                use opaline_core::orchestra::{Arrangement, ModelRef};
                let mode_entries = [
                    ("solo".to_string(), "Соло".to_string()),
                    ("mentor".to_string(), "Ментор".to_string()),
                    ("duo".to_string(), "Дуо".to_string()),
                ];
                let mut mode_value = match &app.arrangement {
                    Arrangement::Mentor { .. } => "mentor".to_string(),
                    Arrangement::Duo { .. } => "duo".to_string(),
                    _ => "solo".to_string(),
                };
                let mode_before = mode_value.clone();
                ui.select(&mut mode_value, &mode_entries).small().w(104);
                if mode_value != mode_before {
                    let fallback = ModelRef::new(selected_provider.clone(), selected_model.clone());
                    let next = if mode_value == "mentor" {
                        // Sensible slots: the config's last mentor pair if
                        // there is one, else the current selection in both —
                        // the user refines from there, never types an id.
                        match &app.config.arrangement {
                            Some(Arrangement::Mentor { driver, ward }) => Arrangement::Mentor { driver: driver.clone(), ward: ward.clone() },
                            _ => Arrangement::Mentor { driver: fallback.clone(), ward: fallback },
                        }
                    } else if mode_value == "duo" {
                        match &app.config.arrangement {
                            Some(Arrangement::Duo { a, b }) => Arrangement::Duo { a: a.clone(), b: b.clone() },
                            _ => Arrangement::Duo { a: fallback.clone(), b: fallback },
                        }
                    } else {
                        Arrangement::Solo
                    };
                    it.arrangement = Some(next);
                }
                let groups: Vec<crate::widgets::CascadeProvider> = app
                    .config
                    .providers
                    .iter()
                    .filter(|p| p.enabled)
                    .map(crate::cascade::cascade_group)
                    .collect();
                let mentor_pair = match &app.arrangement {
                    Arrangement::Mentor { driver, ward } => Some((driver.clone(), ward.clone())),
                    _ => None,
                };
                let duo_pair = match &app.arrangement {
                    Arrangement::Duo { a, b } => Some((a.clone(), b.clone())),
                    _ => None,
                };
                if let Some((a, b)) = duo_pair {
                    // Duo: two peer cascades — no hierarchy, the letters
                    // are just chairs. Picking either slot preserves the other.
                    let a_trigger = format!("A: {}/{}", a.provider, a.model);
                    if let Some((p, m)) = crate::widgets::cascade_model_picker(ui, &groups, &a_trigger, 180, "Напарница A") {
                        it.arrangement = Some(Arrangement::Duo {
                            a: ModelRef::new(p, m),
                            b: b.clone(),
                        });
                    }
                    let b_trigger = format!("B: {}/{}", b.provider, b.model);
                    if let Some((p, m)) = crate::widgets::cascade_model_picker(ui, &groups, &b_trigger, 180, "Напарница B") {
                        it.arrangement = Some(Arrangement::Duo {
                            a: a.clone(),
                            b: ModelRef::new(p, m),
                        });
                    }
                } else if let Some((driver, ward)) = mentor_pair {
                    // Mentor mode: two cascades, role-prefixed so neither
                    // trigger is ambiguous — Водитель drives, Подопечная
                    // executes.
                    let d_trigger = format!("В: {}/{}", driver.provider, driver.model);
                    if let Some((p, m)) = crate::widgets::cascade_model_picker(ui, &groups, &d_trigger, 190, "Водитель — сильная модель") {
                        it.arrangement = Some(Arrangement::Mentor {
                            driver: ModelRef::new(p, m),
                            ward: ward.clone(),
                        });
                    }
                    let w_trigger = format!("П: {}/{}", ward.provider, ward.model);
                    if let Some((p, m)) = crate::widgets::cascade_model_picker(ui, &groups, &w_trigger, 190, "Подопечная — исполнитель") {
                        it.arrangement = Some(Arrangement::Mentor {
                            driver: driver.clone(),
                            ward: ModelRef::new(p, m),
                        });
                    }
                } else if !providers.is_empty() {
                    // One cascade picker replaces the provider+model pair:
                    // providers as rows, each opening its models beside —
                    // free block first, then paid — and a filter input on
                    // top, because typing two letters is the only
                    // navigation that scales at 300+ catalogs.
                    let trigger = if selected_model.is_empty() {
                        selected_provider.clone()
                    } else {
                        format!("{selected_provider}/{selected_model}")
                    };
                    if let Some((p, m)) = crate::widgets::cascade_model_picker(ui, &groups, &trigger, 200, "Провайдер и модель") {
                        it.selection = Some((p, m));
                    }
                }
                ui.select(&mut app.mode, &MODES).small().w(132);
                let efforts = [
                    (String::new(), "Усилие: авто"),
                    ("low".to_string(), "Усилие: низкое"),
                    ("medium".to_string(), "Усилие: среднее"),
                    ("high".to_string(), "Усилие: высокое"),
                ];
                ui.select(&mut app.effort, &efforts).small().w(140);
                // The consult-mentor — the solo arrangement's second brain,
                // hidden in mentor mode where the inverse topology is the
                // driver itself and the row would configure nothing.
                // Values are indices into `keys` because model ids carry
                // colons of their own; index 0 is always "off".
                if matches!(app.arrangement, Arrangement::Solo) {
                    use opaline_core::config::MentorSelection;
                    let clis = app.cli_mentors.get_or_insert_with(opaline_core::detect_cli_mentors).clone();
                    let mut keys: Vec<MentorSelection> = vec![MentorSelection::Off];
                    let mut options: Vec<(String, String)> = vec![("0".into(), "Ментор: выкл".into())];
                    for p in app.config.providers.iter().filter(|p| p.enabled) {
                        for m in &p.models {
                            keys.push(MentorSelection::Provider { provider: p.id.clone(), model: m.clone() });
                            let idx = (keys.len() - 1).to_string();
                            // Full id, not short_model — same filtering-fidelity reason as the
                            // model combobox: the query matches against this label.
                            options.push((idx, format!("M: {}/{}", p.id, m)));
                        }
                    }
                    for c in &clis {
                        // A bare catalog-carrying harness row would be ambiguous:
                        // its default is already one of the catalog choices. Only
                        // catalog-less harnesses keep the harness-default entry.
                        // The warning rides the option label itself: it
                        // is visible in the dropdown at the exact moment
                        // of enabling AND persists in the combobox display
                        // for as long as the risky mentor stays selected.
                        let warn = if c.risk_note.is_some() { " ⚠" } else { "" };
                        if c.models.is_empty() {
                            keys.push(MentorSelection::Cli { cli: c.id.clone(), model: None });
                            let idx = (keys.len() - 1).to_string();
                            options.push((idx, format!("M: {} ·cli{warn}", c.id)));
                            continue;
                        }
                        for model in &c.models {
                            keys.push(MentorSelection::Cli { cli: c.id.clone(), model: Some((*model).to_string()) });
                            let idx = (keys.len() - 1).to_string();
                            options.push((idx, format!("M: {}/{} ·cli{warn}", c.id, model)));
                        }
                    }
                    let cur = keys.iter().position(|k| *k == app.mentor_in_driver).unwrap_or(0).to_string();
                    let mut picked = cur.clone();
                    // Same scale problem as the model picker, squared: the
                    // list is providers × models, so one large catalog
                    // multiplies into hundreds of rows.
                    if ui.combobox(&mut picked, &options).small().w(150).changed() {
                        if let Some(sel) = picked.parse::<usize>().ok().and_then(|i| keys.get(i)).cloned() {
                            it.mentor = Some(sel);
                        }
                    }
                    // Explicit warning at enabling time (O5-01): a CLI whose
                    // headless mode auto-approves tools is contained only by
                    // the empty tempdir — the user must know that before
                    // trusting the consult, not after.
                    if let MentorSelection::Cli { cli, .. } = &app.mentor_in_driver {
                        if let Some(note) = clis.iter().find(|c| c.id == *cli).and_then(|c| c.risk_note) {
                            let warn_color = crate::theme::tokens(ui).warning;
                            ui.text(format!("⚠ {note}")).text_size(11).text_color(warn_color).truncate();
                        }
                    }
                }
              });
              ui.row().gap(6).items_center().children(|ui| {
                if turn_active {
                    if ui.button("Stop").icon(IconName::Stop).icon_only().danger().small().tooltip("Остановить").clicked() {
                        it.stop = true;
                    }
                    // Mid-turn input is a choice: redirect the work in
                    // flight (steer) or wait its end (queue — the safe
                    // default and what Enter means).
                    it.steer = ui.button("Steer").small().outline().tooltip("Направить текущий ход").clicked();
                    it.send = ui.button("Queue").icon(IconName::ArrowUp).small().primary().tooltip("В очередь — после хода").clicked();
                } else {
                    let empty = app.input.trim().is_empty() && app.attachments.is_empty();
                    it.send = ui
                        .button("Send")
                        .icon(IconName::ArrowUp)
                        .icon_only()
                        .primary()
                        .disabled(empty)
                        .tooltip("Отправить · Enter")
                        .clicked();
                }
              });
            });
        });
    // The hint line only where there is room — docked beside the editor
    // the composer is narrow and the hint would wrap into noise.
    if ui.available_width() < 560.0 {
        return;
    }
    ui.row().w_fill().px(6).pt(6).gap(14).items_center().children(|ui| {
        ui.text("Enter — отправить · Shift+Enter — новая строка").text_size(11).text_color(tk.faint);
        ui.spacer();
        let tokens_text = format!(
            "{} вход · {} выход",
            crate::app::compact_count(app.usage.input),
            crate::app::compact_count(app.usage.output)
        );
        ui.text(tokens_text).text_size(11).text_color(tk.faint).tabular_nums(true);
    });
}

/// A model id as a chip label: registry hosts and org paths are noise
/// ("huggingface.co/org/name:Q4" → "name:Q4"); the full id is the value.
pub fn short_model(id: &str) -> String {
    let tail = id.rsplit('/').next().unwrap_or(id);
    let tail = tail.strip_suffix(":latest").unwrap_or(tail);
    if tail.chars().count() > 34 {
        let head: String = tail.chars().take(22).collect();
        let end: String = tail.chars().rev().take(10).collect::<Vec<_>>().into_iter().rev().collect();
        format!("{head}…{end}")
    } else {
        tail.to_string()
    }
}

fn onboarding(ui: &mut Ui<'_>, it: &mut Intents) {
    let tk = tokens(ui);
    let t = ui.theme();
    ui.column()
        .w_fill()
        .p(18)
        .gap(12)
        .rounded(16)
        .bg(t.surface)
        .border(1, t.border_strong)
        .shadow_md()
        .children(|ui| {
            ui.row().gap(10).items_center().children(|ui| {
                ui.row().p(7).rounded(9).bg(tk.accent_soft).children(|ui| {
                    ui.icon(IconName::Plug).size(16).text_color(tk.accent);
                });
                ui.text("Подключите модель").font_semibold();
            });
            ui.text("Нужен провайдер: base url, ключ и список моделей. Локальные серверы (Docker Model Runner, Ollama, llama.cpp, LM Studio) находятся автоматически и работают бесплатно.")
                .text_sm()
                .text_color(t.muted_foreground)
                .line_height(20);
            ui.row().gap(8).children(|ui| {
                if ui.button("Открыть настройки провайдеров").icon(IconName::Settings).primary().clicked() {
                    it.open_settings = true;
                }
            });
        });
}

fn connecting_tools(ui: &mut Ui<'_>) {
    let tk = tokens(ui);
    let t = ui.theme();
    ui.column()
        .w_fill()
        .p(18)
        .gap(10)
        .rounded(16)
        .bg(t.surface)
        .border(1, t.border_strong)
        .shadow_md()
        .children(|ui| {
            ui.row().gap(10).items_center().children(|ui| {
                ui.row().p(7).rounded(9).bg(tk.accent_soft).children(|ui| {
                    ui.icon(IconName::Plug).size(16).text_color(tk.accent);
                });
                ui.text("Подключаю инструменты…").font_semibold();
            });
            ui.text("Первый запуск MCP-серверов занимает несколько секунд — рукопожатия идут в фоне, интерфейс не блокируется.")
                .text_sm()
                .text_color(t.muted_foreground)
                .line_height(20);
        });
}

// ───────────────────────────── hero ─────────────────────────────

const STARTERS: [(IconName, &str, &str); 4] = [
    (IconName::Map, "Разобраться в проекте", "Объясни архитектуру этого проекта: основные модули, как они связаны и где точки входа."),
    (IconName::Bug, "Починить тесты", "Запусти тесты, найди падающие и почини их. Покажи, что было причиной."),
    (IconName::Compare, "Ревью изменений", "Проведи ревью незакоммиченных изменений: баги, риски, что упростить."),
    (IconName::Sparkle, "Новая функция", "Помоги спроектировать и реализовать новую функцию. Сначала задай уточняющие вопросы."),
];

pub fn hero(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    let t = ui.theme();
    let ws_name = app
        .fleet_workspaces
        .iter()
        .find(|w| w.id == app.active_workspace)
        .map(|w| w.name.clone());
    ui.scroll().w_fill().h_fill().children(|ui| {
        ui.column().w_fill().min_h(560).px(24).py(32).justify_center().items_center().children(|ui| {
            ui.column().w_fill().max_w(theme::COMPOSER_MAX_W).gap(18).children(|ui| {
                ui.column().w_fill().gap(10).items_center().children(|ui| {
                    widgets::logo(ui, 44.0);
                    ui.text("Чем займёмся?").text_size(26).font_semibold().letter_spacing(-0.3);
                    let sub = match &ws_name {
                        Some(n) => format!("workspace {n} · модели ваши, сессии и память — локальные"),
                        None => "модели ваши, сессии и память — локальные".into(),
                    };
                    ui.text(sub).text_sm().text_color(t.muted_foreground);
                });
                composer(ui, app, it);
                if app.active_control().is_some() || app.force_ready {
                    ui.grid(300).w_fill().gap(10).children(|ui| {
                        for (icon, title, prompt) in STARTERS {
                            let (_, resp) = ui
                                .row()
                                .w_fill()
                                .p(12)
                                .gap(12)
                                .items_start()
                                .rounded(12)
                                .border(1, t.border)
                                .hover(|s| s.bg(tk.hover).border(1, t.border_strong))
                                .children_with_response(|ui| {
                                    ui.row().p(6).rounded(8).bg(tk.accent_soft).children(|ui| {
                                        ui.icon(icon).size(15).text_color(tk.accent);
                                    });
                                    ui.column().w_fill().gap(3).children(|ui| {
                                        ui.text(title).text_sm().font_semibold();
                                        ui.text(prompt).text_size(12).text_color(tk.faint).line_clamp(2);
                                    });
                                });
                            if resp.hovered() {
                                ui.set_cursor(cpui::CursorIcon::Pointer);
                            }
                            if resp.clicked() {
                                app.input = prompt.to_string();
                            }
                        }
                    });
                }
            });
        });
    });
}

// ───────────────────────────── palette ─────────────────────────────

/// What the palette can jump to or do.
#[derive(Clone)]
enum PaletteEntry {
    Workspace { id: String, name: String, meta: String, dot: Dot },
    Session { id: String, title: String },
    Action { label: &'static str, icon: IconName, run: PaletteAction },
}

#[derive(Clone, Copy)]
enum PaletteAction {
    NewSession,
    NewWorkspace,
    Vault,
    Studios,
    Review,
    Chat,
    Editor,
    Design,
    Video,
    Game3d,
    Settings,
    Inspector,
    Theme,
}

#[derive(Debug, Default)]
pub struct PaletteState {
    pub filter: String,
    pub index: usize,
    /// Labels of the entries shown last frame, in order — what the user
    /// sees, kept for tests to assert against without scraping the tree.
    pub shown: Vec<String>,
}

/// Ctrl+K: one place to go anywhere and do the common things. Arrows move,
/// Enter takes, Escape leaves — keyboard-first is the palette's purpose.
pub fn palette(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    if app.palette.is_none() && ui.shortcut_pressed(cpui::Shortcut::command('k')) {
        it.open_palette = true;
    }
    // The rest of the keyboard map — the hands stay on the keys.
    if app.palette.is_none() {
        if ui.shortcut_pressed(cpui::Shortcut::command('n')) {
            it.new_session = true;
        }
        if ui.shortcut_pressed(cpui::Shortcut::command('b')) {
            it.toggle_sidebar = true;
        }
        if ui.shortcut_pressed(cpui::Shortcut::command('i')) {
            it.toggle_inspector = true;
        }
    }
    if it.open_palette && app.palette.is_none() {
        app.palette = Some(PaletteState::default());
        ui.open_dialog("palette");
    }
    let Some(state) = app.palette.as_ref() else { return };
    let needle = state.filter.to_lowercase();
    let matches_needle = |s: &str| needle.is_empty() || s.to_lowercase().contains(&needle);
    let mut entries: Vec<PaletteEntry> = Vec::new();
    for w in app.fleet_workspaces.iter().filter(|w| w.status != WorkspaceStatus::Archived) {
        if matches_needle(&w.name) {
            let (dot, state) = workspace_dot(app, w);
            let meta = if state.is_empty() { lane_label(w.lane).to_string() } else { format!("{} · {state}", lane_label(w.lane)) };
            entries.push(PaletteEntry::Workspace { id: w.id.clone(), name: w.name.clone(), meta, dot });
        }
    }
    for s in &app.sessions {
        let title = session_title(s);
        if !needle.is_empty() && matches_needle(&title) {
            entries.push(PaletteEntry::Session { id: s.id.clone(), title });
        }
    }
    let mode_action = match app.active_workspace_surface() {
        crate::app::WorkspaceSurface::Design => ("Режим дизайна", IconName::Palette, PaletteAction::Design),
        crate::app::WorkspaceSurface::Video => ("Режим видео", IconName::Film, PaletteAction::Video),
        crate::app::WorkspaceSurface::Game3d => ("Режим игры", IconName::Package, PaletteAction::Game3d),
        crate::app::WorkspaceSurface::Code => ("Режим IDE", IconName::Code, PaletteAction::Editor),
    };
    let actions = [
        ("Новая сессия", IconName::Edit, PaletteAction::NewSession),
        ("Новый workspace", IconName::Plus, PaletteAction::NewWorkspace),
        ("Знания", IconName::Lightbulb, PaletteAction::Vault),
        ("Студии", IconName::Palette, PaletteAction::Studios),
        ("Ревью изменений", IconName::ShieldCheck, PaletteAction::Review),
        mode_action,
        ("Режим чата", IconName::MessageSquare, PaletteAction::Chat),
        ("Настройки", IconName::Settings, PaletteAction::Settings),
        ("Инспектор: показать / скрыть", IconName::PanelRight, PaletteAction::Inspector),
        ("Тема: светлая / тёмная", IconName::Contrast, PaletteAction::Theme),
    ];
    for (label, icon, run) in actions {
        if matches_needle(label) {
            entries.push(PaletteEntry::Action { label, icon, run });
        }
    }
    entries.truncate(14);

    let mut close = ui.key_pressed(cpui::Key::Escape) || ui.dialog_dismissed("palette");
    let mut chosen: Option<PaletteEntry> = None;
    let tk = tokens(ui);
    let t = ui.theme();
    if let Some(state) = app.palette.as_mut() {
        if ui.key_pressed(cpui::Key::Down) && !entries.is_empty() {
            state.index = (state.index + 1) % entries.len();
        }
        if ui.key_pressed(cpui::Key::Up) && !entries.is_empty() {
            state.index = (state.index + entries.len() - 1) % entries.len();
        }
        state.index = state.index.min(entries.len().saturating_sub(1));
        state.shown = entries
            .iter()
            .map(|e| match e {
                PaletteEntry::Workspace { name, .. } => name.clone(),
                PaletteEntry::Session { title, .. } => title.clone(),
                PaletteEntry::Action { label, .. } => label.to_string(),
            })
            .collect();
        ui.dialog("palette").children(|ui| {
            ui.column().w_fill().gap(8).children(|ui| {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.icon(IconName::Search).size(16).text_color(tk.faint);
                    let before = state.filter.clone();
                    // Enter is the input's own submission — asking the frame
                    // for the key would lose to the input consuming it first.
                    if ui
                        .text_input(&mut state.filter)
                        .placeholder("Перейти к workspace, сессии или действию…")
                        .w_fill()
                        .autofocus()
                        .submitted()
                    {
                        chosen = entries.get(state.index).cloned();
                    }
                    if state.filter != before {
                        state.index = 0;
                    }
                });
                ui.column().w_fill().h(1).bg(t.border).children(|_| {});
                if entries.is_empty() {
                    ui.row().w_fill().p(16).justify_center().children(|ui| {
                        ui.text("Ничего не найдено").text_sm().text_color(tk.faint);
                    });
                }
                let mut current = state.index;
                ui.column().w_fill().gap(1).children(|ui| {
                    for (i, e) in entries.iter().enumerate() {
                        let resp = match e {
                            PaletteEntry::Workspace { name, meta, dot, .. } => {
                                let bitmap = widgets::dot_bitmap(ui, *dot);
                                ui.sidebar_item(&mut current, i, name).icon(&bitmap).badge(meta).response()
                            }
                            PaletteEntry::Session { title, .. } => {
                                ui.sidebar_item(&mut current, i, title).icon(IconName::MessageSquare).badge("сессия").response()
                            }
                            PaletteEntry::Action { label, icon, .. } => {
                                ui.sidebar_item(&mut current, i, *label).icon(*icon).badge("действие").response()
                            }
                        };
                        if resp.clicked() {
                            chosen = Some(e.clone());
                        }
                    }
                });
                state.index = current;
                ui.row().w_fill().gap(12).pt(4).items_center().children(|ui| {
                    ui.kbd("↑↓");
                    ui.text("выбор").text_size(11).text_color(tk.faint);
                    ui.kbd("Enter");
                    ui.text("перейти").text_size(11).text_color(tk.faint);
                    ui.kbd("Esc");
                    ui.text("закрыть").text_size(11).text_color(tk.faint);
                });
            });
        });
    }
    if let Some(e) = chosen {
        close = true;
        match e {
            PaletteEntry::Workspace { id, .. } => it.clicked_workspace = Some(id),
            PaletteEntry::Session { id, .. } => it.clicked_session = Some(id),
            PaletteEntry::Action { run, .. } => match run {
                PaletteAction::NewSession => it.new_session = true,
                PaletteAction::NewWorkspace => it.new_ws = true,
                PaletteAction::Vault => it.vault_toggle = true,
                PaletteAction::Studios => it.studio_page = Some(crate::studio_view::StudioPage::Hub),
                PaletteAction::Review => it.studio_page = Some(crate::studio_view::StudioPage::Review),
                PaletteAction::Editor => it.view_mode = Some(crate::app::ViewMode::Editor),
                PaletteAction::Design => it.view_mode = Some(crate::app::ViewMode::Design),
                PaletteAction::Video => it.view_mode = Some(crate::app::ViewMode::Video),
                PaletteAction::Game3d => it.view_mode = Some(crate::app::ViewMode::Game3d),
                PaletteAction::Chat => it.view_mode = Some(crate::app::ViewMode::Chat),
                PaletteAction::Settings => it.open_settings = true,
                PaletteAction::Inspector => it.toggle_inspector = true,
                PaletteAction::Theme => it.appearance = Some(if tk.dark { "light" } else { "dark" }),
            },
        }
    }
    if close {
        app.palette = None;
        ui.close_dialog("palette");
    }
}

/// Main column content for an active conversation.
///
/// The transcript is a virtual list: only rows near the viewport are built
/// each frame, whatever the session's length — a 2000-message history
/// costs what a screenful costs. Rows measure their own height (variable
/// height list) and the list sticks to its end like a chat should, until
/// the user scrolls up to read.
pub fn conversation(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let turn_active = app.turn_active;
    let show_working = turn_active
        && !matches!(app.items.last(), Some(DisplayItem::Tool { status: crate::transcript::ToolStatus::Running, .. }));
    let n = app.items.len();
    // One leading spacer row, the items, one trailing row (working line
    // or breathing room above the composer).
    let count = n + 2;
    let items = &app.items;
    let list = ui
        .list(count)
        .estimated_row_height(72)
        .fill()
        .stick_to_end()
        .show(|ui, row| {
            ui.row().w_fill().justify_center().px(24).children(|ui| {
                ui.column().w_fill().max_w(theme::CONTENT_MAX_W).py(5).children(|ui| {
                    if row == 0 {
                        ui.column().h(10).children(|_| {});
                    } else if row <= n {
                        crate::transcript::render_item(ui, &items[row - 1]);
                    } else if show_working {
                        crate::transcript_view::working_indicator(ui);
                    } else {
                        ui.column().h(12).children(|_| {});
                    }
                });
            });
        });
    if app.scroll_needed {
        ui.scroll_to_row(&list, count - 1);
        app.scroll_needed = false;
    }
    let pending = app.pending_permission.clone();
    ui.row().w_fill().justify_center().px(20).pb(14).children(|ui| {
        ui.column().w_fill().max_w(theme::COMPOSER_MAX_W).gap(10).children(|ui| {
            if let Some(req) = &pending {
                permission_card(ui, req, it);
            }
            composer(ui, app, it);
        });
    });
}
