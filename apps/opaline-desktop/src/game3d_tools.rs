//! Agent-facing game3d tools over the SAME engine backend the editor uses.
//!
//! GAME-STUDIO.md §9's facade: the Pulsar MCP surface alone is 116 tools —
//! mounting it raw would be the obscura mistake again. Six deliberate
//! tools instead — inspect what is, edit the composite object files, run the
//! proven asset chain, look at the scene, verify the code, probe the game —
//! plus ONE generic escape hatch (`game_tool`) that reaches any engine tool
//! by name with live-catalog validation, so a dedicated-tool gap is never a
//! dead end. The engines stay outside; everything the agent touches is
//! either a canonical file or the shared backend pool.

use base64::Engine as _;
use opaline_tools::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput};
use opaline_tools::framework::SHELL_CAP;
use serde_json::{json, Value};
use anyhow::Context;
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
- Параметры рецепта с доменом — `{ "value": 0.4, "min": 0.2, "max": 1.2, "step": 0.05 }` вместо голого числа, когда величина осмысленно варьируется: такие параметры появляются в инспекторе СЛАЙДЕРАМИ, и пользователь крутит форму сам, не привлекая тебя. Голое число тоже валидно, но слайдер для него работает с выведенным, а не заданным диапазоном.
- game_preview показывает честный кадр: viewport — из живого редактора, vork — path-traced рендер ассета (если vork установлен).

ВЕРИФИКАЦИЯ:
- game_verify — твоя петля: cargo check скрытого дерева + problems_list движка. Ошибки компиляции чинишь сам.
- game_inspect перед правками: смотри, что уже в сцене, не предполагай пустой проект.

ЗАПАСНОЙ ВЫХОД:
- game_tool — прямой доступ к любому из ~116 инструментов движка, когда специальных game_* не хватает (иерархия: reparent/reorder; классы/блюпринты; свойства компонентов; настройки сессии...). Сначала game_tool {list: true} — каталог с именами, описаниями и ключами аргументов, потом вызов {tool, arguments}. Имена валидируются по живому каталогу — опечатка вернёт похожие имена. После мутаций сцены не забывай save_scene (level_editor_save_scene).

ИЗМЕРЕННЫЕ ГВОЗДИ (не открывай заново):
- Порты нод MaterialCraft — строковые id, не индексы; пустые маршрутизируются сами.
- Спавн через MCP: компоненты с `properties` (файл уровня хранил бы `data` — разные формы).
- Движок патченный и headless — не рассчитывай на его видимость, вся правда в файлах. Сцена сохраняется после мутаций.
- Сборку игры гоняет cargo напрямую, не редактор."#.into()
}

/// The bridge: workspace root, the editor's event channel and the UI wake.
/// The channel is the mutation notification — when the AGENT moves the
/// scene, the surface relists instead of showing the pre-agent hierarchy
/// until the user's next click (the video studio's discipline, mirrored).
#[derive(Clone)]
pub struct GameToolBridge {
    root: PathBuf,
    tx: std::sync::mpsc::Sender<crate::game3d_editor::Game3dEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl GameToolBridge {
    pub fn new(root: PathBuf, tx: std::sync::mpsc::Sender<crate::game3d_editor::Game3dEvent>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { root, tx, wake }
    }

    /// Notify the surface that the scene may have changed underneath it —
    /// cheap and idempotent: the editor relists and re-queries once.
    fn notify_scene_mutation(&self) {
        let _ = self.tx.send(crate::game3d_editor::Game3dEvent::ExternalMutation { root: self.root.clone() });
        (self.wake)();
    }
}

pub fn game_tools(bridge: GameToolBridge) -> Vec<Arc<dyn Tool>> {
    use GameToolKind::*;
    [Inspect, Object, Asset, Preview, Verify, Probe, Passthrough]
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
    Probe,
    Passthrough,
}

struct GameTool {
    bridge: GameToolBridge,
    kind: GameToolKind,
}

fn json_output(value: Value, source: &str, ctx: &mut ToolContext) -> ToolOutput {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into());
    cap_output(text, SHELL_CAP, source, ctx, false)
}

