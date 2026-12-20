//! User-configured hooks: shell commands fired on runtime events, in the
//! Claude Code tradition — because the user's automation around the agent
//! (lint on save, test after a turn, block dangerous shapes) is part of
//! the product, not an aftermarket hack.
//!
//! Sources, merged (all matching entries run):
//! - user:      `%APPDATA%/opaline/hooks.json` (personal automation)
//! - workspace: `<workspace>/.opaline/hooks.json` (project automation,
//!   committable — the team's shared quality gates travel with the repo)
//!
//! Trust model, stated plainly: hook commands execute with the agent's
//! own privileges, so a workspace hooks file IS executable code from that
//! repo — the same trust class as its Makefile, which the agent would
//! run anyway. The protection against an agent rewriting the hooks to
//! escape policy is at the write-tool layer, not here.
//!
//! Semantics:
//! - pre-tool: exit 0 allows; exit 2 BLOCKS — stderr becomes the denial
//!   reason the model sees; any other outcome (nonzero, timeout, missing
//!   shell) is a broken hook, never a broken agent: allow and continue.
//!   Blocking a turn because a linter config is wrong would be the tail
//!   wagging the dog.
//! - post-tool / turn-complete: observational — input on stdin, failures
//!   recorded, never fatal.
//!
//! Payload on stdin is one JSON document, because parsing flags is how
//! shell automation rots: {event, tool?, args?, output_preview?, error?,
//! session_id, turn_seq, workspace}. Every hook gets a 10s timeout —
//! automation that hangs must not hang the agent with it.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

const HOOK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    PreTool,
    PostTool,
    TurnComplete,
}

#[derive(Debug, Clone)]
pub struct HookEntry {
    pub event: HookEvent,
    /// Regex matched against the tool name; None matches everything.
    pub matcher: Option<regex::Regex>,
    pub command: String,
    pub source: PathBuf,
    pub inject: bool,
}

#[derive(Debug, Default, Clone)]
pub struct HookSet {
    pub entries: Vec<HookEntry>,
}

#[derive(Deserialize)]
struct HookFile {
    #[serde(rename = "pre-tool", default)]
    pre_tool: Vec<HookSpec>,
    #[serde(rename = "post-tool", default)]
    post_tool: Vec<HookSpec>,
    #[serde(rename = "turn-complete", default)]
    turn_complete: Vec<HookSpec>,
}

#[derive(Deserialize)]
struct HookSpec {
    /// Tool-name regex for tool events; absent matches all tools.
    #[serde(default)]
    matches: Option<String>,
    command: String,
    /// turn-complete only: a nonzero exit INJECTS the hook's output back
    /// to the agent as a fix-me task — the quality-pipeline loop closure.
    /// Default false: observational, exactly the pre-injection behavior.
    #[serde(default)]
    inject: bool,
}

impl HookSet {
    /// Load user + workspace hook files. Missing files are the normal
    /// case, not an error; malformed files degrade to a warning on
    /// stderr and the remaining entries — automation must never brick
    /// the session it exists to serve.
    pub fn load(workspace: &Path) -> HookSet {
        let mut set = HookSet::default();
        let user_file = opaline_vault::opaline_data_dir().map(|d| d.join("hooks.json"));
        let ws_file = workspace.join(".opaline").join("hooks.json");
        for path in [user_file, Some(ws_file)].into_iter().flatten() {
            set.absorb(&path);
        }
        set
    }

