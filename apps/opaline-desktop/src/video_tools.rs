//! Agent-facing video tools over the SAME Concat backend the editor uses.
//!
//! These are deliberately a small façade, not a re-mount of Concat's whole
//! MCP surface: the full upstream surface is dozens of tools and a large
//! prompt tax. `video_apply_edit` keeps the advanced edit algebra available
//! while the common operations get ergonomic wrappers.

use crate::concat_client::{ConcatBackendPool, ConcatClient, TimelineSummary};
use crate::video_editor::{VideoEvent, VideoEditorState};
use opaline_tools::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput};
use opaline_tools::framework::SHELL_CAP;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Arc;

#[derive(Clone)]
pub struct VideoToolBridge {
    root: PathBuf,
    pool: ConcatBackendPool,
    events: Sender<VideoEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl VideoToolBridge {
    pub fn new(root: PathBuf, editor: &VideoEditorState, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { root, pool: editor.backend_pool.clone(), events: editor.tx.clone(), wake }
    }

    async fn client(&self) -> Result<ConcatClient, String> {
        self.pool
            .open(&self.root)
            .await
            .map(|(client, _)| client)
            .map_err(|e| format!("Concat backend unavailable: {e:#}"))
    }

    fn notify_edit(&self, summary: TimelineSummary) {
        let _ = self.events.send(VideoEvent::ExternalEdit { root: self.root.clone(), summary });
        (self.wake)();
    }

    fn notify_save(&self, result: Result<(), String>) {
        let _ = self.events.send(VideoEvent::ExternalSaved { root: self.root.clone(), result });
        (self.wake)();
    }
}

/// The video-studio half of the system prompt. It teaches the agent the
/// tool façade and, just as importantly, what NOT to edit: Concat's hidden
/// project folder is engine state, not a document format for hand-editing.
pub fn concat_agent_prompt() -> String {
    "You are the video editor of an opaline video project. The project is edited through the \
video_* tools, which share ONE live Concat engine session with the user's native editor — never \
spawn Concat yourself and never edit files under `.concat/` by hand. The user sees your committed \
edits in the same timeline immediately.

## Model
- Times are SECONDS (f64), not frames. Tracks are lanes; `video_read` returns media, tracks, \
clips, canUndo/canRedo, and the created id of the last creating operation.
- Media must be in the bin before placement: `video_probe_media` when unsure, then \
`video_import_media`, then `video_add_clips` or `video_apply_edit`.
- `video_apply_edit` is the full editing algebra. Prefer one atomic `batch` command when several \
operations are one creative change. Use exact ids returned by `video_read`; never invent ids.
- Titles are text clips: use `video_add_title` for the common case, or `addTextClip` through \
`video_apply_edit` when styling matters. Frame size/rate changes go through `video_set_format`.
- Concat edits are undoable but live in memory until `video_save`. Save after a completed editing \
step, not after every micro-op inside one batch.

## Workflow
1. `video_read` first; inspect existing tracks/clips instead of assuming an empty project.
2. Import only real files present in the workspace or explicitly provided by the user.
3. Edit, then verify visually with `video_preview` at representative times. A timeline that looks \
correct in JSON can still be visually wrong.
4. Use `video_undo` only when the user asks to undo or your own immediately preceding edit was \
wrong; it walks global project history, including editor actions.
5. Export only when asked or when the deliverable explicitly requires a rendered file. \
`video_export` writes MP4 inside the workspace and refuses overwrite unless overwrite=true.

If a legacy `timeline.json` exists, it is the old ffmpeg-studio format: read it as reference if \
useful, but do not treat it as the live project. Recreate the edit through the video_* tools."
        .into()
}

pub fn video_tools(bridge: VideoToolBridge) -> Vec<Arc<dyn Tool>> {
    use VideoToolKind::*;
    [Read, ProbeMedia, ImportMedia, ApplyEdit, AddClips, AddTitle, SetFormat, Undo, Redo, Save, Preview, Export]
        .into_iter()
        .map(|kind| Arc::new(VideoTool { bridge: bridge.clone(), kind }) as Arc<dyn Tool>)
        .collect()
}

#[derive(Clone, Copy)]
enum VideoToolKind {
    Read,
    ProbeMedia,
    ImportMedia,
    ApplyEdit,
    AddClips,
    AddTitle,
    SetFormat,
    Undo,
    Redo,
    Save,
    Preview,
    Export,
}

struct VideoTool {
    bridge: VideoToolBridge,
    kind: VideoToolKind,
}

fn summary_output(summary: &TimelineSummary, source: &str, ctx: &mut ToolContext) -> ToolOutput {
    let text = serde_json::to_string_pretty(summary).unwrap_or_else(|_| "{}".into());
    cap_output(text, SHELL_CAP, source, ctx, false)
}

fn json_output(value: Value, source: &str, ctx: &mut ToolContext) -> ToolOutput {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into());
    cap_output(text, SHELL_CAP, source, ctx, false)
}

