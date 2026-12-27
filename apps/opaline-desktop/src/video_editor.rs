//! The video editor mode — opaline's native cutting surface over Concat.
//!
//! The UI is cpui through and through. Concat stays outside the window as
//! the engine process (`concat --mcp headless`); no Slint/GPUI/wgpu surface
//! is embedded, the same process-boundary discipline as RSCode beside the
//! IDE mode.

use crate::app::OpalineApp;
use crate::concat_client::{ConcatBackendPool, ConcatClient, ExportStarted, ExportStatus, PreviewFrame, TimelineSummary};
use crate::shell::Intents;
use crate::theme::tokens;
use crate::widgets::{self, section_label};
use cpui::{Font, IconName, Key, Rect, Ui};
use opaline_studio::project::{ProjectKind, StudioProject};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};

/// Per-workspace editor state. The backend is deliberately process-owned
/// here, not rebuilt per operation: Concat startup is hundreds of ms and
/// a project lock admits exactly one writer.
pub struct VideoEditorState {
    pub projects: HashMap<PathBuf, VideoProjectState>,
    pub backend_pool: ConcatBackendPool,
    pub tx: Sender<VideoEvent>,
    pub rx: Receiver<VideoEvent>,
}

impl Default for VideoEditorState {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self { projects: HashMap::new(), backend_pool: ConcatBackendPool::default(), tx, rx }
    }
}

#[derive(Clone, Default)]
pub struct VideoProjectState {
    pub backend: BackendStatus,
    pub error: Option<String>,
    pub client: Option<ConcatClient>,
    pub summary: Option<TimelineSummary>,
    pub playhead: f64,
    pub revision: u64,
    pub preview: Option<cpui::Bitmap>,
    pub preview_inflight: bool,
    pub preview_error: Option<String>,
    pub save_inflight: bool,
    pub edit_inflight: bool,
    pub dirty: bool,
    pub selected_clip: Option<String>,
    pub drag: Option<TimelineDrag>,
    pub title_input: String,
    pub export: ExportState,
    pub legacy_timeline: bool,
    pub project: Option<StudioProject>,
    pub project_probe_done: bool,
}

#[derive(Clone, Default)]
pub struct ExportState {
    pub job: Option<String>,
    pub output: Option<PathBuf>,
    pub engine_output: Option<PathBuf>,
    pub status: Option<ExportStatus>,
    pub running: bool,
    pub error: Option<String>,
    pub copy_note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineDragMode {
    Move,
    TrimStart,
    TrimEnd,
}

#[derive(Clone, Debug)]
pub struct TimelineDrag {
    pub clip_id: String,
    pub track_id: String,
    pub mode: TimelineDragMode,
    pub grab_offset: f64,
    pub start: f64,
    pub end: f64,
    pub current: f64,
    pub moved: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackendStatus {
    #[default]
    Idle,
    Starting,
    Ready,
    Error,
}

pub enum VideoEvent {
    BackendOpened { root: PathBuf, result: Result<(ConcatClient, TimelineSummary), String> },
    Preview { root: PathBuf, revision: u64, result: Result<PreviewFrame, String> },
    Timeline { root: PathBuf, result: Result<TimelineSummary, String> },
    Edit { root: PathBuf, result: Result<TimelineSummary, String> },
    Saved { root: PathBuf, result: Result<(), String> },
    ExternalEdit { root: PathBuf, summary: TimelineSummary },
    ExternalSaved { root: PathBuf, result: Result<(), String> },
    ExportStarted { root: PathBuf, result: Result<ExportStarted, String> },
    ExportProgress { root: PathBuf, status: ExportStatus, copy: Option<Result<(), String>> },
    ExportCancelled { root: PathBuf, result: Result<(), String> },
    ExportFailed { root: PathBuf, error: String },
}

enum SummaryJob {
    Edit(serde_json::Value),
    Undo,
    Redo,
}

#[derive(Default)]
struct VideoUiIntents {
    seek: Option<f64>,
    begin_drag: Option<TimelineDrag>,
    update_drag: Option<f64>,
    finish_drag: bool,
    select_clip: Option<Option<String>>,
    undo: bool,
    redo: bool,
    save: bool,
    refresh: bool,
    retry_backend: bool,
    import_media: bool,
    add_media_to_timeline: Option<String>,
    add_title: Option<String>,
    split_clip: bool,
    duplicate_clip: bool,
    delete_clip: bool,
    export: bool,
    cancel_export: bool,
    set_format: Option<(u32, u32, i64, i64)>,
}

impl OpalineApp {
    pub(crate) fn video_state(&self, root: &Path) -> Option<&VideoProjectState> {
        self.video_editor.projects.get(root)
    }

    pub(crate) fn ensure_video_backend(&mut self, root: &Path) {
        let state = self.video_editor.projects.entry(root.to_path_buf()).or_default();
        if !matches!(state.backend, BackendStatus::Idle) {
            return;
        }
        let Some(wiring) = self.wiring.as_ref() else { return };
        state.backend = BackendStatus::Starting;
        state.error = None;
        state.legacy_timeline = root.join("timeline.json").is_file();
        let root = root.to_path_buf();
        let tx = self.video_editor.tx.clone();
        let pool = self.video_editor.backend_pool.clone();
        let wake = wiring.wake.clone();
        wiring.tokio.spawn(async move {
            let result = pool.open(&root).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(VideoEvent::BackendOpened { root, result });
            wake();
        });
    }

    pub(crate) fn retry_video_backend(&mut self, root: &Path) {
        if let Some(state) = self.video_editor.projects.get_mut(root) {
            if matches!(state.backend, BackendStatus::Error | BackendStatus::Idle) {
                state.backend = BackendStatus::Idle;
                state.client = None;
                state.error = None;
            }
        }
        self.ensure_video_backend(root);
    }

    pub(crate) fn request_video_preview(&mut self, root: &Path) {
        let Some(state) = self.video_editor.projects.get_mut(root) else { return };
        if state.preview_inflight || state.backend != BackendStatus::Ready {
            return;
        }
        let Some(client) = state.client.clone() else { return };
        let time = state.playhead.max(0.0);
        let revision = state.revision;
        state.preview_inflight = true;
        state.preview_error = None;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.video_editor.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            // Preview is capped, never project-resolution: the editor needs
            // a responsive surface, while export remains the full-quality job.
            let result = client.preview(time, 960, 540).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(VideoEvent::Preview { root, revision, result });
            wake();
        });
    }