    /// Absorb one hook file. Public so tests can build hermetic sets
    /// without inheriting the real user-level hooks of the machine they
    /// happen to run on.
    pub fn absorb(&mut self, path: &Path) {
        let Ok(raw) = std::fs::read_to_string(path) else { return };
        let parsed: HookFile = match serde_json::from_str(&raw) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[hooks] {} malformed, skipping: {e}", path.display());
                return;
            }
        };
        let mut take = |event: HookEvent, specs: Vec<HookSpec>| {
            for spec in specs {
                let matcher = spec.matches.as_ref().and_then(|m| match regex::Regex::new(m) {
                    Ok(r) => Some(r),
                    Err(e) => {
                        eprintln!("[hooks] {} bad matcher `{m}`: {e}", path.display());
                        None
                    }
                });
                // A malformed matcher must not silently widen to
                // match-everything: drop the entry instead.
                if spec.matches.is_some() && matcher.is_none() {
                    continue;
                }
                self.entries.push(HookEntry { event, matcher, command: spec.command, source: path.to_path_buf(), inject: spec.inject });
            }
        };
        take(HookEvent::PreTool, parsed.pre_tool);
        take(HookEvent::PostTool, parsed.post_tool);
        take(HookEvent::TurnComplete, parsed.turn_complete);
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Run the matching pre-tool hooks. Returns the blocking reason when
    /// any hook exits 2 — first block wins, though all matched hooks run
    /// (automation may have independent observations to record).
    pub fn pre_tool(&self, tool: &str, payload: &serde_json::Value) -> Option<String> {
        let mut block = None;
        for entry in self.matching(HookEvent::PreTool, tool) {
            if let Some(outcome) = run_hook(entry, payload) {
                if outcome.code == Some(2) && block.is_none() {
                    let reason = outcome.stderr.trim();
                    block = Some(if reason.is_empty() {
                        format!("blocked by hook `{}`", entry.command)
                    } else {
                        reason.to_string()
                    });
                }
            }
        }
        block
    }

    /// Fire observational hooks; failures are swallowed by design —
    /// observational automation never propagates into the agent loop.
    pub fn fire(&self, event: HookEvent, tool: Option<&str>, payload: &serde_json::Value) {
        for entry in self.matching(event, tool.unwrap_or("")) {
            // Inject-marked turn-complete hooks are owned by injections():
            // running them here too would double-fire every gate per turn.
            if event == HookEvent::TurnComplete && entry.inject {
                continue;
            }
            let _ = run_hook(entry, payload);
        }
    }

    /// The quality-pipeline half: turn-complete hooks marked `inject`
    /// whose exit is nonzero yield their output back as fix-me tasks.
    /// Returns (command, capped combined output) pairs. A hook that times
    /// out or fails to spawn is broken automation, not a quality signal —
    /// it yields nothing, consistent with the never-brick-the-agent rule.
    pub fn injections(&self, payload: &serde_json::Value) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for entry in self.matching(HookEvent::TurnComplete, "") {
            if !entry.inject {
                continue;
            }
            if let Some(outcome) = run_hook(entry, payload) {
                let failed = match outcome.code {
                    Some(0) => false,
                    Some(_) => true,
                    None => false,
                };
                if failed {
                    let combined = format!("{}{}", outcome.stdout, outcome.stderr);
                    let capped: String = combined.chars().take(4096).collect();
                    out.push((entry.command.clone(), capped));
                }
            }
        }
        out
    }

    fn matching<'a>(&'a self, event: HookEvent, tool: &str) -> impl Iterator<Item = &'a HookEntry> {
        self.entries.iter().filter(move |e| {
            e.event == event && e.matcher.as_ref().map(|m| m.is_match(tool)).unwrap_or(true)
        })
    }
}

struct HookOutcome {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Execute one hook: shell out with the payload on stdin, timeout-guarded.
/// None means the hook could not even be spawned — indistinguishable from
/// "no opinion" for blocking purposes, because an unstartable shell must
/// not silently become a policy.
fn run_hook(entry: &HookEntry, payload: &serde_json::Value) -> Option<HookOutcome> {
    let body = serde_json::to_string(payload).ok()?;
    let (shell, flag) = if cfg!(windows) { ("cmd.exe", "/c") } else { ("sh", "-c") };
    let mut child = std::process::Command::new(shell)
        .args([flag, &entry.command])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .current_dir(payload.get("workspace").and_then(|w| w.as_str()).unwrap_or("."))
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(body.as_bytes());
    }
    // Drain both pipes on their own threads — the pipe-buffer deadlock is
    // the classic mistake here: a hook that writes more than the pipe
    // holds blocks on write while we block on wait, and the timeout kill
    // becomes the ONLY way anything ever finishes. Output is capped at
    // read time so a chatty hook cannot grow memory unbounded. The two
    // pipe types are distinct; erasing to Box<dyn Read> is how both ride
    // one drain path.
    fn drain(pipe: Option<impl std::io::Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.by_ref().take(256 * 1024).read_to_end(&mut buf);
            }
            buf
        })
    }
    let stdout_handle = drain(child.stdout.take());
    let stderr_handle = drain(child.stderr.take());

    // Synchronous wait with a manual timeout. Hooks run at async
    // boundaries where a brief block is already the shape (permission
    // asks block too), and a fully-async rewrite buys nothing until hook
    // counts grow — the 10s timeout caps the worst case either way.
    let deadline = std::time::Instant::now() + HOOK_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = String::from_utf8_lossy(&stdout_handle.join().unwrap_or_default()).into_owned();
                let stderr = String::from_utf8_lossy(&stderr_handle.join().unwrap_or_default()).into_owned();
                return Some(HookOutcome { code: status.code(), stdout, stderr });
            }
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let stdout = String::from_utf8_lossy(&stdout_handle.join().unwrap_or_default()).into_owned();
                    return Some(HookOutcome { code: None, stdout, stderr: "hook timed out".into() });
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    }
}
