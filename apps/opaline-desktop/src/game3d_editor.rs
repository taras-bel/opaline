//! The game3d studio surface — the unified object-centric editor.
//!
//! Layout follows the design document: hierarchy left, live scene center,
//! chat right — the video editor's proven shell applied to the game chain.
//! Engines stay outside the window as processes; what the surface owns is
//! the state machine and the operations. The center viewport is a LIVE
//! broadcast: the engine renders continuously (keep_rendering on) and the
//! surface pulls frames through the same screenshot channel a one-shot
//! snapshot uses — drag orbits the camera, drag on an object moves it,
//! click selects. The plugin bridge would embed the engine's own window;
//! until it exists, streamed frames are the measured-working channel.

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
    pub rotation: [f64; 3],
    pub scale: [f64; 3],
    pub parent_id: Option<String>,
    pub child_count: u32,
    pub visible: bool,
    pub locked: bool,
    pub components: Vec<String>,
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
    /// Live broadcast on/off (the UI label). The AUTHORITY is `live_gen`:
    /// a generation counter the pull loop compares against, so toggling
    /// off invalidates a running loop even if it is mid-frame.
    pub live: bool,
    pub live_gen: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// In-flight viewport gesture command (set_camera / set_position):
    /// drags apply at most one call at a time and coalesce the rest into
    /// the next move step, exactly like the design surface's hover rule.
    pub vp_cmd_inflight: bool,
    /// The gesture currently owning the viewport surface, if any.
    pub vp_drag: Option<VpDrag>,
    /// Playback state as last reported by query_scene (building /
    /// running / paused / last_error) — the transport labels read it.
    pub play_building: bool,
    pub play_running: bool,
    pub play_paused: bool,
    pub play_error: Option<String>,
    pub unsaved: bool,
    /// Undo/redo availability as query_scene reports it — the toolbar's
    /// honest disabled state instead of click-and-see.
    pub can_undo: bool,
    pub can_redo: bool,
    /// Gizmo tool for viewport drags (the original toolbar's tool mode):
    /// select (click only, drag orbits), move, rotate, scale.
    pub vp_tool: VpTool,
    /// Snap object drags to a 0.5 m grid (the original snap controls).
    pub vp_snap: bool,
    /// View options mirrored for toggle-button labels; the engine holds
    /// the truth and set_view_options reports it back on every change.
    pub show_grid: bool,
    pub show_wireframe: bool,
    pub show_lighting: bool,
    pub camera_mode: String,
    /// Inspector transform fields (rotation/scale text, pos_input pattern).
    pub rot_input: String,
    pub scale_input: String,
    /// Rename field buffer for the selected object.
    pub rename_input: String,
    /// Selected object's components (inspector section), refreshed on
    /// selection and after every component op.
    pub components: Vec<CompRow>,
    /// Add-component class-name field.
    pub comp_class_input: String,
    /// Engine problems list (Проблемы section), refreshed on demand.
    pub problems: Vec<String>,
    /// Last vork path-traced preview frame (inspector thumbnail; its own
    /// bitmap because the camera pose that drew the engine frame does
    /// not describe this render — click-pick must never run on it).
    pub vork_preview: Option<cpui::Bitmap>,
    /// Content strip files (workspace-relative paths), refreshed on
    /// demand and after scene events.
    pub content_files: Vec<String>,
    /// Spawn row input — the new object's name.
    pub spawn_input: String,
    /// Reparent pick-mode: while Some, the next hierarchy-row click (or
    /// the «в корень» button) becomes the parent of this object instead
    /// of a selection. Click-instead-of-drag: cpui has no intra-window
    /// drag-and-drop (its drag_out targets OTHER programs), and the
    /// pick grammar is the same mouse assembly with none of the
    /// scroll-tracking drag machinery's failure modes.
    pub reparent_pick: Option<String>,
    /// The selected object's model recipe cache — workspace-relative
    /// path + parsed recipe, loaded WITH the object file so the slider
    /// section never touches the disk inside a frame.
    pub model_recipe: Option<(String, opaline_model3d::ModelRecipe)>,
    /// The param-slider drag in flight: (param name, live value). The
    /// numeric readout is the coarse preview tier; the expensive rebuild
    /// fires only on release — Open Maker's rough/fine lesson adapted to
    /// a chain whose fine tier costs a TextureCraft process.
    pub param_drag: Option<(String, f64)>,
}

/// Gizmo tool for viewport drags — mirrors the original editor toolbar's
/// tool mode (select/move/rotate/scale), applied to OUR drag grammar:
/// the press decides object-vs-orbit, the active tool decides what a
/// drag ON an object means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VpTool {
    #[default]
    Select,
    Move,
    Rotate,
    Scale,
}

/// One inspector component row: index (the wire addresses components by
/// it), class name, enabled flag.
#[derive(Clone, Debug)]
pub struct CompRow {
    pub index: usize,
    pub class_name: String,
    pub enabled: bool,
}

/// One viewport gesture: press decides the kind — on an object it drags
/// the object along its ground plane, on empty space it orbits the
/// camera in place. `moved` accumulates pointer travel so a release
/// under the click threshold still counts as a click-to-select.
#[derive(Clone, Debug)]
pub enum VpDrag {
    Orbit { last: (f32, f32), moved: f32 },
    MoveObject {
        id: String,
        /// The horizontal plane the drag lives on (the object's own Y).
        plane_y: f64,
        /// Object position minus the grab point on that plane — the
        /// object keeps this offset instead of jumping to the cursor.
        grab_offset: [f64; 3],
        last_norm: (f32, f32),
        moved: f32,
    },
    /// Rotate gesture (the Rotate tool): absolute-from-press grammar —
    /// yaw/pitch deltas measure against the rotation captured at press,
    /// so slow drags and fast flicks land on the same final angle with
    /// no per-frame accumulation drift.
    RotateObject {
        id: String,
        press: (f32, f32),
        start_rotation: [f64; 3],
        moved: f32,
    },
    /// Scale gesture (the Scale tool): same absolute grammar — uniform
    /// scale multiplies the press-time scale by horizontal travel.
    ScaleObject {
        id: String,
        press: (f32, f32),
        start_scale: [f64; 3],
        moved: f32,
    },
}

