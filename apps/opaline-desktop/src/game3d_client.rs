//! Desktop-side bridge into opaline-game3d: small async wrappers the
//! surface spawns on the wiring runtime. Every function is stateless from
//! the UI's point of view — the crate's shared backend pool and studio
//! registry hold the actual processes, keyed by workspace root.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::game3d_editor::SceneObjectRow;
use opaline_game3d::supervise::shared_pool;

/// Where the engine source checkout lives for build-linked operations.
/// The managed install is a later milestone; until then the environment
/// override is the honest answer, and its absence degrades only the
/// compile paths — scene editing works against the release editor.
pub(crate) fn engine_checkout() -> Option<PathBuf> {
    std::env::var("OPALINE_PULSAR_CHECKOUT").ok().map(PathBuf::from).filter(|p| p.join("crates/core/pulsar_game").is_dir())
}

/// Bring the editor up for the workspace's hidden project and list the
/// scene. First boot is tens of seconds — callers spawn, never await inline.
pub async fn boot_and_list(workspace: &Path) -> Result<Vec<SceneObjectRow>> {
    let backend = shared_pool().open(workspace).await?;
    list_scene_with(&backend.client).await
}

pub async fn list_scene(workspace: &Path) -> Result<Vec<SceneObjectRow>> {
    let backend = shared_pool().open(workspace).await?;
    list_scene_with(&backend.client).await
}

async fn list_scene_with(client: &opaline_game3d::client::PulsarClient) -> Result<Vec<SceneObjectRow>> {
    let objects = client.list_objects().await?;
    Ok(objects
        .into_iter()
        .map(|o| SceneObjectRow {
            id: o.id.clone(),
            name: o.name.clone(),
            kind: o.kind.clone(),
            position: o.position,
            rotation: o.rotation,
            scale: o.scale,
            parent_id: o.parent_id.clone(),
            child_count: o.child_count,
            visible: o.visible,
            locked: o.locked,
            components: o.components.clone(),
        })
        .collect())
}

/// Pull one frame out of the live viewport together with the camera pose
/// that (approximately) rendered it — the pose lets the surface turn a
/// click on the bitmap into a scene-object pick without a ray-cast tool.
/// The editor writes the png; we read it back and clean up — the file is
/// a transfer, not an artifact.
pub async fn pull_screenshot(workspace: &Path) -> Result<(Vec<u8>, Option<opaline_game3d::client::CameraPose>)> {
    pull_frame(workspace, 1600, 900).await
}

/// One viewport frame at an explicit size — the live loop's unit. Smaller
/// frames turn around faster (the engine renders and encodes per call),
/// which is what makes a broadcast rather than a slideshow affordable;
/// the one-shot path above keeps the full 1600×900 for inspection.
pub async fn pull_frame(workspace: &Path, width: u32, height: u32) -> Result<(Vec<u8>, Option<opaline_game3d::client::CameraPose>)> {
    let backend = shared_pool().open(workspace).await?;
    let pose = backend.client.get_camera().await.ok();
    // Unique per pull: the live loop and a manual high-res shot can be in
    // flight at once, and a shared transfer filename would hand one of
    // them the other's frame (pid alone was the original naming).
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let target = std::env::temp_dir().join(format!("opaline-shot-{}-{nanos}.png", std::process::id()));
    backend.client.screenshot(&target, width, height).await?;
    let bytes = std::fs::read(&target).context("read screenshot back")?;
    std::fs::remove_file(&target).ok();
    Ok((bytes, pose))
}

/// Move the editor viewport camera — the live surface's orbit gesture
/// lands here (eye fixed, yaw/pitch change), one MCP call per applied
/// gesture step.
pub async fn set_camera(workspace: &Path, eye: [f64; 3], yaw: f64, pitch: f64) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_camera(eye, yaw, pitch).await
}

/// The viewport's continuous-render switch: live mode turns it on so
/// frames draw without a screenshot request forcing them; leaving live
/// mode turns it off so a headless backend stops burning GPU per frame.
pub async fn set_keep_rendering(workspace: &Path, keep: bool) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_keep_rendering(keep).await
}

/// Engine-side undo — one global history for every scene mutation, the
/// same stack the editor's own toolbar pops.
pub async fn undo(workspace: &Path) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.undo().await
}

pub async fn redo(workspace: &Path) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.redo().await
}

/// Point the editor's selection at an object — the click-through path:
/// the surface picks locally, the engine confirms visually.
pub async fn select(workspace: &Path, id: &str) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.select_object(id).await
}

