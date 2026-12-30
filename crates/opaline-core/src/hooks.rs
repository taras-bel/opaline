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
    /// Security-policy hooks opt into failing CLOSED: a broken hook (exit 1,
    /// timeout, spawn failure) then blocks instead of silently allowing.
    /// Default false — automation must never brick the agent it serves.
    pub fail_closed: bool,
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
    /// Security-policy hooks set true: broken execution blocks the action
    /// instead of silently allowing it (O3-09).
    #[serde(default)]
    fail_closed: bool,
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
                self.entries.push(HookEntry { event, matcher, command: spec.command, source: path.to_path_buf(), inject: spec.inject, fail_closed: spec.fail_closed });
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
    pub async fn pre_tool(&self, tool: &str, payload: &serde_json::Value) -> Option<String> {
        let mut block = None;
        for entry in self.matching(HookEvent::PreTool, tool) {
            let outcome = run_hook(entry, payload).await;
            if outcome.is_none() && entry.fail_closed && block.is_none() {
                block = Some(format!("hook `{}` failed to spawn and is fail-closed", entry.command));
                continue;
            }
            if let Some(outcome) = outcome {
                let exit2 = outcome.code == Some(2);
                // fail_closed: a broken or non-zero non-2 exit blocks too —
                // security automation must never silently fail open.
                let closed_block = entry.fail_closed && (outcome.broken || matches!(outcome.code, Some(c) if c != 0));
                if (exit2 || closed_block) && block.is_none() {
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
    pub async fn fire(&self, event: HookEvent, tool: Option<&str>, payload: &serde_json::Value) {
        for entry in self.matching(event, tool.unwrap_or("")) {
            // Inject-marked turn-complete hooks are owned by injections():
            // running them here too would double-fire every gate per turn.
            if event == HookEvent::TurnComplete && entry.inject {
                continue;
            }
            let _ = run_hook(entry, payload).await;
        }
    }

    /// The quality-pipeline half: turn-complete hooks marked `inject`
    /// whose exit is nonzero yield their output back as fix-me tasks.
    /// Returns (command, capped combined output) pairs. A hook that times
    /// out or fails to spawn is broken automation, not a quality signal —
    /// it yields nothing, consistent with the never-brick-the-agent rule.
    pub async fn injections(&self, payload: &serde_json::Value) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for entry in self.matching(HookEvent::TurnComplete, "") {
            if !entry.inject {
                continue;
            }
            if let Some(outcome) = run_hook(entry, payload).await {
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
    /// Broken execution — timeout, spawn failure, kill failure. Blocking
    /// hooks treat this as no-opinion unless they opted into fail_closed.
    broken: bool,
}

/// Execute one hook: shell out with the payload on stdin, timeout-guarded.
/// tokio::process throughout — the old std::process version blocked a
/// runtime worker thread for up to 10s per hook, and hook counts only
/// grow. None means the hook could not even be spawned — indistinguishable
/// from "no opinion" for fail-open hooks, a block for fail-closed ones.
async fn run_hook(entry: &HookEntry, payload: &serde_json::Value) -> Option<HookOutcome> {
    let body = serde_json::to_string(payload).ok()?;
    let (shell, flag) = if cfg!(windows) { ("cmd.exe", "/c") } else { ("sh", "-c") };
    let mut cmd = tokio::process::Command::new(shell);
    cmd.args([flag, &entry.command])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .current_dir(payload.get("workspace").and_then(|w| w.as_str()).unwrap_or("."));
    // Own process group on unix so the timeout kill can take the whole
    // tree — a hook that spawned a build system must not orphan it.
    #[cfg(unix)]
    cmd.process_group(0);
    // Windows: the tree kill below goes through taskkill /T, which needs
    // no special spawn-time arrangement.
    let mut child = cmd.spawn().ok()?;
    let child_pid = child.id();
    if let Some(pid) = child_pid {
        crate::process_tree::assign_to_kill_job(pid);
    }

    // stdin on its own task: the payload can exceed the pipe buffer, and
    // writing it inline would deadlock against a hook that never reads.
    let mut stdin = child.stdin.take();
    let stdin_task = tokio::spawn(async move {
        if let Some(mut w) = stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = w.write_all(body.as_bytes()).await;
        }
    });

    // Drain both pipes to EOF — capping STORAGE at 256KiB but never
    // stopping the read. The old take()-cap dropped the reader mid-stream,
    // and a hook whose grandchild inherited the write end could then hang
    // against a full pipe nobody drained until the timeout was the only
    // way anything ever finished.
    fn drain(pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>) -> tokio::task::JoinHandle<Vec<u8>> {
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let mut chunk = [0u8; 8192];
                loop {
                    match p.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if buf.len() < 256 * 1024 {
                                let room = 256 * 1024 - buf.len();
                                buf.extend_from_slice(&chunk[..n.min(room)]);
                            }
                            // bytes past the cap are discarded, never left in the pipe
                        }
                    }
                }
            }
            buf
        })
    }
    let stdout_task = drain(child.stdout.take());
    let stderr_task = drain(child.stderr.take());

    let wait = tokio::time::timeout(HOOK_TIMEOUT, child.wait()).await;
    let (code, broken) = match wait {
        Ok(Ok(status)) => (status.code(), false),
        Ok(Err(_)) => (None, true),
        Err(_) => {
            // Timeout: kill the TREE, not just the shell — taskkill /T on
            // Windows, the process group on unix. Then reap with its own
            // deadline so a wedged kill cannot hang the agent either.
            kill_tree(child_pid, &mut child).await;
            (None, true)
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), stdin_task).await;
    // The drains must ALSO be time-bounded: EOF only arrives when every
    // write-end of the pipe closes, and a grandchild that survived the
    // tree-kill (double-forked daemon outside the job/process group,
    // holding an inherited handle) keeps its end open forever. Waiting
    // unboundedly here undoes the entire point of HOOK_TIMEOUT — the hook
    // is dead, its output is whatever managed to arrive, and the agent
    // gets its turn back. Partial output is kept; the outcome is marked
    // broken either way.
    let drain_deadline = Duration::from_secs(2);
    let stdout_buf = match tokio::time::timeout(drain_deadline, stdout_task).await {
        Ok(joined) => joined.unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let stderr_buf = match tokio::time::timeout(drain_deadline, stderr_task).await {
        Ok(joined) => joined.unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let stdout = String::from_utf8_lossy(&stdout_buf).into_owned();
    let stderr = if broken && code.is_none() && stderr_buf.is_empty() {
        "hook timed out".to_string()
    } else {
        String::from_utf8_lossy(&stderr_buf).into_owned()
    };
    Some(HookOutcome { code, stdout, stderr, broken })
}

/// Kill a hook's whole process tree. Windows: taskkill /T /F walks the
/// parent-child chain. Unix: the child was spawned as a process-group
/// leader, so a negative-pid kill reaches everything it spawned — with
/// the plain child.kill() as the fallback when the group signal misses.
async fn kill_tree(pid: Option<u32>, child: &mut tokio::process::Child) {
    if let Some(pid) = pid {
        if cfg!(windows) {
            let _ = tokio::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
        } else {
            // Negative pid = the whole group (shell builtin syntax: kill -TERM -- -PGID).
            let _ = tokio::process::Command::new("kill")
                .args(["-TERM", "--", &format!("-{pid}")])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
        }
    }
    let _ = child.kill().await;
    // Reap with a deadline: a wedged child must not hang the agent even here.
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}
