//! Studios and review in the interface: the backend verticals made usable.
//!
//! - **Студии** hub: new design / video projects, the design-system gallery,
//!   the user's projects. A studio project is a real workspace — its own
//!   directory with `studio.json`, its own sessions — whose agent gets the
//!   studio's system prompt (design charter + system, or the video timeline
//!   model). Nothing is a mock-up: the chat is the same runtime.
//! - The **inspector** of a studio workspace gains the studio panel: design
//!   preview (live server, screenshot, contract checks) or the video
//!   timeline (validation, visual track view, render through ffmpeg).
//! - **Ревью**: the multi-specialist panel on the workspace's changes, with
//!   findings as cards that jump into the editor at the exact line.
//!
//! Background work (preview server, screenshots, renders, review) runs on
//! the wiring's tokio runtime and reports through one channel polled per
//! frame — the UI thread never blocks.

use crate::app::OpalineApp;
use crate::shell::Intents;
use crate::theme::tokens;
use crate::widgets::{self, section_label};
use cpui::{IconName, Ui};
use opaline_studio::project::{ProjectKind, ProjectManifest, StudioProject};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioPage {
    Hub,
    Review,
}

#[derive(Debug, Clone)]
pub struct SystemCard {
    pub id: String,
    pub name: String,
    pub description: String,
    pub swatches: Vec<cpui::Color>,
}

#[derive(Debug, Clone)]
pub struct ProjectRow {
    pub name: String,
    pub kind: ProjectKind,
    pub root: PathBuf,
}

/// What the shot worker posts back: pixels already decoded and the
/// detector's candidates already computed — the UI thread's share of a
/// new shot is wrapping an Arc, never a megapixel decode or a flood
/// fill (measured ~80ms on a worst-case 1280x720 in a debug build —
/// a visible hitch once per agent turn for zero architectural gain).
pub struct ShotPayload {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub candidates: Vec<crate::smart_select::Candidate>,
}

pub enum StudioEvent {
    Shot(PathBuf, Result<ShotPayload, String>),
    /// Smart-select candidates detected off-thread from the panel's own
    /// bitmap — the live path's on-demand detection, fired when the user
    /// enters annotate mode (the only mode candidates can matter in).
    CandidatesDetected(PathBuf, Vec<crate::smart_select::Candidate>),
    /// The browser finished spawning — the handle lands in state. The
    /// spawn is fully async because tokio::spawn outside a runtime is a
    /// panic, and the UI thread has no reactor: the original synchronous
    /// ensure_live crashed the whole app the moment a dev server came
    /// alive. The handle rides the event because the task owns it until
    /// here.
    LiveReady(Box<opaline_studio::live::LiveBrowser>),
    /// One screencast frame of the live browser, decoded off-thread by
    /// the bridge. Carries no candidates — detection is settle-based
    /// because scroll-rate frames at 80ms/piece would starve the worker.
    LiveFrame(PathBuf, ShotPayload),
    /// The live page navigated (the user clicked through). Coordinates
    /// of every annotation die with the document — they clear here,
    /// the one honest invalidation.
    LiveNavigated(PathBuf, String),
    /// The browser or its wire died — the panel degrades to the static
    /// path rather than freezing on the last frame forever.
    LiveClosed(PathBuf, String),
    /// The browser probes riding one shot: pixel analysis of the capture
    /// plus the studio hook's self-test verdicts, labeled for the panel.
    Probes(PathBuf, Vec<(String, bool)>),
    Rendered(PathBuf, Result<String, String>),
    Review(Result<opaline_core::review::ReviewOutcome, String>),
    Preview(Result<Arc<opaline_studio::preview::PreviewServer>, String>),
}

/// The video panel's cached view of `timeline.json`.
pub struct TimelineView {
    pub root: PathBuf,
    pub mtime: Option<std::time::SystemTime>,
    pub timeline: Option<opaline_video::timeline::Timeline>,
    pub errors: Vec<String>,
}

pub struct StudioState {
    pub loaded: bool,
    pub systems: Vec<SystemCard>,
    pub projects: Vec<ProjectRow>,
    /// 0 = design, 1 = video, 2 = game3d
    pub form_kind: u8,
    pub form_name: String,
    pub form_brief: String,
    pub form_system: String,
    /// The stack pickers of the design view (and the hub): slugs of
    /// `opaline_design::stack::{Frontend,Backend}` — "solid"/"none" etc.
    pub form_frontend: String,
    pub form_backend: String,
    pub status: String,
    pub preview: Option<Arc<opaline_studio::preview::PreviewServer>>,
    pub preview_starting: bool,
    pub pending_open: Option<PathBuf>,
    pub shot: Option<(PathBuf, cpui::Bitmap)>,
    pub shot_busy: bool,
    /// The auto-shot loop is EDGE-triggered: it fires when the decision
    /// transitions INTO Shoot, never while it merely IS Shoot — a failing
    /// setup (no browser, dead port) must cost one honest error, not a
    /// per-frame subprocess storm. Turn finishes re-shoot through their
    /// own event path, so nothing is lost.
    pub(crate) last_auto_decision: Option<AutoShot>,
    pub shot_error: Option<String>,
    /// The device width the preview shot renders at — 390/768/1280.
    pub design_viewport: u32,
    pub checks: Option<(PathBuf, Instant, Vec<(String, bool)>)>,
    /// Browser-side verdicts of the latest shot — keyed by root exactly
    /// like the shot, so a workspace switch never inherits foreign truth.
    pub probes: Option<(PathBuf, Vec<(String, bool)>)>,
    /// The annotation layer: numbered regions/points on the shot, in
    /// IMAGE pixels. While any exist the auto-shot freezes — annotating
    /// a moving target would silently invalidate every coordinate.
    pub annotations: Vec<crate::annotate::Annotation>,
    /// The in-progress gesture: marquee or explode, positions in image
    /// pixels. The press point decided the kind — no mode switch.
    pub ann_drag: Option<crate::annotate::AnnDrag>,
    /// The live browser driving the center panel — persistent headless
    /// chromium on a CDP wire. None means the static-shot path (no
    /// chromium resolved, or the browser died and we degraded honestly).
    pub live: Option<opaline_studio::live::LiveBrowser>,
    /// Input routing over the shot: true = clicks/scroll reach the page
    /// (it IS a browser), false = gestures draw annotations. Annotate
    /// mode freezes the page under the marks — coordinates cannot drift,
    /// which is why the modes exist at all instead of one merged gesture
    /// grammar.
    pub browse_mode: bool,
    /// The url the live browser currently shows — for the chrome strip
    /// and for knowing navigation happened at all.
    pub live_url: String,
    /// Press-edge memory of the browse grammar: cpui reports held state,
    /// CDP wants press/release edges — this boolean IS the edge detector.
    pub browse_down: bool,
    /// Whether the screencast is currently frozen by the annotation
    /// doctrine — the edge memory of sync_live_freeze.
    pub live_frozen: bool,
    /// Spawn-in-flight guard: the spawn is async now, and design_shot
    /// can fire every frame edge in the gap — without this every click
    /// of «Запустить dev» stacked browsers on one profile.
    pub live_starting: bool,
    /// The viewport size last pushed to the live browser — the edge
    /// memory of panel matching. The browser viewport IS the panel in
    /// live mode: 1:1 pixels, no scaling, no height cropping — the
    /// original «the shot is cropped and narrow» complaint dies here.
    pub live_panel: (u32, u32),
    /// MouseMove throttle memory: forwarding at paint rate (60+/s) makes
    /// every hover a damage frame, which makes a repaint, which makes a
    /// move — the lag storm the user measured. 50ms hover granularity is
    /// invisible; drags bypass the throttle because continuity IS the
    /// gesture.
    pub browse_move_at: Option<std::time::Instant>,
    /// Streaming observability: frames applied in the current second and
    /// the fps of the last full second. Not decoration — the difference
    /// between "the wire is slow" and "the render is slow" is exactly
    /// this number, and guessing it wrong once already cost a session.
    pub live_fps: u32,
    pub live_fps_count: u32,
    pub live_fps_at: Option<std::time::Instant>,
    /// The smart-select candidate under the pointer, in image pixels —
    /// a vector overlay in App::paint, never pixel-burned: it repaints
    /// at pointer rate.
    pub smart_hover: Option<(f32, f32, f32, f32)>,
    /// The detector's candidates for the CURRENT shot, rebuilt in the
    /// same moment the generation bumps — the two can never disagree
    /// about which image they describe.
    pub smart_candidates: Vec<crate::smart_select::Candidate>,
    /// The shot generation — bumped on every new shot so the custom
    /// area's revision tracks the base image too, not just the markup.
    pub shot_generation: u64,
    /// The display-sized composite cache: (revision, pixels, w, h).
    /// Repaints hit it verbatim; only real change recomposites.
    pub ann_composite: Option<(u64, Vec<u8>, u32, u32)>,
    pub timeline: Option<TimelineView>,
    pub render_busy: bool,
    pub render_result: Option<(PathBuf, Result<String, String>)>,
    /// ffmpeg presence override — machine state, injectable for tests:
    /// the inspector renders ffmpeg-dependent rows (button enablement, the
    /// install warning), so a snapshot pinned on a machine WITH ffmpeg is a
    /// different picture on one without. Tests pin the present-state.
    pub ffmpeg_present: Option<bool>,
    pub review_base: String,
    pub review_busy: Option<Instant>,
    pub review: Option<Result<opaline_core::review::ReviewOutcome, String>>,
    /// The running panel's task — kept so a workspace switch or a
    /// replacement review can actually CANCEL it: aborting this handle
    /// drops the run_panel future, whose JoinSet aborts every specialist
    /// (O5-04). Before the handle existed the spawn was detached and a
    /// switched-away review burned tokens to completion invisibly.
    pub review_task: Option<tokio::task::JoinHandle<()>>,
    pub tx: mpsc::Sender<StudioEvent>,
    pub rx: mpsc::Receiver<StudioEvent>,
}

impl Default for StudioState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        StudioState {
            loaded: false,
            systems: Vec::new(),
            projects: Vec::new(),
            form_kind: 0,
            form_name: String::new(),
            form_brief: String::new(),
            form_system: String::new(),
            form_frontend: opaline_design::stack::Frontend::Solid.slug().to_string(),
            form_backend: opaline_design::stack::Backend::None.slug().to_string(),
            status: String::new(),
            preview: None,
            preview_starting: false,
            pending_open: None,
            shot: None,
            shot_busy: false,
            last_auto_decision: None,
            shot_error: None,
            design_viewport: 1280,
            checks: None,
            probes: None,
            annotations: Vec::new(),
            live: None,
            browse_mode: true,
            live_url: String::new(),
            browse_down: false,
            live_frozen: false,
            live_starting: false,
            live_panel: (0, 0),
            browse_move_at: None,
            live_fps: 0,
            live_fps_count: 0,
            live_fps_at: None,
            ann_drag: None,
            smart_hover: None,
            smart_candidates: Vec::new(),
            shot_generation: 0,
            ann_composite: None,
            timeline: None,
            render_busy: false,
            render_result: None,
            ffmpeg_present: None,
            review_base: String::new(),
            review_busy: None,
            review: None,
            review_task: None,
            tx,
            rx,
        }
    }
}

