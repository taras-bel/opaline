//! The editor mode: the workspace as code, with the conversation docked.
//!
//! Cursor's layout, built natively: file tree and agent changes on the
//! left, tabs with a highlighted view (edit on demand) in the middle, the
//! chat on the right. RSCode stays one click away for heavy editing —
//! "open at line" hands the exact place over.
//!
//! Data is plain and cached: directory listings per expanded folder,
//! highlighted lines per file version, git changes refreshed on a timer —
//! nothing touches the disk per frame.

use crate::highlight::{self, Kind, Lang, Spans};
use crate::theme::tokens;
use cpui::{IconName, Ui};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const IGNORED: &[&str] = &[".git", "target", "node_modules", ".opaline", "__pycache__", ".venv", "dist", ".next"];
const MAX_FILE: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pane {
    #[default]
    Files,
    Changes,
}

#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub rel: String,
    pub is_dir: bool,
}

pub struct Tab {
    pub rel: String,
    pub text: String,
    pub saved: String,
    pub lines: Vec<Spans>,
    pub lang: Lang,
    pub editing: bool,
    pub binary: bool,
    pub error: Option<String>,
    pub mtime: Option<std::time::SystemTime>,
    /// Diff view instead of the file — opened from the changes pane.
    pub diff: Option<String>,
}

impl Tab {
    pub fn dirty(&self) -> bool {
        self.text != self.saved
    }
}

#[derive(Debug, Clone)]
pub struct Change {
    pub rel: String,
    /// git porcelain status: M, A, D, R, ?
    pub status: char,
    pub added: u32,
    pub removed: u32,
}

#[derive(Default)]
pub struct EditorState {
    pub root: PathBuf,
    pub expanded: HashSet<String>,
    pub dirs: HashMap<String, Vec<DirEntry>>,
    pub tabs: Vec<Tab>,
    pub active: Option<usize>,
    pub pane: Pane,
    pub changes: Vec<Change>,
    pub changes_note: Option<String>,
    pub changes_at: Option<Instant>,
    pub watch_at: Option<Instant>,
    pub status: String,
    /// The git-refresh worker's result channel. Git subprocesses have no
    /// business on the frame clock — `status`+`numstat` on a big repo is
    /// seconds of frozen UI (O9-18). One refresh in flight at a time;
    /// the result arrives tagged with the root it was computed for, so
    /// a workspace switch can never apply foreign changes.
    pub changes_rx: Option<std::sync::mpsc::Receiver<(PathBuf, Result<Vec<Change>, String>)>>,
}

impl EditorState {
    /// Re-root on workspace switch: state belongs to a directory.
    pub fn ensure_root(&mut self, root: &Path) {
        if self.root != root {
            *self = EditorState { root: root.to_path_buf(), ..Default::default() };
        }
    }

    pub fn list(&mut self, rel: &str) -> Vec<DirEntry> {
        if let Some(hit) = self.dirs.get(rel) {
            return hit.clone();
        }
        let dir = if rel.is_empty() { self.root.clone() } else { self.root.join(rel) };
        let mut out: Vec<DirEntry> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().to_string();
                        if IGNORED.contains(&name.as_str()) {
                            return None;
                        }
                        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                        let rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
                        Some(DirEntry { name, rel, is_dir })
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        self.dirs.insert(rel.to_string(), out.clone());
        out
    }

    pub fn refresh_tree(&mut self) {
        self.dirs.clear();
    }

    /// Open (or focus) a file tab.
    pub fn open(&mut self, rel: &str) {
        if let Some(i) = self.tabs.iter().position(|t| t.rel == rel && t.diff.is_none()) {
            self.active = Some(i);
            return;
        }
        let tab = load_tab(&self.root, rel);
        self.tabs.push(tab);
        self.active = Some(self.tabs.len() - 1);
    }

    /// Open the diff of one changed file.
    pub fn open_diff(&mut self, rel: &str) {
        let diff = file_diff(&self.root, rel);
        if let Some(i) = self.tabs.iter().position(|t| t.rel == rel && t.diff.is_some()) {
            self.tabs[i].diff = Some(diff);
            self.active = Some(i);
            return;
        }
        self.tabs.push(Tab {
            rel: rel.to_string(),
            text: String::new(),
            saved: String::new(),
            lines: Vec::new(),
            lang: Lang::Plain,
            editing: false,
            binary: false,
            error: None,
            mtime: None,
            diff: Some(diff),
        });
        self.active = Some(self.tabs.len() - 1);
    }

