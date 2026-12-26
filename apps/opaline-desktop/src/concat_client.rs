//! First-party client for the Concat engine process.
//!
//! Concat's MCP tools are agent-facing JSON. The video editor is a UI
//! program, so it consumes the same wire through structuredContent instead
//! of scraping display text. One instance of this client is the single
//! writer for one project — Concat refuses concurrent opens by design.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use opaline_tools::mcp_client::{McpConnection, McpServerSpec, McpToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Process pool keyed by opaline workspace. Concat's project lock admits
/// exactly one writer, so the GUI editor and agent tools must never spawn
/// parallel backends for the same workspace. The tokio mutex is also the
/// open-singleflight: a second caller waits for the first open rather than
/// racing it into a lock refusal.
#[derive(Clone, Default)]
pub struct ConcatBackendPool {
    clients: Arc<tokio::sync::Mutex<std::collections::HashMap<PathBuf, ConcatClient>>>,
}

impl ConcatBackendPool {
    /// Drop every backend handle before the app's tokio runtime is torn
    /// down. This is shutdown ordering, not ordinary lifecycle: if the
    /// runtime dies first, concat.exe can keep stdin/stdout open and turn
    /// dropping the app into a hang instead of process cleanup.
    pub fn shutdown_blocking(&self) {
        let mut clients = self.clients.blocking_lock();
        for client in clients.values() {
            client.connection().kill_process_blocking();
        }
        clients.clear();
    }

    pub async fn open(&self, workspace: &Path) -> Result<(ConcatClient, TimelineSummary)> {
        // Path spelling is not identity on Windows: the fleet stores
        // canonical verbatim roots while tests and callers often hand in the
        // user-written spelling. Concat's lock is filesystem-real, so the
        // pool key must be too — otherwise two spellings of one project look
        // like cache misses and the second spawn attacks the first one's lock.
        let key = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
        let mut clients = self.clients.lock().await;
        if let Some(client) = clients.get(&key).cloned() {
            match client.timeline().await {
                Ok(summary) => return Ok((client, summary)),
                Err(error) => {
                    if client.connection().process_exited().await {
                        clients.remove(&key);
                    } else {
                        // The process is alive, so this is an application-
                        // level failure or a temporary busy/timeout. Spawning
                        // another Concat here would attack the project's own
                        // single-writer lock; surface the honest error instead.
                        return Err(error);
                    }
                }
            }
        }
        let (client, summary) = ConcatClient::open(&key).await?;
        clients.insert(key, client.clone());
        Ok((client, summary))
    }
}

#[derive(Clone)]
pub struct ConcatClient {
    conn: Arc<McpConnection>,
    project_path: PathBuf,
}

impl ConcatClient {
    /// Spawn headless Concat rooted at the workspace and open (or create)
    /// its hidden project. The roots constraint is the workspace itself:
    /// exports and project writes cannot escape into arbitrary user files.
    pub async fn open(workspace: &Path) -> Result<(Self, TimelineSummary)> {
        let exe = opaline_video::concat::resolve_concat().ok_or_else(|| {
            anyhow!(
                "Concat не установлен. Выполните `opaline concat-install` или задайте OPALINE_CONCAT=/path/to/concat.exe"
            )
        })?;
        let project_path = opaline_video::concat::project_path(workspace);
        let exists = project_path.join("concat.json").is_file();
        if !exists {
            std::fs::create_dir_all(project_path.parent().unwrap_or(workspace))
                .with_context(|| format!("create {}", project_path.display()))?;
        }

        let mut env = std::collections::HashMap::new();
        env.insert("CONCAT_MCP_ROOTS".into(), workspace.to_string_lossy().to_string());
        let spec = McpServerSpec {
            command: exe.to_string_lossy().to_string(),
            args: vec!["--mcp".into(), "headless".into()],
            env,
            ..Default::default()
        };
        let conn = McpConnection::spawn("concat", &spec)
            .await
            .with_context(|| format!("spawn Concat backend {}", exe.display()))?;
        let client = Self { conn, project_path: project_path.clone() };
        let path = project_path.to_string_lossy().to_string();

        let summary = if exists {
            client.call_structured("project_open", json!({ "path": path })).await?
        } else {
            // Concat derives the project folder from `name`; fixing both
            // keeps the engine state hidden at one stable path inside the
            // opaline workspace. The user-facing project name stays the
            // studio manifest's name — this one is internal machinery.
            let name = "edit";
            let location = project_path.parent().unwrap_or(workspace).to_string_lossy().to_string();
            let created = client
                .call_structured(
                    "project_create",
                    json!({
                        "name": name,
                        "location": location,
                        "video": { "width": 1920, "height": 1080, "rateNum": 30, "rateDen": 1 }
                    }),
                )
                .await?;
            client.save().await?;
            created
        };
        let summary: TimelineSummary = serde_json::from_value(summary).context("parse Concat project summary")?;
        Ok((client, summary))
    }