pub fn systems_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(b) = opaline_studio::registry::bundled_studios_root() {
        dirs.push(b.join("design-systems"));
    }
    if let Some(u) = opaline_studio::registry::user_studios_root() {
        dirs.push(u.join("design-systems"));
    }
    dirs
}

pub fn find_system(id: &str) -> Option<opaline_design::system::DesignSystem> {
    systems_dirs()
        .into_iter()
        .rev()
        .map(|d| d.join(id))
        .find(|d| d.is_dir())
        .and_then(|d| opaline_design::system::DesignSystem::load(&d).ok())
}

fn hex_color(v: &str) -> Option<cpui::Color> {
    let h = v.trim().strip_prefix('#')?;
    if h.len() == 6 {
        u32::from_str_radix(h, 16).ok().map(cpui::Color::hex)
    } else {
        None
    }
}

impl StudioState {
    pub fn load(&mut self, workspaces_root: Option<&Path>) {
        self.loaded = true;
        self.systems.clear();
        for dir in systems_dirs() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                if let Ok(sys) = opaline_design::system::DesignSystem::load(&e.path()) {
                    let swatches = opaline_design::tokens::parse_root_tokens(&sys.tokens_css)
                        .iter()
                        .filter_map(|(_, v)| hex_color(v))
                        .take(6)
                        .collect();
                    let card = SystemCard {
                        id: sys.manifest.id.clone(),
                        name: sys.manifest.name.clone(),
                        description: sys.manifest.description.clone(),
                        swatches,
                    };
                    self.systems.retain(|c| c.id != card.id);
                    self.systems.push(card);
                }
            }
        }
        if self.form_system.is_empty() {
            self.form_system = self.systems.first().map(|s| s.id.clone()).unwrap_or_default();
        }
        self.projects = workspaces_root
            .map(|r| opaline_studio::project::scan_projects(&r.join("studio")))
            .unwrap_or_default()
            .into_iter()
            .map(|p| ProjectRow { name: p.manifest.name.clone(), kind: p.manifest.kind, root: p.root })
            .collect();
    }
}

/// The studio system prompt for a workspace directory, when it is a studio
/// project — prepended to the normal working discipline by the wiring.
/// A scaffolded project (a stack in `domain`) gets the APP contract —
/// build and tests are the deliverable's proof; a legacy project keeps
/// the single-file artifact contract.
pub fn studio_prompt_for(dir: &Path) -> Option<String> {
    let project = StudioProject::open(dir).ok()?;
    match project.manifest.kind {
        ProjectKind::DesignPrototype | ProjectKind::DesignSystem => {
            let system = project.manifest.design_system.as_deref().and_then(find_system);
            let layers = match opaline_design::stack::StackSpec::from_domain(&project.manifest.domain) {
                Some(stack) => opaline_design::compose::compose_app_prompt(system.as_ref(), stack, &[], None),
                None => opaline_design::compose::compose_design_prompt(system.as_ref(), &[], None),
            };
            Some(opaline_design::compose::render(&layers))
        }
        ProjectKind::Video => Some(crate::video_tools::concat_agent_prompt()),
        ProjectKind::Game3d => Some(crate::game3d_tools::game3d_agent_prompt()),
        ProjectKind::Game => None,
    }
}

/// The preview mount id of a project root — one derivation shared by
/// mounting, poking and URL building, because three copies would drift.
pub(crate) fn studio_mount_id(root: &Path) -> String {
    slugify(&root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
}

/// The auto-shot decision, extracted pure for tests. Auto paths skip
/// silently in every negative case — the manual button is the only
/// error-reporting surface, per the studio's noise discipline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoShot {
    Shoot,
    Busy,
    NoPreview,
    DevDown,
}

/// Resolve a chromium-class browser for width-honest design shots.
/// obscura cannot do this job: its engine never rasterizes iframe content
/// into screenshots (verified 2026-12-25 — same-origin and cross-origin
/// frames capture as the frame page's solid background, byte-identical)
/// and it exposes no viewport control, so the device frame was a
/// guaranteed-blank capture at every width. Chromium headless owns the
/// honest primitive: `--window-size` IS the layout viewport — media
/// queries fire on it. Edge ships with Windows, chrome/chromium cover
/// the rest; the env override is the honesty valve everywhere else.
pub(crate) fn resolve_chromium() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("OPALINE_CHROMIUM") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    #[cfg(windows)]
    let candidates: &[&str] = &[
        r#"C:\Program Files\Google\Chrome\Application\chrome.exe"#,
        r#"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"#,
        r#"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"#,
        r#"C:\Program Files\Microsoft\Edge\Application\msedge.exe"#,
    ];
    #[cfg(target_os = "macos")]
    let candidates: &[&str] = &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates: &[&str] = &[
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ];
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}

/// The chromium headless command for one width-honest shot. Pure string
/// work — testable without a browser. `virtual-time-budget` is the
/// settle primitive: deterministic, covers the dev server's first-hit
/// compile because virtual time only advances when the page is idle.
/// The user-data-dir is a dedicated throwaway profile — NEVER the user's
/// real browser profile, which a parallel interactive chrome would also
/// lock against us.
pub(crate) fn chromium_shot_args(bin: &Path, url: &str, out_png: &Path, profile: &Path, width: u32, height: u32, budget_ms: u64) -> Vec<String> {
    [
        bin.display().to_string(),
        "--headless=new".into(),
        "--disable-gpu".into(),
        "--no-first-run".into(),
        "--disable-extensions".into(),
        "--hide-scrollbars".into(),
        format!("--user-data-dir={}", profile.display()),
        format!("--window-size={width},{height}"),
        format!("--virtual-time-budget={budget_ms}"),
        format!("--screenshot={}", out_png.display()),
        url.to_string(),
    ]
    .into_iter()
    .collect()
}

/// Parse the hook's self-test answer out of a browser_eval stdout. The
/// eval script prints either the JSON-serialized verdict object or the
/// bare token "no-hook" — obscura may surround the payload with its own
/// noise, so the object is dug out by brace span, never by whole-output
/// parse. Unknown keys pass through with their raw name: the hook is the
/// app's own contract and future keys must surface without a desktop
/// rebuild.
pub(crate) fn parse_probe_eval(stdout: &str) -> Vec<(String, bool)> {
    if stdout.contains("no-hook") {
        return vec![("студийный хук на странице".into(), false)];
    }
    let start = stdout.find('{');
    let end = stdout.rfind('}');
    let (Some(start), Some(end)) = (start, end) else { return Vec::new() };
    if end <= start {
        return Vec::new();
    }
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&stdout[start..=end]) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (key, val) in &map {
        let Some(ok) = val.as_bool() else { continue };
        if key == "hook-installed" {
            continue; // implied by the answer existing — a row would be tautology
        }
        let label = match key.as_str() {
            "tokens-imported" => "токены применены в браузере".to_string(),
            "no-horizontal-overflow" => "без горизонтального скролла".to_string(),
            other => format!("{other} (хук)"),
        };
        rows.push((label, ok));
    }
    rows
}

/// The pixel probes invert verify's death signals into panel rows: the
/// white screen of death and the monochrome stall read as FAILING rows,
/// which is how the panel's pass/fail grammar stays uniform.
pub(crate) fn pixel_probe_rows(stats: &opaline_studio::verify::PixelStats) -> Vec<(String, bool)> {
    vec![
        ("страница не пустая (пиксели)".into(), !stats.blank),
        ("не монохром — контент рендерится".into(), !stats.monochrome),
    ]
}

pub(crate) fn auto_shot_decision(stacked: bool, dev_alive: bool, preview_ready: bool, shot_busy: bool) -> AutoShot {
    if shot_busy {
        return AutoShot::Busy;
    }
    if !preview_ready {
        return AutoShot::NoPreview;
    }
    if stacked && !dev_alive {
        return AutoShot::DevDown;
    }
    AutoShot::Shoot
}

fn slugify(name: &str) -> String {
    let s: String = name
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "project".into() } else { s }
}

/// Detect smart-select candidates off-thread from the bitmap the panel
/// already holds. The pixels are public (), so the wire
/// never round-trips — and running this on the annotate flip means the
/// 80ms detection cost is paid once per intent, never per scroll frame.
pub(crate) fn detect_candidates_async(app: &mut OpalineApp) {
    let Some(wiring) = &app.wiring else { return };
    let Some((root, bmp)) = &app.studio_state.shot else { return };
    let root = root.clone();
    let (w, h) = bmp.size();
    let rgba = bmp.rgba().to_vec();
    let tx = app.studio_state.tx.clone();
    let wake = wiring.wake.clone();
    wiring.tokio.spawn(async move {
        let candidates = tokio::task::spawn_blocking(move || crate::smart_select::detect_candidates(&rgba, w as usize, h as usize))
            .await
            .unwrap_or_default();
        let _ = tx.send(StudioEvent::CandidatesDetected(root, candidates));
        wake();
    });
}

/// The freeze doctrine, edge-triggered: annotations pin coordinates to
/// the page, so while even one exists the live stream must not move the
/// page under them — the live equivalent of the static path's auto-shot
/// freeze. Steady state costs nothing: the command fires only on the
/// empty↔non-empty transition.
/// The freeze predicate, pure for the test seam: frozen only means
/// annotate mode with marks on the page. Browse mode is never frozen —
/// keying on annotation EXISTENCE was the stuck-mode bug: one mark
/// stopped the stream forever, browse clicks navigated a page whose
/// frames never came back, and the whole panel read as dead.
pub(crate) fn live_freeze_wanted(has_annotations: bool, browse_mode: bool) -> bool {
    has_annotations && !browse_mode
}

pub(crate) fn sync_live_freeze(st: &mut StudioState) {
    let want_frozen = live_freeze_wanted(!st.annotations.is_empty(), st.browse_mode);
    if st.live_frozen == want_frozen {
        return;
    }
    if let Some(live) = &st.live {
        let _ = live.cmd.send(opaline_studio::live::LiveCommand::SetFrozen(want_frozen));
        st.live_frozen = want_frozen;
    } else {
        st.live_frozen = false;
    }
}

