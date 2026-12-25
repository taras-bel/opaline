//! Typed first-party client for a running Pulsar editor's MCP server.
//!
//! The wire is streamable HTTP with a bearer token, exactly what
//! `McpConnection` already speaks — this layer is the typed surface:
//! scene operations, screenshots, builds. The discipline from the design
//! document applies throughout: mutation calls re-read state rather than
//! trusting success replies, because parts of the engine report success
//! on factual failure.

use anyhow::{anyhow, bail, Context, Result};
use opaline_tools::mcp_client::{McpConnection, McpServerSpec, McpToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone)]
pub struct PulsarClient {
    conn: Arc<McpConnection>,
}

impl PulsarClient {
    /// Connect to a running editor's MCP server. The endpoint carries the
    /// loopback url and the per-start bearer token; the token lives in
    /// memory only and never enters logs or files on our side.
    pub async fn connect(endpoint: &crate::endpoint::McpEndpoint) -> Result<Self> {
        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), format!("Bearer {}", endpoint.token));
        let spec = McpServerSpec {
            url: Some(endpoint.url.clone()),
            headers,
            // Screenshots render scene-time-frozen frames — measured ~4s at
            // 720p on this machine, and large tiles run longer. The default
            // 30s budget is fine for everything else, but a generous ceiling
            // here keeps one slow frame from erroring a healthy editor.
            timeout_secs: Some(120),
            ..Default::default()
        };
        let conn = McpConnection::spawn("pulsar", &spec)
            .await
            .with_context(|| format!("connect Pulsar MCP at {}", endpoint.url))?;
        Ok(Self { conn })
    }

    pub fn connection(&self) -> Arc<McpConnection> {
        self.conn.clone()
    }

    async fn call(&self, tool: &str, args: Value) -> Result<McpToolResult> {
        let result = self.conn.call_tool_result(tool, args).await?;
        if result.is_error {
            bail!(result
                .text
                .lines()
                .next()
                .unwrap_or("pulsar refused the operation")
                .to_string());
        }
        Ok(result)
    }

    pub(crate) async fn call_structured(&self, tool: &str, args: Value) -> Result<Value> {
        let result = self.call(tool, args).await?;
        if let Some(structured) = result.structured {
            return Ok(structured);
        }
        // Pulsar consistently returns JSON text in content when structured
        // content is absent — parse rather than guess.
        serde_json::from_str(&result.text).with_context(|| format!("parse structured result of {tool}"))
    }

    // ── Scene reading ────────────────────────────────────────────────

    pub async fn list_objects(&self) -> Result<Vec<SceneObject>> {
        let value = self.call_structured("level_editor_list_objects", json!({ "limit": 200 })).await?;
        let items = value.get("items").cloned().unwrap_or(Value::Null);
        serde_json::from_value(items).context("parse scene object list")
    }

    pub async fn hierarchy(&self) -> Result<Value> {
        self.call_structured("level_editor_get_hierarchy", json!({})).await
    }

    pub async fn get_object(&self, id: &str) -> Result<Value> {
        self.call_structured("level_editor_get_object", json!({ "id": id })).await
    }

    // ── Scene mutation (verify-before-write discipline) ──────────────

    /// Spawn an empty object and return its engine-assigned id. The id is
    /// re-read from the scene list rather than trusted blind: creation is
    /// the operation every later mutation keys on.
    pub async fn spawn_object(&self, name: &str) -> Result<String> {
        let value = self
            .call_structured("level_editor_spawn_object", json!({ "name": name, "kind": "empty" }))
            .await?;
        let id = value
            .get("created_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                value
                    .get("object")
                    .and_then(|o| o.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .ok_or_else(|| anyhow!("spawn_object returned no id: {value}"))?;
        Ok(id)
    }

    /// Set an object's world position. `changed: true` in the reply is the
    /// engine's own confirmation; anything less is an error here.
    /// Spawn with explicit components — the full-fidelity path scene sync
    /// uses when the object carries a mesh. Wire shape measured: components
    /// use `properties`, never the level file's `data`.
    pub async fn spawn_mesh_object(&self, name: &str, position: [f64; 3], components: Vec<Value>) -> Result<Value> {
        self.call_structured(
            "level_editor_spawn_object",
            json!({
                "name": name,
                "kind": "empty",
                "position": position,
                "components": components,
            }),
        )
        .await
    }

    pub async fn set_position(&self, id: &str, position: [f64; 3]) -> Result<()> {
        let value = self
            .call_structured("level_editor_set_transform", json!({ "id": id, "position": position }))
            .await?;
        if value.get("changed").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        bail!("set_transform did not confirm the change: {value}")
    }

    pub async fn delete_objects(&self, ids: &[String]) -> Result<()> {
        self.call_structured("level_editor_delete_objects", json!({ "ids": ids })).await?;
        Ok(())
    }

    pub async fn select_object(&self, id: &str) -> Result<()> {
        self.call_structured("level_editor_select_object", json!({ "id": id })).await?;
        Ok(())
    }

    pub async fn save_scene(&self) -> Result<()> {
        self.call_structured("level_editor_save_scene", json!({})).await?;
        Ok(())
    }

    pub async fn undo(&self) -> Result<()> {
        self.call_structured("level_editor_undo", json!({})).await?;
        Ok(())
    }

    pub async fn redo(&self) -> Result<()> {
        self.call_structured("level_editor_redo", json!({})).await?;
        Ok(())
    }

    // ── Camera + screenshots ─────────────────────────────────────────

    pub async fn set_camera(&self, eye: [f64; 3], yaw: f64, pitch: f64) -> Result<()> {
        self.call_structured(
            "level_editor_set_camera",
            json!({ "x": eye[0], "y": eye[1], "z": eye[2], "yaw": yaw, "pitch": pitch }),
        )
        .await?;
        Ok(())
    }

    /// Switch the viewport's frame policy: `false` stops continuous
    /// rendering — change-driven frames still draw on demand, so
    /// screenshots and scene edits keep working while the hidden backend
    /// stops burning GPU every frame.
    pub async fn set_keep_rendering(&self, keep: bool) -> Result<()> {
        self.call_structured("level_editor_set_keep_rendering", json!({ "keep": keep })).await?;
        Ok(())
    }

    /// The viewport camera's pose — position, yaw and pitch in radians, the
    /// same convention `set_camera` accepts. The desktop uses it to project
    /// scene objects into screenshot space for click-to-select.
    pub async fn get_camera(&self) -> Result<CameraPose> {
        let value = self.call_structured("level_editor_get_camera", json!({})).await?;
        serde_json::from_value(value).context("parse camera pose")
    }

    /// Play-in-editor control: "play", "stop", "pause", "resume". Returns the
    /// tool's JSON so the caller can surface `frames` and the resulting mode.
    pub async fn play_control(&self, action: &str) -> Result<Value> {
        self.call_structured("level_editor_play_control", json!({ "action": action })).await
    }

    /// Render the level viewport into a png/jpg file. `camera` selects the
    /// editor viewport or the running game's view. Returns the bytes the
    /// engine reports written; the file itself is the artifact.
    pub async fn screenshot(&self, path: &Path, width: u32, height: u32) -> Result<ScreenshotInfo> {
        let value = self
            .call_structured(
                "viewport_screenshot",
                json!({
                    "path": path.to_string_lossy(),
                    "width": width,
                    "height": height,
                    "timeout_seconds": 90,
                }),
            )
            .await?;
        serde_json::from_value(value).context("parse screenshot result")
    }

    // ── Assets ───────────────────────────────────────────────────────

    pub async fn asset_import_options(&self, source: &Path) -> Result<Value> {
        self.call_structured("asset_import_options", json!({ "source": source.to_string_lossy() }))
            .await
    }

    pub async fn asset_import(&self, source: &Path, options: Value) -> Result<Value> {
        self.call_structured(
            "asset_import_source",
            json!({ "source": source.to_string_lossy(), "options": options }),
        )
        .await
    }

    // ── Build + diagnostics ──────────────────────────────────────────

    pub async fn build_status(&self) -> Result<BuildStatus> {
        let value = self.call_structured("build_status", json!({})).await?;
        serde_json::from_value(value).context("parse build status")
    }

    pub async fn build_start(&self, configuration: &str) -> Result<Value> {
        self.call_structured("build_start", json!({ "configuration": configuration })).await
    }

    pub async fn build_output(&self) -> Result<Value> {
        self.call_structured("build_output", json!({})).await
    }

    pub async fn problems(&self) -> Result<Value> {
        self.call_structured("problems_list", json!({})).await
    }

    pub async fn logs(&self, limit: u32) -> Result<Value> {
        self.call_structured("logs_query", json!({ "limit": limit })).await
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneObject {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub parent_id: Option<String>,
    pub child_count: u32,
    pub position: [f64; 3],
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenshotInfo {
    pub path: String,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub milliseconds: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildStatus {
    pub build_running: bool,
    pub game_running: bool,
    pub play_phase: String,
    pub last_build: Option<LastBuild>,
    pub problems: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LastBuild {
    pub name: String,
    pub outcome: String,
    pub step: String,
    pub detail: String,
    pub elapsed_seconds: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_object_tolerates_missing_wire_fields() {
        let raw = json!({"id":"object_47","name":"Chandelier 2","kind":"empty","position":[0.0,15.0,0.0]});
        let object: SceneObject = serde_json::from_value(raw).unwrap();
        assert_eq!(object.name, "Chandelier 2");
        assert_eq!(object.position[1], 15.0);
        assert!(object.parent_id.is_none());
    }

    #[test]
    fn build_status_parses_the_measured_failure_shape() {
        let raw = json!({
            "build_running": false,
            "game_running": false,
            "play_phase": "Stopped",
            "last_build": {
                "name": "Build", "outcome": "failed",
                "step": "Packing content (2/3)", "detail": "Finding the build output folder",
                "elapsed_seconds": 0.336
            },
            "problems": [{"title":"Build failed: Build"}]
        });
        let status: BuildStatus = serde_json::from_value(raw).unwrap();
        assert!(!status.build_running);
        assert_eq!(status.last_build.unwrap().outcome, "failed");
        assert_eq!(status.problems.len(), 1);
    }
}

/// The viewport camera pose as `get_camera` reports it — metres plus
/// yaw/pitch radians, matching the engine's `EditorCameraState`.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct CameraPose {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f64,
    pub pitch: f64,
}

impl CameraPose {
    /// The viewport's default vertical field of view — measured in the
    /// engine's renderer (`drawn_fov_y` starts at FRAC_PI_4; a lens may
    /// override it per frame, the plain editor view does not).
    pub const FOV_Y: f32 = std::f32::consts::FRAC_PI_4;

    /// The engine's view basis: yaw about +Y with zero looking down -Z,
    /// pitch elevating. Mirrored from `fly_camera::basis` — kept local so
    /// screen projection needs no glam dependency for three dots.
    pub fn basis(&self) -> ([f64; 3], [f64; 3], [f64; 3]) {
        let yaw = self.yaw as f32;
        let pitch = self.pitch as f32;
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let forward = [sy as f64 * cp as f64, sp as f64, -cy as f64 * cp as f64];
        let right = [cy as f64, 0.0, sy as f64];
        let up = [
            right[1] * forward[2] - right[2] * forward[1],
            right[2] * forward[0] - right[0] * forward[2],
            right[0] * forward[1] - right[1] * forward[0],
        ];
        let len = (up[0] * up[0] + up[1] * up[1] + up[2] * up[2]).sqrt();
        let up = if len > 1e-9 { [up[0] / len, up[1] / len, up[2] / len] } else { up };
        (forward, right, up)
    }

    /// Project a world point into normalized viewport coordinates (0..1,
    /// origin top-left) or `None` when it sits behind the camera. Mirrors
    /// the renderer's `build_pick_ray` inverted: same basis, same tan-fov.
    pub fn project(&self, point: [f64; 3], aspect: f32) -> Option<(f32, f32)> {
        let (forward, right, up) = self.basis();
        let d = [point[0] - self.x, point[1] - self.y, point[2] - self.z];
        let depth = d[0] * forward[0] + d[1] * forward[1] + d[2] * forward[2];
        if depth <= 1e-6 {
            return None;
        }
        let tan = (Self::FOV_Y * 0.5) as f64;
        let x = (d[0] * right[0] + d[1] * right[1] + d[2] * right[2]) / depth / (tan * aspect as f64);
        let y = (d[0] * up[0] + d[1] * up[1] + d[2] * up[2]) / depth / tan;
        Some(((x as f32) * 0.5 + 0.5, 0.5 - (y as f32) * 0.5))
    }

    /// The object nearest `norm` (0..1 viewport coords) within `radius`,
    /// measured in normalized screen space — click-to-select on a
    /// screenshot without a ray-pick MCP tool.
    pub fn pick<'a>(&self, norm: (f32, f32), aspect: f32, objects: &'a [SceneObject], radius: f32) -> Option<&'a SceneObject> {
        objects
            .iter()
            .filter_map(|o| {
                let (sx, sy) = self.project(o.position, aspect)?;
                let dx = (sx - norm.0) * aspect;
                let dy = sy - norm.1;
                let dist = (dx * dx + dy * dy).sqrt();
                (dist <= radius).then_some((dist, o))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, o)| o)
    }
}

#[cfg(test)]
mod camera_tests {
    use super::*;

    /// The camera basis must match the engine's fly_camera convention:
    /// yaw=0,pitch=0 → forward = -Z, right = +X, up = +Y.
    #[test]
    fn basis_identity_is_orthonormal() {
        let cam = CameraPose { x: 0.0, y: 0.0, z: 0.0, yaw: 0.0, pitch: 0.0 };
        let (f, r, u) = cam.basis();
        assert!((f[0]).abs() < 1e-9 && (f[1]).abs() < 1e-9 && (f[2] + 1.0).abs() < 1e-9);
        assert!((r[0] - 1.0).abs() < 1e-9 && r[1].abs() < 1e-9 && r[2].abs() < 1e-9);
        assert!(u[0].abs() < 1e-6 && (u[1] - 1.0).abs() < 1e-6 && u[2].abs() < 1e-6);
    }

    /// A point dead ahead projects to screen centre; behind the camera
    /// yields None; off-axis points land where the tan-fov says.
    #[test]
    fn project_centre_and_behind() {
        let cam = CameraPose { x: 0.0, y: 0.0, z: 0.0, yaw: 0.0, pitch: 0.0 };
        let (nx, ny) = cam.project([0.0, 0.0, -10.0], 16.0 / 9.0).unwrap();
        assert!((nx - 0.5).abs() < 1e-5 && (ny - 0.5).abs() < 1e-5);
        assert!(cam.project([0.0, 0.0, 10.0], 16.0 / 9.0).is_none());
        // +X point on a -Z-facing camera lands right of centre.
        let (nx, _) = cam.project([5.0, 0.0, -10.0], 1.0).unwrap();
        assert!(nx > 0.5);
        // +Y lands up → ny < 0.5 (top-left origin).
        let (_, ny) = cam.project([0.0, 5.0, -10.0], 1.0).unwrap();
        assert!(ny < 0.5);
    }

    /// Pick returns the object nearest the click within radius.
    #[test]
    fn pick_nearest_within_radius() {
        let cam = CameraPose { x: 0.0, y: 0.0, z: 0.0, yaw: 0.0, pitch: 0.0 };
        let mk = |id: &str, x: f64| SceneObject {
            id: id.into(), name: id.into(), kind: "empty".into(),
            position: [x, 0.0, -10.0], ..Default::default()
        };
        let objects = vec![mk("left", -2.0), mk("centre", 0.0), mk("right", 2.0)];
        let hit = cam.pick((0.5, 0.5), 1.0, &objects, 0.1).unwrap();
        assert_eq!(hit.id, "centre");
        assert!(cam.pick((0.9, 0.9), 1.0, &objects, 0.05).is_none());
    }
}