pub enum Game3dEvent {
    EngineOnline { root: PathBuf },
    EngineFailed { root: PathBuf, error: String },
    SceneObjects { root: PathBuf, objects: Vec<SceneObjectRow> },
    Screenshot { root: PathBuf, png: Vec<u8>, camera: Option<opaline_game3d::client::CameraPose> },
    Log { root: PathBuf, line: String },
    Busy { root: PathBuf, busy: bool },
    /// The live pull loop exited (toggled off, engine died, pull failed)
    /// — the surface's label follows the loop, not the button press.
    LiveStopped { root: PathBuf },
    /// A viewport gesture command finished — releases the throttle so
    /// the next coalesced drag step may apply.
    VpCmdDone { root: PathBuf },
    /// Playback/unsaved summary from query_scene (transport labels).
    PlayState { root: PathBuf, value: serde_json::Value },
    /// The agent moved the scene underneath the surface (game_* tools ride
    /// the same engine) — relist and re-query once rather than show the
    /// pre-agent hierarchy until the user's next click.
    ExternalMutation { root: PathBuf },
    /// A spawn finished — the surface selects the newborn so the user
    /// never hunts the tree for what they just made.
    Spawned { root: PathBuf, id: String },
    /// A param write rebuilt the recipe file — the cache re-reads so the
    /// sliders render the canonical numbers, not the draft's memory.
    RecipeUpdated { root: PathBuf, path: String, recipe: Box<opaline_model3d::ModelRecipe> },
    /// Display settings as set_view_options reports them — every reply
    /// carries the full current state, so the no-op call at boot is the
    /// mirror's hydration and every toggle confirms itself.
    ViewState { root: PathBuf, value: serde_json::Value },
    /// Selected object's components from get_components.
    Components { root: PathBuf, list: Vec<CompRow> },
    /// Build problems for the Проблемы section.
    Problems { root: PathBuf, items: Vec<String> },
    /// Content strip listing (workspace-relative asset paths).
    ContentFiles { root: PathBuf, files: Vec<String> },
    /// A vork path-traced preview frame (bytes; shown like a screenshot
    /// but never fed to click-pick — the pose belongs to the engine view).
    VorkPreview { root: PathBuf, png: Vec<u8> },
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
        // The user's tool choice rides INTO the boot hydration: pushing it
        // in the first set_view_options means the engine adopts our truth
        // instead of the hydration's read-back clobbering an offline pick.
        let boot_tool = match state.vp_tool {
            VpTool::Move => "move",
            VpTool::Rotate => "rotate",
            VpTool::Scale => "scale",
            VpTool::Select => "select",
        };
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::boot_and_list(&root).await {
                Ok(objects) => {
                    let _ = tx.send(Game3dEvent::EngineOnline { root: root.clone() });
                    let _ = tx.send(Game3dEvent::SceneObjects { root: root.clone(), objects });
                    // Boot hydration: the transport mirrors, the display
                    // settings (engine defaults differ from the state's
                    // zero-values — measured: grid/lighting default ON) and
                    // the content strip all read the truth once, here,
                    // instead of waiting for the user's first click.
                    if let Ok(state) = crate::game3d_client::query_scene(&root).await {
                        let _ = tx.send(Game3dEvent::PlayState { root: root.clone(), value: state });
                    }
                    if let Ok(view) = crate::game3d_client::set_view_options(&root, Some(boot_tool), None, None, None, None).await {
                        let _ = tx.send(Game3dEvent::ViewState { root: root.clone(), value: view });
                    }
                    let _ = tx.send(Game3dEvent::ContentFiles { root: root.clone(), files: list_content_files(&root) });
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

    /// LIVE toggle: on — keep_rendering(true) + a pull loop streaming
    /// frames into the same Screenshot events the one-shot path uses;
    /// off — generation bump invalidates the loop wherever it is. The
    /// loop ends itself (engine error) and reports LiveStopped so the
    /// label can never claim a broadcast that is not running.
    pub(crate) fn toggle_game3d_live(&mut self, root: &Path) {
        use std::sync::atomic::Ordering;
        let (generation, started) = {
            let state = self.game3d.projects.entry(root.to_path_buf()).or_default();
            if state.live {
                state.live_gen.fetch_add(1, Ordering::SeqCst);
                state.live = false;
                (0, false)
            } else {
                if state.engine != EngineStatus::Online {
                    return;
                }
                let g = state.live_gen.fetch_add(1, Ordering::SeqCst) + 1;
                state.live = true;
                (g, true)
            }
        };
        if !started {
            return;
        }
        let Some(wiring) = self.wiring.as_ref() else { return };
        let live_gen = self
            .game3d
            .projects
            .get(root)
            .map(|s| s.live_gen.clone());
        let Some(live_gen) = live_gen else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let log = |line: String| {
                let _ = tx.send(Game3dEvent::Log { root: root.clone(), line });
            };
            if let Err(err) = crate::game3d_client::set_keep_rendering(&root, true).await {
                log(format!("live: keep_rendering вкл не удалось: {err:#}"));
            }
            loop {
                if live_gen.load(Ordering::SeqCst) != generation {
                    break;
                }
                match crate::game3d_client::pull_frame(&root, 800, 450).await {
                    Ok((png, camera)) => {
                        let _ = tx.send(Game3dEvent::Screenshot { root: root.clone(), png, camera });
                        wake();
                    }
                    Err(err) => {
                        log(format!("live: кадр не пришёл, трансляция остановлена: {err:#}"));
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            }
            let _ = crate::game3d_client::set_keep_rendering(&root, false).await;
            let _ = tx.send(Game3dEvent::LiveStopped { root });
            wake();
        });
    }

    /// One viewport gesture application (camera orbit step): fire-and-
    /// forget with the inflight throttle owned by the caller; completion
    /// always releases via VpCmdDone so a failed call cannot wedge drags.
    pub(crate) fn game3d_apply_camera(&mut self, root: &Path, pose: opaline_game3d::client::CameraPose) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            if let Err(err) = crate::game3d_client::set_camera(&root, [pose.x, pose.y, pose.z], pose.yaw, pose.pitch).await {
                let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("камера: {err:#}") });
            }
            let _ = tx.send(Game3dEvent::VpCmdDone { root });
            wake();
        });
    }

    /// One object-drag step: position only, no log spam per step and no
    /// scene relist (the surface tracks the row optimistically; a relist
    /// lands once on release via game3d_refresh_scene).
    pub(crate) fn game3d_drag_move(&mut self, root: &Path, id: String, position: [f64; 3]) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            if let Err(err) = crate::game3d_client::set_position(&root, &id, position).await {
                let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("перенос {id}: {err:#}") });
            }
            let _ = tx.send(Game3dEvent::VpCmdDone { root });
            wake();
        });
    }

    /// One rotate/scale drag step — partial transform write (only the
    /// field the gesture owns), same fire-and-forget throttle discipline
    /// as the move drag; completion relists nothing per step, the rows
    /// track optimistically and re-read once on release.
    pub(crate) fn game3d_drag_transform(&mut self, root: &Path, id: String, rotation: Option<[f64; 3]>, scale: Option<[f64; 3]>) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            if let Err(err) = crate::game3d_client::set_transform(&root, &id, None, rotation, scale).await {
                let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("трансформ {id}: {err:#}") });
            }
            let _ = tx.send(Game3dEvent::VpCmdDone { root });
            wake();
        });
    }

    /// Scene relist after a drag settles — the rows re-read the engine's
    /// truth once the gesture ends, not per move step.
    pub(crate) fn game3d_refresh_scene(&mut self, root: &Path) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            app_refresh_scene_and_state(&root, &tx).await;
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
                    // The chain's PRODUCTS are content — the strip must not
                    // wait for the user's manual refresh to admit them.
                    let _ = tx.send(Game3dEvent::ContentFiles { root: root.clone(), files: list_content_files(&root) });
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

    /// Play-in-editor transport (play/pause/resume/stop/step) — the
    /// original toolbar's playback cluster. Every verb re-queries the
    /// scene overview afterwards so the transport labels track the
    /// engine's real phase, not the click's hope.
    pub(crate) fn game3d_play(&mut self, root: &Path, action: &str) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        let action = action.to_string();
        wiring.tokio.spawn(async move {
            let label = action.clone();
            match crate::game3d_client::play_control(&root, &action).await {
                Ok(v) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("игра: {label} → {}", crate::transcript::truncate(&v.to_string(), 120)) });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("игра {label}: {err:#}") });
                }
            }
            if let Ok(state) = crate::game3d_client::query_scene(&root).await {
                let _ = tx.send(Game3dEvent::PlayState { root: root.clone(), value: state });
            }
            wake();
        });
    }

    /// Save the level (the editor's Save; edits live in memory until it).
    pub(crate) fn game3d_save(&mut self, root: &Path) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::save_scene(&root).await {
                Ok(()) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: "сцена сохранена".into() });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("сохранение: {err:#}") });
                }
            }
            if let Ok(state) = crate::game3d_client::query_scene(&root).await {
                let _ = tx.send(Game3dEvent::PlayState { root: root.clone(), value: state });
            }
            wake();
        });
    }

    /// Inspector Apply: full transform write, then scene relist.
    pub(crate) fn game3d_apply_transform_full(
        &mut self,
        root: &Path,
        id: String,
        position: [f64; 3],
        rotation: [f64; 3],
        scale: [f64; 3],
    ) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::set_transform(&root, &id, Some(position), Some(rotation), Some(scale)).await {
                Ok(()) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("{id}: трансформ применён") });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("трансформ {id}: {err:#}") });
                }
            }
            app_refresh_scene_and_state(&root, &tx).await;
            wake();
        });
    }

    /// Hierarchy eye/lock toggles.
    pub(crate) fn game3d_set_flag(&mut self, root: &Path, id: String, visible: Option<bool>, locked: Option<bool>) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            if let Err(err) = crate::game3d_client::set_object_flags(&root, &id, visible, locked).await {
                let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("флаги {id}: {err:#}") });
            }
            app_refresh_scene_and_state(&root, &tx).await;
            wake();
        });
    }

    /// Duplicate / delete / rename the selected object.
    pub(crate) fn game3d_object_op(&mut self, root: &Path, op: &'static str, id: String, name: Option<String>) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let res = match op {
                "duplicate" => crate::game3d_client::duplicate_object(&root, &id).await.map(|_| ()),
                "delete" => crate::game3d_client::delete_object(&root, &id).await.map(|_| ()),
                _ => crate::game3d_client::rename_object(&root, &id, name.as_deref().unwrap_or("")).await.map(|_| ()),
            };
            match res {
                Ok(()) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("{id}: {op}") });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("{op} {id}: {err:#}") });
                }
            }
            app_refresh_scene_and_state(&root, &tx).await;
            wake();
        });
    }

    /// Spawn one empty object and select it — the hierarchy panel's own
    /// creation verb, so a scene grows without the test-object chain or
    /// the agent. The engine mirror of the selection rides the same spawn.
    pub(crate) fn game3d_spawn_object(&mut self, root: &Path, name: String) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::spawn_object(&root, &name).await {
                Ok(id) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("создан: {name} ({id})") });
                    crate::game3d_client::select(&root, &id).await.ok();
                    app_refresh_scene_and_state(&root, &tx).await;
                    let _ = tx.send(Game3dEvent::Spawned { root: root.clone(), id });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("создание {name}: {err:#}") });
                }
            }
            wake();
        });
    }

    /// Reparent the object — the pick-mode's landing. Cycle freedom is
    /// checked client-side before this is ever called (the engine would
    /// refuse too, but a refusal is a worse teacher than a dead target).
    pub(crate) fn game3d_reparent(&mut self, root: &Path, id: String, new_parent: Option<String>) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let what = new_parent.as_deref().unwrap_or("<корень>");
            match crate::game3d_client::reparent_object(&root, &id, new_parent.as_deref()).await {
                Ok(_) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("{id}: родитель теперь {what}") });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("переподчинение {id}: {err:#}") });
                }
            }
            app_refresh_scene_and_state(&root, &tx).await;
            wake();
        });
    }

    /// The slider's commit: write the parameter into the recipe file
    /// (domain preserved — a drag must not strip the range off the wire)
    /// and rebuild the object's assets behind the engine's link-mode
    /// reimport. Release-only by design: the chain costs a TextureCraft
    /// process, so a per-tick rebuild would melt the machine for a
    /// preview the eye cannot use mid-drag anyway.
    pub(crate) fn game3d_set_model_param(&mut self, root: &Path, object_name: String, recipe_rel: String, param: String, value: f64) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let recipe_path = root.join(&recipe_rel);
            let result: anyhow::Result<()> = (|| {
                let mut recipe = opaline_model3d::ModelRecipe::load(&recipe_path)?;
                let entry = recipe
                    .params
                    .get_mut(&param)
                    .ok_or_else(|| anyhow::anyhow!("{recipe_rel}: param '{param}' vanished mid-drag"))?;
                *entry = entry.with_value(value);
                recipe.save(&recipe_path)?;
                Ok(recipe)
            })()
            .and_then(|recipe| {
                let _ = tx.send(Game3dEvent::RecipeUpdated { root: root.clone(), path: recipe_rel.clone(), recipe: Box::new(recipe) });
                Ok(())
            });
            if let Err(err) = result {
                let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("{param}: {err:#}") });
                wake();
                return;
            }
            let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("{param} = {value:.3} — пересборка…") });
            // The rebuild rides the workspace's shared studio registry —
            // the same object the placement chain uses, so its engine
            // backend and checkout wiring carry over rather than being
            // re-invented per drag.
            let studio = opaline_game3d::studio::studio_for(&root).await;
            let rebuild = studio.lock().await.rebuild_model_assets(&object_name).await;
            match rebuild {
                Ok(extent) => {
                    let _ = tx.send(Game3dEvent::Log {
                        root: root.clone(),
                        line: format!("{object_name}: {:.2}×{:.2}×{:.2} м — сетка обновлена, движок перечитывает ассет", extent[0], extent[1], extent[2]),
                    });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("пересборка {object_name}: {err:#}") });
                }
            }
            app_refresh_scene_and_state(&root, &tx).await;
            wake();
        });
    }

    /// Refresh the selected object's component list into the inspector.
    pub(crate) fn game3d_refresh_components(&mut self, root: &Path, id: String) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::get_components(&root, &id).await {
                Ok(v) => {
                    let list = parse_component_list(&v);
                    let _ = tx.send(Game3dEvent::Components { root: root.clone(), list });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("компоненты {id}: {err:#}") });
                }
            }
            wake();
        });
    }

    /// Component ops: enable toggle / remove / add (refresh after each).
    pub(crate) fn game3d_component_op(&mut self, root: &Path, id: String, op: CompOp) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let res = match &op {
                CompOp::SetEnabled(index, enabled) => crate::game3d_client::set_component_enabled(&root, &id, *index, *enabled).await.map(|_| ()),
                CompOp::Remove(index) => crate::game3d_client::remove_component(&root, &id, *index).await.map(|_| ()),
                CompOp::Add(class_name) => crate::game3d_client::add_component(&root, &id, class_name).await.map(|_| ()),
            };
            if let Err(err) = res {
                let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("компонент {id}: {err:#}") });
            }
            match crate::game3d_client::get_components(&root, &id).await {
                Ok(v) => {
                    let _ = tx.send(Game3dEvent::Components { root: root.clone(), list: parse_component_list(&v) });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("компоненты {id}: {err:#}") });
                }
            }
            wake();
        });
    }

    /// Log the component class catalogue (the Add picker's menu, as text —
    /// the inspector's text field takes the name from here).
    pub(crate) fn game3d_list_comp_classes(&mut self, root: &Path) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::list_component_classes(&root).await {
                Ok(v) => {
                    let names = v
                        .get("classes")
                        .and_then(|c| c.as_array())
                        .map(|arr| {
                            arr.iter()
                                // measured wire: the entries carry
                                // `class_name`, not `name` (live probe
                                // 2026-12-26 — the original parse printed
                                // an empty catalogue).
                                .filter_map(|e| e.get("class_name").and_then(|n| n.as_str()).map(str::to_string))
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    let _ = tx.send(Game3dEvent::Log {
                        root: root.clone(),
                        line: format!("классы компонентов: {}", crate::transcript::truncate(&names, 220)),
                    });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("классы: {err:#}") });
                }
            }
            wake();
        });
    }

    /// Toolbar view options (gizmo tool mirror, camera mode, toggles) —
    /// applied engine-side; the reply's settings refresh the mirrors.
    pub(crate) fn game3d_set_view(&mut self, root: &Path, tool: Option<&str>, camera_mode: Option<&str>, grid: Option<bool>, wire: Option<bool>, light: Option<bool>) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        let tool = tool.map(str::to_string);
        let camera_mode = camera_mode.map(str::to_string);
        wiring.tokio.spawn(async move {
            match crate::game3d_client::set_view_options(&root, tool.as_deref(), camera_mode.as_deref(), grid, wire, light).await {
                Ok(v) => {
                    // Every reply reports the full current state — the
                    // mirrors adopt the engine's truth rather than the
                    // click's hope (a refused camera mode must not stick).
                    let _ = tx.send(Game3dEvent::ViewState { root: root.clone(), value: v });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("вид: {err:#}") });
                }
            }
            wake();
        });
    }

    /// Problems refresh (build status titles into the section).
    pub(crate) fn game3d_refresh_problems(&mut self, root: &Path) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::build_problems(&root).await {
                Ok(items) => {
                    let _ = tx.send(Game3dEvent::Problems { root: root.clone(), items });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("проблемы: {err:#}") });
                }
            }
            wake();
        });
    }

    /// Content strip listing: object files, model recipes, built meshes.
    pub(crate) fn game3d_refresh_content(&mut self, root: &Path) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let _ = tx.send(Game3dEvent::ContentFiles { root: root.clone(), files: list_content_files(&root) });
            wake();
        });
    }

    /// Content strip Import: engine asset pipeline for one GLB.
    pub(crate) fn game3d_import_asset(&mut self, root: &Path, rel: String) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let abs = root.join(&rel);
            match crate::game3d_client::import_asset(&root, &abs).await {
                Ok(v) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("импорт {rel}: {}", crate::transcript::truncate(&v.to_string(), 120)) });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("импорт {rel}: {err:#}") });
                }
            }
            app_refresh_scene_and_state(&root, &tx).await;
            wake();
        });
    }

    /// Vork path-traced preview of the selected object's built GLB.
    pub(crate) fn game3d_vork_preview(&mut self, root: &Path, object_name: String) {
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.game3d.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            match crate::game3d_client::vork_preview(&root, &object_name).await {
                Ok(png) => {
                    let _ = tx.send(Game3dEvent::VorkPreview { root: root.clone(), png });
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root: root.clone(), line: format!("vork: {err:#}") });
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
                    // A dead engine cannot broadcast: invalidate the live
                    // generation so the pull loop exits at its next check.
                    state.live = false;
                    state.live_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    state.vp_drag = None;
                    state.vp_cmd_inflight = false;
                }
                Game3dEvent::LiveStopped { root } => {
                    self.game3d.projects.entry(root).or_default().live = false;
                }
                Game3dEvent::VpCmdDone { root } => {
                    self.game3d.projects.entry(root).or_default().vp_cmd_inflight = false;
                }
                Game3dEvent::SceneObjects { root, objects } => {
                    let st = self.game3d.projects.entry(root.clone()).or_default();
                    st.scene_objects = objects;
                    // Heal the selected object's file cache on every relist:
                    // agent edits ride ExternalMutation into this same event,
                    // and a recipe the agent rewrote must reach the sliders
                    // without making the user click the object again.
                    if let Some(sel) = st.selected.clone() {
                        st.object_json = load_object_json(&root, st.scene_objects.iter().find(|o| o.id == sel));
                        st.model_recipe = st.object_json.as_ref().and_then(|(_, o)| load_model_recipe(&root, o));
                    }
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
                Game3dEvent::ExternalMutation { root } => {
                    // Agent-side scene mutation — one relist+requery, the
                    // same shape every editor op ends with. No busy-flag
                    // coupling: these are read-only queries whose results
                    // converge to the truth, and a burst of agent edits
                    // collapsing into a few overlapping relists is cheaper
                    // than a dropped notification (the busy guard's bug).
                    if let Some(wiring) = self.wiring.as_ref() {
                        let tx = self.game3d.tx.clone();
                        let wake = wiring.wake.clone();
                        wiring.tokio.spawn(async move {
                            app_refresh_scene_and_state(&root, &tx).await;
                            wake();
                        });
                    }
                }
                Game3dEvent::RecipeUpdated { root, path, recipe } => {
                    let st = self.game3d.projects.entry(root).or_default();
                    if st.model_recipe.as_ref().map(|(p, _)| p.as_str()) == Some(path.as_str()) {
                        st.model_recipe = Some((path, *recipe));
                    }
                }
                Game3dEvent::Spawned { root, id } => {
                    let st = self.game3d.projects.entry(root.clone()).or_default();
                    st.object_json = load_object_json(&root, st.scene_objects.iter().find(|o| o.id == id));
                    st.model_recipe = st.object_json.as_ref().and_then(|(_, o)| load_model_recipe(&root, o));
                    st.selected = Some(id);
                }
                Game3dEvent::PlayState { root, value } => {
                    let play = value.get("play");
                    let st = self.game3d.projects.entry(root).or_default();
                    st.unsaved = value.get("has_unsaved_changes").and_then(|v| v.as_bool()).unwrap_or(false);
                    st.can_undo = value.get("can_undo").and_then(|v| v.as_bool()).unwrap_or(false);
                    st.can_redo = value.get("can_redo").and_then(|v| v.as_bool()).unwrap_or(false);
                    st.play_building = play.and_then(|p| p.get("building")).and_then(|v| v.as_bool()).unwrap_or(false);
                    st.play_running = play.and_then(|p| p.get("running")).and_then(|v| v.as_bool()).unwrap_or(false);
                    st.play_paused = play.and_then(|p| p.get("paused")).and_then(|v| v.as_bool()).unwrap_or(false);
                    st.play_error = play
                        .and_then(|p| p.get("last_error"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                Game3dEvent::ViewState { root, value } => {
                    let st = self.game3d.projects.entry(root).or_default();
                    if let Some(tool) = value.get("transform_tool").and_then(|v| v.as_str()) {
                        st.vp_tool = match tool {
                            "move" => VpTool::Move,
                            "rotate" => VpTool::Rotate,
                            "scale" => VpTool::Scale,
                            _ => VpTool::Select,
                        };
                    }
                    if let Some(mode) = value.get("camera_mode").and_then(|v| v.as_str()) {
                        st.camera_mode = mode.to_string();
                    }
                    if let Some(v) = value.get("show_grid").and_then(|v| v.as_bool()) {
                        st.show_grid = v;
                    }
                    if let Some(v) = value.get("show_wireframe").and_then(|v| v.as_bool()) {
                        st.show_wireframe = v;
                    }
                    if let Some(v) = value.get("show_lighting").and_then(|v| v.as_bool()) {
                        st.show_lighting = v;
                    }
                }
                Game3dEvent::Components { root, list } => {
                    self.game3d.projects.entry(root).or_default().components = list;
                }
                Game3dEvent::Problems { root, items } => {
                    self.game3d.projects.entry(root).or_default().problems = items;
                }
                Game3dEvent::ContentFiles { root, files } => {
                    self.game3d.projects.entry(root).or_default().content_files = files;
                }
                Game3dEvent::VorkPreview { root, png } => {
                    if let Ok(img) = image::load_from_memory(&png) {
                        let rgba = img.to_rgba8();
                        let (w, h) = rgba.dimensions();
                        // from_rgba answers an Option already (cpui 0.4.3:
                        // degenerate sizes refuse) — the field IS that option,
                        // no extra Some wrapper.
                        self.game3d
                            .projects
                            .entry(root)
                            .or_default()
                            .vork_preview = cpui::Bitmap::from_rgba(w, h, rgba.into_raw());
                    }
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
        // Auto-boot, the video studio's discipline: entering the surface
        // starts the engine instead of making the user find the button —
        // the whole point is a live scene without the Pulsar window. The
        // ensure is idempotent (guards on non-Offline/busy), and harness
        // fixtures preset Online, so tests never spawn real engines here.
        app.ensure_game3d_backend(&root);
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
                    // Creation row — the strict phase-2 verb: a scene grows
                    // by the mouse alone. Name + button, enter not required.
                    ui.row().w_fill().gap(4).items_center().children(|ui| {
                        let mut buf = state.spawn_input.clone();
                        ui.text_input(&mut buf).w_fill();
                        if buf != state.spawn_input {
                            if let Some(st) = app.game3d.projects.get_mut(&root) {
                                st.spawn_input = buf.clone();
                            }
                        }
                        let online = state.engine == EngineStatus::Online;
                        let name = buf.trim().to_string();
                        if ui.button("+ объект").small().outline().disabled(!online || name.is_empty()).clicked() {
                            app.game3d_spawn_object(&root, name);
                            if let Some(st) = app.game3d.projects.get_mut(&root) {
                                st.spawn_input.clear();
                            }
                        }
                    });
                    // Reparent pick-mode banner: while active the tree rows
                    // are TARGETS, not selections — the click lands the move.
                    if let Some(moving) = state.reparent_pick.clone() {
                        let moving_name = state.scene_objects.iter().find(|o| o.id == moving).map(|o| o.name.clone()).unwrap_or_else(|| moving.clone());
                        ui.text(format!("родитель для «{moving_name}»: выберите строку")).text_size(11).text_color(tk.warning).line_height(15);
                        ui.row().gap(6).children(|ui| {
                            if ui.button("в корень").small().outline().clicked() {
                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                    st.reparent_pick = None;
                                }
                                app.game3d_reparent(&root, moving.clone(), None);
                            }
                            if ui.button("отмена").small().outline().clicked() {
                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                    st.reparent_pick = None;
                                }
                            }
                        });
                    }
                    if state.scene_objects.is_empty() {
                        ui.text(if state.engine == EngineStatus::Online { "сцена пуста" } else { "движок выключен" }).text_size(12).text_color(tk.faint);
                    }
                    // Tree rows: depth from the parent chain (cycle-safe),
                    // eye/lock toggles per row — the original Hierarchy
                    // panel's grammar, sans the GPUI tree widget.
                    let by_id: std::collections::HashMap<&str, &SceneObjectRow> =
                        state.scene_objects.iter().map(|o| (o.id.as_str(), o)).collect();
                    let depth_of = |o: &SceneObjectRow| -> usize {
                        let mut depth = 0usize;
                        let mut seen = std::collections::HashSet::new();
                        let mut cur = o.parent_id.clone();
                        while let Some(pid) = cur {
                            if !seen.insert(pid.clone()) || depth >= 32 {
                                break;
                            }
                            depth += 1;
                            cur = by_id.get(pid.as_str()).and_then(|p| p.parent_id.clone());
                        }
                        depth
                    };
                    for obj in &state.scene_objects {
                        let selected = state.selected.as_deref() == Some(obj.id.as_str());
                        let label = if selected { format!("▶ {}", obj.name) } else { obj.name.clone() };
                        let depth = depth_of(obj);
                        let obj_id = obj.id.clone();
                        let is_visible = obj.visible;
                        let is_locked = obj.locked;
                        ui.row().w_fill().gap(4).items_center().children(|ui| {
                            if depth > 0 {
                                ui.column().w((depth * 14) as f32).h(1).children(|_| {});
                            }
                            if ui.button(&label).small().outline().disabled(selected && state.reparent_pick.is_none()).clicked() {
                                // Pick-mode interception: the row is a
                                // TARGET. Invalid targets (self, own
                                // descendant) are dead clicks with a log
                                // line — the engine would refuse them too,
                                // but a refusal is a worse teacher.
                                if let Some(moving) = state.reparent_pick.clone() {
                                    let mut illegal = obj_id == moving;
                                    if !illegal {
                                        let mut seen = std::collections::HashSet::new();
                                        let mut cur = obj.parent_id.clone();
                                        while let Some(pid) = cur {
                                            if pid == moving {
                                                illegal = true;
                                                break;
                                            }
                                            if !seen.insert(pid.clone()) {
                                                break;
                                            }
                                            cur = by_id.get(pid.as_str()).and_then(|p| p.parent_id.clone());
                                        }
                                    }
                                    if illegal {
                                        if let Some(st) = app.game3d.projects.get_mut(&root) {
                                            st.log.push(format!("{obj_id}: не может быть родителем {moving} (цикл)"));
                                        }
                                    } else {
                                        if let Some(st) = app.game3d.projects.get_mut(&root) {
                                            st.reparent_pick = None;
                                        }
                                        app.game3d_reparent(&root, moving.clone(), Some(obj_id.clone()));
                                    }
                                } else {
                                    if let Some(state) = app.game3d.projects.get_mut(&root) {
                                        state.object_json = load_object_json(&root, Some(obj));
                                        state.model_recipe = state.object_json.as_ref().and_then(|(_, o)| load_model_recipe(&root, o));
                                        state.selected = Some(obj_id.clone());
                                        state.components.clear();
                                        state.rot_input.clear();
                                        state.scale_input.clear();
                                        state.rename_input.clear();
                                    }
                                    app.game3d_select(&root, &obj_id);
                                    app.game3d_refresh_components(&root, obj_id.clone());
                                }
                            }
                            if obj.child_count > 0 {
                                ui.text(format!("·{}", obj.child_count)).text_size(10).text_color(tk.faint);
                            }
                            if ui.button(if is_visible { "eye" } else { "—" }).small().outline().clicked() {
                                app.game3d_set_flag(&root, obj_id.clone(), Some(!is_visible), None);
                            }
                            if ui.button(if is_locked { "lock" } else { "замок" }).small().outline().clicked() {
                                app.game3d_set_flag(&root, obj_id.clone(), None, Some(!is_locked));
                            }
                        });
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
                            let mut rot_buf = if state.rot_input.is_empty() {
                                format!("{:.1}, {:.1}, {:.1}", obj.rotation[0], obj.rotation[1], obj.rotation[2])
                            } else {
                                state.rot_input.clone()
                            };
                            ui.text("поворот pitch, yaw, roll °").text_size(11).text_color(tk.faint);
                            ui.text_input(&mut rot_buf).w_fill();
                            if rot_buf != state.rot_input {
                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                    st.rot_input = rot_buf.clone();
                                }
                            }
                            let mut scale_buf = if state.scale_input.is_empty() {
                                format!("{:.2}, {:.2}, {:.2}", obj.scale[0], obj.scale[1], obj.scale[2])
                            } else {
                                state.scale_input.clone()
                            };
                            ui.text("масштаб x, y, z").text_size(11).text_color(tk.faint);
                            ui.text_input(&mut scale_buf).w_fill();
                            if scale_buf != state.scale_input {
                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                    st.scale_input = scale_buf.clone();
                                }
                            }
                            if ui.button("Применить").small().outline().disabled(state.engine != EngineStatus::Online).clicked() {
                                let parse3 = |s: &str, fallback: [f64; 3]| -> [f64; 3] {
                                    let parts: Vec<f64> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                                    if parts.len() == 3 { [parts[0], parts[1], parts[2]] } else { fallback }
                                };
                                let position = parse3(&buf, obj.position);
                                let rotation = parse3(&rot_buf, obj.rotation);
                                let scale = parse3(&scale_buf, obj.scale);
                                app.game3d_apply_transform_full(&root, obj.id.clone(), position, rotation, scale);
                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                    st.pos_input.clear();
                                    st.rot_input.clear();
                                    st.scale_input.clear();
                                }
                            }
                            // rename + object ops (the Hierarchy panel's verbs)
                            let mut name_buf = if state.rename_input.is_empty() {
                                obj.name.clone()
                            } else {
                                state.rename_input.clone()
                            };
                            ui.text("имя").text_size(11).text_color(tk.faint);
                            ui.text_input(&mut name_buf).w_fill();
                            if name_buf != state.rename_input {
                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                    st.rename_input = name_buf.clone();
                                }
                            }
                            ui.row().gap(6).children(|ui| {
                                let online = state.engine == EngineStatus::Online;
                                if ui.button("Переименовать").small().outline().disabled(!online || name_buf.trim().is_empty() || name_buf == obj.name).clicked() {
                                    app.game3d_object_op(&root, "rename", obj.id.clone(), Some(name_buf.trim().to_string()));
                                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                                        st.rename_input.clear();
                                    }
                                }
                                if ui.button("Дублировать").small().outline().disabled(!online).clicked() {
                                    app.game3d_object_op(&root, "duplicate", obj.id.clone(), None);
                                }
                                if ui.button("Удалить").small().outline().disabled(!online).clicked() {
                                    app.game3d_object_op(&root, "delete", obj.id.clone(), None);
                                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                                        if st.selected.as_deref() == Some(obj.id.as_str()) {
                                            st.selected = None;
                                            st.object_json = None;
                                        st.model_recipe = None;
                                            st.components.clear();
                                        }
                                    }
                                }
                            });
                            // parent row — entering the pick mode is the
                            // inspector's half of mouse reparenting; the
                            // tree's banner is the other half.
                            ui.row().w_fill().gap(4).items_center().children(|ui| {
                                let parent_name = obj
                                    .parent_id
                                    .as_deref()
                                    .and_then(|pid| state.scene_objects.iter().find(|p| p.id == pid))
                                    .map(|p| p.name.clone())
                                    .unwrap_or_else(|| if obj.parent_id.is_some() { "?".into() } else { "корень".into() });
                                ui.text(format!("родитель: {parent_name}")).text_size(11).text_color(tk.faint);
                                let picking = state.reparent_pick.as_deref() == Some(obj.id.as_str());
                                let online_here = state.engine == EngineStatus::Online;
                                if ui.button(if picking { "выбираю…" } else { "изменить" }).small().outline().disabled(!online_here || picking).clicked() {
                                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                                        st.reparent_pick = Some(obj.id.clone());
                                    }
                                }
                            });
                            // model params — Open Maker's core lesson adapted:
                            // a parametric recipe behind the object exposes
                            // its numbers as SLIDERS, the drag's numeric
                            // readout is the coarse tier, and the release
                            // rebuilds geometry behind the engine's
                            // link-mode reimport. Bare-number params get a
                            // derived span — labelled by the absence of the
                            // step, never presented as a declared domain.
                            if let Some((recipe_rel, recipe)) = state.model_recipe.clone() {
                                if !recipe.params.is_empty() {
                                    ui.row().h(8).children(|_| {});
                                    section_label(ui, "Модель");
                                    let obj_name = obj.name.clone();
                                    for (pname, pval) in recipe.params.clone() {
                                        let live = state.param_drag.as_ref().filter(|(n, _)| n == &pname).map(|(_, v)| *v);
                                        let value = live.unwrap_or_else(|| pval.value());
                                        let (min, max, step) = match pval.range() {
                                            Some((mn, mx, st)) => (mn, mx, st),
                                            None => {
                                                let span = pval.value().abs().max(1.0);
                                                (pval.value() - span, pval.value() + span, None)
                                            }
                                        };
                                        let max = if max <= min { min + 1.0 } else { max };
                                        ui.row().w_fill().gap(4).items_center().children(|ui| {
                                            ui.text(&pname).text_size(11).mono();
                                            let tk2 = tokens(ui);
                                            let response = ui
                                                .canvas(cpui::Sizing::FILL, 18)
                                                .track_pointer()
                                                .paint(move |p| {
                                                    let (w, h) = p.size();
                                                    let frac = ((value - min) / (max - min)).clamp(0.0, 1.0) as f32;
                                                    let cx = 4.0 + frac * (w - 8.0).max(1.0);
                                                    p.line((2.0, h / 2.0), (w - 2.0, h / 2.0), 2.0, tk2.faint.alpha(0.5));
                                                    p.line((2.0, h / 2.0), (cx, h / 2.0), 2.0, tk2.accent);
                                                    p.rounded(cpui::Rect::new(cx - 4.0, h / 2.0 - 5.0, 8.0, 10.0), 3.0, tk2.accent);
                                                });
                                            ui.text(format!("{value:.2}")).text_size(11).text_color(tk.faint);
                                            // drag grammar: press+move drafts the value live; release
                                            // commits ONE rebuild. The draft rides app state so the
                                            // paint closure above reads it next frame.
                                            let rect = response.rect();
                                            if response.pressed() {
                                                if let Some((px, _)) = ui.pointer() {
                                                    let v = slider_value_at(px - rect.x, rect.w, min, max, step);
                                                    if let Some(stt) = app.game3d.projects.get_mut(&root) {
                                                        stt.param_drag = Some((pname.clone(), v));
                                                    }
                                                }
                                            }
                                            if response.released() {
                                                let commit = app.game3d.projects.get(&root).and_then(|stt| stt.param_drag.clone());
                                                if let Some((n, v)) = commit {
                                                    if n == pname {
                                                        if let Some(stt) = app.game3d.projects.get_mut(&root) {
                                                            stt.param_drag = None;
                                                        }
                                                        // A click that never moved the value must not
                                                        // commit — the rebuild costs a TextureCraft
                                                        // process, and a no-op drag is a misclick,
                                                        // not an edit.
                                                        if (v - pval.value()).abs() > 1e-9 {
                                                            app.game3d_set_model_param(&root, obj_name.clone(), recipe_rel.clone(), pname.clone(), v);
                                                        }
                                                    }
                                                }
                                            }
                                        });
                                    }
                                }
                            }
                            // components — the inspector's component section:
                            // enable toggles, remove, add by class name.
                            ui.row().h(8).children(|_| {});
                            section_label(ui, "Компоненты");
                            if state.components.is_empty() {
                                ui.text("нет (выберите объект заново или движок офлайн)").text_size(11).text_color(tk.faint);
                            }
                            for comp in &state.components {
                                ui.row().w_fill().gap(4).items_center().children(|ui| {
                                    ui.text(format!("{}. {}", comp.index, comp.class_name)).text_size(11).mono();
                                    let en = comp.enabled;
                                    let idx = comp.index;
                                    let oid = obj.id.clone();
                                    if ui.button(if en { "вкл" } else { "выкл" }).small().outline().clicked() {
                                        app.game3d_component_op(&root, oid.clone(), CompOp::SetEnabled(idx, !en));
                                    }
                                    if ui.button("убрать").small().outline().clicked() {
                                        app.game3d_component_op(&root, oid.clone(), CompOp::Remove(idx));
                                    }
                                });
                            }
                            let mut comp_buf = state.comp_class_input.clone();
                            ui.text_input(&mut comp_buf).w_fill();
                            if comp_buf != state.comp_class_input {
                                if let Some(st) = app.game3d.projects.get_mut(&root) {
                                    st.comp_class_input = comp_buf.clone();
                                }
                            }
                            ui.row().gap(6).children(|ui| {
                                let online = state.engine == EngineStatus::Online;
                                if ui.button("+ Компонент").small().outline().disabled(!online || comp_buf.trim().is_empty()).clicked() {
                                    app.game3d_component_op(&root, obj.id.clone(), CompOp::Add(comp_buf.trim().to_string()));
                                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                                        st.comp_class_input.clear();
                                    }
                                }
                                if ui.button("Классы…").small().outline().clicked() {
                                    app.game3d_list_comp_classes(&root);
                                }
                                if ui.button("Vork-превью").small().outline().disabled(!online).clicked() {
                                    app.game3d_vork_preview(&root, obj.name.clone());
                                }
                            });
                            if let Some(bmp) = state.vork_preview.clone() {
                                let w = ui.available_width().max(1.0);
                                ui.image(&bmp).size(w, w * 9.0 / 16.0).alt("vork-превью объекта");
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
                    // Manual retry semantics (the video studio's pattern):
                    // a failed boot must not be a life sentence — reset to
                    // Offline so ensure's guard passes again. The auto-boot
                    // deliberately does NOT do this: retry loops are the
                    // user's decision, not every frame's.
                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                        if st.engine == EngineStatus::Failed {
                            st.engine = EngineStatus::Offline;
                        }
                    }
                    app.ensure_game3d_backend(&root);
                }
                if ui.button("Снимок").icon(IconName::Camera).small().clicked() && engine_online {
                    app.request_game3d_screenshot(&root);
                }
                // Live broadcast: a streamed viewport (camera orbit by
                // drag, object drags, click select) instead of one-shot
                // snapshots. Stop is always available while live, even
                // if the engine just died underneath the loop.
                let live = state.as_ref().map(|s| s.live).unwrap_or(false);
                if ui.button(if live { "LIVE: стоп" } else { "LIVE" }).small().clicked() && (engine_online || live) {
                    app.toggle_game3d_live(&root);
                }
                if live {
                    ui.text("трансляция…drag — камера/объект, клик — выбор").text_size(11).text_color(tk.faint);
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
                // Undo/redo read the engine's own availability — hydration
                // at boot plus a re-query after every mutation keep the
                // mirrors on the truth (a fresh scene honestly shows both
                // dead: there is nothing to pop yet).
                let (can_undo, can_redo) = state.as_ref().map(|s| (s.can_undo, s.can_redo)).unwrap_or((false, false));
                if ui.button("Отменить").icon(IconName::Undo).small().outline().disabled(!(engine_online && !busy) || !can_undo).clicked() {
                    app.game3d_undo(&root, false);
                }
                if ui.button("Вернуть").icon(IconName::Redo).small().outline().disabled(!(engine_online && !busy) || !can_redo).clicked() {
                    app.game3d_undo(&root, true);
                }
            });

            // transport + level row: play-in-editor verbs and Save — the
            // original toolbar's playback cluster, driven by the measured
            // query_scene truth rather than the click's hope.
            ui.row().w_fill().p(8).gap(8).items_center().children(|ui| {
                let Some(state) = &state else { return };
                let online = state.engine == EngineStatus::Online;
                let (building, running, paused) = (state.play_building, state.play_running, state.play_paused);
                if ui.button("Играть").icon(IconName::Play).small().disabled(!online || building || running).clicked() {
                    app.game3d_play(&root, "play");
                }
                if running && !paused {
                    if ui.button("Пауза").icon(IconName::Pause).small().clicked() {
                        app.game3d_play(&root, "pause");
                    }
                } else if ui.button("Продолжить").icon(IconName::Play).small().disabled(!(running && paused)).clicked() {
                    app.game3d_play(&root, "resume");
                }
                if ui.button("Стоп").icon(IconName::Stop).small().disabled(!(running || paused)).clicked() {
                    app.game3d_play(&root, "stop");
                }
                if ui.button("Шаг").icon(IconName::SkipForward).small().disabled(!(running && paused)).clicked() {
                    app.game3d_play(&root, "step");
                }
                if building {
                    ui.text("сборка игры…").text_size(11).text_color(tk.warning);
                } else if let Some(err) = &state.play_error {
                    ui.text(format!("игра: {err}")).text_size(11).text_color(tk.danger);
                } else if running {
                    ui.text(if paused { "игра: пауза" } else { "игра идёт" }).text_size(11).text_color(tk.success);
                }
                ui.spacer();
                if state.unsaved {
                    ui.text("● несохранено").text_size(11).text_color(tk.warning);
                }
                if ui.button("Сохранить").icon(IconName::Save).small().disabled(!online).clicked() {
                    app.game3d_save(&root);
                }
            });

            // view row: gizmo tool (mirrored engine-side so its overlay
            // agrees with our drag grammar), snap, the display toggles and
            // the camera-mode cycle — measured wire values (live probe):
            // select/move/rotate/scale; perspective/orthographic/top/front/side.
            ui.row().w_fill().p(8).gap(6).items_center().children(|ui| {
                let Some(state) = &state else { return };
                let online = state.engine == EngineStatus::Online;
                for (tool, label) in [(VpTool::Select, "Выбор"), (VpTool::Move, "Перенос"), (VpTool::Rotate, "Поворот"), (VpTool::Scale, "Масштаб")] {
                    if ui.button(label).small().outline().disabled(state.vp_tool == tool).clicked() {
                        if let Some(st) = app.game3d.projects.get_mut(&root) {
                            st.vp_tool = tool;
                        }
                        // The local switch always applies — it steers OUR
                        // drag grammar. The engine mirror only fires online:
                        // offline it would spawn a boot just for a gizmo
                        // hint, and the boot hydration re-mirrors the tool
                        // once the engine is actually up.
                        if online {
                            let wire = match tool {
                                VpTool::Move => "move",
                                VpTool::Rotate => "rotate",
                                VpTool::Scale => "scale",
                                VpTool::Select => "select",
                            };
                            app.game3d_set_view(&root, Some(wire), None, None, None, None);
                        }
                    }
                }
                let snap = state.vp_snap;
                if ui.button(if snap { "snap ✓" } else { "snap" }).small().outline().clicked() {
                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                        st.vp_snap = !snap;
                    }
                }
                ui.text("·").text_size(11).text_color(tk.faint);
                if ui.button(if state.show_grid { "сетка ✓" } else { "сетка" }).small().outline().disabled(!online).clicked() {
                    app.game3d_set_view(&root, None, None, Some(!state.show_grid), None, None);
                }
                if ui.button(if state.show_wireframe { "каркас ✓" } else { "каркас" }).small().outline().disabled(!online).clicked() {
                    app.game3d_set_view(&root, None, None, None, Some(!state.show_wireframe), None);
                }
                if ui.button(if state.show_lighting { "свет ✓" } else { "свет" }).small().outline().disabled(!online).clicked() {
                    app.game3d_set_view(&root, None, None, None, None, Some(!state.show_lighting));
                }
                ui.spacer();
                let mode = if state.camera_mode.is_empty() { "perspective" } else { state.camera_mode.as_str() };
                let next = match mode {
                    "perspective" => "orthographic",
                    "orthographic" => "top",
                    "top" => "front",
                    "front" => "side",
                    _ => "perspective",
                };
                if ui.button(format!("камера: {mode}")).small().outline().disabled(!online).clicked() {
                    app.game3d_set_view(&root, None, Some(next), None, None, None);
                }
            });
            ui.column().w(1).w_fill().h(1).bg(t.border).children(|_| {});

            // viewport — the live surface. The press point decides the
            // gesture (the design surface's grammar grammar): press on an
            // object drags it along its ground plane, press on empty space
            // orbits the camera in place, and a press-release under the
            // movement threshold is a click-to-select. Picking projects
            // every scene object through the pose that drew the frame —
            // the engine has no ray-pick MCP tool, and the projection
            // mirrors the renderer's own.
            #[derive(Default)]
            struct VpOutcome {
                select: Option<String>,
                camera: Option<opaline_game3d::client::CameraPose>,
                move_to: Option<(String, [f64; 3])>,
                rotate_to: Option<(String, [f64; 3])>,
                scale_to: Option<(String, [f64; 3])>,
                /// None = leave stored drag; Some(None) = clear; Some(Some) = store.
                drag_next: Option<Option<VpDrag>>,
                /// An object drag ended — relist the scene once.
                release_move: bool,
                /// An orbit drag ended — pull one fresh frame when not live.
                orbit_released_moved: bool,
            }
            const VP_CLICK_PX: f32 = 5.0;
            let picked: VpOutcome = ui.column().w_fill().h_fill().p(8).children(|ui| {
                let mut out = VpOutcome::default();
                if let Some(bitmap) = state.as_ref().and_then(|s| s.screenshot.clone()) {
                    let w = ui.available_width().max(1.0);
                    let h = w * 9.0 / 16.0;
                    let (_, resp) = ui.column().size(w, h).children_with_response(|ui| {
                        ui.image(&bitmap).size(w, h).alt("кадр вьюпорта");
                    });
                    let rect = resp.rect();
                    let aspect = if rect.h > 1.0 { rect.w / rect.h } else { 16.0 / 9.0 };
                    let norm_of = |p: (f32, f32)| -> Option<(f32, f32)> {
                        if rect.w > 1.0 && rect.h > 1.0 {
                            let nx = (p.0 - rect.x) / rect.w;
                            let ny = (p.1 - rect.y) / rect.h;
                            (nx >= 0.0 && nx <= 1.0 && ny >= 0.0 && ny <= 1.0).then_some((nx, ny))
                        } else {
                            None
                        }
                    };
                    let norm_clamped = |p: (f32, f32)| -> Option<(f32, f32)> {
                        if rect.w > 1.0 && rect.h > 1.0 {
                            Some((
                                ((p.0 - rect.x) / rect.w).clamp(0.0, 1.0),
                                ((p.1 - rect.y) / rect.h).clamp(0.0, 1.0),
                            ))
                        } else {
                            None
                        }
                    };
                    let pose = state.as_ref().and_then(|s| s.camera);
                    let rows: Vec<SceneObjectRow> = state
                        .as_ref()
                        .map(|s| s.scene_objects.clone())
                        .unwrap_or_default();
                    let pick_id = |norm: (f32, f32)| -> Option<String> {
                        let pose = pose?;
                        let objs: Vec<opaline_game3d::client::SceneObject> = rows
                            .iter()
                            .map(|o| opaline_game3d::client::SceneObject {
                                id: o.id.clone(),
                                name: o.name.clone(),
                                kind: o.kind.clone(),
                                position: o.position,
                                ..Default::default()
                            })
                            .collect();
                        pose.pick(norm, aspect, &objs, 0.06).map(|o| o.id.clone())
                    };
                    let drag_now = state.as_ref().and_then(|s| s.vp_drag.clone());
                    let tool = state.as_ref().map(|s| s.vp_tool).unwrap_or_default();
                    let snap = state.as_ref().map(|s| s.vp_snap).unwrap_or(false);
                    let pos = ui.pointer();
                    if resp.pressed() {
                        if drag_now.is_none() {
                            // Press edge: the point under the cursor decides,
                            // the active tool decides what a drag ON an
                            // object means — select clicks/orbits only, the
                            // gizmo tools drag their own transform field.
                            if let Some(p) = pos {
                                if let Some(norm) = norm_of(p) {
                                    match (pick_id(norm), tool) {
                                        (Some(id), VpTool::Move) if !rows.iter().any(|o| o.id == id && o.locked) => {
                                            if let Some(row) = rows.iter().find(|o| o.id == id) {
                                                let plane_y = row.position[1];
                                                let grab_offset = pose
                                                    .and_then(|camera| camera.ground_hit(norm, aspect, plane_y))
                                                    .map(|hit| [row.position[0] - hit[0], 0.0, row.position[2] - hit[2]])
                                                    .unwrap_or([0.0, 0.0, 0.0]);
                                                out.drag_next = Some(Some(VpDrag::MoveObject {
                                                    id: row.id.clone(),
                                                    plane_y,
                                                    grab_offset,
                                                    last_norm: norm,
                                                    moved: 0.0,
                                                }));
                                                out.select = Some(row.id.clone());
                                            }
                                        }
                                        (Some(id), VpTool::Rotate) if !rows.iter().any(|o| o.id == id && o.locked) => {
                                            if let Some(row) = rows.iter().find(|o| o.id == id) {
                                                out.drag_next = Some(Some(VpDrag::RotateObject {
                                                    id: row.id.clone(),
                                                    press: p,
                                                    start_rotation: row.rotation,
                                                    moved: 0.0,
                                                }));
                                                out.select = Some(row.id.clone());
                                            }
                                        }
                                        (Some(id), VpTool::Scale) if !rows.iter().any(|o| o.id == id && o.locked) => {
                                            if let Some(row) = rows.iter().find(|o| o.id == id) {
                                                out.drag_next = Some(Some(VpDrag::ScaleObject {
                                                    id: row.id.clone(),
                                                    press: p,
                                                    start_scale: row.scale,
                                                    moved: 0.0,
                                                }));
                                                out.select = Some(row.id.clone());
                                            }
                                        }
                                        _ => {
                                            // Select-over-anything, empty
                                            // space and LOCKED objects share
                                            // the orbit grammar; the release's
                                            // click threshold still turns a
                                            // stationary press on an object
                                            // into a selection — locked rows
                                            // select but never transform-drag.
                                            out.drag_next = Some(Some(VpDrag::Orbit { last: p, moved: 0.0 }));
                                        }
                                    }
                                }
                            }
                        } else if let Some(drag) = &drag_now {
                            // Held: advance the gesture from frame to frame.
                            match drag {
                                VpDrag::Orbit { last, moved } => {
                                    if let (Some(p), Some(mut new_pose)) = (pos, pose) {
                                        let dx = p.0 - last.0;
                                        let dy = p.1 - last.1;
                                        new_pose.yaw += dx as f64 * 0.005;
                                        new_pose.pitch = (new_pose.pitch - dy as f64 * 0.005).clamp(-1.45, 1.45);
                                        out.camera = Some(new_pose);
                                        out.drag_next = Some(Some(VpDrag::Orbit {
                                            last: p,
                                            moved: moved + dx.abs() + dy.abs(),
                                        }));
                                    }
                                }
                                VpDrag::MoveObject { id, plane_y, grab_offset, last_norm, moved } => {
                                    if let (Some(p), Some(camera)) = (pos, pose) {
                                        if let Some(norm) = norm_clamped(p) {
                                            let moved2 = moved
                                                + ((norm.0 - last_norm.0) * rect.w).abs()
                                                + ((norm.1 - last_norm.1) * rect.h).abs();
                                            if let Some(hit) = camera.ground_hit(norm, aspect, *plane_y) {
                                                let (mut x, mut z) = (hit[0] + grab_offset[0], hit[2] + grab_offset[2]);
                                                if snap {
                                                    x = (x / 0.5).round() * 0.5;
                                                    z = (z / 0.5).round() * 0.5;
                                                }
                                                out.move_to = Some((id.clone(), [x, *plane_y, z]));
                                            }
                                            out.drag_next = Some(Some(VpDrag::MoveObject {
                                                id: id.clone(),
                                                plane_y: *plane_y,
                                                grab_offset: *grab_offset,
                                                last_norm: norm,
                                                moved: moved2,
                                            }));
                                        }
                                    }
                                }
                                VpDrag::RotateObject { id, press, start_rotation, .. } => {
                                    if let Some(p) = pos {
                                        // Absolute grammar: the delta reads
                                        // from the press point every frame —
                                        // no accumulation, no drift, and
                                        // `moved` IS the total travel for
                                        // the release's click threshold.
                                        let dx = p.0 - press.0;
                                        let dy = p.1 - press.1;
                                        let mut rot = *start_rotation;
                                        rot[1] += dx as f64 * 0.5; // yaw — horizontal travel
                                        rot[0] += dy as f64 * 0.5; // pitch — vertical travel
                                        if snap {
                                            rot[0] = (rot[0] / 15.0).round() * 15.0;
                                            rot[1] = (rot[1] / 15.0).round() * 15.0;
                                            rot[2] = (rot[2] / 15.0).round() * 15.0;
                                        }
                                        out.rotate_to = Some((id.clone(), rot));
                                        out.drag_next = Some(Some(VpDrag::RotateObject {
                                            id: id.clone(),
                                            press: *press,
                                            start_rotation: *start_rotation,
                                            moved: dx.abs() + dy.abs(),
                                        }));
                                    }
                                }
                                VpDrag::ScaleObject { id, press, start_scale, .. } => {
                                    if let Some(p) = pos {
                                        let dx = p.0 - press.0;
                                        let factor = (1.0 + dx as f64 * 0.005).max(0.05);
                                        let mut sc = [start_scale[0] * factor, start_scale[1] * factor, start_scale[2] * factor];
                                        if snap {
                                            for v in &mut sc {
                                                // Snap must never round a
                                                // scale INTO zero — a 0-scale
                                                // object degenerates its mesh
                                                // and un-roundtrips the drag.
                                                *v = ((*v / 0.1).round() * 0.1).max(0.1);
                                            }
                                        }
                                        out.scale_to = Some((id.clone(), sc));
                                        out.drag_next = Some(Some(VpDrag::ScaleObject {
                                            id: id.clone(),
                                            press: *press,
                                            start_scale: *start_scale,
                                            moved: dx.abs(),
                                        }));
                                    }
                                }
                            }
                        }
                    }
                    if resp.released() {
                        if let Some(drag) = &drag_now {
                            out.drag_next = Some(None);
                            match drag {
                                VpDrag::Orbit { moved, .. } => {
                                    if *moved < VP_CLICK_PX {
                                        if let Some(p) = pos {
                                            if let Some(norm) = norm_of(p) {
                                                out.select = pick_id(norm);
                                            }
                                        }
                                    } else {
                                        out.orbit_released_moved = true;
                                    }
                                }
                                VpDrag::MoveObject { .. } | VpDrag::RotateObject { .. } | VpDrag::ScaleObject { .. } => {
                                    out.release_move = true;
                                }
                            }
                        }
                    }
                    out
                } else {
                    ui.column().w_fill().h_fill().justify_center().items_center().children(|ui| {
                        ui.icon(IconName::Camera).size(28).text_color(tk.faint);
                        ui.text("«Снимок» — один кадр, LIVE — прямая трансляция с камеры").text_size(12).text_color(tk.faint);
                    });
                    out
                }
            });
            if let Some(id) = &picked.select {
                if let Some(st) = app.game3d.projects.get_mut(&root) {
                    st.object_json = load_object_json(&root, st.scene_objects.iter().find(|o| o.id == *id));
                    st.model_recipe = st.object_json.as_ref().and_then(|(_, o)| load_model_recipe(&root, o));
                    st.selected = Some(id.clone());
                    st.log.push(format!("выбран: {id}"));
                }
                app.game3d_select(&root, id);
            }
            if let Some(drag_next) = &picked.drag_next {
                if let Some(st) = app.game3d.projects.get_mut(&root) {
                    st.vp_drag = drag_next.clone();
                }
            }
            if let Some(new_pose) = picked.camera {
                let inflight = app.game3d.projects.get(&root).map(|s| s.vp_cmd_inflight).unwrap_or(false);
                if !inflight {
                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                        st.vp_cmd_inflight = true;
                        // Optimistic: projections this frame already use the
                        // pose the engine is being told to adopt.
                        st.camera = Some(new_pose);
                    }
                    app.game3d_apply_camera(&root, new_pose);
                }
            }
            if let Some((id, new_pos)) = &picked.move_to {
                let inflight = app.game3d.projects.get(&root).map(|s| s.vp_cmd_inflight).unwrap_or(false);
                if !inflight {
                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                        st.vp_cmd_inflight = true;
                        if let Some(row) = st.scene_objects.iter_mut().find(|o| &o.id == id) {
                            row.position = *new_pos;
                        }
                    }
                    app.game3d_drag_move(&root, id.clone(), *new_pos);
                }
            }
            if let Some((id, rot)) = &picked.rotate_to {
                let inflight = app.game3d.projects.get(&root).map(|s| s.vp_cmd_inflight).unwrap_or(false);
                if !inflight {
                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                        st.vp_cmd_inflight = true;
                        if let Some(row) = st.scene_objects.iter_mut().find(|o| &o.id == id) {
                            row.rotation = *rot;
                        }
                    }
                    app.game3d_drag_transform(&root, id.clone(), Some(*rot), None);
                }
            }
            if let Some((id, sc)) = &picked.scale_to {
                let inflight = app.game3d.projects.get(&root).map(|s| s.vp_cmd_inflight).unwrap_or(false);
                if !inflight {
                    if let Some(st) = app.game3d.projects.get_mut(&root) {
                        st.vp_cmd_inflight = true;
                        if let Some(row) = st.scene_objects.iter_mut().find(|o| &o.id == id) {
                            row.scale = *sc;
                        }
                    }
                    app.game3d_drag_transform(&root, id.clone(), None, Some(*sc));
                }
            }
            if picked.release_move {
                app.game3d_refresh_scene(&root);
            }
            if picked.orbit_released_moved {
                let is_live = app.game3d.projects.get(&root).map(|s| s.live).unwrap_or(false);
                if !is_live {
                    app.request_game3d_screenshot(&root);
                }
            }

            // bottom strip — the design layout's Контент · Консоль row:
            // content files with their Import verb, the operations log,
            // and the engine's problems, side by side at one height.
            ui.row().w_fill().h(170).children(|ui| {
                // content strip: the workspace's canonical files — objects,
                // recipes, built meshes. GLBs carry the import verb because
                // the engine's asset pipeline is THEIR next step; object
                // files are already canonical and need none.
                ui.column().w(230).h_fill().p(8).children(|ui| {
                    ui.row().gap(6).items_center().children(|ui| {
                        section_label(ui, "Контент");
                        if ui.button("обновить").small().outline().clicked() {
                            app.game3d_refresh_content(&root);
                        }
                    });
                    ui.scroll().w_fill().h_fill().children(|ui| {
                        ui.column().w_fill().gap(2).children(|ui| {
                            if let Some(state) = &state {
                                if state.content_files.is_empty() {
                                    ui.text("пусто — объекты появятся через цепочку или агента").text_size(11).text_color(tk.faint).line_height(15);
                                }
                                for file in &state.content_files {
                                    ui.row().w_fill().gap(4).items_center().children(|ui| {
                                        ui.text(file).text_size(10).mono().text_color(tk.faint);
                                        if file.ends_with(".glb") {
                                            let rel = file.clone();
                                            if ui.button("импорт").small().outline().clicked() {
                                                app.game3d_import_asset(&root, rel);
                                            }
                                        }
                                    });
                                }
                            }
                        });
                    });
                });
                ui.column().w(1).h_fill().bg(t.border).children(|_| {});
                // operations log — the honest alternative to spinners.
                ui.column().w_fill().h_fill().p(8).children(|ui| {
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
                ui.column().w(1).h_fill().bg(t.border).children(|_| {});
                // problems — the engine's own build/problem list, one
                // refresh button away; empty means the engine is happy,
                // not that the section is broken.
                ui.column().w(230).h_fill().p(8).children(|ui| {
                    ui.row().gap(6).items_center().children(|ui| {
                        section_label(ui, "Проблемы");
                        if ui.button("обновить").small().outline().clicked() {
                            app.game3d_refresh_problems(&root);
                        }
                    });
                    ui.scroll().w_fill().h_fill().children(|ui| {
                        ui.column().w_fill().gap(2).children(|ui| {
                            if let Some(state) = &state {
                                if state.problems.is_empty() {
                                    ui.text("нет").text_size(11).text_color(tk.success);
                                }
                                for item in state.problems.iter().take(30) {
                                    ui.text(item).text_size(11).text_color(tk.warning).line_height(15);
                                }
                            }
                        });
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
                    // Undo/redo move the availability flags themselves —
                    // the relist alone would leave the toolbar stale.
                    app_refresh_scene_and_state(&root, &tx).await;
                }
                Err(err) => {
                    let _ = tx.send(Game3dEvent::Log { root, line: format!("{label}: {err:#}") });
                }
            }
            wake();
        });
    }
}

/// Relist the scene and re-query the overview (transport/unsaved state)
/// in one spawn — every mutation op ends here so the surface never shows
/// a stale hierarchy next to a fresh transport label.
async fn app_refresh_scene_and_state(root: &Path, tx: &Sender<Game3dEvent>) {
    if let Ok(objects) = crate::game3d_client::list_scene(root).await {
        let _ = tx.send(Game3dEvent::SceneObjects { root: root.to_path_buf(), objects });
    }
    if let Ok(state) = crate::game3d_client::query_scene(root).await {
        let _ = tx.send(Game3dEvent::PlayState { root: root.to_path_buf(), value: state });
    }
}

/// The content strip's listing: composite objects, model recipes and the
/// two mesh-build products, workspace-relative — pure filesystem, no
/// engine roundtrip, so the boot sequence and the refresh button share it.
fn list_content_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for (dir, ext) in [("objects", "object.json"), ("art/models", "model.json"), ("build/meshes", "glb"), ("build/painted", "glb")] {
        let base = root.join(dir);
        if let Ok(entries) = std::fs::read_dir(&base) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.ends_with(ext) {
                    files.push(format!("{dir}/{name}"));
                }
            }
        }
    }
    files.sort();
    files
}