impl OpalineApp {
    /// Create a studio project as a real workspace and hand the brief to its
    /// agent as the first message.
    pub(crate) fn create_studio_project(&mut self) {
        let Some(wiring) = &self.wiring else {
            self.studio_state.status = "рантайм ещё не готов".into();
            return;
        };
        let name = self.studio_state.form_name.trim().to_string();
        if name.is_empty() {
            self.studio_state.status = "Нужно название проекта".into();
            return;
        }
        let kind_sel = self.studio_state.form_kind;
        let video = kind_sel == 1;
        let game3d = kind_sel == 2;
        let base = wiring.workspaces_root.join("studio");
        let slug = slugify(&name);
        let mut root = base.join(&slug);
        let mut n = 2;
        while root.exists() {
            root = base.join(format!("{slug}-{n}"));
            n += 1;
        }
        let kind = if video {
            ProjectKind::Video
        } else if game3d {
            ProjectKind::Game3d
        } else {
            ProjectKind::DesignPrototype
        };
        let mut manifest = ProjectManifest::new(kind, &name);
        let mut stack: Option<opaline_design::stack::StackSpec> = None;
        if !video && !game3d {
            if !self.studio_state.form_system.is_empty() {
                manifest.design_system = Some(self.studio_state.form_system.clone());
            }
            // The stack chosen in the hub form rides in the domain — the
            // scaffold and the app prompt both read it from there.
            let spec = opaline_design::stack::StackSpec {
                frontend: opaline_design::stack::Frontend::parse(&self.studio_state.form_frontend)
                    .unwrap_or(opaline_design::stack::Frontend::Solid),
                backend: opaline_design::stack::Backend::parse(&self.studio_state.form_backend)
                    .unwrap_or(opaline_design::stack::Backend::None),
            };
            spec.into_domain(&mut manifest.domain);
            stack = Some(spec);
        }
        if let Err(e) = StudioProject::create(&root, manifest) {
            self.studio_state.status = format!("не удалось создать проект: {e:#}");
            return;
        }
        if video {
            let _ = std::fs::create_dir_all(root.join("media"));
        }
        if game3d {
            let _ = std::fs::create_dir_all(root.join("objects"));
        }
        let Some(ws_id) = self.insert_chat_workspace(&name, &root) else { return };
        self.refresh_fleet();
        let brief = self.studio_state.form_brief.trim().to_string();
        self.studio_state.form_name.clear();
        self.studio_state.form_brief.clear();
        self.studio_state.status.clear();
        self.studio_state.loaded = false;
        self.studio = None;
        self.view_mode = crate::app::ViewMode::Chat;
        self.inspector_pref = Some(true);
        self.switch_workspace_now(&ws_id);
        let first = if game3d {
            format!(
                "Новый game3d-проект «{name}».

{}

Объекты — .object.json в objects/, скрытое дерево движка собирает студия. Начни с композиции первого объекта.",
                if brief.is_empty() { "Бриф будет следующим сообщением." } else { brief.as_str() }
            )
        } else if video {
            format!(
                "Новый видеопроект «{name}».\n\n{}\n\nМедиа лежат в папке media/ (если её пополнят). Собери монтаж через video_* инструменты: video_read → video_import_media → video_add_clips → video_preview → video_save. timeline.json — legacy-формат старой ffmpeg-студии, живой проект Concat его не читает.",
                if brief.is_empty() { "Бриф будет следующим сообщением." } else { brief.as_str() }
            )
        } else {
            let system = self.studio_state.systems.iter().find(|s| Some(&s.id) == Some(&self.studio_state.form_system)).map(|s| s.name.clone()).unwrap_or_default();
            // The scaffold runs NOW — the agent starts on a compiled
            // skeleton, not an empty directory, so its first turn is real
            // work rather than toolchain setup.
            let scaffolded = match (stack, self.fleet_workspaces.iter().find(|w| w.id == ws_id)) {
                (Some(spec), Some(ws)) => {
                    let port = u16::try_from(ws.port).unwrap_or(4100);
                    match self.scaffold_into(&root, spec, port) {
                        Ok(()) => true,
                        Err(e) => {
                            self.studio_state.status = format!("скелет не поднялся: {e:#}");
                            false
                        }
                    }
                }
                _ => false,
            };
            let scaffold_note = if scaffolded {
                "Скелет уже поднят (src/, package.json, тесты) — работай на нём: `npm install` → реализуй бриф → `npm run build` и `npm test` зелёные → превью.\n\n"
            } else {
                "Скелет ещё не поднят — подними его кнопкой «Поднять проект» в режиме Дизайн.\n\n"
            };
            format!(
                "Новый дизайн-проект «{name}» в системе {system}.\n\n{scaffold_note}{}\n",
                if brief.is_empty() { "Бриф будет следующим сообщением." } else { brief.as_str() }
            )
        };
        if self.active_control().is_some() {
            self.input = first;
            self.send_input(false);
        } else {
            self.input = first;
        }
    }

