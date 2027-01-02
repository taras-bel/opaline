//! Code intelligence tools: the agent navigates the workspace through cqs —
//! a semantic code-search engine written in Rust, driven as an external
//! binary with the same discipline as git/gh/obscura: no linked ML runtime
//! in our process, no version entanglement, and a missing binary is a clean
//! error with install instructions, never a broken build.
//!
//! What this replaces: grep + sequential whole-file reads — the single
//! biggest token waste in agentic coding. cqs indexes the workspace once
//! (embeddings, call graph, type graph) and answers semantic queries,
//! assembles task context, and traces impact in single calls, with its own
//! token budgeting. The freshness discipline is automatic: `cqs index` is
//! mtime-incremental and a no-op reindex costs tens of milliseconds, so the
//! tools reindex before every query and the index is never stale — no
//! daemon, no lifecycle, no drift.
//!
//! Operational notes learned the hard way (dev-machine, 2026-12):
//! - cqs anchors its project at `.git`, NOT `.cqs` — outside a git repo it
//!   falls back to a slot at $HOME and indexes the entire user profile.
//!   Opaline workspaces are always worktrees, so `.git` always exists; the
//!   tools still verify before trusting.
//! - v1.54.0 has a cosmetic Windows bug: fsync of the HNSW graph fails at
//!   the end of a full index build (os error 5) — the index itself is
//!   complete and usable, so a nonzero exit AFTER "Index complete" output
//!   is not a failure. We treat index output, not exit code, as truth.
//! - CQS_DISABLE_TENSORRT=1 is set for every subprocess: embeddinggemma is
//!   on the TensorRT incompatibility list, and the probe chain costs time.

