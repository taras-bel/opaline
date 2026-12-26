//! The game3d studio surface — the unified object-centric editor.
//!
//! Layout follows the design document: hierarchy left, live scene center,
//! chat right — the video editor's proven shell applied to the game chain.
//! Engines stay outside the window as processes; what the surface owns is
//! the state machine and the operations. Screenshots stand in for the
//! embedded viewport until the plugin bridge exists — they are the
//! measured-working visual channel.

use crate::app::OpalineApp;
use crate::shell::Intents;
use crate::theme::tokens;
use crate::widgets::section_label;
use opaline_game3d::object::GameObject;
use cpui::{IconName, Ui};
use opaline_studio::project::StudioProject;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};

/// Per-workspace studio state. Engines are process-heavy; nothing here is
/// rebuilt per frame — events arrive on the channel, the UI reads state.
pub struct Game3dEditorState {
    pub projects: HashMap<PathBuf, Game3dProjectState>,
    pub tx: Sender<Game3dEvent>,
    pub rx: Receiver<Game3dEvent>,
}

impl Default for Game3dEditorState {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self { projects: HashMap::new(), tx, rx }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EngineStatus {
    #[default]
    Offline,
    Starting,
    Online,
    Failed,
}

#[derive(Clone, Debug)]
pub struct SceneObjectRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub position: [f64; 3],
}

#[derive(Clone, Default)]
pub struct Game3dProjectState {
    pub engine: EngineStatus,
    pub engine_error: Option<String>,
    pub scene_objects: Vec<SceneObjectRow>,
    pub selected: Option<String>,
    pub screenshot: Option<cpui::Bitmap>,
    pub screenshot_inflight: bool,
    /// Operations feed — the honest alternative to spinners: builds take
    /// seconds to minutes, and the user watches the chain's links turn.
    pub log: Vec<String>,
    pub busy: bool,
    pub pos_input: String,
    pub project: Option<StudioProject>,
    pub project_probe_done: bool,
    /// The pose that rendered the last viewport frame — click-to-select
    /// projects objects through it.
    pub camera: Option<opaline_game3d::client::CameraPose>,
    /// The selected scene object's composite file (objects/<name>.object.json),
    /// loaded on selection — `(scene id, object)` so a stale file never
    /// masquerades as a different selection's state.
    pub object_json: Option<(String, opaline_game3d::object::GameObject)>,
    /// Buffer of the aspect editor's current text field (mass/pieces/
    /// strength — one editor at a time), the pos_input pattern.
    pub aspect_input: String,
}

pub enum Game3dEvent {
    EngineOnline { root: PathBuf },
    EngineFailed { root: PathBuf, error: String },
    SceneObjects { root: PathBuf, objects: Vec<SceneObjectRow> },
    Screenshot { root: PathBuf, png: Vec<u8>, camera: Option<opaline_game3d::client::CameraPose> },
    Log { root: PathBuf, line: String },
    Busy { root: PathBuf, busy: bool },
}

// ─────────────────────── app-level operations ───────────────────────
// Methods on OpalineApp — the video editor's discipline: each spawns on
// the wiring runtime and wakes the UI when the answer arrives.

impl OpalineApp {
    pub(crate) fn game3d_state(&self, root: &Path) -> Option<&Game3dProjectState> {
        self.game3d.projects.get(root)
    }