    /// Generate the compiled skeleton into the project directory. The
    /// report lands in the transcript (system line) and the run-panel
    /// config reloads — opaline.json now exists.
    fn scaffold_into(&mut self, root: &Path, spec: opaline_design::stack::StackSpec, port: u16) -> anyhow::Result<()> {
        let system = {
            let project = StudioProject::open(root)?;
            project.manifest.design_system.as_deref().and_then(find_system)
        };
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "project".into());
        opaline_design::scaffold::scaffold(root, spec, system.as_ref(), &name, u16::try_from(port).unwrap_or(4100))?;
        if let Some(host) = self.hosts.get_mut(&self.active_workspace) {
            host.project_config = opaline_fleet::scripts::load(Path::new(root), Path::new(root));
        }
        Ok(())
    }

    /// The design view's "Поднять проект": the pickers carry the stack;
    /// the manifest records it, the scaffold lands, the driver rebuilds
    /// (the system prompt becomes the app contract).
    pub(crate) fn scaffold_design_project(&mut self) {
        let root = self.workspace_path.clone();
        if opaline_design::scaffold::is_scaffolded(&root) {
            self.studio_state.status = "скелет уже поднят".into();
            return;
        }
        let Ok(mut project) = StudioProject::open(&root) else { return };
        let spec = opaline_design::stack::StackSpec {
            frontend: opaline_design::stack::Frontend::parse(&self.studio_state.form_frontend)
                .unwrap_or(opaline_design::stack::Frontend::Solid),
            backend: opaline_design::stack::Backend::parse(&self.studio_state.form_backend)
                .unwrap_or(opaline_design::stack::Backend::None),
        };
        spec.into_domain(&mut project.manifest.domain);
        if let Err(e) = std::fs::write(
            root.join(opaline_studio::project::MANIFEST_FILE),
            serde_json::to_string_pretty(&project.manifest).unwrap_or_default(),
        ) {
            self.studio_state.status = format!("манифест не записан: {e:#}");
            return;
        }
        let port = self
            .fleet_workspaces
            .iter()
            .find(|w| w.id == self.active_workspace)
            .map(|w| u16::try_from(w.port).unwrap_or(4100))
            .unwrap_or(4100u16);
        match self.scaffold_into(&root, spec, port) {
            Ok(()) => {
                self.studio_state.status.clear();
                self.items.push(crate::transcript::DisplayItem::System {
                    text: "скелет поднят — npm install, затем dev/build/test в панели «Запуск»".into(),
                });
                self.scroll_needed = true;
                let session = self.session_id.clone();
                self.switch_session(session);
            }
            Err(e) => {
                self.studio_state.status = format!("не удалось поднять скелет: {e:#}");
            }
        }
    }

    /// The design view's shot: a real browser screenshot of the site —
    /// wrapped in the device frame so the viewport width is honest (media
    /// queries fire). Stacked projects shoot the DEV server (its port is
    /// baked into the scripts); legacy prototypes shoot the preview
    /// server's mounted copy.
    pub(crate) fn design_shot(&mut self, root: &Path) {
        self.ensure_preview();
        let stacked = StudioProject::open(root)
            .ok()
            .and_then(|p| opaline_design::stack::StackSpec::from_domain(&p.manifest.domain));
        let viewport = self.studio_state.design_viewport;
        let target = match stacked {
            Some(_) => {
                let port = self
                    .fleet_workspaces
                    .iter()
                    .find(|w| w.id == self.active_workspace)
                    .map(|w| w.port)
                    .unwrap_or(4100);
                format!("http://127.0.0.1:{port}/")
            }
            None => match self.preview_url(root) {
                Some(url) => url,
                None => {
                    self.studio_state.shot_error =
                        Some("сервер превью запускается — повторите через секунду".into());
                    return;
                }
            },
        };
        // The preview server must still exist — the SSE reload channel
        // lives on it — but the shot itself no longer rides the frame:
        // chromium constrains the viewport honestly on the raw target.
        if self.studio_state.preview.is_none() {
            self.studio_state.shot_error = Some("сервер превью запускается — повторите через секунду".into());
            return;
        }
        // The live browser owns the panel when chromium exists — one
        // persistent page instead of a dead capture per decision. Static
        // stays the fallback for browserless machines, honestly degraded.
        if self.ensure_live(&target, viewport) {
            // Viewport switching in live mode is a CDP call, not a respawn.
            if let Some(live) = &self.studio_state.live {
                let _ = live.cmd.send(opaline_studio::live::LiveCommand::SetViewport { width: viewport, height: 844 });
            }
            return;
        }
        self.shoot_url(target.clone(), root.to_path_buf(), stacked.is_some(), target, viewport);
    }

    /// The legacy prototype's shot (kept for the inspector panel).
    fn take_screenshot(&mut self, root: PathBuf) {
        self.ensure_preview();
        let Some(url) = self.preview_url(&root) else {
            self.studio_state.shot_error = Some("сервер превью запускается — повторите через секунду".into());
            return;
        };
        let width = self.studio_state.design_viewport;
        self.shoot_url(url.clone(), root, false, url, width);
    }

    /// Spawn-or-reuse the live browser and point it at the design target.
    /// Everything happens inside the wiring runtime: the UI thread has
    /// no reactor, and tokio::spawn outside one is a hard panic — that
    /// was the «Запустить dev» crash, because dev-alive edge-triggers
    /// this path. The browser IS the shot pipeline once it exists; the
    /// static path stays the honest degradation for chromium-less hosts.
    /// Returns true when the live path owns the panel.
    pub(crate) fn ensure_live(&mut self, url: &str, width: u32) -> bool {
        if self.studio_state.live.is_some() || self.studio_state.live_starting {
            return true;
        }
        let Some(wiring) = &self.wiring else { return false };
        let Some(chromium) = opaline_studio::live::resolve_chromium() else { return false };
        self.studio_state.live_starting = true;
        let root = self.workspace_path.clone();
        let url = url.to_string();
        let tx = self.studio_state.tx.clone();
        let wake = wiring.wake.clone();
        let height = 844u32; // matches the static path's frame height; the
        // viewport is a browser window — the page scrolls inside it for
        // real, so height is a preference, never a clip.
        wiring.tokio.spawn(async move {
            let spawned = opaline_studio::live::spawn_live_browser(&chromium, width, height).await;
            let (browser, events) = match spawned {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = tx.send(StudioEvent::LiveClosed(root, format!("{e} — снимаю статикой")));
                    wake();
                    return;
                }
            };
            let _ = browser.cmd.send(opaline_studio::live::LiveCommand::Navigate(url.clone()));
            // The bridge: decode frames OFF the UI thread (jpeg decode at
            // scroll rate is real work) and re-emit as studio events —
            // the panel's bitmap path stays exactly the one the static
            // shots built, annotations and compositing untouched.
            let bridge_tx = tx.clone();
            let bridge_root = root.clone();
            let bridge_wake = wake.clone();
            tokio::spawn(async move {
                let mut events = events;
                let mut pending: Option<opaline_studio::live::LiveEvent> = None;
                loop {
                    // Frame coalescing — the scroll-lag fix. Wheeling
                    // produces damage faster than a CPU rasterizer can
                    // paint it, and the bridge used to decode every frame
                    // the wire delivered: ten queued frames meant ten
                    // jpeg decodes and ten repaints for nine frames
                    // nobody would ever see. Only the newest pixels exist
                    // — drain the burst, keep the tail. A non-frame event
                    // interrupts the drain into a one-deep stash that the
                    // loop head picks up FIRST, so wire order survives:
                    // the frame burst collapses, nothing else reorders.
                    let mut ev = match pending.take() {
                        Some(stashed) => stashed,
                        None => match events.recv().await {
                            Some(e) => e,
                            None => break,
                        },
                    };
                    if matches!(ev, opaline_studio::live::LiveEvent::Frame { .. }) {
                        while let Ok(newer) = events.try_recv() {
                            if matches!(newer, opaline_studio::live::LiveEvent::Frame { .. }) {
                                ev = newer;
                            } else {
                                pending = Some(newer);
                                break;
                            }
                        }
                    }
                    match ev {
                        opaline_studio::live::LiveEvent::Frame { jpeg } => {
                            let decoded = tokio::task::spawn_blocking(move || {
                                image::load_from_memory(&jpeg)
                                    .map(|img| {
                                        let rgba = img.to_rgba8();
                                        let (width, height) = rgba.dimensions();
                                        ShotPayload { width, height, rgba: rgba.into_raw(), candidates: Vec::new() }
                                    })
                                    .ok()
                            })
                            .await;
                            if let Ok(Some(payload)) = decoded {
                                if bridge_tx.send(StudioEvent::LiveFrame(bridge_root.clone(), payload)).is_err() {
                                    return;
                                }
                            }
                        }
                        opaline_studio::live::LiveEvent::Navigated(url) => {
                            let _ = bridge_tx.send(StudioEvent::LiveNavigated(bridge_root.clone(), url));
                        }
                        opaline_studio::live::LiveEvent::Closed(why) => {
                            let _ = bridge_tx.send(StudioEvent::LiveClosed(bridge_root.clone(), why));
                            return;
                        }
                    }
                    bridge_wake();
                }
            });
            let _ = tx.send(StudioEvent::LiveReady(Box::new(browser)));
            let _ = tx.send(StudioEvent::LiveNavigated(root, url));
            wake();
        });
        true
    }

    /// One browser screenshot job, shared by both preview paths. The wait
    /// is longer for dev servers: the first request after `npm run dev`
    /// compiles the site. `probe_url` is the RAW target — never the device
    /// frame — because the hook lives in the inner page and the frame
    /// would measure its own chrome instead of the design.
    fn shoot_url(&mut self, url: String, root: PathBuf, dev_server: bool, probe_url: String, width: u32) {
        let Some(wiring) = &self.wiring else { return };
        let Some(host) = self.hosts.get(&self.active_workspace) else { return };
        let store = host.store.clone();
        self.studio_state.shot_busy = true;
        self.studio_state.shot_error = None;
        let tx = self.studio_state.tx.clone();
        let wake = wiring.wake.clone();
        wiring.tokio.spawn(async move {
            use opaline_tools::Tool;
            let mut ctx = opaline_tools::ToolContext {
                cwd: root.clone(),
                session_id: "studio-shot".into(),
                turn_seq: 0,
                evidence: opaline_storage::EvidenceStore::new(store),
                derived_from_untrusted: false,
                process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
            };
            // Width-honest capture: chromium's --window-size IS the layout
            // viewport, media queries fire on it. obscura stays the fallback
            // — honestly degraded: natural 1280 at every switcher position,
            // because its engine exposes no viewport control at all.
            let chromium = resolve_chromium();
            let r: Result<Vec<u8>, String> = if let Some(bin) = chromium {
                let tmp = std::env::temp_dir().join("opaline-design-shots");
                let _ = std::fs::create_dir_all(&tmp);
                let png = tmp.join(format!("shot-{}.png", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)));
                let profile = tmp.join("chrome-profile");
                let budget: u64 = if dev_server { 8000 } else { 3000 };
                let args = chromium_shot_args(&bin, &url, &png, &profile, width, 844, budget);
                let program = args[0].clone();
                let argv: Vec<String> = args[1..].to_vec();
                let run = tokio::task::spawn_blocking(move || {
                    std::process::Command::new(program).args(&argv).output()
                })
                .await;
                match run {
                    Ok(Ok(o)) if png.exists() => {
                        let bytes = std::fs::read(&png).map_err(|e| e.to_string());
                        let _ = std::fs::remove_file(&png);
                        if !o.status.success() && bytes.is_err() {
                            Err(format!("chromium shot failed: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>()))
                        } else {
                            bytes
                        }
                    }
                    Ok(Ok(_)) => Err("chromium не написал снимок".into()),
                    Ok(Err(e)) => Err(format!("chromium не запустился: {e}")),
                    Err(e) => Err(format!("chromium задача: {e}")),
                }
            } else {
                let wait = if dev_server { 4.0 } else { 1.2 };
                let out = opaline_tools::browser::BrowserScreenshot
                    .execute(serde_json::json!({"url": url, "wait": wait, "return_image": true}), &mut ctx)
                    .await;
                match out {
                    Ok(o) if !o.images.is_empty() => {
                        use base64::Engine;
                        base64::engine::general_purpose::STANDARD.decode(&o.images[0].1).map_err(|e| e.to_string())
                    }
                    Ok(o) => Err(o.content.chars().take(300).collect()),
                    Err(e) => Err(format!("{e:#}")),
                }
            };
            // Browser probes ride a successful capture: the panel's
            // verdicts are about the page the shot proves exists. A failed
            // shot means an unreachable page — probing it would only
            // restate the death the shot error already owns.
            let mut probe_rows: Vec<(String, bool)> = Vec::new();
            if let Ok(png) = &r {
                if let Ok(img) = image::load_from_memory(png) {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    let stats = opaline_studio::verify::analyze_pixels(rgba.as_raw(), w as usize, h as usize);
                    probe_rows.extend(pixel_probe_rows(&stats));
                }
                // The hook's self-tests — evaluated on the RAW page in a
                // second browser pass. The completion value is the object
                // itself: obscura serializes it as bare JSON (verified
                // live), and the missing-hook path prints the bare token.
                let script = r#"window.__ostudio&&window.__ostudio.runSelfTests?window.__ostudio.runSelfTests():"no-hook""#;
                let eval = opaline_tools::browser::BrowserEval
                    .execute(serde_json::json!({"url": probe_url, "script": script}), &mut ctx)
                    .await;
                if let Ok(o) = eval {
                    probe_rows.extend(parse_probe_eval(&o.content));
                }
            }
            // Decode + detect in the worker — the UI thread never pays
            // a pointer-rate or turn-rate hitch for pixel work.
            let r = r.map(|png| {
                let decoded = image::load_from_memory(&png)
                    .map_err(|e| format!("png decode: {e}"))?
                    .to_rgba8();
                let (width, height) = decoded.dimensions();
                let rgba = decoded.into_raw();
                let candidates = crate::smart_select::detect_candidates(&rgba, width as usize, height as usize);
                Ok(ShotPayload { width, height, rgba, candidates })
            }).and_then(|inner| inner);
            let _ = tx.send(StudioEvent::Shot(root.clone(), r));
            if !probe_rows.is_empty() {
                let _ = tx.send(StudioEvent::Probes(root, probe_rows));
            }
            wake();
        });
    }

    /// Whether the workspace's dev server is alive by the run panel's own
    /// snapshot — the same truth the user sees, never a parallel guess.
    fn dev_server_alive(&self) -> bool {
        self.hosts
            .get(&self.active_workspace)
            .map(|h| h.run_snapshot.iter().any(|(n, alive, _)| n == "dev" && *alive))
            .unwrap_or(false)
    }

    /// The after-turn studio ritual: the browser preview reloads itself
    /// and the center panel re-shoots, so the user watches the design
    /// move in the agent's rhythm without touching anything. Every skip
    /// is silent — auto paths never surface errors; the manual button
    /// owns the honest error reporting.
    pub(crate) fn studio_after_turn(&mut self) {
        let root = self.workspace_path.clone();
        let Ok(project) = StudioProject::open(&root) else { return };
        if !matches!(project.manifest.kind, ProjectKind::DesignPrototype | ProjectKind::DesignSystem) {
            return;
        }
        // Live-reload: pages the user opened in a real browser refresh on
        // the poke. Costs nothing with zero listeners — the broadcast
        // simply has no receivers.
        if let Some(server) = &self.studio_state.preview {
            server.poke_reload(&studio_mount_id(&root));
        }
        let stacked = opaline_design::stack::StackSpec::from_domain(&project.manifest.domain).is_some();
        let decision = auto_shot_decision(
            stacked,
            self.dev_server_alive(),
            self.studio_state.preview.is_some(),
            self.studio_state.shot_busy,
        );
        // The freeze: annotating a moving target would silently invalidate
        // every coordinate the user already placed. The poke still rides —
        // browser previews are not the thing being annotated.
        if decision == AutoShot::Shoot && self.studio_state.annotations.is_empty() {
            self.design_shot(&root);
        }
    }

    /// Switch the design system of the open project: the manifest updates,
    /// a scaffolded app's tokens.css is rewritten from the new contract —
    /// the site re-skins without the agent touching a line — and the
    /// driver rebuilds so the prompt carries the new system's voice.
    pub(crate) fn switch_design_system(&mut self, id: &str) {
        let root = self.workspace_path.clone();
        let Ok(mut project) = StudioProject::open(&root) else { return };
        project.manifest.design_system = Some(id.to_string());
        if let Err(e) = std::fs::write(
            root.join(opaline_studio::project::MANIFEST_FILE),
            serde_json::to_string_pretty(&project.manifest).unwrap_or_default(),
        ) {
            self.studio_state.status = format!("манифест не записан: {e:#}");
            return;
        }
        let system = find_system(id);
        if opaline_design::scaffold::is_scaffolded(&root) {
            let tokens = system
                .as_ref()
                .map(|s| {
                    format!(
                        "/* {} — the :root contract, generated from the design system.\n   Every component references var(--…); a raw hex here is a\n   contract violation the inspector flags. */\n{}\n",
                        s.manifest.name,
                        s.root_block()
                    )
                })
                .unwrap_or_else(|| "/* Unbranded project — the system failed to load. */\n".into());
            if let Err(e) = std::fs::write(root.join("src/tokens.css"), tokens) {
                self.studio_state.status = format!("tokens не переписаны: {e:#}");
                return;
            }
        }
        self.studio_state.checks = None;
        self.items.push(crate::transcript::DisplayItem::System {
            text: format!("дизайн-система переключена на {id} — скелет перекрашен, промпт пересобран"),
        });
        self.scroll_needed = true;
        let session = self.session_id.clone();
        self.switch_session(session);
    }

    /// Start the preview server once, in the background.
    pub(crate) fn ensure_preview(&mut self) {
        if self.studio_state.preview.is_some() || self.studio_state.preview_starting {
            return;
        }
        let Some(wiring) = &self.wiring else { return };
        self.studio_state.preview_starting = true;
        let tx = self.studio_state.tx.clone();
        let wake = wiring.wake.clone();
        wiring.tokio.spawn(async move {
            let r = opaline_studio::preview::PreviewServer::start().await.map(Arc::new).map_err(|e| format!("{e:#}"));
            let _ = tx.send(StudioEvent::Preview(r));
            wake();
        });
    }

    fn preview_url(&mut self, root: &Path) -> Option<String> {
        let server = self.studio_state.preview.clone()?;
        let id = studio_mount_id(root);
        let _ = server.mount(&id, root.to_path_buf());
        Some(format!("{}index.html", server.project_url(&id)))
    }

    fn start_render(&mut self, root: PathBuf) {
        let Some(wiring) = &self.wiring else { return };
        self.studio_state.render_busy = true;
        self.studio_state.render_result = None;
        let tx = self.studio_state.tx.clone();
        let wake = wiring.wake.clone();
        wiring.tokio.spawn(async move {
            let r = async {
                let timeline = opaline_video::agent::load_project_timeline(&root)?;
                let out = root.join("render.mp4");
                let compiled = opaline_video::compile::compile(&timeline, &out)?;
                opaline_video::ffmpeg::run(compiled.args).await?;
                let facts = opaline_video::verify::facts(&out)?;
                anyhow::Ok(format!(
                    "{} · {}×{} · {:.1} с",
                    out.display(),
                    facts.width,
                    facts.height,
                    facts.duration_seconds
                ))
            }
            .await
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(StudioEvent::Rendered(root, r));
            wake();
        });
    }

    fn start_review(&mut self) {
        let Some(wiring) = &self.wiring else { return };
        let Some((provider_id, model)) = self.selection.clone() else {
            self.studio_state.review = Some(Err("не выбрана модель — выберите провайдера в композере".into()));
            return;
        };
        let Some(entry) = self.config.provider(&provider_id).cloned() else { return };
        let Some(provider) = crate::wiring::build_provider(&entry, &self.config) else {
            self.studio_state.review = Some(Err("провайдер не собран — проверьте ключ в настройках".into()));
            return;
        };
        let review_ctx = entry.context_window_bytes();
        let Some(host) = self.hosts.get(&self.active_workspace) else { return };
        let workspace = self.workspace_path.clone();
        let base = if self.studio_state.review_base.trim().is_empty() {
            opaline_fleet::git::default_branch(&workspace).unwrap_or_else(|| "HEAD".into())
        } else {
            self.studio_state.review_base.trim().to_string()
        };
        let store = host.store.clone();
        self.studio_state.review_busy = Some(Instant::now());
        self.studio_state.review = None;
        // A replacement review aborts its predecessor — the old panel's
        // verdict would be about the same diff superseded, and its tokens
        // are pure burn from here.
        if let Some(task) = self.studio_state.review_task.take() {
            task.abort();
        }
        let tx = self.studio_state.tx.clone();
        let wake = wiring.wake.clone();
        let task = wiring.tokio.spawn(async move {
            let r = async {
                let (diff, truncated) = opaline_core::compute_diff(&workspace, &base, 120_000)?;
                if diff.trim().is_empty() {
                    anyhow::bail!("Нечего ревьюить — изменений относительно {base} нет");
                }
                let tools: Vec<Arc<dyn opaline_tools::Tool>> = vec![
                    Arc::new(opaline_tools::fs::ReadFile),
                    Arc::new(opaline_tools::fs::ListDir),
                    Arc::new(opaline_tools::search::Grep),
                    Arc::new(opaline_tools::search::Glob),
                ];
                let runtime = Arc::new(opaline_core::AgentRuntime::new(
                    provider,
                    tools,
                    store,
                    opaline_core::PermissionEngine::new(opaline_core::PermissionMode::ReadOnly),
                    Arc::new(opaline_core::ApproveAll),
                    model,
                    workspace.clone(),
                )
                .with_context_window_opt(review_ctx));
                // O5-06: deterministic scan feeds the panel — admitted
                // findings pass the unmodified evidence gate, the rest
                // rides the report's out-of-diff section
                let changed: Vec<String> = opaline_core::diff_new_side_lines(&diff).keys().cloned().collect();
                let sec = opaline_tools::sec_scan_static::scan_for_review(&workspace, &changed).await;
                let outcome = opaline_core::run_panel(runtime, None, &diff, truncated, sec).await;
                let dir = workspace.join(".opaline").join("reviews");
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(dir.join(format!("review-{}.md", crate::app::now_id())), &outcome.markdown);
                anyhow::Ok(outcome)
            }
            .await
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(StudioEvent::Review(r));
            wake();
        });
        self.studio_state.review_task = Some(task);
    }

    /// Drain background results; called once per frame.
    pub(crate) fn poll_studio(&mut self) {
        while let Ok(ev) = self.studio_state.rx.try_recv() {
            match ev {
                StudioEvent::Preview(r) => {
                    self.studio_state.preview_starting = false;
                    match r {
                        Ok(s) => {
                            self.studio_state.preview = Some(s);
                            if let Some(root) = self.studio_state.pending_open.take() {
                                if let Some(url) = self.preview_url(&root) {
                                    crate::wiring::open_in_browser(&url);
                                }
                            }
                            // The server arriving is the first moment a
                            // shot can ever succeed — fire it for design
                            // workspaces that have none, so the panel is
                            // alive on open without waiting for a turn.
                            let root = self.workspace_path.clone();
                            if self.studio_state.shot.is_none() {
                                if let Ok(p) = StudioProject::open(&root) {
                                    if matches!(p.manifest.kind, ProjectKind::DesignPrototype | ProjectKind::DesignSystem) {
                                        let stacked = opaline_design::stack::StackSpec::from_domain(&p.manifest.domain).is_some();
                                        if auto_shot_decision(stacked, self.dev_server_alive(), true, self.studio_state.shot_busy) == AutoShot::Shoot {
                                            self.design_shot(&root);
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => self.studio_state.shot_error = Some(format!("сервер превью: {e}")),
                    }
                }
                StudioEvent::CandidatesDetected(root, candidates) => {
                    // Only adopt if the bitmap has not moved on since —
                    // a generation mismatch means the detection describes
                    // a page the user no longer sees.
                    let current = self.studio_state.shot.as_ref().map(|(r, _)| r == &root).unwrap_or(false);
                    if current {
                        self.studio_state.smart_candidates = candidates;
                    }
                }
                StudioEvent::LiveReady(browser) => {
                    self.studio_state.live = Some(*browser);
                    self.studio_state.live_starting = false;
                    self.studio_state.shot_error = None;
                }
                StudioEvent::LiveFrame(root, payload) => {
                    // The live path updates pixels only: candidates and
                    // annotations describe settled truth, not scroll-rate
                    // ephemera. Generation still bumps — the composite
                    // cache keys on it.
                    if let Some(bmp) = cpui::Bitmap::from_rgba(payload.width, payload.height, payload.rgba) {
                        self.studio_state.shot_generation += 1;
                        self.studio_state.shot = Some((root, bmp));
                        self.studio_state.shot_error = None;
                        let st = &mut self.studio_state;
                        st.live_fps_count += 1;
                        match st.live_fps_at {
                            Some(at) if at.elapsed().as_secs() >= 1 => {
                                st.live_fps = st.live_fps_count;
                                st.live_fps_count = 0;
                                st.live_fps_at = Some(std::time::Instant::now());
                            }
                            None => st.live_fps_at = Some(std::time::Instant::now()),
                            _ => {}
                        }
                    }
                }
                StudioEvent::LiveNavigated(_root, url) => {
                    self.studio_state.live_url = url;
                    // The document is gone — every coordinate died with it.
                    if !self.studio_state.annotations.is_empty() {
                        self.studio_state.annotations.clear();
                        self.studio_state.ann_drag = None;
                    }
                }
                StudioEvent::LiveClosed(_root, why) => {
                    self.studio_state.live_starting = false;
                    // Drop the dead handle so the next decision respawns
                    // or degrades to static. No retry storm: respawn is
                    // edge-triggered exactly like the static auto-shot.
                    self.studio_state.live = None;
                    self.studio_state.shot_error = Some(format!("живой браузер умер: {why}"));
                }
                StudioEvent::Shot(root, r) => {
                    self.studio_state.shot_busy = false;
                    match r.and_then(|p| {
                        cpui::Bitmap::from_rgba(p.width, p.height, p.rgba)
                            .map(|bmp| (bmp, p.candidates))
                            .ok_or_else(|| "пиксели снимка повреждены".to_string())
                    }) {
                        Ok((bmp, candidates)) => {
                            self.studio_state.shot_generation += 1;
                            self.studio_state.smart_candidates = candidates;
                            self.studio_state.smart_hover = None;
                            self.studio_state.shot = Some((root, bmp));
                        }
                        Err(_) => self.studio_state.shot_error = Some("снимок не получен — установлен ли браузер (opaline browser-install)?".into()),
                    }
                }
                StudioEvent::Probes(root, rows) => {
                    self.studio_state.probes = Some((root, rows));
                }
                StudioEvent::Rendered(root, r) => {
                    self.studio_state.render_busy = false;
                    self.studio_state.render_result = Some((root, r));
                }
                StudioEvent::Review(r) => {
                    self.studio_state.review_busy = None;
                    self.studio_state.review = Some(r);
                }
            }
        }
    }
}

// ───────────────────────────── pages ─────────────────────────────

pub fn studio_page(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents, page: StudioPage) {
    match page {
        StudioPage::Hub => hub(ui, app, it),
        StudioPage::Review => review_page(ui, app),
    }
}

fn hub(ui: &mut Ui<'_>, app: &mut OpalineApp, it: &mut Intents) {
    if !app.studio_state.loaded {
        let root = app.wiring.as_ref().map(|w| w.workspaces_root.clone());
        app.studio_state.load(root.as_deref());
    }
    let tk = tokens(ui);
    let t = ui.theme();
    let mut create = false;
    let mut open_project: Option<PathBuf> = None;
    ui.scroll().w_fill().h_fill().children(|ui| {
        ui.row().w_fill().justify_center().px(28).py(26).children(|ui| {
            ui.column().w_fill().max_w(960).gap(14).children(|ui| {
                ui.column().gap(4).children(|ui| {
                    ui.text("Студии").text_size(24).font_semibold();
                    ui.text("Дизайн и видео — проекты-workspace со своим агентом, превью и проверками.")
                        .text_sm()
                        .text_color(t.muted_foreground);
                });

                // ── New project ──
                let st = &mut app.studio_state;
                ui.column()
                    .w_fill()
                    .p(16)
                    .gap(12)
                    .rounded(14)
                    .bg(t.surface)
                    .border(1, t.border)
                    .children(|ui| {
                        ui.row().w_fill().gap(10).items_center().children(|ui| {
                            ui.text("Новый проект").font_semibold();
                            ui.spacer();
                            let mut kind_sel = st.form_kind;
                            ui.segmented(&mut kind_sel).small().aria_label("Тип проекта").children(|g| {
                                g.item(0u8, "Дизайн").icon(IconName::Palette);
                                g.item(1u8, "Видео").icon(IconName::Film);
                                g.item(2u8, "Игра").icon(IconName::Package);
                            });
                            st.form_kind = kind_sel;
                        });
                        ui.field("Название").children(|ui| {
                            ui.text_input(&mut st.form_name).w_fill().placeholder(match st.form_kind {
                                1 => "например: трейлер meteor-shower",
                                2 => "например: breaking-mirror",
                                _ => "например: лендинг журнала",
                            });
                        });
                        if st.form_kind == 0 {
                            ui.text("Дизайн-система").text_sm().font_medium();
                            if st.systems.is_empty() {
                                ui.text("Дизайн-систем не найдено (studios/design-systems).").text_size(12).text_color(tk.warning);
                            }
                            ui.grid(220).w_fill().gap(10).children(|ui| {
                                for sys in &st.systems {
                                    let selected = st.form_system == sys.id;
                                    let (_, resp) = ui
                                        .column()
                                        .w_fill()
                                        .p(12)
                                        .gap(8)
                                        .rounded(10)
                                        .border(if selected { 2 } else { 1 }, if selected { tk.accent } else { t.border })
                                        .hover(|s| s.bg(tk.hover))
                                        .children_with_response(|ui| {
                                            ui.row().gap(4).children(|ui| {
                                                for c in &sys.swatches {
                                                    let c = *c;
                                                    ui.canvas(22, 22).paint(move |p| {
                                                        p.rounded(cpui::Rect::new(0.0, 0.0, 22.0, 22.0), 6.0, c);
                                                    });
                                                }
                                            });
                                            ui.text(&sys.name).text_sm().font_semibold();
                                            if !sys.description.is_empty() {
                                                ui.text(&sys.description).text_size(12).text_color(tk.faint).line_clamp(2);
                                            }
                                        });
                                    if resp.clicked() {
                                        st.form_system = sys.id.clone();
                                    }
                                }
                            });
                        }
                        // The stack the app compiles on — the picker IS the
                        // product decision: SolidJS recommended, the user
                        // overrides; the backend joins the dev scripts.
                        // Video projects have no frontend stack.
                        if st.form_kind == 0 {
                        ui.row().w_fill().gap(10).children(|ui| {
                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.text("Фронтенд").text_size(12).text_color(tk.faint);
                                let mut fe = st.form_frontend.clone();
                                let options: Vec<(String, String)> = opaline_design::stack::StackSpec::FRONTENDS
                                    .iter()
                                    .map(|f| (f.slug().to_string(), f.label().to_string()))
                                    .collect();
                                ui.select(&mut fe, &options).small().w_fill();
                                st.form_frontend = fe;
                            });
                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.text("Бэкенд").text_size(12).text_color(tk.faint);
                                let mut be = st.form_backend.clone();
                                let be_options: Vec<(String, String)> = opaline_design::stack::StackSpec::BACKENDS
                                    .iter()
                                    .map(|b| (b.slug().to_string(), b.label().to_string()))
                                    .collect();
                                ui.select(&mut be, &be_options).small().w_fill();
                                st.form_backend = be;
                            });
                        });
                        }
                        ui.field("Бриф").children(|ui| {
                            ui.textarea(&mut st.form_brief)
                                .w_fill()
                                .multiline(3)
                                .max_rows(8)
                                .placeholder(match st.form_kind {
                                    1 => "Что за ролик, длительность, настроение, какие медиа использовать…",
                                    2 => "Что за мир, камера, какие объекты, какие действия («сделать разрушаемым»)…",
                                    _ => "Что за страница, для кого, какие секции, тон…",
                                });
                        });
                        ui.row().w_fill().gap(10).items_center().children(|ui| {
                            if !st.status.is_empty() {
                                ui.text(&st.status).text_size(12).text_color(tk.warning);
                            }
                            ui.spacer();
                            if ui.button("Создать проект").icon(IconName::Sparkle).primary().clicked() {
                                create = true;
                            }
                        });
                    });

                // ── Projects ──
                section_label(ui, "Мои проекты");
                if app.studio_state.projects.is_empty() {
                    ui.text("Проектов пока нет — создайте первый выше.").text_sm().text_color(tk.faint);
                }
                ui.grid(280).w_fill().gap(10).children(|ui| {
                    for p in &app.studio_state.projects {
                        let (icon, label) = match p.kind {
                            ProjectKind::Video => (IconName::Film, "видео"),
                            ProjectKind::Game3d => (IconName::Package, "игра 3d"),
                            ProjectKind::Game => (IconName::Cube, "игра"),
                            _ => (IconName::Palette, "дизайн"),
                        };
                        let (_, resp) = ui
                            .row()
                            .w_fill()
                            .p(12)
                            .gap(10)
                            .items_center()
                            .rounded(10)
                            .border(1, t.border)
                            .hover(|s| s.bg(tk.hover).border(1, t.border_strong))
                            .children_with_response(|ui| {
                                ui.row().p(7).rounded(8).bg(tk.accent_soft).children(|ui| {
                                    ui.icon(icon).size(16).text_color(tk.accent);
                                });
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.text(&p.name).text_sm().font_semibold().truncate();
                                    ui.text(label).text_size(12).text_color(tk.faint);
                                });
                                ui.icon(IconName::ChevronRight).size(14).text_color(tk.faint);
                            });
                        if resp.clicked() {
                            open_project = Some(p.root.clone());
                        }
                    }
                });
            });
        });
    });
    if create {
        app.create_studio_project();
    }
    if let Some(root) = open_project {
        let id = app
            .fleet_workspaces
            .iter()
            .find(|w| Path::new(&w.path) == root)
            .map(|w| w.id.clone());
        match id {
            Some(id) => {
                it.clicked_workspace = Some(id);
                app.studio = None;
                app.inspector_pref = Some(true);
            }
            None => {
                let name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                if let Some(id) = app.insert_chat_workspace(&name, &root) {
                    app.studio = None;
                    app.inspector_pref = Some(true);
                    app.switch_workspace_now(&id);
                }
            }
        }
    }
}

