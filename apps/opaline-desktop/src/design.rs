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

/// The composite revision — everything the painted surface depends on.
/// Notes deliberately ride in neither hash (they never burn into pixels);
/// the cost story lives in composite_revision. Pure for both preview
/// paths: the static capped surface and the live fill surface gate their
/// expensive composite on exactly this.
pub(crate) fn shot_revision(st: &crate::studio_view::StudioState) -> u64 {
    // The mode is composite-visible truth: browse mode hides the marks,
    // and a repaint gated on everything-but-the-mode would never show it.
    let mut rev = st.shot_generation.wrapping_mul(0x100000001b3).wrapping_add(st.browse_mode as u64);
    for a in &st.annotations {
        rev = rev.wrapping_mul(31).wrapping_add(a.number as u64);
        match a.shape {
            crate::annotate::AnnShape::Region(x1, y1, x2, y2) => {
                for v in [x1, y1, x2, y2] { rev = rev.wrapping_mul(31).wrapping_add(v.to_bits() as u64); }
            }
            crate::annotate::AnnShape::Point(x, y) => {
                for v in [x, y] { rev = rev.wrapping_mul(31).wrapping_add(v.to_bits() as u64); }
            }
            crate::annotate::AnnShape::Move { rect, dx, dy } => {
                for v in [rect.0, rect.1, rect.2, rect.3, dx, dy] { rev = rev.wrapping_mul(31).wrapping_add(v.to_bits() as u64); }
            }
        }
    }
    if let Some(drag) = st.ann_drag {
        let ((x1, y1), (x2, y2)) = drag.positions();
        let mut vals = vec![x1, y1, x2, y2];
        if let crate::annotate::AnnDrag::Move { rect, .. } = drag {
            vals.extend([rect.0, rect.1, rect.2, rect.3]);
        }
        for v in vals { rev = rev.wrapping_mul(31).wrapping_add(v.to_bits() as u64); }
    }
    if let Some(r) = st.smart_hover {
        for v in [r.0, r.1, r.2, r.3] { rev = rev.wrapping_mul(31).wrapping_add(v.to_bits() as u64); }
    }
    rev
}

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

