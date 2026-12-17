//! Background worker: owns the blocking OpenCode client, runs commands from
//! the GUI thread, and forwards server events back through one channel.

use opaline_client::{
    AgentInfo, Client, ContextUsage, Event, FsEntry, Message, ModelInfo, PromptFile, SessionInfo,
    VcsFileStatus, VcsInfo,
};
use std::sync::mpsc::{self, Receiver, Sender};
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
    /// Write a file of the location (design artifacts).
    WriteFile { path: String, text: String },
    /// Fetch git branch + changed files of the location.
    GitStatus,
    /// Fetch the model and agent catalogs.
    LoadCatalog,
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
    /// Drop one queued (not yet delivered) inbox item.
    CancelInbox { session: String, inbox: String },
    /// Fetch the unified diff of one file into the tab named `tab`.
    GitDiff { file: String, tab: String },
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
    Messages { session: String, messages: Vec<Message> },
    Event(Event),
    Created(SessionInfo),
    /// Context occupancy of the open session.
    ContextUsage { session: String, usage: ContextUsage },
    /// Directory listing for the files panel.
    DirEntries { path: String, entries: Vec<FsEntry> },
    /// Git summary for the files panel.
    GitStatus { info: VcsInfo, files: Vec<VcsFileStatus> },
    /// Models and agents the server offers.
    Catalog { models: Vec<ModelInfo>, agents: Vec<AgentInfo> },
    /// Pending permission requests of one session.
    Permissions { session: String, requests: Vec<opaline_client::PermissionRequest> },
    /// Pending forms of one session (raw JSON, the field union lives in the UI).
    Forms { session: String, forms: Vec<serde_json::Value> },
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
    if let Some(c) = client.clone() {
        spawn_events(c, msg_tx.clone());
    }
    while let Ok(cmd) = cmd_rx.recv() {
        if let Cmd::Reconnect { server: s, password: p, directory: d } = cmd {
            server = s;
            password = p;
            directory = d;
            client = connect(&server, &password, &directory, &msg_tx);
            if let Some(c) = client.clone() {
                spawn_events(c, msg_tx.clone());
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
                    let messages = c.messages(&id, Some(200))?;
                    let _ = msg_tx.send(Msg::Messages { session: id.clone(), messages });
                    match c.inbox(&id) {
                        Ok(items) => {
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
                        Err(_) => {}
                    }
                    // Experimental endpoint: absent on older servers.
                    if let Ok(usage) = c.context_usage(&id) {
                        let _ = msg_tx.send(Msg::ContextUsage { session: id, usage });
                    }
                }
                Cmd::Prompt { session, text, files } => {
                    let _ = msg_tx.send(Msg::Status("sending prompt...".into()));
                    c.prompt_with_files(&session, &text, &files)?;
                    let messages = c.messages(&session, Some(200))?;
                    let _ = msg_tx.send(Msg::Messages { session, messages });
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
                    let _ = msg_tx.send(Msg::Created(s));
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
                    let _ = msg_tx.send(Msg::Created(s));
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
                Cmd::LoadCatalog => {
                    let models = c.models()?;
                    let agents = c.agents()?;
                    let _ = msg_tx.send(Msg::Catalog { models, agents });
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

/// Subscribe to `/api/event`; reconnect with a delay, since the stream is
/// volatile and may be dropped by the server under load.
fn spawn_events(client: Client, msg_tx: Sender<Msg>) {
    let _ = thread::Builder::new()
        .name("opaline-events".into())
        .spawn(move || loop {
            match client.events() {
                Ok(mut stream) => {
                    while let Some(ev) = stream.next_event() {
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

#[cfg(test)]
mod tests {
    use super::inbox_preview;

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