    pub fn close(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.tabs.remove(i);
        }
        self.active = if self.tabs.is_empty() { None } else { Some(self.active.unwrap_or(0).min(self.tabs.len() - 1)) };
    }

    pub fn save_active(&mut self) {
        let Some(i) = self.active else { return };
        let root = self.root.clone();
        let tab = &mut self.tabs[i];
        if tab.diff.is_some() || tab.binary {
            return;
        }
        match std::fs::write(root.join(&tab.rel), &tab.text) {
            Ok(()) => {
                tab.saved = tab.text.clone();
                tab.lines = highlight::highlight(&tab.text, tab.lang);
                tab.mtime = mtime(&root.join(&tab.rel));
                tab.error = None;
                self.status = format!("сохранено: {}", tab.rel);
                self.changes_at = None;
            }
            Err(e) => tab.error = Some(format!("не удалось сохранить: {e}")),
        }
    }

    /// Periodic: reload clean tabs whose file changed on disk (the agent
    /// writes while you watch), refresh git changes. Throttled.
    pub fn tick(&mut self) {
        let due = self.watch_at.map(|t| t.elapsed() >= Duration::from_millis(900)).unwrap_or(true);
        if due {
            self.watch_at = Some(Instant::now());
            let root = self.root.clone();
            for tab in self.tabs.iter_mut().filter(|t| t.diff.is_none() && !t.dirty() && !t.editing) {
                let now = mtime(&root.join(&tab.rel));
                if now != tab.mtime {
                    *tab = load_tab(&root, &tab.rel);
                }
            }
        }
        let changes_due = self.changes_at.map(|t| t.elapsed() >= Duration::from_secs(3)).unwrap_or(true);
        if changes_due {
            self.changes_at = Some(Instant::now());
            // Never overlap workers: one in flight is enough, the next
            // due picks up right after it lands. The thread is detached
            // by design — a dying worker's send simply fails, which the
            // drain treats exactly like a slow one.
            if self.changes_rx.is_none() && !self.root.as_os_str().is_empty() {
                let (tx, rx) = std::sync::mpsc::channel();
                let root = self.root.clone();
                std::thread::spawn(move || {
                    let result = git_changes(&root);
                    let _ = tx.send((root, result));
                });
                self.changes_rx = Some(rx);
            }
        }
        // The drain runs every tick, not only on due — a fast worker's
        // result must not wait three seconds for application.
        if let Some(rx) = &self.changes_rx {
            match rx.try_recv() {
                Ok((root, result)) => {
                    if root == self.root {
                        match result {
                            Ok(c) => {
                                self.changes = c;
                                self.changes_note = None;
                            }
                            Err(note) => {
                                self.changes.clear();
                                self.changes_note = Some(note);
                            }
                        }
                    }
                    // A root mismatch means the user switched workspaces
                    // mid-flight — foreign changes are discarded, and
                    // either way this worker is done with.
                    self.changes_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.changes_rx = None;
                }
            }
        }
    }
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