    pub(crate) fn refresh_video_timeline(&mut self, root: &Path) {
        let Some(state) = self.video_editor.projects.get(root) else { return };
        let Some(client) = state.client.clone() else { return };
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.video_editor.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let result = client.timeline().await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(VideoEvent::Timeline { root, result });
            wake();
        });
    }

    pub(crate) fn perform_video_edit(&mut self, root: &Path, command: serde_json::Value) {
        self.spawn_summary_job(root, SummaryJob::Edit(command));
    }

    pub(crate) fn undo_video_edit(&mut self, root: &Path) {
        self.spawn_summary_job(root, SummaryJob::Undo);
    }

    pub(crate) fn redo_video_edit(&mut self, root: &Path) {
        self.spawn_summary_job(root, SummaryJob::Redo);
    }

    fn spawn_summary_job(&mut self, root: &Path, job: SummaryJob) {
        let Some(state) = self.video_editor.projects.get_mut(root) else { return };
        if state.edit_inflight || state.backend != BackendStatus::Ready {
            return;
        }
        let Some(client) = state.client.clone() else { return };
        state.edit_inflight = true;
        state.error = None;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.video_editor.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let result = match job {
                SummaryJob::Edit(command) => client.edit(command).await,
                SummaryJob::Undo => client.undo().await,
                SummaryJob::Redo => client.redo().await,
            }
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(VideoEvent::Edit { root, result });
            wake();
        });
    }

    pub(crate) fn save_video_project(&mut self, root: &Path) {
        let Some(state) = self.video_editor.projects.get_mut(root) else { return };
        if state.save_inflight || state.edit_inflight || state.backend != BackendStatus::Ready {
            return;
        }
        let Some(client) = state.client.clone() else { return };
        state.save_inflight = true;
        state.error = None;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.video_editor.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let result = client.save().await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(VideoEvent::Saved { root, result });
            wake();
        });
    }

    pub(crate) fn import_video_files(&mut self, root: &Path, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let Some(state) = self.video_editor.projects.get_mut(root) else { return };
        if state.edit_inflight || state.backend != BackendStatus::Ready {
            return;
        }
        let Some(client) = state.client.clone() else { return };
        state.edit_inflight = true;
        state.error = None;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.video_editor.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let mut last = None;
            let mut error = None;
            for path in &paths {
                match client.import_media(path).await {
                    Ok((summary, _)) => last = Some(summary),
                    Err(e) => {
                        error = Some(format!("{}: {e:#}", path.display()));
                        break;
                    }
                }
            }
            let result = match (last, error) {
                (Some(summary), None) => Ok(summary),
                (_, Some(error)) => Err(error),
                (None, None) => Err("ничего не импортировано".to_string()),
            };
            let _ = tx.send(VideoEvent::Edit { root, result });
            wake();
        });
    }

    pub(crate) fn start_video_export(&mut self, root: &Path, requested_output: PathBuf) {
        let Some(state) = self.video_editor.projects.get_mut(root) else { return };
        if state.export.running || state.edit_inflight || state.backend != BackendStatus::Ready {
            return;
        }
        let Some(client) = state.client.clone() else { return };
        let mut requested_output = requested_output;
        if requested_output.extension().is_none() {
            requested_output.set_extension("mp4");
        }
        let file_name = requested_output.file_name().map(|s| s.to_owned()).unwrap_or_else(|| "export.mp4".into());
        let inside_workspace = requested_output.starts_with(root);
        let engine_output = if inside_workspace {
            requested_output.clone()
        } else {
            root.join(".concat").join("exports").join(file_name)
        };
        if let Some(parent) = engine_output.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        state.export = ExportState {
            output: Some(requested_output.clone()),
            engine_output: Some(engine_output.clone()),
            running: true,
            ..Default::default()
        };
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.video_editor.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let started = client.export_start(&engine_output).await.map_err(|e| format!("{e:#}"));
            let job = match started {
                Ok(started) => {
                    let job = started.job.clone();
                    let _ = tx.send(VideoEvent::ExportStarted { root: root.clone(), result: Ok(started) });
                    wake();
                    job
                }
                Err(error) => {
                    let _ = tx.send(VideoEvent::ExportStarted { root, result: Err(error) });
                    wake();
                    return;
                }
            };
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let status = match client.export_status(&job).await {
                    Ok(status) => status,
                    Err(error) => {
                        let _ = tx.send(VideoEvent::ExportFailed { root, error: format!("{error:#}") });
                        wake();
                        return;
                    }
                };
                if status.running() {
                    let _ = tx.send(VideoEvent::ExportProgress { root: root.clone(), status, copy: None });
                    wake();
                    continue;
                }
                let copy = if status.state == "done" && engine_output != requested_output {
                    let result = async {
                        if let Some(parent) = requested_output.parent() {
                            tokio::fs::create_dir_all(parent).await?;
                        }
                        tokio::fs::copy(&engine_output, &requested_output).await?;
                        Ok::<(), std::io::Error>(())
                    }
                    .await
                    .map_err(|e| format!("копирование в {}: {e}", requested_output.display()));
                    Some(result)
                } else {
                    None
                };
                let _ = tx.send(VideoEvent::ExportProgress { root, status, copy });
                wake();
                break;
            }
        });
    }

    pub(crate) fn cancel_video_export(&mut self, root: &Path) {
        let Some(state) = self.video_editor.projects.get(root) else { return };
        let Some(client) = state.client.clone() else { return };
        let Some(job) = state.export.job.clone() else { return };
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.video_editor.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let result = client.export_cancel(&job).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(VideoEvent::ExportCancelled { root, result });
            wake();
        });
    }

    pub(crate) fn set_video_format(&mut self, root: &Path, width: u32, height: u32, rate_num: i64, rate_den: i64) {
        let Some(state) = self.video_editor.projects.get_mut(root) else { return };
        if state.edit_inflight || state.backend != BackendStatus::Ready {
            return;
        }
        let Some(client) = state.client.clone() else { return };
        state.edit_inflight = true;
        state.error = None;
        let Some(wiring) = self.wiring.as_ref() else { return };
        let tx = self.video_editor.tx.clone();
        let wake = wiring.wake.clone();
        let root = root.to_path_buf();
        wiring.tokio.spawn(async move {
            let result = client.set_video(width, height, rate_num, rate_den).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(VideoEvent::Edit { root, result });
            wake();
        });
    }

    pub(crate) fn seek_video(&mut self, root: &Path, time: f64) {
        let duration = self
            .video_editor
            .projects
            .get(root)
            .and_then(|s| s.summary.as_ref())
            .map(|s| s.timeline.duration.max(0.0));
        if let Some(state) = self.video_editor.projects.get_mut(root) {
            let next = time.max(0.0);
            let next = duration.map(|d| next.min(d)).unwrap_or(next);
            if (state.playhead - next).abs() < 0.001 {
                return;
            }
            state.playhead = next;
            state.revision = state.revision.saturating_add(1);
        }
        self.request_video_preview(root);
    }

    pub(crate) fn select_video_clip(&mut self, root: &Path, clip: Option<String>) {
        if let Some(state) = self.video_editor.projects.get_mut(root) {
            state.selected_clip = clip;
        }
    }

    pub(crate) fn poll_video(&mut self) -> bool {
        let events: Vec<VideoEvent> = self.video_editor.rx.try_iter().collect();
        if events.is_empty() {
            return false;
        }
        for event in events {
            match event {
                VideoEvent::BackendOpened { root, result } => {
                    let state = self.video_editor.projects.entry(root.clone()).or_default();
                    match result {
                        Ok((client, summary)) => {
                            state.client = Some(client);
                            state.backend = BackendStatus::Ready;
                            state.error = None;
                            adopt_summary(state, summary);
                        }
                        Err(error) => {
                            state.client = None;
                            state.backend = BackendStatus::Error;
                            state.error = Some(error);
                        }
                    }
                    if self.video_editor.projects.get(&root).map(|s| s.backend) == Some(BackendStatus::Ready) {
                        self.request_video_preview(&root);
                    }
                }
                VideoEvent::Preview { root, revision, result } => {
                    let mut stale = false;
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        state.preview_inflight = false;
                        stale = state.revision != revision;
                        if !stale {
                            match result {
                                Ok(frame) => {
                                    state.preview = cpui::Bitmap::from_rgba(frame.width, frame.height, frame.rgba);
                                    state.preview_error = None;
                                }
                                Err(error) => state.preview_error = Some(error),
                            }
                        }
                    }
                    if stale {
                        self.request_video_preview(&root);
                    }
                }
                VideoEvent::Timeline { root, result } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        match result {
                            Ok(summary) => {
                                adopt_summary(state, summary);
                                state.error = None;
                            }
                            Err(error) => state.error = Some(error),
                        }
                    }
                    self.request_video_preview(&root);
                }
                VideoEvent::Edit { root, result } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        state.edit_inflight = false;
                        match result {
                            Ok(summary) => {
                                adopt_summary(state, summary);
                                state.dirty = true;
                                state.error = None;
                            }
                            Err(error) => state.error = Some(error),
                        }
                    }
                    self.request_video_preview(&root);
                }
                VideoEvent::Saved { root, result } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        state.save_inflight = false;
                        match result {
                            Ok(()) => {
                                state.dirty = false;
                                state.error = None;
                            }
                            Err(error) => state.error = Some(error),
                        }
                    }
                }
                VideoEvent::ExternalEdit { root, summary } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        adopt_summary(state, summary);
                        state.dirty = true;
                        state.error = None;
                    }
                    self.request_video_preview(&root);
                }
                VideoEvent::ExternalSaved { root, result } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        match result {
                            Ok(()) => {
                                state.dirty = false;
                                state.error = None;
                            }
                            Err(error) => state.error = Some(error),
                        }
                    }
                }
                VideoEvent::ExportStarted { root, result } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        match result {
                            Ok(started) => {
                                state.export.job = Some(started.job);
                                state.export.error = None;
                            }
                            Err(error) => {
                                state.export.running = false;
                                state.export.error = Some(error);
                            }
                        }
                    }
                }
                VideoEvent::ExportProgress { root, status, copy } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        state.export.running = status.running();
                        state.export.error = status.error_message();
                        state.export.status = Some(status);
                        if let Some(copy) = copy {
                            match copy {
                                Ok(()) => {
                                    state.export.copy_note = state
                                        .export
                                        .output
                                        .as_ref()
                                        .map(|path| format!("файл скопирован в {}", path.display()));
                                }
                                Err(error) => state.export.error = Some(error),
                            }
                        }
                    }
                }
                VideoEvent::ExportCancelled { root, result } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        if let Err(error) = result {
                            state.export.error = Some(error);
                        }
                    }
                }
                VideoEvent::ExportFailed { root, error } => {
                    if let Some(state) = self.video_editor.projects.get_mut(&root) {
                        state.export.running = false;
                        state.export.error = Some(error);
                    }
                }
            }
        }
        self.video_editor
            .projects
            .values()
            .any(|s| {
                s.preview_inflight
                    || s.save_inflight
                    || s.edit_inflight
                    || s.export.running
                    || s.backend == BackendStatus::Starting
            })
    }
}

