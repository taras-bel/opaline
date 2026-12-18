//! The Opaline window: session sidebar, transcript, composer.

use crate::worker::{Cmd, Msg, Worker};
use eframe::egui;
use opaline_client::{
    AgentInfo, ContentPart, ContextUsage, FsEntry, Message, ModelInfo, PromptFile, SessionInfo,
    VcsFileStatus, VcsInfo,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct App {
    server_input: String,
    directory_input: String,
    password_input: String,
    worker: Worker,
    sessions: Vec<SessionInfo>,
    selected: Option<String>,
    messages: Vec<Message>,
    /// Cursor of the next older timeline page (None: the whole history is loaded).
    older: Option<String>,
    composer: String,
    /// Unsent composer text per session, restored when switching back.
    drafts: std::collections::HashMap<String, String>,
    /// Destructive action waiting for a yes/no confirmation.
    confirm: Option<Confirm>,
    status: String,
    error: Option<String>,
    running: bool,
    /// Last event that asked for a transcript refresh (throttled).
    last_refresh: Instant,
    refresh_pending: bool,
    /// Open "new session in worktree" dialog: (name, branch).
    worktree_dialog: Option<(String, String)>,
    /// Open rename dialog: (session id, title).
    rename_dialog: Option<(String, String)>,
    /// Open transcript-import dialog: local path of the JSON export.
    import_dialog: Option<String>,
    /// Sidebar filter (title substring).
    search: String,
    /// Show archived sessions in the sidebar.
    show_archived: bool,
    /// Find-in-timeline query (empty shows everything).
    timeline_search: String,
    /// Context occupancy of the open session.
    context_usage: Option<ContextUsage>,
    /// Files attached to the next prompt (dropped onto the window).
    attachments: Vec<PromptFile>,
    /// Files panel (right) and its current directory (root-relative).
    files_open: bool,
    files_dir: String,
    files_entries: Vec<FsEntry>,
    /// Open file viewer tabs; `active_tab == None` shows the chat.
    tabs: Vec<FileTab>,
    active_tab: Option<usize>,
    /// Design workspace (OpenDesign-style) shown instead of the chat.
    design: crate::design::DesignState,
    design_open: bool,
    /// Branch and changed files of the location, when git is available.
    git: Option<(VcsInfo, Vec<VcsFileStatus>)>,
    /// Queued (not yet delivered) inbox items of the open session.
    inbox: Vec<crate::worker::InboxItem>,
    /// Model/agent catalogs and the picks shown for the open session.
    catalog_models: Vec<ModelInfo>,
    catalog_agents: Vec<AgentInfo>,
    model_pick: Option<String>,
    agent_pick: Option<String>,
    /// Pending permission requests of the open session (modal prompts).
    permissions: Vec<opaline_client::PermissionRequest>,
    /// Pending forms of the open session (id -> raw form JSON).
    forms: Vec<serde_json::Value>,
    /// Draft answers per form id and field key.
    form_answers: std::collections::HashMap<String, serde_json::Map<String, serde_json::Value>>,
    /// Terminal tab: raw-ish output (ANSI stripped), input line, state.
    terminal_open: bool,
    terminal: crate::vt::Vt,
    terminal_input: String,
    terminal_ready: bool,
    /// Backend terminal id (persistent terminals can be killed).
    terminal_id: Option<String>,
    /// Spatial session canvas (OpenCove-style).
    canvas: crate::canvas::CanvasState,
    canvas_open: bool,
    /// Kanban board of sessions with a persisted placement.
    board: crate::board::BoardState,
    board_open: bool,
    /// Knowledge graph view (sessions, projects, skills, memory, attention).
    graph: crate::graph::GraphState,
    graph_open: bool,
    /// Project files shown on the canvas and the inferred links between them.
    project_files: Vec<String>,
    project_links: Vec<(String, String)>,
    /// When the project index was last requested (throttles event storms).
    project_indexed: Instant,
    /// Show the connection settings row (hidden by default: the server URL
    /// and status are enough most of the time, the password even less).
    conn_open: bool,
    /// Theme applied once on the first frame.
    styled: bool,
    /// Notes tab: markdown text of the open session, saved in the workspace.
    notes_open: bool,
    notes_text: String,
    notes_session: Option<String>,
    /// Compare tab: the right-hand session and its timeline (left is the
    /// selected session).
    compare_open: bool,
    compare_right: Option<String>,
    compare_right_msgs: Vec<Message>,
    /// Attention tab: global list of requests from every session.
    attention_open: bool,
    /// Review tab: working-tree diffs with per-hunk decisions and comments.
    review_open: bool,
    review_diffs: Vec<opaline_client::FileDiff>,
    /// What the Review tab shows: the working tree or one turn.
    review_mode: ReviewMode,
    /// User message the shown turn starts at (None: the newest turn).
    review_turn_from: Option<String>,
    review_selected: usize,
    review_accept: std::collections::HashMap<String, Vec<bool>>,
    review_comments: std::collections::HashMap<String, String>,
    /// Line the user selected in the review patch (new-file line number).
    review_line: Option<usize>,
    /// Comments attached to one line: (file, line, text).
    review_line_comments: Vec<(String, usize, String)>,
    /// Draft of the next line comment.
    review_line_draft: String,
    /// Event log tab: recent server events, oldest first, bounded.
    log_open: bool,
    events: std::collections::VecDeque<String>,
    /// Persisted settings (connection, last session, panel state).
    settings: crate::settings::Settings,
    /// Global "needs you" items aggregated from the event stream.
    attention: Vec<crate::attention::AttentionItem>,
    /// Tools window (MCP, skills, session memory) and its data.
    mcp_open: bool,
    mcp_servers: Vec<opaline_client::McpServer>,
    skills: Vec<opaline_client::SkillInfo>,
    /// Selected skill id and its editable body.
    skill_selected: Option<String>,
    skill_edit: String,
    skill_dirty: bool,
    skill_new_name: String,
    /// Directory new skills are written to.
    skills_dir: String,
    /// References of the location (the memory workspace is one of them).
    references: Vec<opaline_client::ReferenceInfo>,
    /// Provider/integration browser (its own window).
    providers: crate::providers::ProvidersState,
    providers_open: bool,
    /// Durable instruction entries of the open session.
    instructions: Vec<serde_json::Value>,
    instruction_key: String,
    instruction_value: String,
    /// Message a revert is staged at (shown as a banner over the timeline).
    revert: Option<String>,
    /// Commit message of the git panel and the last shell result.
    commit_message: String,
    shell_result: Option<(String, String, String)>,
    /// Context inspector window and the loaded index/usage of the session.
    context_open: bool,
    context_raw: Option<serde_json::Value>,
    context_usage_full: Option<serde_json::Value>,
    /// Files already registered with the server's watcher.
    watched: std::collections::HashSet<String>,
    /// Short-lived notification: (shown at, text).
    toast: Option<(Instant, String)>,
    /// A new request arrived: flash the taskbar/dock once on the next frame.
    attention_flash: bool,
    /// Quick open (Ctrl+P): query buffer, results and debounce state.
    quick_query: Option<String>,
    quick_results: Vec<FsEntry>,
    quick_dirty: bool,
    quick_edited: Instant,
    /// The quick-open field still needs the keyboard focus.
    quick_focus: bool,
    /// Command palette (Ctrl+Shift+P): query and selected row.
    palette: Option<PaletteState>,
    /// Slash commands registered on the server.
    commands: Vec<opaline_client::CommandInfo>,
    /// Filter of the model picker.
    model_search: String,
    /// The composer had the keyboard focus in the previous frame.
    composer_focus: bool,
}

/// Quote one argument for the server's PowerShell shell
/// (single quotes are literal except a doubled one; newlines are folded).
pub fn ps_quote(s: &str) -> String {
    let flat = s.replace(['\r', '\n'], " ");
    format!("'{}'", flat.replace('\'', "''"))
}

/// Models matching `needle` in provider, id or name, grouped by provider
/// (stable order) so the picker reads like a catalog.
pub fn filter_models(models: &[ModelInfo], needle: &str) -> Vec<ModelInfo> {
    let needle = needle.trim().to_lowercase();
    let mut out: Vec<ModelInfo> = models
        .iter()
        .filter(|m| {
            needle.is_empty()
                || m.provider_id.to_lowercase().contains(&needle)
                || m.id.to_lowercase().contains(&needle)
                || m.name.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.provider_id
            .cmp(&b.provider_id)
            .then_with(|| a.label().cmp(&b.label()))
    });
    out
}

/// Case-insensitive substring filter over palette entries.
fn filter_palette(items: &[(String, PaletteAction)], needle: &str) -> Vec<(String, PaletteAction)> {
    let needle = needle.to_lowercase();
    items
        .iter()
        .filter(|(label, _)| needle.is_empty() || label.to_lowercase().contains(&needle))
        .cloned()
        .collect()
}

/// Argument text of a palette slash query: "/review branch main" -> "branch main".
fn slash_args(query: &str) -> String {
    if !query.starts_with('/') {
        return String::new();
    }
    query
        .split_once(' ')
        .map(|(_, r)| r.trim().to_string())
        .unwrap_or_default()
}

/// Open command palette state.
struct PaletteState {
    query: String,
    /// Index of the highlighted row in the filtered list.
    sel: usize,
}

/// One entry of the command palette.
#[derive(Debug, Clone, PartialEq)]
enum PaletteAction {
    View(View),
    ToggleFiles,
    ToggleConnection,
    ToggleMcp,
    NewSession,
    NewWorktree,
    RefreshSessions,
    ExportJson,
    ExportSkill,
    Fork,
    Handoff,
    Archive(bool),
    Compact,
    Slash { name: String },
}

struct FileTab {
    path: String,
    bytes: usize,
    text: Option<String>,
    error: Option<String>,
    loading: bool,
    editing: bool,
}

/// Parent of a root-relative directory (`""` for the root).
fn parent_rel(dir: &str) -> String {
    let d = dir.trim_end_matches(['/', '\\']);
    match d.rfind(['/', '\\']) {
        Some(i) => d[..i].to_string(),
        None => String::new(),
    }
}

enum FileAction {
    Save { path: String, text: String },
    Reload { path: String },
}

/// Source of the diffs in the Review tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewMode {
    /// Uncommitted changes of the location.
    Working,
    /// Files changed by one agent turn.
    Turn,
}

/// Destructive actions that must be confirmed first.
#[derive(Debug, Clone)]
enum Confirm {
    DeleteSession(String),
    CloseTab(usize),
    ApplyReview(String),
    /// Stage a revert at this message id.
    Revert(String),
    /// Remove this stored credential.
    Credential(String),
    /// Run this command on the server after confirmation.
    Shell(String),
}

fn file_view(ui: &mut egui::Ui, tab: &mut FileTab) -> Option<FileAction> {
    let is_diff = tab.path.starts_with("diff: ");
    let path = tab.path.clone();
    let mut action = None;
    ui.horizontal(|ui| {
        ui.strong(&tab.path);
        ui.small(format!("{} bytes", tab.bytes));
        if !is_diff && !tab.loading && tab.error.is_none() {
            ui.separator();
            if ui.button(if tab.editing { "Editing" } else { "Edit" }).clicked() {
                tab.editing = !tab.editing;
            }
            if tab.editing {
                let save = ui.button("Save").clicked()
                    || ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S));
                if save
                    && let Some(text) = &tab.text {
                        action = Some(FileAction::Save { path: tab.path.clone(), text: text.clone() });
                    }
                if ui.button("Reload").clicked() {
                    action = Some(FileAction::Reload { path: tab.path.clone() });
                }
            }
        }
    });
    ui.separator();
    if tab.loading {
        ui.spinner();
        return action;
    }
    if let Some(err) = &tab.error {
        ui.colored_label(ui.visuals().warn_fg_color, err);
        return action;
    }
    let Some(text) = &mut tab.text else {
        ui.small("(no content)");
        return action;
    };
    if tab.editing {
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(text)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(24),
            );
        });
    } else {
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            highlighted_text(ui, &path, text);
        });
    }
    action
}

/// Token colors for the file viewer on the current (dark) theme.
fn token_color(kind: crate::highlight::Kind, base: egui::Color32) -> egui::Color32 {
    use crate::highlight::Kind;
    match kind {
        Kind::Keyword => egui::Color32::from_rgb(0xff, 0x8a, 0x4d),
        Kind::Str => egui::Color32::from_rgb(0x9e, 0xd1, 0x7a),
        Kind::Comment => egui::Color32::from_rgb(0x7a, 0x82, 0x90),
        Kind::Number => egui::Color32::from_rgb(0x7c, 0xc4, 0xe8),
        Kind::Punct => base.gamma_multiply(0.75),
        Kind::Text => base,
    }
}

/// Render file text with syntax highlighting when the language is known and
/// the file is small enough; plain monospace otherwise.
pub fn highlighted_text(ui: &mut egui::Ui, path: &str, text: &str) {
    use crate::highlight::{highlight_lines, lang_for_path, Lang};
    let lang = lang_for_path(path);
    let too_big = text.len() > 512 * 1024 || text.lines().count() > 8000;
    if lang == Lang::Plain || too_big {
        ui.monospace(text);
        return;
    }
    let font = egui::FontId::monospace(13.0);
    let base = ui.visuals().text_color();
    for spans in highlight_lines(text, lang, 8000) {
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = f32::INFINITY;
        for s in spans {
            job.append(
                &s.text,
                0.0,
                egui::TextFormat {
                    font_id: font.clone(),
                    color: token_color(s.kind, base),
                    ..Default::default()
                },
            );
        }
        ui.label(job);
    }
}

/// Seed a form's draft answers from field defaults (and empty values).
fn init_form_answers(fields: &[serde_json::Value]) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    for f in fields {
        let key = match f.get("key").and_then(|k| k.as_str()) {
            Some(k) => k,
            None => continue,
        };
        let value = match f.get("type").and_then(|t| t.as_str()).unwrap_or("string") {
            "boolean" => f.get("default").cloned().unwrap_or(serde_json::Value::Bool(false)),
            "number" | "integer" => f
                .get("default")
                .cloned()
                .unwrap_or(serde_json::Value::Number(0.into())),
            "multiselect" => f
                .get("default")
                .cloned()
                .unwrap_or(serde_json::Value::Array(Vec::new())),
            _ => f
                .get("default")
                .cloned()
                .unwrap_or(serde_json::Value::String(String::new())),
        };
        out.insert(key.to_string(), value);
    }
    out
}

/// One form field: a widget per declared type.
fn form_field_ui(
    ui: &mut egui::Ui,
    field: &serde_json::Value,
    answers: &mut serde_json::Map<String, serde_json::Value>,
) {
    let key = match field.get("key").and_then(|k| k.as_str()) {
        Some(k) => k,
        None => return,
    };
    let kind = field.get("type").and_then(|t| t.as_str()).unwrap_or("string");
    let label = field
        .get("label")
        .or_else(|| field.get("title"))
        .and_then(|l| l.as_str())
        .unwrap_or(key);
    ui.label(egui::RichText::new(label).strong());
    if let Some(d) = field.get("description").and_then(|d| d.as_str()) {
        ui.small(d);
    }
    let cur = answers.get(key).cloned().unwrap_or(serde_json::Value::Null);
    match kind {
        "boolean" => {
            let mut v = cur.as_bool().unwrap_or(false);
            if ui.checkbox(&mut v, "").changed() {
                answers.insert(key.into(), serde_json::Value::Bool(v));
            }
        }
        "number" | "integer" => {
            let mut v = cur.as_f64().unwrap_or(0.0);
            let mut dv = egui::DragValue::new(&mut v).speed(if kind == "integer" { 1.0 } else { 0.1 });
            if let Some(min) = field.get("minimum").and_then(|m| m.as_f64()) {
                dv = dv.range(min..=field.get("maximum").and_then(|m| m.as_f64()).unwrap_or(f64::MAX));
            }
            if ui.add(dv).changed() {
                let num = if kind == "integer" {
                    serde_json::json!(v.round() as i64)
                } else {
                    serde_json::json!(v)
                };
                answers.insert(key.into(), num);
            }
        }
        "multiselect" => {
            let mut chosen: Vec<String> = cur
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let options = field.get("options").and_then(|o| o.as_array()).cloned().unwrap_or_default();
            let mut changed = false;
            for opt in options {
                let value = opt
                    .get("value")
                    .and_then(|v| v.as_str())
                    .or_else(|| opt.as_str())
                    .unwrap_or("")
                    .to_string();
                let text = opt.get("label").and_then(|l| l.as_str()).unwrap_or(&value).to_string();
                let mut on = chosen.contains(&value);
                if ui.checkbox(&mut on, text).changed() {
                    changed = true;
                    if on {
                        chosen.push(value);
                    } else {
                        chosen.retain(|c| c != &value);
                    }
                }
            }
            if changed {
                answers.insert(key.into(), serde_json::json!(chosen));
            }
        }
        "external" => {
            let url = field.get("url").and_then(|u| u.as_str()).unwrap_or("");
            ui.label(format!("external step: {url}"));
        }
        _ => {
            let mut v = cur.as_str().unwrap_or("").to_string();
            let resp = match field.get("options").and_then(|o| o.as_array()) {
                Some(opts) => {
                    let mut r = None;
                    // A menu button, not a ComboBox: its text is the
                    // accessible name of the widget.
                    ui.menu_button(cur.as_str().unwrap_or("").to_string(), |ui| {
                        for opt in opts {
                            let val = opt
                                .get("value")
                                .and_then(|x| x.as_str())
                                .or_else(|| opt.as_str())
                                .unwrap_or("");
                            let text = opt.get("label").and_then(|x| x.as_str()).unwrap_or(val);
                            if ui.selectable_value(&mut v, val.to_string(), text).clicked() {
                                r = Some(());
                            }
                        }
                    });
                    r
                }
                None => {
                    let hint = field.get("placeholder").and_then(|p| p.as_str()).unwrap_or("");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut v)
                            .hint_text(hint)
                            .desired_width(f32::INFINITY),
                    );
                    if resp.changed() { Some(()) } else { None }
                }
            };
            if resp.is_some() {
                answers.insert(key.into(), serde_json::Value::String(v));
            }
        }
    }
    ui.add_space(4.0);
}

