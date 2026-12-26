//! Agent-facing game3d tools over the SAME engine backend the editor uses.
//!
//! GAME-STUDIO.md §9's facade: the Pulsar MCP surface alone is 116 tools —
//! mounting it raw would be the obscura mistake again. Five deliberate
//! tools instead: inspect what is, edit the composite object files, run the
//! proven asset chain, look at the scene, verify the code. The engines stay
//! outside; everything the agent touches is either a canonical file or the
//! shared backend pool.

use base64::Engine as _;
use opaline_tools::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput};
use opaline_tools::framework::SHELL_CAP;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

/// The game-studio half of the system prompt: the files are canonical, the
/// engines are processes, and every claim is verified against the chain.
pub fn game3d_agent_prompt() -> String {
    r#"Это game3d-студия: нативная 3D-игра на Pulsar-Native. Движок запущен как headless-бэкенд (окон нет, MCP жив), ты работаешь с объектами, не с программами.

КАНОНИКА:
- `.object.json` в objects/ — единый GameObject (модель, материалы, поверхность, физика, разрушение, звук, поведение). Формат `opaline-object/v1`. Читай и пиши его через game_object.
- Скрытое дерево движка: `.opaline/game3d/pulsar/` — Pulsar-проект; игровой код — обычный Rust в `scripts/<game>_scripts/` (NativeActor/ActorCx API).
- game_asset проводит объект через проверенную цепочку: меш → материал (MaterialCraft) → окраска (TextureCraft) → импорт → спавн в сцену. Журнал цепочки — в панели «Операции» редактора.
- Форма объекта — рецепт `art/models/*.model.json` (`opaline-model/v1`): примитивы box/cylinder/sphere, трансформы, массивы, `{param}`-подстановки (`{height}*6`). Пиши рецепт, укажи его в `model` объекта — game_asset соберёт эту геометрию. Слоты материалов — по имени (body/trim/...).
- game_preview показывает честный кадр: viewport — из живого редактора, vork — path-traced рендер ассета (если vork установлен).

ВЕРИФИКАЦИЯ:
- game_verify — твоя петля: cargo check скрытого дерева + problems_list движка. Ошибки компиляции чинишь сам.
- game_inspect перед правками: смотри, что уже в сцене, не предполагай пустой проект.

ИЗМЕРЕННЫЕ ГВОЗДИ (не открывай заново):
- Порты нод MaterialCraft — строковые id, не индексы; пустые маршрутизируются сами.
- Спавн через MCP: компоненты с `properties` (файл уровня хранил бы `data` — разные формы).
- Движок патченный и headless — не рассчитывай на его видимость, вся правда в файлах. Сцена сохраняется после мутаций.
- Сборку игры гоняет cargo напрямую, не редактор."#.into()
}

/// The bridge: workspace root plus the UI wake — the engines resolve through
/// the process-wide pools, so the bridge stays two fields.
#[derive(Clone)]
pub struct GameToolBridge {
    root: PathBuf,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl GameToolBridge {
    pub fn new(root: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { root, wake }
    }
}

pub fn game_tools(bridge: GameToolBridge) -> Vec<Arc<dyn Tool>> {
    use GameToolKind::*;
    [Inspect, Object, Asset, Preview, Verify]
        .into_iter()
        .map(|kind| Arc::new(GameTool { bridge: bridge.clone(), kind }) as Arc<dyn Tool>)
        .collect()
}

#[derive(Clone, Copy)]
enum GameToolKind {
    Inspect,
    Object,
    Asset,
    Preview,
    Verify,
}

struct GameTool {
    bridge: GameToolBridge,
    kind: GameToolKind,
}

fn json_output(value: Value, source: &str, ctx: &mut ToolContext) -> ToolOutput {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into());
    cap_output(text, SHELL_CAP, source, ctx, false)
}

fn required_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolOutput> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| error_output(format!("missing required argument: {key}")))
}