    pub(crate) fn ensure_game3d_backend(&mut self, root: &Path) {
        let state = self.game3d.projects.entry(root.to_path_buf()).or_default();
        if state.engine != EngineStatus::Offline || state.busy {
            return;
        }
        state.engine = EngineStatus::Starting;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::boot_and_list(&root).await {
                Ok(objects) => {
                    let _ = tx.send(Game3dEvent::EngineOnline { root: root.clone() });
                    let _ = tx.send(Game3dEvent::SceneObjects { root, objects });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::EngineFailed { root, error: format!("{err:#}") });
                }
            }
            wake();
        });
    }

    pub(crate) fn request_game3d_screenshot(&mut self, root: &Path) {
        let state = self.game3d.projects.entry(root.to_path_buf()).or_default();
        if state.screenshot_inflight || state.engine != EngineStatus::Online {
            return;
        }
        state.screenshot_inflight = true;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::pull_screenshot(&root).await {
                Ok((png, camera)) => {
                    let _ = tx.send(Game3dEvent::Screenshot { root, png, camera });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root, line: format!("снимок: {err:#}") });
                }
            }
            wake();
        });
    }

    pub(crate) fn run_game3d_vertical_slice(&mut self, root: &Path) {
        let state = self.game3d.projects.entry(root.to_path_buf()).or_default();
        if state.busy {
            return;
        }
        state.busy = true;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let log = |line: &str| {
                let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: line.into() });
            };
            log("цепочка: меш → материал → окраска → импорт → спавн…");
            match crate::game3d_client::place_test_object(&root).await {
                Ok(id) => {
                    log(&format!("объект размещён: {id}"));
                    if let Ok(objects) = crate::game3d_client::list_scene(&root).await {
                        let _ = tx.send(Game3dEvent::SceneObjects { root: root.clone(), objects });
                    }
                }
                Err(err) => log(&format!("цепочка оборвалась: {err:#}")),
            }
            let _ = tx.send(Game3dEvent::Busy { root, busy: false });
            wake();
        });
    }

    pub(crate) fn run_game3d_verify(&mut self, root: &Path) {
        let state = self.game3d.projects.entry(root.to_path_buf()).or_default();
        if state.busy {
            return;
        }
        state.busy = true;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: "cargo check…".into() });
            match crate::game3d_client::verify_code(&root).await {
                Ok(()) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: "код компилируется".into() });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("ошибки компиляции: {err}") });
                }
            }
            let _ = tx.send(Game3dEvent::Busy { root, busy: false });
            wake();
        });
    }

    pub(crate) fn run_game3d_scaffold(&mut self, root: &Path) {
        let state = self.game3d.projects.entry(root.to_path_buf()).or_default();
        if state.busy {
            return;
        }
        state.busy = true;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::scaffold_project(&root, "game").await {
                Ok(path) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("проект скаффолднут: {}", path.display()) });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("скаффолд: {err:#}") });
                }
            }
            let _ = tx.send(Game3dEvent::Busy { root, busy: false });
            wake();
        });
    }

    pub(crate) fn apply_game3d_transform(&mut self, root: &Path, id: String, position: [f64; 3]) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::set_position(&root, &id, position).await {
                Ok(()) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("{id} перенесён") });
                    if let Ok(objects) = crate::game3d_client::list_scene(&root).await {
                        let _ = tx.send(Game3dEvent::SceneObjects { root: root.clone(), objects });
                    }
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root, line: format!("перенос: {err:#}") });
                }
            }
            wake();
        });
    }

    /// Drain pending events into state — the shell calls once per frame.
    pub(crate) fn poll_game3d(&mut self) -> bool {
        let events: Vec<Game3dEvent> = self.game3d.rx.try_iter().collect();
        if events.is_empty() {
            return false;
        }
        for event in events {
            match event {
                Game3dEvent::EngineOnline { root } => {
                    let state = self.game3d.projects.entry(root).or_default();
                    state.engine = EngineStatus::Online;
                    state.engine_error = None;
                    state.log.push("движок в сети".into());
                }
                Game3dEvent::EngineFailed { root, error } => {
                    let state = self.game3d.projects.entry(root).or_default();
                    state.engine = EngineStatus::Failed;
                    state.engine_error = Some(error.clone());
                    state.log.push(format!("движок: {error}"));
                    state.busy = false;
                }
                Game3dEvent::SceneObjects { root, objects } => {
                    self.game3d.projects.entry(root).or_default().scene_objects = objects;
                }
                Game3dEvent::Screenshot { root, png, camera } => {
                    if let Ok(img) = image::load_from_memory(&png) {
                        let rgba = img.to_rgba8();
                        let (w, h) = rgba.dimensions();
                        let state = self.game3d.projects.entry(root.clone()).or_default();
                        state.screenshot = cpui::Bitmap::from_rgba(w, h, rgba.into_raw());
                        if let Some(pose) = camera {
                            state.camera = Some(pose);
                        }
                    }
                    if let Some(state) = self.game3d.projects.get_mut(&root) {
                        state.screenshot_inflight = false;
                    }
                }
                Game3dEvent::Log { root, line } => {
                    let state = self.game3d.projects.entry(root).or_default();
                    state.log.push(line);
                    if state.log.len() > 200 {
                        state.log.drain(..100);
                    }
                }
                Game3dEvent::Busy { root, busy } => {
                    self.game3d.projects.entry(root).or_default().busy = busy;
                }
            }
        }
        true
    }
}

// ────────────────────────────── the view ──────────────────────────────

