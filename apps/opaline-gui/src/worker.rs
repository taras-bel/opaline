//! Background worker: owns the blocking OpenCode client, runs commands from
//! the GUI thread, and forwards server events back through one channel.

use opaline_client::{
    AgentInfo, Client, ContextUsage, Event, FileDiff, FsEntry, Message, ModelInfo, PromptFile,
    SessionInfo, VcsFileStatus, VcsInfo,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum Cmd {
    RefreshSessions,
    OpenSession(String),
    Prompt { session: String, text: String, files: Vec<PromptFile> },
    Interrupt(String),
    NewSession,
    /// Create a git worktree of the current project and open a session in it
    /// (parallel isolated workspaces on one server).
    NewWorktreeSession { name: String, branch: String },
    RenameSession { session: String, title: String },
    DeleteSession(String),
    /// List a directory (path relative to the location; empty = root).
    ListDir(String),
    /// Read one file into a viewer tab.
    ReadFile(String),
    /// Ranked file search for quick open.
    FindFiles(String),
    /// Load one earlier page of the open session's timeline.
    LoadOlder { session: String, cursor: String },
    /// Load MCP servers and their status.
    LoadMcp,
    /// Load skills, references and instruction entries of the open session.
    LoadSkills,
    LoadReferences,
    LoadInstructions(String),
    /// Read one file of a skill.
    SkillFile { id: String, file: String },
    /// Activate a skill in a session.
    ActivateSkill { session: String, skill: String },
    /// Attach or replace one durable instruction entry.
    PutInstruction { session: String, key: String, value: serde_json::Value },
    /// Remove one instruction entry.
    RemoveInstruction { session: String, key: String },
    /// Load integrations and credentials.
    LoadProviders,
    /// Connect one integration with an API key.
    ConnectProvider { integration: String, key: String },
    /// Make one stored credential active.
    ActivateCredential(String),
    /// Remove one stored credential.
    RemoveCredential(String),
    /// Connect an integration through an external credential source.
    ConnectExternal { integration: String, method: String },
    /// Start an OAuth attempt.
    OauthStart { integration: String, method: String },
    /// Poll an OAuth attempt.
    OauthPoll { integration: String, attempt: String },
    /// Finish a code-based OAuth attempt.
    OauthComplete { integration: String, attempt: String, code: Option<String> },
    /// Cancel an OAuth attempt.
    OauthCancel { integration: String, attempt: String },
    /// Start a command login attempt.
    CommandStart { integration: String, method: String },
    /// Poll a command attempt.
    CommandPoll { integration: String, attempt: String },
    /// Cancel a command attempt.
    CommandCancel { integration: String, attempt: String },
    /// Queue a synthetic user-visible message without starting the agent.
    InjectSynthetic { session: String, text: String },
    /// Load the context index and usage breakdown of a session.
    LoadContext(String),
    /// Walk the project and infer links between its files (canvas).
    IndexProject,
    /// Stage a revert at one message of a session.
    RevertStage { session: String, message: String },
    /// Apply or drop a staged revert.
    RevertCommit(String),
    RevertClear(String),
    /// Run a non-interactive command on the server (git actions) and show
    /// its captured output.
    RunShell(String),
    /// Connect or disconnect one MCP server.
    McpSet { name: String, connected: bool },
    /// Watch an opened file so the server reports external edits.
    WatchFile(String),
    /// Fork a session (child session with the same history).
    ForkSession(String),
    /// Start a handoff: new session with a distilled prompt in the composer.
    Handoff(String),
    /// Import an exported transcript file (`%APPDATA%` path) as a session.
    ImportTranscript(String),
    /// Write a file of the location (design artifacts).
    WriteFile { path: String, text: String },
    /// Fetch git branch + changed files of the location.
    GitStatus,
    /// Fetch the model and agent catalogs.
    LoadCatalog,
    /// Fetch the server's slash commands.
    LoadCommands,
    /// Run a slash command in a session.
    RunCommand { session: String, name: String, text: String },
    /// Archive or restore a session.
    ArchiveSession { session: String, archived: bool },
    /// Queue a summary of the session history.
    CompactSession(String),
    /// Fetch a page for design-token import.
    FetchDesign(String),
    /// Load one session's messages into a comparison slot (0 left, 1 right).
    LoadMessagesFor { session: String, slot: u8 },
    /// Load the session notes from the workspace.
    LoadNotes(String),
    /// Save the session notes to the workspace.
    SaveNotes { session: String, text: String },
    /// Switch the session model (`provider` + model id).
    SwitchModel { session: String, provider: String, model: String },
    /// Switch the session agent.
    SwitchAgent { session: String, agent: String },
    /// Re-read pending permission requests of a session.
    RefreshPermissions(String),
    /// Answer a permission request.
    ReplyPermission { session: String, request: String, decision: String },
    /// Re-read pending forms of a session.
    RefreshForms(String),
    /// Answer a form with its field values.
    ReplyForm { session: String, form: String, answer: serde_json::Value },
    /// Dismiss a form.
    CancelForm { session: String, form: String },
    /// Open the terminal tab: create a PTY and connect its WebSocket.
    StartTerminal { session: Option<String> },
    /// Bytes typed into the terminal.
    TerminalInput(String),
    /// New terminal viewport size in cells.
    TerminalResize { cols: u32, rows: u32 },
    StopTerminal,
    /// Remove a persistent terminal and its shell.
    KillTerminal(String),
    /// Export a session as JSON or as a reusable skill document.
    ExportSession { session: String, sanitize: bool, skill: bool },
    /// Close the terminal (drops the input channel; the PTY is released).
    /// Drop one queued (not yet delivered) inbox item.
    CancelInbox { session: String, inbox: String },
    /// Fetch the unified diff of one file into the tab named `tab`.
    GitDiff { file: String, tab: String },
    /// Load working-tree diffs for the review view.
    LoadReview,
    /// Load one turn's diffs (`from`: user message id, None = newest turn).
    LoadTurnDiff { session: String, from: Option<String> },
    /// Apply per-hunk decisions of one file (rejected hunks are undone).
    ApplyReview { file: String, accepted: Vec<bool> },
    /// Reconnect with new connection settings.
    Reconnect {
        server: String,
        password: Option<String>,
        directory: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub enum Msg {
    Sessions(Vec<SessionInfo>),
    Messages { session: String, messages: Vec<Message>, older: Option<String> },
    /// An earlier page prepended to the open timeline.
    OlderMessages { session: String, messages: Vec<Message>, older: Option<String> },
    Event(Event),
    /// A session was created (boxed: SessionInfo is much larger than the other variants).
    Created(Box<SessionInfo>),
    /// Context occupancy of the open session.
    ContextUsage { session: String, usage: ContextUsage },
    /// Directory listing for the files panel.
    DirEntries { path: String, entries: Vec<FsEntry> },
    /// Quick-open search results.
    FoundFiles(Vec<FsEntry>),
    /// MCP servers and their status.
    McpServers(Vec<opaline_client::McpServer>),
    /// Skills registered on the server.
    Skills(Vec<opaline_client::SkillInfo>),
    /// References of the location (memory workspace, git repos).
    References(Vec<opaline_client::ReferenceInfo>),
    /// Durable instruction entries of one session.
    Instructions { session: String, entries: Vec<serde_json::Value> },
    /// One file of a skill (text or an error).
    SkillFile { id: String, file: String, text: String, error: Option<String> },
    /// Project files and inferred file-to-file links.
    ProjectIndex { files: Vec<String>, links: Vec<(String, String)> },
    /// Integrations, stored credentials and configured providers.
    Integrations {
        integrations: Vec<serde_json::Value>,
        credentials: Vec<serde_json::Value>,
        providers: Vec<serde_json::Value>,
    },
    /// An OAuth attempt was started (url, instructions, mode...).
    OauthStarted { integration: String, info: serde_json::Value },
    /// Status of the running OAuth attempt.
    OauthStatus { status: String, message: Option<String> },
    /// A command login attempt was started.
    CommandStarted { integration: String, info: serde_json::Value },
    /// Status of the running command attempt.
    CommandStatus { status: String, message: Option<String> },
    /// Context index and usage breakdown of one session.
    ContextInfo { session: String, raw: serde_json::Value, usage: serde_json::Value },
    /// A revert was staged at this message.
    RevertStaged { session: String, message: String },
    /// The staged revert was applied or dropped.
    RevertDone { session: String, applied: bool },
    /// Output of a server shell command (git actions).
    ShellOutput { command: String, status: String, output: String },
    /// Put text into the composer of the open session.
    ComposerText(String),
    /// Git summary for the files panel.
    GitStatus { info: VcsInfo, files: Vec<VcsFileStatus> },
    /// Working-tree diffs for the review view.
    ReviewDiffs(Vec<FileDiff>),
    /// Models and agents the server offers.
    Catalog { models: Vec<ModelInfo>, agents: Vec<AgentInfo> },
    /// Slash commands the server offers.
    Commands(Vec<opaline_client::CommandInfo>),
    /// Fetched page content for the design panel.
    DesignHtml { url: String, html: String },
    /// Notes of one session (empty when nothing was saved yet).
    Notes { session: String, text: String },
    /// Messages loaded for one comparison slot.
    SideMessages { slot: u8, session: String, messages: Vec<Message> },
    /// Pending permission requests of one session.
    Permissions { session: String, requests: Vec<opaline_client::PermissionRequest> },
    /// Pending forms of one session (raw JSON, the field union lives in the UI).
    Forms { session: String, forms: Vec<serde_json::Value> },
    /// Terminal output chunk (raw, may contain ANSI escapes).
    TerminalData(String),
    /// The terminal WebSocket is connected.
    TerminalReady,
    /// The terminal backend id (persistent PTYs can be killed explicitly).
    TerminalId(String),
    /// The terminal session ended (PTY removed).
    TerminalExited,
    /// Pending inbox items of the open session.
    Inbox { session: String, items: Vec<InboxItem> },
    /// File contents (or a decode error) for a viewer tab.
    FileContent {
        path: String,
        bytes: usize,
        text: Option<String>,
        error: Option<String>,
    },
    Status(String),
    Error(String),
}

/// Local notes file of a session (`%APPDATA%\opaline\notes\<session>.md`):
/// client data must never land in the user's repository.
pub fn notes_path(session: &str) -> std::path::PathBuf {
    crate::settings::data_dir().join("notes").join(format!("{session}.md"))
}

/// What the GUI sends to the terminal thread.
#[derive(Debug, Clone)]
pub enum TermInput {
    /// Bytes typed into the shell.
    Bytes(String),
    /// New viewport size in cells.
    Resize { cols: u32, rows: u32 },
}

/// One queued message shown above the composer.
#[derive(Debug, Clone)]
pub struct InboxItem {
    pub id: String,
    pub kind: String,
    pub preview: String,
}

/// Short human-readable preview of an inbox payload.
pub fn inbox_preview(v: &serde_json::Value) -> String {
    let text = v
        .get("text")
        .and_then(|t| t.as_str())
        .or_else(|| v.get("payload").and_then(|p| p.get("text")).and_then(|t| t.as_str()))
        .unwrap_or("");
    let text = text.trim();
    if !text.is_empty() {
        return text.chars().take(80).collect();
    }
    let s = v.to_string();
    s.chars().take(80).collect()
}

pub struct Worker {
    pub tx: Sender<Cmd>,
    pub rx: Receiver<Msg>,
}

impl Worker {
    /// Start the API worker and its event subscriber.
    pub fn spawn(server: String, password: Option<String>, directory: Option<String>) -> Worker {
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
        thread::Builder::new()
            .name("opaline-api".into())
            .spawn(move || run(server, password, directory, cmd_rx, msg_tx))
            .expect("spawning API worker");
        Worker { tx: cmd_tx, rx: msg_rx }
    }
}

fn connect(
    server: &str,
    password: &Option<String>,
    directory: &Option<String>,
    msg_tx: &Sender<Msg>,
) -> Option<Client> {
    match Client::new(server, password.clone(), directory.clone()) {
        Ok(c) => Some(c),
        Err(e) => {
            let _ = msg_tx.send(Msg::Error(format!("connect: {e}")));
            None
        }
    }
}

fn run(
    mut server: String,
    mut password: Option<String>,
    mut directory: Option<String>,
    cmd_rx: Receiver<Cmd>,
    msg_tx: Sender<Msg>,
) {
    let mut client = connect(&server, &password, &directory, &msg_tx);
    let mut term_in: Option<mpsc::Sender<TermInput>> = None;
    // Bumped on every reconnect: event threads of older servers exit at their
    // next event instead of feeding events of a dead connection forever.
    let epoch = Arc::new(AtomicU64::new(0));
    if let Some(c) = client.clone() {
        spawn_events(c, msg_tx.clone(), epoch.clone(), epoch.load(Ordering::SeqCst));
    }
    while let Ok(cmd) = cmd_rx.recv() {
        if let Cmd::Reconnect { server: s, password: p, directory: d } = cmd {
            server = s;
            password = p;
            directory = d;
            let generation = epoch.fetch_add(1, Ordering::SeqCst) + 1;
            client = connect(&server, &password, &directory, &msg_tx);
            // The old terminal belongs to the old server.
            term_in = None;
            if let Some(c) = client.clone() {
                spawn_events(c, msg_tx.clone(), epoch.clone(), generation);
            }
            let _ = msg_tx.send(Msg::Status(format!("connected to {server}")));
            continue;
        }
        let Some(c) = client.as_ref() else {
            let _ = msg_tx.send(Msg::Error("not connected".into()));
            continue;
        };
        let result: anyhow::Result<()> = (|| {
            match cmd {
                Cmd::RefreshSessions => {
                    let sessions = c.sessions(Some(100))?;
                    let _ = msg_tx.send(Msg::Sessions(sessions));
                }
                Cmd::OpenSession(id) => {
                    let mut page = c.messages_page(&id, Some(200), None)?;
                    page.data.reverse();
                    let older = page.cursor.next.clone();
                    let _ = msg_tx.send(Msg::Messages { session: id.clone(), messages: page.data, older });
                    if let Ok(items) = c.inbox(&id) {
                        let items = items
                            .iter()
                            .filter_map(|v| {
                                Some(InboxItem {
                                    id: v.get("id")?.as_str()?.to_string(),
                                    kind: v
                                        .get("type")
                                        .and_then(|t| t.as_str())
                                        .unwrap_or("item")
                                        .to_string(),
                                    preview: inbox_preview(v),
                                })
                            })
                            .collect();
                        let _ = msg_tx.send(Msg::Inbox { session: id.clone(), items });
                    }
                    // Experimental endpoint: absent on older servers.
                    if let Ok(usage) = c.context_usage(&id) {
                        let _ = msg_tx.send(Msg::ContextUsage { session: id, usage });
                    }
                }
                Cmd::LoadOlder { session, cursor } => {
                    let mut page = c.messages_page(&session, Some(200), Some(&cursor))?;
                    page.data.reverse();
                    let older = page.cursor.next.clone();
                    let _ = msg_tx.send(Msg::OlderMessages { session, messages: page.data, older });
                }
                Cmd::Prompt { session, text, files } => {
                    let _ = msg_tx.send(Msg::Status("sending prompt...".into()));
                    c.prompt_with_files(&session, &text, &files)?;
                    let mut page = c.messages_page(&session, Some(200), None)?;
                    page.data.reverse();
                    let older = page.cursor.next.clone();
                    let _ = msg_tx.send(Msg::Messages { session, messages: page.data, older });
                }
                Cmd::Interrupt(id) => {
                    let stopped = c.interrupt(&id)?;
                    let _ = msg_tx.send(Msg::Status(if stopped {
                        "interrupted".into()
                    } else {
                        "nothing was running".into()
                    }));
                }
                Cmd::NewSession => {
                    let s = c.create_session(None)?;
                    let _ = msg_tx.send(Msg::Created(Box::new(s)));
                }
                Cmd::NewWorktreeSession { name, branch } => {
                    let projects = c.projects()?;
                    let here = c.directory().map(opaline_client::normalize_path);
                    let project = projects
                        .iter()
                        .find(|p| match (p.directory(), &here) {
                            (Some(a), Some(b)) => &a == b,
                            _ => false,
                        })
                        .or_else(|| projects.first())
                        .ok_or_else(|| anyhow::anyhow!("server knows no project"))?;
                    let branch = branch.trim();
                    let wt = c.create_worktree(
                        &project.id,
                        Some(name.trim()),
                        if branch.is_empty() { None } else { Some(branch) },
                    )?;
                    let s = c
                        .with_directory(Some(wt.clone()))
                        .create_session(Some(&format!("worktree: {}", name.trim())))?;
                    let _ = msg_tx.send(Msg::Status(format!("worktree ready at {wt}")));
                    let _ = msg_tx.send(Msg::Created(Box::new(s)));
                }
                Cmd::RenameSession { session, title } => {
                    c.rename_session(&session, &title)?;
                    let sessions = c.sessions(Some(100))?;
                    let _ = msg_tx.send(Msg::Sessions(sessions));
                }
                Cmd::CancelInbox { session, inbox } => {
                    c.cancel_inbox(&session, &inbox)?;
                    let items = c.inbox(&session)?;
                    let items = items
                        .iter()
                        .filter_map(|v| {
                            Some(InboxItem {
                                id: v.get("id")?.as_str()?.to_string(),
                                kind: v.get("type").and_then(|t| t.as_str()).unwrap_or("item").to_string(),
                                preview: inbox_preview(v),
                            })
                        })
                        .collect();
                    let _ = msg_tx.send(Msg::Inbox { session, items });
                }
                Cmd::ExportSession { session, sanitize, skill } => {
                    let export = c.session_export(&session, sanitize)?;
                    let (name, text) = if skill {
                        (format!("{session}.md"), session_to_skill(&export))
                    } else {
                        (format!("{session}.json"),
                         serde_json::to_string_pretty(&export).unwrap_or_default())
                    };
                    let dir = crate::settings::data_dir().join("exports");
                    std::fs::create_dir_all(&dir)?;
                    let path = dir.join(name);
                    std::fs::write(&path, text)?;
                    let _ = msg_tx.send(Msg::Status(format!("exported {}", path.display())));
                }
                Cmd::StartTerminal { session } => {
                    if term_in.is_none() {
                        term_in = spawn_terminal(c.clone(), session, msg_tx.clone());
                    }
                }
                Cmd::TerminalInput(text) => {
                    if let Some(tx) = &term_in {
                        let _ = tx.send(TermInput::Bytes(text));
                    }
                }
                Cmd::TerminalResize { cols, rows } => {
                    if let Some(tx) = &term_in {
                        let _ = tx.send(TermInput::Resize { cols, rows });
                    }
                }
                Cmd::StopTerminal => {
                    term_in = None;
                }
                Cmd::KillTerminal(id) => {
                    term_in = None;
                    let _ = c.remove_persistent_pty(&id);
                    let _ = msg_tx.send(Msg::Status(format!("terminal {id} removed")));
                }
                Cmd::RefreshForms(session) => {
                    let forms = c.forms(&session)?;
                    let _ = msg_tx.send(Msg::Forms { session, forms });
                }
                Cmd::ReplyForm { session, form, answer } => {
                    c.reply_form(&session, &form, answer)?;
                    let forms = c.forms(&session)?;
                    let _ = msg_tx.send(Msg::Forms { session, forms });
                }
                Cmd::CancelForm { session, form } => {
                    c.cancel_form(&session, &form, Some("dismissed by user"))?;
                    let forms = c.forms(&session)?;
                    let _ = msg_tx.send(Msg::Forms { session, forms });
                }
                Cmd::RefreshPermissions(session) => {
                    let requests = c.permission_requests(&session)?;
                    let _ = msg_tx.send(Msg::Permissions { session, requests });
                }
                Cmd::ReplyPermission { session, request, decision } => {
                    c.reply_permission(&session, &request, &decision, None)?;
                    let requests = c.permission_requests(&session)?;
                    let _ = msg_tx.send(Msg::Permissions { session, requests });
                    let _ = msg_tx.send(Msg::Status(format!("permission {decision}")));
                }
                Cmd::LoadMessagesFor { session, slot } => {
                    let messages = c.messages(&session, Some(200))?;
                    let _ = msg_tx.send(Msg::SideMessages { slot, session, messages });
                }
                Cmd::LoadNotes(session) => {
                    let path = notes_path(&session);
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    let _ = msg_tx.send(Msg::Notes { session, text });
                }
                Cmd::SaveNotes { session, text } => {
                    let path = notes_path(&session);
                    if let Some(dir) = path.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    std::fs::write(&path, text)?;
                    let _ = msg_tx.send(Msg::Status(format!("notes saved to {}", path.display())));
                }
                Cmd::FetchDesign(url) => {
                    let html = opaline_client::fetch_text(&url)?;
                    let _ = msg_tx.send(Msg::DesignHtml { url, html });
                }
                Cmd::LoadCatalog => {
                    let models = c.models()?;
                    let agents = c.agents()?;
                    let _ = msg_tx.send(Msg::Catalog { models, agents });
                }
                Cmd::LoadCommands => {
                    let commands = c.commands()?;
                    let _ = msg_tx.send(Msg::Commands(commands));
                }
                Cmd::RunCommand { session, name, text } => {
                    c.command(&session, &name, &text)?;
                    let _ = msg_tx.send(Msg::Status(format!("command /{name} sent")));
                }
                Cmd::ArchiveSession { session, archived } => {
                    c.archive_session(&session, archived)?;
                    let sessions = c.sessions(Some(100))?;
                    let _ = msg_tx.send(Msg::Sessions(sessions));
                    let _ = msg_tx.send(Msg::Status(if archived {
                        "session archived".into()
                    } else {
                        "session restored".into()
                    }));
                }
                Cmd::CompactSession(session) => {
                    c.compact(&session)?;
                    let _ = msg_tx.send(Msg::Status("compaction queued".into()));
                }
                Cmd::SwitchModel { session, provider, model } => {
                    c.switch_model(&session, &provider, &model)?;
                    let sessions = c.sessions(Some(100))?;
                    let _ = msg_tx.send(Msg::Sessions(sessions));
                    let _ = msg_tx.send(Msg::Status(format!("model set to {model}")));
                }
                Cmd::SwitchAgent { session, agent } => {
                    c.switch_agent(&session, &agent)?;
                    let sessions = c.sessions(Some(100))?;
                    let _ = msg_tx.send(Msg::Sessions(sessions));
                    let _ = msg_tx.send(Msg::Status(format!("agent set to {agent}")));
                }
                Cmd::GitStatus => {
                    let info = c.vcs_info()?;
                    let files = c.vcs_status()?;
                    let _ = msg_tx.send(Msg::GitStatus { info, files });
                }
                Cmd::LoadReview => {
                    let diffs = c.vcs_diff("working")?;
                    let _ = msg_tx.send(Msg::ReviewDiffs(diffs));
                }
                Cmd::LoadTurnDiff { session, from } => {
                    let diffs = c.session_diff(&session, from.as_deref(), None, Some(3))?;
                    let _ = msg_tx.send(Msg::ReviewDiffs(diffs));
                }
                Cmd::ApplyReview { file, accepted } => {
                    let patch = c.vcs_diff("working")?;
                    let entry_patch = patch
                        .iter()
                        .find(|d| d.file == file)
                        .map(|d| d.patch.clone());
                    if entry_patch.is_none() {
                        let _ = msg_tx.send(Msg::Error(format!("{file} has no working-tree diff")));
                    } else if accepted.iter().all(|a| *a) {
                        let _ = msg_tx.send(Msg::Status(format!("{file}: nothing rejected")));
                    } else {
                        let current = String::from_utf8_lossy(&c.fs_read(&file)?).to_string();
                        let parsed = crate::diff::parse_patch(&file, entry_patch.as_deref().unwrap_or(""));
                        match crate::diff::apply_review(&current, &parsed, &accepted) {
                            Ok(reviewed) => {
                                // Never overwrite without a copy: the review may
                                // be wrong and the user must be able to undo it.
                                let backup = crate::settings::backup_file(&file, &current)?;
                                let resolved = c.fs_write(&file, reviewed.as_bytes())?;
                                let _ = msg_tx.send(Msg::Status(format!(
                                    "reviewed {resolved} (backup: {})",
                                    backup.display()
                                )));
                            }
                            Err(e) => {
                                let _ = msg_tx.send(Msg::Error(format!("{file}: {e}")));
                            }
                        }
                    }
                    let diffs = c.vcs_diff("working")?;
                    let _ = msg_tx.send(Msg::ReviewDiffs(diffs));
                    let files = c.vcs_status()?;
                    let info = c.vcs_info()?;
                    let _ = msg_tx.send(Msg::GitStatus { info, files });
                }
                Cmd::GitDiff { file, tab } => {
                    let diffs = c.vcs_diff("working")?;
                    let patch = diffs
                        .iter()
                        .find(|d| d.file == file)
                        .map(|d| d.patch.clone())
                        .unwrap_or_else(|| format!("(no working-tree diff for {file})"));
                    let _ = msg_tx.send(Msg::FileContent {
                        path: tab,
                        bytes: patch.len(),
                        text: Some(patch),
                        error: None,
                    });
                }
                Cmd::WriteFile { path, text } => {
                    let resolved = c.fs_write(&path, text.as_bytes())?;
                    let _ = msg_tx.send(Msg::Status(format!("wrote {resolved}")));
                }
                Cmd::ForkSession(session) => {
                    let forked = c.fork_session(&session, None)?;
                    let _ = msg_tx.send(Msg::Created(Box::new(forked)));
                }
                Cmd::Handoff(session) => {
                    let export = c.session_export(&session, false)?;
                    let title = export
                        .get("info")
                        .and_then(|i| i.get("title"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("session");
                    let new = c.create_session(Some(&format!("handoff: {title}")))?;
                    let skill = session_to_skill(&export);
                    let _ = msg_tx.send(Msg::Created(Box::new(new)));
                    let _ = msg_tx.send(Msg::ComposerText(handoff_prompt(&skill)));
                }
                Cmd::ImportTranscript(path) => {
                    let text = std::fs::read_to_string(&path)?;
                    let export: serde_json::Value = serde_json::from_str(&text)?;
                    let restored = c.import_session(&export, c.directory())?;
                    let _ = msg_tx.send(Msg::Created(Box::new(restored)));
                    let _ = msg_tx.send(Msg::Status(format!("imported {path}")));
                }
                Cmd::LoadMcp => {
                    let servers = c.mcp_servers()?;
                    let _ = msg_tx.send(Msg::McpServers(servers));
                }
                Cmd::LoadSkills => {
                    let skills = c.skills()?;
                    let _ = msg_tx.send(Msg::Skills(skills));
                }
                Cmd::LoadReferences => {
                    let refs = c.references()?;
                    let _ = msg_tx.send(Msg::References(refs));
                }
                Cmd::LoadProviders => {
                    let integrations = c.integrations()?;
                    let credentials = c.credentials()?;
                    let providers = c.providers()?;
                    let _ = msg_tx.send(Msg::Integrations { integrations, credentials, providers });
                }
                Cmd::RemoveCredential(id) => {
                    c.remove_credential(&id)?;
                    let integrations = c.integrations()?;
                    let credentials = c.credentials()?;
                    let providers = c.providers()?;
                    let _ = msg_tx.send(Msg::Integrations { integrations, credentials, providers });
                    let _ = msg_tx.send(Msg::Status("credential removed".into()));
                }
                Cmd::ConnectExternal { integration, method } => {
                    c.connect_integration_external(&integration, &method)?;
                    let integrations = c.integrations()?;
                    let credentials = c.credentials()?;
                    let providers = c.providers()?;
                    let _ = msg_tx.send(Msg::Integrations { integrations, credentials, providers });
                    let _ = msg_tx.send(Msg::Status(format!("connected {integration}")));
                }
                Cmd::OauthStart { integration, method } => {
                    let info = c.oauth_start(&integration, &method)?;
                    let _ = msg_tx.send(Msg::OauthStarted { integration, info });
                }
                Cmd::OauthPoll { integration, attempt } => {
                    let st = c.oauth_status(&integration, &attempt)?;
                    let status = st.get("status").and_then(|s| s.as_str()).unwrap_or("").to_string();
                    let message = st.get("message").and_then(|m| m.as_str()).map(String::from);
                    let _ = msg_tx.send(Msg::OauthStatus { status: status.clone(), message });
                    if status == "complete" {
                        let integrations = c.integrations()?;
                        let credentials = c.credentials()?;
                        let providers = c.providers()?;
                        let _ = msg_tx.send(Msg::Integrations { integrations, credentials, providers });
                    }
                }
                Cmd::OauthComplete { integration, attempt, code } => {
                    c.oauth_complete(&integration, &attempt, code.as_deref())?;
                    let _ = msg_tx.send(Msg::OauthStatus {
                        status: "pending".into(),
                        message: Some("code submitted".into()),
                    });
                }
                Cmd::OauthCancel { integration, attempt } => {
                    c.oauth_cancel(&integration, &attempt)?;
                    let _ = msg_tx.send(Msg::OauthStatus {
                        status: "cancelled".into(),
                        message: None,
                    });
                }
                Cmd::CommandStart { integration, method } => {
                    let info = c.command_start(&integration, &method)?;
                    let _ = msg_tx.send(Msg::CommandStarted { integration, info });
                }
                Cmd::CommandPoll { integration, attempt } => {
                    let st = c.command_status(&integration, &attempt)?;
                    let status = st.get("status").and_then(|s| s.as_str()).unwrap_or("").to_string();
                    let message = st.get("message").and_then(|m| m.as_str()).map(String::from);
                    let _ = msg_tx.send(Msg::CommandStatus { status: status.clone(), message });
                    if status == "complete" {
                        let integrations = c.integrations()?;
                        let credentials = c.credentials()?;
                        let providers = c.providers()?;
                        let _ = msg_tx.send(Msg::Integrations { integrations, credentials, providers });
                    }
                }
                Cmd::CommandCancel { integration, attempt } => {
                    c.command_cancel(&integration, &attempt)?;
                    let _ = msg_tx.send(Msg::CommandStatus {
                        status: "cancelled".into(),
                        message: None,
                    });
                }
                Cmd::ConnectProvider { integration, key } => {
                    c.connect_integration_key(&integration, &key, None)?;
                    let integrations = c.integrations()?;
                    let credentials = c.credentials()?;
                    let providers = c.providers()?;
                    let _ = msg_tx.send(Msg::Integrations { integrations, credentials, providers });
                    let _ = msg_tx.send(Msg::Status(format!("connected {integration}")));
                }
                Cmd::ActivateCredential(id) => {
                    c.activate_credential(&id)?;
                    let integrations = c.integrations()?;
                    let credentials = c.credentials()?;
                    let providers = c.providers()?;
                    let _ = msg_tx.send(Msg::Integrations { integrations, credentials, providers });
                    let _ = msg_tx.send(Msg::Status("credential activated".into()));
                }
                Cmd::LoadInstructions(session) => {
                    let entries = c.instruction_entries(&session)?;
                    let _ = msg_tx.send(Msg::Instructions { session, entries });
                }
                Cmd::SkillFile { id, file } => {
                    let (text, error) = match c.skill_file(&id, &file) {
                        Ok(bytes) => (String::from_utf8_lossy(&bytes).to_string(), None),
                        Err(e) => (String::new(), Some(format!("{e}"))),
                    };
                    let _ = msg_tx.send(Msg::SkillFile { id, file, text, error });
                }
                Cmd::ActivateSkill { session, skill } => {
                    c.activate_skill(&session, &skill, true)?;
                    let _ = msg_tx.send(Msg::Status(format!("skill {skill} activated")));
                }
                Cmd::PutInstruction { session, key, value } => {
                    c.put_instruction(&session, &key, value)?;
                    let entries = c.instruction_entries(&session)?;
                    let _ = msg_tx.send(Msg::Instructions { session, entries });
                }
                Cmd::RemoveInstruction { session, key } => {
                    c.remove_instruction(&session, &key)?;
                    let entries = c.instruction_entries(&session)?;
                    let _ = msg_tx.send(Msg::Instructions { session, entries });
                }
                Cmd::InjectSynthetic { session, text } => {
                    // resume=false: the message waits in the inbox and costs
                    // nothing until the agent runs again.
                    c.synthetic(&session, &text, false)?;
                    let _ = msg_tx.send(Msg::Status("synthetic message queued".into()));
                }
                Cmd::IndexProject => {
                    let (files, links) = index_project(c)?;
                    let _ = msg_tx.send(Msg::ProjectIndex { files, links });
                }
                Cmd::LoadContext(session) => {
                    let raw = c.context_raw(&session)?;
                    let usage = c.context_usage_full(&session)?;
                    let _ = msg_tx.send(Msg::ContextInfo { session, raw, usage });
                }
                Cmd::RevertStage { session, message } => {
                    c.revert_stage(&session, &message, false)?;
                    let _ = msg_tx.send(Msg::RevertStaged { session: session.clone(), message });
                    let mut page = c.messages_page(&session, Some(200), None)?;
                    page.data.reverse();
                    let older = page.cursor.next.clone();
                    let _ = msg_tx.send(Msg::Messages { session, messages: page.data, older });
                }
                Cmd::RevertCommit(session) => {
                    c.revert_commit(&session)?;
                    let _ = msg_tx.send(Msg::RevertDone { session: session.clone(), applied: true });
                    let mut page = c.messages_page(&session, Some(200), None)?;
                    page.data.reverse();
                    let older = page.cursor.next.clone();
                    let _ = msg_tx.send(Msg::Messages { session, messages: page.data, older });
                }
                Cmd::RevertClear(session) => {
                    c.revert_clear(&session)?;
                    let _ = msg_tx.send(Msg::RevertDone { session, applied: false });
                }
                Cmd::RunShell(command) => {
                    let info = c.shell_create(&command)?;
                    let id = info
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs(180);
                    let mut status = String::from("running");
                    while status == "running" {
                        if std::time::Instant::now() > deadline {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(150));
                        let got = c.shell_get(&id)?;
                        status = got
                            .get("status")
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string();
                    }
                    let out = c.shell_output(&id)?;
                    let text = out
                        .get("output")
                        .and_then(|o| o.as_str())
                        .unwrap_or("")
                        .to_string();
                    let _ = c.shell_remove(&id);
                    let _ = msg_tx.send(Msg::ShellOutput { command: command.clone(), status, output: text });
                    // Git actions change the working tree: refresh the panel.
                    if command.trim_start().starts_with("git")
                        && let (Ok(info), Ok(files)) = (c.vcs_info(), c.vcs_status()) {
                            let _ = msg_tx.send(Msg::GitStatus { info, files });
                        }
                }
                Cmd::McpSet { name, connected } => {
                    c.mcp_set_connected(&name, connected)?;
                    let servers = c.mcp_servers()?;
                    let _ = msg_tx.send(Msg::McpServers(servers));
                }
                Cmd::WatchFile(path) => {
                    // Best effort: older servers lack the watch endpoint.
                    let _ = c.fs_watch(&path);
                }
                Cmd::FindFiles(query) => {
                    let entries = c.fs_find(&query, 30)?;
                    let _ = msg_tx.send(Msg::FoundFiles(entries));
                }
                Cmd::ListDir(path) => {
                    let entries = c.fs_list(if path.is_empty() { None } else { Some(&path) })?;
                    let _ = msg_tx.send(Msg::DirEntries { path, entries });
                }
                Cmd::ReadFile(path) => {
                    let data = c.fs_read(&path)?;
                    let bytes = data.len();
                    // A viewer needs text, not a multi-hundred-MB dump.
                    let shown = data.len().min(2 * 1024 * 1024);
                    match String::from_utf8(data[..shown].to_vec()) {
                        Ok(mut text) => {
                            if shown < bytes {
                                text.push_str("\n\n[truncated at 2 MiB]");
                            }
                            let _ = msg_tx.send(Msg::FileContent {
                                path,
                                bytes,
                                text: Some(text),
                                error: None,
                            });
                        }
                        Err(_) => {
                            let _ = msg_tx.send(Msg::FileContent {
                                path,
                                bytes,
                                text: None,
                                error: Some("binary or non-UTF-8 file".into()),
                            });
                        }
                    }
                }
                Cmd::DeleteSession(id) => {
                    c.delete_session(&id)?;
                    let sessions = c.sessions(Some(100))?;
                    let _ = msg_tx.send(Msg::Sessions(sessions));
                }
                Cmd::Reconnect { .. } => unreachable!("handled above"),
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = msg_tx.send(Msg::Error(format!("{e}")));
        }
    }
}

/// Files of the project and the inferred links between them.
pub type ProjectIndex = (Vec<String>, Vec<(String, String)>);

/// Extensions small enough to read as text for link inference.
const TEXT_EXTENSIONS: [&str; 24] = [
    "rs", "ts", "tsx", "js", "jsx", "py", "md", "json", "toml", "c", "h", "cpp", "hpp", "cs",
    "fs", "go", "java", "kt", "swift", "sh", "ps1", "yaml", "yml", "html",
];

/// Walk the project (bounded) and infer links between its files. Only small
/// text files are read; the result feeds the canvas.
pub fn index_project(c: &Client) -> anyhow::Result<ProjectIndex> {
    const MAX_FILES: usize = 1500;
    const MAX_READ: usize = 120;
    const MAX_BYTES: usize = 64 * 1024;
    let mut files: Vec<String> = Vec::new();
    let mut queue: Vec<String> = vec![String::new()];
    while let Some(dir) = queue.pop() {
        if files.len() >= MAX_FILES {
            break;
        }
        let entries = match c.fs_list(if dir.is_empty() { None } else { Some(&dir) }) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries {
            if files.len() >= MAX_FILES {
                break;
            }
            let name = e.name();
            if e.is_dir() {
                if matches!(
                    name.as_str(),
                    ".git" | "node_modules" | "target" | "dist" | "build" | ".venv" | "__pycache__" | ".next"
                ) {
                    continue;
                }
                // Depth limit keeps the walk cheap on deep trees.
                if e.path.matches(['/', '\\']).count() < 6 {
                    queue.push(e.path.clone());
                }
            } else {
                files.push(e.path.clone());
            }
        }
    }
    files.sort();
    let mut texts: Vec<(String, String)> = Vec::new();
    for path in &files {
        if texts.len() >= MAX_READ {
            break;
        }
        let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        if !TEXT_EXTENSIONS.contains(&ext.as_str()) {
            continue;
        }
        if let Ok(bytes) = c.fs_read(path)
            && bytes.len() <= MAX_BYTES
            && let Ok(text) = String::from_utf8(bytes)
        {
            texts.push((path.clone(), text));
        }
    }
    let links = crate::canvas::file_links(&texts);
    Ok((files, links))
}

/// Subscribe to `/api/event`; reconnect with a delay, since the stream is
/// volatile and may be dropped by the server under load. The thread exits as
/// soon as `epoch` moves past `generation` (a newer connection replaced it).
fn spawn_events(client: Client, msg_tx: Sender<Msg>, epoch: Arc<AtomicU64>, generation: u64) {
    let _ = thread::Builder::new()
        .name("opaline-events".into())
        .spawn(move || loop {
            if epoch.load(Ordering::SeqCst) != generation {
                return;
            }
            match client.events() {
                Ok(mut stream) => {
                    while let Some(ev) = stream.next_event() {
                        if epoch.load(Ordering::SeqCst) != generation {
                            return;
                        }
                        match ev {
                            Ok(e) => {
                                if msg_tx.send(Msg::Event(e)).is_err() {
                                    return;
                                }
                            }
                            Err(e) => {
                                let _ = msg_tx.send(Msg::Error(format!("event stream: {e}")));
                                break;
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = msg_tx.send(Msg::Error(format!("event stream: {e}")));
                }
            }
            thread::sleep(Duration::from_secs(2));
        });
}

/// Prompt placed in the composer for a handoff: the distilled context plus
/// what the new session should do first. Not sent automatically.
pub fn handoff_prompt(skill: &str) -> String {
    format!(
        "Continue the work of a previous session. Here is its distilled context:\n\n{skill}\n\nFirst summarize where we are, then propose the next steps."
    )
}

/// Turn an exported session into a reusable skill document: the prompts the
/// user gave and the final assistant replies, as instructions a later agent
/// can follow. Pure so it can be unit-tested on a fixture.
pub fn session_to_skill(export: &serde_json::Value) -> String {
    let title = export
        .get("info")
        .and_then(|i| i.get("title"))
        .and_then(|t| t.as_str())
        .unwrap_or("session");
    let mut out = String::new();
    out.push_str(&format!("# Skill: {title}\n\n"));
    out.push_str("Reusable workflow distilled from an OpenCode session.\n\n");
    let mut steps: Vec<(String, String)> = Vec::new();
    if let Some(msgs) = export.get("messages").and_then(|m| m.as_array()) {
        let mut pending_user = String::new();
        for m in msgs {
            match m.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "user" => {
                    if !pending_user.is_empty() {
                        steps.push((std::mem::take(&mut pending_user), String::new()));
                    }
                    pending_user = m.get("text").and_then(|t| t.as_str()).unwrap_or("").trim().to_string();
                }
                "assistant" => {
                    let mut texts: Vec<String> = Vec::new();
                    if let Some(parts) = m.get("content").and_then(|c| c.as_array()) {
                        for p in parts {
                            if p.get("type").and_then(|t| t.as_str()) == Some("text")
                                && let Some(t) = p.get("text").and_then(|t| t.as_str())
                                    && !t.trim().is_empty() {
                                        texts.push(t.trim().to_string());
                                    }
                        }
                    }
                    if !texts.is_empty() && !pending_user.is_empty() {
                        steps.push((std::mem::take(&mut pending_user), texts.join("\n")));
                    }
                }
                _ => {}
            }
        }
        if !pending_user.is_empty() {
            steps.push((pending_user, String::new()));
        }
    }
    if steps.is_empty() {
        out.push_str("(No user/assistant exchange was recorded in this session.)\n");
    }
    for (i, (ask, answer)) in steps.iter().enumerate() {
        out.push_str(&format!("## Step {}\n\n**Task**\n\n{ask}\n\n", i + 1));
        if !answer.is_empty() {
            out.push_str(&format!("**Approach**\n\n{answer}\n\n"));
        }
    }
    out.push_str("---\n\nApply the same steps to a new task, adapting paths and names.\n");
    out
}

/// Connect the terminal: a session-attached persistent PTY when the server has
/// one and a session is known (it survives reconnects), else a one-shot PTY.
/// The thread pumps bytes both ways and removes a one-shot PTY when it ends.
fn spawn_terminal(
    client: Client,
    session: Option<String>,
    msg_tx: Sender<Msg>,
) -> Option<mpsc::Sender<TermInput>> {
    // Decide the backend before the thread starts.
    let mut persistent = false;
    let mut reused = false;
    let backend = match &session {
        Some(sid) => match client.session_terminals(sid) {
            Ok(list) => {
                persistent = true;
                let existing = list
                    .first()
                    .and_then(|t| t.get("id"))
                    .and_then(|i| i.as_str())
                    .map(|s| s.to_string());
                let info = match existing {
                    Some(id) => {
                        reused = true;
                        serde_json::json!({ "id": id })
                    }
                    None => match client.create_session_terminal(sid, "opaline", 120, 40) {
                        Ok(info) => info,
                        Err(e) => {
                            let _ = msg_tx.send(Msg::Error(format!("terminal: {e:#}")));
                            return None;
                        }
                    },
                };
                let id = info
                    .get("id")
                    .and_then(|i| i.as_str())
                    .map(|s| s.to_string());
                match id {
                    Some(id) => match client.persistent_pty_ticket(&id) {
                        // cursor 0 replays the retained output into the VT grid.
                        Ok(ticket) => {
                            let url = client.persistent_pty_ws_url(&id, &ticket, 0);
                            Ok((id, url))
                        }
                        Err(e) => Err(e),
                    },
                    None => Err(anyhow::anyhow!("terminal create returned no id")),
                }
            }
            Err(_) => spawn_oneshot(&client),
        },
        None => spawn_oneshot(&client),
    };
    let (id, url) = match backend {
        Ok(v) => v,
        Err(e) => {
            let _ = msg_tx.send(Msg::Error(format!("terminal: {e:#}")));
            return None;
        }
    };
    let _ = msg_tx.send(Msg::TerminalId(id.clone()));
    if !reused && persistent {
        let _ = msg_tx.send(Msg::Status("session terminal created".into()));
    }
    let (in_tx, in_rx) = mpsc::channel::<TermInput>();
    // The thread owns its copies; the error path below still needs the originals.
    let client2 = client.clone();
    let id2 = id.clone();
    let spawned = thread::Builder::new()
        .name("opaline-terminal".into())
        .spawn(move || {
            let client = client2;
            let id = id2;
            let mut ws = match tungstenite::connect(url.as_str()) {
                Ok((ws, _resp)) => ws,
                Err(e) => {
                    let _ = msg_tx.send(Msg::Error(format!("terminal connect: {e}")));
                    if !persistent {
                        let _ = client.pty_remove(&id);
                    }
                    return;
                }
            };
            // Poll the socket so input and output interleave on one thread.
            // TLS streams expose their TCP socket the same way.
            match ws.get_mut() {
                tungstenite::stream::MaybeTlsStream::Plain(tcp) => {
                    let _ = tcp.set_read_timeout(Some(Duration::from_millis(30)));
                }
                tungstenite::stream::MaybeTlsStream::Rustls(tls) => {
                    let _ = tls.sock.set_read_timeout(Some(Duration::from_millis(30)));
                }
                _ => {}
            }
            let _ = msg_tx.send(Msg::TerminalReady);
            loop {
                let mut closed = false;
                match ws.read() {
                    Ok(tungstenite::Message::Text(t)) => {
                        let _ = msg_tx.send(Msg::TerminalData(t.to_string()));
                    }
                    Ok(tungstenite::Message::Binary(b)) => {
                        let _ = msg_tx.send(Msg::TerminalData(
                            String::from_utf8_lossy(&b).to_string(),
                        ));
                    }
                    Ok(tungstenite::Message::Close(_)) => break,
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(e))
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(tungstenite::Error::ConnectionClosed)
                    | Err(tungstenite::Error::AlreadyClosed) => break,
                    Err(e) => {
                        let _ = msg_tx.send(Msg::Error(format!("terminal: {e}")));
                        break;
                    }
                }
                loop {
                    match in_rx.try_recv() {
                        Ok(TermInput::Bytes(text)) => {
                            if ws
                                .send(tungstenite::Message::Text(text.into()))
                                .is_err()
                            {
                                closed = true;
                                break;
                            }
                        }
                        Ok(TermInput::Resize { cols, rows }) => {
                            // Best effort: the shell may already be gone.
                            let _ = if persistent {
                                client.resize_persistent_pty(&id, cols, rows)
                            } else {
                                client.pty_resize(&id, cols, rows)
                            };
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            closed = true;
                            break;
                        }
                    }
                }
                if closed {
                    break;
                }
            }
            // A persistent terminal keeps running for the next connection.
            if !persistent {
                let _ = client.pty_remove(&id);
            }
            let _ = msg_tx.send(Msg::TerminalExited);
        })
        .ok();
    match spawned {
        Some(_) => Some(in_tx),
        None => {
            if !persistent {
                let _ = client.pty_remove(&id);
            }
            None
        }
    }
}

/// Create a one-shot PTY and return its id and WebSocket URL.
fn spawn_oneshot(client: &Client) -> anyhow::Result<(String, String)> {
    let info = client.pty_create(Some("opaline"))?;
    let ticket = client.pty_ticket(&info.id)?;
    let url = client.pty_ws_url(&info.id, &ticket);
    Ok((info.id, url))
}

#[cfg(test)]
mod tests {
    use super::{
        handoff_prompt, inbox_preview, notes_path, session_to_skill, spawn_terminal, Msg, TermInput,
    };

    #[test]
    fn skill_document_pairs_prompts_with_replies() {
        let export = serde_json::json!({
            "info": {"id": "ses_1", "title": "Fix parser"},
            "messages": [
                {"id": "m1", "type": "user", "text": "add a test"},
                {"id": "m2", "type": "assistant", "content": [
                    {"type": "reasoning", "text": "think"},
                    {"type": "text", "text": "I added the test."}
                ]},
                {"id": "m3", "type": "user", "text": "now run it"},
                {"id": "m4", "type": "assistant", "content": [
                    {"type": "tool", "tool": "bash", "state": {"status": "completed"}}
                ]},
                {"id": "m5", "type": "idle"}
            ]
        });
        let md = session_to_skill(&export);
        assert!(md.starts_with("# Skill: Fix parser"));
        assert!(md.contains("## Step 1"));
        assert!(md.contains("**Task**\n\nadd a test"));
        assert!(md.contains("**Approach**\n\nI added the test."));
        // The second prompt has no assistant text (only a tool call): kept as a task.
        assert!(md.contains("**Task**\n\nnow run it"));
        assert!(!md.contains("think"), "reasoning must not leak into the skill");
    }

    #[test]
    fn handoff_prompt_carries_the_skill() {
        let p = handoff_prompt("# Skill: X\nstep");
        assert!(p.contains("# Skill: X"));
        assert!(p.contains("summarize where we are"));
    }

    #[test]
    fn skill_document_for_empty_session() {
        let md = session_to_skill(&serde_json::json!({"info": {"title": "Empty"}, "messages": []}));
        assert!(md.contains("No user/assistant exchange"));
    }

    /// End-to-end PTY check against a live server (OPENCODE_SERVER set):
    /// create, WebSocket connect, run a command, read its output, clean up.
    #[test]
    fn live_terminal_roundtrip() {
        let Ok(server) = std::env::var("OPENCODE_SERVER") else { return; };
        let password = std::env::var("OPENCODE_PASSWORD").ok();
        let directory = std::env::var("OPENCODE_DIRECTORY").ok();
        let client = opaline_client::Client::new(&server, password, directory).unwrap();
        let (msg_tx, msg_rx) = std::sync::mpsc::channel();
        let input = spawn_terminal(client, None, msg_tx).expect("terminal spawn");
        // Give the shell a moment to start before typing.
        std::thread::sleep(std::time::Duration::from_millis(800));
        let marker = format!("opaline-{}", std::process::id());
        input.send(TermInput::Bytes(format!("echo {marker}\r"))).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut acc = String::new();
        while std::time::Instant::now() < deadline {
            if let Ok(Msg::TerminalData(t)) = msg_rx.recv_timeout(std::time::Duration::from_millis(500)) {
                acc.push_str(&t);
                // The PTY echoes the typed line; the command output adds a
                // second occurrence, which proves the shell executed it.
                if acc.matches(&marker).count() >= 2 {
                    break;
                }
            }
            if acc.matches(&marker).count() >= 2 {
                break;
            }
        }
        drop(input);
        assert!(
            acc.matches(&marker).count() >= 2,
            "terminal did not run the command; output so far: {acc:?}"
        );
    }

    #[test]
    fn notes_path_is_per_session_and_local() {
        let p = notes_path("ses_abc");
        assert!(p.ends_with(std::path::Path::new("notes").join("ses_abc.md")));
        assert!(p.starts_with(crate::settings::data_dir()));
        assert_ne!(notes_path("ses_a"), notes_path("ses_b"));
    }

    #[test]
    fn inbox_preview_prefers_text() {
        let v = serde_json::json!({"id": "x", "type": "user", "text": "hello there"});
        assert_eq!(inbox_preview(&v), "hello there");
        let v = serde_json::json!({"id": "y", "type": "move", "payload": {"text": "moved"}});
        assert_eq!(inbox_preview(&v), "moved");
        let v = serde_json::json!({"id": "z"});
        assert!(inbox_preview(&v).contains("\"z\""));
    }
}
