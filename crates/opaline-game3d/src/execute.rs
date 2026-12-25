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

    pub fn uniform_color(name: &str, rgba: [f64; 4]) -> Self {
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

    // The converted artifacts land next to the source: <name>.mesh plus the
    // <name>.material/ directory. Poll the filesystem — the truthful channel.
    let mesh = glb.with_extension("mesh");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while std::time::Instant::now() < deadline {
        if mesh.is_file() {
            let mut artifacts = vec![mesh.clone()];
            let material_dir = glb.with_extension("material");
            if material_dir.is_dir() {
                artifacts.push(material_dir);
            }
            return Ok(artifacts);
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    bail!("asset import of {} did not materialize {} within 120s", rel, mesh.display());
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
        crate::meshgen::write_glb(&crate::meshgen::box_mesh([1.0, 1.0, 1.0], "crate"), &mesh_path).unwrap();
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
}
