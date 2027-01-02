//! The studio orchestrator: one per open game project.
//!
//! This is the model layer the desktop surface binds to — the video studio's
//! concat_client pattern applied to the game chain. Owns the engine
//! supervisor, the project layout, the asset graph state and the scene
//! object table; exposes operations the inspector and the agent share.
//! Everything here is keyed by workspace root so the GUI can drop and
//! rebuild its side freely — the files are canonical, this is machinery.

use anyhow::{Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::execute::{execute_material_build, execute_texture_paint, MaterialRecipe};
use opaline_model3d::{box_mesh, write_glb};
use crate::object::GameObject;
use crate::project::{cargo_check, scaffold};
use crate::supervise::PulsarBackend;

/// One object in the studio's world: the GameObject source file plus its
/// live engine handle once spawned.
pub struct SceneEntry {
    pub object: GameObject,
    pub engine_id: Option<String>,
    pub position: [f64; 3],
}

pub struct GameStudio {
    workspace: PathBuf,
    engine_checkout: Option<PathBuf>,
    backend: Option<Arc<PulsarBackend>>,
    entries: Vec<SceneEntry>,
}

impl GameStudio {
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            engine_checkout: None,
            backend: None,
            entries: Vec::new(),
        }
    }

    pub fn with_engine_checkout(mut self, checkout: &Path) -> Self {
        self.engine_checkout = Some(checkout.to_path_buf());
        self
    }

    /// Create the project skeleton: hidden pulsar tree, correct-API stubs,
    /// frozen lockfile. Returns the project root for inspection.
    pub fn create_project(&self, game: &str) -> Result<PathBuf> {
        let engine = self
            .engine_checkout
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no engine checkout configured — build-linked install required"))?;
        scaffold(&self.workspace, game, &engine)
    }

    /// The verification loop the agent rides: cargo check on the hidden
    /// project. Ok means the game's code compiles against the engine.
    pub async fn verify_code(&self) -> Result<(), String> {
        let root = crate::project::hidden_project_dir(&self.workspace);
        cargo_check(&root).await
    }

    /// Bring the editor up on the project and hold a client. Editor death
    /// is expected in this design — the supervisor respawns, the scene is
    /// rebuilt from files.
    pub async fn ensure_editor(&mut self) -> Result<Arc<PulsarBackend>> {
        if let Some(backend) = &self.backend {
            // the pool's own liveness logic applies on re-open; trust a live
            // client, respawn through the pool otherwise
            if backend.client.hierarchy().await.is_ok() {
                return Ok(Arc::clone(backend));
            }
        }
        let pool = crate::supervise::shared_pool();
        let backend = pool.open(&self.workspace).await?;
        self.backend = Some(Arc::clone(&backend));
        Ok(backend)
    }

    /// The vertical slice the design document's phase 1 hinges on: one crate
    /// object walks the whole chain — mesh, material, painting, import,
    /// spawn, save. Every step is an executor the graph will drive; this
    /// sequence is the smoke test of the studio itself.
    pub async fn build_and_place_crate_object(&mut self, name: &str, color: [f64; 4], position: [f64; 3]) -> Result<String> {
        self.build_and_place_object(name, color, position, None).await
    }

    /// The chain with an optional model recipe: when `model_recipe` names a
    /// `opaline-model/v1` file, its generated multi-part GLB replaces the
    /// default box — the geometry the GameObject's `model` field points at
    /// (the asset graph's §6 contract).
    pub async fn build_and_place_object(
        &mut self,
        name: &str,
        color: [f64; 4],
        position: [f64; 3],
        model_recipe: Option<&Path>,
    ) -> Result<String> {
        // 1. GameObject source file — canonical, in the user-facing tree.
        // An existing file (the agent's game_object write) is LOADED, not
        // replaced: the chain fills id/model and keeps every aspect the
        // file already carries — measured failure otherwise: the rewrite
        // silently dropped the destruction aspect and the fragment cut
        // never ran.
        let obj_path = self.workspace.join("objects").join(format!("{name}.object.json"));
        let mut object = GameObject::load(&obj_path).unwrap_or_else(|_| GameObject::new(name));
        if let Some(recipe_path) = model_recipe {
            object.model = Some(recipe_path.to_string_lossy().replace('\\', "/"));
        }
        if let Some(parent) = obj_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        object.save(&obj_path)?;

        // 2. mesh — from the recipe when given, else the proof-of-life box.
        let mesh_glb = self.workspace.join("build/meshes").join(format!("{name}.glb"));
        let cut_size = match model_recipe.map(opaline_model3d::ModelRecipe::load).transpose() {
            Ok(Some(recipe)) => {
                let parts = recipe.generate().context("model recipe generate")?;
                // The fracture box wraps the recipe's extent: fragments are
                // convex-cell approximations of the whole model's bounds
                // (doc §8.8 — convex cell cuts; mesh-exact fracture is a
                // later increment).
                // World-space cover through the FULL TRS of every part —
                // the local-only math this replaces ignored translation
                // and rotation, so fragments of a translated leg never
                // reached the leg. The 0.2 floor keeps degenerate
                // near-flat models cuttable.
                let raw = opaline_model3d::world_extent(&parts);
                let mut extent = [0.2f64; 3];
                for a in 0..3 {
                    extent[a] = extent[a].max(raw[a]);
                }
                opaline_model3d::write_glb_parts(&parts, &mesh_glb).context("mesh build from recipe")?;
                extent
            }
            Ok(None) => {
                write_glb(&box_mesh([1.0, 1.0, 1.0], name), &mesh_glb).context("mesh build")?;
                [1.0; 3]
            }
            Err(e) => return Err(e).context("model recipe load"),
        };

        // 2b. the destruction aspect pre-cuts the fragment set (§8.8): a
        // separate GLB the Destructible behavior swaps in on impact.
        let mut fragments_glb = None;
        if let Some(destruction) = &object.destruction {
            let preset = match destruction.preset.as_str() {
                "wood" => opaline_model3d::Preset::Planks,
                "glass" => opaline_model3d::Preset::Glass,
                _ => opaline_model3d::Preset::Rubble,
            };
            let fragments = opaline_model3d::fracture_box(cut_size, destruction.pieces as usize, seed_for(name), preset);
            let path = self.workspace.join("build/meshes").join(format!("{name}_fragments.glb"));
            let parts: Vec<opaline_model3d::Part> = fragments
                .into_iter()
                .map(|mesh| opaline_model3d::Part {
                    mesh,
                    translation: [0.0; 3],
                    rotation: [0.0; 3],
                    scale: [1.0; 3],
                    material_slot: slot_of_preset(&destruction.preset),
                })
                .collect();
            opaline_model3d::write_glb_parts(&parts, &path).context("fragment GLB build")?;
            fragments_glb = Some(path);
        }

        // 3. material — uniform color recipe through MaterialCraft.
        let recipe = MaterialRecipe::uniform_color(name, color);
        let built = execute_material_build(&self.workspace, &recipe, name, &self.workspace.join("build/tex"))
            .await
            .context("material build")?;
        if built.files.is_empty() {
            anyhow::bail!("material build produced nothing");
        }

        // 4. the material package — exported through a short MaterialCraft
        // session replaying the recipe graph.
        let mcmat = self.build_mcmat(&recipe, name).await?;

        // 5. paint the mesh.
        let painted = self.workspace.join("build/painted").join(format!("{name}.glb"));
        execute_texture_paint(&self.workspace, &mesh_glb, &mcmat, &painted).await.context("texture paint")?;

        // 6. into the engine project assets + import.
        let project = crate::project::hidden_project_dir(&self.workspace);
        let asset_glb = project.join("assets").join(format!("{name}.glb"));
        std::fs::create_dir_all(asset_glb.parent().unwrap()).ok();
        std::fs::copy(&painted, &asset_glb).context("stage into project assets")?;
        let backend = self.ensure_editor().await?;
        let client = &backend.client;
        let artifacts = crate::execute::execute_asset_import(client, &project, &asset_glb).await.context("asset import")?;
        let mesh_asset = artifacts
            .first()
            .map(|p| {
                p.strip_prefix(&project).unwrap_or(p).to_string_lossy().replace('\\', "/")
            })
            .ok_or_else(|| anyhow::anyhow!("import produced no mesh"))?;
        // The fragment set imports beside the main mesh: the Destructible
        // actor swaps to this asset on impact (§8.8).
        let fragments_mesh_asset = match &fragments_glb {
            Some(path) => {
                let staged = project.join("assets").join(path.file_name().context("fragment file name")?);
                std::fs::create_dir_all(staged.parent().unwrap()).ok();
                std::fs::copy(path, &staged).context("stage fragments into project assets")?;
                crate::execute::execute_asset_import(client, &project, &staged)
                    .await
                    .context("fragment asset import")?;
                // The actor loads pieces by convention: the per-node meshes
                // are <stem>_fragment_<i>.mesh (fracture_box names nodes
                // fragment_N), so the PREFIX is the deterministic handle.
                let stem = staged.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                Some(format!("assets/{stem}"))
            }
            None => None,
        };

        // 7. spawn into the scene + persist. The save retries across the
        // boot hydration window: the supervisor's kick frame starts the
        // default level's background load, and until it binds
        // `current_scene` the engine honestly refuses saves ("no file
        // yet"). A few seconds cover the measured window.
        // The fragment mesh path rides the destruction aspect — the
        // Destructible actor reads it from the object file, not from
        // convention.
        if let (Some(destruction), Some(fragments)) = (object.destruction.as_mut(), &fragments_mesh_asset) {
            destruction.fragments_mesh = Some(fragments.clone());
        }
        object.save(&obj_path)?;

        let engine_id = crate::scene::spawn_object(client, &object, Some(&mesh_asset), position).await?;
        let mut save_error = None;
        for attempt in 0..5 {
            match client.save_scene().await {
                Ok(()) => {
                    save_error = None;
                    break;
                }
                // Retried: the boot hydration window ("no file yet") and
                // transient Windows file locks on the atomic level replace
                // ("Failed to atomically replace") — measured mid-test.
                Err(e)
                    if attempt < 4
                        && {
                            let text = format!("{e:#}");
                            text.contains("no file yet") || text.contains("atomically replace")
                        } =>
                {
                    save_error = Some(e);
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                }
                Err(e) => return Err(e).context("save scene"),
            }
        }
        if let Some(e) = save_error {
            return Err(e).context("save scene (level never hydrated during retries)");
        }

        self.entries.push(SceneEntry { object, engine_id: Some(engine_id.clone()), position });
        Ok(engine_id)
    }

    /// Replay a recipe graph in one MaterialCraft session and export the
    /// The param-slider's rebuild path (the inspector's «Модель» section):
    /// the recipe on disk is already edited — this regenerates the mesh,
    /// repaints against the CACHED material package and overwrites the
    /// staged GLB inside the engine project. The engine's link-mode import
    /// then reimports the asset in place — no respawn, no component surgery:
    /// `asset_import_source` documents "link keeps the source and reimports
    /// when it changes". What changes GEOMETRY leaves everything else —
    /// transform, components, class slots, hierarchy — untouched.
    ///
    /// The destruction aspect's fragment set is recut for the new extent,
    /// or fragments would shatter at the pre-drag size.
    ///
    /// Cost honesty: the repaint walks a TextureCraft process — seconds,
    /// not frames. Callers fire this on slider RELEASE, never per drag tick
    /// (Open Maker's rough/fine lesson, adapted: our coarse tier is the
    /// numeric readout, the fine tier is the rebuild).
    pub async fn rebuild_model_assets(&mut self, name: &str) -> Result<[f64; 3]> {
        let obj_path = self.workspace.join("objects").join(format!("{name}.object.json"));
        let object = GameObject::load(&obj_path).with_context(|| format!("load {name} for rebuild"))?;
        let model = object.model.clone().ok_or_else(|| anyhow::anyhow!("{name}: no model aspect — nothing to rebuild"))?;
        let recipe_path = self.workspace.join(&model);
        let recipe = opaline_model3d::ModelRecipe::load(&recipe_path).with_context(|| format!("load recipe {}", recipe_path.display()))?;
        let parts = recipe.generate().context("model recipe generate")?;

        // mesh + extent, mirroring the placement chain's measurement.
        let mesh_glb = self.workspace.join("build/meshes").join(format!("{name}.glb"));
        let mut extent = [0.2f64; 3];
        for part in &parts {
            for v in &part.mesh.positions {
                for a in 0..3 {
                    extent[a] = extent[a].max((v[a] as f64 * part.scale[a] as f64).abs() * 2.0);
                }
            }
        }
        opaline_model3d::write_glb_parts(&parts, &mesh_glb).context("mesh rebuild")?;

        // repaint against the cached package when there is one — a rebuild
        // must not invent materials, so a missing .mcmat falls back to the
        // bare mesh with the log carrying why.
        let painted = self.workspace.join("build/painted").join(format!("{name}.glb"));
        let mcmat = self.workspace.join("build").join(format!("{name}.mcmat"));
        let staged_source = if mcmat.is_file() {
            execute_texture_paint(&self.workspace, &mesh_glb, &mcmat, &painted).await.context("texture repaint")?;
            painted
        } else {
            mesh_glb
        };

        let project = crate::project::hidden_project_dir(&self.workspace);
        let asset_glb = project.join("assets").join(format!("{name}.glb"));
        std::fs::create_dir_all(asset_glb.parent().unwrap()).ok();
        std::fs::copy(&staged_source, &asset_glb).context("restage into project assets")?;

        // the fragment set follows the new extent, same overwrite channel.
        if let Some(destruction) = &object.destruction {
            let preset = match destruction.preset.as_str() {
                "wood" => opaline_model3d::Preset::Planks,
                "glass" => opaline_model3d::Preset::Glass,
                _ => opaline_model3d::Preset::Rubble,
            };
            let fragments = opaline_model3d::fracture_box(extent, destruction.pieces as usize, seed_for(name), preset);
            let frag_path = self.workspace.join("build/meshes").join(format!("{name}_fragments.glb"));
            let frag_parts: Vec<opaline_model3d::Part> = fragments
                .into_iter()
                .map(|mesh| opaline_model3d::Part {
                    mesh,
                    translation: [0.0; 3],
                    rotation: [0.0; 3],
                    scale: [1.0; 3],
                    material_slot: slot_of_preset(&destruction.preset),
                })
                .collect();
            opaline_model3d::write_glb_parts(&frag_parts, &frag_path).context("fragment recut")?;
            let staged = project.join("assets").join(frag_path.file_name().context("fragment file name")?);
            std::fs::copy(&frag_path, &staged).context("restage fragments")?;
        }
        // The extent rides back so the log line can say what the model
        // MEASURES now — Open Maker's size feedback: a number the user
        // reads against intent, not a silent success.
        Ok(extent)
    }

    /// .mcmat package — the bridge artifact TextureCraft consumes natively.
    async fn build_mcmat(&self, recipe: &MaterialRecipe, name: &str) -> Result<PathBuf> {
        use crate::craft::{CraftClient, CraftTool};
        let client = CraftClient::spawn(CraftTool::Material, &self.workspace).await?;
        client.call_structured("graph_new", json!({ "name": name, "size": recipe.size })).await?;
        let mut ids = std::collections::BTreeMap::new();
        for node in &recipe.nodes {
            let created = client.call_structured("node_add", json!({ "def": node.def })).await?;
            ids.insert(node.name.clone(), created["id"].clone());
            for (param, value) in &node.params {
                client
                    .call_structured("node_param", json!({ "id": created["id"], "param": param, "value": value }))
                    .await?;
            }
        }
        for conn in &recipe.connections {
            client
                .call_structured("node_connect", json!({ "from": ids[&conn.from], "to": ids[&conn.to] }))
                .await?;
        }
        let file = format!("build/{name}.mcmat");
        std::fs::create_dir_all(self.workspace.join("build")).ok();
        client.call_structured("material_export", json!({ "path": file })).await?;
        let path = self.workspace.join(&file);
        if !path.is_file() {
            anyhow::bail!("material_export claims success but {} is absent", path.display());
        }
        Ok(path)
    }

    /// Shutdown: drop the backend handle; the pool may keep the editor
    /// alive for the workspace's next operation, which is fine — the files
    /// already hold everything of value.
    pub async fn shutdown(&mut self) {
        self.backend = None;
    }
}