/// Prompt built from the review: rejected hunks and comments per file.
pub fn review_prompt(
    diffs: &[opaline_client::FileDiff],
    accept: &std::collections::HashMap<String, Vec<bool>>,
    comments: &std::collections::HashMap<String, String>,
    line_comments: &[(String, usize, String)],
) -> String {
    let mut s = String::from("Review of my uncommitted changes:\n");
    let mut any = false;
    for d in diffs {
        let patch = crate::diff::parse_patch(&d.file, &d.patch);
        let rejected: Vec<usize> = accept
            .get(&d.file)
            .map(|a| {
                a.iter()
                    .enumerate()
                    .filter(|(i, ok)| !**ok && *i < patch.hunks.len())
                    .map(|(i, _)| i + 1)
                    .collect()
            })
            .unwrap_or_default();
        let comment = comments.get(&d.file).map(|c| c.trim()).unwrap_or("");
        if rejected.is_empty() && comment.is_empty() {
            continue;
        }
        any = true;
        s.push_str(&format!("- {}", d.file));
        if !rejected.is_empty() {
            s.push_str(&format!(
                ": revert hunk(s) {}",
                rejected.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")
            ));
        }
        if !comment.is_empty() {
            s.push_str(&format!(": {comment}"));
        }
        s.push('\n');
    }
    for (file, line, text) in line_comments {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        any = true;
        s.push_str(&format!("- {file}:{line}: {text}\n"));
    }
    if any {
        s.push_str("Please address these points.\n");
        s
    } else {
        String::new()
    }
}

/// Compact token count: 999, 12.3k, 1.2M.
fn fmt_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        format!("{:.1}M", n as f64 / 1e6)
    }
}

#[derive(Debug)]
enum SessionAction {
    Open(String),
    Rename(String, String),
    Delete(String),
    ExportJson(String),
    ExportSkill(String),
    Fork(String),
    Handoff(String),
    /// Open the transcript-import dialog.
    ImportDialog,
}

#[derive(Debug, PartialEq)]
struct SessionRow {
    id: String,
    depth: usize,
}

/// Depth-first order of sessions: children follow their parent, orphans and
/// cycles are rendered as roots (depth capped) so nothing disappears.
fn session_order(sessions: &[SessionInfo]) -> Vec<SessionRow> {
    let ids: std::collections::HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    let mut visited = std::collections::HashSet::new();
    let mut out = Vec::new();
    fn push_branch(
        sessions: &[SessionInfo],
        s: &SessionInfo,
        depth: usize,
        visited: &mut std::collections::HashSet<String>,
        out: &mut Vec<SessionRow>,
    ) {
        if depth > 8 || !visited.insert(s.id.clone()) {
            return;
        }
        out.push(SessionRow { id: s.id.clone(), depth });
        for c in sessions.iter().filter(|c| c.parent_id.as_deref() == Some(s.id.as_str())) {
            push_branch(sessions, c, depth + 1, visited, out);
        }
    }
    for s in sessions {
        let root = match s.parent_id.as_deref() {
            None => true,
            Some(pid) => !ids.contains(pid),
        };
        if root {
            push_branch(sessions, s, 0, &mut visited, &mut out);
        }
    }
    for s in sessions {
        if !visited.contains(s.id.as_str()) {
            push_branch(sessions, s, 0, &mut visited, &mut out);
        }
    }
    out
}

fn session_row(
    ui: &mut egui::Ui,
    s: &SessionInfo,
    depth: usize,
    selected: Option<&str>,
    actions: &mut Vec<SessionAction>,
) {
    let mut label = s.title_or_id();
    if s.time.busy() {
        label = format!("• {label}");
    }
    if let Some(t) = s.time.updated_millis() {
        label = format!("{}  ·  {}", label, ago(t));
    }
    // Cost and tokens are reference data: on hover, not in every row.
    let hover = match s.usage_label() {
        u if u.is_empty() => s.id.clone(),
        u => format!("{}  ·  {u}", s.id),
    };
    ui.horizontal(|ui| {
        ui.add_space(depth as f32 * 14.0);
        let resp = ui
            .selectable_label(selected == Some(s.id.as_str()), label)
            .on_hover_text(hover);
        if resp.clicked() {
            actions.push(SessionAction::Open(s.id.clone()));
        }
        resp.context_menu(|ui| {
            if ui.button("Rename...").clicked() {
                actions.push(SessionAction::Rename(s.id.clone(), s.title_or_id()));
                ui.close();
            }
            if ui.button("Fork session").clicked() {
                actions.push(SessionAction::Fork(s.id.clone()));
                ui.close();
            }
            if ui.button("Handoff to new session").clicked() {
                actions.push(SessionAction::Handoff(s.id.clone()));
                ui.close();
            }
            if ui
                .button("Import transcript...")
                .on_hover_text("Restore a session from an exported JSON file")
                .clicked()
            {
                actions.push(SessionAction::ImportDialog);
                ui.close();
            }
            if ui.button("Export session JSON").clicked() {
                actions.push(SessionAction::ExportJson(s.id.clone()));
                ui.close();
            }
            if ui.button("Export as skill").clicked() {
                actions.push(SessionAction::ExportSkill(s.id.clone()));
                ui.close();
            }
            if ui.button("Delete session").clicked() {
                actions.push(SessionAction::Delete(s.id.clone()));
                ui.close();
            }
        });
    });
}

fn session_list_ui(
    ui: &mut egui::Ui,
    sessions: &[SessionInfo],
    selected: Option<&str>,
    filter: &str,
    actions: &mut Vec<SessionAction>,
) {
    let needle = filter.trim().to_lowercase();
    if !needle.is_empty() {
        for s in sessions
            .iter()
            .filter(|s| s.title_or_id().to_lowercase().contains(&needle))
        {
            session_row(ui, s, 0, selected, actions);
        }
        return;
    }
    for row in session_order(sessions) {
        if let Some(s) = sessions.iter().find(|s| s.id == row.id) {
            session_row(ui, s, row.depth, selected, actions);
        }
    }
}

/// Apply a `session.message.content.updated` payload: replace the content
/// parts of one message in place. Returns false when the message is not in the
/// timeline yet, so the caller refetches instead of dropping the update.
fn apply_content_update(messages: &mut [Message], data: &serde_json::Value) -> bool {
    let Some(id) = data.get("messageID").and_then(|v| v.as_str()) else {
        return false;
    };
    let Some(content) = data.get("content") else {
        return false;
    };
    let Ok(parts) = serde_json::from_value::<Vec<ContentPart>>(content.clone()) else {
        return false;
    };
    match messages.iter_mut().find(|m| m.id == id) {
        Some(m) => {
            m.content = parts;
            true
        }
        None => false,
    }
}

/// Whether any text of a message contains `needle` (already lowercase):
/// its text, description, shell command/output or content parts.
pub fn message_matches(m: &Message, needle: &str) -> bool {
    let in_text = |s: &Option<String>| {
        s.as_deref().map(|s| s.to_lowercase().contains(needle)).unwrap_or(false)
    };
    if in_text(&m.text) || in_text(&m.description) || in_text(&m.command) {
        return true;
    }
    if m.output_text().to_lowercase().contains(needle) {
        return true;
    }
    m.content.iter().any(|p| {
        p.text.as_deref().map(|s| s.to_lowercase().contains(needle)).unwrap_or(false)
            || p.tool_detail().map(|d| d.to_lowercase().contains(needle)).unwrap_or(false)
    })
}

/// Opaline accent (the orange of the design systems we studied).
/// The brand accent, used only for small live markers (attention, agent
/// names). The shell itself is monochrome like the chat apps it imitates.
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0xe8, 0xe9, 0xec);
const BG: egui::Color32 = egui::Color32::from_rgb(0x0e, 0x0f, 0x10);
const PANEL: egui::Color32 = egui::Color32::from_rgb(0x13, 0x14, 0x15);
const CARD: egui::Color32 = egui::Color32::from_rgb(0x1c, 0x1d, 0x20);
const CARD_USER: egui::Color32 = egui::Color32::from_rgb(0x24, 0x26, 0x2a);
const TEXT: egui::Color32 = egui::Color32::from_rgb(0xe8, 0xe9, 0xec);
pub(crate) const MUTED: egui::Color32 = egui::Color32::from_rgb(0x8b, 0x8e, 0x93);

/// One coherent dark theme: warm accent, soft panels, rounded controls.
pub fn apply_theme(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.extreme_bg_color = BG;
    v.faint_bg_color = egui::Color32::from_rgb(0x20, 0x24, 0x2c);
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = egui::Color32::from_gray(70);
    v.selection.stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(200));
    v.hyperlink_color = egui::Color32::from_rgb(0x9d, 0xb4, 0xff);
    v.widgets.noninteractive.bg_fill = PANEL;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x2c, 0x31, 0x3b));
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT);
    v.widgets.inactive.bg_fill = egui::Color32::from_rgb(0x24, 0x28, 0x31);
    v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(0x24, 0x28, 0x31);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT);
    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(0x2d, 0x32, 0x3d);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0x2d, 0x32, 0x3d);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    v.widgets.active.bg_fill = egui::Color32::from_gray(90);
    v.widgets.active.weak_bg_fill = egui::Color32::from_gray(90);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::WHITE);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = egui::CornerRadius::same(8);
    }
    v.window_corner_radius = egui::CornerRadius::same(12);
    v.menu_corner_radius = egui::CornerRadius::same(10);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals(v);
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = egui::vec2(10.0, 7.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.interact_size.y = 24.0;
    use egui::{FontFamily::Proportional, FontId, TextStyle};
    style.text_styles = [
        (TextStyle::Heading, FontId::new(19.0, Proportional)),
        (TextStyle::Body, FontId::new(14.0, Proportional)),
        (TextStyle::Button, FontId::new(14.0, Proportional)),
        (TextStyle::Small, FontId::new(11.0, Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, egui::FontFamily::Monospace)),
    ]
    .into();
    ctx.set_style_of(egui::Theme::Dark, style);
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Main views of the shell; exactly one is visible at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Chat,
    Design,
    Notes,
    Canvas,
    Board,
    Graph,
    Terminal,
    Compare,
    Review,
    Attention,
    Log,
    File,
}

/// Display name of a main view (the Attention tab carries its count).
fn view_name(v: View, attention: usize) -> String {
    match v {
        View::Chat => "Chat".into(),
        View::Design => "Design".into(),
        View::Notes => "Notes".into(),
        View::Canvas => "Canvas".into(),
        View::Board => "Board".into(),
        View::Graph => "Graph".into(),
        View::Terminal => "Terminal".into(),
        View::Compare => "Compare".into(),
        View::Review => "Review".into(),
        View::Attention if attention == 0 => "Attention".into(),
        View::Attention => format!("Attention ({attention})"),
        View::Log => "Log".into(),
        View::File => "File".into(),
    }
}