fn severity_color(ui: &Ui<'_>, s: opaline_core::Severity) -> cpui::Color {
    let tk = tokens(ui);
    match s {
        opaline_core::Severity::Critical => tk.danger,
        opaline_core::Severity::Major => tk.warning,
        opaline_core::Severity::Minor => tk.info,
    }
}

fn review_page(ui: &mut Ui<'_>, app: &mut OpalineApp) {
    let tk = tokens(ui);
    let t = ui.theme();
    let mut run = false;
    let mut jump: Option<(String, u32)> = None;
    let model = app.selection.as_ref().map(|(p, m)| format!("{p} · {}", crate::shell::short_model(m)));
    let is_git = opaline_fleet::git::is_repo(&app.workspace_path);
    if app.studio_state.review_busy.is_some() {
        ui.request_repaint_after(Duration::from_millis(500));
    }
    ui.scroll().w_fill().h_fill().children(|ui| {
        ui.row().w_fill().justify_center().px(28).py(26).children(|ui| {
            ui.column().w_fill().max_w(900).gap(14).children(|ui| {
                ui.column().gap(4).children(|ui| {
                    ui.text("Ревью изменений").text_size(24).font_semibold();
                    ui.text(format!(
                        "Пять специалистов параллельно ({}) читают diff workspace; каждая находка проходит evidence-gate — цитата обязана быть в diff.",
                        opaline_core::SPECIALISTS.iter().map(|s| s.0).collect::<Vec<_>>().join(", ")
                    ))
                    .text_sm()
                    .text_color(t.muted_foreground)
                    .line_height(20);
                });
                let st = &mut app.studio_state;
                ui.row()
                    .w_fill()
                    .p(14)
                    .gap(10)
                    .items_end()
                    .rounded(12)
                    .bg(t.surface)
                    .border(1, t.border)
                    .children(|ui| {
                        ui.field("База сравнения").children(|ui| {
                            ui.text_input(&mut st.review_base).w(220).placeholder("основная ветка");
                        });
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text("Модель").text_sm().font_medium();
                            ui.text(model.clone().unwrap_or_else(|| "не выбрана".into())).text_sm().text_color(tk.faint).truncate();
                        });
                        let busy = st.review_busy.is_some();
                        if ui
                            .button(if busy { "Идёт ревью…" } else { "Запустить ревью" })
                            .icon(IconName::ShieldCheck)
                            .primary()
                            .loading(busy)
                            .disabled(busy || !is_git)
                            .clicked()
                        {
                            run = true;
                        }
                    });
                if !is_git {
                    ui.text("Этот workspace не git-репозиторий — ревьюить нечего.").text_sm().text_color(tk.warning);
                }
                if let Some(started) = st.review_busy {
                    ui.row().gap(10).items_center().children(|ui| {
                        ui.spinner().size(14);
                        ui.text(format!("специалисты работают · {} с", started.elapsed().as_secs())).text_sm().text_color(tk.faint);
                    });
                }
                match &st.review {
                    None => {}
                    Some(Err(e)) => {
                        ui.row().w_fill().p(12).rounded(10).bg(tk.danger.alpha(0.1)).children(|ui| {
                            ui.text(e).text_sm().line_height(20);
                        });
                    }
                    Some(Ok(outcome)) => {
                        let r = &outcome.report;
                        ui.flow().w_fill().gap(6).children(|ui| {
                            let count = |s: opaline_core::Severity| r.findings.iter().filter(|f| f.severity == s).count();
                            widgets::chip(ui, &format!("критичных: {}", count(opaline_core::Severity::Critical)), Some(tk.danger));
                            widgets::chip(ui, &format!("серьёзных: {}", count(opaline_core::Severity::Major)), Some(tk.warning));
                            widgets::chip(ui, &format!("мелких: {}", count(opaline_core::Severity::Minor)), Some(tk.info));
                            widgets::chip(ui, &format!("отсеяно gate: {}", r.gate_rejected), None);
                            widgets::chip(ui, &format!("{} файлов · {} КБ diff", r.files_changed, r.diff_bytes / 1024), None);
                            widgets::chip(
                                ui,
                                &format!(
                                    "токены {} / {}",
                                    crate::app::compact_count(outcome.total_usage.input),
                                    crate::app::compact_count(outcome.total_usage.output)
                                ),
                                None,
                            );
                        });
                        if r.findings.is_empty() {
                            ui.row().w_fill().p(16).gap(10).rounded(12).bg(tk.success.alpha(0.1)).items_center().children(|ui| {
                                ui.icon(IconName::Check).size(16).text_color(tk.success);
                                ui.text("Подтверждённых находок нет.").text_sm();
                            });
                        }
                        let mut findings = r.findings.clone();
                        findings.sort_by(|a, b| b.severity.cmp(&a.severity));
                        for f in &findings {
                            let color = severity_color(ui, f.severity);
                            ui.column()
                                .w_fill()
                                .p(14)
                                .gap(8)
                                .rounded(12)
                                .bg(t.surface)
                                .border(1, color.alpha(0.45))
                                .children(|ui| {
                                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                                        let sev = match f.severity {
                                            opaline_core::Severity::Critical => "критично",
                                            opaline_core::Severity::Major => "серьёзно",
                                            opaline_core::Severity::Minor => "мелочь",
                                        };
                                        widgets::chip(ui, sev, Some(color));
                                        ui.text(&f.title).text_sm().font_semibold().truncate();
                                        ui.spacer();
                                        widgets::chip(ui, &f.specialist, None);
                                    });
                                    if ui
                                        .button(format!("{}:{}", f.path, f.line))
                                        .icon(IconName::FileCode)
                                        .small()
                                        .ghost()
                                        .tooltip("Открыть в редакторе")
                                        .clicked()
                                    {
                                        jump = Some((f.path.clone(), f.line));
                                    }
                                    crate::markdown::code_block(ui, "", &f.quote);
                                    ui.text(&f.detail).text_sm().line_height(20).selectable();
                                });
                        }
                        if !r.unstructured.is_empty() {
                            ui.collapsible(&format!("Неструктурированный вывод ({})", r.unstructured.len())).children(|ui| {
                                for (name, text) in &r.unstructured {
                                    ui.text(name).text_sm().font_semibold();
                                    ui.text(crate::transcript::truncate(text, 2000)).text_size(12).text_color(tk.faint).selectable();
                                }
                            });
                        }
                        if !r.failed_specialists.is_empty() {
                            ui.text(format!("Не ответили: {}", r.failed_specialists.join(", "))).text_size(12).text_color(tk.warning);
                        }
                    }
                }
            });
        });
    });
    if run {
        app.start_review();
    }
    if let Some((path, line)) = jump {
        // The in-app IDE opens files but has no exact-line jump yet; the
        // finding's code surface is therefore the preferred external editor,
        // opened at the exact line. The status line names what happened either
        // way — a silent no-op is how integrations rot.
        app.studio = None;
        let full = app.workspace_path.join(&path);
        match app.editors.as_ref().and_then(|v| v.first()) {
            Some(editor) => match editor.open_at(&app.workspace_path, Path::new(&path), line as usize) {
                Ok(()) => app.status_line = format!("открыто в {}: строка {line}", editor.name),
                Err(e) => app.status_line = format!("редактор не запустился: {e:#}"),
            },
            None => app.status_line = format!("редакторов нет — {}:{line}", full.display()),
        }
    }
}

