//! Pipeline executors: the ops that turn recipes into artifacts.
//!
//! Every executor is one node type of the asset graph. The chain the
//! design document locks in: declarative recipe in, verification on the
//! result, staged output swap. The first measured chain (phase 0 redone
//! through the crate): MaterialCraft graph_new → node_add → node_connect →
//! node_param → outputs_export produces the seven texture maps of a PBR
//! material — validated live 2026-12-25.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::craft::{CraftClient, CraftTool};
use crate::pipeline::{commit_staged, staged_path};

/// A declarative material recipe — what the agent writes and the inspector
/// edits. Nodes reference library defs by id; connections are port-indexed.
/// Deliberately close to MaterialCraft's own grammar: translation stays a
/// thin, auditable layer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaterialRecipe {
    pub format: String,
    #[serde(default = "default_size")]
    pub size: u32,
    #[serde(default)]
    pub nodes: Vec<RecipeNode>,
    #[serde(default)]
    pub connections: Vec<RecipeConnection>,
}

fn default_size() -> u32 {
    1024
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecipeNode {
    /// Local name the connections reference.
    pub name: String,
    /// MaterialCraft library def id (uniform, noise, blend, output…).
    pub def: String,
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecipeConnection {
    pub from: String,
    /// Port ids, not indices — measured: the wire addresses ports by their
    /// string id ("output", "input"), and empty means the tool's default
    /// routing (omitted on the wire).
    #[serde(default)]
    pub from_port: String,
    pub to: String,
    #[serde(default)]
    pub to_port: String,
}

impl MaterialRecipe {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse material recipe {}", path.display()))
    }

    pub fn uniform_color(_name: &str, rgba: [f64; 4]) -> Self {
        Self {
            format: "opaline-material/v1".into(),
            size: default_size(),
            nodes: vec![
                RecipeNode {
                    name: "color".into(),
                    def: "uniform".into(),
                    params: BTreeMap::from([("color".into(), json!(rgba))]),
                },
                RecipeNode { name: "out".into(), def: "output".into(), params: BTreeMap::new() },
            ],
            connections: vec![RecipeConnection { from: "color".into(), from_port: String::new(), to: "out".into(), to_port: String::new() }],
        }
    }
}

/// The result of one material build: texture files written, keyed by channel.
pub struct MaterialBuildOutput {
    pub files: Vec<PathBuf>,
}

/// Execute `material.build`: compile the recipe through a headless
/// MaterialCraft session into the texture set. Textures land in `out_dir`
/// under the workspace; the export is verified by file existence — the
/// staged-swap discipline applies at the graph level, where outputs are
/// final artifact paths.
pub async fn execute_material_build(
    workspace: &Path,
    recipe: &MaterialRecipe,
    graph_name: &str,
    out_dir: &Path,
) -> Result<MaterialBuildOutput> {
    let client = CraftClient::spawn(CraftTool::Material, workspace).await?;

    client
        .call_structured("graph_new", json!({ "name": graph_name, "size": recipe.size }))
        .await
        .context("materialcraft graph_new")?;

    // Nodes first, connections after — ids are engine-assigned ints, the
    // recipe's names are the translation table.
    let mut ids: BTreeMap<String, u64> = BTreeMap::new();
    for node in &recipe.nodes {
        let created = client
            .call_structured("node_add", json!({ "def": node.def }))
            .await
            .with_context(|| format!("node_add {}", node.def))?;
        let id = created
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow::anyhow!("node_add {} returned no id", node.def))?;
        ids.insert(node.name.clone(), id);
        for (param, value) in &node.params {
            client
                .call_structured("node_param", json!({ "id": id, "param": param, "value": value }))
                .await
                .with_context(|| format!("node_param {param} on {}", node.def))?;
        }
    }
    for conn in &recipe.connections {
        let from = ids.get(&conn.from).with_context(|| format!("connection from unknown node {}", conn.from))?;
        let to = ids.get(&conn.to).with_context(|| format!("connection to unknown node {}", conn.to))?;
        // Ports go on the wire only when the recipe names them: the empty
        // default routes correctly on its own (measured), and an explicit
        // port must be the string id — integers are rejected despite what
        // inputSchema claims.
        let mut wire = json!({ "from": from, "to": to });
        if !conn.from_port.is_empty() {
            wire["fromPort"] = json!(conn.from_port);
        }
        if !conn.to_port.is_empty() {
            wire["toPort"] = json!(conn.to_port);
        }
        client
            .call_structured("node_connect", wire)
            .await
            .with_context(|| format!("connect {} → {}", conn.from, conn.to))?;
    }

    // outputs_export writes into the confinement root — paths are relative
    // to the workspace per the measured tool grammar.
    let rel_dir = out_dir
        .strip_prefix(workspace)
        .unwrap_or(out_dir)
        .to_string_lossy()
        .replace('\\', "/");
    std::fs::create_dir_all(out_dir).ok();
    let exported = client
        .call_structured("outputs_export", json!({ "dir": rel_dir }))
        .await
        .context("materialcraft outputs_export")?;

    // Verify: the files the engine claims must exist — a build that lies
    // is a failed build, never a green cache entry.
    let mut files = Vec::new();
    let empty = Vec::new();
    let claimed = exported.get("files").and_then(Value::as_array).unwrap_or(&empty);
    for file in claimed {
        let Some(rel) = file.as_str() else { continue };
        let path = workspace.join(rel);
        if path.is_file() {
            files.push(path);
        } else {
            bail!("materialcraft claims {} but the file is absent — export failed honestly", rel);
        }
    }
    if files.is_empty() {
        bail!("materialcraft exported no files for {graph_name}");
    }
    Ok(MaterialBuildOutput { files })
}