pub fn load_tab(root: &Path, rel: &str) -> Tab {
    let path = root.join(rel);
    let lang = highlight::lang_for(rel);
    let mut tab = Tab {
        rel: rel.to_string(),
        text: String::new(),
        saved: String::new(),
        lines: Vec::new(),
        lang,
        editing: false,
        binary: false,
        error: None,
        mtime: mtime(&path),
        diff: None,
    };
    match std::fs::metadata(&path) {
        Ok(m) if m.len() > MAX_FILE => {
            tab.error = Some(format!("файл {} — больше 2 МБ, откройте в RSCode", crate::app::human_bytes(m.len())));
        }
        Ok(_) => match std::fs::read(&path) {
            Ok(bytes) if bytes.iter().take(8000).any(|b| *b == 0) => tab.binary = true,
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
                tab.lines = highlight::highlight(&text, lang);
                tab.saved = text.clone();
                tab.text = text;
            }
            Err(e) => tab.error = Some(format!("не читается: {e}")),
        },
        Err(e) => tab.error = Some(format!("нет файла: {e}")),
    }
    tab
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("git не запустился: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Working-tree changes vs HEAD, untracked included — what the agent did.
pub fn git_changes(root: &Path) -> Result<Vec<Change>, String> {
    if !opaline_fleet::git::is_repo(root) {
        return Err("не git-репозиторий — изменения не отслеживаются".into());
    }
    // -uall is the porcelain-v1 default and the memory trap AGENTS.md
    // warns about: huge untracked trees enumerate file-by-file. `normal`
    // collapses untracked directories into single entries — the honest
    // shape for a change list, and the agent's new files almost always
    // land in tracked directories anyway.
    let status = git(root, &["status", "--porcelain=v1", "--untracked-files=normal"])?;
    let numstat = git(root, &["diff", "--numstat", "HEAD"]).unwrap_or_default();
    let mut counts: HashMap<String, (u32, u32)> = HashMap::new();
    for line in numstat.lines() {
        let mut it = line.split('\t');
        let (a, d, p) = (it.next(), it.next(), it.next());
        if let (Some(a), Some(d), Some(p)) = (a, d, p) {
            counts.insert(p.to_string(), (a.parse().unwrap_or(0), d.parse().unwrap_or(0)));
        }
    }
    let mut out = Vec::new();
    for line in status.lines() {
        if line.len() < 4 {
            continue;
        }
        let code = &line[..2];
        let mut rel = line[3..].trim().trim_matches('"').to_string();
        if let Some((_, to)) = rel.split_once(" -> ") {
            rel = to.to_string();
        }
        let status = if code.contains('?') {
            '?'
        } else if code.contains('D') {
            'D'
        } else if code.contains('A') {
            'A'
        } else if code.contains('R') {
            'R'
        } else {
            'M'
        };
        let (added, removed) = counts.get(&rel).copied().unwrap_or_else(|| {
            if status == '?' {
                let lines = std::fs::read_to_string(root.join(&rel)).map(|t| t.lines().count() as u32).unwrap_or(0);
                (lines, 0)
            } else {
                (0, 0)
            }
        });
        out.push(Change { rel, status, added, removed });
    }
    Ok(out)
}

pub fn file_diff(root: &Path, rel: &str) -> String {
    match git(root, &["diff", "HEAD", "--", rel]) {
        Ok(d) if !d.trim().is_empty() => d,
        _ => {
            // Untracked: the whole file is the addition.
            let text = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
            let mut d = format!("+++ {rel} (новый файл)\n");
            for l in text.lines() {
                d.push('+');
                d.push_str(l);
                d.push('\n');
            }
            d
        }
    }
}

fn span_color(ui: &Ui<'_>, kind: Kind) -> cpui::Color {
    let t = ui.theme();
    let tk = tokens(ui);
    let dark = tk.dark;
    let hex = |d: u32, l: u32| cpui::Color::hex(if dark { d } else { l });
    match kind {
        Kind::Plain => t.foreground,
        Kind::Keyword => hex(0xc792ea, 0x8a3ffc),
        Kind::String => hex(0xa5d6a7, 0x1a7f37),
        Kind::Comment => tk.faint,
        Kind::Number => hex(0xf8b26a, 0xb35900),
        Kind::Type => hex(0x7fd4e6, 0x0b7a91),
        Kind::Call => hex(0x82aaff, 0x2459d6),
        Kind::Punct => t.muted_foreground,
    }
}

pub fn editor_view(ui: &mut Ui<'_>, app: &mut crate::app::OpalineApp, it: &mut crate::shell::Intents) {
    let root = app.workspace_path.clone();
    app.editor.ensure_root(&root);
    app.editor.tick();
    let tk = tokens(ui);
    let t = ui.theme();
    let mut ext: Option<(String, usize)> = None;
    if ui.shortcut_pressed(cpui::Shortcut::command('s')) {
        app.editor.save_active();
    }

    ui.row().w_fill().h_fill().children(|ui| {
        // ── left: files / changes ──
        ui.column().w(260).h_fill().bg(tk.sidebar).children(|ui| {
            let mut pane = app.editor.pane;
            let n_changes = app.editor.changes.len();
            ui.row().w_fill().p(8).children(|ui| {
                ui.segmented(&mut pane).w_fill().small().aria_label("Панель").children(|g| {
                    g.item(Pane::Files, "Файлы").icon(IconName::Files);
                    let label = if n_changes > 0 { format!("Изменения {n_changes}") } else { "Изменения".into() };
                    g.item(Pane::Changes, label).icon(IconName::GitCompare);
                });
            });
            app.editor.pane = pane;
            match pane {
                Pane::Files => file_tree(ui, app),
                Pane::Changes => changes_list(ui, app),
            }
        });
        ui.column().w(1).h_fill().bg(t.border).children(|_| {});

        // ── center: tabs + content ──
        ui.column().w_fill().h_fill().children(|ui| {
            tabs_bar(ui, app);
            match app.editor.active {
                None => {
                    ui.column().w_fill().h_fill().gap(10).justify_center().items_center().children(|ui| {
                        ui.icon(IconName::FileCode).size(30).text_color(tk.faint);
                        ui.text("Откройте файл слева").font_semibold();
                        ui.text("Изменения агента — во вкладке «Изменения». Ctrl+S сохраняет.")
                            .text_sm()
                            .text_color(tk.faint);
                    });
                }
                Some(i) => tab_content(ui, app, i, &mut ext),
            }
            status_bar(ui, app);
        });
        ui.column().w(1).h_fill().bg(t.border).children(|_| {});

        // ── right: the conversation, docked ──
        ui.column().w(400).h_fill().children(|ui| {
            crate::shell::conversation(ui, app, it);
        });
    });

    if let Some((rel, line)) = ext {
        if let Some(editor) = rscode(app) {
            let file = root.join(&rel);
            match editor.open_at(&root, &file, line) {
                Ok(()) => app.editor.status = format!("открыто в {}: {rel}:{line}", editor.name),
                Err(e) => app.editor.status = format!("{}: {e:#}", editor.name),
            }
        }
    }
}

/// The editor mode hands off to RSCode specifically — never another editor
/// the detection chain might find; it is the companion this mode is built
/// around.
fn rscode(app: &crate::app::OpalineApp) -> Option<&opaline_fleet::editor::Editor> {
    app.editors.as_ref().and_then(|v| v.iter().find(|e| e.id == "rscode"))
}

fn file_tree(ui: &mut Ui<'_>, app: &mut crate::app::OpalineApp) {
    let tk = tokens(ui);
    ui.row().w_fill().px(10).pb(4).items_center().children(|ui| {
        ui.text(app.editor.root.file_name().map(|n| n.to_string_lossy().to_uppercase()).unwrap_or_default())
            .text_size(11)
            .font_semibold()
            .text_color(tk.faint)
            .truncate();
        ui.spacer();
        if crate::widgets::icon_button(ui, IconName::Refresh, "Обновить дерево") {
            app.editor.refresh_tree();
        }
    });
    // A flattened, virtualized tree: rows are built only near the view,
    // so a monorepo with thousands of files costs a screenful.
    let rows = flatten(app, "", 0);
    let active_rel = app.editor.active.and_then(|i| app.editor.tabs.get(i)).map(|t| t.rel.clone());
    let mut toggle: Option<String> = None;
    let mut open: Option<String> = None;
    let count = rows.len();
    ui.list(count).row_height(26).fill().show(|ui, row| {
        let (depth, e) = &rows[row];
        let selected = active_rel.as_deref() == Some(e.rel.as_str());
        let (_, resp) = ui
            .row()
            .w_fill()
            .h(26)
            .pl(8.0 + *depth as f32 * 14.0)
            .pr(8)
            .gap(6)
            .items_center()
            .rounded(6)
            .when(selected, |c| c.bg(tk.selected))
            .hover(|s| s.bg(tk.hover))
            .children_with_response(|ui| {
                if e.is_dir {
                    let open = app.editor.expanded.contains(&e.rel);
                    ui.icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(12).text_color(tk.faint);
                    ui.icon(if open { IconName::FolderOpen } else { IconName::Folder }).size(14).text_color(tk.accent);
                } else {
                    ui.row().w(12).children(|_| {});
                    ui.icon(file_icon(&e.name)).size(14).text_color(tk.faint);
                }
                ui.text(&e.name).text_size(13).truncate();
            });
        if resp.clicked() {
            if e.is_dir {
                toggle = Some(e.rel.clone());
            } else {
                open = Some(e.rel.clone());
            }
        }
    });
    if let Some(rel) = toggle {
        if !app.editor.expanded.remove(&rel) {
            app.editor.expanded.insert(rel);
        }
    }
    if let Some(rel) = open {
        app.editor.open(&rel);
    }
}

fn flatten(app: &mut crate::app::OpalineApp, rel: &str, depth: usize) -> Vec<(usize, DirEntry)> {
    let mut out = Vec::new();
    for e in app.editor.list(rel) {
        let open = e.is_dir && app.editor.expanded.contains(&e.rel);
        out.push((depth, e.clone()));
        if open {
            out.extend(flatten(app, &e.rel, depth + 1));
        }
    }
    out
}

fn file_icon(name: &str) -> IconName {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "rs" | "js" | "ts" | "tsx" | "jsx" | "py" | "go" | "c" | "cpp" | "h" | "java" | "kt" | "cs" | "swift" | "zig" => IconName::FileCode,
        "md" => IconName::FileMarkdown,
        "json" | "jsonc" => IconName::FileJson,
        "toml" | "yaml" | "yml" | "ini" | "cfg" => IconName::FileConfig,
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" => IconName::FileImage,
        "mp4" | "mov" | "webm" => IconName::FileVideo,
        "lock" => IconName::FileLock,
        "sh" | "ps1" | "bat" | "cmd" => IconName::FileShell,
        _ => IconName::File,
    }
}