fn required_string<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolOutput> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| error_output(format!("missing required argument: {key}")))
}

fn resolve_input_path(args: &Value, key: &str, ctx: &ToolContext) -> Result<PathBuf, ToolOutput> {
    let path = required_string(args, key)?;
    Ok(ctx.resolve(path))
}

fn output_inside_workspace(args: &Value, key: &str, ctx: &ToolContext) -> Result<PathBuf, ToolOutput> {
    let path = required_string(args, key)?;
    if ctx.escapes_workspace(path) {
        return Err(error_output(format!(
            "export denied: '{path}' escapes the workspace — agent writes stay inside the workspace root"
        )));
    }
    Ok(ctx.resolve(path))
}


/// Interrupting the agent's wait must not leave an invisible render burning
/// the machine inside the shared backend. The guard cancels only while the
/// job is genuinely unfinished; a completed job makes Concat's cancel a
/// harmless not-found, but disarming keeps the normal path clean.
struct CancelExportOnDrop {
    client: ConcatClient,
    job: String,
    active: bool,
}

impl CancelExportOnDrop {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CancelExportOnDrop {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let client = self.client.clone();
            let job = self.job.clone();
            runtime.spawn(async move {
                let _ = client.export_cancel(&job).await;
            });
        }
    }
}

#[async_trait::async_trait]
impl Tool for VideoTool {
    fn name(&self) -> &str {
        match self.kind {
            VideoToolKind::Read => "video_read",
            VideoToolKind::ProbeMedia => "video_probe_media",
            VideoToolKind::ImportMedia => "video_import_media",
            VideoToolKind::ApplyEdit => "video_apply_edit",
            VideoToolKind::AddClips => "video_add_clips",
            VideoToolKind::AddTitle => "video_add_title",
            VideoToolKind::SetFormat => "video_set_format",
            VideoToolKind::Undo => "video_undo",
            VideoToolKind::Redo => "video_redo",
            VideoToolKind::Save => "video_save",
            VideoToolKind::Preview => "video_preview",
            VideoToolKind::Export => "video_export",
        }
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        let description = match self.kind {
            VideoToolKind::Read => "Read the video project's full timeline/media summary as JSON. Times are seconds; tracks are top-to-bottom display order.",
            VideoToolKind::ProbeMedia => "Probe a media file with Concat before importing it. Path may be workspace-relative or absolute.",
            VideoToolKind::ImportMedia => "Import a video/audio/image file into the video project's media bin. Returns the updated project summary; the new media id is createdId.",
            VideoToolKind::ApplyEdit => "Apply one Concat edit command as one undoable step. `command` is an object tagged by `op`; use `{\"op\":\"batch\",\"commands\":[...]}` for an atomic multi-command edit. Common ops: addClipAtFirstFree {mediaId,start}; addClipsInSequence {mediaIds,start,trackId?}; moveClips {moves:[{clipId,start,trackId}]}; trimClip {clipId,edge:'start'|'end',delta,ripple?}; splitClips {clipIds,time}; duplicateClips {clipIds}; removeClips {clipIds,ripple?}; updateClip {clipId,patch}; addTextClip {start,duration,above,style:{content}}; addTrack {}. Returns the updated project summary.",
            VideoToolKind::AddClips => "Place media-bin items end to end on the timeline in one undoable step. Import media first and pass the media ids from the summary.",
            VideoToolKind::AddTitle => "Add a text title at a timeline position. Defaults: start 0, duration 4 seconds, on a lane above the picture.",
            VideoToolKind::SetFormat => "Set the timeline frame size and rate as one undoable edit. Use exact rational rates: rateNum/rateDen, e.g. 30000/1001 for 29.97 fps.",
            VideoToolKind::Undo => "Undo the latest video edit in Concat's history.",
            VideoToolKind::Redo => "Redo the latest undone video edit in Concat's history.",
            VideoToolKind::Save => "Save the video project. Concat edits live in memory until this tool or the editor's Save control runs.",
            VideoToolKind::Preview => "Render the video timeline at a time and return the frame as an image you can see. Use this to verify visual edits.",
            VideoToolKind::Export => "Render the timeline to an MP4 inside the workspace and wait for completion. Fails rather than overwriting unless overwrite is true.",
        };
        let parameters = match self.kind {
            VideoToolKind::Read | VideoToolKind::Undo | VideoToolKind::Redo | VideoToolKind::Save => json!({"type": "object", "properties": {}}),
            VideoToolKind::ProbeMedia | VideoToolKind::ImportMedia => json!({
                "type": "object",
                "properties": {"file": {"type": "string", "description": "Media path, workspace-relative or absolute"}},
                "required": ["file"]
            }),
            VideoToolKind::ApplyEdit => json!({
                "type": "object",
                "properties": {"command": {"type": "object", "description": "Concat edit command tagged by op"}},
                "required": ["command"]
            }),
            VideoToolKind::AddClips => json!({
                "type": "object",
                "properties": {
                    "mediaIds": {"type": "array", "items": {"type": "string"}, "minItems": 1},
                    "start": {"type": "number", "default": 0},
                    "trackId": {"type": "string", "description": "Optional target track id from video_read"}
                },
                "required": ["mediaIds"]
            }),
            VideoToolKind::AddTitle => json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "start": {"type": "number", "default": 0},
                    "duration": {"type": "number", "default": 4},
                    "offsetY": {"type": "number", "description": "Vertical offset as a fraction of frame height; positive is down"}
                },
                "required": ["text"]
            }),
            VideoToolKind::SetFormat => json!({
                "type": "object",
                "properties": {
                    "width": {"type": "integer", "minimum": 2},
                    "height": {"type": "integer", "minimum": 2},
                    "rateNum": {"type": "integer", "default": 30},
                    "rateDen": {"type": "integer", "default": 1}
                },
                "required": ["width", "height"]
            }),
            VideoToolKind::Preview => json!({
                "type": "object",
                "properties": {
                    "time": {"type": "number", "default": 0},
                    "maxWidth": {"type": "integer", "default": 960},
                    "maxHeight": {"type": "integer", "default": 540}
                }
            }),
            VideoToolKind::Export => json!({
                "type": "object",
                "properties": {
                    "output": {"type": "string", "description": "MP4 path inside the workspace"},
                    "timeoutSeconds": {"type": "number", "default": 300},
                    "overwrite": {"type": "boolean", "default": false}
                },
                "required": ["output"]
            }),
        };
        opaline_providers::ToolSpec { name: self.name().into(), description: description.into(), parameters }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        match self.kind {
            VideoToolKind::Read | VideoToolKind::ProbeMedia | VideoToolKind::Preview => RiskClass::Read,
            _ => RiskClass::Write,
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let client = match self.bridge.client().await {
            Ok(client) => client,
            Err(error) => return Ok(error_output(error)),
        };
        match self.kind {
            VideoToolKind::Read => match client.timeline().await {
                Ok(summary) => Ok(summary_output(&summary, self.name(), ctx)),
                Err(e) => Ok(error_output(format!("timeline read failed: {e:#}"))),
            },
            VideoToolKind::ProbeMedia => {
                let file = match resolve_input_path(&args, "file", ctx) {
                    Ok(path) => path,
                    Err(out) => return Ok(out),
                };
                match client.probe_media(&file).await {
                    Ok(info) => Ok(json_output(info, self.name(), ctx)),
                    Err(e) => Ok(error_output(format!("media probe failed for {}: {e:#}", file.display()))),
                }
            }
            VideoToolKind::ImportMedia => {
                let file = match resolve_input_path(&args, "file", ctx) {
                    Ok(path) => path,
                    Err(out) => return Ok(out),
                };
                match client.import_media(&file).await {
                    Ok((summary, media)) => {
                        self.bridge.notify_edit(summary.clone());
                        Ok(json_output(json!({"media": media, "createdId": summary.created_id, "summary": summary}), self.name(), ctx))
                    }
                    Err(e) => Ok(error_output(format!("media import failed for {}: {e:#}", file.display()))),
                }
            }
            VideoToolKind::ApplyEdit => {
                let Some(command) = args.get("command").filter(|v| v.is_object()).cloned() else {
                    return Ok(error_output("missing required object argument: command"));
                };
                match client.edit(command).await {
                    Ok(summary) => {
                        self.bridge.notify_edit(summary.clone());
                        Ok(summary_output(&summary, self.name(), ctx))
                    }
                    Err(e) => Ok(error_output(format!("edit refused: {e:#}"))),
                }
            }
            VideoToolKind::AddClips => {
                let media_ids = args
                    .get("mediaIds")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>())
                    .unwrap_or_default();
                if media_ids.is_empty() {
                    return Ok(error_output("missing required non-empty array argument: mediaIds"));
                }
                let start = args.get("start").and_then(Value::as_f64).unwrap_or(0.0);
                let mut command = json!({"op": "addClipsInSequence", "mediaIds": media_ids, "start": start});
                if let Some(track) = args.get("trackId").and_then(Value::as_str) {
                    command["trackId"] = json!(track);
                }
                match client.edit(command).await {
                    Ok(summary) => {
                        self.bridge.notify_edit(summary.clone());
                        Ok(summary_output(&summary, self.name(), ctx))
                    }
                    Err(e) => Ok(error_output(format!("add clips refused: {e:#}"))),
                }
            }
            VideoToolKind::AddTitle => {
                let text = match required_string(&args, "text") {
                    Ok(text) if !text.trim().is_empty() => text,
                    _ => return Ok(error_output("missing required non-empty argument: text")),
                };
                let start = args.get("start").and_then(Value::as_f64).unwrap_or(0.0);
                let duration = args.get("duration").and_then(Value::as_f64).unwrap_or(4.0);
                let mut command = json!({
                    "op": "addTextClip",
                    "start": start,
                    "duration": duration,
                    "above": true,
                    "style": {"content": text}
                });
                if let Some(offset) = args.get("offsetY").and_then(Value::as_f64) {
                    command["offsetY"] = json!(offset);
                }
                match client.edit(command).await {
                    Ok(summary) => {
                        self.bridge.notify_edit(summary.clone());
                        Ok(summary_output(&summary, self.name(), ctx))
                    }
                    Err(e) => Ok(error_output(format!("add title refused: {e:#}"))),
                }
            }
            VideoToolKind::SetFormat => {
                let width = args.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
                let height = args.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
                let rate_num = args.get("rateNum").and_then(Value::as_i64).unwrap_or(30);
                let rate_den = args.get("rateDen").and_then(Value::as_i64).unwrap_or(1);
                if width < 2 || height < 2 || rate_num <= 0 || rate_den <= 0 {
                    return Ok(error_output("video_set_format requires width/height >= 2 and positive rateNum/rateDen"));
                }
                match client.set_video(width, height, rate_num, rate_den).await {
                    Ok(summary) => {
                        self.bridge.notify_edit(summary.clone());
                        Ok(summary_output(&summary, self.name(), ctx))
                    }
                    Err(e) => Ok(error_output(format!("set format refused: {e:#}"))),
                }
            }
            VideoToolKind::Undo | VideoToolKind::Redo => {
                let result = if matches!(self.kind, VideoToolKind::Undo) { client.undo().await } else { client.redo().await };
                match result {
                    Ok(summary) => {
                        self.bridge.notify_edit(summary.clone());
                        Ok(summary_output(&summary, self.name(), ctx))
                    }
                    Err(e) => Ok(error_output(format!("{} failed: {e:#}", self.name()))),
                }
            }
            VideoToolKind::Save => match client.save().await {
                Ok(()) => {
                    self.bridge.notify_save(Ok(()));
                    Ok(ToolOutput { content: "video project saved".into(), evidence: None, is_error: false, images: Vec::new() })
                }
                Err(e) => {
                    let message = format!("save failed: {e:#}");
                    self.bridge.notify_save(Err(message.clone()));
                    Ok(error_output(message))
                }
            },
            VideoToolKind::Preview => {
                let time = args.get("time").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
                let max_width = args.get("maxWidth").and_then(Value::as_u64).unwrap_or(960).clamp(16, 3840) as u32;
                let max_height = args.get("maxHeight").and_then(Value::as_u64).unwrap_or(540).clamp(16, 2160) as u32;
                match client.preview_wire(time, max_width, max_height).await {
                    Ok(result) if !result.is_error => Ok(ToolOutput {
                        content: result.text,
                        evidence: None,
                        is_error: false,
                        images: result.images,
                    }),
                    Ok(result) => Ok(error_output(result.text)),
                    Err(e) => Ok(error_output(format!("preview render failed: {e:#}"))),
                }
            }
            VideoToolKind::Export => {
                let mut output = match output_inside_workspace(&args, "output", ctx) {
                    Ok(path) => path,
                    Err(out) => return Ok(out),
                };
                match output.extension().and_then(|e| e.to_str()) {
                    None => {
                        output.set_extension("mp4");
                    }
                    Some(ext) if !ext.eq_ignore_ascii_case("mp4") => {
                        return Ok(error_output(format!("video_export writes MP4; {} has extension .{ext}", output.display())));
                    }
                    _ => {}
                }
                let overwrite = args.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
                if output.exists() && !overwrite {
                    return Ok(error_output(format!("{} already exists — pass overwrite=true to replace it", output.display())));
                }
                if let Some(parent) = output.parent() {
                    if let Err(e) = tokio::fs::create_dir_all(parent).await {
                        return Ok(error_output(format!("cannot create export directory {}: {e}", parent.display())));
                    }
                }
                let timeout = args.get("timeoutSeconds").and_then(Value::as_f64).unwrap_or(300.0).clamp(1.0, 3600.0);
                let started = match client.export_start(&output).await {
                    Ok(started) => started,
                    Err(e) => return Ok(error_output(format!("export start failed: {e:#}"))),
                };
                let mut cancel_on_drop = CancelExportOnDrop { client: client.clone(), job: started.job.clone(), active: true };
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout);
                loop {
                    let status = match client.export_status(&started.job).await {
                        Ok(status) => status,
                        Err(e) => return Ok(error_output(format!("export status failed: {e:#}"))),
                    };
                    if !status.running() {
                        cancel_on_drop.disarm();
                        return if status.state == "done" {
                            Ok(ToolOutput {
                                content: format!(
                                    "exported {} ({} bytes{}{})",
                                    output.display(),
                                    std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0),
                                    status.width.map(|w| format!(", {} px wide", w)).unwrap_or_default(),
                                    status.height.map(|h| format!(", {} px high", h)).unwrap_or_default(),
                                ),
                                evidence: None,
                                is_error: false,
                                images: Vec::new(),
                            })
                        } else {
                            Ok(error_output(format!(
                                "export ended as {}: {}",
                                status.state,
                                status.error_message().unwrap_or_else(|| "no engine error message".into())
                            )))
                        };
                    }
                    if std::time::Instant::now() >= deadline {
                        let _ = client.export_cancel(&started.job).await;
                        cancel_on_drop.disarm();
                        return Ok(error_output(format!("export timed out after {timeout:.0}s and was cancelled")));
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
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
            session_id: "video-tool-test".into(),
            turn_seq: 0,
            evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
            derived_from_untrusted: false,
            process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
        }
    }

    fn tool_by_name(tools: &[Arc<dyn Tool>], name: &str) -> Arc<dyn Tool> {
        tools.iter().find(|tool| tool.name() == name).cloned().expect(name)
    }

    #[test]
    fn façade_specs_are_small_and_carry_the_concat_workflow() {
        let prompt = concat_agent_prompt();
        assert!(prompt.contains("video_read"));
        assert!(prompt.contains("ONE live Concat engine session"));
        assert!(prompt.contains("timeline.json"));
        let editor = VideoEditorState::default();
        let bridge = VideoToolBridge::new(PathBuf::from("w"), &editor, Arc::new(|| {}));
        let tools = video_tools(bridge);
        assert_eq!(tools.len(), 12, "the façade stays deliberately small");
        assert!(tools.iter().any(|tool| tool.name() == "video_apply_edit"));
        assert!(tools.iter().all(|tool| tool.spec().description.len() < 1200));
    }

    #[tokio::test]
    async fn live_video_tools_edit_preview_save_and_export_through_the_shared_pool() {
        if opaline_video::concat::resolve_concat().is_none() {
            eprintln!("Concat not installed; live video tool smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("red.png");
        image::RgbaImage::from_pixel(64, 36, image::Rgba([220, 24, 24, 255])).save(&png).unwrap();
        let editor = VideoEditorState::default();
        let bridge = VideoToolBridge::new(dir.path().to_path_buf(), &editor, Arc::new(|| {}));
        let tools = video_tools(bridge);
        let mut ctx = tool_context(dir.path());

        let probe = tool_by_name(&tools, "video_probe_media")
            .execute(json!({"file": "red.png"}), &mut ctx)
            .await
            .unwrap();
        assert!(!probe.is_error, "{}", probe.content);

        let import = tool_by_name(&tools, "video_import_media")
            .execute(json!({"file": "red.png"}), &mut ctx)
            .await
            .unwrap();
        assert!(!import.is_error, "{}", import.content);
        let imported: Value = serde_json::from_str(&import.content).expect("import json");
        let media_id = imported["media"]["id"].as_str().expect("media id").to_string();

        let add = tool_by_name(&tools, "video_add_clips")
            .execute(json!({"mediaIds": [media_id], "start": 0.0}), &mut ctx)
            .await
            .unwrap();
        assert!(!add.is_error, "{}", add.content);
        let summary: Value = serde_json::from_str(&add.content).expect("summary json");
        assert_eq!(summary["timeline"]["clips"].as_array().unwrap().len(), 1);

        let apply = tool_by_name(&tools, "video_apply_edit")
            .execute(json!({"command": {"op": "addTextClip", "start": 0.2, "duration": 2.0, "above": true, "style": {"content": "Tool title"}}}), &mut ctx)
            .await
            .unwrap();
        assert!(!apply.is_error, "{}", apply.content);
        let summary: Value = serde_json::from_str(&apply.content).expect("edit summary json");
        assert_eq!(summary["timeline"]["clips"].as_array().unwrap().len(), 2);

        let format = tool_by_name(&tools, "video_set_format")
            .execute(json!({"width": 640, "height": 360, "rateNum": 24, "rateDen": 1}), &mut ctx)
            .await
            .unwrap();
        assert!(!format.is_error, "{}", format.content);
        let summary: Value = serde_json::from_str(&format.content).expect("format summary json");
        assert_eq!(summary["project"]["width"], 640);

        let preview = tool_by_name(&tools, "video_preview")
            .execute(json!({"time": 0.5, "maxWidth": 160, "maxHeight": 90}), &mut ctx)
            .await
            .unwrap();
        assert!(!preview.is_error, "{}", preview.content);
        assert!(!preview.images.is_empty(), "preview carries a visible image");

        let save = tool_by_name(&tools, "video_save").execute(json!({}), &mut ctx).await.unwrap();
        assert!(!save.is_error, "{}", save.content);

        let export = tool_by_name(&tools, "video_export")
            .execute(json!({"output": "out/tool-smoke.mp4", "timeoutSeconds": 20}), &mut ctx)
            .await
            .unwrap();
        assert!(!export.is_error, "{}", export.content);
        assert!(dir.path().join("out/tool-smoke.mp4").is_file());

        let events: Vec<VideoEvent> = editor.rx.try_iter().collect();
        assert!(events.iter().any(|event| matches!(event, VideoEvent::ExternalEdit { .. })), "agent edits notify the editor surface without impersonating a UI edit completion");
        assert!(events.iter().any(|event| matches!(event, VideoEvent::ExternalSaved { .. })), "agent saves notify the editor surface without impersonating a UI save completion");
    }
}