fn adopt_summary(state: &mut VideoProjectState, summary: TimelineSummary) {
    let duration = summary.timeline.duration.max(0.0);
    if state.playhead > duration {
        state.playhead = duration;
    }
    if let Some(selected) = &state.selected_clip {
        if !summary.timeline.clips.iter().any(|clip| &clip.id == selected) {
            state.selected_clip = None;
        }
    }
    if let Some(drag) = &state.drag {
        if !summary.timeline.clips.iter().any(|clip| clip.id == drag.clip_id) {
            state.drag = None;
        }
    }
    state.summary = Some(summary);
    state.revision = state.revision.saturating_add(1);
}

pub fn video_view(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    let root = app.workspace_path.clone();
    let is_video_project = app.active_workspace_surface() == crate::app::WorkspaceSurface::Video;
    let project = if is_video_project {
        {
            let state = app.video_editor.projects.entry(root.clone()).or_default();
            if !state.project_probe_done || state.project.as_ref().map(|p| p.root.as_path()) != Some(root.as_path()) {
                state.project = StudioProject::open(&root).ok();
                state.project_probe_done = true;
            }
        }
        app.ensure_video_backend(&root);
        app.video_editor.projects.get(&root).and_then(|s| s.project.clone())
    } else {
        None
    };
    let import_dialog_key = ("video-import", root.clone());
    let export_dialog_key = ("video-export", root.clone());
    let import_paths = ui.file_dialog_result(import_dialog_key.clone()).map(|paths| paths.to_vec());
    if let Some(paths) = import_paths {
        app.import_video_files(&root, paths);
    }
    let export_paths = ui.file_dialog_result(export_dialog_key.clone()).map(|paths| paths.to_vec());
    if let Some(path) = export_paths.and_then(|paths| paths.into_iter().next()) {
        app.start_video_export(&root, path);
    }

    let state = app.video_state(&root).cloned();
    let mut title_input = state.as_ref().map(|s| s.title_input.clone()).unwrap_or_default();
    let mut video_intents = VideoUiIntents::default();
    if ui.shortcut_pressed(cpui::Shortcut::command('s')) {
        video_intents.save = true;
    }
    let tk = tokens(ui);
    let t = ui.theme();

    ui.row().w_fill().h_fill().children(|ui| {
        ui.column().w(300).h_fill().bg(tk.sidebar).children(|ui| {
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().p(12).gap(4).children(|ui| {
                    match &project {
                        Some(p) if p.manifest.kind == ProjectKind::Video => {
                            project_panel(ui, p, state.as_ref(), &mut title_input, &mut video_intents)
                        }
                        _ => {
                            section_label(ui, "Видео");
                            card(ui, |ui| {
                                ui.text("Здесь нет видеопроекта").text_sm().font_semibold();
                                ui.text("Режим видео работает в видеопроекте студии — создайте его в Студиях, и здесь появятся медиа, превью, таймлайн и экспорт.")
                                    .text_size(12)
                                    .text_color(tk.faint)
                                    .line_height(18);
                                if ui.button("Открыть Студии").icon(IconName::Film).small().primary().clicked() {
                                    it.studio_page = Some(crate::studio_view::StudioPage::Hub);
                                }
                            });
                        }
                    }
                });
            });
        });

        ui.column().w(1).h_fill().bg(t.border).children(|_| {});

        ui.column().w_fill().h_fill().bg(t.background).children(|ui| {
            match &project {
                Some(p) if p.manifest.kind == ProjectKind::Video => center_panel(ui, p, state.as_ref(), &mut video_intents),
                _ => {
                    ui.column().w_fill().h_fill().justify_center().items_center().children(|ui| {
                        ui.icon(IconName::Film).size(28).text_color(tk.faint);
                        ui.text("Нечего показывать — проект не выбран").text_color(tk.faint);
                    });
                }
            }
        });

        ui.column().w(400).h_fill().children(|ui| {
            crate::shell::conversation(ui, app, it);
        });
    });

    if let Some(project_state) = app.video_editor.projects.get_mut(&root) {
        project_state.title_input = title_input.clone();
    }
    if video_intents.import_media {
        ui.show_file_dialog(
            import_dialog_key,
            cpui::FileDialog::open_files()
                .title("Импорт медиа")
                .filter("Медиа", &["mp4", "mov", "mkv", "webm", "mp3", "wav", "aac", "png", "jpg", "jpeg", "webp"]),
        );
    }
    if video_intents.export {
        let export_dir = root.join("exports");
        let _ = std::fs::create_dir_all(&export_dir);
        ui.show_file_dialog(
            export_dialog_key,
            cpui::FileDialog::save_file()
                .title("Экспорт видео")
                .directory(export_dir)
                .file_name("video.mp4")
                .filter("MP4", &["mp4"]),
        );
    }
    apply_video_intents(app, &root, video_intents);
}