fn changes_list(ui: &mut Ui<'_>, app: &mut crate::app::OpalineApp) {
    let tk = tokens(ui);
    if let Some(note) = &app.editor.changes_note {
        ui.row().w_fill().px(12).py(8).children(|ui| {
            ui.text(note).text_size(12).text_color(tk.faint).line_height(18);
        });
        return;
    }
    if app.editor.changes.is_empty() {
        ui.column().w_fill().px(12).py(8).gap(4).children(|ui| {
            ui.text("Изменений нет").text_sm().font_medium();
            ui.text("Рабочее дерево совпадает с HEAD.").text_size(12).text_color(tk.faint);
        });
        return;
    }
    let (sum_a, sum_d) = app.editor.changes.iter().fold((0, 0), |(a, d), c| (a + c.added, d + c.removed));
    ui.row().w_fill().px(12).pb(6).gap(8).items_center().children(|ui| {
        ui.text(format!("{} файлов", app.editor.changes.len())).text_size(12).text_color(tk.faint);
        ui.spacer();
        ui.text(format!("+{sum_a}")).text_size(12).font_medium().text_color(tk.success);
        ui.text(format!("−{sum_d}")).text_size(12).font_medium().text_color(tk.danger);
    });
    let changes = app.editor.changes.clone();
    let active_rel = app.editor.active.and_then(|i| app.editor.tabs.get(i)).filter(|t| t.diff.is_some()).map(|t| t.rel.clone());
    let mut open: Option<String> = None;
    ui.scroll().w_fill().h_fill().children(|ui| {
        ui.column().w_fill().px(6).gap(1).children(|ui| {
            for c in &changes {
                let selected = active_rel.as_deref() == Some(c.rel.as_str());
                let (color, label) = match c.status {
                    '?' | 'A' => (tk.success, "A"),
                    'D' => (tk.danger, "D"),
                    'R' => (tk.info, "R"),
                    _ => (tk.warning, "M"),
                };
                let name = c.rel.rsplit('/').next().unwrap_or(&c.rel).to_string();
                let dir = c.rel.strip_suffix(&name).unwrap_or("").trim_end_matches('/').to_string();
                let (_, resp) = ui
                    .row()
                    .w_fill()
                    .h(28)
                    .px(8)
                    .gap(8)
                    .items_center()
                    .rounded(6)
                    .when(selected, |s| s.bg(tk.selected))
                    .hover(|s| s.bg(tk.hover))
                    .children_with_response(|ui| {
                        ui.text(label).text_size(11).font_bold().text_color(color).mono();
                        ui.text(&name).text_size(13).truncate();
                        if !dir.is_empty() {
                            ui.text(&dir).text_size(11).text_color(tk.faint).truncate();
                        }
                        ui.spacer();
                        if c.added > 0 {
                            ui.text(format!("+{}", c.added)).text_size(11).text_color(tk.success);
                        }
                        if c.removed > 0 {
                            ui.text(format!("−{}", c.removed)).text_size(11).text_color(tk.danger);
                        }
                    });
                if resp.clicked() {
                    open = Some(c.rel.clone());
                }
            }
        });
    });
    if let Some(rel) = open {
        app.editor.open_diff(&rel);
    }
}

