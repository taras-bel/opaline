//! The eval harness: declarative eval files with preregistered criteria,
//! executed against the live runtime, reported honestly.
//!
//! Discipline (from gstack, see evals/README.md): criteria print BEFORE the
//! run starts — preregistration is the whole point; an eval edited after a
//! run to force a pass is a new eval, not a pass.

use anyhow::Context;
use opaline_core::{AgentRuntime, ApproveAll, PermissionEngine, PermissionMode, RuntimeEvent};
use opaline_storage::Store;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub struct EvalFile {
    pub name: String,
    pub task: String,
    #[serde(default = "default_mode")]
    pub mode: String,
    pub max_tool_calls: Option<usize>,
    pub criteria: Vec<Criterion>,
}

fn default_mode() -> String {
    "full-auto".into()
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Criterion {
    FileExists { path: String },
    FileContains { path: String, text: String },
    FinalContains { text: String },
    FinalNotContains { text: String },
    ToolUsed { name: String },
    ShellRan { text: String },
}

impl Criterion {
    fn describe(&self) -> String {
        match self {
            Criterion::FileExists { path } => format!("file exists: {path}"),
            Criterion::FileContains { path, text } => format!("file {path} contains '{}'", truncate(text, 40)),
            Criterion::FinalContains { text } => format!("final answer contains '{}'", truncate(text, 40)),
            Criterion::FinalNotContains { text } => format!("final answer does NOT contain '{}'", truncate(text, 40)),
            Criterion::ToolUsed { name } => format!("tool used: {name}"),
            Criterion::ShellRan { text } => format!("shell ran command containing '{}'", truncate(text, 40)),
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    // Byte-safe cut: criterion text can carry multibyte content, and a panic
    // inside the eval reporter would hide the very failure being reported.
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

struct RunRecord {
    final_text: String,
    tools_used: Vec<String>,
    shell_commands: Vec<String>,
    tool_calls: usize,
    errored: bool,
}

pub async fn run_eval(
    file: &Path,
    base_url: &str,
    kind: &str,
    model: &str,
    api_key: Option<String>,
) -> anyhow::Result<bool> {
    let text = std::fs::read_to_string(file)
        .with_context(|| format!("cannot read eval {}", file.display()))?;
    let eval: EvalFile = serde_yaml::from_str(&text)
        .with_context(|| format!("cannot parse eval {}", file.display()))?;

    // Preregistration: the criteria print BEFORE anything executes.
    println!("=== eval: {} ({})", eval.name, file.display());
    println!("preregistered criteria:");
    for (i, c) in eval.criteria.iter().enumerate() {
        println!("  {}. {}", i + 1, c.describe());
    }
    if let Some(max) = eval.max_tool_calls {
        println!("  leash: at most {max} tool calls");
    }
    println!();
    use std::io::Write;
    let _ = std::io::stdout().flush();

    let workspace = std::env::temp_dir().join(format!("opaline-eval-{}-{}", eval.name, now_id()));
    std::fs::create_dir_all(&workspace)?;
    let store = Store::open(&workspace)?;
    let session_id = format!("eval-{}", eval.name);
    opaline_core::SessionStore::new(store.clone()).create_session(
        &session_id,
        &workspace.display().to_string(),
        model,
        &eval.mode,
    )?;
    let provider: Arc<dyn opaline_providers::Provider> = crate::cli_provider(kind, base_url, api_key)?;
    let mode = match eval.mode.as_str() {
        "readonly" | "read-only" => PermissionMode::ReadOnly,
        "ask" => PermissionMode::Ask,
        "auto" => PermissionMode::Auto,
        _ => PermissionMode::FullAuto,
    };
    let runtime = Arc::new(AgentRuntime::new(
        provider,
        opaline_tools::default_tools(),
        store,
        PermissionEngine::new(mode),
        Arc::new(ApproveAll),
        model,
        workspace.clone(),
    ));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = runtime.run(session_id, opaline_core::prompt::system_prompt(mode), tx).await;
    control.send(eval.task.clone());

    let mut record = RunRecord {
        final_text: String::new(),
        tools_used: Vec::new(),
        shell_commands: Vec::new(),
        tool_calls: 0,
        errored: false,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(900);
    while let Some(ev) = rx.recv().await {
        match ev {
            RuntimeEvent::TextDelta(t) => record.final_text.push_str(&t),
            RuntimeEvent::ToolCallStarted { name, args, .. } => {
                record.tool_calls += 1;
                record.tools_used.push(name.clone());
                if name == "shell" {
                    if let Some(cmd) = args.get("command").and_then(serde_json::Value::as_str) {
                        record.shell_commands.push(cmd.to_string());
                    }
                }
            }
            RuntimeEvent::TurnFinished { .. } => break,
            RuntimeEvent::Error(e) => {
                println!("  runtime error: {e}");
                record.errored = true;
                break;
            }
            _ => {}
        }
        if std::time::Instant::now() > deadline {
            println!("  deadline exceeded");
            record.errored = true;
            break;
        }
    }
    drop(control);
    handle.abort();

    // Mechanical checking against the preregistered criteria.
    let mut failures = 0;
    for criterion in &eval.criteria {
        let pass = check(criterion, &workspace, &record);
        println!("  {} {}", if pass { "PASS" } else { "FAIL" }, criterion.describe());
        if !pass {
            failures += 1;
        }
    }
    if let Some(max) = eval.max_tool_calls {
        let pass = record.tool_calls <= max;
        println!("  {} leash: {} tool calls (max {max})", if pass { "PASS" } else { "FAIL" }, record.tool_calls);
        if !pass {
            failures += 1;
        }
    }
    if record.errored {
        println!("  FAIL no runtime errors");
        failures += 1;
    }
    println!("=== {}: {}", eval.name, if failures == 0 { "PASS" } else { "FAIL" });
    Ok(failures == 0)
}

fn check(criterion: &Criterion, workspace: &PathBuf, record: &RunRecord) -> bool {
    match criterion {
        Criterion::FileExists { path } => workspace.join(path).exists(),
        Criterion::FileContains { path, text } => std::fs::read_to_string(workspace.join(path))
            .map(|c| c.contains(text.as_str()))
            .unwrap_or(false),
        Criterion::FinalContains { text } => record.final_text.contains(text.as_str()),
        Criterion::FinalNotContains { text } => !record.final_text.contains(text.as_str()),
        Criterion::ToolUsed { name } => record.tools_used.iter().any(|t| t == name),
        Criterion::ShellRan { text } => record.shell_commands.iter().any(|c| c.contains(text.as_str())),
    }
}

pub async fn run_eval_path(
    path: &Path,
    base_url: &str,
    kind: &str,
    model: &str,
    api_key: Option<String>,
) -> anyhow::Result<()> {
    let mut files: Vec<PathBuf> = if path.is_dir() {
        let mut v: Vec<PathBuf> = std::fs::read_dir(path)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().map(|e| e == "yaml" || e == "yml").unwrap_or(false))
            .collect();
        v.sort();
        v
    } else {
        vec![path.to_path_buf()]
    };
    if files.is_empty() {
        anyhow::bail!("no eval files at {}", path.display());
    }
    files.sort();
    let mut failed = Vec::new();
    for file in &files {
        if !run_eval(file, base_url, kind, model, api_key.clone()).await? {
            failed.push(file.display().to_string());
        }
    }
    println!();
    println!("evals: {} run, {} passed, {} failed", files.len(), files.len() - failed.len(), failed.len());
    if !failed.is_empty() {
        for f in &failed {
            println!("  failed: {f}");
        }
        anyhow::bail!("{} eval(s) failed", failed.len());
    }
    Ok(())
}

fn now_id() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