pub(crate) fn ago(millis: i64) -> String {
    let secs = ((now_millis() - millis) / 1000).max(0);
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

impl App {
    pub fn new(server: String, directory: Option<String>, password: Option<String>) -> Self {
        let settings = crate::settings::Settings::load().unwrap_or_default();
        let last_session = settings.last_session.clone();
        let worker = Worker::spawn(server.clone(), password.clone(), directory.clone());
        let _ = worker.tx.send(Cmd::RefreshSessions);
        let _ = worker.tx.send(Cmd::ListDir(String::new()));
        let _ = worker.tx.send(Cmd::GitStatus);
        let _ = worker.tx.send(Cmd::LoadCatalog);
        let _ = worker.tx.send(Cmd::LoadCommands);
        let _ = worker.tx.send(Cmd::LoadReferences);
        let _ = worker.tx.send(Cmd::LoadSkills);
        let mut app = Self {
            server_input: server,
            directory_input: directory.unwrap_or_default(),
            password_input: password.unwrap_or_default(),
            worker,
            sessions: Vec::new(),
            selected: None,
            messages: Vec::new(),
            older: None,
            composer: String::new(),
            drafts: std::collections::HashMap::new(),
            confirm: None,
            status: "connecting...".into(),
            error: None,
            running: false,
            last_refresh: Instant::now() - Duration::from_secs(1),
            refresh_pending: false,
            worktree_dialog: None,
            rename_dialog: None,
            import_dialog: None,
            search: String::new(),
            show_archived: false,
            timeline_search: String::new(),
            context_usage: None,
            attachments: Vec::new(),
            files_open: false,
            files_dir: String::new(),
            files_entries: Vec::new(),
            tabs: Vec::new(),
            active_tab: None,
            design: crate::design::DesignState::default(),
            design_open: false,
            git: None,
            inbox: Vec::new(),
            catalog_models: Vec::new(),
            catalog_agents: Vec::new(),
            model_pick: None,
            agent_pick: None,
            permissions: Vec::new(),
            forms: Vec::new(),
            form_answers: std::collections::HashMap::new(),
            terminal_open: false,
            terminal: crate::vt::Vt::new(40, 120),
            terminal_input: String::new(),
            terminal_ready: false,
            terminal_id: None,
            canvas: crate::canvas::CanvasState::load().unwrap_or_default(),
            canvas_open: false,
            board: crate::board::BoardState::load().unwrap_or_default(),
            board_open: false,
            graph: crate::graph::GraphState::default(),
            graph_open: false,
            project_files: Vec::new(),
            project_links: Vec::new(),
            project_indexed: Instant::now() - Duration::from_secs(10),
            conn_open: false,
            styled: false,
            notes_open: false,
            notes_text: String::new(),
            notes_session: None,
            compare_open: false,
            compare_right: None,
            compare_right_msgs: Vec::new(),
            attention_open: false,
            review_open: false,
            review_diffs: Vec::new(),
            review_mode: ReviewMode::Working,
            review_turn_from: None,
            review_selected: 0,
            review_accept: std::collections::HashMap::new(),
            review_comments: std::collections::HashMap::new(),
            review_line: None,
            review_line_comments: Vec::new(),
            review_line_draft: String::new(),
            log_open: false,
            events: std::collections::VecDeque::new(),
            quick_query: None,
            quick_results: Vec::new(),
            quick_dirty: false,
            quick_edited: Instant::now(),
            quick_focus: false,
            palette: None,
            commands: Vec::new(),
            model_search: String::new(),
            composer_focus: false,
            settings,
            attention: Vec::new(),
            toast: None,
            attention_flash: false,
            mcp_open: false,
            mcp_servers: Vec::new(),
            skills: Vec::new(),
            skill_selected: None,
            skill_edit: String::new(),
            skill_dirty: false,
            skill_new_name: String::new(),
            skills_dir: String::new(),
            references: Vec::new(),
            providers: crate::providers::ProvidersState::default(),
            providers_open: false,
            instructions: Vec::new(),
            instruction_key: String::new(),
            instruction_value: String::new(),
            revert: None,
            commit_message: String::new(),
            shell_result: None,
            context_open: false,
            context_raw: None,
            context_usage_full: None,
            watched: std::collections::HashSet::new(),
        };
        // The files panel starts closed: the shell opens as one conversation.
        if let Some(last) = last_session {
            app.open(last);
        }
        app.persist_settings();
        app
    }

    /// Write the connection, last session and panel state to disk.
    fn persist_settings(&mut self) {
        self.settings.server = Some(self.server_input.clone());
        self.settings.directory = if self.directory_input.trim().is_empty() {
            None
        } else {
            Some(self.directory_input.clone())
        };
        self.settings.last_session = self.selected.clone();
        if let Err(e) = self.settings.save() {
            self.error = Some(format!("saving settings: {e}"));
        }
    }

    fn reconnect(&mut self) {
        let dir = self.directory_input.trim();
        let pwd = self.password_input.trim();
        let _ = self.worker.tx.send(Cmd::Reconnect {
            server: self.server_input.trim().to_string(),
            password: if pwd.is_empty() { None } else { Some(pwd.to_string()) },
            directory: if dir.is_empty() { None } else { Some(dir.to_string()) },
        });
        self.persist_settings();
        self.status = "reconnecting...".into();
        self.files_entries.clear();
        self.git = None;
        // Watches belong to the old server connection: register the open
        // files with the new one (the tab contents are reloaded as well).
        self.watched.clear();
        let open_tabs: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| !t.path.starts_with("diff: "))
            .map(|t| t.path.clone())
            .collect();
        for path in open_tabs {
            self.watched.insert(path.clone());
            let _ = self.worker.tx.send(Cmd::WatchFile(path.clone()));
            let _ = self.worker.tx.send(Cmd::ReadFile(path));
        }
        let _ = self.worker.tx.send(Cmd::ListDir(String::new()));
        let _ = self.worker.tx.send(Cmd::GitStatus);
        let _ = self.worker.tx.send(Cmd::LoadCatalog);
        let _ = self.worker.tx.send(Cmd::LoadCommands);
    }

    fn open(&mut self, id: String) {
        // The composer is one widget but the draft belongs to the session.
        if let Some(old) = &self.selected {
            self.drafts.insert(old.clone(), self.composer.clone());
        }
        self.composer = self.drafts.get(&id).cloned().unwrap_or_default();
        self.selected = Some(id.clone());
        self.persist_settings();
        if let Some(s) = self.sessions.iter().find(|s| s.id == id) {
            self.model_pick = s.model.as_ref().and_then(|m| m.get("id")).and_then(|v| v.as_str()).map(String::from);
            self.agent_pick = s.agent.clone();
            // The server's busy flag is the truth; the timeline tail is not
            // (a shell message at the end looks like work in flight).
            self.running = s.time.busy();
        } else {
            self.model_pick = None;
            self.agent_pick = None;
            self.running = false;
        }
        self.messages.clear();
        self.older = None;
        self.context_usage = None;
        self.context_raw = None;
        self.context_usage_full = None;
        self.revert = None;
        self.inbox.clear();
        self.permissions.clear();
        if self.notes_open {
            self.notes_text.clear();
            self.notes_session = None;
            let _ = self.worker.tx.send(Cmd::LoadNotes(id.clone()));
        }
        self.forms.clear();
        self.form_answers.clear();
        let _ = self.worker.tx.send(Cmd::RefreshPermissions(id.clone()));
        let _ = self.worker.tx.send(Cmd::RefreshForms(id.clone()));
        let _ = self.worker.tx.send(Cmd::OpenSession(id));
    }

    fn send(&mut self) {
        let text = self.composer.trim().to_string();
        let Some(session) = self.selected.clone() else {
            self.error = Some("select a session first".into());
            return;
        };
        if text.is_empty() {
            return;
        }
        self.composer.clear();
        self.drafts.remove(&session);
        self.running = true;
        let files = std::mem::take(&mut self.attachments);
        let _ = self.worker.tx.send(Cmd::Prompt { session, text, files });
    }

    /// Files dropped onto the window become attachments of the next prompt.
    fn accept_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        for path in dropped {
            match PromptFile::from_path(&path) {
                Ok(f) => {
                    self.status = format!("attached {}", f.name);
                    self.attachments.push(f);
                }
                Err(e) => self.error = Some(format!("attach {}: {e}", path.display())),
            }
        }
    }

    fn drain(&mut self) {
        while let Ok(msg) = self.worker.rx.try_recv() {
            match msg {
                Msg::Sessions(s) => {
                    if let Some(sel) = &self.selected
                        && !s.iter().any(|x| &x.id == sel) {
                            self.selected = None;
                            self.messages.clear();
                        }
                    self.sessions = s;
                    self.error = None;
                }
                Msg::Messages { session, messages, older } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.messages = messages;
                        self.older = older;
                    }
                }
                Msg::OlderMessages { session, messages, older } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        let mut merged = messages;
                        merged.append(&mut self.messages);
                        self.messages = merged;
                        self.older = older;
                    }
                }
                Msg::Event(ev) => {
                    push_bounded(&mut self.events, event_line(&ev, now_millis()), EVENT_LOG_MAX);
                    if ev.kind == "filesystem.changed"
                        && let Some(file) = ev.data.get("file").and_then(|f| f.as_str()) {
                            let file = opaline_client::normalize_path(file);
                            let reload: Vec<String> = self
                                .tabs
                                .iter()
                                .filter(|t| {
                                    !t.editing
                                        && !t.loading
                                        && !t.path.starts_with("diff: ")
                                        && opaline_client::normalize_path(&t.path) == file
                                })
                                .map(|t| t.path.clone())
                                .collect();
                            for path in reload {
                                let _ = self.worker.tx.send(Cmd::ReadFile(path));
                            }
                        }
                    if let Some(change) =
                        crate::attention::change_from_event(&ev.kind, &ev.data, now_millis())
                    {
                        match change {
                            crate::attention::AttentionChange::Add(item) => {
                                let text = format!(
                                    "{} in {}: {}",
                                    item.kind.label(),
                                    item.session,
                                    item.summary
                                );
                                crate::attention::upsert(&mut self.attention, item);
                                self.toast = Some((Instant::now(), text));
                                self.attention_flash = true;
                            }
                            crate::attention::AttentionChange::Remove { session, kind } => {
                                crate::attention::remove(&mut self.attention, &session, kind);
                            }
                        }
                    }
                    let mine = match (&self.selected, ev.session_id()) {
                        (Some(sel), Some(id)) => sel == &id,
                        (Some(_), None) => true,
                        _ => false,
                    };
                    if mine {
                        if ev.kind == "session.execution.started" {
                            self.running = true;
                        } else if ev.kind.starts_with("session.execution.") {
                            self.running = false;
                        }
                        // Streaming assistant content is applied in place;
                        // anything not understood falls back to a refetch.
                        if ev.kind.starts_with("form.")
                            && let Some(id) = &self.selected {
                                let _ = self.worker.tx.send(Cmd::RefreshForms(id.clone()));
                            }
                        if ev.kind.starts_with("permission.")
                            && let Some(id) = &self.selected {
                                let _ = self.worker.tx.send(Cmd::RefreshPermissions(id.clone()));
                            }
                        let applied = ev.kind == "session.message.content.updated"
                            && apply_content_update(&mut self.messages, &ev.data);
                        if !applied
                            && (ev.kind.starts_with("message.")
                                || ev.kind.starts_with("session.")
                                || ev.kind.starts_with("tool."))
                        {
                            self.refresh_pending = true;
                        }
                    }
                    // Events that invalidate something the GUI caches:
                    // refresh the matching data instead of waiting for a
                    // manual Refresh.
                    match ev.kind.as_str() {
                        "skill.updated"
                            if self.mcp_open => {
                                let _ = self.worker.tx.send(Cmd::LoadSkills);
                            }
                        "mcp.status.changed" | "mcp.tools.changed" | "mcp.resources.changed"
                            if self.mcp_open => {
                                let _ = self.worker.tx.send(Cmd::LoadMcp);
                            }
                        "reference.updated" => {
                            let _ = self.worker.tx.send(Cmd::LoadReferences);
                        }
                        "filesystem.changed"
                            if self.canvas_open && self.project_indexed.elapsed() > Duration::from_secs(2) => {
                                self.project_indexed = Instant::now();
                                let _ = self.worker.tx.send(Cmd::IndexProject);
                            }
                        "vcs.branch.updated" => {
                            let _ = self.worker.tx.send(Cmd::GitStatus);
                        }
                        "worktree.ready" | "worktree.failed" => {
                            let _ = self.worker.tx.send(Cmd::RefreshSessions);
                        }
                        "session.created" | "session.deleted" | "session.renamed" | "session.forked"
                        | "session.moved" | "session.archived" | "session.unarchived"
                            if self.last_refresh.elapsed() > Duration::from_millis(500) => {
                                let _ = self.worker.tx.send(Cmd::RefreshSessions);
                                self.last_refresh = Instant::now();
                            }
                        _ => {}
                    }
                    if ev.kind == "server.connected" {
                        self.status = "connected".into();
                        // The stream is volatile: anything may have been missed
                        // while it was down, so reload the open session.
                        if let Some(id) = &self.selected {
                            let _ = self.worker.tx.send(Cmd::OpenSession(id.clone()));
                        }
                    }
                }
                Msg::ContextUsage { session, usage } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.context_usage = Some(usage);
                    }
                }
                Msg::Created(s) => {
                    self.status = format!("created {}", s.id);
                    let _ = self.worker.tx.send(Cmd::RefreshSessions);
                    self.open(s.id);
                }
                Msg::FoundFiles(entries) => self.quick_results = entries,
                Msg::McpServers(servers) => self.mcp_servers = servers,
                Msg::Skills(skills) => {
                    if let Some(id) = &self.skill_selected
                        && !skills.iter().any(|s| &s.id == id)
                    {
                        self.skill_selected = None;
                        self.skill_edit.clear();
                        self.skill_dirty = false;
                    }
                    if self.skills_dir.is_empty() {
                        // <config>/skills/<name>/SKILL.md -> <config>/skills
                        if let Some(s) = skills.iter().find(|s| !s.path.is_empty()) {
                            let dir = std::path::Path::new(&s.path)
                                .parent()
                                .and_then(|p| p.parent())
                                .map(|p| p.display().to_string())
                                .unwrap_or_default();
                            self.skills_dir = dir;
                        }
                    }
                    self.skills = skills;
                }
                Msg::References(refs) => self.references = refs,
                Msg::ProjectIndex { files, links } => {
                    self.project_files = files;
                    self.project_links = links;
                }
                Msg::Integrations { integrations, credentials, providers } => {
                    self.providers.set_integrations(integrations, credentials, providers);
                }
                Msg::OauthStarted { integration, info } => {
                    self.providers.oauth_started(&integration, &info);
                }
                Msg::OauthStatus { status, message } => {
                    self.providers.oauth_status(&status, message.as_deref());
                }
                Msg::CommandStarted { integration, info } => {
                    self.providers.command_started(&integration, &info);
                }
                Msg::CommandStatus { status, message } => {
                    self.providers.command_status(&status, message.as_deref());
                }
                Msg::ShellOutput { command, status, output } => {
                    self.shell_result = Some((command, status, output));
                }
                Msg::RevertStaged { session, message } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.revert = Some(message);
                    }
                }
                Msg::RevertDone { session, applied } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.revert = None;
                        self.status = if applied { "revert applied".into() } else { "revert cancelled".into() };
                    }
                }
                Msg::ContextInfo { session, raw, usage } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.context_raw = Some(raw);
                        self.context_usage_full = Some(usage);
                    }
                }
                Msg::Instructions { session, entries } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.instructions = entries;
                    }
                }
                Msg::SkillFile { id, text, error, .. } => {
                    if self.skill_selected.as_deref() == Some(id.as_str()) && !self.skill_dirty {
                        self.skill_edit = text;
                    }
                    if let Some(e) = error {
                        self.error = Some(e);
                    }
                }
                Msg::ComposerText(text) => {
                    if !self.composer.is_empty() {
                        self.composer.push_str("\n\n");
                    }
                    self.composer.push_str(&text);
                    self.status = "handoff prompt ready in the composer".into();
                }
                Msg::DirEntries { path, entries } => {
                    self.files_dir = path;
                    self.files_entries = entries;
                }
                Msg::GitStatus { info, files } => self.git = Some((info, files)),
                Msg::ReviewDiffs(diffs) => {
                    for d in &diffs {
                        self.review_accept
                            .entry(d.file.clone())
                            .or_insert_with(|| vec![true; crate::diff::parse_patch(&d.file, &d.patch).hunks.len()]);
                    }
                    self.review_diffs = diffs;
                    if self.review_selected >= self.review_diffs.len() {
                        self.review_selected = 0;
                    }
                }
                Msg::TerminalData(text) => {
                    // The VT grid handles control sequences itself and
                    // bounds its scrollback, so no ANSI stripping here.
                    self.terminal.feed(&text);
                }
                Msg::TerminalReady => self.terminal_ready = true,
                Msg::TerminalId(id) => self.terminal_id = Some(id),
                Msg::TerminalExited => {
                    self.terminal_ready = false;
                    // The PTY thread is gone: let the next Start create one.
                    let _ = self.worker.tx.send(Cmd::StopTerminal);
                }
                Msg::Forms { session, forms } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        // Seed drafts for new forms from field defaults.
                        for f in &forms {
                            let id = f.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
                            self.form_answers.entry(id).or_insert_with(|| {
                                let fields = f.get("fields").and_then(|x| x.as_array()).cloned().unwrap_or_default();
                                init_form_answers(&fields)
                            });
                        }
                        let live: std::collections::HashSet<String> = forms
                            .iter()
                            .filter_map(|f| f.get("id").and_then(|i| i.as_str()).map(String::from))
                            .collect();
                        self.form_answers.retain(|k, _| live.contains(k));
                        self.forms = forms;
                    }
                }
                Msg::Permissions { session, requests } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.permissions = requests;
                    }
                }
                Msg::SideMessages { slot, session, messages } => {
                    if slot == 1 && self.compare_right.as_deref() == Some(session.as_str()) {
                        self.compare_right_msgs = messages;
                    }
                }
                Msg::Notes { session, text } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.notes_text = text;
                        self.notes_session = Some(session);
                    }
                }
                Msg::DesignHtml { url, html } => {
                    let n = self.design.apply_html(&html);
                    self.status = format!("imported {n} design tokens from {url}");
                }
                Msg::Commands(commands) => self.commands = commands,
                Msg::Catalog { models, agents } => {
                    self.catalog_models = models;
                    self.catalog_agents = agents;
                }
                Msg::Inbox { session, items } => {
                    if self.selected.as_deref() == Some(session.as_str()) {
                        self.inbox = items;
                    }
                }
                Msg::FileContent { path, bytes, text, error } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.path == path) {
                        tab.bytes = bytes;
                        // A save round-trip must not clobber an edit in progress.
                        if !tab.editing || text.is_none() {
                            tab.text = text;
                        }
                        tab.error = error;
                        tab.loading = false;
                    }
                }
                Msg::Status(s) => self.status = s,
                Msg::Error(e) => self.error = Some(e),
            }
        }
        if self.refresh_pending && self.last_refresh.elapsed() > Duration::from_millis(300) {
            if let Some(id) = &self.selected {
                let _ = self.worker.tx.send(Cmd::OpenSession(id.clone()));
            }
            self.refresh_pending = false;
            self.last_refresh = Instant::now();
        }
    }

    fn top_bar(&mut self, root: &mut egui::Ui) {
        egui::Panel::top("top").show(root, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Opaline").strong());
                ui.separator();
                self.view_switcher(ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(&self.status).small().color(MUTED));
                    ui.separator();
                    if ui
                        .selectable_label(self.mcp_open, "Tools")
                        .on_hover_text("MCP servers, skills, memory and providers")
                        .clicked()
                    {
                        self.mcp_open = !self.mcp_open;
                        if self.mcp_open {
                            let _ = self.worker.tx.send(Cmd::LoadMcp);
                            let _ = self.worker.tx.send(Cmd::LoadSkills);
                            let _ = self.worker.tx.send(Cmd::LoadReferences);
                            let _ = self.worker.tx.send(Cmd::LoadProviders);
                            if let Some(id) = &self.selected {
                                let _ = self.worker.tx.send(Cmd::LoadInstructions(id.clone()));
                            }
                        }
                    }
                    if ui
                        .selectable_label(self.conn_open, "Connection")
                        .on_hover_text("server, directory and password")
                        .clicked()
                    {
                        self.conn_open = !self.conn_open;
                    }
                });
            });
            if self.conn_open {
                ui.horizontal(|ui| {
                    ui.label("server");
                    ui.add(egui::TextEdit::singleline(&mut self.server_input).desired_width(220.0));
                    ui.label("dir");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.directory_input)
                            .hint_text("(server default)")
                            .desired_width(180.0),
                    );
                    ui.label("password");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.password_input)
                            .password(true)
                            .desired_width(110.0),
                    );
                    if ui.button("Connect").clicked() {
                        self.reconnect();
                    }
                });
            }
            if let Some(err) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
        });
    }

    fn sidebar(&mut self, root: &mut egui::Ui) {
        egui::Panel::left("sessions")
            .resizable(true)
            .default_size(300.0)
            .show(root, |ui| {
                if ui
                    .add_sized(
                        [ui.available_width(), 30.0],
                        egui::Button::new(egui::RichText::new("+ New chat").strong())
                            .fill(ui.visuals().widgets.inactive.bg_fill),
                    )
                    .clicked()
                {
                    let _ = self.worker.tx.send(Cmd::NewSession);
                }
                ui.horizontal(|ui| {
                    if ui.small_button("Worktree").on_hover_text("New session in an isolated git worktree").clicked() {
                        self.worktree_dialog = Some((String::new(), String::new()));
                    }
                    if ui.small_button("Refresh").clicked() {
                        let _ = self.worker.tx.send(Cmd::RefreshSessions);
                    }
                    ui.checkbox(&mut self.show_archived, "archived");
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search chats")
                        .desired_width(f32::INFINITY),
                );
                ui.separator();
                let current = self.current_view();
                let mut want: Option<View> = None;
                egui::CollapsingHeader::new("Workspace")
                    .default_open(true)
                    .show(ui, |ui| {
                        for v in [
                            View::Design,
                            View::Notes,
                            View::Canvas,
                            View::Board,
                            View::Graph,
                            View::Terminal,
                            View::Compare,
                            View::Review,
                            View::Attention,
                            View::Log,
                        ] {
                            let name = view_name(v, self.attention.len());
                            if ui.selectable_label(current == v, name).clicked() {
                                want = Some(v);
                            }
                        }
                    });
                if let Some(v) = want {
                    self.switch_view(v);
                }
                ui.separator();
                let sessions: Vec<SessionInfo> = self
                    .sessions
                    .iter()
                    .filter(|s| self.show_archived || s.time.archived.is_none())
                    .cloned()
                    .collect();
                let selected = self.selected.clone();
                let search = self.search.clone();
                let mut actions = Vec::new();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    session_list_ui(ui, &sessions, selected.as_deref(), &search, &mut actions);
                });
                for a in actions {
                    match a {
                        SessionAction::Open(id) => self.open(id),
                        SessionAction::Rename(id, title) => self.rename_dialog = Some((id, title)),
                        SessionAction::Delete(id) => {
                            self.confirm = Some(Confirm::DeleteSession(id));
                        }
                        SessionAction::ExportJson(id) => {
                            let _ = self.worker.tx.send(Cmd::ExportSession {
                                session: id,
                                sanitize: false,
                                skill: false,
                            });
                        }
                        SessionAction::Fork(id) => {
                            let _ = self.worker.tx.send(Cmd::ForkSession(id));
                        }
                        SessionAction::Handoff(id) => {
                            let _ = self.worker.tx.send(Cmd::Handoff(id));
                        }
                        SessionAction::ImportDialog => {
                            self.import_dialog = Some(String::new());
                        }
                        SessionAction::ExportSkill(id) => {
                            let _ = self.worker.tx.send(Cmd::ExportSession {
                                session: id,
                                sanitize: true,
                                skill: true,
                            });
                        }
                    }
                }
            });
    }

    /// Yes/no dialog in front of destructive actions (delete, close an edited
    /// tab, overwrite a file with review decisions).
    fn confirm_window(&mut self, root: &mut egui::Ui) {
        let Some(action) = self.confirm.clone() else { return };
        let (title, text) = match &action {
            Confirm::DeleteSession(id) => ("Delete session", format!("Delete session {id} and its child sessions? This cannot be undone.")),
            Confirm::CloseTab(i) => {
                let path = self.tabs.get(*i).map(|t| t.path.clone()).unwrap_or_default();
                ("Close tab", format!("{path} has unsaved edits. Close it and lose them?"))
            }
            Confirm::ApplyReview(file) => (
                "Apply review",
                format!("Overwrite {file} with the accepted hunks? The current content is backed up first."),
            ),
            Confirm::Credential(id) => (
                "Remove credential",
                format!("Remove the stored credential {id}? Its provider stops working until it is connected again."),
            ),
            Confirm::Shell(cmd) => (
                "Run command",
                format!("Run on the server in the workspace: {cmd}"),
            ),
            Confirm::Revert(message) => (
                "Stage revert",
                format!(
                    "Rewind the session to message {message}? The timeline is staged first; it is applied only with 'Apply', and files are not touched."
                ),
            ),
        };
        let mut yes = false;
        let mut no = false;
        egui::Window::new(title)
            .id(egui::Id::unique("opaline-confirm"))
            .collapsible(false)
            .resizable(false)
            .show(root.ctx(), |ui| {
                ui.label(text);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new("Confirm").fill(ACCENT)).clicked() {
                        yes = true;
                    }
                    if ui.button("Cancel").clicked() {
                        no = true;
                    }
                });
            });
        if yes {
            self.confirm = None;
            match action {
                Confirm::DeleteSession(id) => {
                    let _ = self.worker.tx.send(Cmd::DeleteSession(id.clone()));
                    if self.selected.as_deref() == Some(id.as_str()) {
                        self.selected = None;
                        self.messages.clear();
                        self.older = None;
                    }
                }
                Confirm::CloseTab(i) => {
                    if i < self.tabs.len() {
                        self.tabs.remove(i);
                        self.active_tab = match self.active_tab {
                            Some(a) if a == i => None,
                            Some(a) if a > i => Some(a - 1),
                            other => other,
                        };
                    }
                }
                Confirm::ApplyReview(file) => {
                    let accepted = self.review_accept.get(&file).cloned().unwrap_or_default();
                    let _ = self.worker.tx.send(Cmd::ApplyReview { file, accepted });
                }
                Confirm::Revert(message) => {
                    if let Some(session) = self.selected.clone() {
                        let _ = self.worker.tx.send(Cmd::RevertStage { session, message });
                    }
                }
                Confirm::Shell(cmd) => {
                    let _ = self.worker.tx.send(Cmd::RunShell(cmd));
                }
                Confirm::Credential(id) => {
                    let _ = self.worker.tx.send(Cmd::RemoveCredential(id));
                }
            }
        } else if no {
            self.confirm = None;
        }
    }

    /// Import an exported transcript: a JSON file written by 'Export session
    /// JSON' (the server refuses a session id that already exists).
    fn import_window(&mut self, root: &mut egui::Ui) {
        let Some(mut path) = self.import_dialog.take() else { return };
        let mut run = false;
        let mut close = false;
        let exports = crate::settings::data_dir().join("exports").display().to_string();
        egui::Window::new("Import transcript")
            .id(egui::Id::unique("import-transcript"))
            .collapsible(false)
            .resizable(false)
            .show(root.ctx(), |ui| {
                ui.label("Path of the exported session JSON:");
                ui.add(
                    egui::TextEdit::singleline(&mut path)
                        .hint_text(&exports)
                        .desired_width(460.0),
                );
                ui.horizontal(|ui| {
                    if ui.button("Import").clicked() {
                        run = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        if run {
            let _ = self.worker.tx.send(Cmd::ImportTranscript(path.clone()));
        } else if !close {
            self.import_dialog = Some(path);
        }
    }

    fn rename_window(&mut self, root: &mut egui::Ui) {
        let Some(mut dialog) = self.rename_dialog.take() else {
            return;
        };
        let mut apply = false;
        let mut close = false;
        egui::Window::new("Rename session")
            .collapsible(false)
            .resizable(false)
            .show(root.ctx(), |ui| {
                ui.text_edit_singleline(&mut dialog.1);
                ui.horizontal(|ui| {
                    if ui.button("Rename").clicked() {
                        apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        if apply {
            let _ = self.worker.tx.send(Cmd::RenameSession {
                session: dialog.0,
                title: dialog.1,
            });
        } else if !close {
            self.rename_dialog = Some(dialog);
        }
    }

    fn open_file(&mut self, path: String) {
        if let Some(i) = self.tabs.iter().position(|t| t.path == path) {
            self.active_tab = Some(i);
            self.select_view(View::File);
            return;
        }
        self.tabs.push(FileTab {
            path: path.clone(),
            bytes: 0,
            text: None,
            error: None,
            loading: true,
            editing: false,
        });
        self.active_tab = Some(self.tabs.len() - 1);
        self.select_view(View::File);
        if self.watched.insert(path.clone()) {
            let _ = self.worker.tx.send(Cmd::WatchFile(path.clone()));
        }
        let _ = self.worker.tx.send(Cmd::ReadFile(path));
    }

    fn files_panel(&mut self, root: &mut egui::Ui) {
        if !self.files_open {
            return;
        }
        egui::Panel::right("files")
            .resizable(true)
            .default_size(300.0)
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Files");
                    if ui.button("Up").clicked() {
                        let up = parent_rel(&self.files_dir);
                        let _ = self.worker.tx.send(Cmd::ListDir(up));
                    }
                    if ui.button("Refresh").clicked() {
                        let _ = self.worker.tx.send(Cmd::ListDir(self.files_dir.clone()));
                    }
                    if let Some(mem) = self.references.iter().find(|r| r.kind() == "local")
                        && ui
                            .button("Memory")
                            .on_hover_text(format!("{}: {}", mem.name, mem.path))
                            .clicked()
                    {
                        let _ = self.worker.tx.send(Cmd::ListDir(mem.path.clone()));
                    }
                });
                ui.small(if self.files_dir.is_empty() {
                    "(location root)"
                } else {
                    self.files_dir.as_str()
                });
                ui.separator();
                let entries = self.files_entries.clone();
                let mut open: Option<String> = None;
                let mut enter: Option<String> = None;
                egui::ScrollArea::vertical().id_salt("files-entries").show(ui, |ui| {
                    if entries.is_empty() {
                        ui.small("(empty)");
                    }
                    for e in &entries {
                        let name = e.name();
                        let label = if e.is_dir() { format!("[dir] {name}") } else { name };
                        if ui.selectable_label(false, label).on_hover_text(&e.path).clicked() {
                            if e.is_dir() {
                                enter = Some(e.path.clone());
                            } else {
                                open = Some(e.path.clone());
                            }
                        }
                    }
                });
                if let Some(d) = enter {
                    let _ = self.worker.tx.send(Cmd::ListDir(d));
                }
                if let Some(f) = open {
                    self.open_file(f);
                }
                ui.separator();
                let mut refresh = false;
                ui.horizontal(|ui| {
                    ui.strong("Git");
                    if let Some((info, files)) = &self.git {
                        ui.small(info.branch.current.clone().unwrap_or_default());
                        ui.small(format!("({} changed)", files.len()));
                    }
                    if ui.small_button("Refresh").clicked() {
                        refresh = true;
                    }
                });
                if refresh {
                    let _ = self.worker.tx.send(Cmd::GitStatus);
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Stage all").clicked() {
                        self.confirm = Some(Confirm::Shell("git add -A".into()));
                    }
                    let msg = self.commit_message.trim().to_string();
                    if ui
                        .add_enabled(!msg.is_empty(), egui::Button::new("Commit").small())
                        .clicked()
                    {
                        self.confirm = Some(Confirm::Shell(format!(
                            "git commit -m {}",
                            ps_quote(&msg)
                        )));
                    }
                    if ui.small_button("Push").clicked() {
                        self.confirm = Some(Confirm::Shell("git push".into()));
                    }
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.commit_message)
                        .hint_text("commit message")
                        .desired_width(f32::INFINITY),
                );
                let mut open_diff: Option<String> = None;
                if let Some((_, files)) = &self.git {
                    let files = files.clone();
                    egui::ScrollArea::vertical().id_salt("files-git").max_height(180.0).show(ui, |ui| {
                        for f in &files {
                            let label = format!(
                                "{}  +{} -{}",
                                f.file, f.additions, f.deletions
                            );
                            if ui
                                .selectable_label(false, label)
                                .on_hover_text(&f.status)
                                .clicked()
                            {
                                open_diff = Some(f.file.clone());
                            }
                        }
                    });
                }
                if let Some(file) = open_diff {
                    self.open_diff(file);
                }
            });
    }

    /// Open the working-tree diff of one file in a viewer tab.
    fn open_diff(&mut self, file: String) {
        let tab = format!("diff: {file}");
        if let Some(i) = self.tabs.iter().position(|t| t.path == tab) {
            self.active_tab = Some(i);
            self.select_view(View::File);
            return;
        }
        self.tabs.push(FileTab {
            path: tab.clone(),
            bytes: 0,
            text: None,
            error: None,
            loading: true,
            editing: false,
        });
        self.active_tab = Some(self.tabs.len() - 1);
        self.select_view(View::File);
        let _ = self.worker.tx.send(Cmd::GitDiff { file, tab });
    }

    /// Load the diffs of the current review mode.
    fn reload_review(&mut self) {
        match self.review_mode {
            ReviewMode::Working => {
                let _ = self.worker.tx.send(Cmd::LoadReview);
            }
            ReviewMode::Turn => {
                if let Some(session) = self.selected.clone() {
                    let _ = self.worker.tx.send(Cmd::LoadTurnDiff {
                        session,
                        from: self.review_turn_from.clone(),
                    });
                } else {
                    self.error = Some("select a session to review its turns".into());
                }
            }
        }
    }

    /// Which main view is showing (exactly one at a time).
    fn current_view(&self) -> View {
        if self.active_tab.is_some() {
            View::File
        } else if self.design_open {
            View::Design
        } else if self.notes_open {
            View::Notes
        } else if self.canvas_open {
            View::Canvas
        } else if self.board_open {
            View::Board
        } else if self.graph_open {
            View::Graph
        } else if self.terminal_open {
            View::Terminal
        } else if self.compare_open {
            View::Compare
        } else if self.review_open {
            View::Review
        } else if self.attention_open {
            View::Attention
        } else if self.log_open {
            View::Log
        } else {
            View::Chat
        }
    }

    /// Switch the main view, loading what it needs on first open (used by
    /// the tab bar and the command palette).
    fn switch_view(&mut self, v: View) {
        match v {
            View::Review if !self.review_open => {
                let _ = self.worker.tx.send(Cmd::LoadReview);
            }
            View::Terminal if !self.terminal_open => {
                let _ = self.worker.tx.send(Cmd::StartTerminal {
                    session: self.selected.clone(),
                });
            }
            View::Notes => {
                if let Some(id) = &self.selected
                    && self.notes_session.as_deref() != Some(id.as_str())
                {
                    self.notes_text.clear();
                    let _ = self.worker.tx.send(Cmd::LoadNotes(id.clone()));
                }
            }
            _ => {}
        }
        self.select_view(v);
    }

    /// Switch the main view; file tabs are closed unless `v` is `File`.
    fn select_view(&mut self, v: View) {
        self.design_open = v == View::Design;
        self.notes_open = v == View::Notes;
        self.canvas_open = v == View::Canvas;
        self.board_open = v == View::Board;
        self.graph_open = v == View::Graph;
        self.terminal_open = v == View::Terminal;
        self.compare_open = v == View::Compare;
        self.log_open = v == View::Log;
        self.review_open = v == View::Review;
        self.attention_open = v == View::Attention;
        if v != View::File {
            self.active_tab = None;
        }
    }

    /// Borderless view switcher (Chat, More, Files) shown in the top bar.
    fn view_switcher(&mut self, ui: &mut egui::Ui) {
        let current = self.current_view();
        let mut want: Option<View> = None;
        let text = |ui: &mut egui::Ui, on: bool, name: String| {
            ui.add(egui::Button::new(
                egui::RichText::new(name).color(if on {
                    ui.visuals().strong_text_color()
                } else {
                    MUTED
                }),
            )
            .frame(false))
            .clicked()
        };
        if text(ui, current == View::Chat, "Chat".into()) {
            want = Some(View::Chat);
        }
        if !matches!(current, View::Chat | View::File) {
            let name = view_name(current, self.attention.len());
            if text(ui, true, name) {
                want = Some(View::Chat);
            }
        }
        ui.menu_button(egui::RichText::new("More").color(MUTED), |ui| {
            for (n, v) in [
                View::Design,
                View::Notes,
                View::Canvas,
                View::Board,
                View::Graph,
                View::Terminal,
                View::Compare,
                View::Review,
                View::Attention,
                View::Log,
            ]
            .into_iter()
            .enumerate()
            {
                let name = view_name(v, self.attention.len());
                let shortcut = if n == 9 { "Ctrl+0".to_string() } else { format!("Ctrl+{}", n + 1) };
                if ui
                    .selectable_label(current == v, format!("{name}   {shortcut}"))
                    .clicked()
                {
                    want = Some(v);
                    ui.close();
                }
            }
        });
        let mut close: Option<usize> = None;
        let mut open_tab: Option<usize> = None;
        for (i, tab) in self.tabs.iter().enumerate() {
            let name = tab
                .path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&tab.path)
                .to_string();
            let resp = ui.selectable_label(self.active_tab == Some(i), name);
            if resp.clicked() {
                open_tab = Some(i);
                want = None;
            }
            resp.on_hover_text(&tab.path);
            if ui.small_button("x").clicked() {
                close = Some(i);
            }
        }
        if let Some(i) = open_tab {
            self.active_tab = Some(i);
            self.select_view(View::File);
        }
        if let Some(i) = close {
            if self.tabs.get(i).map(|t| t.editing).unwrap_or(false) {
                self.confirm = Some(Confirm::CloseTab(i));
            } else {
                self.tabs.remove(i);
                self.active_tab = match self.active_tab {
                    Some(a) if a == i => None,
                    Some(a) if a > i => Some(a - 1),
                    other => other,
                };
            }
        }
        if let Some(v) = want {
            self.switch_view(v);
        }
        if text(ui, self.files_open, "Files".into()) {
            self.files_open = !self.files_open;
        }
    }

    /// Every palette entry for the current state, with its action.
    fn palette_items(&self) -> Vec<(String, PaletteAction)> {
        let mut items = vec![
            ("Open chat".to_string(), PaletteAction::View(View::Chat)),
            ("Open design".into(), PaletteAction::View(View::Design)),
            ("Open notes".into(), PaletteAction::View(View::Notes)),
            ("Open canvas".into(), PaletteAction::View(View::Canvas)),
            ("Open board".into(), PaletteAction::View(View::Board)),
            ("Open graph".into(), PaletteAction::View(View::Graph)),
            ("Open terminal".into(), PaletteAction::View(View::Terminal)),
            ("Open compare".into(), PaletteAction::View(View::Compare)),
            ("Open review".into(), PaletteAction::View(View::Review)),
            ("Open attention center".into(), PaletteAction::View(View::Attention)),
            ("Open event log".into(), PaletteAction::View(View::Log)),
            ("Toggle files panel".into(), PaletteAction::ToggleFiles),
            ("Toggle connection settings".into(), PaletteAction::ToggleConnection),
            ("Toggle MCP servers".into(), PaletteAction::ToggleMcp),
            ("New session".into(), PaletteAction::NewSession),
            ("New session in worktree".into(), PaletteAction::NewWorktree),
            ("Refresh sessions".into(), PaletteAction::RefreshSessions),
        ];
        if self.selected.is_some() {
            items.extend([
                ("Export session JSON".into(), PaletteAction::ExportJson),
                ("Export session as skill".into(), PaletteAction::ExportSkill),
                ("Fork session".into(), PaletteAction::Fork),
                ("Handoff to new session".into(), PaletteAction::Handoff),
                ("Archive session".into(), PaletteAction::Archive(true)),
                ("Unarchive session".into(), PaletteAction::Archive(false)),
                ("Compact session".into(), PaletteAction::Compact),
            ]);
        }
        for c in &self.commands {
            items.push((
                format!("/{}  {}", c.name, c.description.clone().unwrap_or_default()),
                PaletteAction::Slash { name: c.name.clone() },
            ));
        }
        items
    }

    /// Execute one palette action.
    fn run_palette(&mut self, action: PaletteAction, query: &str) {
        let session = self.selected.clone();
        match action {
            PaletteAction::View(v) => self.switch_view(v),
            PaletteAction::ToggleFiles => {
                self.files_open = !self.files_open;
                self.persist_settings();
            }
            PaletteAction::ToggleConnection => self.conn_open = !self.conn_open,
            PaletteAction::ToggleMcp => {
                self.mcp_open = !self.mcp_open;
                if self.mcp_open {
                    let _ = self.worker.tx.send(Cmd::LoadMcp);
                }
            }
            PaletteAction::NewSession => {
                let _ = self.worker.tx.send(Cmd::NewSession);
            }
            PaletteAction::NewWorktree => self.worktree_dialog = Some((String::new(), String::new())),
            PaletteAction::RefreshSessions => {
                let _ = self.worker.tx.send(Cmd::RefreshSessions);
            }
            PaletteAction::ExportJson | PaletteAction::ExportSkill => {
                let Some(id) = session else {
                    self.error = Some("select a session first".into());
                    return;
                };
                let skill = action == PaletteAction::ExportSkill;
                let _ = self.worker.tx.send(Cmd::ExportSession { session: id, sanitize: skill, skill });
            }
            PaletteAction::Fork => {
                if let Some(id) = session {
                    let _ = self.worker.tx.send(Cmd::ForkSession(id));
                }
            }
            PaletteAction::Handoff => {
                if let Some(id) = session {
                    let _ = self.worker.tx.send(Cmd::Handoff(id));
                }
            }
            PaletteAction::Archive(archived) => {
                if let Some(id) = session {
                    let _ = self.worker.tx.send(Cmd::ArchiveSession { session: id, archived });
                }
            }
            PaletteAction::Compact => {
                if let Some(id) = session {
                    let _ = self.worker.tx.send(Cmd::CompactSession(id));
                }
            }
            PaletteAction::Slash { name } => {
                let Some(id) = session else {
                    self.error = Some("select a session to run a command in".into());
                    return;
                };
                // "/review branch main" runs /review with "branch main".
                let rest = slash_args(query);
                let _ = self.worker.tx.send(Cmd::RunCommand { session: id, name, text: rest });
            }
        }
    }

    /// Ctrl+Shift+P command palette: application commands and the server's
    /// slash commands, filtered by substring, Enter or click to run.
    fn palette_window(&mut self, root: &mut egui::Ui) {
        let toggle = root.input(|i| {
            i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::P)
        });
        if toggle {
            self.palette = match self.palette {
                Some(_) => None,
                None => Some(PaletteState { query: String::new(), sel: 0 }),
            };
        }
        // Take the state out so the item list can borrow `self` immutably.
        let Some(mut state) = self.palette.take() else { return };
        let query = state.query.clone();
        let needle = query.to_lowercase();
        // (filter_palette expects the already lowercased needle)
        let items = filter_palette(&self.palette_items(), &needle);
        if state.sel >= items.len() {
            state.sel = items.len().saturating_sub(1);
        }
        let up = root.input(|i| i.key_pressed(egui::Key::ArrowUp));
        let down = root.input(|i| i.key_pressed(egui::Key::ArrowDown));
        if up {
            state.sel = state.sel.saturating_sub(1);
        }
        if down && !items.is_empty() {
            state.sel = (state.sel + 1).min(items.len() - 1);
        }
        let mut run: Option<PaletteAction> = None;
        let mut close = false;
        let sel = state.sel;
        egui::Window::new("Command palette")
            .id(egui::Id::unique("command-palette"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 80.0))
            .show(root.ctx(), |ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut state.query)
                        .hint_text("command... (Ctrl+Shift+P)")
                        .desired_width(460.0),
                );
                resp.request_focus();
                if resp.changed() {
                    state.sel = 0;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    if let Some((_, action)) = items.get(sel) {
                        run = Some(action.clone());
                    }
                    close = true;
                }
                ui.separator();
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (i, (label, action)) in items.iter().enumerate() {
                        if ui.selectable_label(i == sel, label).clicked() {
                            run = Some(action.clone());
                            close = true;
                        }
                    }
                    if items.is_empty() {
                        ui.small("no matching command");
                    }
                });
            });
        if let Some(action) = run {
            self.run_palette(action, &query);
        }
        if !close {
            self.palette = Some(state);
        }
    }

    /// Ctrl+P palette: file search with a short debounce and Enter/click to
    /// open the highlighted result.
    fn quick_open_window(&mut self, root: &mut egui::Ui) {
        // Toggle with Ctrl+P / Cmd+P.
        if root.input(|i| i.modifiers.command && !i.modifiers.shift && i.key_pressed(egui::Key::P)) {
            if self.quick_query.is_some() {
                self.quick_query = None;
            } else {
                self.quick_query = Some(String::new());
                self.quick_results.clear();
                self.quick_focus = true;
            }
        }
        let Some(query) = self.quick_query.as_mut() else {
            return;
        };
        if self.quick_dirty && self.quick_edited.elapsed() > Duration::from_millis(250) {
            let q = query.clone();
            if q.trim().len() >= 2 {
                let _ = self.worker.tx.send(Cmd::FindFiles(q));
            }
            self.quick_dirty = false;
        }
        let mut close = false;
        let mut open: Option<String> = None;
        let results = self.quick_results.clone();
        egui::Window::new("Open file")
            .id(egui::Id::unique("quick-open"))
            .collapsible(false)
            .resizable(false)
            .show(root.ctx(), |ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(query)
                        .hint_text("file name... (Ctrl+P)")
                        .desired_width(420.0),
                );
                if self.quick_focus {
                    resp.request_focus();
                    self.quick_focus = false;
                }
                if resp.changed() {
                    self.quick_dirty = true;
                    self.quick_edited = Instant::now();
                }
                // Enter opens the first result while the field still has the
                // focus (lost_focus never fires while typing).
                if ui.input(|i| i.key_pressed(egui::Key::Enter))
                    && let Some(e) = results.iter().find(|e| !e.is_dir()) {
                        open = Some(e.path.clone());
                    }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                ui.separator();
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for e in results.iter().filter(|e| !e.is_dir()).take(30) {
                        if ui.selectable_label(false, &e.path).clicked() {
                            open = Some(e.path.clone());
                        }
                    }
                });
            });
        if let Some(path) = open {
            self.open_file(path);
            close = true;
        }
        if close {
            self.quick_query = None;
        }
    }

    fn worktree_window(&mut self, root: &mut egui::Ui) {
        let Some(mut dialog) = self.worktree_dialog.take() else {
            return;
        };
        let mut create = false;
        let mut close = false;
        egui::Window::new("New session in worktree")
            .collapsible(false)
            .resizable(false)
            .show(root.ctx(), |ui| {
                ui.label(
                    "Creates a git worktree of the current project and opens a session inside it, so \
                     parallel agents work on isolated checkouts.",
                );
                ui.horizontal(|ui| {
                    ui.label("name");
                    ui.text_edit_singleline(&mut dialog.0);
                });
                ui.horizontal(|ui| {
                    ui.label("branch");
                    ui.text_edit_singleline(&mut dialog.1);
                });
                ui.horizontal(|ui| {
                    if ui.button("Create").clicked() {
                        create = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        if create {
            let _ = self.worker.tx.send(Cmd::NewWorktreeSession {
                name: dialog.0,
                branch: dialog.1,
            });
        } else if !close {
            self.worktree_dialog = Some(dialog);
        }
    }

    fn compare_panel(&mut self, ui: &mut egui::Ui) {
        let left = self.selected.clone();
        let mut pick: Option<String> = None;
        ui.horizontal(|ui| {
            ui.strong("Compare");
            ui.label(left.as_deref().unwrap_or("(left: select a session)"));
            ui.label("vs");
            let right_label = self
                .compare_right
                .as_deref()
                .and_then(|id| self.sessions.iter().find(|s| s.id == id))
                .map(|s| s.title_or_id())
                .unwrap_or_else(|| "(right)".into());
            ui.menu_button(right_label, |ui| {
                    let sessions = self.sessions.clone();
                    for s in &sessions {
                        if Some(&s.id) == left.as_ref() {
                            continue;
                        }
                        if ui
                            .selectable_label(self.compare_right.as_deref() == Some(s.id.as_str()), s.title_or_id())
                            .clicked()
                        {
                            pick = Some(s.id.clone());
                        }
                    }
                });
            if ui.button("Refresh").clicked()
                && let Some(r) = &self.compare_right {
                    let _ = self.worker.tx.send(Cmd::LoadMessagesFor { session: r.clone(), slot: 1 });
                }
        });
        if let Some(p) = pick {
            self.compare_right = Some(p.clone());
            self.compare_right_msgs.clear();
            let _ = self.worker.tx.send(Cmd::LoadMessagesFor { session: p, slot: 1 });
        }
        ui.separator();
        let left_msgs = self.messages.clone();
        let right_msgs = self.compare_right_msgs.clone();
        ui.columns(2, |cols| {
            cols[0].strong("left");
            egui::ScrollArea::vertical().id_salt("cmp_left").auto_shrink([false, false]).show(&mut cols[0], |ui| {
                for m in &left_msgs {
                    message_ui(ui, m);
                }
            });
            cols[1].strong("right");
            egui::ScrollArea::vertical().id_salt("cmp_right").auto_shrink([false, false]).show(&mut cols[1], |ui| {
                for m in &right_msgs {
                    message_ui(ui, m);
                }
            });
        });
    }

    fn attention_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Needs attention");
            ui.small(format!("{} item(s)", self.attention.len()));
            if ui.button("Clear").clicked() {
                self.attention.clear();
            }
        });
        ui.separator();
        if self.attention.is_empty() {
            ui.small("Nothing is waiting. Permissions and questions from every session appear here.");
            return;
        }
        let items = self.attention.clone();
        let mut open: Option<String> = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for it in &items {
                let title = self
                    .sessions
                    .iter()
                    .find(|s| s.id == it.session)
                    .map(|s| s.title_or_id())
                    .unwrap_or_else(|| it.session.clone());
                egui::Frame::new()
                    .fill(CARD)
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(it.kind.label()).strong().color(ACCENT));
                            ui.label(&title);
                            ui.small(&it.summary);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Open").clicked() {
                                    open = Some(it.session.clone());
                                }
                            });
                        });
                    });
                ui.add_space(4.0);
            }
        });
        if let Some(id) = open {
            self.select_view(View::Chat);
            self.open(id);
        }
    }

    /// Floating notification in the top-right corner for a few seconds.
    fn toast_ui(&mut self, root: &mut egui::Ui) {
        let Some((shown, text)) = &self.toast else { return };
        if shown.elapsed() > Duration::from_secs(4) {
            self.toast = None;
            return;
        }
        let text = text.clone();
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-16.0, 16.0))
            .order(egui::Order::Foreground)
            .show(root.ctx(), |ui| {
                egui::Frame::new()
                    .fill(CARD)
                    .stroke(egui::Stroke::new(1.0, ACCENT))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(text).color(TEXT));
                    });
            });
        root.ctx().request_repaint_after(Duration::from_millis(250));
    }

    fn review_panel(&mut self, ui: &mut egui::Ui) {
        let mut reload = false;
        let mut mode = self.review_mode;
        let mut turn = self.review_turn_from.clone();
        ui.horizontal(|ui| {
            ui.strong("Review");
            ui.small(format!("{} changed files", self.review_diffs.len()));
            if ui.selectable_value(&mut mode, ReviewMode::Working, "Working tree").clicked() {
                reload = true;
            }
            if ui.selectable_value(&mut mode, ReviewMode::Turn, "Turn").clicked() {
                reload = true;
            }
            if mode == ReviewMode::Turn {
                let users: Vec<(String, String)> = self
                    .messages
                    .iter()
                    .filter(|m| m.is_user())
                    .map(|m| {
                        let text = m.text.clone().unwrap_or_default();
                        (m.id.clone(), truncate(&text, 36))
                    })
                    .collect();
                let turn_label = match &turn {
                    Some(id) => users
                        .iter()
                        .find(|(u, _)| u == id)
                        .map(|(_, l)| l.clone())
                        .unwrap_or_else(|| id.clone()),
                    None => "(newest turn)".into(),
                };
                ui.menu_button(turn_label, |ui| {
                        if ui.selectable_label(turn.is_none(), "(newest turn)").clicked() {
                            turn = None;
                            reload = true;
                        }
                        for (id, label) in &users {
                            if ui.selectable_label(turn.as_deref() == Some(id.as_str()), label).clicked() {
                                turn = Some(id.clone());
                                reload = true;
                            }
                        }
                    });
            }
            if ui.button("Refresh").clicked() {
                reload = true;
            }
            if ui.button("Send comments to agent").clicked() {
                if let Some(id) = &self.selected {
                    let text = review_prompt(
                        &self.review_diffs,
                        &self.review_accept,
                        &self.review_comments,
                        &self.review_line_comments,
                    );
                    if text.trim().is_empty() {
                        self.status = "no comments or rejections to send".into();
                    } else {
                        let _ = self.worker.tx.send(Cmd::Prompt {
                            session: id.clone(),
                            text,
                            files: Vec::new(),
                        });
                    }
                } else {
                    self.error = Some("select a session to send the review to".into());
                }
            }
        });
        self.review_mode = mode;
        self.review_turn_from = turn;
        if reload {
            self.reload_review();
        }
        ui.separator();
        if self.review_diffs.is_empty() {
            ui.small(match self.review_mode {
                ReviewMode::Working => "No working-tree changes.",
                ReviewMode::Turn => "This turn changed no files.",
            });
            return;
        }
        ui.horizontal_top(|ui| {
            egui::Panel::left("review-files")
                .resizable(true)
                .default_size(240.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for (i, d) in self.review_diffs.iter().enumerate() {
                            let label = format!("{}  +{} -{}", d.file, d.additions, d.deletions);
                            if ui.selectable_label(self.review_selected == i, label).clicked() {
                                self.review_selected = i;
                            }
                        }
                    });
                });
            let idx = self.review_selected.min(self.review_diffs.len() - 1);
            let file = self.review_diffs[idx].file.clone();
            let patch = crate::diff::parse_patch(&file, &self.review_diffs[idx].patch);
            let decisions = self.review_accept.entry(file.clone()).or_insert_with(|| vec![true; patch.hunks.len()]);
            let mut apply = false;
            egui::CentralPanel::default().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(&file);
                    if self.review_mode == ReviewMode::Working
                        && ui.button("Apply decisions").clicked()
                    {
                        apply = true;
                    }
                    if ui.button("Open as file").clicked() {
                        let _ = self.worker.tx.send(Cmd::ReadFile(file.clone()));
                    }
                });
                let mut selected = self.review_line;
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    if let Some(line) = diff_hunks_selectable(ui, &patch, decisions, &mut selected) {
                        selected = Some(line);
                    }
                });
                self.review_line = selected;
                ui.separator();
                let comment = self.review_comments.entry(file.clone()).or_default();
                ui.label("Comment for the agent");
                ui.add(egui::TextEdit::multiline(comment).desired_rows(2).desired_width(f32::INFINITY));
                ui.separator();
                match self.review_line {
                    Some(line) => {
                        ui.label(format!("Line comment at {file}:{line}"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.review_line_draft)
                                .hint_text("what is wrong on this line")
                                .desired_width(f32::INFINITY),
                        );
                        if ui
                            .add_enabled(
                                !self.review_line_draft.trim().is_empty(),
                                egui::Button::new("Add line comment"),
                            )
                            .clicked()
                        {
                            let text = std::mem::take(&mut self.review_line_draft);
                            self.review_line_comments.push((file.clone(), line, text));
                        }
                    }
                    None => {
                        ui.small("Click a line in the patch to comment on it.");
                    }
                }
                let mut drop_comment: Option<usize> = None;
                for (i, (f, line, text)) in self.review_line_comments.iter().enumerate() {
                    if f != &file {
                        continue;
                    }
                    ui.horizontal(|ui| {
                        ui.monospace(format!("{line}:"));
                        ui.small(truncate(text, 120));
                        if ui.small_button("x").clicked() {
                            drop_comment = Some(i);
                        }
                    });
                }
                if let Some(i) = drop_comment {
                    self.review_line_comments.remove(i);
                }
            });
            if apply {
                self.confirm = Some(Confirm::ApplyReview(file.clone()));
            }
        });
    }

    fn notes_panel(&mut self, ui: &mut egui::Ui) {
        let Some(session) = self.selected.clone() else {
            ui.centered_and_justified(|ui| ui.label("Select a session to keep notes for it."));
            return;
        };
        ui.horizontal(|ui| {
            ui.strong("Notes");
            ui.small(&session);
            if ui.button("Save").clicked() {
                let _ = self.worker.tx.send(Cmd::SaveNotes {
                    session: session.clone(),
                    text: self.notes_text.clone(),
                });
            }
            if ui.button("Reload").clicked() {
                let _ = self.worker.tx.send(Cmd::LoadNotes(session.clone()));
            }
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(self.notes_text.clone());
            }
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.notes_text)
                        .hint_text("Free-form notes for this session (saved into the workspace)...")
                        .desired_width(f32::INFINITY)
                        .desired_rows(30),
                );
            });
    }

    fn terminal_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Terminal");
            ui.small(if self.terminal_ready { "connected" } else { "connecting/exited" });
            if ui.button("Clear").clicked() {
                self.terminal = crate::vt::Vt::new(40, 120);
            }
            if ui.button("Detach").on_hover_text("Close the connection; a session terminal keeps running").clicked() {
                let _ = self.worker.tx.send(Cmd::StopTerminal);
                self.terminal_open = false;
            }
            if let Some(id) = self.terminal_id.clone()
                && ui.button("Kill shell").clicked() {
                    let _ = self.worker.tx.send(Cmd::KillTerminal(id));
                    self.terminal_open = false;
                }
        });
        ui.separator();
        let font = egui::FontId::monospace(13.0);
        let row_h = ui.text_style_height(&egui::TextStyle::Monospace).max(1.0);
        let char_w = ui
            .painter()
            .layout_no_wrap("M".into(), font, egui::Color32::WHITE)
            .size()
            .x
            .max(1.0);
        let avail = ui.available_size();
        let cols = ((avail.x / char_w).floor() as usize).clamp(20, 400);
        let rows = (((avail.y - 64.0).max(80.0) / row_h).floor() as usize).clamp(5, 200);
        if cols != self.terminal.cols() || rows != self.terminal.rows() {
            self.terminal.resize(rows, cols);
            let _ = self.worker.tx.send(Cmd::TerminalResize {
                cols: cols as u32,
                rows: rows as u32,
            });
        }
        let height = (ui.available_height() - 32.0).max(80.0);
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .max_height(height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                terminal_ui(ui, &self.terminal);
            });
        ui.separator();
        let resp = ui.add(
            egui::TextEdit::singleline(&mut self.terminal_input)
                .hint_text("command, Enter to send")
                .desired_width(f32::INFINITY),
        );
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if enter || (resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
            let line = format!("{}\r", self.terminal_input);
            self.terminal_input.clear();
            let _ = self.worker.tx.send(Cmd::TerminalInput(line));
            resp.request_focus();
        }
    }

    fn form_window(&mut self, root: &mut egui::Ui) {
        if self.forms.is_empty() {
            return;
        }
        let forms = self.forms.clone();
        let mut submit: Option<(String, serde_json::Value)> = None;
        let mut cancel: Option<String> = None;
        for form in &forms {
            let id = form.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
            let title = form.get("title").and_then(|t| t.as_str()).unwrap_or("Question from the agent");
            let fields = form.get("fields").and_then(|x| x.as_array()).cloned().unwrap_or_default();
            let mut open = true;
            egui::Window::new(title)
                .id(egui::Id::unique(("form", &id)))
                .collapsible(false)
                .resizable(true)
                .open(&mut open)
                .show(root.ctx(), |ui| {
                    let answers = self.form_answers.entry(id.clone()).or_default();
                    for f in &fields {
                        form_field_ui(ui, f, answers);
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Submit").clicked() {
                            submit = Some((id.clone(), serde_json::Value::Object(answers.clone())));
                        }
                        if ui.button("Dismiss").clicked() {
                            cancel = Some(id.clone());
                        }
                    });
                });
        }
        if let (Some((form, answer)), Some(session)) = (submit, self.selected.clone()) {
            let _ = self.worker.tx.send(Cmd::ReplyForm { session, form, answer });
        }
        if let (Some(form), Some(session)) = (cancel, self.selected.clone()) {
            let _ = self.worker.tx.send(Cmd::CancelForm { session, form });
        }
    }

    /// Provider browser: integrations, auth flows and stored credentials.
    fn providers_window(&mut self, root: &mut egui::Ui) {
        if !self.providers_open {
            return;
        }
        let actions = egui::Window::new("Providers")
            .id(egui::Id::unique("providers-window"))
            .collapsible(false)
            .resizable(true)
            .default_size([900.0, 700.0])
            .open(&mut self.providers_open)
            .show(root.ctx(), |ui| self.providers.ui(ui))
            // `inner` is `None` when the window is collapsed.
            .and_then(|r| r.inner)
            .unwrap_or_default();
        for action in actions {
            use crate::providers::ProvidersAction as A;
            match action {
                A::Refresh => {
                    let _ = self.worker.tx.send(Cmd::LoadProviders);
                }
                A::ConnectKey { integration, key } => {
                    let _ = self.worker.tx.send(Cmd::ConnectProvider { integration, key });
                }
                A::ConnectExternal { integration, method } => {
                    let _ = self.worker.tx.send(Cmd::ConnectExternal { integration, method });
                }
                A::StartOauth { integration, method } => {
                    let _ = self.worker.tx.send(Cmd::OauthStart { integration, method });
                }
                A::PollOauth { integration, attempt } => {
                    let _ = self.worker.tx.send(Cmd::OauthPoll { integration, attempt });
                }
                A::CompleteOauth { integration, attempt, code } => {
                    let _ = self.worker.tx.send(Cmd::OauthComplete { integration, attempt, code });
                }
                A::CancelOauth { integration, attempt } => {
                    let _ = self.worker.tx.send(Cmd::OauthCancel { integration, attempt });
                }
                A::StartCommand { integration, method } => {
                    let _ = self.worker.tx.send(Cmd::CommandStart { integration, method });
                }
                A::PollCommand { integration, attempt } => {
                    let _ = self.worker.tx.send(Cmd::CommandPoll { integration, attempt });
                }
                A::CancelCommand { integration, attempt } => {
                    let _ = self.worker.tx.send(Cmd::CommandCancel { integration, attempt });
                }
                A::Activate(id) => {
                    let _ = self.worker.tx.send(Cmd::ActivateCredential(id));
                }
                A::RemoveCredential(id) => {
                    self.confirm = Some(Confirm::Credential(id));
                }
            }
        }
    }

    /// Output of the last server shell command (git actions).
    fn shell_window(&mut self, root: &mut egui::Ui) {
        let Some((command, status, output)) = self.shell_result.clone() else {
            return;
        };
        let mut open = true;
        let mut close = false;
        egui::Window::new("Shell output")
            .id(egui::Id::unique("shell-output"))
            .collapsible(false)
            .resizable(true)
            .default_size([560.0, 320.0])
            .open(&mut open)
            .show(root.ctx(), |ui| {
                ui.horizontal(|ui| {
                    ui.monospace(&command);
                    ui.small(&status);
                });
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.monospace(if output.is_empty() { "(no output)" } else { &output });
                });
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        if !open || close {
            self.shell_result = None;
        }
    }

    /// Context inspector: the wire-ordered parts of the model context with
    /// their token counts, plus the usage summary.
    fn context_window(&mut self, root: &mut egui::Ui) {
        if !self.context_open {
            return;
        }
        let raw = self.context_raw.clone();
        let usage = self.context_usage_full.clone();
        let mut refresh = false;
        egui::Window::new("Context inspector")
            .id(egui::Id::unique("context-window"))
            .collapsible(false)
            .resizable(true)
            .default_size([620.0, 520.0])
            .open(&mut self.context_open)
            .show(root.ctx(), |ui| {
                if let Some(u) = &usage {
                    let measured = u.get("window").and_then(|w| w.get("measured")).and_then(|m| m.as_u64()).unwrap_or(0);
                    let limit = u.get("window").and_then(|w| w.get("limit")).and_then(|m| m.as_u64()).unwrap_or(0);
                    let estimated = u.get("estimatedTotal").and_then(|e| e.as_u64()).unwrap_or(0);
                    ui.horizontal(|ui| {
                        ui.strong(format!("{} / {}", fmt_tokens(measured.max(estimated)), fmt_tokens(limit)));
                        ui.small(format!(
                            "measured {} · estimated {} · compacted {}",
                            fmt_tokens(measured),
                            fmt_tokens(estimated),
                            u.get("compacted").and_then(|c| c.as_bool()).unwrap_or(false)
                        ));
                    });
                    let media = u.get("media");
                    if let Some(m) = media {
                        let count = m.get("count").and_then(|c| c.as_u64()).unwrap_or(0);
                        let bytes = m.get("bytes").and_then(|b| b.as_u64()).unwrap_or(0);
                        if count > 0 {
                            ui.small(format!("media: {count} item(s), {bytes} bytes"));
                        }
                    }
                }
                ui.separator();
                let parts = raw
                    .as_ref()
                    .and_then(|r| r.get("parts"))
                    .and_then(|p| p.as_array())
                    .cloned()
                    .unwrap_or_default();
                if parts.is_empty() {
                    ui.small("Nothing loaded yet. Press Refresh.");
                }
                let total: u64 = parts.iter().map(|p| p.get("tokens").and_then(|t| t.as_u64()).unwrap_or(0)).sum();
                ui.small(format!("{} part(s), {} tokens", parts.len(), fmt_tokens(total)));
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    egui::Grid::new("context-parts").num_columns(6).striped(true).show(ui, |ui| {
                        for h in ["#", "slot", "category", "title", "tokens", "chars"] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for p in &parts {
                            let n = |k: &str| p.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
                            ui.monospace(n("index").to_string());
                            ui.label(p.get("slot").and_then(|s| s.as_str()).unwrap_or(""));
                            ui.label(p.get("category").and_then(|s| s.as_str()).unwrap_or(""));
                            let title = p.get("title").and_then(|s| s.as_str()).unwrap_or("");
                            let text = p.get("text").and_then(|s| s.as_str()).unwrap_or("");
                            ui.label(title).on_hover_text(truncate(text, 2000));
                            ui.monospace(fmt_tokens(n("tokens")));
                            ui.monospace(n("chars").to_string());
                            ui.end_row();
                        }
                    });
                });
                ui.separator();
                if ui.button("Refresh").clicked() {
                    refresh = true;
                }
            });
        if refresh && let Some(id) = &self.selected {
            let _ = self.worker.tx.send(Cmd::LoadContext(id.clone()));
        }
    }

    /// Tools window: MCP servers, skills and the open session's durable
    /// memory (instruction entries), plus the references of the location.
    fn tools_window(&mut self, root: &mut egui::Ui) {
        if !self.mcp_open {
            return;
        }
        let servers = self.mcp_servers.clone();
        let skills = self.skills.clone();
        let refs = self.references.clone();
        let instructions = self.instructions.clone();
        let has_session = self.selected.is_some();
        let selected_skill = self
            .skill_selected
            .clone()
            .and_then(|id| skills.iter().find(|s| s.id == id).cloned());
        let mut toggle: Option<(String, bool)> = None;
        let mut activate: Option<String> = None;
        let mut save_skill: Option<(String, String)> = None;
        let mut create_skill: Option<(String, String)> = None;
        let mut delete_instruction: Option<String> = None;
        let mut put_instruction: Option<(String, serde_json::Value)> = None;
        let mut inject: Option<String> = None;
        let mut browse: Option<String> = None;
        egui::Window::new("Tools")
            .id(egui::Id::unique("mcp-window"))
            .collapsible(false)
            .resizable(true)
            .default_size([600.0, 560.0])
            .open(&mut self.mcp_open)
            .show(root.ctx(), |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    // ---- MCP servers ----
                    egui::CollapsingHeader::new(format!("MCP servers ({})", servers.len()))
                        .default_open(true)
                        .show(ui, |ui| {
                            if servers.is_empty() {
                                ui.small("No MCP servers are configured on the server.");
                            }
                            for s in &servers {
                                ui.horizontal(|ui| {
                                    let connected = s.status.status == "connected";
                                    ui.label(if connected { "●" } else { "○" });
                                    ui.strong(s.label());
                                    ui.small(&s.status.status);
                                    if let Some(err) = &s.status.error {
                                        ui.small(egui::RichText::new(err).color(ui.visuals().error_fg_color));
                                    }
                                    if ui.button(if connected { "Disconnect" } else { "Connect" }).clicked() {
                                        toggle = Some((s.name.clone(), !connected));
                                    }
                                });
                            }
                            if ui.button("Refresh").clicked() {
                                let _ = self.worker.tx.send(Cmd::LoadMcp);
                            }
                        });

                    // ---- skills ----
                    egui::CollapsingHeader::new(format!("Skills ({})", skills.len()))
                        .default_open(false)
                        .show(ui, |ui| {
                            for s in &skills {
                                let label = format!(
                                    "{}  ({})",
                                    if s.name.is_empty() { s.id.clone() } else { s.name.clone() },
                                    s.path.rsplit(['/', '\\']).next().unwrap_or(&s.path)
                                );
                                if ui
                                    .selectable_label(self.skill_selected.as_deref() == Some(s.id.as_str()), label)
                                    .on_hover_text(s.description.clone().unwrap_or_default())
                                    .clicked()
                                {
                                    self.skill_selected = Some(s.id.clone());
                                    self.skill_edit = s.content.clone();
                                    self.skill_dirty = false;
                                    let _ = self.worker.tx.send(Cmd::SkillFile {
                                        id: s.id.clone(),
                                        file: String::new(),
                                    });
                                }
                            }
                            if let Some(s) = &selected_skill {
                                ui.separator();
                                ui.horizontal(|ui| {
                                    ui.strong(if s.name.is_empty() { s.id.clone() } else { s.name.clone() });
                                    ui.small(format!("autoinvoke: {}", s.autoinvoke.unwrap_or(false)));
                                    if ui.add_enabled(has_session, egui::Button::new("Activate in session")).clicked() {
                                        activate = Some(s.id.clone());
                                    }
                                    if ui.button("Save body").clicked() && self.skill_dirty {
                                        save_skill = Some((s.path.clone(), self.skill_edit.clone()));
                                    }
                                });
                                ui.small(&s.path);
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.skill_edit)
                                        .code_editor()
                                        .desired_rows(10)
                                        .desired_width(f32::INFINITY),
                                );
                                if ui
                                    .add(egui::TextEdit::singleline(&mut self.skill_edit))
                                    .changed()
                                {
                                    self.skill_dirty = true;
                                }
                            }
                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.label("new skill");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.skill_new_name)
                                        .hint_text("name")
                                        .desired_width(120.0),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.skills_dir)
                                        .hint_text("skills directory")
                                        .desired_width(260.0),
                                );
                                let name = self.skill_new_name.trim().to_string();
                                if ui
                                    .add_enabled(
                                        !name.is_empty() && !self.skills_dir.trim().is_empty(),
                                        egui::Button::new("Create"),
                                    )
                                    .clicked()
                                {
                                    let path = std::path::Path::new(self.skills_dir.trim())
                                        .join(&name)
                                        .join("SKILL.md")
                                        .display()
                                        .to_string();
                                    create_skill = Some((path, skill_template(&name)));
                                }
                            });
                        });

                    // ---- session memory ----
                    egui::CollapsingHeader::new(format!("Session memory ({})", instructions.len()))
                        .default_open(false)
                        .show(ui, |ui| {
                            if !has_session {
                                ui.small("Open a session to manage its instruction entries.");
                            }
                            for e in &instructions {
                                let key = e.get("key").and_then(|k| k.as_str()).unwrap_or("");
                                let value = e.get("value").cloned().unwrap_or(serde_json::Value::Null);
                                ui.horizontal(|ui| {
                                    ui.monospace(key);
                                    ui.small(truncate(&value.to_string(), 80));
                                    if ui.small_button("x").clicked() {
                                        delete_instruction = Some(key.to_string());
                                    }
                                });
                            }
                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.label("key");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.instruction_key)
                                        .hint_text("lowercase.key-1")
                                        .desired_width(180.0),
                                );
                            });
                            ui.add(
                                egui::TextEdit::multiline(&mut self.instruction_value)
                                    .hint_text("value (JSON or plain text)")
                                    .desired_rows(3)
                                    .desired_width(f32::INFINITY),
                            );
                            ui.horizontal(|ui| {
                                let key_ok = self
                                    .instruction_key
                                    .trim()
                                    .chars()
                                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
                                    && !self.instruction_key.trim().is_empty();
                                if ui
                                    .add_enabled(has_session && key_ok, egui::Button::new("Save entry"))
                                    .clicked()
                                {
                                    let key = self.instruction_key.trim().to_string();
                                    let raw = self.instruction_value.clone();
                                    let value = serde_json::from_str(&raw)
                                        .unwrap_or(serde_json::Value::String(raw));
                                    put_instruction = Some((key, value));
                                }
                                if ui
                                    .add_enabled(
                                        has_session && !self.instruction_value.trim().is_empty(),
                                        egui::Button::new("Queue as synthetic message"),
                                    )
                                    .on_hover_text("Delivered to the agent on its next run")
                                    .clicked()
                                {
                                    inject = Some(self.instruction_value.clone());
                                }
                            });
                        });

                    // ---- providers ----
                    ui.horizontal(|ui| {
                        if ui
                            .button(format!("Manage providers... ({})", self.providers.integrations.len()))
                            .on_hover_text("Connect model providers: API key, OAuth, login command, external credentials")
                            .clicked()
                        {
                            self.providers_open = true;
                            let _ = self.worker.tx.send(Cmd::LoadProviders);
                        }
                    });

                    // ---- references ----
                    egui::CollapsingHeader::new(format!("References ({})", refs.len()))
                        .default_open(false)
                        .show(ui, |ui| {
                            for r in &refs {
                                ui.horizontal(|ui| {
                                    ui.strong(&r.name);
                                    ui.small(r.kind());
                                    if ui.small_button("Browse").clicked() {
                                        browse = Some(r.path.clone());
                                    }
                                });
                                ui.small(&r.path);
                                if let Some(d) = &r.description {
                                    ui.small(egui::RichText::new(d).color(MUTED));
                                }
                            }
                            if ui.button("Refresh").clicked() {
                                let _ = self.worker.tx.send(Cmd::LoadReferences);
                            }
                        });
                });
            });
        if let Some((name, connected)) = toggle {
            let _ = self.worker.tx.send(Cmd::McpSet { name, connected });
        }
        if let Some(skill) = activate
            && let Some(session) = self.selected.clone()
        {
            let _ = self.worker.tx.send(Cmd::ActivateSkill { session, skill });
        }
        if let Some((path, text)) = save_skill {
            self.skill_dirty = false;
            let _ = self.worker.tx.send(Cmd::WriteFile { path, text });
        }
        if let Some((path, text)) = create_skill {
            self.skill_new_name.clear();
            let _ = self.worker.tx.send(Cmd::WriteFile { path, text });
            let _ = self.worker.tx.send(Cmd::LoadSkills);
        }
        if let Some(session) = self.selected.clone() {
            if let Some(key) = delete_instruction {
                let _ = self.worker.tx.send(Cmd::RemoveInstruction { session: session.clone(), key });
            }
            if let Some((key, value)) = put_instruction {
                let _ = self.worker.tx.send(Cmd::PutInstruction { session: session.clone(), key, value });
            }
            if let Some(text) = inject {
                let _ = self.worker.tx.send(Cmd::InjectSynthetic { session, text });
            }
        }
        if let Some(path) = browse {
            let _ = self.worker.tx.send(Cmd::ListDir(path));
        }
    }

    fn permission_window(&mut self, root: &mut egui::Ui) {
        if self.permissions.is_empty() {
            return;
        }
        let requests = self.permissions.clone();
        let mut reply: Option<(String, String)> = None;
        egui::Window::new("Permission required")
            .collapsible(false)
            .resizable(false)
            .show(root.ctx(), |ui| {
                for r in &requests {
                    ui.label(egui::RichText::new(r.summary()).strong());
                    if let Some(m) = &r.message {
                        ui.small(m);
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Allow once").clicked() {
                            reply = Some((r.id.clone(), "once".into()));
                        }
                        if ui.button("Always").clicked() {
                            reply = Some((r.id.clone(), "always".into()));
                        }
                        if ui.button("Reject").clicked() {
                            reply = Some((r.id.clone(), "reject".into()));
                        }
                    });
                    ui.separator();
                }
            });
        if let (Some((request, decision)), Some(session)) = (reply, self.selected.clone()) {
            let _ = self.worker.tx.send(Cmd::ReplyPermission {
                session,
                request: request.clone(),
                decision,
            });
            // Hide the answered prompt until the refreshed list arrives.
            self.permissions.retain(|r| r.id != request);
        }
    }

    /// The composer card: message field, model/agent pickers, send/stop.
    fn composer_card(&mut self, ui: &mut egui::Ui) {
        // Enter sends, Shift+Enter inserts a newline. The key is consumed
        // BEFORE the text field so it cannot swallow it as a newline (which
        // made sending depend on frame timing).
        let send_enter = self.composer_focus
            && ui.input_mut(|i| {
                if i.modifiers.ctrl {
                    i.consume_key(egui::Modifiers::CTRL, egui::Key::Enter)
                } else if i.modifiers.shift {
                    false
                } else {
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                }
            });
        let mut switch_model: Option<(String, String)> = None;
        let mut switch_agent: Option<String> = None;
        let models = self.catalog_models.clone();
        let agents = self.catalog_agents.clone();
        egui::Frame::new()
            .fill(CARD)
            .stroke(egui::Stroke::new(
                1.0,
                ui.visuals().widgets.noninteractive.bg_stroke.color,
            ))
            .corner_radius(egui::CornerRadius::same(16))
            .inner_margin(egui::Margin::symmetric(14, 10))
            .show(ui, |ui| {
                let resp = ui.add(
                    egui::TextEdit::multiline(&mut self.composer)
                        .desired_rows(2)
                        .frame(egui::Frame::NONE)
                        .hint_text("Message Opaline...  (Enter to send, Shift+Enter for a new line)")
                        .desired_width(f32::INFINITY),
                );
                self.composer_focus = resp.has_focus();
                ui.horizontal(|ui| {
                    let model_label = match &self.model_pick {
                        Some(m) => m.clone(),
                        None => "model".into(),
                    };
                    ui.menu_button(egui::RichText::new(model_label).small(), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.model_search)
                                .hint_text("search models or providers")
                                .desired_width(260.0),
                        );
                        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                            let shown = filter_models(&models, &self.model_search);
                            let mut last_provider = String::new();
                            for m in &shown {
                                if m.provider_id != last_provider {
                                    last_provider = m.provider_id.clone();
                                    ui.small(egui::RichText::new(&last_provider).color(MUTED));
                                }
                                let label = format!(
                                    "{}{}",
                                    m.label(),
                                    if m.accepts_images() { "  [img]" } else { "" }
                                );
                                if ui
                                    .selectable_label(
                                        self.model_pick.as_deref() == Some(m.id.as_str()),
                                        label,
                                    )
                                    .clicked()
                                {
                                    switch_model = Some((m.provider_id.clone(), m.id.clone()));
                                }
                            }
                            if shown.is_empty() {
                                ui.small("no model matches");
                            }
                        });
                    });
                    let agent_label = match &self.agent_pick {
                        Some(a) => a.clone(),
                        None => "agent".into(),
                    };
                    ui.menu_button(egui::RichText::new(agent_label).small(), |ui| {
                        for a in &agents {
                            if ui
                                .selectable_label(
                                    self.agent_pick.as_deref() == Some(a.id.as_str()),
                                    &a.name,
                                )
                                .on_hover_text(&a.description)
                                .clicked()
                            {
                                switch_agent = Some(a.id.clone());
                            }
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let enabled = self.selected.is_some()
                            && (!self.composer.trim().is_empty() || !self.attachments.is_empty());
                        if ui
                            .add_enabled(
                                enabled,
                                egui::Button::new(
                                    egui::RichText::new("Send").color(egui::Color32::BLACK),
                                )
                                .fill(egui::Color32::from_gray(230)),
                            )
                            .clicked()
                        {
                            self.send();
                        }
                        if self.running {
                            if ui.button("Stop").clicked()
                                && let Some(id) = &self.selected
                            {
                                let _ = self.worker.tx.send(Cmd::Interrupt(id.clone()));
                            }
                            ui.spinner();
                        }
                    });
                });
            });
        if let Some(session) = self.selected.clone() {
            if let Some((provider, model)) = switch_model {
                self.model_pick = Some(model.clone());
                let _ = self.worker.tx.send(Cmd::SwitchModel { session: session.clone(), provider, model });
            }
            if let Some(agent) = switch_agent {
                self.agent_pick = Some(agent.clone());
                let _ = self.worker.tx.send(Cmd::SwitchAgent { session, agent });
            }
        }
        if send_enter {
            self.send();
        }
    }

    /// Greeting plus the composer, centered like a fresh chat in Kimi or
    /// ChatGPT (shown when there is nothing to read yet).
    fn hero(&mut self, ui: &mut egui::Ui) {
        ui.add_space((ui.available_height() * 0.2).max(24.0));
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new("Opaline").size(46.0).strong());
            ui.add_space(8.0);
            ui.label(egui::RichText::new("What are we building today?").size(15.0).color(MUTED));
            ui.add_space(28.0);
        });
        chat_column_width(ui, 760.0, |ui| self.composer_card(ui));
        ui.add_space(12.0);
    }

    fn composer(&mut self, root: &mut egui::Ui) {
        // An empty conversation shows the composer in the middle (hero).
        if self.selected.is_none() || self.messages.is_empty() {
            return;
        }
        egui::Panel::bottom("composer").show(root, |ui| {
            ui.add_space(6.0);
            if !self.inbox.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.small(format!("queued ({}):", self.inbox.len()));
                    let mut cancel = None;
                    for it in &self.inbox {
                        if ui
                            .small_button(format!("{} [{}] x", it.preview, it.kind))
                            .clicked()
                        {
                            cancel = Some(it.id.clone());
                        }
                    }
                    if let (Some(inbox), Some(session)) = (cancel, self.selected.clone()) {
                        let _ = self.worker.tx.send(Cmd::CancelInbox { session, inbox });
                    }
                });
            }
            if !self.attachments.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    let mut remove = None;
                    for (i, f) in self.attachments.iter().enumerate() {
                        if ui
                            .button(format!("{} ({} B) x", f.name, f.bytes))
                            .on_hover_text(&f.mime)
                            .clicked()
                        {
                            remove = Some(i);
                        }
                    }
                    if let Some(i) = remove {
                        self.attachments.remove(i);
                    }
                });
            }
            chat_column(ui, |ui| self.composer_card(ui));
            ui.add_space(8.0);
        });
    }

    fn transcript(&mut self, root: &mut egui::Ui) {
        egui::CentralPanel::default().show(root, |ui| {
            ui.add_space(2.0);
            if self.attention_open {
                self.attention_panel(ui);
                return;
            }
            if self.review_open {
                self.review_panel(ui);
                return;
            }
            if self.log_open {
                log_ui(ui, self.events.make_contiguous());
                return;
            }
            if self.compare_open {
                self.compare_panel(ui);
                return;
            }
            if self.notes_open {
                self.notes_panel(ui);
                return;
            }
            if self.graph_open {
                let attention: Vec<(String, String)> = self
                    .attention
                    .iter()
                    .map(|i| (i.session.clone(), i.kind.label().to_string()))
                    .collect();
                let graph = crate::graph::build(&self.sessions, &self.skills, &self.references, &attention);
                if let Some(id) = self.graph.ui(ui, &graph) {
                    self.open(id);
                }
                return;
            }
            if self.board_open {
                let waiting: std::collections::HashSet<String> =
                    self.attention.iter().map(|i| i.session.clone()).collect();
                let clicked = self.board.ui(ui, &self.sessions, &waiting, self.selected.as_deref());
                if self.board.dirty {
                    if let Err(e) = self.board.save() {
                        self.error = Some(format!("saving board: {e}"));
                    }
                    self.board.dirty = false;
                }
                if let Some(id) = clicked {
                    self.open(id);
                }
                return;
            }
            if self.canvas_open {
                if self.project_files.is_empty() && self.project_indexed.elapsed() > Duration::from_secs(2) {
                    self.project_indexed = Instant::now();
                    let _ = self.worker.tx.send(Cmd::IndexProject);
                }
                let files = self.project_files.clone();
                let links = self.project_links.clone();
                let clicked = self.canvas.ui(
                    ui,
                    &self.sessions,
                    self.selected.as_deref(),
                    &files,
                    &links,
                );
                if self.canvas.dirty {
                    // Layout (pan/zoom/card positions) survives restarts.
                    if let Err(e) = self.canvas.save() {
                        self.error = Some(format!("saving canvas layout: {e}"));
                    }
                    self.canvas.dirty = false;
                }
                if let Some(click) = clicked {
                    match click {
                        crate::canvas::CanvasClick::Session(id) => self.open(id),
                        crate::canvas::CanvasClick::File(path) => self.open_file(path),
                    }
                }
                return;
            }
            if self.terminal_open {
                self.terminal_panel(ui);
                return;
            }
            if self.design_open {
                match self.design.ui(ui) {
                    crate::design::DesignAction::None => {}
                    crate::design::DesignAction::InsertPrompt(prompt) => {
                        if !self.composer.is_empty() {
                            self.composer.push_str("\n\n");
                        }
                        self.composer.push_str(&prompt);
                        self.status = "design handed to the composer".into();
                    }
                    crate::design::DesignAction::SaveFile { path, text } => {
                        let _ = self.worker.tx.send(Cmd::WriteFile { path, text });
                    }
                    crate::design::DesignAction::FetchUrl(url) => {
                        self.status = format!("fetching {url}...");
                        let _ = self.worker.tx.send(Cmd::FetchDesign(url));
                    }
                }
                return;
            }
            if let Some(i) = self.active_tab
                && let Some(tab) = self.tabs.get_mut(i) {
                    if let Some(action) = file_view(ui, tab) {
                        match action {
                            FileAction::Save { path, text } => {
                                self.status = format!("saving {path}...");
                                let _ = self.worker.tx.send(Cmd::WriteFile { path, text });
                            }
                            FileAction::Reload { path } => {
                                let _ = self.worker.tx.send(Cmd::ReadFile(path));
                            }
                        }
                    }
                    return;
                }
            let Some(sel) = self.selected.clone() else {
                self.hero(ui);
                return;
            };
            if self.messages.is_empty() {
                self.hero(ui);
                return;
            }
            ui.horizontal(|ui| {
                let title = self
                    .sessions
                    .iter()
                    .find(|s| s.id == sel)
                    .map(|s| s.title_or_id())
                    .unwrap_or(sel.clone());
                ui.heading(truncate(&title, 48));
                if let Some(u) = &self.context_usage {
                    ui.separator();
                    let used = u.used();
                    if u.window.limit > 0 {
                        let frac = used as f32 / u.window.limit as f32;
                        ui.add(
                            egui::ProgressBar::new(frac.clamp(0.0, 1.0))
                                .desired_width(140.0)
                                .text(format!(
                                    "{} / {}",
                                    fmt_tokens(used),
                                    fmt_tokens(u.window.limit)
                                )),
                        );
                    } else {
                        ui.small(format!("context ~{} tokens", fmt_tokens(used)));
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.small("(timeline)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.timeline_search)
                        .hint_text("find")
                        .desired_width(110.0),
                );
                if ui
                    .small_button("Context")
                    .on_hover_text("What exactly the model sees: prompt slices, tools, messages")
                    .clicked()
                {
                    self.context_open = true;
                    let _ = self.worker.tx.send(Cmd::LoadContext(sel.clone()));
                }
            });
            ui.separator();
            if let Some(message) = self.revert.clone() {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("revert staged at {message}")).color(ACCENT));
                    if ui.button("Apply").clicked() {
                        let _ = self.worker.tx.send(Cmd::RevertCommit(sel.clone()));
                    }
                    if ui.button("Cancel revert").clicked() {
                        let _ = self.worker.tx.send(Cmd::RevertClear(sel.clone()));
                    }
                });
                ui.separator();
            }
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if let Some(cursor) = self.older.clone() {
                        if ui
                            .small_button("Load older messages")
                            .on_hover_text("The timeline is paged: this fetches the previous page")
                            .clicked()
                        {
                            let _ = self.worker.tx.send(Cmd::LoadOlder {
                                session: sel.clone(),
                                cursor,
                            });
                        }
                        ui.separator();
                    }
                    let mut revert: Option<String> = None;
                    let needle = self.timeline_search.trim().to_lowercase();
                    let shown: Vec<&Message> = self
                        .messages
                        .iter()
                        .filter(|m| needle.is_empty() || message_matches(m, &needle))
                        .collect();
                    if !needle.is_empty() {
                        ui.small(format!("{} of {} message(s) match", shown.len(), self.messages.len()));
                    }
                    if self.messages.is_empty() {
                        ui.add_space(40.0);
                        ui.vertical_centered(|ui| {
                            ui.small("No messages yet. Write the first prompt below.");
                        });
                    }
                    chat_column(ui, |ui| {
                    for m in shown {
                        message_ui(ui, m);
                        if m.is_user() && !m.id.is_empty() {
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button("revert to here")
                                    .on_hover_text("Rewind the session to this message (staged first)")
                                    .clicked()
                                {
                                    revert = Some(m.id.clone());
                                }
                            });
                        }
                    }
                    if let Some(message) = revert {
                        self.confirm = Some(Confirm::Revert(message));
                    }
                    });
                });
        });
    }
}