fn apply_video_intents(app: &mut OpalineApp, root: &Path, intents: VideoUiIntents) {
    if intents.retry_backend {
        app.retry_video_backend(root);
    }
    if intents.refresh {
        app.refresh_video_timeline(root);
    }
    if intents.save {
        app.save_video_project(root);
    }
    if intents.undo {
        app.undo_video_edit(root);
    }
    if intents.redo {
        app.redo_video_edit(root);
    }
    if intents.cancel_export {
        app.cancel_video_export(root);
    }
    if let Some((width, height, rate_num, rate_den)) = intents.set_format {
        app.set_video_format(root, width, height, rate_num, rate_den);
    }
    let playhead = app.video_editor.projects.get(root).map(|s| s.playhead).unwrap_or(0.0);
    if let Some(media_id) = intents.add_media_to_timeline {
        app.perform_video_edit(
            root,
            serde_json::json!({
                "op": "addClipAtFirstFree",
                "mediaId": media_id,
                "start": playhead,
            }),
        );
    }
    if let Some(text) = intents.add_title {
        if let Some(state) = app.video_editor.projects.get_mut(root) {
            state.title_input.clear();
        }
        app.perform_video_edit(
            root,
            serde_json::json!({
                "op": "addTextClip",
                "start": playhead,
                "duration": 4.0,
                "above": true,
                "style": { "content": text }
            }),
        );
    }
    let selected = app.video_editor.projects.get(root).and_then(|s| s.selected_clip.clone());
    if let Some(clip_id) = selected {
        if intents.split_clip {
            app.perform_video_edit(
                root,
                serde_json::json!({ "op": "splitClips", "clipIds": [clip_id], "time": playhead }),
            );
        } else if intents.duplicate_clip {
            app.perform_video_edit(
                root,
                serde_json::json!({ "op": "duplicateClips", "clipIds": [clip_id] }),
            );
        } else if intents.delete_clip {
            app.perform_video_edit(
                root,
                serde_json::json!({ "op": "removeClips", "clipIds": [clip_id], "ripple": false }),
            );
        }
    }
    if let Some(selection) = intents.select_clip {
        app.select_video_clip(root, selection);
    }
    if let Some(time) = intents.seek {
        app.seek_video(root, time);
    }
    if let Some(drag) = intents.begin_drag {
        if let Some(state) = app.video_editor.projects.get_mut(root) {
            state.selected_clip = Some(drag.clip_id.clone());
            state.drag = Some(drag);
        }
    }
    if let Some(current) = intents.update_drag {
        if let Some(drag) = app.video_editor.projects.get_mut(root).and_then(|s| s.drag.as_mut()) {
            let origin = match drag.mode {
                TimelineDragMode::Move | TimelineDragMode::TrimStart => drag.start,
                TimelineDragMode::TrimEnd => drag.end,
            };
            drag.moved |= (current - origin).abs() > 0.015;
            drag.current = current.max(0.0);
        }
    }
    if intents.finish_drag {
        let drag = app.video_editor.projects.get_mut(root).and_then(|s| s.drag.take());
        if let Some(drag) = drag {
            if let Some(command) = drag_edit_command(&drag) {
                app.perform_video_edit(root, command);
            }
        }
    }
}

fn drag_edit_command(drag: &TimelineDrag) -> Option<serde_json::Value> {
    if !drag.moved {
        return None;
    }
    match drag.mode {
        TimelineDragMode::Move => {
            let start = (drag.current.max(0.0) * 1000.0).round() / 1000.0;
            Some(serde_json::json!({
                "op": "moveClips",
                "moves": [{ "clipId": drag.clip_id, "start": start, "trackId": drag.track_id }]
            }))
        }
        TimelineDragMode::TrimStart | TimelineDragMode::TrimEnd => {
            let (edge, origin) = match drag.mode {
                TimelineDragMode::TrimStart => ("start", drag.start),
                _ => ("end", drag.end),
            };
            let delta = ((drag.current - origin) * 1000.0).round() / 1000.0;
            (delta.abs() > 0.001).then(|| {
                serde_json::json!({
                    "op": "trimClip",
                    "clipId": drag.clip_id,
                    "edge": edge,
                    "delta": delta,
                    "ripple": false
                })
            })
        }
    }
}

fn card<R>(ui: &mut Ui<'_>, f: impl FnOnce(&mut Ui<'_>) -> R) -> R {
    let t = ui.theme();
    ui.column().w_fill().p(12).gap(10).rounded(10).bg(t.surface).border(1, t.border).children(f)
}

fn project_rate(fps: f64) -> (i64, i64) {
    if (fps - 23.976).abs() < 0.01 {
        (24000, 1001)
    } else if (fps - 29.97).abs() < 0.01 {
        (30000, 1001)
    } else if (fps - 59.94).abs() < 0.01 {
        (60000, 1001)
    } else {
        (fps.round().max(1.0) as i64, 1)
    }
}