    pub fn project_path(&self) -> &Path {
        &self.project_path
    }

    pub fn connection(&self) -> Arc<McpConnection> {
        self.conn.clone()
    }

    async fn call(&self, tool: &str, args: Value) -> Result<McpToolResult> {
        let result = self.conn.call_tool_result(tool, args).await?;
        if result.is_error {
            bail!(result.text.lines().next().unwrap_or("Concat refused the operation").to_string());
        }
        Ok(result)
    }

    async fn call_structured(&self, tool: &str, args: Value) -> Result<Value> {
        let result = self.call(tool, args).await?;
        if let Some(structured) = result.structured {
            return Ok(structured);
        }
        serde_json::from_str(&result.text).with_context(|| format!("parse structured result of {tool}"))
    }

    pub async fn timeline(&self) -> Result<TimelineSummary> {
        let value = self
            .call_structured("timeline_read", json!({ "path": self.project_path.to_string_lossy() }))
            .await?;
        serde_json::from_value(value).context("parse Concat timeline summary")
    }

    /// Apply one transactional Concat edit command and return the whole
    /// project summary. edit_apply is intentionally the single mutation
    /// door: Concat itself assigns ids and validates overlapping state.
    pub async fn edit(&self, command: Value) -> Result<TimelineSummary> {
        let value = self
            .call_structured(
                "edit_apply",
                json!({
                    "path": self.project_path.to_string_lossy(),
                    "command": command,
                }),
            )
            .await?;
        serde_json::from_value(value).context("parse Concat edit summary")
    }

    /// Import a file into the bin. Concat answers with the whole project
    /// summary — the created media id is the summary's createdId — so the
    /// caller receives both rather than a pretend single-object reply.
    pub async fn import_media(&self, media: &Path) -> Result<(TimelineSummary, MediaItem)> {
        let value = self
            .call_structured(
                "media_import",
                json!({
                    "path": self.project_path.to_string_lossy(),
                    "file": media.to_string_lossy(),
                }),
            )
            .await?;
        let summary: TimelineSummary = serde_json::from_value(value).context("parse Concat media-import summary")?;
        let id = summary.created_id.clone().ok_or_else(|| anyhow!("media_import returned no createdId"))?;
        let item = summary
            .media
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("media_import created {id}, absent from the bin summary"))?;
        Ok((summary, item))
    }

    pub async fn set_video(&self, width: u32, height: u32, rate_num: i64, rate_den: i64) -> Result<TimelineSummary> {
        let value = self
            .call_structured(
                "project_set_video",
                json!({
                    "path": self.project_path.to_string_lossy(),
                    "video": {
                        "width": width,
                        "height": height,
                        "rateNum": rate_num,
                        "rateDen": rate_den,
                    },
                }),
            )
            .await?;
        serde_json::from_value(value).context("parse Concat set-video summary")
    }

    pub async fn undo(&self) -> Result<TimelineSummary> {
        self.summary_tool("edit_undo").await
    }

    pub async fn redo(&self) -> Result<TimelineSummary> {
        self.summary_tool("edit_redo").await
    }

    async fn summary_tool(&self, tool: &str) -> Result<TimelineSummary> {
        let value = self
            .call_structured(tool, json!({ "path": self.project_path.to_string_lossy() }))
            .await?;
        serde_json::from_value(value).with_context(|| format!("parse Concat {tool} summary"))
    }

    pub async fn save(&self) -> Result<()> {
        self.call("project_save", json!({ "path": self.project_path.to_string_lossy() })).await?;
        Ok(())
    }

    pub async fn export_start(&self, output: &Path) -> Result<ExportStarted> {
        let value = self
            .call_structured(
                "export_start",
                json!({
                    "path": self.project_path.to_string_lossy(),
                    "output": output.to_string_lossy(),
                }),
            )
            .await?;
        serde_json::from_value(value).context("parse Concat export start")
    }

    pub async fn export_status(&self, job: &str) -> Result<ExportStatus> {
        let value = self.call_structured("export_status", json!({ "job": job })).await?;
        serde_json::from_value(value).context("parse Concat export status")
    }

    pub async fn export_cancel(&self, job: &str) -> Result<()> {
        self.call("export_cancel", json!({ "job": job })).await?;
        Ok(())
    }

    pub async fn probe_media(&self, file: &Path) -> Result<Value> {
        self.call_structured("media_probe", json!({ "path": file.to_string_lossy() })).await
    }

    pub async fn preview_wire(&self, time: f64, max_width: u32, max_height: u32) -> Result<McpToolResult> {
        // Concat's wire takes an exact width/height pair, not a max box:
        // unknown maxWidth/maxHeight keys are ignored by serde and the frame
        // silently comes back at the server's own fallback size. Fit the
        // project's aspect ourselves, the same arithmetic the MCP server
        // performs for its unsized preview path.
        let summary = self.timeline().await?;
        let project_w = summary.project.width.max(1) as f64;
        let project_h = summary.project.height.max(1) as f64;
        let scale = (max_width.max(1) as f64 / project_w)
            .min(max_height.max(1) as f64 / project_h)
            .min(1.0);
        let width = ((project_w * scale).round() as u32).max(1);
        let height = ((project_h * scale).round() as u32).max(1);
        self.call(
            "preview_frame",
            json!({
                "path": self.project_path.to_string_lossy(),
                "time": time,
                "width": width,
                "height": height,
            }),
        )
        .await
    }

    pub async fn preview(&self, time: f64, max_width: u32, max_height: u32) -> Result<PreviewFrame> {
        let result = self.preview_wire(time, max_width, max_height).await?;
        let (mime, base64) = result
            .images
            .first()
            .ok_or_else(|| anyhow!("preview_frame returned no image"))?;
        decode_frame(mime, base64)
    }
}

pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn decode_frame(mime: &str, encoded: &str) -> Result<PreviewFrame> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .context("decode preview base64")?;
    let format = match mime {
        "image/png" => Some(image::ImageFormat::Png),
        "image/jpeg" => Some(image::ImageFormat::Jpeg),
        _ => None,
    };
    let image = match format {
        Some(format) => image::load_from_memory_with_format(&bytes, format),
        None => image::load_from_memory(&bytes),
    }
    .context("decode preview image")?
    .to_rgba8();
    let (width, height) = image.dimensions();
    Ok(PreviewFrame { width, height, rgba: image.into_raw() })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExportStarted {
    pub job: String,
    pub path: String,
    pub output: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExportStatus {
    pub job: String,
    pub path: String,
    pub output: String,
    pub state: String,
    pub stage: Option<String>,
    pub frame: i64,
    pub total: i64,
    pub fraction: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub error: Option<Value>,
}

impl ExportStatus {
    pub fn running(&self) -> bool {
        self.state == "running"
    }

    pub fn error_message(&self) -> Option<String> {
        self.error.as_ref().map(|error| {
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_else(|| error.as_str().unwrap_or("export failed"))
                .to_string()
        })
    }
}

/// The exact summary shape Concat returns from project/timeline/edit
/// operations. Optional fields stay optional: the engine is the authority
/// and older/newer releases must degrade rather than fail to deserialize.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TimelineSummary {
    pub project: ProjectSummary,
    pub timeline: TimelineData,
    pub media: Vec<MediaItem>,
    pub created_id: Option<String>,
    pub can_undo: bool,
    pub can_redo: bool,
    /// Concat's compact summary deliberately carries every non-default
    /// clip/track/project field. Keep unknown fields machine-readable when
    /// the agent asks for JSON; dropping them would make effects and
    /// keyframes invisible merely because opaline's timeline canvas does
    /// not render them yet.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectSummary {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TimelineData {
    pub id: String,
    pub name: String,
    /// End of the last clip, seconds. Concat keeps this on the timeline,
    /// not the project settings block.
    pub duration: f64,
    /// Top-down display order already — index 0 is the upper lane.
    pub tracks: Vec<Track>,
    pub clips: Vec<Clip>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Track {
    pub id: String,
    pub index: i32,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    pub muted: bool,
    pub hidden: bool,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

fn default_one() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Clip {
    pub id: String,
    pub track: String,
    pub kind: String,
    pub start: f64,
    pub duration: f64,
    pub end: f64,
    pub source_start: f64,
    pub name: Option<String>,
    pub text: Option<String>,
    pub media: Option<String>,
    #[serde(default = "default_one")]
    pub speed: f64,
    #[serde(default = "default_one")]
    pub opacity: f64,
    #[serde(default = "default_one")]
    pub volume: f64,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl Default for Clip {
    fn default() -> Self {
        Self {
            id: String::new(),
            track: String::new(),
            kind: String::new(),
            start: 0.0,
            duration: 0.0,
            end: 0.0,
            source_start: 0.0,
            name: None,
            text: None,
            media: None,
            speed: 1.0,
            opacity: 1.0,
            volume: 1.0,
            extra: serde_json::Map::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaItem {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub duration: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub has_audio: bool,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

pub fn media_display_name(media: &MediaItem) -> String {
    if !media.name.is_empty() {
        return media.name.clone();
    }
    Path::new(&media.path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&media.path)
        .to_string()
}

pub fn clip_display_name<'a>(clip: &'a Clip, media: &'a [MediaItem]) -> &'a str {
    if let Some(name) = clip.name.as_deref().filter(|s| !s.is_empty()) {
        return name;
    }
    if let Some(text) = clip.text.as_deref().filter(|s| !s.is_empty()) {
        return text;
    }
    clip.media
        .as_deref()
        .and_then(|id| media.iter().find(|m| m.id == id))
        .map(|m| {
            if !m.name.is_empty() {
                m.name.as_str()
            } else {
                Path::new(&m.path).file_name().and_then(|s| s.to_str()).unwrap_or(&m.path)
            }
        })
        .unwrap_or(clip.kind.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_concat_export_cancel_stops_a_running_job() {
        if opaline_video::concat::resolve_concat().is_none() {
            eprintln!("Concat not installed; live cancellation smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (client, _) = ConcatClient::open(&root).await.expect("open concat project");
        client
            .set_video(160, 90, 4, 1)
            .await
            .expect("small slow export format");
        let image = root.join("frame.png");
        image::RgbaImage::from_pixel(64, 36, image::Rgba([220, 24, 24, 255])).save(&image).unwrap();
        let (_, media) = client.import_media(&image).await.expect("import image");
        let ids = (0..6).map(|_| media.id.clone()).collect::<Vec<_>>();
        client
            .edit(serde_json::json!({
                "op": "addClipsInSequence",
                "mediaIds": ids,
                "start": 0.0
            }))
            .await
            .expect("long still sequence");
        let output = root.join("cancelled.mp4");
        let started = client.export_start(&output).await.expect("start export");
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        client.export_cancel(&started.job).await.expect("cancel while still running");
        let mut final_status = None;
        for _ in 0..100 {
            let status = client.export_status(&started.job).await.expect("poll cancelled export");
            if !status.running() {
                final_status = Some(status);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let final_status = final_status.expect("cancelled export leaves the running state");
        assert_eq!(final_status.state, "cancelled", "wire exposes cancellation distinctly: {final_status:?}");
    }

    #[test]
    fn summary_deserializes_concat_wire_shape() {
        let raw = json!({
            "project": {"name":"movie","width":1280,"height":720,"fps":30.0},
            "timeline": {
                "id":"tl1",
                "name":"Timeline",
                "duration":3.0,
                "tracks": [{"id":"t1","index":0}],
                "clips": [{"id":"c1","track":"t1","kind":"video","start":0.0,"duration":3.0,"end":3.0,"sourceStart":0.0,"media":"m1","effects":[{"package":"blur"}],"position":{"x":0.25}}]
            },
            "media": [{"id":"m1","name":"clip.mp4","path":"clip.mp4","kind":"video","duration":3.0,"width":320,"height":180,"hasAudio":true,"peaks":{"ready":true}}],
            "timelines": [{"id":"alt","name":"Alt"}],
            "canUndo": true,
            "canRedo": false
        });
        let summary: TimelineSummary = serde_json::from_value(raw).unwrap();
        assert_eq!(summary.project.width, 1280);
        assert_eq!(summary.timeline.duration, 3.0);
        assert_eq!(summary.timeline.clips[0].source_start, 0.0);
        assert_eq!(summary.timeline.clips[0].speed, 1.0, "omitted wire defaults stay defaults");
        assert_eq!(summary.media[0].path, "clip.mp4");
        assert!(summary.can_undo);
        let roundtrip = serde_json::to_value(&summary).unwrap();
        assert_eq!(roundtrip["timelines"][0]["id"], "alt", "root fields Concat adds survive agent-facing reserialization");
        assert_eq!(roundtrip["timeline"]["clips"][0]["effects"][0]["package"], "blur", "clip effects/keyframes are not dropped by opaline's typed view");
        assert_eq!(roundtrip["media"][0]["peaks"]["ready"], true, "media extras survive too");
    }

    #[tokio::test]
    async fn live_concat_backend_opens_a_project_when_installed() {
        if opaline_video::concat::resolve_concat().is_none() {
            eprintln!("Concat not installed; live backend smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (client, summary) = ConcatClient::open(dir.path()).await.expect("open Concat backend");
        assert!(client.project_path().join("concat.json").is_file());
        assert_eq!((summary.project.width, summary.project.height), (1920, 1080), "a fresh editor project starts at delivery quality, not a test-canvas resolution");
        assert!(!summary.timeline.tracks.is_empty(), "fresh Concat projects carry default tracks");
        let empty_frame = client.preview(0.0, 160, 90).await.expect("even an empty timeline renders a black/empty frame");
        assert_eq!((empty_frame.width, empty_frame.height), (160, 90), "16:9 projects fill the preview box exactly instead of falling back to server size");
        assert!(client.project_path().join("project.concat").is_file(), "initial save materializes the project");
    }

    #[tokio::test]
    async fn live_concat_edit_undo_preview_and_save_roundtrip() {
        if opaline_video::concat::resolve_concat().is_none() {
            eprintln!("Concat not installed; live edit smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("red.png");
        image::RgbaImage::from_pixel(64, 36, image::Rgba([220, 24, 24, 255])).save(&png).unwrap();
        let (client, _) = ConcatClient::open(dir.path()).await.expect("open Concat backend");

        let (_imported, media) = client.import_media(&png).await.expect("import png");
        assert_eq!(media.kind, "image");
        let edited = client
            .edit(serde_json::json!({
                "op": "addClipsInSequence",
                "mediaIds": [media.id],
                "start": 0.0
            }))
            .await
            .expect("add image clip");
        assert_eq!(edited.timeline.clips.len(), 1, "image became a timeline clip");
        assert!(edited.can_undo, "the edit entered Concat history");

        let frame = client.preview(0.2, 160, 90).await.expect("render preview frame");
        assert!(frame.width <= 160 && frame.height <= 90, "preview max box is real: {}×{}", frame.width, frame.height);
        assert!(frame.width > 0 && frame.height > 0);
        assert_eq!(frame.rgba.len(), frame.width as usize * frame.height as usize * 4);

        let undone = client.undo().await.expect("undo");
        assert!(undone.timeline.clips.is_empty(), "undo removed the clip");
        let redone = client.redo().await.expect("redo");
        assert_eq!(redone.timeline.clips.len(), 1, "redo restored the clip");
        let clip = redone.timeline.clips[0].clone();
        let moved = client
            .edit(serde_json::json!({
                "op": "moveClips",
                "moves": [{ "clipId": clip.id, "start": 1.25, "trackId": clip.track }]
            }))
            .await
            .expect("move clip");
        assert!((moved.timeline.clips[0].start - 1.25).abs() < 0.001, "clip moved on the timeline");
        client.save().await.expect("save");
        assert!(client.project_path().join("concat.json").is_file(), "project manifest materialized");
        assert!(client.project_path().join("project.concat").is_file(), "timeline document materialized");
    }

    #[tokio::test]
    async fn live_project_reopens_after_the_backend_process_drops() {
        if opaline_video::concat::resolve_concat().is_none() {
            eprintln!("Concat not installed; live reopen smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        // The fleet canonicalizes workspace paths, which means Windows
        // verbatim roots (\\?\C:\...) in the real shell. The backend must
        // accept exactly that shape, not only the friendly tempdir spelling.
        let root = dir.path().canonicalize().unwrap();
        let (client, _) = ConcatClient::open(&root).await.expect("first open");
        client.save().await.expect("save before close");
        drop(client);
        // kill_on_drop is asynchronous from the caller's perspective; give
        // Windows a moment to actually reap concat.exe before the reopen.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let (_client, summary) = ConcatClient::open(&root).await.expect("reopen after backend drop");
        assert!(!summary.timeline.tracks.is_empty(), "the saved project reopened as a real project");
    }

    #[tokio::test]
    async fn live_backend_pool_reuses_one_connection_per_workspace() {
        if opaline_video::concat::resolve_concat().is_none() {
            eprintln!("Concat not installed; live pool smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let pool = ConcatBackendPool::default();
        let (first, _) = pool.open(dir.path()).await.expect("first open");
        let canonical = dir.path().canonicalize().unwrap_or_else(|_| dir.path().to_path_buf());
        let (second, _) = pool.open(&canonical).await.expect("second open through the canonical spelling");
        assert!(
            Arc::ptr_eq(&first.connection(), &second.connection()),
            "GUI and agent handles must be the same MCP connection, not two Concat processes"
        );
    }

    #[tokio::test]
    async fn live_concat_clip_title_and_export_operations() {
        if opaline_video::concat::resolve_concat().is_none() {
            eprintln!("Concat not installed; live operations smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("red.png");
        image::RgbaImage::from_pixel(64, 36, image::Rgba([220, 24, 24, 255])).save(&png).unwrap();
        let (client, _) = ConcatClient::open(dir.path()).await.expect("open Concat backend");
        let (_imported, media) = client.import_media(&png).await.expect("import png");

        let added = client
            .edit(serde_json::json!({
                "op": "addClipAtFirstFree",
                "mediaId": media.id,
                "start": 0.0
            }))
            .await
            .expect("add clip at first free lane");
        assert_eq!(added.timeline.clips.len(), 1);
        let clip = added.timeline.clips[0].clone();

        let split = client
            .edit(serde_json::json!({
                "op": "splitClips",
                "clipIds": [clip.id],
                "time": 2.5
            }))
            .await
            .expect("split clip");
        assert_eq!(split.timeline.clips.len(), 2, "split produced two clips");

        let first_clip = split
            .timeline
            .clips
            .iter()
            .min_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal))
            .expect("first split piece")
            .clone();
        let trimmed = client
            .edit(serde_json::json!({
                "op": "trimClip",
                "clipId": first_clip.id,
                "edge": "end",
                "delta": -1.0,
                "ripple": false
            }))
            .await
            .expect("trim clip");
        let trimmed_clip = trimmed
            .timeline
            .clips
            .iter()
            .min_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal))
            .expect("trimmed piece");
        assert!((trimmed_clip.end - (first_clip.end - 1.0)).abs() < 0.02, "end trim moved the edge");

        let first = trimmed_clip.id.clone();
        let split = trimmed;
        let duplicated = client
            .edit(serde_json::json!({ "op": "duplicateClips", "clipIds": [first.clone()] }))
            .await
            .expect("duplicate clip");
        assert_eq!(duplicated.timeline.clips.len(), 3, "duplicate added a clip");
        let duplicate_id = duplicated
            .timeline
            .clips
            .iter()
            .map(|clip| clip.id.as_str())
            .filter(|id| *id != first && !split.timeline.clips.iter().any(|old| old.id == *id))
            .next()
            .expect("duplicate id")
            .to_string();
        let removed = client
            .edit(serde_json::json!({ "op": "removeClips", "clipIds": [duplicate_id], "ripple": false }))
            .await
            .expect("remove duplicate");
        assert_eq!(removed.timeline.clips.len(), 2, "remove deleted only the duplicate");

        let titled = client
            .edit(serde_json::json!({
                "op": "addTextClip",
                "start": 0.5,
                "duration": 2.0,
                "above": true,
                "style": { "content": "Smoke title" }
            }))
            .await
            .expect("add title");
        assert_eq!(titled.timeline.clips.len(), 3, "title became a clip");
        assert!(titled.timeline.clips.iter().any(|clip| clip.kind.contains("text") || clip.text.is_some()));

        let reframed = client.set_video(640, 360, 24, 1).await.expect("set project frame and rate");
        assert_eq!(reframed.project.width, 640);
        assert_eq!(reframed.project.height, 360);
        assert!((reframed.project.fps - 24.0).abs() < 0.01);

        let output = client.project_path().join("smoke.mp4");
        let started = client.export_start(&output).await.expect("start export");
        assert!(!started.job.is_empty());
        let mut final_status = None;
        for _ in 0..80 {
            let status = client.export_status(&started.job).await.expect("export status");
            if !status.running() {
                final_status = Some(status);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        let final_status = final_status.expect("export finished within 20 seconds");
        assert_eq!(final_status.state, "done", "export failed: {:?}", final_status.error);
        assert!(output.is_file(), "export wrote its mp4");
        assert!(std::fs::metadata(&output).unwrap().len() > 1000, "export is a real media file");
    }
}