impl App {
    /// One frame of the whole shell. Split from the eframe impl so tests can
    /// drive the real UI headless (egui_kittest) without an eframe::Frame.
    pub fn shell(&mut self, ui: &mut egui::Ui) {
        if !self.styled {
            apply_theme(ui.ctx());
            self.styled = true;
        }
        self.drain();
        // Ctrl+1..0 switch the main views (also listed in the More menu).
        if ui.input(|i| i.modifiers.command && !i.modifiers.shift) {
            for (key, v) in [
                (egui::Key::Num1, View::Design),
                (egui::Key::Num2, View::Notes),
                (egui::Key::Num3, View::Canvas),
                (egui::Key::Num4, View::Board),
                (egui::Key::Num5, View::Graph),
                (egui::Key::Num6, View::Terminal),
                (egui::Key::Num7, View::Compare),
                (egui::Key::Num8, View::Review),
                (egui::Key::Num9, View::Attention),
                (egui::Key::Num0, View::Log),
            ] {
                if ui.input(|i| i.key_pressed(key)) {
                    self.switch_view(v);
                }
            }
        }
        if self.attention_flash {
            // The OS flashes the taskbar/dock entry, not just an in-app toast.
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
            self.attention_flash = false;
        }
        self.palette_window(ui);
        self.quick_open_window(ui);
        self.accept_dropped_files(ui.ctx());
        self.top_bar(ui);
        self.sidebar(ui);
        self.files_panel(ui);
        self.worktree_window(ui);
        self.rename_window(ui);
        self.import_window(ui);
        self.confirm_window(ui);
        self.permission_window(ui);
        self.form_window(ui);
        self.tools_window(ui);
        self.providers_window(ui);
        self.context_window(ui);
        self.shell_window(ui);
        self.composer(ui);
        self.transcript(ui);
        self.toast_ui(ui);
        // Events arrive on another thread: poll periodically.
        ui.ctx()
            .request_repaint_after(Duration::from_millis(if self.running { 100 } else { 400 }));
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.shell(ui);
    }
}