/// Execute `texture.paint`: mesh + material package → painted GLB with
/// embedded textures. Measured chain (2026-12-25): TextureCraft's
/// material_load consumes MaterialCraft's .mcmat natively — the layer the
/// material becomes is the engine's own representation, no format bridge
/// needed. The mesh lands in the confinement root before the session
/// because mesh_import reads relative paths.
pub async fn execute_texture_paint(
    workspace: &Path,
    mesh_path: &Path,
    mcmat_path: &Path,
    out_glb: &Path,
) -> Result<PathBuf> {
    let client = CraftClient::spawn(CraftTool::Texture, workspace).await?;

    let rel = |p: &Path| -> String {
        p.strip_prefix(workspace).unwrap_or(p).to_string_lossy().replace('\\', "/")
    };

    // project_new with a template mesh, then mesh_import replaces it — the
    // measured flow: import targets the project, not the other way round.
    client
        .call_structured("project_new", json!({ "mesh": "cube", "resolution": 1024 }))
        .await
        .context("texturecraft project_new")?;
    client
        .call_structured("mesh_import", json!({ "path": rel(mesh_path) }))
        .await
        .context("texturecraft mesh_import")?;
    client
        .call_structured("material_load", json!({ "path": rel(mcmat_path) }))
        .await
        .context("texturecraft material_load")?;
    client
        .call_structured("mesh_export", json!({ "path": rel(out_glb), "format": "glb" }))
        .await
        .context("texturecraft mesh_export")?;

    if !out_glb.is_file() {
        bail!("texturecraft claims success but {} is absent", out_glb.display());
    }
    Ok(out_glb.to_path_buf())
}

/// Execute `asset.import`: painted GLB → native Pulsar mesh+material.
/// Measured (2026-12-25): asset_import_source is asynchronous — it returns
/// task ids, and the conversion completes in the background; the honest
/// verification is the artifact appearing on disk, not the tool's reply.
/// Companion `pulsar.shader.material_from_images` auto-builds the material
/// from the embedded textures — the engine's own bridge, always on.
pub async fn execute_asset_import(client: &crate::client::PulsarClient, project_root: &Path, glb: &Path) -> Result<Vec<PathBuf>> {
    let rel = glb.strip_prefix(project_root).unwrap_or(glb).to_string_lossy().replace('\\', "/");
    let started = client
        .call_structured("asset_import_source", json!({ "path": rel }))
        .await
        .context("pulsar asset_import_source")?;
    if started.get("task_ids").is_none() {
        bail!("asset_import_source returned no task ids: {started}");
    }

    // The converted artifacts land next to the source, in TWO measured
    // shapes: single-node sources write <stem>.mesh; multi-node sources
    // (recipes, fragment sets) write one <stem>_<node>.mesh per node —
    // measured live with the fragment GLBs. Poll the filesystem (the
    // truthful channel) for either shape, collecting until the count
    // stabilizes so late siblings of the first node are not missed.
    let stem = glb
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .ok_or_else(|| anyhow::anyhow!("import source has no file stem: {}", glb.display()))?;
    let assets_dir = project_root.join("assets");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let (mut last_count, mut stable) = (0usize, 0u32);
    let mut collected: Vec<PathBuf> = Vec::new();
    while std::time::Instant::now() < deadline {
        let mut found: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&assets_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(&stem) && name.ends_with(".mesh") {
                    found.push(entry.path());
                }
            }
        }
        found.sort();
        if found.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            continue;
        }
        if found.len() == last_count {
            stable += 1;
            if stable >= 3 {
                collected = found;
                break;
            }
        } else {
            last_count = found.len();
            stable = 0;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    if collected.is_empty() {
        let expected = glb.with_extension("mesh");
        bail!("asset import of {} did not materialize {} (or per-node meshes) within 120s", rel, expected.display());
    }
    let mut artifacts = collected;
    let material_dir = glb.with_extension("material");
    if material_dir.is_dir() {
        artifacts.push(material_dir);
    }
    Ok(artifacts)
}