/// The gesture layer over the shot surface. A press inside the area
/// begins a drag; while held, the current end tracks the pointer —
/// clamped at the edges, so overshooting means the edge rather than a
/// dead gesture. Release classifies: sub-threshold jitter is a point,
/// anything larger a region. Numbers are sequential and renumber on
/// deletion, so the badge on the pixels and the number in the compiled
/// feedback can never disagree.
pub(crate) fn handle_annotation_input(
    ui: &mut Ui<'_>,
    app: &mut OpalineApp,
    resp: &cpui::Response,
    img_w: u32,
    img_h: u32,
) {
    let rect = resp.rect();
    // First frame: no layout yet — gestures before a real rect would
    // land in a zero-sized mapping and corrupt coordinates.
    if rect.w <= 1.0 || rect.h <= 1.0 {
        return;
    }
    let image_rect = (rect.x, rect.y, rect.w, rect.h);
    let image_size = (img_w, img_h);
    let st = &mut app.studio_state;

    // Browse mode: the surface is a browser window, not a canvas. Every
    // gesture forwards to the live page in image pixels — which ARE css
    // pixels at DSF 1, the same coordinate honesty the annotation layer
    // runs on. The page does its own hit-testing, hovering, scrolling:
    // clicks navigate, drags select, wheels scroll for real.
    // The freeze doctrine, live edition: while any mark exists the page
    // must not move under it. Edge-triggered inside — a steady state
    // costs nothing on the wire.
    crate::studio_view::sync_live_freeze(st);
    // Browse means nothing without a browser — the static path's surface
    // is annotation-only no matter what the toggle remembers.
    if st.browse_mode && st.live.is_some() {
        let pos = ui.pointer();
        let pressed = resp.pressed();
        let released = resp.released();
        let hovered = resp.hovered();
        let scroll = ui.input().scroll;
        // One borrow past the gesturing: the command sender is a cheap
        // clone, the state mutation is just the press-edge memory.
        let cmd = st.live.as_ref().map(|l| l.cmd.clone());
        if let Some(cmd) = cmd {
            use opaline_studio::live::LiveCommand as Lc;
            if let Some(p) = pos {
                if let Some((x, y)) = crate::annotate::panel_to_image(p, image_rect, image_size) {
                    // Hover granularity 50ms: paint-rate forwarding (60+/s)
                    // makes every hover a damage frame which makes a repaint
                    // which makes a move — a feedback lag storm on a CPU
                    // rasterizer. Held drags bypass the throttle because
                    // continuity IS the gesture (selections, drag-scrolls).
                    let slow = st.browse_move_at.map_or(true, |t| t.elapsed().as_millis() >= 50);
                    if st.browse_down || slow {
                        st.browse_move_at = Some(std::time::Instant::now());
                        let _ = cmd.send(Lc::MouseMove { x: x as f64, y: y as f64 });
                    }
                    if pressed && !st.browse_down {
                        st.browse_down = true;
                        let _ = cmd.send(Lc::MouseDown { x: x as f64, y: y as f64 });
                    }
                    if scroll != 0.0 && hovered {
                        // cpui scroll is logical pixels down-positive;
                        // CDP mouseWheel is the same sign convention.
                        let _ = cmd.send(Lc::Wheel { x: x as f64, y: y as f64, delta_x: 0.0, delta_y: scroll as f64 });
                    }
                }
            }
            if released || (!pressed && st.browse_down) {
                st.browse_down = false;
                if let Some(p) = pos {
                    if let Some((x, y)) = crate::annotate::panel_to_image(p, image_rect, image_size) {
                        let _ = cmd.send(Lc::MouseUp { x: x as f64, y: y as f64 });
                    }
                }
            }
        }
        return;
    }

    let pressed = resp.pressed();
    let pos = ui.pointer();

    if pressed {
        // A drag owns the surface — the hover highlight would fight the
        // draft visually.
        st.smart_hover = None;
        match (st.ann_drag, pos) {
            // The press edge: inside the surface starts a gesture, and
            // the press point decides its kind — on a detected element
            // the drag is an explode, on empty pixels a marquee. No
            // mode switch: the grammar design tools taught everyone.
            (None, Some(p)) => {
                if let Some(start) = crate::annotate::panel_to_image(p, image_rect, image_size) {
                    let hit = crate::smart_select::hierarchy_at(&st.smart_candidates, start.0, start.1)
                        .first()
                        .map(|&i| st.smart_candidates[i].rect);
                    st.ann_drag = Some(match hit {
                        Some(rect) => crate::annotate::AnnDrag::Move { rect, start, cur: start },
                        None => crate::annotate::AnnDrag::Region { start, cur: start },
                    });
                }
            }
            // Held: track, clamped — the gesture survives leaving the area.
            (Some(drag), Some(p)) => {
                let cur = crate::annotate::panel_to_image_clamped(p, image_rect, image_size);
                st.ann_drag = Some(match drag {
                    crate::annotate::AnnDrag::Region { start, .. } => crate::annotate::AnnDrag::Region { start, cur },
                    crate::annotate::AnnDrag::Move { rect, start, .. } => crate::annotate::AnnDrag::Move { rect, start, cur },
                });
            }
            _ => {}
        }
    } else if let Some(drag) = st.ann_drag.take() {
        // Released — anywhere. The gesture completes with what it has.
        let (start, end) = drag.positions();
        let mut shape = crate::annotate::classify_gesture(start, end);
        match drag {
            crate::annotate::AnnDrag::Move { rect, .. } => {
                // Sub-threshold jitter on an element was never a move —
                // it is a click, and clicks snap. Past the threshold the
                // displacement IS the annotation: original bounds plus
                // the dragged delta, never a target rectangle.
                let dx = end.0 - start.0;
                let dy = end.1 - start.1;
                if dx.hypot(dy) >= crate::annotate::CLICK_DRAG_THRESHOLD {
                    shape = crate::annotate::AnnShape::Move { rect, dx, dy };
                }
                // else: fall through to the click classification below —
                // the snap logic picks the same element's bounds.
            }
            crate::annotate::AnnDrag::Region { .. } => {}
        }
        // The snap: a click landing on a detected element means THAT
        // element — its exact bounds replace the point, because the
        // user pointing at a button never means a pixel in its middle.
        // Freehand drags, completed moves and clicks on structure-less
        // pixels are untouched — smart select is an assist, never a mode.
        if matches!(shape, crate::annotate::AnnShape::Point(..)) && !st.smart_candidates.is_empty() {
            let inside = crate::smart_select::hierarchy_at(&st.smart_candidates, start.0, start.1);
            if let Some(&innermost) = inside.first() {
                shape = crate::annotate::AnnShape::Region(
                    st.smart_candidates[innermost].rect.0,
                    st.smart_candidates[innermost].rect.1,
                    st.smart_candidates[innermost].rect.2,
                    st.smart_candidates[innermost].rect.3,
                );
            }
        }
        let number = st.annotations.len() + 1;
        st.annotations.push(crate::annotate::Annotation { number, shape, note: String::new() });
    } else {
        // No gesture in flight: the hover highlight tracks the pointer.
        // Innermost first — the most specific element is the most likely
        // intent, and the nesting walk is the hierarchy's refinement.
        st.smart_hover = match pos {
            Some(p) if !st.smart_candidates.is_empty() => {
                match crate::annotate::panel_to_image(p, image_rect, image_size) {
                    Some((x, y)) => {
                        let inside = crate::smart_select::hierarchy_at(&st.smart_candidates, x, y);
                        inside.first().map(|&i| st.smart_candidates[i].rect)
                    }
                    None => None,
                }
            }
            _ => None,
        };
    }
}