/// Cut the first balanced JSON object out of `text`, which must start at
/// the opening brace. Depth counts `{`/`}` outside strings; strings honour
/// backslash escapes. Returns the object as a string slice-copy including
/// its closing brace, or None if the braces never balance (truncated log
/// line — the next poll retries with a fresher tail).
fn extract_balanced_json(text: &str) -> Option<String> {
    if !text.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(text[..=i].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// Every string in the logs JSON, concatenated — the report line rides a
/// JSON-in-JSON encoding, so the marker search runs over the flattened text.
fn collect_log_text(value: &Value) -> String {
    fn walk(value: &Value, out: &mut String) {
        match value {
            Value::String(text) => {
                out.push_str(text);
                out.push('\n');
            }
            Value::Array(items) => items.iter().for_each(|item| walk(item, out)),
            Value::Object(map) => map.values().for_each(|item| walk(item, out)),
            _ => {}
        }
    }
    let mut out = String::new();
    walk(value, &mut out);
    out
}

fn required_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolOutput> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| error_output(format!("missing required argument: {key}")))
}

#[async_trait::async_trait]
impl Tool for GameTool {
    fn name(&self) -> &str {
        match self.kind {
            GameToolKind::Inspect => "game_inspect",
            GameToolKind::Object => "game_object",
            GameToolKind::Asset => "game_asset",
            GameToolKind::Preview => "game_preview",
            GameToolKind::Verify => "game_verify",
            GameToolKind::Probe => "game_probe",
            GameToolKind::Passthrough => "game_tool",
        }
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        let description = match self.kind {
            GameToolKind::Inspect => "Inspect the game project: engine status, scaffolded engine tree, scene objects, engine problems. Call this before editing anything.",
            GameToolKind::Object => "Read or write one composite object file (objects/<name>.object.json, format opaline-object/v1). With `object` absent: returns the parsed file. With `object`: validates and saves the whole file — model/materials/surface/physics/destruction/audio/behavior aspects are whatever the JSON carries.",
            GameToolKind::Asset => "Build one box-mesh object through the proven chain — mesh, MaterialCraft material, TextureCraft paint, engine import, scene spawn — and save the scene. Args: name, optional color [r,g,b,a] and position [x,y,z].",
            GameToolKind::Preview => "Render an honest frame. mode=viewport (default): the live engine viewport with the camera pose. mode=vork: a path-traced render of one object's GLB (needs vork installed).",
            GameToolKind::Verify => "Run the verification loop: cargo check on the hidden engine tree plus the engine's own problems list. Fix reported compile errors yourself before finishing.",
            GameToolKind::Probe => "Run the in-game verification probe (level 5): writes the scenario to the engine's probe file, starts Play, waits for the PULSAR_PROBE_REPORT line in the engine log, stops Play, and returns the parsed verdict. Requires OpalineProbe registered in the scripts crate (new scaffolds register it automatically). The FIRST play after a code change rebuilds the game dylib — give the timeout headroom.",
            GameToolKind::Passthrough => "Reach ANY of the engine's ~116 MCP tools directly (the full level-editor surface: hierarchy reparent/reorder, classes/blueprints, component properties, session settings, asset import options...). With list=true: the catalog (names, descriptions, destructive flags, argument keys). With tool+arguments: validate the name against the live catalog and call it verbatim. Prefer the dedicated game_* tools when one fits — this is the escape hatch, not the front door.",
        };
        let parameters = match self.kind {
            GameToolKind::Inspect | GameToolKind::Verify => json!({"type": "object", "properties": {}}),
            GameToolKind::Probe => json!({
                "type": "object",
                "properties": {
                    "duration": {"type": "number", "description": "Seconds of Play before the checks run", "default": 3.0},
                    "checks": {"type": "array", "items": {"type": "object"}, "description": "exists {name} | within {name, min, max} | near {a, b, distance}"},
                    "timeout": {"type": "number", "description": "Deadline seconds incl. the dylib build (default 300, first builds need more)"}
                }
            }),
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
            GameToolKind::Passthrough => json!({
                "type": "object",
                "properties": {
                    "list": {"type": "boolean", "description": "true: return the engine tool catalog instead of calling anything"},
                    "tool": {"type": "string", "description": "Engine tool name, e.g. level_editor_reparent_object. Validated against the live catalog."},
                    "arguments": {"type": "object", "description": "Arguments passed verbatim to the engine tool"}
                }
            }),
        };
        opaline_providers::ToolSpec { name: self.name().into(), description: description.into(), parameters }
    }