/// The vertical slice: crate object through the whole chain into the scene.
pub async fn place_test_object(workspace: &Path) -> Result<String> {
    let checkout = engine_checkout();
    let studio = opaline_game3d::studio::studio_for(workspace).await;
    let mut studio = studio.lock().await;
    if let Some(checkout) = checkout {
        // rebuild with the checkout when the registry created a bare one
        *studio = opaline_game3d::studio::GameStudio::new(workspace).with_engine_checkout(&checkout);
    }
    let ordinal = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() % 100_000).unwrap_or(0);
    let name = format!("crate{ordinal}");
    let rust_color = [0.62, 0.32, 0.14, 1.0];
    studio.build_and_place_crate_object(&name, rust_color, [0.0, 2.0, -8.0]).await
}

/// cargo check on the hidden project — the agent loop's verification,
/// surfaced in the operations log.
pub async fn verify_code(workspace: &Path) -> Result<(), String> {
    let root = opaline_game3d::project::hidden_project_dir(workspace);
    if !root.join("Cargo.toml").is_file() {
        return Err("проект ещё не скаффолднут — скрытое дерево отсутствует".into());
    }
    opaline_game3d::project::cargo_check(&root).await
}

pub async fn set_position(workspace: &Path, id: &str, position: [f64; 3]) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_position(id, position).await
}

/// Full transform (inspector Apply / rotate+scale drags).
pub async fn set_transform(
    workspace: &Path,
    id: &str,
    position: Option<[f64; 3]>,
    rotation: Option<[f64; 3]>,
    scale: Option<[f64; 3]>,
) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_transform(id, position, rotation, scale).await
}

/// Hierarchy eye/lock toggles.
pub async fn set_object_flags(workspace: &Path, id: &str, visible: Option<bool>, locked: Option<bool>) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_object_flags(id, visible, locked).await
}

pub async fn duplicate_object(workspace: &Path, id: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.duplicate_object(id, None).await
}

pub async fn delete_object(workspace: &Path, id: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.delete_objects(&[id]).await
}

pub async fn rename_object(workspace: &Path, id: &str, name: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.rename_object(id, name).await
}

/// Scene overview (play state, unsaved flag, counts) — the status line
/// and the playback buttons' enabled state read this.
pub async fn query_scene(workspace: &Path) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.query_scene().await
}

/// Play-in-editor verbs: play/stop/pause/resume/step (step carries frames).
pub async fn play_control(workspace: &Path, action: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    if action == "step" {
        backend.client.play_step(1).await
    } else {
        backend.client.play_control(action).await
    }
}

/// Persist the level (the editor's Save; edits live in memory until this).
pub async fn save_scene(workspace: &Path) -> Result<()> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.save_scene().await
}

/// Toolbar display settings (gizmo tool mirrored engine-side, camera
/// mode, grid/wireframe/lighting).
pub async fn set_view_options(
    workspace: &Path,
    transform_tool: Option<&str>,
    camera_mode: Option<&str>,
    show_grid: Option<bool>,
    show_wireframe: Option<bool>,
    show_lighting: Option<bool>,
) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend
        .client
        .set_view_options(transform_tool, camera_mode, show_grid, show_wireframe, show_lighting)
        .await
}

/// The selected object's components for the inspector section.
pub async fn get_components(workspace: &Path, id: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.get_components(id).await
}

/// Component class catalogue for the Add Component picker.
pub async fn list_component_classes(workspace: &Path) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.list_component_classes(None).await
}

pub async fn add_component(workspace: &Path, id: &str, class_name: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.add_component(id, class_name).await
}

pub async fn set_component_enabled(workspace: &Path, id: &str, index: usize, enabled: bool) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_component_enabled(id, index, enabled).await
}

pub async fn remove_component(workspace: &Path, id: &str, index: usize) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.remove_component(id, index).await
}

/// Build status + problems list for the Проблемы section.
pub async fn build_problems(workspace: &Path) -> Result<Vec<String>> {
    let backend = shared_pool().open(workspace).await?;
    let status = backend.client.build_status().await?;
    let mut out: Vec<String> = status
        .problems
        .iter()
        .filter_map(|p| p.get("title").and_then(|t| t.as_str()).map(str::to_string))
        .collect();
    if let Some(last) = &status.last_build {
        if last.outcome != "success" {
            out.push(format!("сборка {}: {} — {}", last.name, last.outcome, last.detail));
        }
    }
    Ok(out)
}

/// Import a GLB through the engine's asset pipeline (content strip's
/// Import button) — options default like the measured chain.
pub async fn import_asset(workspace: &Path, source: &Path) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    let options = backend.client.asset_import_options(source).await?;
    backend.client.asset_import(source, options).await
}