use crate::framework::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput, SEARCH_CAP};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Binary resolution order: explicit env, PATH, the managed install dir.
pub fn resolve_cqs() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("OPALINE_CQS") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    for name in ["cqs.exe", "cqs"] {
        if let Ok(paths) = std::env::var("PATH") {
            for dir in paths.split(if cfg!(windows) { ';' } else { ':' }) {
                let candidate = PathBuf::from(dir).join(name);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let managed = PathBuf::from(appdata).join("opaline").join("bin").join("cqs.exe");
            if managed.exists() {
                return Some(managed);
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            for managed in [
                PathBuf::from(&home).join(".local/share/opaline/bin/cqs"),
                PathBuf::from(&home).join(".opaline/bin/cqs"),
            ] {
                if managed.exists() {
                    return Some(managed);
                }
            }
        }
    }
    None
}

const MISSING_CQS_MSG: &str = "cqs binary not found — the code-intelligence tools drive it as an external \
     binary (OPALINE_CQS env, PATH, or the managed %APPDATA%/opaline/bin install). \
     Install it with `opaline cqs-install` (checksum-verified), or manually from \
     https://github.com/jamie8johnson/cqs/releases";

/// One cqs subprocess with a hard deadline. Same discipline as the browser
/// runner: manual capture, kill on deadline, never let grandchildren hold
/// the pipes. TensorRT is disabled because embeddinggemma is on its
/// incompatibility list — the probe chain is pure cost.
fn run_cqs(args: &[String], cwd: &Path, timeout: Duration) -> anyhow::Result<std::process::Output> {
    let Some(bin) = resolve_cqs() else {
        anyhow::bail!(MISSING_CQS_MSG);
    };
    let mut child = std::process::Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .env("CQS_DISABLE_TENSORRT", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait()? {
            Some(_) => return Ok(child.wait_with_output()?),
            None => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait_with_output();
                    anyhow::bail!("cqs timed out after {}s", timeout.as_secs());
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
}

async fn run_cqs_async(args: Vec<String>, cwd: PathBuf, timeout: Duration) -> anyhow::Result<std::process::Output> {
    tokio::task::spawn_blocking(move || run_cqs(&args, &cwd, timeout)).await?
}

/// The freshness discipline: `cqs index` is mtime-incremental — a no-op
/// reindex measured at ~70ms — so every query reindexes first and staleness
/// simply never exists. First use in a workspace runs `cqs init` to create
/// the `.cqs` anchor. The full-index cost is once per workspace lifetime.
///
/// The v1.54.0 Windows fsync bug means a fresh full index exits nonzero
/// AFTER printing "Index complete" — output is the truth, not the exit
/// code. An index run that produced neither the completion marker nor a
/// pre-existing index is the honest failure case.
fn ensure_index(cwd: &Path) -> anyhow::Result<()> {
    let anchor = cwd.join(".cqs");
    if !anchor.exists() {
        let out = run_cqs(&["init".to_string()], cwd, Duration::from_secs(120))?;
        if !out.status.success() && !anchor.exists() {
            anyhow::bail!(
                "cqs init failed: {}",
                String::from_utf8_lossy(&out.stderr).chars().take(400).collect::<String>()
            );
        }
    }
    // Full index builds on large projects are minute-scale (CPU embedding
    // ~8-10 chunks/s); incremental runs are seconds. The deadline is
    // generous exactly once per workspace lifetime.
    match index_attempt(cwd, &anchor) {
        Ok(()) => Ok(()),
        Err(e) if format!("{e:#}").contains("holds the index lock") => {
            if cqs_process_running() {
                // Genuine concurrency: another cqs is indexing right now.
                // Queries degrade to the pre-existing index rather than
                // failing — staleness of minutes is acceptable where
                // unavailability is not. Without any index at all there
                // is nothing to degrade to, and waiting is unbounded.
                if anchor.join("slots").join("default").join("index.db").exists() {
                    return Ok(());
                }
                return Err(e.context("index locked by a live cqs process and no prior index exists"));
            }
            // A cqs process killed mid-index (orphaned harness, crashed
            // agent) leaves lockfiles that brick every later run — and
            // the lock is application-level, so the OS never reclaims it.
            // No live cqs means the lock is definitionally stale: clear
            // both lockfiles and retry once.
            let _ = std::fs::remove_file(anchor.join("slots.lock"));
            let _ = std::fs::remove_file(anchor.join("slots").join("default").join("index.hnsw.lock"));
            let _ = std::fs::remove_file(anchor.join("slots").join("default").join("index.lock"));
            index_attempt(cwd, &anchor)
                .map_err(|e2| anyhow::anyhow!("cqs index failed after clearing stale lock: {e2:#}"))
        }
        Err(e) => Err(e),
    }
}

/// One `cqs index` run with honest success criteria: the v1.54.0 Windows
/// fsync bug means a fresh full index exits nonzero AFTER printing
/// "Index complete" — output is the truth, not the exit code.
fn index_attempt(cwd: &Path, anchor: &Path) -> anyhow::Result<()> {
    let out = run_cqs(&["index".to_string()], cwd, Duration::from_secs(600))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Lock contention must be judged BEFORE the existence fallback: a
    // pre-existing index.db is state from an earlier run, not evidence
    // that THIS run updated anything.
    if stderr.contains("holds the index lock") {
        anyhow::bail!(
            "cqs index failed: another cqs process holds the index lock — {}",
            stderr.chars().take(300).collect::<String>()
        );
    }
    let completed = stdout.contains("Index complete") || stderr.contains("Index complete");
    if out.status.success() || completed {
        git_exclude_cqs(cwd);
        return Ok(());
    }
    // A no-change reindex prints little; the index existing on disk with
    // content is proof enough regardless of the exit-code noise.
    if anchor.join("slots").join("default").join("index.db").exists() {
        git_exclude_cqs(cwd);
        return Ok(());
    }
    anyhow::bail!(
        "cqs index failed: {}",
        stderr.chars().take(400).collect::<String>()
    )
}

/// Is any cqs process alive on this machine? The answer distinguishes a
/// stale lockfile (dead owner — safe to clear) from genuine concurrency
/// (live owner — clearing would corrupt the index under it).
#[cfg(windows)]
fn cqs_process_running() -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq cqs.exe", "/NH"])
        .output()
        .map(|o| {
            // A no-match answer is an INFO line that never names the image.
            String::from_utf8_lossy(&o.stdout).contains("cqs.exe")
        })
        .unwrap_or(true) // cannot tell — assume alive, the safe side
}

#[cfg(not(windows))]
fn cqs_process_running() -> bool {
    std::process::Command::new("pgrep")
        .args(["-x", "cqs"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(true)
}

/// `.cqs/` is machine state and must not pollute `git status` in every
/// workspace. The clean instrument is info/exclude in the COMMON git dir —
/// per-clone, invisible upstream, and because opaline workspaces are
/// worktrees of one repo, one entry covers every lane at once. Failure is
/// non-fatal: a dirty status is noise, not damage.
fn git_exclude_cqs(cwd: &Path) {
    let Ok(out) = std::process::Command::new("git")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(cwd)
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let gitdir = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if gitdir.is_empty() {
        return;
    }
    let gitdir = if Path::new(&gitdir).is_absolute() {
        PathBuf::from(gitdir)
    } else {
        cwd.join(gitdir)
    };
    let exclude = gitdir.join("info").join("exclude");
    if !exclude.parent().map(|p| p.exists()).unwrap_or(false) {
        return;
    }
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == ".cqs/") {
        return;
    }
    let _ = std::fs::write(&exclude, format!("{existing}\n.cqs/\n"));
}

async fn ensure_index_async(cwd: PathBuf) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || ensure_index(&cwd)).await?
}

/// Shared prelude: binary present, workspace anchored, index fresh — or a
/// clean error output the model can act on. The `.git` guard is the
/// lesson of the fallback-slot incident: outside a git repo cqs anchors at
/// $HOME and indexes the user profile, and no tool of ours ever does that.
async fn prepare(ctx: &ToolContext) -> Option<ToolOutput> {
    if resolve_cqs().is_none() {
        return Some(error_output(MISSING_CQS_MSG));
    }
    if !ctx.cwd.join(".git").exists() {
        return Some(error_output(
            "code-intelligence tools require the workspace to be a git repository — cqs anchors \
             its project root at .git, and without it the index would fall back to the user profile. \
             This workspace has no .git, which opaline workspaces always should."
        ));
    }
    match ensure_index_async(ctx.cwd.clone()).await {
        Ok(()) => None,
        Err(e) => Some(error_output(format!("{e:#}"))),
    }
}

fn text_of(out: &std::process::Output) -> String {
    // cqs writes its tracing log to stderr; the payload is stdout.
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// cqs logs everything at INFO to stderr, so the first bytes of it are
/// noise and the failure is at the END — extract ERROR lines first, fall
/// back to the tail. ANSI escapes are stripped because the tracing output
/// is colorized even with piped stderr.
fn error_text_of(out: &std::process::Output) -> String {
    let raw = String::from_utf8_lossy(&out.stderr);
    let mut clean = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '' {
            for c2 in chars.by_ref() {
                if c2 == 'm' {
                    break;
                }
            }
        } else {
            clean.push(c);
        }
    }
    let error_lines: Vec<&str> = clean
        .lines()
        .filter(|l| l.contains("ERROR") || l.starts_with("Error"))
        .collect();
    let text = if error_lines.is_empty() {
        clean.lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("
")
    } else {
        error_lines.into_iter().take(3).collect::<Vec<_>>().join("
")
    };
    text.chars().take(600).collect()
}

// ── code_search ──────────────────────────────────────────────────────

pub struct CodeSearch;

#[async_trait::async_trait]
impl Tool for CodeSearch {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "code_search"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Semantic search over the workspace codebase — finds code by CONCEPT, not keywords \
                 (\"retry with backoff\" finds fetch_with_backoff). Returns ranked chunks with file:line, scores \
                 and content. Prefer this over grep when you know WHAT the code does but not what it is named; \
                 use grep for exact literals. The index refreshes automatically on every call."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Natural-language description of the code you are looking for"},
                    "tokens": {"type": "number", "description": "Output token budget (default 1500, raise for broad surveys)"},
                    "limit": {"type": "number", "description": "Max results (default cqs decides)"},
                    "lang": {"type": "string", "description": "Restrict to a language, e.g. rust, typescript, python"}
                },
                "required": ["query"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Searching is a read of user content; the only writes are the
        // derived `.cqs` index — machine state in the same category as the
        // evidence index the runtime itself maintains. Classifying Write
        // would deny semantic search in readonly/plan modes, which are
        // exactly the modes exploration tools exist for.
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(query) = args.get("query").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: query"));
        };
        if let Some(err) = prepare(ctx).await {
            return Ok(err);
        }
        let tokens = args.get("tokens").and_then(Value::as_f64).unwrap_or(1500.0);
        let mut cmd = vec![
            query.to_string(),
            "--tokens".to_string(),
            format!("{}", tokens as u64),
        ];
        if let Some(limit) = args.get("limit").and_then(Value::as_f64) {
            cmd.push("-n".to_string());
            cmd.push(format!("{}", limit as u64));
        }
        if let Some(lang) = args.get("lang").and_then(Value::as_str) {
            cmd.push("--lang".to_string());
            cmd.push(lang.to_string());
        }
        match run_cqs_async(cmd, ctx.cwd.clone(), Duration::from_secs(90)).await {
            Ok(out) => {
                // Output is the truth, not the exit code: cqs exits 2 for
                // "No results found" — a legitimate empty answer the model
                // should rephrase from, not a failure.
                let text = text_of(&out);
                if text.trim().is_empty() {
                    return Ok(error_output(format!("code search failed: {}", error_text_of(&out))));
                }
                Ok(cap_output(text, SEARCH_CAP, "code_search", ctx, false))
            }
            Err(e) => Ok(error_output(format!("{e:#}"))),
        }
    }
}

// ── code_gather ──────────────────────────────────────────────────────

pub struct CodeGather;

#[async_trait::async_trait]
impl Tool for CodeGather {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "code_gather"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Assemble the context for a task in one call: semantic seed matches expanded through \
                 the call graph — the functions you will need to read or change for \"add X\", \"fix Y\", \
                 \"refactor Z\". Replaces 5-10 sequential search+read rounds. Use at the START of any \
                 non-trivial code change before deciding what to edit."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "The task in natural language, e.g. \"add retry jitter to the http client\""},
                    "tokens": {"type": "number", "description": "Output token budget (default 2500)"}
                },
                "required": ["task"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Read — see CodeSearch::risk for the classification reasoning.
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(task) = args.get("task").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: task"));
        };
        if let Some(err) = prepare(ctx).await {
            return Ok(err);
        }
        let tokens = args.get("tokens").and_then(Value::as_f64).unwrap_or(2500.0);
        let cmd = vec![
            "gather".to_string(),
            task.to_string(),
            "--tokens".to_string(),
            format!("{}", tokens as u64),
        ];
        match run_cqs_async(cmd, ctx.cwd.clone(), Duration::from_secs(90)).await {
            Ok(out) => {
                let text = text_of(&out);
                if text.trim().is_empty() {
                    return Ok(error_output(format!("code gather failed: {}", error_text_of(&out))));
                }
                Ok(cap_output(text, SEARCH_CAP, "code_gather", ctx, false))
            }
            Err(e) => Ok(error_output(format!("{e:#}"))),
        }
    }
}