pub fn game3d_view(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let root = app.workspace_path.clone();
    let is_game3d = app.active_workspace_surface() == crate::app::WorkspaceSurface::Game3d;
    if is_game3d {
        {
            let state = app.game3d.projects.entry(root.clone()).or_default();
            if !state.project_probe_done {
                state.project = StudioProject::open(&root).ok();
                state.project_probe_done = true;
            }
        }
    }
    let project = app.game3d.projects.get(&root).and_then(|s| s.project.clone());
    let state = app.game3d_state(&root).cloned();
    let tk = tokens(ui);
    let t = ui.theme();

    ui.row().w_fill().h_fill().children(|ui| {
        // ── left: hierarchy ──
        ui.column().w(280).h_fill().bg(tk.sidebar).children(|ui| {
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().p(12).gap(4).children(|ui| {
                    section_label(ui, "Сцена");
                    let Some(state) = &state else {
                        ui.text("нет состояния").text_size(12).text_color(tk.faint);
                        return;
                    };
                    if project.is_none() {
                        ui.text("Не game3d-проект").text_sm().font_semibold();
                        ui.text("Режим работает в game3d-проекте студии — создайте его в Студиях.").text_size(12).text_color(tk.faint).line_height(18);
                        return;
                    }
                    if state.scene_objects.is_empty() {
                        ui.text(if state.engine == EngineStatus::Online { "сцена пуста" } else { "движок выключен" }).text_size(12).text_color(tk.faint);
                    }
                    for obj in &state.scene_objects {
                        let selected = state.selected.as_deref() == Some(obj.id.as_str());
                        let label = if selected { format!("▶ {}", obj.name) } else { obj.name.clone() };
                        if ui.button(&label).small().outline().disabled(selected).clicked() {
                            let obj_id = obj.id.clone();
                            if let Some(state) = app.game3d.projects.get_mut(&root) {
                                state.object_json = load_object_json(&root, Some(obj));
                                state.selected = Some(obj_id.clone());
                            }
                            app.game3d_select(&root, &obj_id);
                        }
                    }

                    // inspector seed: transform of the selected object, applied live
                    if let Some(sel) = state.selected.clone() {
                        if let Some(obj) = state.scene_objects.iter().find(|o| o.id == sel) {
                            let obj = obj.clone();
                            ui.row().h(8).children(|_| {});
                            section_label(ui, "Инспектор");
                            ui.text(&obj.name).text_sm().font_semibold();
                            ui.text(format!("{} · {}", obj.kind, obj.id)).text_size(11).text_color(tk.faint);
                            let mut buf = if state.pos_input.is_empty() {
                                format!("{:.2}, {:.2}, {:.2}", obj.position[0], obj.position[1], obj.position[2])
                            } else {
                                state.pos_input.clone()
                            };
                            ui.text("позиция x, y, z").text_size(11).text_color(tk.faint);
                            ui.text_input(&mut buf).w_fill();
                            if buf != state.pos_input {
                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                    st.pos_input = buf.clone();
                                }
                            }
                            if ui.button("Применить").small().outline().disabled(state.engine != EngineStatus::Online).clicked() {
                                let parts: Vec<f64> = buf.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                                if parts.len() == 3 {
                                    app.apply_game3d_transform(&root, obj.id.clone(), [parts[0], parts[1], parts[2]]);
                                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                                        st.pos_input.clear();
                                    }
                                }
                            }
                        }
                    }

                    // composite aspects — what this object IS beyond the
                    // transform; absent file = engine-only object, sections
                    // list only what the file actually carries (the
                    // inspector never renders a fixed superset)
                    if let Some((sel_id, object)) = state.object_json.clone() {
                        if Some(sel_id.as_str()) == state.selected.as_deref() {
                            ui.row().h(8).children(|_| {});
                            section_label(ui, "Состав объекта");
                            ui.text(&object.id).text_sm().font_semibold();
                            if let Some(model) = &object.model {
                                ui.text(format!("модель: {model}")).text_size(11).text_color(tk.faint);
                            }
                            if !object.materials.is_empty() {
                                ui.text(format!("материалы: {}", object.materials.len())).text_size(11).text_color(tk.faint);
                            }
                            if let Some(surf) = &object.surface {
                                ui.text(format!("поверхность: износ {:.2}", surf.wear)).text_size(11).text_color(tk.faint);
                            }
                            if let Some(phys) = &object.physics {
                                ui.text(format!("физика: {:.1} кг, {}", phys.mass, phys.collider)).text_size(11).text_color(tk.faint);
                                // In-place editing: the file is canonical, so
                                // the write IS the change (the asset graph
                                // realizes it on the next build).
                                let mut buf = if state.aspect_input.is_empty() {
                                    format!("{:.1}", phys.mass)
                                } else {
                                    state.aspect_input.clone()
                                };
                                ui.row().gap(6).children(|ui| {
                                    ui.text_input(&mut buf).w(90.0);
                                    if ui.button("масса, кг").small().outline().clicked() {
                                        if let Ok(mass) = buf.trim().parse::<f64>() {
                                            if mass > 0.0 {
                                                app.game3d_edit_aspect(&root, &sel_id, AspectEdit::Mass(mass));
                                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                                    st.aspect_input.clear();
                                                }
                                            }
                                        }
                                    }
                                });
                                if buf != state.aspect_input {
                                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                                        st.aspect_input = buf;
                                    }
                                }
                            }
                            if let Some(dest) = &object.destruction {
                                ui.text(format!("разрушение: {} · {} осколков", dest.preset, dest.pieces)).text_size(11).text_color(tk.faint);
                                let mut buf = if state.aspect_input.is_empty() {
                                    format!("{} {:.0}", dest.pieces, dest.strength)
                                } else {
                                    state.aspect_input.clone()
                                };
                                ui.row().gap(6).children(|ui| {
                                    ui.text_input(&mut buf).w(90.0);
                                    if ui.button("осколки прочность").small().outline().clicked() {
                                        let mut parts = buf.split_whitespace();
                                        let pieces = parts.next().and_then(|p| p.parse::<u32>().ok());
                                        let strength = parts.next().and_then(|p| p.parse::<f64>().ok());
                                        if let (Some(pieces), Some(strength)) = (pieces, strength) {
                                            if pieces > 0 && strength > 0.0 {
                                                app.game3d_edit_aspect(
                                                    &root,
                                                    &sel_id,
                                                    AspectEdit::Fragments(pieces, strength),
                                                );
                                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                                    st.aspect_input.clear();
                                                }
                                            }
                                        }
                                    }
                                });
                                if buf != state.aspect_input {
                                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                                        st.aspect_input = buf;
                                    }
                                }
                            }
                            if !object.audio.is_empty() {
                                ui.text(format!("звуки: {}", object.audio.len())).text_size(11).text_color(tk.faint);
                            }
                            if !object.behavior.is_empty() {
                                ui.text(format!("поведение: {}", object.behavior.join(", "))).text_size(11).text_color(tk.faint);
                            }
                            ui.row().gap(6).children(|ui| {
                                if object.physics.is_none()
                                    && ui.button("+ физика").small().outline().clicked()
                                {
                                    app.game3d_add_aspect(&root, sel_id.clone(), Aspect::Physics);
                                }
                                if object.destruction.is_none()
                                    && ui.button("Разрушаемым").small().outline().clicked()
                                {
                                    app.game3d_add_aspect(&root, sel_id.clone(), Aspect::Destruction);
                                }
                            });
                        }
                    }
                });
            });
        });

        ui.column().w(1).h_fill().bg(t.border).children(|_| {});

        // ── center: viewport + actions + log ──
        ui.column().w_fill().h_fill().bg(t.background).children(|ui| {
            // action bar
            ui.row().w_fill().p(8).gap(8).children(|ui| {
                let Some(state) = &state else { return };
                let (label, color) = match state.engine {
                    EngineStatus::Offline => ("движок выключен", tk.faint),
                    EngineStatus::Starting => ("движок запускается…", tk.warning),
                    EngineStatus::Online => ("движок в сети", tk.success),
                    EngineStatus::Failed => ("движок: сбой", tk.danger),
                };
                ui.text(label).text_size(12).text_color(color);
                if state.busy {
                    ui.text("· работаю…").text_size(12).text_color(tk.faint);
                }
            });
            ui.row().w_fill().p(8).gap(8).children(|ui| {
                let engine_online = state.as_ref().map(|s| s.engine) == Some(EngineStatus::Online);
                let busy = state.as_ref().map(|s| s.busy).unwrap_or(false);
                if ui.button("Движок").icon(IconName::Play).small().clicked() && !busy {
                    app.ensure_game3d_backend(&root);
                }
                if ui.button("Снимок").icon(IconName::Camera).small().clicked() && engine_online {
                    app.request_game3d_screenshot(&root);
                }
                if ui.button("Тест-объект").icon(IconName::Package).small().clicked() && engine_online && !busy {
                    app.run_game3d_vertical_slice(&root);
                }
                if ui.button("Скаффолд").icon(IconName::Wrench).small().clicked() && !busy {
                    app.run_game3d_scaffold(&root);
                }
                if ui.button("Проверить код").icon(IconName::SquareCheck).small().clicked() && !busy {
                    app.run_game3d_verify(&root);
                }
                ui.spacer();
                if ui.button("Отменить").small().outline().disabled(!(engine_online && !busy)).clicked() {
                    app.game3d_undo(&root, false);
                }
                if ui.button("Вернуть").small().outline().disabled(!(engine_online && !busy)).clicked() {
                    app.game3d_undo(&root, true);
                }
            });
            ui.column().w(1).w_fill().h(1).bg(t.border).children(|_| {});

            // viewport — clicking a rendered object selects it: the pose
            // that drew the frame projects every scene object into screen
            // space and the nearest one wins (engine has no ray-pick MCP
            // tool; the projection mirrors the renderer's own).
            let picked: Option<String> = ui.column().w_fill().h_fill().p(8).children(|ui| {
                if let Some(bitmap) = state.as_ref().and_then(|s| s.screenshot.clone()) {
                    let w = ui.available_width().max(1.0);
                    let h = w * 9.0 / 16.0;
                    let (_, resp) = ui.column().size(w, h).children_with_response(|ui| {
                        ui.image(&bitmap).size(w, h).alt("кадр вьюпорта");
                    });
                    if resp.clicked() {
                        if let (Some(pose), Some((px, py))) = (
                            state.as_ref().and_then(|s| s.camera),
                            ui.pointer(),
                        ) {
                            let r = resp.rect();
                            if r.w > 1.0 && r.h > 1.0 {
                                let norm = ((px - r.x) / r.w, (py - r.y) / r.h);
                                let aspect = r.w / r.h;
                                let objects: Vec<opaline_game3d::client::SceneObject> = state
                                    .as_ref()
                                    .map(|s| {
                                        s.scene_objects
                                            .iter()
                                            .map(|o| opaline_game3d::client::SceneObject {
                                                id: o.id.clone(),
                                                name: o.name.clone(),
                                                kind: o.kind.clone(),
                                                position: o.position,
                                                ..Default::default()
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if let Some(hit) = pose.pick(norm, aspect, &objects, 0.06) {
                                    return Some(hit.id.clone());
                                }
                            }
                        }
                    }
                    None
                } else {
                    ui.column().w_fill().h_fill().justify_center().items_center().children(|ui| {
                        ui.icon(IconName::Camera).size(28).text_color(tk.faint);
                        ui.text("«Снимок» тянет кадр из живого редактора").text_size(12).text_color(tk.faint);
                    });
                    None
                }
            });
            if let Some(id) = picked {
                if let Some(st) = app.game3d.projects.get_mut(&root) {
                    st.object_json = load_object_json(&root, st.scene_objects.iter().find(|o| o.id == id));
                    st.selected = Some(id.clone());
                    st.log.push(format!("выбран: {id}"));
                }
                app.game3d_select(&root, &id);
            }

            // log
            ui.column().w_fill().h(150).p(8).children(|ui| {
                section_label(ui, "Операции");
                ui.scroll().w_fill().h_fill().children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        if let Some(state) = &state {
                            for line in state.log.iter().rev().take(40) {
                                ui.text(line).text_size(11).text_color(tk.faint);
                            }
                        }
                    });
                });
            });
        });

        ui.column().w(1).h_fill().bg(t.border).children(|_| {});

        // ── right: chat — the agent is the co-pilot of this surface ──
        ui.column().w(400).h_fill().children(|ui| {
            crate::shell::conversation(ui, app, it);
        });
    });
}