/// The strip under the shot: one row per annotation — its number restated
/// (the badge lives on the pixels), the note input, a delete — then the
/// submit row. The submit compiles the structured feedback and attaches
/// the annotated shot; clearing is explicit, never implicit.
pub(crate) fn annotation_strip(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let tk = tokens(ui);
    let count = app.studio_state.annotations.len();
    if count == 0 {
        return;
    }
    // Mutations collect into intents and apply AFTER the frame is built:
    // removing a row mid-build would invalidate the indices the rest of
    // the loop is still rendering against.
    let mut clear = false;
    let mut remove_idx: Option<usize> = None;
    ui.column().w_fill().gap(6).pt(6).children(|ui| {
        ui.row().w_fill().items_center().children(|ui| {
            ui.text(format!("разметка · {count}")).text_size(11).text_color(tk.faint);
            ui.spacer();
            if ui.button("Очистить").icon(IconName::Eraser).small().ghost().clicked() {
                clear = true;
            }
        });
        for i in 0..count {
            let number = app.studio_state.annotations[i].number;
            let kind = match app.studio_state.annotations[i].shape {
                crate::annotate::AnnShape::Region(..) => "область",
                crate::annotate::AnnShape::Point(..) => "точка",
                crate::annotate::AnnShape::Move { .. } => "сдвиг",
            };
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text(format!("{number}")).text_size(11).font_semibold().text_color(tk.accent);
                ui.text(kind).text_size(10).text_color(tk.faint);
                ui.text_input(&mut app.studio_state.annotations[i].note)
                    .w_fill()
                    .placeholder("что здесь не так / что должно быть");
                if ui.button("удалить метку").icon(IconName::Close).icon_only().ghost().small()
                    .tooltip("Удалить метку").clicked()
                {
                    remove_idx = Some(i);
                }
            });
        }
        let label = format!("Отправить агенту · {count}");
        if ui.button(label).icon(IconName::Send).primary().w_fill().clicked() {
            it.design_annotate_submit = true;
        }
        ui.text("Снимок с разметкой уйдёт картинкой, координаты и заметки — текстом. Автоснимок остановлен, пока есть метки.")
            .text_size(10)
            .text_color(tk.faint)
            .line_height(15);
    });
    // Applied after the build. Renumber on removal: badges burn the
    // number into pixels and the feedback text repeats it — a gap would
    // read as a lost annotation on both sides of the channel.
    if clear {
        app.studio_state.annotations.clear();
    } else if let Some(i) = remove_idx {
        if i < app.studio_state.annotations.len() {
            app.studio_state.annotations.remove(i);
            for (n, a) in app.studio_state.annotations.iter_mut().enumerate() {
                a.number = n + 1;
            }
        }
    }
}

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
        // The input-routing toggle rides only with a live browser — in
        // the static path every mode is annotate, because a dead capture
        // cannot be browsed. The detect flip rides an intent-style flag
        // instead of a direct call: the borrow of studio_state cannot
        // reach back into app mid-layout.
        let mut want_detect = false;
        {
            let st = &mut app.studio_state;
            if st.live.is_some() {
                let mut browse = st.browse_mode;
                let flipped = ui
                    .segmented(&mut browse)
                    .small()
                    .aria_label("Режим превью")
                    .children(|g| {
                        g.item(true, "Листать").icon(IconName::Globe);
                        g.item(false, "Разметка").icon(IconName::Eraser);
                    });
                if flipped {
                    st.browse_mode = browse;
                    // Switching INTO annotate mode owns the page now — the
                    // press-edge memory of the other grammar must not leak.
                    st.browse_down = false;
                    st.ann_drag = None;
                    want_detect = !browse;
                }
            }
        }
        // The honest speedometer: what the wire delivers vs what the user
        // feels — the difference IS the render cost, finally visible.
        if app.studio_state.live.is_some() && app.studio_state.live_fps > 0 {
            ui.text(format!("{} fps", app.studio_state.live_fps)).text_size(11).text_color(tk.faint).mono();
        }
        if want_detect {
            // Smart select is an annotate-mode feature — and this flip is
            // exactly when it is needed. Detection runs off-thread on the
            // panel's own bitmap: the pixels are already here, no wire
            // round-trip at all.
            crate::studio_view::detect_candidates_async(app);
        }
        // The device switcher belongs to the static path — in live mode
        // the panel IS the device, and offering fixed widths would fight
        // the edge-matching below. (Responsive testing in live mode is
        // the honest kind: resize the window.)
        let live_on = app.studio_state.live.is_some();
        let st = &mut app.studio_state;
        let mut vp = st.design_viewport;
        let changed = !live_on && ui.segmented(&mut vp).small().aria_label("Устройство").children(|g| {
            g.item(VIEWPORTS[0], "390").icon(IconName::Smartphone);
            g.item(VIEWPORTS[1], "768").icon(IconName::Tablet);
            g.item(VIEWPORTS[2], "1280").icon(IconName::Monitor);
        });
        if changed {
            st.design_viewport = vp;
            // The image resizes with the viewport and annotations live
            // in image pixels — keeping them across a width change would
            // silently rescale every coordinate into a lie.
            st.annotations.clear();
            st.ann_drag = None;
            st.smart_hover = None;
            it.design_shot = true;
        }
        // In live mode the camera button is a reload — the page already
        // IS current; what a manual refresh means there is re-running the
        // document, not re-capturing dead pixels.
        let live_active = app.studio_state.live.is_some();
        let label = if live_active { "Обновить" } else { "Снимок" };
        if ui.button(label).icon(IconName::Camera).small().outline().loading(app.studio_state.shot_busy).clicked() {
            if live_active {
                if let Some(live) = &app.studio_state.live {
                    let _ = live.cmd.send(opaline_studio::live::LiveCommand::Reload);
                }
            } else {
                it.design_shot = true;
            }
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
    // Live mode owns the panel wholesale. No scroll container: the page
    // scrolls INSIDE itself — the wheel is forwarded, and an outer
    // scroller double-scrolls every gesture. No height cap, no upscale
    // ban: the browser viewport edge-matches the panel below, pixels
    // converge to 1:1 and there is nothing left to crop — the width and
    // height complaint dies at the root instead of in fit math.
    let live_mode = app.studio_state.live.is_some();
    let shot_here = matches!(&app.studio_state.shot, Some((r, _)) if r == &app.workspace_path);
    if live_mode && shot_here {
        ui.column().w_fill().h_fill().px(12).py(8).children(|ui| {
            let (img_w, img_h) = match &app.studio_state.shot {
                Some((_, bmp)) => bmp.size(),
                None => (1, 1),
            };
            let rev = shot_revision(&app.studio_state);
            let resp = ui
                .custom_area(crate::app::SHOT_AREA_TAG, cpui::Sizing::FILL, cpui::Sizing::FILL)
                .track_pointer()
                .revision(rev)
                .aria_label("живая страница — в режиме «Листать» клики и колесо уходят в браузер")
                .response();
            // The viewport IS the panel — edge-triggered matching, WIDTH
            // ONLY after the first measure. The strip-eats-height loop
            // is not theoretical: two annotation rows cost 167px of panel
            // height, the rematch fired, the clear ate the user's marks
            // — «кликаю на другое, первая удаляется». Height matching at
            // strip rate is the loop's fuel no matter the threshold, so
            // height re-matches only alongside a width change (a real
            // window resize). Vertical-only shifts rescale the image —
            // annotation geometry is proportional and stays honest. A
            // real viewport change relayouts the page, and coordinates
            // pinned to the old layout are lies — so they clear, the
            // same doctrine the device switcher runs.
            {
                let st = &mut app.studio_state;
                let r = resp.rect();
                let pw = r.w.round().max(1.0) as u32;
                let ph = r.h.round().max(1.0) as u32;
                if pw > 8 && ph > 8 {
                    let (ow, _) = st.live_panel;
                    let width_moved = ow != 0 && pw != ow;
                    if ow == 0 || width_moved {
                        st.live_panel = (pw, ph);
                        if let Some(live) = &st.live {
                            let _ = live.cmd.send(opaline_studio::live::LiveCommand::SetViewport { width: pw, height: ph });
                        }
                        if !st.annotations.is_empty() {
                            st.annotations.clear();
                            st.ann_drag = None;
                            st.smart_hover = None;
                        }
                    }
                }
            }
            crate::design::handle_annotation_input(ui, app, &resp, img_w, img_h);
            if dev_down {
                ui.text("dev-сервер остановлен — страница показывает прошлое состояние, не текущее")
                    .text_size(11)
                    .text_color(tk.warning);
            }
            crate::design::annotation_strip(ui, app, it);
        });
    } else {
    ui.scroll().w_fill().h_fill().children(|ui| {
        ui.row().w_fill().justify_center().py(16).children(|ui| {
            match &app.studio_state.shot {
                Some((root, bmp)) if root == &app.workspace_path => {
                    let (w, h) = bmp.size();
                    // Fit within the canvas, keep the device's aspect.
                    let max_w = ui.available_width() - 48.0;
                    let max_h = 640.0;
                    let scale = (max_w / w.max(1) as f32).min(max_h / h.max(1) as f32).min(1.0);
                    let disp_w = w as f32 * scale;
                    let disp_h = h as f32 * scale;
                    ui.column().items_center().gap(8).children(|ui| {
                        // The annotation surface. The pixels — composited
                        // with every badge — are drawn by App::paint; the
                        // area itself owns the gesture tracking. Revision
                        // folds everything the drawing depends on, so the
                        // expensive composite only happens on real change.
                        let rev = shot_revision(&app.studio_state);
                        let resp = ui
                            .custom_area(crate::app::SHOT_AREA_TAG, disp_w.max(1.0), disp_h.max(1.0))
                            .track_pointer()
                            .revision(rev)
                            .aria_label("снимок проекта — тяните для области, клик для точки")
                            .response();
                        crate::design::handle_annotation_input(ui, app, &resp, w, h);
                        if dev_down {
                            ui.text("dev-сервер остановлен — снимок показывает прошлое состояние, не текущее")
                                .text_size(11)
                                .text_color(tk.warning);
                        }
                        crate::design::annotation_strip(ui, app, it);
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
    }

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