/// The staged-write helper for texture artifacts: copy verified files onto
/// their final paths through the staging discipline. Returns final paths.
pub fn stage_textures(files: &[PathBuf], final_dir: &Path) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(final_dir).ok();
    let mut out = Vec::new();
    for file in files {
        let Some(name) = file.file_name() else { continue };
        let target = final_dir.join(name);
        let staged = staged_path(&target);
        std::fs::copy(file, &staged).with_context(|| format!("stage {}", target.display()))?;
        commit_staged(&target)?;
        out.push(target);
    }
    Ok(out)
}

/// Execute `sound.bounce`: bounce a SoundCraft session to a WAV/FLAC file —
/// the object audio aspects' backing artifacts.
///
/// Measured wire (2026-12-25, live schema probe against the installed
/// 0.21.0): the session tools are `new_session`/`open_session`/`save_session`,
/// and the bounce is `bounce_mix {path, format?, normalize?, start?, end?}` —
/// NOT the `bounce_export` the design document guessed. Both paths are
/// relative to the confinement root; SoundCraft spawns with roots always
/// (its own docs: rootless is unrestricted). The honest verification is the
/// file on disk, never the tool's reply.
pub async fn execute_sound_bounce(workspace: &Path, session: &Path, out: &Path) -> Result<PathBuf> {
    let client = CraftClient::spawn(CraftTool::Sound, workspace).await?;
    let rel = |p: &Path| -> String {
        p.strip_prefix(workspace).unwrap_or(p).to_string_lossy().replace('\\', "/")
    };
    client
        .call_structured("open_session", json!({ "path": rel(session) }))
        .await
        .context("soundcraft open_session")?;
    execute_sound_bounce_session(workspace, &client, out).await
}