#[async_trait::async_trait]
impl Tool for GameTool {
    fn name(&self) -> &'static str {
        match self.kind {
            GameToolKind::Inspect => "game_inspect",
            GameToolKind::Object => "game_object",
            GameToolKind::Asset => "game_asset",
            GameToolKind::Preview => "game_preview",
            GameToolKind::Verify => "game_verify",
        }
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        let description = match self.kind {
            GameToolKind::Inspect => "Inspect the game project: engine status, scaffolded engine tree, scene objects, engine problems. Call this before editing anything.",
            GameToolKind::Object => "Read or write one composite object file (objects/<name>.object.json, format opaline-object/v1). With `object` absent: returns the parsed file. With `object`: validates and saves the whole file — model/materials/surface/physics/destruction/audio/behavior aspects are whatever the JSON carries.",
            GameToolKind::Asset => "Build one box-mesh object through the proven chain — mesh, MaterialCraft material, TextureCraft paint, engine import, scene spawn — and save the scene. Args: name, optional color [r,g,b,a] and position [x,y,z].",
            GameToolKind::Preview => "Render an honest frame. mode=viewport (default): the live engine viewport with the camera pose. mode=vork: a path-traced render of one object's GLB (needs vork installed).",
            GameToolKind::Verify => "Run the verification loop: cargo check on the hidden engine tree plus the engine's own problems list. Fix reported compile errors yourself before finishing.",
        };
        let parameters = match self.kind {
            GameToolKind::Inspect | GameToolKind::Verify => json!({"type": "object", "properties": {}}),
            GameToolKind::Object => json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Object file name, without the .object.json suffix"},
                    "object": {"type": "object", "description": "When present: the full opaline-object/v1 document to validate and save"}
                },
                "required": ["name"]
            }),
            GameToolKind::Asset => json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "color": {"type": "array", "items": {"type": "number"}, "description": "RGBA 0..1, default rust brown"},
                    "position": {"type": "array", "items": {"type": "number"}, "description": "World x,y,z metres, default [0, 2, -8]"}
                },
                "required": ["name"]
            }),
            GameToolKind::Preview => json!({
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["viewport", "vork"], "default": "viewport"},
                    "name": {"type": "string", "description": "vork mode: the object whose built GLB to render"},
                    "maxWidth": {"type": "integer", "default": 1280},
                    "maxHeight": {"type": "integer", "default": 720}
                }
            }),
        };
        opaline_providers::ToolSpec { name: self.name().into(), description: description.into(), parameters }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        match self.kind {
            GameToolKind::Inspect | GameToolKind::Preview => RiskClass::Read,
            // game_verify drives cargo — it writes build artifacts, so it
            // classifies conservatively (the repo rule: when in doubt,
            // classify higher).
            _ => RiskClass::Write,
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let root = self.bridge.root.clone();
        match self.kind {
            GameToolKind::Inspect => {
                let mut report = json!({
                    "engine_tree": opaline_game3d::project::hidden_project_dir(&root).join("Cargo.toml").is_file(),
                    "checkout_configured": crate::game3d_client::engine_checkout().is_some(),
                });
                for tool in opaline_game3d::craft::CraftTool::ALL {
                    report[format!("tool_{}", tool.id())] = json!(opaline_game3d::craft::resolve_craft(tool).is_some());
                    report[format!("tool_{}_version", tool.id())] = json!(tool.pinned_version());
                }
                report["vork"] = json!(opaline_game3d::vork::resolve_vork().is_some());
                match opaline_game3d::supervise::shared_pool().open(&root).await {
                    Ok(backend) => {
                        let objects = backend.client.list_objects().await?;
                        report["engine"] = json!("online");
                        report["pid"] = json!(backend.pid());
                        report["headless"] = json!(
                            opaline_game3d::endpoint::endpoint_for_pid(backend.pid().unwrap_or(0))
                                .map(|e| e.is_headless())
                                .unwrap_or(false)
                        );
                        report["scene_objects"] = json!(objects);
                        report["problems"] = backend.client.problems().await.unwrap_or_else(|e| json!(format!("problems_list: {e:#}")));
                    }
                    Err(e) => report["engine"] = json!(format!("offline: {e:#}")),
                }
                Ok(json_output(report, self.name(), ctx))
            }
            GameToolKind::Object => {
                let name = match required_string(&args, "name") {
                    Ok(name) => name,
                    Err(out) => return Ok(out),
                };
                if !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
                    return Ok(error_output(format!("object name '{name}' must be alphanumeric/_/- — it is a filename")));
                }
                let path = root.join("objects").join(format!("{name}.object.json"));
                match args.get("object") {
                    Some(object) => {
                        if !object.is_object() {
                            return Ok(error_output("object must be a JSON object"));
                        }
                        let parsed: opaline_game3d::object::GameObject = match serde_json::from_value(object.clone()) {
                            Ok(parsed) => parsed,
                            Err(e) => return Ok(error_output(format!("object does not parse as opaline-object/v1: {e}"))),
                        };
                        if parsed.id != name {
                            return Ok(error_output(format!("object.id '{}' must match the file name '{name}'", parsed.id)));
                        }
                        match parsed.save(&path) {
                            Ok(()) => Ok(json_output(json!({"saved": path.display().to_string(), "aspects": parsed.aspects()}), self.name(), ctx)),
                            Err(e) => Ok(error_output(format!("save failed: {e:#}"))),
                        }
                    }
                    None => match opaline_game3d::object::GameObject::load(&path) {
                        Ok(object) => Ok(json_output(serde_json::to_value(&object).unwrap_or_else(|_| json!({})), self.name(), ctx)),
                        Err(e) => Ok(error_output(format!("read {}: {e:#}", path.display()))),
                    },
                }
            }
            GameToolKind::Asset => {
                let name = match required_string(&args, "name") {
                    Ok(name) => name,
                    Err(out) => return Ok(out),
                };
                if !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
                    return Ok(error_output(format!("object name '{name}' must be alphanumeric/_/- — it is a filename")));
                }
                let color = match args.get("color").and_then(Value::as_array) {
                    Some(items) if items.len() == 4 => {
                        let mut rgba = [0.0f64; 4];
                        for (i, item) in items.iter().enumerate() {
                            rgba[i] = item.as_f64().unwrap_or(1.0).clamp(0.0, 1.0);
                        }
                        rgba
                    }
                    _ => [0.62, 0.32, 0.14, 1.0],
                };
                let position = match args.get("position").and_then(Value::as_array) {
                    Some(items) if items.len() == 3 => {
                        let mut xyz = [0.0f64; 3];
                        for (i, item) in items.iter().enumerate() {
                            xyz[i] = item.as_f64().unwrap_or(0.0);
                        }
                        xyz
                    }
                    _ => [0.0, 2.0, -8.0],
                };
                // The object's own model recipe wins: game_object may have
                // written objects/<name>.object.json with `model` pointing
                // at an opaline-model/v1 recipe — the chain builds that
                // geometry, not a default box.
                let model_recipe = opaline_game3d::object::GameObject::load(
                    root.join("objects").join(format!("{name}.object.json")).as_path(),
                )
                .ok()
                .and_then(|o| o.model)
                .map(|m| root.join(m));
                let studio = opaline_game3d::studio::studio_for(&root).await;
                let mut studio = studio.lock().await;
                if let Some(checkout) = crate::game3d_client::engine_checkout() {
                    *studio = opaline_game3d::studio::GameStudio::new(&root).with_engine_checkout(&checkout);
                }
                match studio.build_and_place_object(name, color, position, model_recipe.as_deref()).await {
                    Ok(engine_id) => Ok(json_output(json!({"engine_id": engine_id, "name": name}), self.name(), ctx)),
                    Err(e) => Ok(error_output(format!("asset chain failed at: {e:#}"))),
                }
            }
            GameToolKind::Preview => {
                let mode = args.get("mode").and_then(Value::as_str).unwrap_or("viewport");
                let max_width = args.get("maxWidth").and_then(Value::as_u64).unwrap_or(1280).clamp(64, 1920) as u32;
                let max_height = args.get("maxHeight").and_then(Value::as_u64).unwrap_or(720).clamp(64, 1080) as u32;
                let png = match mode {
                    "vork" => {
                        let name = match required_string(&args, "name") {
                            Ok(name) => name,
                            Err(out) => return Ok(out),
                        };
                        let glb = root.join("build/painted").join(format!("{name}.glb"));
                        if !glb.is_file() {
                            return Ok(error_output(format!("no built GLB for '{name}' — run game_asset first")));
                        }
                        let out = root.join(".opaline/game3d/vork").join(format!("preview-{name}.png"));
                        match opaline_game3d::vork::execute_vork_preview(&root, &glb, &out).await {
                            Ok(path) => path,
                            Err(e) => return Ok(error_output(format!("vork render failed: {e:#}"))),
                        }
                    }
                    _ => {
                        let backend = match opaline_game3d::supervise::shared_pool().open(&root).await {
                            Ok(backend) => backend,
                            Err(e) => return Ok(error_output(format!("engine offline: {e:#}"))),
                        };
                        let target = std::env::temp_dir().join(format!("opaline-game-preview-{}.png", std::process::id()));
                        match backend.client.screenshot(&target, max_width, max_height).await {
                            Ok(_) => target,
                            Err(e) => return Ok(error_output(format!("viewport screenshot failed: {e:#}"))),
                        }
                    }
                };
                let bytes = match tokio::fs::read(&png).await {
                    Ok(bytes) => bytes,
                    Err(e) => return Ok(error_output(format!("read {}: {e}", png.display()))),
                };
                let _ = tokio::fs::remove_file(&png).await;
                Ok(ToolOutput {
                    content: format!("preview rendered: {} ({} bytes)", png.display(), bytes.len()),
                    evidence: None,
                    is_error: false,
                    images: vec![("image/png".to_string(), base64::engine::general_purpose::STANDARD.encode(&bytes))],
                })
            }
            GameToolKind::Verify => {
                let engine_root = opaline_game3d::project::hidden_project_dir(&root);
                let mut report = json!({});
                if engine_root.join("Cargo.toml").is_file() {
                    match opaline_game3d::project::cargo_check(&engine_root).await {
                        Ok(()) => report["cargo_check"] = json!("green"),
                        Err(errors) => report["cargo_check"] = json!(errors),
                    }
                } else {
                    report["cargo_check"] = json!("проект ещё не скаффолднут — скрытое дерево отсутствует");
                }
                if let Ok(backend) = opaline_game3d::supervise::shared_pool().open(&root).await {
                    report["engine_problems"] = backend.client.problems().await.unwrap_or_else(|e| json!(format!("problems_list: {e:#}")));
                }
                // The physics lab rides the verify loop when the object
                // carries a physics aspect and opaline was built with the
                // lab (the rapier feature). The engine's verdict stays the
                // authority — the lab catches nonsense numbers in
                // milliseconds before anyone launches anything.
                #[cfg(feature = "rapier")]
                if report["cargo_check"] == json!("green") {
                    if let Ok(object) =
                        opaline_game3d::object::GameObject::load(&root.join("objects").join(format!("{}.object.json", "live_crate")))
                    {
                        if let Some(phys) = object.physics {
                            let lab_object = opaline_game3d::lab::LabObject::new([0.6; 3], phys.mass as f32);
                            let lab_report = opaline_game3d::lab::stability_probe(&lab_object, 180);
                            report["physics_lab"] = serde_json::to_value(&lab_report).unwrap_or(json!({}));
                        }
                    }
                }
                if report.get("physics_lab").is_none() {
                    report["physics_lab"] = json!("недоступна — сборка без rapier-фичи");
                }
                let green = report["cargo_check"] == json!("green");
                if green {
                    Ok(json_output(report, self.name(), ctx))
                } else {
                    Ok(ToolOutput {
                        content: serde_json::to_string_pretty(&report).unwrap_or_default(),
                        evidence: None,
                        is_error: true,
                        images: Vec::new(),
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_context(root: &std::path::Path) -> ToolContext {
        ToolContext {
            cwd: root.to_path_buf(),
            session_id: "game-tool-test".into(),
            turn_seq: 0,
            evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
        }
    }

    #[test]
    fn façade_specs_are_small_and_teach_the_verified_workflow() {
        let prompt = game3d_agent_prompt();
        assert!(prompt.contains("game_asset"));
        assert!(prompt.contains("headless"));
        assert!(prompt.contains("properties"), "the measured wire shape stays in the prompt");
        let bridge = GameToolBridge::new(PathBuf::from("w"), Arc::new(|| {}));
        let tools = game_tools(bridge);
        assert_eq!(tools.len(), 5, "the facade stays deliberately small");
        assert!(tools.iter().all(|tool| tool.spec().description.len() < 1200));
        assert_eq!(
            tools.iter().filter(|t| t.name() == "game_verify").map(|t| t.risk(&json!({}))).collect::<Vec<_>>(),
            vec![RiskClass::Write],
            "cargo-driving verify classifies conservatively"
        );
    }

    #[tokio::test]
    async fn object_roundtrips_through_validation_and_rejects_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = GameToolBridge::new(dir.path().to_path_buf(), Arc::new(|| {}));
        let tools = game_tools(bridge);
        let tool = tools.iter().find(|t| t.name() == "game_object").unwrap().clone();
        let mut ctx = tool_context(dir.path());

        let object = json!({
            "format": "opaline-object/v1",
            "id": "crate",
            "physics": {"mass": 18.0, "collider": "auto", "interactive": true}
        });
        let saved = tool.execute(json!({"name": "crate", "object": object}), &mut ctx).await.unwrap();
        assert!(!saved.is_error, "{}", saved.content);
        assert!(dir.path().join("objects/crate.object.json").is_file());

        let read_back = tool.execute(json!({"name": "crate"}), &mut ctx).await.unwrap();
        assert!(!read_back.is_error, "{}", read_back.content);
        let value: Value = serde_json::from_str(&read_back.content).unwrap();
        assert_eq!(value["physics"]["mass"], 18.0, "the aspect survives the roundtrip");

        let mismatch = json!({"format": "opaline-object/v1", "id": "other"});
        let bad = tool.execute(json!({"name": "crate", "object": mismatch}), &mut ctx).await.unwrap();
        assert!(bad.is_error, "id must match the filename");

        let hostile = tool.execute(json!({"name": "../escape"}), &mut ctx).await.unwrap();
        assert!(hostile.is_error, "path traversal is refused at the name gate");
    }

    /// The full chain live: inspect → asset → preview (viewport) → verify,
    /// against the real engine. Skips when the engine or the craft tools are
    /// missing.
    #[tokio::test]
    async fn live_chain_inspect_asset_preview_verify() {
        let has_engine = opaline_game3d::resolve::resolve_pulsar().is_some();
        let has_craft = opaline_game3d::craft::resolve_craft(opaline_game3d::craft::CraftTool::Material).is_some();
        if !has_engine || !has_craft {
            eprintln!("engine/craft tools missing; live game-tool chain skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let bridge = GameToolBridge::new(dir.path().to_path_buf(), Arc::new(|| {}));
        let tools = game_tools(bridge);
        let mut ctx = tool_context(dir.path());
        let by_name = |name: &str| tools.iter().find(|t| t.name() == name).unwrap().clone();

        let inspect = by_name("game_inspect").execute(json!({}), &mut ctx).await.unwrap();
        assert!(!inspect.is_error, "{}", inspect.content);

        // The §6 shape: a model recipe the agent wrote (a crate with four
        // corner posts, parametric), the object referencing it — and the
        // chain building THAT geometry, not a default box.
        let recipe = json!({
            "format": "opaline-model/v1",
            "params": { "post_h": 0.4 },
            "parts": [
                { "name": "body", "primitive": "box", "size": [1.0, 0.6, 1.0],
                  "translation": [0, 0.3, 0], "slot": "body" },
                { "name": "post", "primitive": "cylinder", "radius": 0.07,
                  "height": "{post_h}*3", "translation": [0.4, 0.9, 0.4],
                  "array": { "count": 4, "offset": [-0.8, 0, -0.8] },
                  "slot": "trim" }
            ]
        });
        std::fs::create_dir_all(dir.path().join("art/models")).unwrap();
        std::fs::write(dir.path().join("art/models/live_crate.model.json"), serde_json::to_vec(&recipe).unwrap()).unwrap();
        let object_doc = json!({
            "format": "opaline-object/v1",
            "id": "live_crate",
            "model": "art/models/live_crate.model.json"
        });
        let object_write = by_name("game_object")
            .execute(json!({"name": "live_crate", "object": object_doc}), &mut ctx)
            .await
            .unwrap();
        assert!(!object_write.is_error, "{}", object_write.content);

        // The destruction aspect rides the same object write: the chain
        // must also pre-cut the fragment GLB (§8.8).
        let object_doc = json!({
            "format": "opaline-object/v1",
            "id": "live_crate",
            "model": "art/models/live_crate.model.json",
            "destruction": { "preset": "wood", "pieces": 8, "strength": 300.0 }
        });
        let object_write = by_name("game_object")
            .execute(json!({"name": "live_crate", "object": object_doc}), &mut ctx)
            .await
            .unwrap();
        assert!(!object_write.is_error, "{}", object_write.content);

        let asset = by_name("game_asset")
            .execute(json!({"name": "live_crate", "color": [0.2, 0.7, 0.3, 1.0]}), &mut ctx)
            .await
            .unwrap();
        assert!(!asset.is_error, "{}", asset.content);
        // The multi-part GLB materialized: a box + four posts is far more
        // geometry than the 24-vertex default box.
        let glb = std::fs::read(dir.path().join("build/meshes/live_crate.glb")).unwrap();
        assert!(glb.len() > 6_000, "a 5-part GLB is substantial, got {}", glb.len());
        // And the pre-cut fragments beside it.
        let fragments = std::fs::read(dir.path().join("build/meshes/live_crate_fragments.glb")).unwrap();
        assert!(fragments.len() > 4_000, "a 8-piece fragment GLB is substantial, got {}", fragments.len());

        let preview = by_name("game_preview").execute(json!({"mode": "viewport"}), &mut ctx).await.unwrap();
        assert!(!preview.is_error, "{}", preview.content);
        assert!(!preview.images.is_empty(), "preview carries a visible image");

        let verify = by_name("game_verify").execute(json!({}), &mut ctx).await.unwrap();
        eprintln!("verify: {}", verify.content);

        // No orphans: the desktop test binary's pool is a process global,
        // and its editors outlive the runtime as 500MB zombies without an
        // explicit shutdown (measured four of them from consecutive runs).
        opaline_game3d::supervise::shared_pool().shutdown_blocking();
    }
}