fn project_panel(
    ui: &mut Ui<'_>,
    project: &StudioProject,
    state: Option<&VideoProjectState>,
    title_input: &mut String,
    intents: &mut VideoUiIntents,
) {
    let tk = tokens(ui);
    let ready = state.map(|s| s.backend == BackendStatus::Ready && !s.edit_inflight).unwrap_or(false);
    section_label(ui, "Видеостудия");
    card(ui, |ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.icon(IconName::Film).size(14).text_color(tk.accent);
            ui.text(&project.manifest.name).text_sm().font_semibold().truncate();
        });
        ui.text("Движок: Concat через MCP · интерфейс: Opaline/cpui")
            .text_size(12)
            .text_color(tk.faint)
            .line_height(18);
        ui.flow().w_fill().gap(6).children(|ui| {
            match state.map(|s| s.backend).unwrap_or(BackendStatus::Idle) {
                BackendStatus::Idle => widgets::chip(ui, "backend: ожидание", None),
                BackendStatus::Starting => widgets::chip(ui, "backend: запуск", Some(tk.info)),
                BackendStatus::Ready => widgets::chip(ui, "backend: готов", Some(tk.success)),
                BackendStatus::Error => widgets::chip(ui, "backend: ошибка", Some(tk.danger)),
            }
            widgets::chip(ui, "Powered by Concat", None);
        });
        if let Some(error) = state.and_then(|s| s.error.as_deref()) {
            ui.text(error).text_size(12).text_color(tk.danger).line_height(17);
        }
        if state.map(|s| s.legacy_timeline).unwrap_or(false) {
            ui.text("Найден legacy timeline.json старой ffmpeg-студии. Он не является живым проектом Concat: используйте его как reference и соберите монтаж заново здесь; файл не удаляется.")
                .text_size(12)
                .text_color(tk.warning)
                .line_height(17);
        }
        if let Some(summary) = state.and_then(|s| s.summary.as_ref()) {
            let p = &summary.project;
            ui.text(format!(
                "{}×{} · {:.0} fps · {} · клипов {}",
                p.width,
                p.height,
                p.fps,
                seconds_label(summary.timeline.duration),
                summary.timeline.clips.len()
            ))
            .text_size(12)
            .text_color(tk.faint);
            ui.flow().w_fill().gap(6).children(|ui| {
                for (label, width, height) in [("1280×720", 1280, 720), ("1920×1080", 1920, 1080), ("1080×1920", 1080, 1920)] {
                    let active = p.width == width && p.height == height;
                    if ui.button(label).small().outline().disabled(!ready || active).clicked() {
                        let (rate_num, rate_den) = project_rate(p.fps);
                        intents.set_format = Some((width, height, rate_num, rate_den));
                    }
                }
            });
        }
    });

    section_label(ui, "Медиа");
    card(ui, |ui| {
        if ui.button("Импорт…").small().outline().disabled(!ready).clicked() {
            intents.import_media = true;
        }
        let media = state.and_then(|s| s.summary.as_ref()).map(|s| s.media.as_slice()).unwrap_or(&[]);
        if media.is_empty() {
            ui.text("Медиа пока нет. Импортируйте видео, звук или изображения — файлы остаются на диске, Concat читает их как источники.")
                .text_size(12)
                .text_color(tk.faint)
                .line_height(18);
        } else {
            ui.column().w_fill().gap(6).children(|ui| {
                for item in media {
                    ui.row().w_fill().gap(7).items_center().children(|ui| {
                        let icon = match item.kind.as_str() {
                            "video" => IconName::FileVideo,
                            "image" => IconName::FileImage,
                            "audio" => IconName::File,
                            _ => IconName::File,
                        };
                        ui.icon(icon).size(13).text_color(tk.faint);
                        ui.column().w_fill().gap(1).children(|ui| {
                            ui.text(crate::concat_client::media_display_name(item)).text_size(12).truncate();
                            ui.text(match item.duration {
                                Some(duration) => format!("{} · {}", item.kind, seconds_label(duration)),
                                None => item.kind.clone(),
                            })
                            .text_size(11)
                            .text_color(tk.faint);
                        });
                        let add = ui.button("+").small().outline().disabled(!ready).tooltip("Добавить на таймлайн в позицию курсора");
                        if add.clicked() {
                            intents.add_media_to_timeline = Some(item.id.clone());
                        }
                    });
                }
            });
        }
    });

    section_label(ui, "Титр");
    card(ui, |ui| {
        ui.text_input(title_input).w_fill().placeholder("Текст титра…");
        let text = title_input.trim().to_string();
        if ui.button("Добавить титр").small().outline().disabled(!ready || text.is_empty()).clicked() {
            intents.add_title = Some(text);
        }
        ui.text("Титр встаёт на 4 секунды от курсора на дорожку над картинкой.")
            .text_size(11)
            .text_color(tk.faint)
            .line_height(16);
    });

    if let Some(clip) = state
        .and_then(|s| s.summary.as_ref())
        .and_then(|summary| {
            let selected = state.and_then(|s| s.selected_clip.as_deref())?;
            summary.timeline.clips.iter().find(|clip| clip.id == selected)
        })
    {
        section_label(ui, "Клип");
        card(ui, |ui| {
            let media_items = state.and_then(|s| s.summary.as_ref()).map(|s| s.media.as_slice()).unwrap_or(&[]);
            ui.text(crate::concat_client::clip_display_name(clip, media_items))
                .text_sm()
                .font_semibold()
                .truncate();
            ui.text(format!(
                "{} → {} · {}",
                seconds_label(clip.start),
                seconds_label(clip.end),
                clip.kind
            ))
            .text_size(12)
            .text_color(tk.faint);
            let playhead = state.map(|s| s.playhead).unwrap_or(0.0);
            let can_split = playhead > clip.start + 0.001 && playhead < clip.end - 0.001;
            ui.flow().w_fill().gap(6).children(|ui| {
                if ui.button("Разрезать").small().outline().disabled(!ready || !can_split).clicked() {
                    intents.split_clip = true;
                }
                if ui.button("Дублировать").small().outline().disabled(!ready).clicked() {
                    intents.duplicate_clip = true;
                }
                if ui.button("Удалить").small().danger().disabled(!ready).clicked() {
                    intents.delete_clip = true;
                }
            });
            if !can_split {
                ui.text("Для разреза поставьте курсор внутри клипа.").text_size(11).text_color(tk.faint);
            }
        });
    }

    section_label(ui, "Экспорт");
    card(ui, |ui| {
        let export = state.map(|s| &s.export);
        let running = export.map(|e| e.running).unwrap_or(false);
        if ui.button("Экспорт…").small().primary().disabled(!ready || running).clicked() {
            intents.export = true;
        }
        if running {
            if ui.button("Отменить").small().outline().clicked() {
                intents.cancel_export = true;
            }
        }
        if let Some(status) = export.and_then(|e| e.status.as_ref()) {
            ui.progress(status.fraction.clamp(0.0, 1.0)).w_fill();
            let stage = status.stage.as_deref().unwrap_or(status.state.as_str());
            ui.text(format!("{stage} · {:.0}%", status.fraction * 100.0)).text_size(12).text_color(tk.faint);
            if status.total > 0 {
                ui.text(format!("кадр {} из {}", status.frame, status.total)).text_size(11).text_color(tk.faint);
            }
        } else if running {
            ui.progress(None).w_fill();
            ui.text("запуск экспорта…").text_size(12).text_color(tk.faint);
        }
        if let Some(error) = export.and_then(|e| e.error.as_deref()) {
            ui.text(error).text_size(12).text_color(tk.danger).line_height(17);
        }
        if let Some(note) = export.and_then(|e| e.copy_note.as_deref()) {
            ui.text(note).text_size(11).text_color(tk.success).line_height(16);
        }
    });
}