fn tabs_bar(ui: &mut Ui<'_>, app: &mut crate::app::OpalineApp) {
    let tk = tokens(ui);
    let t = ui.theme();
    let mut activate: Option<usize> = None;
    let mut close: Option<usize> = None;
    ui.row().w_fill().h(38).bg(tk.sidebar).items_end().children(|ui| {
        ui.scroll().w_fill().h(38).children(|ui| {
            ui.row().h(38).items_end().gap(1).children(|ui| {
                for (i, tab) in app.editor.tabs.iter().enumerate() {
                    let active = app.editor.active == Some(i);
                    let name = tab.rel.rsplit('/').next().unwrap_or(&tab.rel).to_string();
                    let (_, resp) = ui
                        .row()
                        .h(34)
                        .px(12)
                        .gap(6)
                        .items_center()
                        .rounded_t(8)
                        .bg(if active { t.background } else { tk.sidebar })
                        .hover(|s| s.bg(if active { t.background } else { tk.hover }))
                        .children_with_response(|ui| {
                            let icon = if tab.diff.is_some() { IconName::GitCompare } else { file_icon(&name) };
                            ui.icon(icon).size(13).text_color(if active { tk.accent } else { tk.faint });
                            let label = if tab.diff.is_some() { format!("{name} (diff)") } else { name.clone() };
                            ui.text(label).text_size(13).text_color(if active { t.foreground } else { t.muted_foreground });
                            if tab.dirty() {
                                ui.text("●").text_size(10).text_color(tk.accent);
                            }
                            if ui.button(format!("Закрыть {name}")).icon(IconName::Close).icon_only().ghost().small().tooltip("Закрыть").clicked() {
                                close = Some(i);
                            }
                        });
                    if resp.clicked() {
                        activate = Some(i);
                    }
                }
            });
        });
    });
    if let Some(i) = close {
        app.editor.close(i);
    } else if let Some(i) = activate {
        app.editor.active = Some(i);
    }
}