/// Deterministic per-name fracture seed: the same object cuts identically
/// on every rebuild (the asset graph's reproducibility contract).
fn seed_for(name: &str) -> u64 {
    let mut hash: u64 = 0x9E37_79B9_7F4A_7C15;
    for byte in name.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x1000_0000_01B3);
    }
    hash
}

/// The fragment material slot the preset cuts into.
fn slot_of_preset(preset: &str) -> String {
    match preset {
        "wood" => "wood_shards".to_owned(),
        "glass" => "glass_shards".to_owned(),
        _ => "rubble".to_owned(),
    }
}

/// The shared registry keyed by workspace root — the concat_client pattern:
/// one studio per open project, never per window refresh.
pub type StudioRegistry = Arc<Mutex<std::collections::HashMap<PathBuf, Arc<Mutex<GameStudio>>>>>;

pub fn studio_registry() -> StudioRegistry {
    static REGISTRY: std::sync::OnceLock<StudioRegistry> = std::sync::OnceLock::new();
    Arc::clone(REGISTRY.get_or_init(|| Arc::new(Mutex::new(std::collections::HashMap::new()))))
}

pub async fn studio_for(workspace: &Path) -> Arc<Mutex<GameStudio>> {
    let registry = studio_registry();
    let mut map = registry.lock().await;
    map.entry(workspace.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(GameStudio::new(workspace))))
        .clone()
}