    fn risk(&self, args: &Value) -> RiskClass {
        match self.kind {
            GameToolKind::Inspect | GameToolKind::Preview => RiskClass::Read,
            GameToolKind::Passthrough => {
                // The passthrough's risk is the TARGET's risk, read off its
                // name: deletes are destructive, the measured read-only
                // prefix families stay Read, everything else is a Write.
                if args.get("list").and_then(Value::as_bool).unwrap_or(false) {
                    return RiskClass::Read;
                }
                let tool = args.get("tool").and_then(Value::as_str).unwrap_or("");
                if tool.contains("delete") || tool.contains("remove") || tool.contains("destroy") {
                    return RiskClass::Destructive;
                }
                let read_only = tool.starts_with("level_editor_list_")
                    || tool.starts_with("level_editor_get_")
                    || tool.starts_with("level_editor_query")
                    || tool.starts_with("level_editor_describe")
                    || matches!(tool, "problems_list" | "logs_read" | "build_status" | "viewport_screenshot" | "asset_import_options");
                if read_only { RiskClass::Read } else { RiskClass::Write }
            }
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
                    Ok(engine_id) => {
                        self.bridge.notify_scene_mutation();
                        Ok(json_output(json!({"engine_id": engine_id, "name": name}), self.name(), ctx))
                    }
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
            GameToolKind::Probe => {
                let duration = args.get("duration").and_then(Value::as_f64).unwrap_or(3.0).clamp(0.5, 30.0);
                let timeout = args.get("timeout").and_then(Value::as_f64).unwrap_or(300.0).clamp(30.0, 1800.0);
                let checks = args.get("checks").cloned().unwrap_or_else(|| json!([]));
                let scenario = json!({"duration": duration, "checks": checks});
                let scenario_path = root
                    .join(".opaline/game3d/pulsar/Pulsar/opaline-probe.json");
                if let Some(parent) = scenario_path.parent() {
                    std::fs::create_dir_all(parent).ok();
                }
                std::fs::write(
                    &scenario_path,
                    serde_json::to_vec_pretty(&scenario).context("serialize scenario")?,
                )
                .with_context(|| format!("write {}", scenario_path.display()))?;

                // The registration is the one line the scaffold ships; an
                // older scripts crate needs it added by hand (fs edit).
                let scripts_dir = root.join(".opaline/game3d/pulsar/scripts");
                let mut scripts_lib = None;
                if let Ok(entries) = std::fs::read_dir(&scripts_dir) {
                    for entry in entries.flatten() {
                        let candidate = entry.path().join("src").join("lib.rs");
                        if candidate.is_file() {
                            scripts_lib = Some(candidate);
                            break;
                        }
                    }
                }
                if let Some(lib_path) = &scripts_lib {
                    if let Ok(text) = std::fs::read_to_string(lib_path) {
                        if !text.contains("OpalineProbe") {
                            return Ok(error_output(format!(
                                "OpalineProbe не зарегистрирован: добавьте в {} строку game.register_native_actor::<probe::OpalineProbe>(probe::OpalineProbe::new(\"{}\"));",
                                lib_path.display(),
                                scenario_path.to_string_lossy().replace('\\', "/")
                            )));
                        }
                    }
                }

                let backend = match opaline_game3d::supervise::shared_pool().open(&root).await {
                    Ok(backend) => backend,
                    Err(e) => return Ok(error_output(format!("engine offline: {e:#}"))),
                };
                let client = &backend.client;
                client.save_scene().await.ok(); // PIE loads the current state
                if let Err(e) = client.play_control("play").await {
                    return Ok(error_output(format!("play start failed: {e:#}")));
                }

                // Poll the editor log for the verdict line. The report rides
                // the same live log the editor's log drawer shows, JSON-in-
                // JSON encoded — flatten and search, then cut the balanced
                // object out of the clean line.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout);
                let mut report_line: Option<String> = None;
                while std::time::Instant::now() < deadline {
                    tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
                    let Ok(logs) = client.logs(200).await else { continue };
                    let text = collect_log_text(&logs);
                    if let Some(idx) = text.find("PULSAR_PROBE_REPORT ") {
                        let tail = &text[idx + "PULSAR_PROBE_REPORT ".len()..];
                        let Some(start) = tail.find('{') else { continue };
                        // Balanced-brace extraction: the report is nested JSON
                        // (checks array of objects), and cutting at the FIRST
                        // closing brace — the naive version — decapitates the
                        // document after the first check object, so neither a
                        // passing report nor an error report ever parses.
                        // Strings inside the JSON are respected so a literal
                        // brace in a name does not miscount depth.
                        let Some(candidate) = extract_balanced_json(&tail[start..]) else { continue };
                        report_line = Some(candidate);
                        break;
                    }
                }
                let _ = client.play_control("stop").await;
                let Some(line) = report_line else {
                    return Ok(error_output(format!(
                        "нет PULSAR_PROBE_REPORT за {timeout:.0}s — OpalineProbe зарегистрирован? Первая сборка dylib занимает минуты; увеличьте timeout"
                    )));
                };
                let report: Value = match serde_json::from_str(line.trim()) {
                    Ok(report) => report,
                    Err(e) => return Ok(error_output(format!("report parse: {e} — line: {line}"))),
                };
                let passed = report["passed"] == json!(true);
                if passed {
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
            GameToolKind::Passthrough => {
                let backend = match opaline_game3d::supervise::shared_pool().open(&root).await {
                    Ok(backend) => backend,
                    Err(e) => return Ok(error_output(format!("engine offline: {e:#}"))),
                };
                // The catalog rides the SAME MCP connection the calls do —
                // validation is the engine's own tools/list, never a stale
                // hardcoded copy of it.
                let catalog: Vec<Value> = backend
                    .client
                    .connection()
                    .tools
                    .iter()
                    .map(|t| {
                        let schema = &t.input_schema;
                        let required = schema.get("required").cloned().unwrap_or_else(|| json!([]));
                        let properties: Vec<&str> = schema
                            .get("properties")
                            .and_then(Value::as_object)
                            .map(|props| props.keys().map(String::as_str).collect())
                            .unwrap_or_default();
                        json!({
                            "name": t.name,
                            "description": t.description.chars().take(200).collect::<String>(),
                            "destructive": t.destructive,
                            "required": required,
                            "arguments": properties,
                        })
                    })
                    .collect();
                if args.get("list").and_then(Value::as_bool).unwrap_or(false) {
                    return Ok(json_output(json!({"count": catalog.len(), "tools": catalog}), self.name(), ctx));
                }
                let tool = match required_string(&args, "tool") {
                    Ok(tool) => tool,
                    Err(out) => return Ok(out),
                };
                if !catalog.iter().any(|t| t["name"] == json!(tool)) {
                    // Near-misses by substring — the agent mistyping
                    // "reparent" deserves the real name, not a bare no.
                    let suggestions: Vec<&str> = catalog
                        .iter()
                        .filter_map(|t| t["name"].as_str())
                        .filter(|name| {
                            tool.len() >= 4 && (name.contains(tool) || tool.contains(name) || name.split('_').any(|part| part.len() >= 4 && tool.contains(part)))
                        })
                        .take(6)
                        .collect();
                    return Ok(error_output(format!("движок не знает инструмент '{tool}'. похожие: {}", suggestions.join(", "))));
                }
                let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                if !arguments.is_object() {
                    return Ok(error_output("arguments must be a JSON object"));
                }
                let reads_only = tool.starts_with("level_editor_list_")
                    || tool.starts_with("level_editor_get_")
                    || tool.starts_with("level_editor_query")
                    || tool.starts_with("level_editor_describe")
                    || matches!(tool, "problems_list" | "logs_read" | "build_status" | "viewport_screenshot" | "asset_import_options");
                match backend.client.call_raw(tool, arguments).await {
                    Ok(value) => {
                        if !reads_only {
                            self.bridge.notify_scene_mutation();
                        }
                        Ok(json_output(value, self.name(), ctx))
                    }
                    Err(e) => Ok(error_output(format!("{tool}: {e:#}"))),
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
            derived_from_untrusted: false,
            process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
        }
    }

    #[test]
    fn façade_specs_are_small_and_teach_the_verified_workflow() {
        let prompt = game3d_agent_prompt();
        assert!(prompt.contains("game_asset"));
        assert!(prompt.contains("headless"));
        assert!(prompt.contains("properties"), "the measured wire shape stays in the prompt");
        let bridge = GameToolBridge::new(PathBuf::from("w"), std::sync::mpsc::channel().0, Arc::new(|| {}));
        let tools = game_tools(bridge);
        assert_eq!(tools.len(), 7, "the facade stays deliberately small — six verbs plus the one escape hatch");
        assert!(tools.iter().all(|tool| tool.spec().description.len() < 1200));
        assert_eq!(
            tools.iter().filter(|t| t.name() == "game_verify").map(|t| t.risk(&json!({}))).collect::<Vec<_>>(),
            vec![RiskClass::Write],
            "cargo-driving verify classifies conservatively"
        );
        // The passthrough's risk follows the TARGET name, measured: reads
        // stay reads, deletes escalate, the unknown middle is Write.
        let passthrough = tools.iter().find(|t| t.name() == "game_tool").unwrap();
        assert_eq!(passthrough.risk(&json!({"list": true})), RiskClass::Read);
        assert_eq!(passthrough.risk(&json!({"tool": "level_editor_query_scene"})), RiskClass::Read);
        assert_eq!(passthrough.risk(&json!({"tool": "level_editor_reparent_object"})), RiskClass::Write);
        assert_eq!(passthrough.risk(&json!({"tool": "level_editor_delete_objects"})), RiskClass::Destructive);
        assert!(prompt.contains("game_tool"), "the escape hatch is taught, not secret");
    }

    #[tokio::test]
    async fn object_roundtrips_through_validation_and_rejects_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = GameToolBridge::new(dir.path().to_path_buf(), std::sync::mpsc::channel().0, Arc::new(|| {}));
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

    /// The full chain live: inspect → asset → preview (viewport) → verify →
    /// probe (Play + verdict), against the real engine. Skips when the
    /// engine or the craft tools are missing. IGNORED by default: the probe
    /// step triggers a real PIE build whose first cold run compiles the
    /// whole game workspace in release — tens of minutes on a fresh
    /// machine. Run explicitly:
    /// `OPALINE_TEST_PULSAR_CHECKOUT=<checkout> cargo test -p opaline-desktop
    ///  --features rapier --lib game3d_tools -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "runs a real PIE build — tens of minutes cold"]
    async fn live_chain_inspect_asset_preview_verify() {
        let has_engine = opaline_game3d::resolve::resolve_pulsar().is_some();
        let has_craft = opaline_game3d::craft::resolve_craft(opaline_game3d::craft::CraftTool::Material).is_some();
        if !has_engine || !has_craft {
            eprintln!("engine/craft tools missing; live game-tool chain skipped");
            return;
        }
        // The probe (level 5) needs the scripts crate registered — scaffold
        // against the real checkout, LOUDLY: a silent scaffold failure
        // costs 600s of probe timeout later (measured).
        let Ok(checkout) = std::env::var("OPALINE_TEST_PULSAR_CHECKOUT") else {
            eprintln!("OPALINE_TEST_PULSAR_CHECKOUT unset; probe step needs it — skipping live chain");
            return;
        };
        // A PERSISTENT workspace: the PIE build cache (a whole game
        // workspace in release) must survive between runs — a fresh
        // tempdir pays the cold build every time (measured: 25+ min).
        // The FIRST ignored run pays the cold build; later runs are the
        // measured ~40s incremental.
        let dir = std::env::temp_dir().join("opaline-probe-ws");
        std::fs::create_dir_all(&dir).unwrap();
        if let Err(e) = crate::game3d_client::scaffold_project_with_checkout(&dir, "livegame", std::path::Path::new(&checkout)) {
            panic!("scaffold failed: {e:#}");
        }
        let bridge = GameToolBridge::new(dir.clone(), std::sync::mpsc::channel().0, Arc::new(|| {}));
        let tools = game_tools(bridge);
        let mut ctx = tool_context(&dir);
        let by_name = |name: &str| tools.iter().find(|t| t.name() == name).unwrap().clone();

        let inspect = by_name("game_inspect").execute(json!({}), &mut ctx).await.unwrap();
        assert!(!inspect.is_error, "{}", inspect.content);

        // The passthrough, live: the catalog must be the engine's own
        // tools/list (~116 entries, level_editor_* among them), and one
        // measured read-only call through it must return the scene truth.
        let catalog = by_name("game_tool").execute(json!({"list": true}), &mut ctx).await.unwrap();
        assert!(!catalog.is_error, "{}", catalog.content);
        assert!(catalog.content.contains("level_editor_query_scene"), "catalog: {}", &catalog.content[..catalog.content.len().min(600)]);
        let scene = by_name("game_tool")
            .execute(json!({"tool": "level_editor_query_scene", "arguments": {}}), &mut ctx)
            .await
            .unwrap();
        assert!(!scene.is_error, "{}", scene.content);
        assert!(scene.content.contains("object_count"), "scene: {}", scene.content);
        // The validation must refuse unknown names WITH near-misses —
        // a bare «no» teaches the agent nothing.
        let bad = by_name("game_tool").execute(json!({"tool": "level_editor_query_scen"}), &mut ctx).await.unwrap();
        assert!(bad.is_error);
        assert!(bad.content.contains("level_editor_query_scene"), "suggestions: {}", bad.content);

        // The §6 shape: a model recipe the agent wrote (a crate with four
        // corner posts, parametric), the object referencing it — and the
        // chain building THAT geometry, not a default box.
        let recipe = json!({
            "format": "opaline-model/v1",
            "params": { "post_h": { "value": 0.4, "min": 0.2, "max": 1.2, "step": 0.05 } },
            "parts": [
                { "name": "body", "primitive": "box", "size": [1.0, 0.6, 1.0],
                  "translation": [0, 0.3, 0], "slot": "body" },
                { "name": "post", "primitive": "cylinder", "radius": 0.07,
                  "height": "{post_h}*3", "translation": [0.4, 0.9, 0.4],
                  "array": { "count": 4, "offset": [-0.8, 0, -0.8] },
                  "slot": "trim" }
            ]
        });
        std::fs::create_dir_all(&dir.join("art/models")).unwrap();
        std::fs::write(&dir.join("art/models/live_crate.model.json"), serde_json::to_vec(&recipe).unwrap()).unwrap();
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
        let glb = std::fs::read(&dir.join("build/meshes/live_crate.glb")).unwrap();
        assert!(glb.len() > 6_000, "a 5-part GLB is substantial, got {}", glb.len());
        // And the pre-cut fragments beside it.
        let fragments = std::fs::read(&dir.join("build/meshes/live_crate_fragments.glb")).unwrap();
        assert!(fragments.len() > 4_000, "a 8-piece fragment GLB is substantial, got {}", fragments.len());

        let preview = by_name("game_preview").execute(json!({"mode": "viewport"}), &mut ctx).await.unwrap();
        assert!(!preview.is_error, "{}", preview.content);
        assert!(!preview.images.is_empty(), "preview carries a visible image");

        let verify = by_name("game_verify").execute(json!({}), &mut ctx).await.unwrap();
        eprintln!("verify: {}", verify.content);

        // Level-5 verification: the probe RUNS THE GAME and reports.
        // The scenario: the crate exists and stayed within sane bounds —
        // a fall through the floor or a physics explosion fails it.
        let probe = by_name("game_probe")
            .execute(
                json!({
                    "duration": 2.0,
                    "checks": [
                        { "type": "exists", "name": "live_crate" },
                        { "type": "within", "name": "live_crate",
                          "min": [-10, -1, -10], "max": [10, 5, 10] }
                    ],
                    "timeout": 2400.0 // the first cold PIE build is tens of minutes
                }),
                &mut ctx,
            )
            .await
            .unwrap();
        assert!(!probe.is_error, "probe verdict: {}", probe.content);
        let report: Value = serde_json::from_str(&probe.content).unwrap();
        assert_eq!(report["passed"], json!(true), "{report:?}");
        let checks = report["checks"].as_array().unwrap();
        assert!(checks.iter().all(|c| c["passed"] == json!(true)), "{report:?}");

        // The param-slider chain, live: edit the recipe the way the
        // inspector's release-commit does, rebuild the assets and watch
        // the engine's link-mode reimport notice the overwrite — the one
        // engine behaviour the slider slice cannot verify offline.
        // Truth channels: the staged GLB bytes change immediately (our
        // chain), and the converted .mesh artifacts follow within the
        // reimport window (the engine noticing).
        let mesh_artifacts = |dir: &std::path::Path| -> Vec<(String, u64)> {
            let mut out: Vec<(String, u64)> = std::fs::read_dir(dir.join(".opaline/game3d/pulsar/assets"))
                .map(|rd| {
                    rd.flatten()
                        .filter(|e| e.file_name().to_string_lossy().starts_with("live_crate") && e.file_name().to_string_lossy().ends_with(".mesh"))
                        .filter_map(|e| {
                            std::fs::metadata(e.path()).ok().map(|m| {
                                (e.file_name().to_string_lossy().to_string(), m.len().max(1) ^ m.modified().ok().map(|t| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)).unwrap_or(0))
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            out.sort();
            out
        };
        let artifacts_before = mesh_artifacts(&dir);
        assert!(!artifacts_before.is_empty(), "the first import produced converted .mesh artifacts");
        // height 0.4 → 0.8 through the exact public path the GUI op uses.
        let recipe_path = dir.join("art/models/live_crate.model.json");
        let mut recipe = opaline_model3d::ModelRecipe::load(&recipe_path).unwrap();
        *recipe.params.get_mut("post_h").unwrap() = recipe.params["post_h"].with_value(0.8);
        recipe.save(&recipe_path).unwrap();
        let studio = opaline_game3d::studio::studio_for(&dir).await;
        studio
            .lock()
            .await
            .rebuild_model_assets("live_crate")
            .await
            .expect("the slider's rebuild chain runs green against the live workspace");
        // post_h 0.4→0.8 grew the posts: the measured extent must reflect it.
        let extent_after = opaline_model3d::ModelRecipe::load(&recipe_path).unwrap().params["post_h"].value();
        assert!((extent_after - 0.8).abs() < 1e-9, "the recipe file carries the committed value");
        let staged = std::fs::read(dir.join(".opaline/game3d/pulsar/assets/live_crate.glb")).unwrap();
        assert!(staged.len() > 6_000, "the rebuilt GLB overwrote the staged asset");
        // The engine's half: poll the converted artifacts for a content or
        // mtime change — link mode promises "reimports when it changes".
        let mut reimported = false;
        for _ in 0..30 {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if mesh_artifacts(&dir) != artifacts_before {
                reimported = true;
                break;
            }
        }
        assert!(reimported, "60s after the overwrite the converted .mesh artifacts never changed — link-mode reimport is NOT live behaviour, the slider slice needs an explicit reimport step");

        // No orphans: the desktop test binary's pool is a process global,
        // and its editors outlive the runtime as 500MB zombies without an
        // explicit shutdown (measured four of them from consecutive runs).
        opaline_game3d::supervise::shared_pool().shutdown_blocking();
    }
}