// ───────────────────────────── inspector panel ─────────────────────────────

/// The studio panel atop the inspector of a studio workspace.
pub fn studio_inspector(ui: &mut Ui<'_>, app: &mut OpalineApp) {
    let root = app.workspace_path.clone();
    let Ok(project) = StudioProject::open(&root) else { return };
    match project.manifest.kind {
        ProjectKind::DesignPrototype | ProjectKind::DesignSystem => design_panel(ui, app, &project),
        ProjectKind::Video => video_panel(ui, app, &project),
        ProjectKind::Game3d => game3d_panel(ui, app, &project),
        ProjectKind::Game => {}
    }
}

/// The game3d studio's inspector slice: project header plus the surface's
/// own state condensed — the full workbench lives in the Game3d mode, the
/// inspector shows status and hops into it.
fn game3d_panel(ui: &mut Ui<'_>, app: &mut OpalineApp, project: &StudioProject) {
    let tk = crate::theme::tokens(ui);
    card(ui, |ui| {
        ui.text(&project.manifest.name).text_sm().font_semibold();
        ui.text("game3d-студия · pulsar-native").text_size(11).text_color(tk.faint);
        if ui.button("Открыть поверхность").icon(IconName::Package).small().primary().clicked() {
            app.view_mode = crate::app::ViewMode::Game3d;
        }
    });
}