fn tab_content(ui: &mut Ui<'_>, app: &mut crate::app::OpalineApp, i: usize, ext: &mut Option<(String, usize)>) {
    let tk = tokens(ui);
    let t = ui.theme();
    let editor_name = rscode(app).map(|e| e.name.clone());
    let status = app.editor.status.clone();
    let Some(tab) = app.editor.tabs.get_mut(i) else { return };
    // Toolbar: path, state, actions.
    let mut save = false;
    ui.row().w_fill().h(38).px(14).gap(8).items_center().children(|ui| {
        ui.icon(IconName::FileText).size(13).text_color(tk.faint);
        ui.text(&tab.rel).text_size(12).mono().text_color(t.muted_foreground).truncate();
        if !status.is_empty() {
            ui.text(&status).text_size(11).text_color(tk.faint).truncate();
        }
        ui.spacer();
        if tab.diff.is_none() && !tab.binary && tab.error.is_none() {
            if tab.editing {
                if tab.dirty() {
                    if ui.button("Отменить").small().ghost().clicked() {
                        tab.text = tab.saved.clone();
                    }
                    if ui.button("Сохранить").icon(IconName::Save).small().primary().tooltip("Ctrl+S").clicked() {
                        save = true;
                    }
                }
                if ui.button("Просмотр").icon(IconName::Eye).small().outline().clicked() {
                    tab.editing = false;
                    tab.lines = highlight::highlight(&tab.text, tab.lang);
                }
            } else if ui.button("Править").icon(IconName::Edit).small().outline().clicked() {
                tab.editing = true;
            }
        }
        if let Some(name) = &editor_name {
            if ui
                .button(format!("Открыть в {name}"))
                .icon(IconName::ExternalLink)
                .small()
                .ghost()
                .clicked()
            {
                *ext = Some((tab.rel.clone(), 1));
            }
        }
    });
    ui.column().w_fill().h(1).bg(t.border).children(|_| {});

    if let Some(err) = &tab.error {
        ui.row().w_fill().p(20).children(|ui| {
            ui.text(err).text_sm().text_color(tk.warning);
        });
    } else if tab.binary {
        ui.row().w_fill().p(20).children(|ui| {
            ui.text("Двоичный файл — просмотр недоступен.").text_sm().text_color(tk.faint);
        });
    } else if let Some(diff) = &tab.diff {
        diff_view(ui, diff);
    } else if tab.editing {
        ui.column().w_fill().h_fill().px(10).py(6).children(|ui| {
            ui.textarea(&mut tab.text).mono().no_wrap().unframed().w_fill().h_fill();
        });
    } else {
        code_view(ui, &tab.lines, &tab.rel, ext);
    }
    if save {
        app.editor.save_active();
    }
}

/// RSCode's status bar: branch, language, size, line endings — the facts
/// the eye checks without asking.
fn status_bar(ui: &mut Ui<'_>, app: &crate::app::OpalineApp) {
    let tk = tokens(ui);
    let t = ui.theme();
    let branch = app
        .fleet_workspaces
        .iter()
        .find(|w| w.id == app.active_workspace)
        .map(|w| w.branch.clone())
        .filter(|b| !b.is_empty());
    let tab = app.editor.active.and_then(|i| app.editor.tabs.get(i));
    ui.column().w_fill().h(1).bg(t.border).children(|_| {});
    ui.row().w_fill().h(26).px(12).gap(16).bg(tk.sidebar).items_center().children(|ui| {
        if let Some(b) = &branch {
            ui.row().gap(5).items_center().children(|ui| {
                ui.icon(IconName::GitBranch).size(12).text_color(tk.faint);
                ui.text(b).text_size(11).text_color(tk.faint);
            });
        }
        let n = app.editor.changes.len();
        if n > 0 {
            ui.text(format!("изменений: {n}")).text_size(11).text_color(tk.warning);
        }
        ui.spacer();
        if let Some(tab) = tab {
            if tab.diff.is_none() {
                ui.text(format!("строк: {}", tab.text.lines().count())).text_size(11).text_color(tk.faint);
                ui.text(lang_name(tab.lang)).text_size(11).text_color(tk.faint);
                ui.text("UTF-8 · LF").text_size(11).text_color(tk.faint);
                if tab.dirty() {
                    ui.text("не сохранено").text_size(11).text_color(tk.accent);
                }
            } else {
                ui.text("diff с HEAD").text_size(11).text_color(tk.faint);
            }
        }
    });
}

fn lang_name(lang: Lang) -> &'static str {
    match lang {
        Lang::Rust => "Rust",
        Lang::CLike => "C-подобный",
        Lang::Python => "Python",
        Lang::Shell => "Shell",
        Lang::Toml => "TOML/YAML",
        Lang::Json => "JSON",
        Lang::Markdown => "Markdown",
        Lang::Html => "HTML",
        Lang::Css => "CSS",
        Lang::Plain => "Текст",
    }
}