fn center_panel(ui: &mut Ui<'_>, _project: &StudioProject, state: Option<&VideoProjectState>, intents: &mut VideoUiIntents) {
    let tk = tokens(ui);
    let t = ui.theme();
    ui.column().w_fill().h_fill().children(|ui| {
        ui.column().w_fill().h_fill().p(14).justify_center().items_center().children(|ui| {
            match state {
                Some(s) if s.backend == BackendStatus::Starting => {
                    ui.icon(IconName::Loader).size(30).text_color(tk.info);
                    ui.text("Запускаю Concat backend…").text_size(15).font_semibold();
                    ui.text("Процесс останется общим для редактора и агента — второй writer Concat не допускает.")
                        .text_size(12)
                        .text_color(tk.faint)
                        .line_height(18);
                }
                Some(s) if s.backend == BackendStatus::Error => {
                    ui.icon(IconName::Warning).size(30).text_color(tk.danger);
                    ui.text("Concat backend не запустился").text_size(15).font_semibold();
                    if let Some(error) = &s.error {
                        ui.text(error).text_size(12).text_color(tk.danger).line_height(18);
                    }
                    if ui.button("Повторить запуск backend'а").small().outline().clicked() {
                        intents.retry_backend = true;
                    }
                }
                Some(s) if s.preview.is_some() => {
                    let bitmap = s.preview.as_ref().expect("checked above");
                    let (w, h) = bitmap.size();
                    let max_w = (ui.available_width() - 44.0).max(120.0);
                    let max_h = 430.0;
                    let scale = (max_w / w.max(1) as f32).min(max_h / h.max(1) as f32).min(1.0);
                    ui.image(bitmap).size((w as f32 * scale).max(1.0), (h as f32 * scale).max(1.0)).alt("кадр превью таймлайна");
                    ui.text(format!("{} · {}", seconds_label(s.playhead), resolution_line(s)))
                        .text_size(11)
                        .text_color(tk.faint);
                }
                Some(s) if s.backend == BackendStatus::Ready => {
                    ui.icon(IconName::Loader).size(28).text_color(tk.info);
                    ui.text("Concat рендерит кадр превью…").text_size(14).font_medium();
                    if let Some(error) = &s.preview_error {
                        ui.text(error).text_size(12).text_color(tk.danger).line_height(18);
                    }
                }
                _ => {
                    ui.icon(IconName::Film).size(34).text_color(tk.faint);
                    ui.text("Превью Concat").text_size(16).font_semibold();
                    ui.text("Здесь появится честный кадр таймлайна на позиции playhead — не скриншот чужого окна, а пиксели, отрендеренные движком.")
                        .text_size(12)
                        .text_color(tk.faint)
                        .line_height(18);
                }
            }
        });
        ui.column().w_fill().h(1).bg(t.border).children(|_| {});
        ui.column().w_fill().h(240).p(12).gap(8).children(|ui| {
            let summary = state.and_then(|s| s.summary.as_ref());
            let save_busy = state.map(|s| s.save_inflight).unwrap_or(false);
            let can_edit = state.map(|s| s.backend == BackendStatus::Ready && !s.edit_inflight).unwrap_or(false);
            ui.row().w_fill().items_center().justify_between().children(|ui| {
                ui.text("Таймлайн").text_sm().font_semibold();
                ui.row().gap(6).items_center().children(|ui| {
                    if let Some(s) = state {
                        widgets::chip(ui, &format!("playhead {}", seconds_label(s.playhead)), None);
                        if s.dirty {
                            widgets::chip(ui, "не сохранено", Some(tk.warning));
                        }
                    }
                    if ui.button("Отменить").small().disabled(!(can_edit && summary.map(|s| s.can_undo).unwrap_or(false))).clicked() {
                        intents.undo = true;
                    }
                    if ui.button("Повторить").small().disabled(!(can_edit && summary.map(|s| s.can_redo).unwrap_or(false))).clicked() {
                        intents.redo = true;
                    }
                    if ui.button("Обновить").icon(IconName::Refresh).small().disabled(!can_edit).clicked() {
                        intents.refresh = true;
                    }
                    let save_label = if save_busy { "Сохранение…" } else { "Сохранить" };
                    if ui.button(save_label).icon(IconName::Save).small().primary().disabled(!can_edit || save_busy).clicked() {
                        intents.save = true;
                    }
                });
            });
            if let (Some(summary), Some(state)) = (summary, state) {
                render_timeline_canvas(ui, summary, state, intents);
            } else {
                ui.column().w_fill().h_fill().rounded(8).border(1, t.border).justify_center().items_center().children(|ui| {
                    ui.text("Сводка дорожек появится после подключения backend'а").text_size(12).text_color(tk.faint);
                });
            }
        });
    });
}

const TIMELINE_RULER_H: f32 = 24.0;
const TIMELINE_LABEL_W: f32 = 58.0;
const TIMELINE_TRACK_H: f32 = 28.0;
const TIMELINE_TRACK_GAP: f32 = 4.0;

#[derive(Debug, Clone, PartialEq)]
enum TimelineHit {
    Ruler { time: f64 },
    Empty { time: f64, track_id: String },
    Clip { time: f64, track_id: String, clip_id: String, start: f64 },
}

fn timeline_metrics(width: f32, summary: &TimelineSummary) -> (f32, f32) {
    let visible_seconds = summary.timeline.duration.max(10.0) as f32;
    let usable = (width - TIMELINE_LABEL_W - 10.0).max(1.0);
    (visible_seconds, usable / visible_seconds)
}