fn card<R>(ui: &mut Ui<'_>, f: impl FnOnce(&mut Ui<'_>) -> R) -> R {
    let t = ui.theme();
    ui.column().w_fill().p(12).gap(10).rounded(10).bg(t.surface).border(1, t.border).children(f)
}

/// The studio's verdict. Two modes: a scaffolded project checks the
/// COMPILED app (install done, build fresh, tests present, hook wired,
/// tokens on the contract), a legacy prototype keeps its index.html
/// string scans.
pub fn design_checks(
    root: &Path,
    system: Option<&opaline_design::system::DesignSystem>,
    stack: Option<&opaline_design::stack::StackSpec>,
) -> Vec<(String, bool)> {
    if let Some(_stack) = stack {
        return app_checks(root, system);
    }
    let html = std::fs::read_to_string(root.join("index.html")).unwrap_or_default();
    let mut checks = vec![("index.html создан".to_string(), !html.is_empty())];
    if html.is_empty() {
        return checks;
    }
    if let Some(sys) = system {
        let tokens = opaline_design::tokens::parse_root_tokens(&sys.tokens_css);
        let present = tokens.iter().filter(|(k, v)| html.contains(&format!("{k}: {v}")) || html.contains(&format!("{k}:{v}"))).count();
        checks.push((format!("токены системы вставлены ({present}/{})", tokens.len()), !tokens.is_empty() && present * 10 >= tokens.len() * 9));
    }
    checks.push(("студийный хук __ostudio".into(), html.contains("__ostudio")));
    checks.push(("без lorem ipsum".into(), !html.to_lowercase().contains("lorem")));
    checks
}

/// The compiled app's checks. The build-freshness check is a real gate:
/// dist/ must be NEWER than the newest source — a stale build means the
/// site the preview shows is not the code that exists.
fn app_checks(root: &Path, system: Option<&opaline_design::system::DesignSystem>) -> Vec<(String, bool)> {
    let mut checks = Vec::new();
    let installed = root.join("node_modules").is_dir();
    checks.push(("npm install выполнен".to_string(), installed));

    let pkg: Option<serde_json::Value> = std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let scripts = pkg.as_ref().and_then(|p| p.get("scripts")).and_then(|s| s.as_object());
    checks.push(("сборка объявлена (build)".to_string(), scripts.map(|s| s.contains_key("build")).unwrap_or(false)));
    checks.push(("тесты объявлены (test)".to_string(), scripts.map(|s| s.contains_key("test")).unwrap_or(false)));

    let tokens = std::fs::read_to_string(root.join("src/tokens.css")).unwrap_or_default();
    let on_contract = match system {
        Some(sys) => {
            let contract = parse_root_tokens_compare(&sys.tokens_css);
            let present = contract.iter().filter(|(k, v)| tokens.contains(&format!("{k}: {v}")) || tokens.contains(&format!("{k}:{v}"))).count();
            !contract.is_empty() && present * 10 >= contract.len() * 9
        }
        None => tokens.contains("--accent"),
    };
    checks.push(("токены системы в src/tokens.css".to_string(), on_contract));

    let src_str = read_src(root);
    checks.push(("студийный хук установлен".to_string(), src_str.contains("__ostudio")));
    checks.push(("без lorem ipsum в коде".to_string(), !src_str.to_lowercase().contains("lorem ipsum")));

    // Build freshness: dist/ (or .next/) newer than the newest src file.
    let dist = if root.join(".next").is_dir() { root.join(".next") } else { root.join("dist") };
    let dist_mtime = dir_newest_mtime(&dist);
    let src_mtime = dir_newest_mtime(&root.join("src"));
    match (dist_mtime, src_mtime) {
        (Some(dist), Some(src)) => checks.push(("сборка свежее кода".to_string(), dist >= src)),
        _ => checks.push(("сборка ещё не запускалась".to_string(), false)),
    }
    checks
}

/// The system's token pairs — parsed once per check run.
fn parse_root_tokens_compare(tokens_css: &str) -> Vec<(String, String)> {
    opaline_design::tokens::parse_root_tokens(tokens_css)
}

fn read_src(root: &Path) -> String {
    let mut buf = String::new();
    let mut stack = vec![root.join("src")];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|ext| matches!(ext.to_str(), Some("ts" | "tsx" | "js" | "jsx" | "vue" | "css" | "html"))) {
                if let Ok(t) = std::fs::read_to_string(&p) {
                    buf.push_str(&t);
                }
            }
        }
    }
    buf
}

fn dir_newest_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    let mut newest: Option<std::time::SystemTime> = None;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(meta) = e.metadata() {
                if let Ok(mtime) = meta.modified() {
                    if newest.map(|n| mtime > n).unwrap_or(true) {
                        newest = Some(mtime);
                    }
                }
            }
        }
    }
    newest
}

fn design_panel(ui: &mut Ui<'_>, app: &mut OpalineApp, project: &StudioProject) {
    let tk = tokens(ui);
    let root = project.root.clone();
    let stale = app
        .studio_state
        .checks
        .as_ref()
        .map(|(r, at, _)| r != &root || at.elapsed() > Duration::from_secs(2))
        .unwrap_or(true);
    if stale {
        let sys = project.manifest.design_system.as_deref().and_then(find_system);
        let stack = opaline_design::stack::StackSpec::from_domain(&project.manifest.domain);
        app.studio_state.checks = Some((root.clone(), Instant::now(), design_checks(&root, sys.as_ref(), stack.as_ref())));
    }
    let checks = app.studio_state.checks.as_ref().map(|c| c.2.clone()).unwrap_or_default();
    let mut open = false;
    let mut shoot = false;
    section_label(ui, "Дизайн-студия");
    card(ui, |ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.icon(IconName::Palette).size(14).text_color(tk.accent);
            ui.text(&project.manifest.name).text_sm().font_semibold().truncate();
        });
        if let Some(sys) = &project.manifest.design_system {
            widgets::icon_chip(ui, IconName::Layers, sys, None);
        }
        let fg = ui.theme().foreground;
        for (label, ok) in &checks {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if *ok {
                    ui.icon(IconName::Check).size(13).text_color(tk.success);
                } else {
                    ui.icon(IconName::Circle).size(13).text_color(tk.faint);
                }
                ui.text(label).text_size(12).text_color(if *ok { fg } else { tk.faint });
            });
        }
        ui.row().w_fill().gap(6).children(|ui| {
            if ui.button("Открыть превью").icon(IconName::Globe).small().outline().clicked() {
                open = true;
            }
            if ui.button("Снимок").icon(IconName::Camera).small().outline().loading(app.studio_state.shot_busy).clicked() {
                shoot = true;
            }
        });
        if let Some(err) = &app.studio_state.shot_error {
            ui.text(err).text_size(12).text_color(tk.warning).line_height(18);
        }
        if let Some((r, bmp)) = &app.studio_state.shot {
            if r == &root {
                let (w, h) = bmp.size();
                let width = 290.0f32;
                let height = width * h as f32 / w.max(1) as f32;
                ui.image(bmp).size(width, height.min(420.0)).alt("снимок превью");
            }
        }
    });
    if open {
        app.ensure_preview();
        match app.preview_url(&root) {
            Some(url) => crate::wiring::open_in_browser(&url),
            None => app.studio_state.pending_open = Some(root.clone()),
        }
    }
    if shoot {
        app.take_screenshot(root);
    }
}