/// Highlighted, virtualized, line-numbered — a 20k-line file scrolls like
/// a 20-line one. Double-click a line number to open it in RSCode there.
fn code_view(ui: &mut Ui<'_>, lines: &[Spans], rel: &str, ext: &mut Option<(String, usize)>) {
    let tk = tokens(ui);
    let gutter = (lines.len().max(1).to_string().len() as f32) * 8.5 + 22.0;
    let colors: Vec<cpui::Color> = [Kind::Plain, Kind::Keyword, Kind::String, Kind::Comment, Kind::Number, Kind::Type, Kind::Call, Kind::Punct]
        .iter()
        .map(|k| span_color(ui, *k))
        .collect();
    let idx = |k: Kind| match k {
        Kind::Plain => 0,
        Kind::Keyword => 1,
        Kind::String => 2,
        Kind::Comment => 3,
        Kind::Number => 4,
        Kind::Type => 5,
        Kind::Call => 6,
        Kind::Punct => 7,
    };
    ui.list(lines.len().max(1)).estimated_row_height(20).fill().show(|ui, row| {
        ui.row().w_fill().pl(4).items_start().children(|ui| {
            let (_, num) = ui.row().w(gutter).pr(14).justify_end().children_with_response(|ui| {
                ui.text(format!("{}", row + 1)).mono().text_size(12).text_color(tk.faint).line_height(20);
            });
            if num.double_clicked() {
                *ext = Some((rel.to_string(), row + 1));
            }
            let spans = lines.get(row).cloned().unwrap_or_default();
            if spans.is_empty() {
                ui.text(" ").mono().text_size(13).line_height(20);
            } else {
                ui.rich_text::<()>(|r| {
                    for (text, kind) in &spans {
                        r.text(text).text_color(colors[idx(*kind)]).mono();
                    }
                })
                .text_size(13)
                .line_height(20)
                .selectable()
                .w_fill();
            }
        });
    });
}