fn card<R>(ui: &mut egui::Ui, fill: egui::Color32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, add)
        .inner
}

/// Maximum retained event log lines.
pub const EVENT_LOG_MAX: usize = 500;

/// Width of the centered conversation column on wide windows.
pub const CHAT_WIDTH: f32 = 860.0;

/// Run `add` inside a centered column (ChatGPT-like reading width).
pub fn chat_column<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    chat_column_width(ui, CHAT_WIDTH, add)
}

/// Like [`chat_column`] with an explicit width.
pub fn chat_column_width<R>(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let pad = ((ui.available_width() - width) / 2.0).max(8.0);
    ui.horizontal_top(|ui| {
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.set_max_width(width);
            add(ui)
        })
        .inner
    })
    .inner
}

/// Append to a bounded log, dropping the oldest entries.
pub fn push_bounded(log: &mut std::collections::VecDeque<String>, line: String, max: usize) {
    while log.len() >= max {
        log.pop_front();
    }
    log.push_back(line);
}

/// `HH:MM:SS` in UTC from epoch millis (no timezone database needed).
pub fn clock(now_millis: i64) -> String {
    let secs = now_millis.div_euclid(1000).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

/// One log line: time, event type/session and a short payload excerpt.
pub fn event_line(ev: &opaline_client::Event, now_millis: i64) -> String {
    let full = ev.data.to_string();
    let cut = opaline_client::truncate_utf8(&full, 140);
    let data = if cut.len() < full.len() {
        format!("{cut}...")
    } else {
        cut.to_string()
    };
    format!("{}  {:<46}  {}", clock(now_millis), ev.summary(), data)
}

/// Render the event log panel.
pub fn log_ui(ui: &mut egui::Ui, lines: &[String]) {
    ui.horizontal(|ui| {
        ui.strong("Event log");
        ui.small(format!("{} lines", lines.len()));
    });
    ui.separator();
    egui::ScrollArea::vertical()
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for l in lines {
                ui.monospace(l);
            }
        });
}