/// Execute `effect.render`: render an EffectCraft comp frame — or a contact
/// sheet across `times` — into a PNG. The VFX aspect's backing artifact.
///
/// Measured wire (2026-12-25, live schema probe against the installed
/// 0.27.0): the tool family is `open_project {path}` (an `.ecproj`) →
/// `render_frame {path, time|times, max_side, transparent}` — NOT the
/// `renderQueue.render` the design document guessed, and EffectCraft takes
/// ABSOLUTE paths (its confinement grammar differs per §5.3). Renders do
/// not save the project, so the session stays read-only by construction.
pub async fn execute_effect_render(workspace: &Path, project: &Path, out_png: &Path, times: Option<Vec<f64>>) -> Result<PathBuf> {
    let client = CraftClient::spawn(CraftTool::Effect, workspace).await?;
    let absolute = |p: &Path| -> String {
        let joined = if p.is_absolute() { p.to_path_buf() } else { workspace.join(p) };
        joined.to_string_lossy().replace('\\', "/")
    };
    client
        .call_structured("open_project", json!({ "path": absolute(project) }))
        .await
        .context("effectcraft open_project")?;
    execute_effect_render_session(workspace, &client, out_png, times).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_recipe_shape_matches_the_measured_chain() {
        let recipe = MaterialRecipe::uniform_color("rusty", [0.6, 0.3, 0.15, 1.0]);
        assert_eq!(recipe.nodes.len(), 2);
        assert_eq!(recipe.nodes[0].def, "uniform");
        assert_eq!(recipe.nodes[1].def, "output");
        assert_eq!(recipe.connections.len(), 1);
        // The recipe serializes into the declarative format the agent writes.
        let text = serde_json::to_string(&recipe).unwrap();
        let back: MaterialRecipe = serde_json::from_str(&text).unwrap();
        assert_eq!(back.nodes[0].params["color"], json!([0.6, 0.3, 0.15, 1.0]));
    }

    /// Live chain proof through the crate: one uniform material becomes the
    /// texture set on disk. Skips when materialcraft is not installed.
    #[tokio::test]
    async fn live_material_build_produces_verified_textures() {
        if crate::craft::resolve_craft(CraftTool::Material).is_none() {
            eprintln!("materialcraft not installed; live build skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let recipe = MaterialRecipe::uniform_color("rusty", [0.6, 0.3, 0.15, 1.0]);
        let out = execute_material_build(dir.path(), &recipe, "rusty", &dir.path().join("tex"))
            .await
            .expect("material build");
        assert!(out.files.len() >= 4, "a PBR set is several maps, got {}", out.files.len());
        assert!(out.files.iter().any(|f| f.to_string_lossy().contains("basecolor")), "basecolor present");
        let staged = stage_textures(&out.files, &dir.path().join("final")).expect("stage");
        assert!(staged.iter().all(|p| p.is_file()));
        assert!(dir.path().join("final").read_dir().unwrap().count() >= 4);
    }

    /// The full asset chain through the crate: recipe → material → mcmat →
    /// mesh painting → painted GLB. The proof the design document's transfer
    /// map rests on. Skips when the tools are not installed.
    #[tokio::test]
    async fn live_full_chain_recipe_to_painted_glb() {
        if crate::craft::resolve_craft(CraftTool::Material).is_none() || crate::craft::resolve_craft(CraftTool::Texture).is_none() {
            eprintln!("craft tools not installed; live chain skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();

        // 1. mesh
        let mesh_path = ws.join("meshes/crate.glb");
        opaline_model3d::write_glb(&opaline_model3d::box_mesh([1.0, 1.0, 1.0], "crate"), &mesh_path).unwrap();
        assert!(mesh_path.is_file());

        // 2. material → textures + mcmat
        let recipe = MaterialRecipe::uniform_color("rusty", [0.6, 0.3, 0.15, 1.0]);
        let built = execute_material_build(ws, &recipe, "rusty", &ws.join("texout")).await.expect("material build");
        assert!(!built.files.is_empty());

        // the mcmat package: exported through materialcraft's material_export —
        // driven directly here since the executor focuses on textures
        let client = CraftClient::spawn(CraftTool::Material, ws).await.unwrap();
        client.call_structured("graph_new", json!({ "name": "rusty", "size": 256 })).await.unwrap();
        let u = client.call_structured("node_add", json!({ "def": "uniform" })).await.unwrap();
        let o = client.call_structured("node_add", json!({ "def": "output" })).await.unwrap();
        client
            .call_structured("node_connect", json!({ "from": u["id"], "to": o["id"] }))
            .await
            .unwrap();
        client.call_structured("material_export", json!({ "path": "rusty.mcmat" })).await.unwrap();
        let mcmat = ws.join("rusty.mcmat");
        assert!(mcmat.is_file(), "mcmat package written");

        // 3. paint
        let out = execute_texture_paint(ws, &mesh_path, &mcmat, &ws.join("out/painted.glb")).await.expect("texture paint");
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(&bytes[0..4], b"glTF", "the output is a real GLB");
        assert!(bytes.len() > 10_000, "embedded textures make the file substantial, got {}", bytes.len());
    }

    /// Live bounce through the installed SoundCraft: the demo template is
    /// the honest content source — a real session, a real WAV on disk.
    /// Skips when soundcraft is not installed.
    #[tokio::test]
    async fn live_sound_bounce_writes_a_real_wav() {
        if crate::craft::resolve_craft(CraftTool::Sound).is_none() {
            eprintln!("soundcraft not installed; live bounce skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let client = CraftClient::spawn(CraftTool::Sound, ws).await.unwrap();
        client.call_structured("new_session", json!({ "template": "demo" })).await.unwrap();

        let out = ws.join("audio/demo.wav");
        let bounced = execute_sound_bounce_session(ws, &client, &out).await.expect("bounce demo session");
        let bytes = std::fs::read(&bounced).unwrap();
        assert!(bytes.len() > 1_000, "a real bounce is substantial, got {}", bytes.len());
        assert_eq!(&bytes[0..4], b"RIFF", "the output is a real WAV");
    }

    /// Live render through the installed EffectCraft: the demo project
    /// renders a real PNG frame. Skips when effectcraft is not installed.
    #[tokio::test]
    async fn live_effect_render_writes_a_real_png() {
        if crate::craft::resolve_craft(CraftTool::Effect).is_none() {
            eprintln!("effectcraft not installed; live render skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let client = CraftClient::spawn(CraftTool::Effect, ws).await.unwrap();
        client.call_structured("open_project", json!({ "demo": true })).await.unwrap();

        let out = ws.join("vfx/demo-frame.png");
        let rendered = execute_effect_render_session(ws, &client, &out, None).await.expect("render demo frame");
        let bytes = std::fs::read(&rendered).unwrap();
        assert!(bytes.len() > 1_000, "a real frame is substantial, got {}", bytes.len());
        assert_eq!(&bytes[0..4], b"\x89PNG", "the output is a real PNG");
    }
}

/// The session-carrying variants of the sound/effect executors: the session
/// (or project) is opened by the caller, so one spawned tool serves several
/// renders — the bounce/render half assumes the session is live.
async fn execute_sound_bounce_session(workspace: &Path, client: &CraftClient, out: &Path) -> Result<PathBuf> {
    // Measured (live 0.21.0): SoundCraft rejects workspace-RELATIVE bounce
    // paths ("outside the write root") — unlike Material/TextureCraft, its
    // confinement grammar wants the path INSIDE the root spelled absolutely.
    let joined = if out.is_absolute() { out.to_path_buf() } else { workspace.join(out) };
    let path = joined.to_string_lossy().replace('\\', "/");
    // The engine does not create parent directories — measured: bounce into
    // a missing dir fails with os error 3.
    if let Some(parent) = joined.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    client
        .call_structured("bounce_mix", json!({ "path": path, "format": "wav" }))
        .await
        .context("soundcraft bounce_mix")?;
    if !joined.is_file() {
        bail!("soundcraft claims success but {} is absent — bounce failed honestly", joined.display());
    }
    Ok(joined)
}

/// Where a render output path actually lives: absolute paths pass through,
/// relative ones key off the WORKSPACE, never the process CWD. Extracted
/// pure because the CWD-keyed reading of a relative path was the O8-36
/// defect — parent created in the wrong tree, success checked at a path
/// the render never wrote.
pub(crate) fn resolve_render_path(workspace: &Path, out_png: &Path) -> std::path::PathBuf {
    if out_png.is_absolute() { out_png.to_path_buf() } else { workspace.join(out_png) }
}

async fn execute_effect_render_session(workspace: &Path, client: &CraftClient, out_png: &Path, times: Option<Vec<f64>>) -> Result<PathBuf> {
    let absolute = resolve_render_path(workspace, out_png).to_string_lossy().replace('\\', "/");
    let mut render = json!({ "path": absolute, "max_side": 960, "inline": false });
    match times {
        Some(times) => render["times"] = json!(times),
        None => render["time"] = json!(0.0),
    }
    // One absolute path for everything below: the raw relative out_png
    // keys off the process CWD, so a `sub/out.png` used to create the
    // parent in the WRONG directory (never the workspace one — the
    // engine then failed with os error 3), and the success check tested
    // a path the render never wrote — a correct render bailed
    // "claims success but absent".
    let absolute_path = resolve_render_path(workspace, out_png);
    // The engine does not create parent directories — measured: render into
    // a missing dir fails with os error 3.
    if let Some(parent) = absolute_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    client
        .call_structured("render_frame", render)
        .await
        .context("effectcraft render_frame")?;
    if !absolute_path.is_file() {
        bail!("effectcraft claims success but {} is absent — render failed honestly", absolute_path.display());
    }
    Ok(absolute_path)
}

#[cfg(test)]
mod render_path_tests {
    use super::*;
    use std::path::Path;

    /// O8-36 regression lock: a relative `sub/out.png` must resolve inside
    /// the workspace — parent creation, the success check, and the return
    /// value all keyed off it. The pre-fix code keyed everything off the
    /// process CWD, so the parent dir was created in the wrong tree and a
    /// correct render bailed "claims success but absent".
    #[test]
    fn relative_output_resolves_inside_the_workspace() {
        let ws = Path::new(if cfg!(windows) { "C:\\wsroot" } else { "/wsroot" });
        let resolved = resolve_render_path(ws, Path::new("sub").join("out.png").as_path());
        assert!(resolved.starts_with(ws), "relative output escaped the workspace: {}", resolved.display());
        assert!(resolved.ends_with(Path::new("sub").join("out.png").as_path()));
        let parent = resolved.parent().unwrap();
        assert!(parent.starts_with(ws), "the parent dir the engine needs is the workspace one");
    }

    #[test]
    fn absolute_output_passes_through_untouched() {
        let ws = Path::new(if cfg!(windows) { "C:\\wsroot" } else { "/wsroot" });
        let abs = Path::new(if cfg!(windows) { "C:\\elsewhere\\out.png" } else { "/elsewhere/out.png" });
        let resolved = resolve_render_path(ws, abs);
        assert_eq!(resolved, abs);
    }
}