/// One component mutation from the inspector.
#[derive(Clone, Debug)]
pub enum CompOp {
    SetEnabled(usize, bool),
    Remove(usize),
    Add(String),
}

/// Parse a get_components reply ({components:[{index,class_name,enabled}]}).
fn parse_component_list(v: &serde_json::Value) -> Vec<CompRow> {
    v.get("components")
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, c)| CompRow {
                    index: c.get("index").and_then(|x| x.as_u64()).unwrap_or(i as u64) as usize,
                    class_name: c.get("class_name").and_then(|x| x.as_str()).unwrap_or("?").to_string(),
                    enabled: c.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true),
                })
                .collect()
        })
        .unwrap_or_default()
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

/// The recipe behind a composite object, when its model aspect names a
/// `opaline-model/v1` file that still parses. Losses are silent because
/// the inspector renders the section's absence honestly — a missing
/// recipe is not a sliderless object, it is no model section at all.
fn load_model_recipe(root: &Path, object: &GameObject) -> Option<(String, opaline_model3d::ModelRecipe)> {
    let model = object.model.as_ref()?;
    let recipe = opaline_model3d::ModelRecipe::load(&root.join(model)).ok()?;
    Some((model.clone(), recipe))
}

/// Pointer-x → param value for the slider track: linear across the
/// padded width, snapped to the declared step when there is one. A free
/// function because the math is the part a test can pin without ever
/// touching the engine — the drag wiring around it is thin.
pub(crate) fn slider_value_at(x: f32, width: f32, min: f64, max: f64, step: Option<f64>) -> f64 {
    let clamped = x.clamp(4.0, (width - 4.0).max(5.0));
    let frac = ((clamped - 4.0) / (width - 8.0).max(1.0)) as f64;
    let raw = min + frac * (max - min);
    match step {
        Some(st) if st > 0.0 => min + ((raw - min) / st).round() * st,
        _ => raw,
    }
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