fn timeline_hit(summary: &TimelineSummary, width: f32, x: f32, y: f32) -> Option<TimelineHit> {
    if x < TIMELINE_LABEL_W || y < 0.0 {
        return None;
    }
    let (_, px_per_second) = timeline_metrics(width, summary);
    let time = ((x - TIMELINE_LABEL_W) / px_per_second).max(0.0) as f64;
    if y < TIMELINE_RULER_H {
        return Some(TimelineHit::Ruler { time });
    }
    let row = ((y - TIMELINE_RULER_H) / (TIMELINE_TRACK_H + TIMELINE_TRACK_GAP)).floor() as usize;
    let within = (y - TIMELINE_RULER_H) % (TIMELINE_TRACK_H + TIMELINE_TRACK_GAP);
    if within > TIMELINE_TRACK_H {
        return None;
    }
    let mut tracks = summary.timeline.tracks.clone();
    tracks.sort_by(|a, b| a.index.cmp(&b.index));
    let track = tracks.get(row)?;
    for clip in summary.timeline.clips.iter().filter(|clip| clip.track == track.id) {
        if (clip.start..clip.start + clip.duration).contains(&time) {
            return Some(TimelineHit::Clip {
                time,
                track_id: track.id.clone(),
                clip_id: clip.id.clone(),
                start: clip.start,
            });
        }
    }
    Some(TimelineHit::Empty { time, track_id: track.id.clone() })
}

fn render_timeline_canvas(ui: &mut Ui<'_>, summary: &TimelineSummary, state: &VideoProjectState, intents: &mut VideoUiIntents) {
    let tk = tokens(ui);
    let drag = state.drag.clone();
    let selected = state.selected_clip.clone();
    let playhead = state.playhead;
    let response = ui
        .canvas(cpui::Sizing::FILL, cpui::Sizing::FILL)
        .keys(&[Key::Undo, Key::Redo, Key::Left, Key::Right, Key::Delete])
        .track_pointer()
        .paint(|p| {
            let (w, h) = p.size();
            let theme = *p.theme();
            p.rounded(Rect::new(0.0, 0.0, w, h), 8.0, theme.surface);
            if w < 80.0 || h < 50.0 {
                return;
            }
            let (visible_seconds, px_per_second) = timeline_metrics(w, summary);
            let content_w = w - TIMELINE_LABEL_W;

            // Ruler and time grid. The step adapts to compression so labels
            // stay legible instead of becoming a barcode on long projects.
            let mut step = 60.0f32;
            for candidate in [0.1, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0] {
                if candidate * px_per_second >= 54.0 {
                    step = candidate;
                    break;
                }
            }
            p.rect(Rect::new(0.0, 0.0, w, TIMELINE_RULER_H), theme.muted.alpha(0.45));
            let mut tick = 0.0f32;
            while tick <= visible_seconds + 0.001 {
                let x = TIMELINE_LABEL_W + tick * px_per_second;
                if x > w {
                    break;
                }
                p.line((x, 15.0), (x, TIMELINE_RULER_H), 1.0, theme.border_strong);
                p.line((x, TIMELINE_RULER_H), (x, h), 1.0, theme.border.alpha(0.35));
                p.text(Font::ui(9.0), (x + 3.0, 5.0), seconds_label(tick as f64), theme.muted_foreground);
                tick += step;
            }

            let mut tracks = summary.timeline.tracks.clone();
            tracks.sort_by(|a, b| a.index.cmp(&b.index));
            for (row, track) in tracks.iter().enumerate() {
                let y = TIMELINE_RULER_H + row as f32 * (TIMELINE_TRACK_H + TIMELINE_TRACK_GAP);
                if y > h {
                    break;
                }
                p.rect(Rect::new(0.0, y, TIMELINE_LABEL_W - 5.0, TIMELINE_TRACK_H), theme.muted.alpha(0.38));
                p.rect(Rect::new(TIMELINE_LABEL_W, y, content_w - 10.0, TIMELINE_TRACK_H), theme.muted.alpha(0.20));
                let label = if !track.name.is_empty() {
                    track.name.clone()
                } else if !track.kind.is_empty() {
                    track.kind.clone()
                } else {
                    format!("Дорожка {}", track.index + 1)
                };
                p.text(Font::ui(10.0), (7.0, y + 8.0), label, theme.muted_foreground);

                let mut clips = summary.timeline.clips.iter().filter(|clip| clip.track == track.id).collect::<Vec<_>>();
                clips.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
                for clip in clips {
                    let (start, duration) = match drag.as_ref().filter(|drag| drag.clip_id == clip.id) {
                        Some(drag) => match drag.mode {
                            TimelineDragMode::Move => (drag.current, clip.duration),
                            TimelineDragMode::TrimStart => (drag.current, (clip.end - drag.current).max(1.0 / 60.0)),
                            TimelineDragMode::TrimEnd => (clip.start, (drag.current - clip.start).max(1.0 / 60.0)),
                        },
                        None => (clip.start, clip.duration),
                    };
                    let x = TIMELINE_LABEL_W + start.max(0.0) as f32 * px_per_second;
                    let width = (duration.max(0.02) as f32 * px_per_second).max(5.0);
                    let color = match clip.kind.as_str() {
                        "text" | "title" => tk.warning,
                        "shape" => tk.info,
                        "audio" => tk.success,
                        _ => tk.accent,
                    };
                    let rect = Rect::new(x, y + 3.0, width, TIMELINE_TRACK_H - 6.0);
                    if selected.as_deref() == Some(clip.id.as_str()) {
                        p.rounded(Rect::new(rect.x - 1.5, rect.y - 1.5, rect.w + 3.0, rect.h + 3.0), 6.0, theme.accent);
                    }
                    let alpha = if drag.as_ref().map(|d| d.clip_id.as_str()) == Some(clip.id.as_str()) { 0.95 } else { 0.72 };
                    p.rounded(rect, 5.0, color.alpha(alpha));
                    let label = crate::concat_client::clip_display_name(clip, &summary.media);
                    if width > 24.0 {
                        p.text(Font::ui(9.0), (x + 5.0, y + 8.0), label, theme.accent_foreground);
                    }
                }
            }

            let play_x = TIMELINE_LABEL_W + playhead.max(0.0) as f32 * px_per_second;
            p.line((play_x, 0.0), (play_x, h), 1.5, theme.accent);
            p.circle((play_x, 7.0), 4.0, 2.0, theme.accent);
        });

    if ui.key_pressed_on(&response, Key::Undo) {
        intents.undo = true;
    }
    if ui.key_pressed_on(&response, Key::Redo) {
        intents.redo = true;
    }
    if ui.key_pressed_on(&response, Key::Delete) {
        intents.delete_clip = true;
    }
    if ui.key_pressed_on(&response, Key::Left) || ui.key_pressed_on(&response, Key::Right) {
        let fps = summary.project.fps.max(1.0);
        let frame = 1.0 / fps;
        let direction = if ui.key_pressed_on(&response, Key::Left) { -1.0 } else { 1.0 };
        let multiplier = if ui.input().shift { 10.0 } else { 1.0 };
        intents.seek = Some(state.playhead + direction * frame * multiplier);
    }

    let rect = response.rect();
    let local = ui.pointer().map(|(px, py)| (px - rect.x, py - rect.y));
    if let Some((x, y)) = local {
        let hit = timeline_hit(summary, rect.w.max(1.0), x, y);
        if response.pressed() {
            if let Some(active) = &state.drag {
                let (_, px_per_second) = timeline_metrics(rect.w.max(1.0), summary);
                let time = ((x - TIMELINE_LABEL_W) / px_per_second).max(0.0) as f64;
                let clip = summary.timeline.clips.iter().find(|clip| clip.id == active.clip_id);
                let current = match active.mode {
                    TimelineDragMode::Move => (time - active.grab_offset).max(0.0),
                    TimelineDragMode::TrimStart => {
                        let end = clip.map(|clip| clip.end).unwrap_or(active.end);
                        time.min((end - 1.0 / 60.0).max(0.0))
                    }
                    TimelineDragMode::TrimEnd => {
                        let start = clip.map(|clip| clip.start).unwrap_or(active.start);
                        time.max(start + 1.0 / 60.0)
                    }
                };
                intents.update_drag = Some(current);
            } else {
                match hit.clone() {
                    Some(TimelineHit::Clip { time, track_id, clip_id, start }) => {
                        let clip = summary.timeline.clips.iter().find(|clip| clip.id == clip_id);
                        let end = clip.map(|clip| clip.end).unwrap_or(start);
                        let (_, px_per_second) = timeline_metrics(rect.w.max(1.0), summary);
                        let left_x = TIMELINE_LABEL_W + start as f32 * px_per_second;
                        let right_x = TIMELINE_LABEL_W + end as f32 * px_per_second;
                        let edge = 6.0;
                        let near_start = (x - left_x).abs() <= edge;
                        let near_end = (x - right_x).abs() <= edge;
                        let mode = if near_start && near_end {
                            if (x - left_x).abs() <= (x - right_x).abs() { TimelineDragMode::TrimStart } else { TimelineDragMode::TrimEnd }
                        } else if near_start {
                            TimelineDragMode::TrimStart
                        } else if near_end {
                            TimelineDragMode::TrimEnd
                        } else {
                            TimelineDragMode::Move
                        };
                        intents.begin_drag = Some(TimelineDrag {
                            clip_id,
                            track_id,
                            mode,
                            grab_offset: (time - start).max(0.0),
                            start,
                            end,
                            current: match mode {
                                TimelineDragMode::Move | TimelineDragMode::TrimStart => start,
                                TimelineDragMode::TrimEnd => end,
                            },
                            moved: false,
                        });
                    }
                    Some(TimelineHit::Empty { time, .. }) | Some(TimelineHit::Ruler { time }) => {
                        intents.seek = Some(time);
                    }
                    None => {}
                }
            }
        }
        if response.clicked() {
            match hit {
                Some(TimelineHit::Clip { clip_id, .. }) => intents.select_clip = Some(Some(clip_id)),
                Some(TimelineHit::Empty { .. }) => intents.select_clip = Some(None),
                _ => {}
            }
        }
    }
    if response.released() && state.drag.is_some() {
        intents.finish_drag = true;
    }
}