// ── selection + history ops ─────────────────────────────────────────

impl OpalineApp {
    /// Tell the engine which object the surface picked — the editor's own
    /// selection follows ours so its gizmo confirms the pick visually.
    pub(crate) fn game3d_select(&mut self, root: &Path, id: &str) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        let id = id.to_string();
        wiring.tokio.spawn(async move {
            if let Err(err) = crate::game3d_client::select(&root, &id).await {
                let _ = tx.send(Game3dEvent::Log { root, line: format!("выбор: {err:#}") });
            }
            wake();
        });
    }

    /// Global undo/redo through the engine's own history — one stack for
    /// every scene mutation regardless of which surface issued it.
    pub(crate) fn game3d_undo(&mut self, root: &Path, redo: bool) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let label = if redo { "redo" } else { "undo" };
            let result = if redo {
                crate::game3d_client::redo(&root).await
            } else {
                crate::game3d_client::undo(&root).await
            };
            match result {
                Ok(()) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: label.into() });
                    if let Ok(objects) = crate::game3d_client::list_scene(&root).await {
                        let _ = tx.send(Game3dEvent::SceneObjects { root: root.clone(), objects });
                    }
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root, line: format!("{label}: {err:#}") });
                }
            }
            wake();
        });
    }
}

/// The composite file for a scene object: `objects/<name>.object.json`
/// under the project root — name-keyed, exactly as the asset graph writes
/// them. Missing file is not an error: an engine-only object simply has
/// no aspects yet.
fn load_object_json(root: &Path, obj: Option<&SceneObjectRow>) -> Option<(String, GameObject)> {
    let obj = obj?;
    let path = root.join("objects").join(format!("{}.object.json", obj.name));
    let object = GameObject::load(&path).ok()?;
    Some((obj.id.clone(), object))
}