/// Render a VT screen: one fixed-height monospace row per grid line, with the
/// cursor cell highlighted in the accent color.
pub fn terminal_ui(ui: &mut egui::Ui, vt: &crate::vt::Vt) {
    let font = egui::FontId::monospace(13.0);
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
    let char_w = ui
        .painter()
        .layout_no_wrap("M".into(), font.clone(), egui::Color32::WHITE)
        .size()
        .x;
    let (cur_row, cur_col) = vt.cursor();
    let text_color = ui.visuals().text_color();
    for r in 0..vt.rows() {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width().max(char_w), row_h),
            egui::Sense::hover(),
        );
        if r == cur_row {
            let x = rect.min.x + cur_col as f32 * char_w;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(egui::pos2(x, rect.min.y), egui::vec2(char_w, row_h)),
                egui::CornerRadius::same(2),
                ACCENT.gamma_multiply(0.6),
            );
        }
        // Paint maximal runs of equal color: SGR-colored output keeps its
        // colors, default cells use the theme text color.
        let cells = vt.cells(r);
        let mut start = 0usize;
        while start < cells.len() {
            let fg = cells[start].fg;
            let mut end = start;
            let mut run = String::new();
            while end < cells.len() && cells[end].fg == fg {
                run.push(cells[end].ch);
                end += 1;
            }
            let trimmed = run.trim_end();
            if !trimmed.is_empty() {
                ui.painter().text(
                    egui::pos2(rect.min.x + start as f32 * char_w, rect.min.y),
                    egui::Align2::LEFT_TOP,
                    trimmed,
                    font.clone(),
                    fg.unwrap_or(text_color),
                );
            }
            start = end;
        }
    }
}