pub async fn describe_component_class(workspace: &Path, class_name: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.describe_component_class(class_name).await
}

pub async fn set_component_properties(
    workspace: &Path,
    id: &str,
    properties: serde_json::Value,
    component_index: Option<usize>,
    class_name: Option<&str>,
) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_component_properties(id, properties, component_index, class_name).await
}

pub async fn revert_component_property(
    workspace: &Path,
    id: &str,
    property: &str,
    component_index: Option<usize>,
) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.revert_component_property(id, property, component_index, None).await
}

pub async fn duplicate_component(workspace: &Path, id: &str, index: usize) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.duplicate_component(id, index).await
}

pub async fn move_objects(
    workspace: &Path,
    ids: Vec<String>,
    translate: Option<[f64; 3]>,
    rotate: Option<[f64; 3]>,
    scale_by: Option<[f64; 3]>,
) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.move_objects(Some(ids), translate, rotate, scale_by).await
}

pub async fn reparent_object(workspace: &Path, id: &str, new_parent_id: Option<&str>) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.reparent_object(id, new_parent_id).await
}

/// Spawn one empty object at the origin — the hierarchy panel's "+ объект".
/// Returns the engine-assigned id so the surface can select it right away:
/// a spawn the user then has to HUNT in the tree is only half the verb.
pub async fn spawn_object(workspace: &Path, name: &str) -> Result<String> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.spawn_object(name).await
}

pub async fn reorder_object(workspace: &Path, id: &str, direction: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.reorder_object(id, direction).await
}

pub async fn list_classes(workspace: &Path) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.list_classes().await
}

pub async fn place_class(
    workspace: &Path,
    class: &str,
    parent_id: Option<&str>,
    position: Option<[f64; 3]>,
) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.place_class(class, parent_id, position, None, None).await
}

pub async fn get_class_instance(workspace: &Path, id: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.get_class_instance(id).await
}

pub async fn set_class_variable(workspace: &Path, id: &str, name: &str, value: serde_json::Value) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_class_variable(id, name, value).await
}

pub async fn revert_class_slot(workspace: &Path, id: &str, slot_id: &str, path: Option<&str>) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.revert_class_slot(id, slot_id, path).await
}

pub async fn set_debug_view(workspace: &Path, mode: u32) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_debug_view(mode).await
}

pub async fn set_session_setting(workspace: &Path, owner: &str, key: &str, value: &str) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.set_session_setting(owner, key, value).await
}

/// Generic engine passthrough (see PulsarClient::call_raw) — the agent
/// tool's completeness hatch and the surface's for tools without a
/// typed wrapper yet.
pub async fn call_raw(workspace: &Path, tool: &str, args: serde_json::Value) -> Result<serde_json::Value> {
    let backend = shared_pool().open(workspace).await?;
    backend.client.call_raw(tool, args).await
}

/// Path-traced single-object preview through vork — bytes of the render,
/// read back the same transfer way frames are.
pub async fn vork_preview(workspace: &Path, object_name: &str) -> Result<Vec<u8>> {
    let glb = workspace.join("build/painted").join(format!("{object_name}.glb"));
    if !glb.is_file() {
        bail!("no built GLB for '{object_name}' — постройте объект через game_asset");
    }
    let out = workspace.join(".opaline/game3d/vork").join(format!("preview-{object_name}.png"));
    let rendered = opaline_game3d::vork::execute_vork_preview(workspace, &glb, &out).await?;
    let bytes = tokio::fs::read(&rendered).await.context("read vork preview back")?;
    Ok(bytes)
}

/// Create the hidden project skeleton. Needs the engine checkout; without
/// one the honest answer is a clear error, never a half-written tree.
pub async fn scaffold_project(workspace: &Path, game: &str) -> Result<PathBuf> {
    let Some(checkout) = engine_checkout() else {
        bail!("нет checkout движка — задайте OPALINE_PULSAR_CHECKOUT на исходники Pulsar-Native (build-linked установка в дорожной карте)");
    };
    scaffold_project_with_checkout(workspace, game, &checkout)
}

/// The explicit-checkout variant — tests (and callers that already know
/// the checkout) skip the env indirection entirely: a process-global env
/// write races parallel readers (edition 2024 marks set_var unsafe).
pub fn scaffold_project_with_checkout(workspace: &Path, game: &str, checkout: &Path) -> Result<PathBuf> {
    opaline_game3d::project::scaffold(workspace, game, checkout)
}