/// Inspector actions that add aspects to the composite file — the file
/// is canonical, so the write IS the feature; engine-side realization
/// (colliders, fragment meshes) rides the asset graph behind it.
pub enum Aspect {
    Physics,
    Destruction,
}

/// In-place edits of an existing aspect's numbers, from the inspector.
pub enum AspectEdit {
    Mass(f64),
    Fragments(u32, f64),
}

impl OpalineApp {
    pub(crate) fn game3d_add_aspect(&mut self, root: &Path, scene_id: String, aspect: Aspect) {
        let Some(state) = self.game3d.projects.get_mut(root) else { return };
        let Some((sel_id, mut object)) = state.object_json.clone() else { return };
        if sel_id != scene_id {
            return;
        }
        match aspect {
            Aspect::Physics => {
                object.physics = Some(opaline_game3d::object::Physics {
                    mass: 1.0,
                    collider: "auto".into(),
                    interactive: true,
                });
            }
            Aspect::Destruction => {
                // The §8.4 action semantics: one user step binds several
                // aspects — fragments, the collider they need, and the audio
                // bindings the fracture events fire. The asset graph
                // realizes them; the file write is the contract.
                object.destruction = Some(opaline_game3d::object::Destruction {
                    preset: "wood".into(),
                    pieces: 16,
                    strength: 300.0,
                    fragments_mesh: None,
                });
                if object.physics.is_none() {
                    object.physics = Some(opaline_game3d::object::Physics {
                        mass: 1.0,
                        collider: "auto".into(),
                        interactive: true,
                    });
                }
                if object.audio.is_empty() {
                    object.audio.insert("hit".into(), "wood_hit".into());
                    object.audio.insert("break".into(), "wood_break".into());
                }
            }
        }
        let path = root.join("objects").join(format!("{}.object.json", object.id));
        match object.save(&path) {
            Ok(()) => {
                state.object_json = Some((sel_id, object));
                state.log.push(format!("аспект добавлен → {}", path.display()));
            }
            Err(err) => state.log.push(format!("сохранение объекта: {err:#}")),
        }
    }