fn seconds_label(seconds: f64) -> String {
    let total = seconds.max(0.0);
    let minutes = (total / 60.0).floor() as u32;
    let rest = total - minutes as f64 * 60.0;
    if minutes > 0 {
        format!("{minutes}:{rest:04.1}")
    } else {
        format!("{rest:.1}с")
    }
}

fn resolution_line(state: &VideoProjectState) -> String {
    state
        .summary
        .as_ref()
        .map(|s| format!("{}×{} · {:.0} fps", s.project.width, s.project.height, s.project.fps))
        .unwrap_or_else(|| "проект".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::concat_client::{Clip, ProjectSummary, TimelineData};

    fn summary_fixture() -> TimelineSummary {
        TimelineSummary {
            project: ProjectSummary { name: "v".into(), width: 1280, height: 720, fps: 30.0, ..Default::default() },
            timeline: TimelineData {
                id: "tl1".into(),
                name: "Timeline".into(),
                duration: 8.0,
                tracks: vec![
                    crate::concat_client::Track { id: "top".into(), index: 0, ..Default::default() },
                    crate::concat_client::Track { id: "bottom".into(), index: 1, ..Default::default() },
                ],
                clips: vec![Clip {
                    id: "c1".into(),
                    track: "top".into(),
                    kind: "video".into(),
                    start: 2.0,
                    duration: 1.0,
                    end: 3.0,
                    ..Default::default()
                }],
                ..Default::default()
            },
            media: Vec::new(),
            created_id: None,
            can_undo: false,
            can_redo: false,
            ..Default::default()
        }
    }

    #[test]
    fn timeline_hit_testing_uses_top_down_rows_and_seconds() {
        let summary = summary_fixture();
        // width 418: 350 usable px over 10 visible seconds = 35 px/sec.
        let x = TIMELINE_LABEL_W + 2.5 * 35.0;
        let hit = timeline_hit(&summary, 418.0, x, TIMELINE_RULER_H + 8.0).unwrap();
        assert_eq!(
            hit,
            TimelineHit::Clip { time: 2.5, track_id: "top".into(), clip_id: "c1".into(), start: 2.0 }
        );

        let second_row_y = TIMELINE_RULER_H + TIMELINE_TRACK_H + TIMELINE_TRACK_GAP + 8.0;
        assert!(matches!(
            timeline_hit(&summary, 418.0, x, second_row_y),
            Some(TimelineHit::Empty { track_id, .. }) if track_id == "bottom"
        ));
        assert!(matches!(
            timeline_hit(&summary, 418.0, x, 4.0),
            Some(TimelineHit::Ruler { time }) if (time - 2.5).abs() < 0.001
        ));
    }

    #[test]
    fn drag_commands_cover_move_and_both_trim_edges() {
        let base = TimelineDrag {
            clip_id: "c1".into(),
            track_id: "t1".into(),
            mode: TimelineDragMode::Move,
            grab_offset: 0.0,
            start: 2.0,
            end: 5.0,
            current: 3.25,
            moved: true,
        };
        let command = drag_edit_command(&base).unwrap();
        assert_eq!(command["op"], "moveClips");
        assert_eq!(command["moves"][0]["start"], 3.25);

        let trim_start = drag_edit_command(&TimelineDrag { mode: TimelineDragMode::TrimStart, current: 2.5, ..base.clone() }).unwrap();
        assert_eq!(trim_start["op"], "trimClip");
        assert_eq!(trim_start["edge"], "start");
        assert_eq!(trim_start["delta"], 0.5);

        let trim_end = drag_edit_command(&TimelineDrag { mode: TimelineDragMode::TrimEnd, current: 4.25, ..base }).unwrap();
        assert_eq!(trim_end["edge"], "end");
        assert_eq!(trim_end["delta"], -0.75);
    }
}