pub fn message_ui(ui: &mut egui::Ui, m: &Message) {
    match m.kind.as_str() {
        "user" => {
            ui.add_space(12.0);
            // Like modern chat apps: the user's turn is a neutral bubble
            // pushed to the right, the assistant answers in the open.
            let bubble = (ui.available_width() * 0.8).min(620.0);
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - bubble).max(0.0));
                egui::Frame::new()
                    .fill(CARD_USER)
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        ui.set_width((bubble - 24.0).max(80.0));
                        if let Some(text) = &m.text {
                            ui.label(text);
                        }
                        for f in &m.files {
                            if f.mime.as_deref().map(|m| m.starts_with("image/")).unwrap_or(false) {
                                image_preview(ui, f);
                            }
                            ui.small(egui::RichText::new(format!("file: {}", f.label())).color(MUTED));
                        }
                    });
            });
        }
        "assistant" => {
            ui.add_space(12.0);
            let who = m.agent.as_deref().unwrap_or("assistant");
            ui.label(egui::RichText::new(who).small().strong().color(ACCENT));
            for part in &m.content {
                part_ui(ui, part);
            }
        }
        "idle" => {}
        "system" | "synthetic" | "skill" | "agent-switched" | "model-switched" => {
            let text = m
                .description
                .clone()
                .or_else(|| m.text.clone())
                .unwrap_or_else(|| m.kind.clone());
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(text).small().color(MUTED));
            });
        }
        "shell" => {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(CARD)
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    egui::CollapsingHeader::new(format!("$ {}", m.command.clone().unwrap_or_default()))
                        .show(ui, |ui| {
                            ui.monospace(m.output_text());
                        });
                });
        }
        other => {
            ui.label(egui::RichText::new(other).small().color(MUTED));
        }
    }
    ui.add_space(6.0);
}