    /// Apply one in-place numeric edit to the selected object's aspect and
    /// persist the file — the canonical write, same contract as adding.
    pub(crate) fn game3d_edit_aspect(&mut self, root: &Path, scene_id: &str, edit: AspectEdit) {
        let Some(state) = self.game3d.projects.get_mut(root) else { return };
        let Some((sel_id, mut object)) = state.object_json.clone() else { return };
        if sel_id != scene_id {
            return;
        }
        let (line, changed) = match edit {
            AspectEdit::Mass(mass) => {
                let Some(phys) = object.physics.as_mut() else { return };
                phys.mass = mass;
                (format!("масса = {mass:.1} кг"), true)
            }
            AspectEdit::Fragments(pieces, strength) => {
                let Some(dest) = object.destruction.as_mut() else { return };
                dest.pieces = pieces;
                dest.strength = strength;
                (format!("осколки = {pieces}, прочность = {strength:.0}"), true)
            }
        };
        if !changed {
            return;
        }
        let path = root.join("objects").join(format!("{}.object.json", object.id));
        match object.save(&path) {
            Ok(()) => {
                state.object_json = Some((sel_id, object));
                state.log.push(format!("инспектор: {line}"));
            }
            Err(err) => state.log.push(format!("сохранение объекта: {err:#}")),
        }
    }
}
