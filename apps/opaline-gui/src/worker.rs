//! Background worker: owns the blocking OpenCode client, runs commands from
//! the GUI thread, and forwards server events back through one channel.

use opaline_client::{Client, ContextUsage, Event, Message, PromptFile, SessionInfo};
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
    Status(String),
    Error(String),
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