/// Render the hunks of one file patch: an accept checkbox per hunk and the
/// colored +/-/context lines.
pub fn diff_hunks_ui(ui: &mut egui::Ui, patch: &crate::diff::FilePatch, decisions: &mut [bool]) {
    for (hi, h) in patch.hunks.iter().enumerate() {
        ui.horizontal(|ui| {
            if let Some(checked) = decisions.get_mut(hi) {
                ui.checkbox(checked, format!("hunk {}", hi + 1));
            }
            ui.small(h.header.clone());
        });
        for l in &h.lines {
            let (color, prefix) = match l.kind {
                '+' => (egui::Color32::from_rgb(0x7f, 0xb0, 0x5f), "+"),
                '-' => (egui::Color32::from_rgb(0xc0, 0x5f, 0x5f), "-"),
                _ => (MUTED, " "),
            };
            ui.monospace(egui::RichText::new(format!("{prefix}{}", l.text)).color(color));
        }
        ui.add_space(6.0);
    }
}

/// Rows of one hunk: new-file line number (None for removed lines), kind
/// and text. Context and added lines advance the number from `new_start`.
pub fn hunk_rows(h: &crate::diff::Hunk) -> Vec<(Option<usize>, char, String)> {
    let mut new_no = h.new_start;
    let mut rows = Vec::new();
    for l in &h.lines {
        let number = if l.kind == '-' { None } else { Some(new_no) };
        rows.push((number, l.kind, l.text.clone()));
        if l.kind != '-' {
            new_no += 1;
        }
    }
    rows
}

/// Render hunks with new-file line numbers; clicking a line returns it
/// (the absolute line number in the patched file).
pub fn diff_hunks_selectable(
    ui: &mut egui::Ui,
    patch: &crate::diff::FilePatch,
    decisions: &mut [bool],
    selected: &mut Option<usize>,
) -> Option<usize> {
    let mut clicked: Option<usize> = None;
    for (hi, h) in patch.hunks.iter().enumerate() {
        ui.horizontal(|ui| {
            if let Some(checked) = decisions.get_mut(hi) {
                ui.checkbox(checked, format!("hunk {}", hi + 1));
            }
            ui.small(h.header.clone());
        });
        for (number, kind, text) in hunk_rows(h) {
            let (color, prefix) = match kind {
                '+' => (egui::Color32::from_rgb(0x7f, 0xb0, 0x5f), "+"),
                '-' => (egui::Color32::from_rgb(0xc0, 0x5f, 0x5f), "-"),
                _ => (MUTED, " "),
            };
            let number = number.map(|n| n.to_string()).unwrap_or_default();
            let is_sel = !number.is_empty() && *selected == number.parse::<usize>().ok();
            let resp = ui.selectable_label(
                is_sel,
                egui::RichText::new(format!("{number:>5} {prefix}{text}")).color(color).monospace(),
            );
            if resp.clicked() && !number.is_empty() {
                clicked = number.parse::<usize>().ok();
            }
        }
        ui.add_space(6.0);
    }
    clicked
}

/// Inline thumbnail of an image attachment (decoded once, cached in the
/// egui context memory as a texture).
fn image_preview(ui: &mut egui::Ui, f: &opaline_client::MessageFile) {
    let Some(uri) = &f.uri else { return };
    if !uri.starts_with("data:") {
        return;
    }
    let id = egui::Id::unique(("attachment-image", uri));
    let cached = ui.ctx().data(|d| d.get_temp::<egui::TextureHandle>(id));
    let tex = match cached {
        Some(t) => t,
        None => {
            let Some((_, bytes)) = opaline_client::decode_data_url(uri) else { return };
            let Ok(img) = image::load_from_memory(&bytes) else { return };
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            let tex = ui
                .ctx()
                .load_texture("attachment", color, egui::TextureOptions::LINEAR);
            ui.ctx().data_mut(|d| d.insert_temp(id, tex.clone()));
            tex
        }
    };
    ui.add(egui::Image::new(&tex).max_width(320.0).max_height(240.0));
}

fn part_ui(ui: &mut egui::Ui, part: &ContentPart) {
    match part.kind.as_str() {
        "text" => {
            if let Some(t) = &part.text {
                crate::markdown::markdown_ui(ui, t);
            }
        }
        "reasoning" => {
            egui::CollapsingHeader::new(egui::RichText::new("reasoning").color(MUTED))
                .default_open(false)
                .show(ui, |ui| {
                    ui.small(egui::RichText::new(part.text.clone().unwrap_or_default()).color(MUTED));
                });
        }
        "tool" => {
            let name = part.tool.clone().unwrap_or_else(|| "tool".into());
            let status = part.tool_status();
            let title = if status.is_empty() {
                format!("tool: {name}")
            } else {
                format!("tool: {name}  [{status}]")
            };
            card(ui, CARD, |ui| {
                egui::CollapsingHeader::new(title)
                    .default_open(status == "running" || status == "streaming")
                    .show(ui, |ui| {
                        if let Some(d) = part.tool_detail() {
                            ui.monospace(truncate(&d, 4000));
                        }
                    });
            });
        }
        other => {
            ui.label(egui::RichText::new(format!("[{other}]")).small().color(MUTED));
        }
    }
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Starter SKILL.md written by the "new skill" form.
pub fn skill_template(name: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: What it does and when to use it.\n---\n\n# {name}\n\n## When to use\n\n- ...\n\n## Workflow\n\n1. ...\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use opaline_client::Message;

    fn sess(id: &str, parent: Option<&str>) -> SessionInfo {
        let mut v = serde_json::json!({"id": id});
        if let Some(p) = parent {
            v["parentID"] = serde_json::json!(p);
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn session_tree_orders_children_after_parents() {
        let list = vec![
            sess("root", None),
            sess("child", Some("root")),
            sess("grand", Some("child")),
            sess("other", None),
        ];
        let order = session_order(&list);
        let pos = |id: &str| order.iter().position(|r| r.id == id).unwrap();
        assert!(pos("root") < pos("child"));
        assert!(pos("child") < pos("grand"));
        assert_eq!(order[pos("child")].depth, 1);
        assert_eq!(order[pos("grand")].depth, 2);
        assert_eq!(order[pos("other")].depth, 0);
        assert_eq!(order.len(), 4);
    }

    #[test]
    fn session_tree_handles_orphans_and_cycles() {
        let list = vec![
            sess("orphan", Some("missing")),
            sess("a", Some("b")),
            sess("b", Some("a")),
        ];
        let order = session_order(&list);
        // Every session appears exactly once, even inside a parent cycle.
        assert_eq!(order.len(), 3);
        let ids: std::collections::HashSet<&str> = order.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(order.iter().all(|r| r.depth <= 1));
    }

    #[test]
    fn relative_parents() {
        assert_eq!(parent_rel(""), "");
        assert_eq!(parent_rel("a.txt"), "");
        assert_eq!(parent_rel("src/main.rs"), "src");
        assert_eq!(parent_rel("src\\deep\\x.rs"), "src\\deep");
        assert_eq!(parent_rel("sub/"), "");
    }

    #[test]
    fn review_prompt_lists_rejections_and_comments() {
        let diffs = vec![opaline_client::FileDiff {
            file: "a.rs".into(),
            patch: "@@ -1 +1 @@\n-x\n+y\n@@ -5 +5 @@\n-a\n+b\n".into(),
            additions: 2,
            deletions: 2,
            status: "modified".into(),
        }];
        let mut accept = std::collections::HashMap::new();
        accept.insert("a.rs".to_string(), vec![true, false]);
        let mut comments = std::collections::HashMap::new();
        comments.insert("a.rs".to_string(), "  keep the old name  ".to_string());
        let prompt = review_prompt(&diffs, &accept, &comments, &[]);
        assert!(prompt.contains("a.rs: revert hunk(s) 2: keep the old name"));
        // Line comments are appended on their own.
        let lines = vec![("a.rs".to_string(), 7, "  rename this  ".to_string())];
        let with_lines = review_prompt(&diffs, &accept, &comments, &lines);
        assert!(with_lines.contains("- a.rs:7: rename this"));
        // Nothing to say -> empty prompt.
        let all_ok = std::collections::HashMap::from([("a.rs".to_string(), vec![true, true])]);
        assert!(review_prompt(&diffs, &all_ok, &std::collections::HashMap::new(), &[]).is_empty());
        // ...unless there is a line comment.
        assert!(!review_prompt(&diffs, &all_ok, &std::collections::HashMap::new(), &lines).is_empty());
    }

    #[test]
    fn slash_query_splits_name_and_args() {
        assert_eq!(slash_args("/review branch main"), "branch main");
        assert_eq!(slash_args("/review"), "");
        assert_eq!(slash_args("no slash"), "");
        assert_eq!(slash_args("/review  spaced  args "), "spaced  args");
    }

    #[test]
    fn model_filter_matches_provider_id_and_name() {
        let models: Vec<ModelInfo> = serde_json::from_value(serde_json::json!([
            {"id": "kimi-k3.1-pro", "providerID": "moonshotai", "name": "Kimi K3.1 Pro"},
            {"id": "glm-5.3", "providerID": "zai", "name": "GLM-5.3"},
            {"id": "deepseek-v4-pro", "providerID": "deepseek", "name": "DeepSeek V4 Pro"},
            {"id": "qwen-3.8-max", "providerID": "alibaba", "name": "Qwen 3.8 Max"}
        ]))
        .unwrap();
        assert_eq!(filter_models(&models, "").len(), 4);
        assert_eq!(filter_models(&models, "KIMI")[0].provider_id, "moonshotai");
        assert_eq!(filter_models(&models, "zai")[0].id, "glm-5.3");
        assert_eq!(filter_models(&models, "deepseek").len(), 1);
        assert_eq!(filter_models(&models, "qwen").len(), 1);
        assert!(filter_models(&models, "zzz").is_empty());
        // Grouped by provider: the order is stable regardless of input order.
        let ids: Vec<String> = filter_models(&models, "").iter().map(|m| m.provider_id.clone()).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
    }

    #[test]
    fn palette_filter_is_case_insensitive() {
        let items = vec![
            ("Open chat".to_string(), PaletteAction::View(View::Chat)),
            ("/review  review changes".to_string(), PaletteAction::Slash { name: "review".into() }),
        ];
        assert_eq!(filter_palette(&items, "rev").len(), 1);
        assert_eq!(filter_palette(&items, "OPEN").len(), 1);
        assert_eq!(filter_palette(&items, "").len(), 2);
        assert!(filter_palette(&items, "zzz").is_empty());
    }

    #[test]
    fn hunk_rows_number_context_and_added_lines() {
        let patch = crate::diff::parse_patch(
            "a.rs",
            "@@ -10,4 +10,5 @@ fn x() {\n keep\n-old\n+new\n+extra\n tail\n",
        );
        let rows = hunk_rows(&patch.hunks[0]);
        let numbered: Vec<(Option<usize>, char)> = rows.iter().map(|(n, k, _)| (*n, *k)).collect();
        assert_eq!(
            numbered,
            vec![
                (Some(10), ' '),
                (None, '-'),
                (Some(11), '+'),
                (Some(12), '+'),
                (Some(13), ' ')
            ]
        );
        assert_eq!(rows[2].2, "new");
    }

    #[test]
    fn ps_quote_escapes_quotes_and_newlines() {
        assert_eq!(ps_quote("plain"), "'plain'");
        assert_eq!(ps_quote("it's"), "'it''s'");
        assert_eq!(ps_quote("a\nb"), "'a b'");
    }

    #[test]
    fn skill_template_has_frontmatter_and_name() {
        let t = skill_template("my-skill");
        assert!(t.starts_with("---\nname: my-skill\n"));
        assert!(t.contains("## Workflow"));
    }

    #[test]
    fn token_counts_are_compact() {
        assert_eq!(fmt_tokens(999), "999");
        assert_eq!(fmt_tokens(12_300), "12.3k");
        assert_eq!(fmt_tokens(1_250_000), "1.2M");
    }

    #[test]
    fn clock_is_utc_time_of_day() {
        assert_eq!(clock(0), "00:00:00");
        assert_eq!(clock(3_661_000), "01:01:01");
        assert_eq!(clock(86_399_000), "23:59:59");
        assert_eq!(clock(90_061_000), "01:01:01");
    }

    #[test]
    fn event_log_is_bounded_and_keeps_newest() {
        let mut log = std::collections::VecDeque::new();
        for i in 0..10 {
            push_bounded(&mut log, format!("e{i}"), 4);
        }
        assert_eq!(log.len(), 4);
        assert_eq!(log.front().unwrap(), "e6");
        assert_eq!(log.back().unwrap(), "e9");
    }

    #[test]
    fn event_line_has_time_kind_and_excerpt() {
        let ev = opaline_client::Event {
            kind: "session.execution.started".into(),
            data: serde_json::json!({"sessionID": "ses_1", "big": "x".repeat(400)}),
        };
        let line = event_line(&ev, 3_661_000);
        assert!(line.starts_with("01:01:01"));
        assert!(line.contains("session.execution.started"));
        assert!(line.contains("ses_1"));
        // payload excerpt is capped
        assert!(line.len() < 140 + 60 + 50);
    }

    #[test]
    fn form_defaults_seed_answers() {
        let fields: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"type":"string","key":"name","default":"abc"},
                {"type":"boolean","key":"ok","default":true},
                {"type":"integer","key":"n"},
                {"type":"multiselect","key":"tags","options":[{"value":"a"}],"default":["a"]},
                {"type":"external","key":"auth","url":"https://x"},
                {"type":"string","label":"no key"}]"#,
        )
        .unwrap();
        let a = init_form_answers(&fields);
        assert_eq!(a.len(), 5);
        assert_eq!(a.get("name"), Some(&serde_json::json!("abc")));
        assert_eq!(a.get("ok"), Some(&serde_json::json!(true)));
        assert_eq!(a.get("n"), Some(&serde_json::json!(0)));
        assert_eq!(a.get("tags"), Some(&serde_json::json!(["a"])));
        assert!(a.contains_key("auth"));
    }

    #[test]
    fn content_updates_apply_in_place() {
        let mut msgs = vec![
            serde_json::from_value::<Message>(
                serde_json::json!({"id": "m1", "type": "assistant", "content": []}),
            )
            .unwrap(),
        ];
        let data = serde_json::json!({
            "messageID": "m1",
            "content": [{"type": "text", "text": "hello"}, {"type": "tool", "tool": "bash",
                         "state": {"status": "running"}}]
        });
        assert!(apply_content_update(&mut msgs, &data));
        assert_eq!(msgs[0].content.len(), 2);
        assert_eq!(msgs[0].content[0].text.as_deref(), Some("hello"));
        // Unknown message: the caller has to refetch.
        let other = serde_json::json!({"messageID": "m9", "content": []});
        assert!(!apply_content_update(&mut msgs, &other));
        // Malformed payload: also a refetch, never a panic.
        assert!(!apply_content_update(&mut msgs, &serde_json::json!({"messageID": "m1", "content": 5})));
    }

    #[test]
    fn message_search_matches_text_and_tool_output() {
        let m: Message = serde_json::from_value(serde_json::json!({
            "id": "m1", "type": "assistant", "content": [
                {"type": "text", "text": "Fixed the Parser"},
                {"type": "tool", "tool": "bash", "state": {"output": "cargo test ok"}}
            ]
        }))
        .unwrap();
        assert!(message_matches(&m, "parser"));
        assert!(message_matches(&m, "cargo"));
        assert!(!message_matches(&m, "zzz"));
        let shell: Message = serde_json::from_value(serde_json::json!({
            "id": "m2", "type": "shell", "command": "git status",
            "output": {"output": "nothing to commit"}
        }))
        .unwrap();
        assert!(message_matches(&shell, "git status"));
        assert!(message_matches(&shell, "nothing"));
    }
}