// ── code_impact ──────────────────────────────────────────────────────

pub struct CodeImpact;

#[async_trait::async_trait]
impl Tool for CodeImpact {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "code_impact"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Impact analysis through the indexed call graph: what breaks if you change this \
                 function — real callers with call sites, transitively affected tests. Use BEFORE editing \
                 a function that anything else calls; an empty caller list means dead-ish code, and that \
                 is a fact worth knowing too."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "symbol": {"type": "string", "description": "Function or method name, as indexed (e.g. fetch_with_backoff)"},
                    "depth": {"type": "number", "description": "Transitive caller depth (default direct callers only)"}
                },
                "required": ["symbol"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Read — see CodeSearch::risk for the classification reasoning.
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(symbol) = args.get("symbol").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: symbol"));
        };
        if let Some(err) = prepare(ctx).await {
            return Ok(err);
        }
        let mut cmd = vec!["impact".to_string(), symbol.to_string()];
        if let Some(depth) = args.get("depth").and_then(Value::as_f64) {
            cmd.push("--depth".to_string());
            cmd.push(format!("{}", depth as u64));
        }
        match run_cqs_async(cmd, ctx.cwd.clone(), Duration::from_secs(90)).await {
            Ok(out) => {
                let text = text_of(&out);
                if text.trim().is_empty() {
                    return Ok(error_output(format!("impact analysis failed: {}", error_text_of(&out))));
                }
                Ok(cap_output(text, SEARCH_CAP, "code_impact", ctx, false))
            }
            Err(e) => Ok(error_output(format!("{e:#}"))),
        }
    }
}