fn diff_view(ui: &mut Ui<'_>, diff: &str) {
    let tk = tokens(ui);
    let t = ui.theme();
    let lines: Vec<&str> = diff.lines().filter(|l| !l.starts_with("diff --git") && !l.starts_with("index ")).collect();
    ui.list(lines.len().max(1)).estimated_row_height(20).fill().show(|ui, row| {
        let line = lines.get(row).copied().unwrap_or("");
        let (bg, fg) = if line.starts_with("+++") || line.starts_with("---") {
            (None, t.muted_foreground)
        } else if line.starts_with('+') {
            (Some(tk.success.alpha(0.12)), t.foreground)
        } else if line.starts_with('-') {
            (Some(tk.danger.alpha(0.12)), t.foreground)
        } else if line.starts_with("@@") {
            (Some(tk.accent_soft), tk.accent)
        } else {
            (None, t.muted_foreground)
        };
        ui.row()
            .w_fill()
            .px(14)
            .when_some(bg, |s, c| s.bg(c))
            .children(|ui| {
                ui.text(if line.is_empty() { " " } else { line })
                    .mono()
                    .text_size(13)
                    .line_height(20)
                    .text_color(fg)
                    .selectable();
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A git repo fixture: initial commit plus whatever the test writes
    /// afterward. Returns None when git is absent — the dependency is
    /// structural, not a skip-without-marker.
    fn git_repo() -> Option<tempfile::TempDir> {
        let dir = tempfile::tempdir().ok()?;
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !run(&["init"]) {
            return None;
        }
        run(&["config", "user.email", "test@test"]);
        run(&["config", "user.name", "test"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("tracked.txt"), "base\n").ok()?;
        if !run(&["add", "."]) || !run(&["commit", "-m", "init"]) {
            return None;
        }
        Some(dir)
    }

    /// O9-18 correctness half: untracked enumeration no longer rides
    /// -uall. Files in tracked directories list individually; wholly
    /// untracked directories collapse into one entry — the memory-trap
    /// shape AGENTS.md warns about is not recreated.
    #[test]
    fn git_changes_correct_without_uall() {
        let Some(dir) = git_repo() else { return };
        let root = dir.path();
        std::fs::write(root.join("new-in-tracked.txt"), "hello\n").unwrap();
        std::fs::create_dir_all(root.join("newdir")).unwrap();
        std::fs::write(root.join("newdir/a.txt"), "a\n").unwrap();
        std::fs::write(root.join("newdir/b.txt"), "b\n").unwrap();
        std::fs::write(root.join("tracked.txt"), "base\nmore\n").unwrap();

        let changes = git_changes(root).expect("a repo yields changes");
        let rels: Vec<&str> = changes.iter().map(|c| c.rel.as_str()).collect();
        assert!(rels.contains(&"new-in-tracked.txt"), "untracked file in tracked dir listed: {rels:?}");
        assert!(
            rels.iter().any(|r| r.starts_with("newdir")),
            "the untracked directory appears collapsed: {rels:?}"
        );
        assert!(
            !rels.contains(&"newdir/a.txt") && !rels.contains(&"newdir/b.txt"),
            "collapsed means collapsed — no per-file enumeration of untracked trees: {rels:?}"
        );
        let modified = changes.iter().find(|c| c.rel == "tracked.txt").expect("modified file listed");
        assert_eq!(modified.status, 'M');
        assert!(modified.added >= 1, "numstat flows through: {modified:?}");
    }

    /// O9-18 non-blocking half: tick must not do git work synchronously.
    /// Proof shape: measure how long git_changes itself takes on a repo
    /// large enough to be slow everywhere, then assert tick returns in a
    /// small fraction of that — on the old code tick IS the git work and
    /// the ratio is ~1. On machines where even 3000 files are instant
    /// the assertion degrades to trivially-true; on any machine where
    /// git is genuinely slow it bites.
    #[test]
    fn tick_does_not_wait_for_git() {
        let Some(dir) = git_repo() else { return };
        let root = dir.path();
        for i in 0..3000 {
            std::fs::write(root.join(format!("f{i:04}.txt")), "x\n").unwrap();
        }
        // The repo must be non-trivial for git: commit everything, then
        // dirty half the files so status actually walks them.
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        assert!(run(&["add", "."]) && run(&["commit", "-m", "files"]));
        for i in 0..1500 {
            std::fs::write(root.join(format!("f{i:04}.txt")), "dirty\n").unwrap();
        }

        let git_start = Instant::now();
        let direct = git_changes(root);
        let git_cost = git_start.elapsed();
        assert!(direct.is_ok());

        let mut editor = EditorState::default();
        editor.ensure_root(root);
        let tick_start = Instant::now();
        editor.tick();
        let tick_cost = tick_start.elapsed();
        assert!(
            tick_cost < git_cost.max(Duration::from_millis(20)),
            "tick returned in {tick_cost:?} while the git work itself costs {git_cost:?} —              on the old synchronous code the two are the same number"
        );

        // The worker's result still arrives — correctness is not the
        // price of non-blocking. Pump ticks until the drain applies.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            editor.tick();
            if !editor.changes.is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "worker result never landed: {:?}", editor.changes_note);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            editor.changes.iter().any(|c| c.rel == "f0000.txt"),
            "the dirtied files arrive through the async path: {} entries",
            editor.changes.len()
        );
    }

    #[test]
    fn listing_ignores_noise_and_sorts_dirs_first() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("b.rs"), "fn b() {}").unwrap();
        std::fs::write(dir.path().join("A.md"), "# a").unwrap();
        let mut ed = EditorState::default();
        ed.ensure_root(dir.path());
        let names: Vec<String> = ed.list("").into_iter().map(|e| e.name).collect();
        assert_eq!(names, vec!["src", "A.md", "b.rs"], "dirs first, case-insensitive, noise hidden");
    }

    #[test]
    fn open_edit_save_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("x.rs"), "fn x() {}\r\n").unwrap();
        let mut ed = EditorState::default();
        ed.ensure_root(dir.path());
        ed.open("x.rs");
        assert_eq!(ed.tabs.len(), 1);
        assert_eq!(ed.tabs[0].text, "fn x() {}\n", "CRLF normalized for editing");
        ed.open("x.rs");
        assert_eq!(ed.tabs.len(), 1, "reopening focuses, never duplicates");
        ed.tabs[0].text.push_str("fn y() {}\n");
        assert!(ed.tabs[0].dirty());
        ed.save_active();
        assert!(!ed.tabs[0].dirty());
        assert_eq!(std::fs::read_to_string(dir.path().join("x.rs")).unwrap(), "fn x() {}\nfn y() {}\n");
    }

    #[test]
    fn clean_tabs_follow_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, "one").unwrap();
        let mut ed = EditorState::default();
        ed.ensure_root(dir.path());
        ed.open("a.txt");
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(&f, "two — the agent wrote this").unwrap();
        // Force mtime difference on coarse filesystems.
        ed.tabs[0].mtime = None;
        ed.watch_at = None;
        ed.tick();
        assert!(ed.tabs[0].text.starts_with("two"), "a clean tab reloads what the agent wrote");
    }

    #[test]
    fn binary_files_are_not_shown_as_text() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.bin"), [0u8, 1, 2, 3]).unwrap();
        let tab = load_tab(dir.path(), "b.bin");
        assert!(tab.binary);
    }

    #[test]
    fn git_changes_list_modified_and_untracked() {
        let dir = tempfile::tempdir().unwrap();
        let g = |args: &[&str]| {
            std::process::Command::new("git").args(args).current_dir(dir.path()).output().unwrap();
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@t"]);
        g(&["config", "user.name", "t"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-qm", "init"]);
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "x\ny\n").unwrap();
        let changes = git_changes(dir.path()).unwrap();
        let a = changes.iter().find(|c| c.rel == "a.txt").expect("modified listed");
        assert_eq!((a.status, a.added, a.removed), ('M', 1, 0));
        let n = changes.iter().find(|c| c.rel == "new.txt").expect("untracked listed");
        assert_eq!((n.status, n.added), ('?', 2));
        assert!(file_diff(dir.path(), "a.txt").contains("+two"));
        assert!(file_diff(dir.path(), "new.txt").contains("+y"));
    }
}
