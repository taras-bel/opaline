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
        .map(|o| SceneObjectRow { id: o.id.clone(), name: o.name.clone(), kind: o.kind.clone(), position: o.position })
        .collect())
}

/// Pull one frame out of the live viewport together with the camera pose
/// that (approximately) rendered it — the pose lets the surface turn a
/// click on the bitmap into a scene-object pick without a ray-cast tool.
/// The editor writes the png; we read it back and clean up — the file is
/// a transfer, not an artifact.
pub async fn pull_screenshot(workspace: &Path) -> Result<(Vec<u8>, Option<opaline_game3d::client::CameraPose>)> {
    let backend = shared_pool().open(workspace).await?;
    let pose = backend.client.get_camera().await.ok();
    let target = std::env::temp_dir().join(format!("opaline-shot-{}.png", std::process::id()));
    client_shot(&backend.client, &target).await?;
    let bytes = std::fs::read(&target).context("read screenshot back")?;
    std::fs::remove_file(&target).ok();
    Ok((bytes, pose))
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

async fn client_shot(client: &opaline_game3d::client::PulsarClient, target: &Path) -> Result<()> {
    client.screenshot(target, 1600, 900).await?;
    Ok(())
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

/// Create the hidden project skeleton. Needs the engine checkout; without
/// one the honest answer is a clear error, never a half-written tree.
pub async fn scaffold_project(workspace: &Path, game: &str) -> Result<PathBuf> {
    let Some(checkout) = engine_checkout() else {
        bail!("нет checkout движка — задайте OPALINE_PULSAR_CHECKOUT на исходники Pulsar-Native (build-linked установка в дорожной карте)");
    };
    opaline_game3d::project::scaffold(workspace, game, &checkout)
}