fn video_panel(ui: &mut Ui<'_>, app: &mut OpalineApp, project: &StudioProject) {
    let tk = tokens(ui);
    let t = ui.theme();
    let root = project.root.clone();
    let path = root.join(opaline_video::agent::TIMELINE_FILE);
    if !path.is_file() {
        section_label(ui, "Видеостудия");
        card(ui, |ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.icon(IconName::Film).size(14).text_color(tk.accent);
                ui.text(&project.manifest.name).text_sm().font_semibold().truncate();
            });
            ui.text("Это видеопроект Concat. Живой монтаж, превью и экспорт теперь находятся в режиме «Видео»; старого legacy timeline.json здесь нет.")
                .text_size(12)
                .text_color(tk.faint)
                .line_height(18);
            if ui.button("Открыть видеоредактор").icon(IconName::Film).small().primary().clicked() {
                app.view_mode = crate::app::ViewMode::Video;
            }
        });
        return;
    }
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let reload = app.studio_state.timeline.as_ref().map(|v| v.root != root || v.mtime != mtime).unwrap_or(true);
    if reload {
        let (timeline, errors) = match opaline_video::agent::load_project_timeline(&root) {
            Ok(tl) => {
                let errs = tl.validate();
                (Some(tl), errs)
            }
            Err(e) => (None, vec![format!("{e:#}")]),
        };
        app.studio_state.timeline = Some(TimelineView { root: root.clone(), mtime, timeline, errors });
    }
    let ffmpeg = app.studio_state.ffmpeg_present.unwrap_or_else(|| opaline_video::ffmpeg::resolve_ffmpeg().is_some());
    let mut render = false;
    section_label(ui, "Видеостудия");
    card(ui, |ui| {
        let view = app.studio_state.timeline.as_ref().unwrap();
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.icon(IconName::Film).size(14).text_color(tk.accent);
            ui.text(&project.manifest.name).text_sm().font_semibold().truncate();
        });
        ui.text("Найден legacy timeline.json старой ffmpeg-студии. Ниже — reference/старый рендер; живой проект Concat редактируется в режиме «Видео».")
            .text_size(12)
            .text_color(tk.warning)
            .line_height(18);
        if let Some(tl) = &view.timeline {
            let fps = tl.fps.to_f64().max(1.0);
            let frames = tl.duration_frames();
            ui.flow().w_fill().gap(6).children(|ui| {
                widgets::chip(ui, &format!("{}×{}", tl.width, tl.height), None);
                widgets::chip(ui, &format!("{:.2} fps", fps), None);
                widgets::chip(ui, &format!("{:.1} с", frames as f64 / fps), None);
                widgets::chip(ui, &format!("клипов: {}", tl.clips.len()), None);
            });
            timeline_strip(ui, tl);
        }
        for e in &view.errors {
            ui.row().w_fill().gap(6).items_start().children(|ui| {
                ui.icon(IconName::Warning).size(13).text_color(tk.warning);
                ui.text(e).text_size(12).line_height(18);
            });
        }
        let can = view.timeline.is_some() && view.errors.is_empty() && ffmpeg && !app.studio_state.render_busy;
        if ui
            .button(if app.studio_state.render_busy { "Рендер…" } else { "Рендер в MP4" })
            .icon(IconName::Play)
            .primary()
            .w_fill()
            .loading(app.studio_state.render_busy)
            .disabled(!can)
            .clicked()
        {
            render = true;
        }
        if !ffmpeg {
            ui.text("ffmpeg не установлен — выполните `opaline ffmpeg-install`.").text_size(12).text_color(tk.warning);
        }
        if let Some((r, result)) = &app.studio_state.render_result {
            if r == &root {
                match result {
                    Ok(msg) => {
                        ui.text(msg).text_size(12).text_color(tk.success).line_height(18).selectable();
                        if ui.button("Открыть видео").icon(IconName::ExternalLink).small().outline().clicked() {
                            crate::wiring::open_in_browser(&root.join("render.mp4").display().to_string());
                        }
                    }
                    Err(e) => {
                        ui.text(e).text_size(12).text_color(tk.danger).line_height(18).selectable();
                    }
                }
            }
        }
        let _ = t;
    });
    if render {
        app.start_render(root);
    }
}

/// The timeline as a strip: one row per layer, clips as bars, colored by
/// source kind, crossfades as a lighter overlap.
fn timeline_strip(ui: &mut Ui<'_>, tl: &opaline_video::timeline::Timeline) {
    use opaline_video::timeline::Source;
    let tk = tokens(ui);
    let t = ui.theme();
    let total = tl.duration_frames().max(1) as f32;
    let mut layers: Vec<i32> = tl.clips.iter().map(|c| c.layer).collect();
    layers.sort();
    layers.dedup();
    let rows = layers.len().max(1) as f32;
    let w = ui.available_width().clamp(120.0, 600.0);
    let row_h = 18.0f32;
    let h = rows * (row_h + 4.0) + 14.0;
    let clips: Vec<(usize, f32, f32, cpui::Color)> = tl
        .clips
        .iter()
        .map(|c| {
            let row = layers.iter().position(|l| *l == c.layer).unwrap_or(0);
            let color = match &c.source {
                Source::File { .. } => tk.accent,
                Source::Color { hex } => hex_color(hex).unwrap_or(tk.info),
                Source::TestSrc => tk.info,
                Source::Tone { .. } => tk.success,
            };
            (row, c.position as f32 / total, c.duration as f32 / total, color)
        })
        .collect();
    let (border, faint) = (t.border, tk.faint);
    ui.canvas(w, h).paint(move |p| {
        // Ruler: ten ticks.
        for i in 0..=10 {
            let x = w * i as f32 / 10.0;
            p.line((x, 0.0), (x, if i % 5 == 0 { 8.0 } else { 4.0 }), 1.0, faint);
        }
        for (row, start, len, color) in &clips {
            let y = 12.0 + *row as f32 * (row_h + 4.0);
            let r = cpui::Rect::new(start * w, y, (len * w).max(2.0), row_h);
            p.rounded(r, 4.0, color.alpha(0.75));
        }
        p.line((0.0, h - 1.0), (w, h - 1.0), 1.0, border);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freeze_belongs_to_mode_not_marks() {
        // The stuck-mode regression: keying freeze on annotation
        // EXISTENCE meant one mark stopped the stream forever — browse
        // clicks navigated a page whose frames never came back, and the
        // panel read as dead no matter what the toggle said. Frozen is
        // annotate-mode-with-marks, nothing else.
        assert!(!live_freeze_wanted(true, true));   // browsing with marks — LIVE
        assert!(live_freeze_wanted(true, false));   // annotating with marks — frozen
        assert!(!live_freeze_wanted(false, false)); // annotating clean — live
        assert!(!live_freeze_wanted(false, true));  // browsing clean — live
    }

    #[test]
    fn auto_shot_decision_covers_every_skip() {
        // The happy path: prototype (unstacked) with a ready server shoots.
        assert_eq!(auto_shot_decision(false, false, true, false), AutoShot::Shoot);
        // Stacked with a live dev server shoots.
        assert_eq!(auto_shot_decision(true, true, true, false), AutoShot::Shoot);
        // Stacked without dev is the silent skip — the card owns the honesty.
        assert_eq!(auto_shot_decision(true, false, true, false), AutoShot::DevDown);
        // No server yet — the Preview-arrival path reshoots, not this one.
        assert_eq!(auto_shot_decision(false, false, false, false), AutoShot::NoPreview);
        // A shot in flight never overlaps itself.
        assert_eq!(auto_shot_decision(false, false, true, true), AutoShot::Busy);
        // Busy outranks everything — even a stacked dev-down project.
        assert_eq!(auto_shot_decision(true, false, true, true), AutoShot::Busy);
    }

    #[test]
    fn probe_eval_parses_hook_verdicts() {
        // The hook's canonical answer: every key true.
        let v = parse_probe_eval(r#"{"tokens-imported":true,"no-horizontal-overflow":true,"hook-installed":true}"#);
        assert!(v.iter().any(|(l, ok)| l.contains("токены") && *ok), "tokens row present and passing: {v:?}");
        assert!(v.iter().any(|(l, ok)| l.contains("скролл") && *ok), "overflow row present and passing: {v:?}");
        // hook-installed is implied by the answer existing — no row for it.
        assert!(!v.iter().any(|(l, _)| l.contains("хук")), "no tautological hook row: {v:?}");
    }

    #[test]
    fn probe_eval_surfaces_failures_and_noise() {
        // A failing verdict survives as a failing row.
        let v = parse_probe_eval(r#"{"tokens-imported":false,"no-horizontal-overflow":true,"hook-installed":true}"#);
        assert!(v.iter().any(|(l, ok)| l.contains("токены") && !*ok), "failing tokens row: {v:?}");
        // The hook absent entirely — the page carries no verification surface.
        let v = parse_probe_eval("no-hook");
        assert_eq!(v.len(), 1);
        assert!(!v[0].1, "missing hook is a failing row");
        assert!(v[0].0.contains("хук"), "names the hook: {:?}", v[0]);
        // obscura noise around the payload must not sink the parse — the
        // JSON object is found inside surrounding output.
        let v = parse_probe_eval(r#"some browser noise
{"tokens-imported":true,"no-horizontal-overflow":true,"hook-installed":true}
trailing"#);
        assert!(!v.is_empty(), "payload dug out of noise");
        // Garbage in — no rows out, never a panic.
        assert!(parse_probe_eval("<<<not json>>>").is_empty());
        assert!(parse_probe_eval("").is_empty());
    }

    #[test]
    fn pixel_probes_invert_the_death_signals() {
        // A blank page is the white screen of death — rows must fail.
        let blank = opaline_studio::verify::PixelStats { unique_colors_estimate: 1, mean_luma: 255.0, blank: true, monochrome: true };
        let v = pixel_probe_rows(&blank);
        assert!(v.iter().all(|(_, ok)| !*ok), "blank fails every pixel row: {v:?}");
        // A living page passes both.
        let alive = opaline_studio::verify::PixelStats { unique_colors_estimate: 400, mean_luma: 120.0, blank: false, monochrome: false };
        let v = pixel_probe_rows(&alive);
        assert!(v.iter().all(|(_, ok)| *ok), "alive passes every pixel row: {v:?}");
    }

    #[test]
    fn chromium_args_carry_the_viewport_contract() {
        let args = chromium_shot_args(
            Path::new("chrome"),
            "http://127.0.0.1:4103/",
            Path::new("out.png"),
            Path::new("prof"),
            390,
            844,
            8000,
        );
        let joined = args.join(" ");
        assert!(joined.contains("--window-size=390,844"), "the width IS the viewport: {joined}");
        assert!(joined.contains("--virtual-time-budget=8000"), "deterministic settle: {joined}");
        assert!(joined.contains("--user-data-dir"), "never the user's real profile: {joined}");
        assert!(joined.contains("--headless"), "headless: {joined}");
        assert!(joined.contains("http://127.0.0.1:4103/"), "the target rides: {joined}");
        // No shell anywhere in the path — args are exec'd directly, so a
        // url with spaces or metachars can never become command injection.
        assert_eq!(args.last().unwrap(), "http://127.0.0.1:4103/");
    }

    #[test]
    fn chromium_live_shot_is_width_honest() {
        // Machine-dependent by nature — the honest skip: no chromium, no
        // test. When present, the shot of anything must come back at the
        // requested width because --window-size is the layout viewport.
        let Some(bin) = resolve_chromium() else {
            eprintln!("no chromium on this machine — skipping the live width proof");
            return;
        };
        let tmp = std::env::temp_dir().join(format!("opaline-chrometest-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let png = tmp.join("w.png");
        // about:blank is enough — the PROOF is the pixel dimensions, and
        // they must not depend on network or content.
        let args = chromium_shot_args(&bin, "about:blank", &png, &tmp.join("prof"), 390, 844, 800);
        let out = std::process::Command::new(&args[0])
            .args(&args[1..])
            .output()
            .expect("chromium spawns");
        assert!(png.exists(), "the capture lands on disk: {}", String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>());
        let bytes = std::fs::read(&png).unwrap();
        let img = image::load_from_memory(&bytes).expect("valid png");
        assert_eq!(img.width(), 390, "media queries fire on exactly this width");
        assert_eq!(img.height(), 844);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mount_id_is_the_single_derivation() {
        let root = Path::new("/workspaces/studio/лендинг маркетплейса");
        // Cyrillic is alphanumeric — slugified lowercase with dashes for spaces.
        let id = studio_mount_id(root);
        assert!(!id.is_empty());
        assert!(!id.contains(' '), "slug never carries spaces: {id}");
        assert!(!id.contains('/'), "slug never carries slashes: {id}");
    }
}
