//! The mentor — a second brain in the same session.
//!
//! The shape of the idea: the executor is a small local model (tensorhive,
//! llama.cpp — free, fast, weak). Left alone it loses the thread of hard
//! tasks; a big model left alone spends premium tokens on grunt work it
//! never needed to read. The hybrid: the executor drives tools and owns
//! the loop, and a mentor — a big model behind any configured provider,
//! or a locally installed agent CLI (claude/codex/opencode/gemini) riding
//! its own subscription, no API key — answers when consulted. The small
//! model buys exactly as much intelligence as the task needs.
//!
//! Design decisions, each with its reason:
//!
//! - **Consultation is a tool, not a loop topology.** The executor decides
//!   when it is out of its depth — the hybrid mode. A mentor who commands
//!   every step pays a big-model round trip per action; a mentor who never
//!   speaks is a decoration. `consult_mentor` plus the error-streak nudge
//!   covers both ends: the tool is always there, and the meter reminds
//!   the executor it exists exactly when ignorance is measurable.
//! - **The brief is model-authored.** The mentor never sees the executor's
//!   transcript — the same firewall logic as subagents. Whatever the
//!   executor writes in `question`+`context` is all the mentor knows, so
//!   the prompt teaches writing self-contained briefs. This is also what
//!   makes CLI mentors viable: their subscription context is not spent
//!   re-reading a transcript on every consult.
//! - **CLI mentors are headless one-shot processes.** `claude -p`,
//!   `codex exec`, `opencode run`, `gemini -p` — detected on PATH, no
//!   configuration beyond presence. Their auth is whatever the user
//!   already signed into, which is the entire point of supporting them.

use opaline_providers::{CompletionRequest, Message, Provider, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

pub const CONSULT_TOOL_NAME: &str = "consult_mentor";

/// What the mentor is told about itself. Senior in spirit, terse in
/// output — the executor reads this answer into its own context, so every
/// wasted word is paid for twice.
const MENTOR_SYSTEM: &str = "You are the MENTOR of a junior AI agent that executes a task with real tools (files, shell, browser). \
It consults you when stuck or uncertain. You cannot execute anything yourself — your only leverage is the quality of your guidance. \
Rules: \
1. Give concrete, actionable instructions — exact commands, exact file contents, exact next steps — not platitudes. \
2. If the brief is missing information that changes the answer, say precisely what to check and how (one shell command, one file read). \
3. If the junior's approach is wrong, say so first and propose the correct one. \
4. Be terse. The answer is read into a small context window.";

/// The tool-facing prompt section, appended to the executor's system
/// prompt when a mentor is configured. Teaches both WHEN to consult and
/// HOW to write the brief — an under-specified brief wastes the consult.
pub fn mentor_prompt_section(label: &str) -> String {
    format!(
        "\n\n## Mentor available: {label}\n\
        You have a mentor — a stronger model you can consult with the `{CONSULT_TOOL_NAME} tool. \
        Use it when: you are unsure which approach to take, you hit repeated errors you cannot explain, \
        the task requires knowledge you do not have, or you are about to give up. \
        Do NOT consult it for things you can verify yourself faster (read the file, run the command first). \
        The mentor sees NOTHING of this conversation: write a self-contained brief — the task, what you tried, \
        exact error output, relevant file paths and snippets. A vague question wastes the consult."
    )
}

/// What backs a mentor. Providers need no extra auth; CLI bridges ride
/// the user's existing subscription sign-in of the installed tool.
pub enum MentorBackend {
    Provider { provider: Arc<dyn Provider>, model: String },
    Cli(CliMentor),
}

pub struct Mentor {
    pub backend: MentorBackend,
    /// Human label for the UI and transcript notes: "kimi/kimi-k3", "claude (cli)".
    pub label: String,
}

impl Mentor {
    /// One consultation: question + context in, guidance out. Errors are
    /// honest strings — a failed consult is information the executor
    /// deserves to see, not a silent empty answer.
    pub async fn consult(&self, question: &str, context: &str) -> Result<String, String> {
        let brief = if context.trim().is_empty() {
            question.to_string()
        } else {
            format!("{question}\n\n--- context ---\n{context}")
        };
        match &self.backend {
            MentorBackend::Provider { provider, model } => consult_provider(provider, model, &brief).await,
            MentorBackend::Cli(cli) => consult_cli(cli, &brief).await,
        }
    }
}

async fn consult_provider(
    provider: &Arc<dyn Provider>,
    model: &str,
    brief: &str,
) -> Result<String, String> {
    use futures::StreamExt;
    let req = CompletionRequest {
        model: model.to_string(),
        system: Some(MENTOR_SYSTEM.into()),
        messages: vec![Message::user(brief)],
        tools: vec![],
        effort: None,
        // No max_tokens cap: reasoning mentors spend most of the budget
        // thinking before a single content token exists — a capped consult
        // comes back EMPTY with a perfectly successful status, the exact
        // trap the vision probes hit. The provider default is the only
        // honest budget. Same logic for temperature: Kimi pins it to 1
        // and a hardcoded value is a wire-level 400.
        max_tokens: None,
        temperature: None,
    };
    let mut stream = provider
        .stream_completion(req)
        .await
        .map_err(|e| format!("mentor completion failed to start: {e:#}"))?;
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        match ev {
            ProviderEvent::TextDelta(d) => text.push_str(&d),
            ProviderEvent::Error { message, .. } => return Err(format!("mentor stream error: {message}")),
            _ => {}
        }
    }
    if text.trim().is_empty() {
        return Err("mentor returned an empty answer".into());
    }
    Ok(text)
}

/// A detected locally-installed agent CLI usable as mentor. Invocation
/// templates are the verified headless modes of each tool; where stdin is
/// supported it is preferred because mentor briefs outgrow command-line
/// length limits fast. The literal `{prompt}` inside `args` marks where
/// the brief goes — trailing-append and stdin are the fallbacks.
#[derive(Debug, Clone)]
pub struct CliMentor {
    /// Stable slug: "claude", "codex", "opencode", "qwen", "zcode".
    pub id: String,
    pub label: String,
    /// Resolved executable path (possibly a .cmd shim on Windows).
    pub program: PathBuf,
    /// Leading args; one element may be the `{prompt}` placeholder.
    pub args: Vec<String>,
    /// Extra environment the tool needs headless (zcode's electron-as-node
    /// dance is the reason this field exists).
    pub env: Vec<(String, String)>,
    /// Prompt on stdin when no `{prompt}` placeholder exists in args.
    pub stdin_prompt: bool,
}

/// PATH-scan candidates: (binary names, id, args template, stdin_prompt).
/// Every template is the documented headless mode of its tool (researched
/// against vendor docs, 2026-12 — CLI surfaces drift, `--help` is the
/// authority). Multiple binaries per id: first hit wins (kiro-cli ships
/// a `q` shim after the Amazon Q rebrand). `{prompt}` inside args marks
/// where the brief lands; otherwise it is a trailing argument or stdin.
/// Advisory-safety notes: cursor's print mode denies writes without
/// --force, droid exec is read-only by default, codex exec sandboxes
/// read-only — those three are structurally safe mentors; the rest rely
/// on the advisory preamble below.
const CLI_PATH_CANDIDATES: &[(&[&str], &str, &[&str], bool)] = &[
    (&["claude"], "claude", &["-p"], true),
    (&["codex"], "codex", &["exec"], false),
    (&["opencode"], "opencode", &["run"], false),
    (&["qwen"], "qwen", &[], false),
    (&["gemini"], "gemini", &["-p", "{prompt}"], false),
    // cursor-agent — `agent` is documented as an alias but far too
    // collision-prone a binary name to claim on PATH.
    (&["cursor-agent"], "cursor", &["-p"], false),
    (&["copilot"], "copilot", &["-s", "-p", "{prompt}"], false),
    (&["auggie"], "auggie", &["--print"], false),
    (&["droid"], "droid", &["exec"], false),
    (&["kiro-cli", "q"], "kiro", &["chat", "--no-interactive"], false),
    (&["grok"], "grok", &["-p", "{prompt}"], false),
    // --quiet = print + text + final-message-only: the mentor's answer
    // without the tool-noise. Print mode auto-approves everything in
    // kimi — the advisory preamble is load-bearing here.
    (&["kimi"], "kimi", &["--quiet", "-p", "{prompt}"], false),
    (&["kilo"], "kilo", &["run", "--auto"], false),
    (&["goose"], "goose", &["run", "--no-session", "-t", "{prompt}"], false),
    (&["aider"], "aider", &["--message", "{prompt}", "--yes-always", "--no-auto-commits", "--no-stream", "--no-pretty"], false),
    (&["crush"], "crush", &["run"], false),
    // print mode fails in untrusted directories without the trust bypass;
    // a mentor consult never touches the workspace anyway.
    (&["devin"], "devin", &["-p", "{prompt}", "--respect-workspace-trust", "false"], false),
];

/// CLI mentors cannot receive a system prompt — the invocation surface is
/// one prompt string. The advisory contract therefore rides the brief
/// itself: answer, don't act. For CLIs whose print mode auto-approves
/// tools (kimi explicitly, others silently) this is the ONLY barrier —
/// thin, honestly documented, and better than a mutating mentor.
const CLI_ADVISORY_PREAMBLE: &str = "You are being consulted as a MENTOR by a junior AI agent working in a different program. \
Answer the question directly and concisely — concrete instructions, exact commands, exact code. \
Do NOT modify any files, do NOT run mutating commands, do NOT explore the workspace: everything needed is in this brief. \
Your entire output is read as advice, verbatim.\n\n";

/// Scan PATH for agent CLIs, plus the fixed-location installs that never
/// land on PATH (ZCode). Each hit becomes a mentor option with no
/// configuration at all — presence is the configuration.
pub fn detect_cli_mentors() -> Vec<CliMentor> {
    let path = std::env::var("PATH").unwrap_or_default();
    let mut found = detect_cli_mentors_in(&path);
    if let Some(z) = detect_zcode() {
        found.push(z);
    }
    found
}

/// Testable core of detection: PATH string in, mentors out.
pub fn detect_cli_mentors_in(path_var: &str) -> Vec<CliMentor> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let exts: Vec<&str> = if cfg!(windows) { vec![".exe", ".cmd", ".bat", ""] } else { vec![""] };
    let mut found = Vec::new();
    for (bins, id, args, stdin_prompt) in CLI_PATH_CANDIDATES {
        'next_cli: for bin in *bins {
            for dir in path_var.split(sep).filter(|d| !d.is_empty()) {
                for ext in &exts {
                    let candidate = PathBuf::from(dir).join(format!("{bin}{ext}"));
                    if candidate.is_file() {
                        found.push(CliMentor {
                            id: id.to_string(),
                            label: format!("{id} (cli)"),
                            program: candidate,
                            args: args.iter().map(|a| a.to_string()).collect(),
                            env: Vec::new(),
                            stdin_prompt: *stdin_prompt,
                        });
                        break 'next_cli;
                    }
                }
            }
        }
    }
    found
}

/// ZCode (z.ai's agent, a Zed fork) — never on PATH, and its CLI is the
/// Electron binary itself re-running as node (`ELECTRON_RUN_AS_NODE=1`)
/// against the bundled zcode.cjs. Verified live on this machine: the
/// builtin provider config is required and lives in the versioned runtime
/// cache; without the env var the CLI aborts before any inference.
/// `--mode plan` keeps the consultation advisory — no autonomous edits.
#[cfg(windows)]
fn detect_zcode() -> Option<CliMentor> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let root = PathBuf::from(local).join("Programs").join("ZCode");
    let exe = root.join("ZCode.exe");
    let cjs = root.join("resources").join("glm").join("zcode.cjs");
    if !exe.is_file() || !cjs.is_file() {
        return None;
    }
    let mut env = vec![
        ("ELECTRON_RUN_AS_NODE".to_string(), "1".to_string()),
    ];
    if let Some(cfg) = zcode_builtin_config() {
        env.push(("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE".to_string(), cfg.to_string_lossy().to_string()));
    }
    Some(CliMentor {
        id: "zcode".to_string(),
        label: "zcode/z.ai".to_string(),
        program: exe,
        args: vec![
            cjs.to_string_lossy().to_string(),
            "-p".to_string(),
            "{prompt}".to_string(),
            "--mode".to_string(),
            "plan".to_string(),
            "--no-color".to_string(),
        ],
        env,
        stdin_prompt: false,
    })
}

#[cfg(not(windows))]
fn detect_zcode() -> Option<CliMentor> {
    None
}

/// Newest cached builtin provider config: `<home>/.zcode/v2/runtime/
/// provider/<platform>/<version>/endpoint-<hash>/zcode-builtin.json`,
/// highest version wins — the cache accumulates one dir per app update.
#[cfg(windows)]
fn zcode_builtin_config() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let versions = PathBuf::from(home)
        .join(".zcode").join("v2").join("runtime").join("provider").join("windows-x86_64");
    let mut best: Option<(String, PathBuf)> = None;
    for entry in std::fs::read_dir(versions).ok()?.flatten() {
        let ver = entry.file_name().to_string_lossy().to_string();
        if ver.contains("dev") {
            continue;
        }
        let Ok(endpoints) = std::fs::read_dir(entry.path()) else { continue };
        for ep in endpoints.flatten() {
            let cfg = ep.path().join("zcode-builtin.json");
            if cfg.is_file() && best.as_ref().map(|(v, _)| ver.as_str() > v.as_str()).unwrap_or(true) {
                best = Some((ver.clone(), cfg));
            }
        }
    }
    best.map(|(_, p)| p)
}

async fn consult_cli(cli: &CliMentor, brief: &str) -> Result<String, String> {
    use tokio::io::AsyncWriteExt;
    // The brief carries the advisory contract because a print-mode CLI
    // has no system-prompt surface — see CLI_ADVISORY_PREAMBLE.
    let full = format!("{CLI_ADVISORY_PREAMBLE}{brief}");
    // Argument-passed briefs are flattened to one line: cmd.exe (which
    // every npm .cmd shim routes through) treats a raw newline as a
    // command separator EVEN inside quotes — a multiline brief silently
    // truncates at the first line break, and the remainder executes as
    // shell. Stdin carries bytes verbatim and needs no such care.
    // (cmd's 8191-char command-line ceiling is a real but acceptable
    // bound: briefs are taught to be terse, and a too-long brief fails
    // as one honest spawn error, not corruption.)
    let flat: String = full.split_whitespace().collect::<Vec<_>>().join(" ");
    // .cmd/.bat shims (npm installs on Windows) cannot be spawned directly —
    // they need the command interpreter.
    let is_script = cli
        .program
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "cmd" | "bat"))
        .unwrap_or(false);
    let mut cmd = if is_script {
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/c").arg(&cli.program);
        c
    } else {
        tokio::process::Command::new(&cli.program)
    };
    let uses_placeholder = cli.args.iter().any(|a| a.contains("{prompt}"));
    for arg in &cli.args {
        if arg.contains("{prompt}") {
            cmd.arg(arg.replace("{prompt}", &flat));
        } else {
            cmd.arg(arg);
        }
    }
    for (k, v) in &cli.env {
        cmd.env(k, v);
    }
    let stdin_prompt = cli.stdin_prompt && !uses_placeholder;
    if !stdin_prompt && !uses_placeholder {
        cmd.arg(&flat);
    }
    cmd.stdin(if stdin_prompt { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // Mentors must never inherit the executor's workspace as their own
        // project context — the consult is a question, not a delegation.
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("{}: spawn failed: {e}", cli.program.display()))?;
    if stdin_prompt {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(full.as_bytes()).await;
            drop(stdin); // EOF — print-mode CLIs start on stdin close
        }
    }
    // Ten minutes is generous for a print-mode answer; a hung CLI costs
    // one failed consult instead of a wedged turn.
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(600), child.wait_with_output()).await;
    match outcome {
        Err(_) => Err(format!("{} timed out after 10 minutes", cli.id)),
        Ok(Err(e)) => Err(format!("{}: wait failed: {e}", cli.id)),
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if out.status.success() && !stdout.is_empty() {
                Ok(stdout)
            } else {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let tail: String = stderr.chars().take(400).collect();
                Err(format!(
                    "{} exited with {} — {}",
                    cli.id,
                    out.status,
                    if tail.is_empty() { "no output".to_string() } else { tail }
                ))
            }
        }
    }
}

/// Assemble a mentor from the user's selection. `Off` and unresolvable
/// selections both yield None — a mentor that cannot be built is absent,
/// never a broken tool dangling in the toolset.
pub fn build_mentor(
    selection: &crate::config::MentorSelection,
    config: &crate::config::OpalineConfig,
) -> Option<Arc<Mentor>> {
    use crate::config::{MentorSelection, ProviderKind};
    match selection {
        MentorSelection::Off => None,
        MentorSelection::Provider { provider, model } => {
            let entry = config.provider(provider)?;
            let kind = match entry.kind {
                ProviderKind::OpenAiCompatible => "openai-compatible",
                ProviderKind::Anthropic => "anthropic",
                ProviderKind::Gemini => "gemini",
            };
            let p = opaline_providers::registry::build(kind, &entry.base_url, entry.api_key.as_deref())?;
            Some(Arc::new(Mentor {
                backend: MentorBackend::Provider { provider: p, model: model.clone() },
                label: format!("{provider}/{model}"),
            }))
        }
        MentorSelection::Cli { cli } => {
            let detected = detect_cli_mentors().into_iter().find(|c| &c.id == cli)?;
            Some(Arc::new(Mentor {
                label: detected.label.clone(),
                backend: MentorBackend::Cli(detected),
            }))
        }
    }
}

/// The executor-facing tool. Risk is Read: the consultation itself
/// mutates nothing — whatever the executor does with the advice is
/// independently adjudicated, same logic as the subagent delegation.
pub struct ConsultMentorTool {
    mentor: Arc<Mentor>,
}

impl ConsultMentorTool {
    pub fn new(mentor: Arc<Mentor>) -> Self {
        ConsultMentorTool { mentor }
    }
}

#[async_trait::async_trait]
impl Tool for ConsultMentorTool {
    fn name(&self) -> &'static str {
        CONSULT_TOOL_NAME
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: CONSULT_TOOL_NAME.into(),
            description: format!(
                "Consult your mentor ({}) — a stronger model. Use when stuck, unsure of approach, or lacking knowledge. \
                The mentor sees nothing of this conversation: make `question` a self-contained brief — the task, what you tried, \
                exact errors, relevant paths. Do not consult for things you can verify yourself faster.",
                self.mentor.label
            ),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "The self-contained question: task, what was tried, exact error output, what decision is needed"
                    },
                    "context": {
                        "type": "string",
                        "description": "Supporting material: relevant file snippets, command output, constraints — only what the answer needs"
                    }
                },
                "required": ["question"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(question) = args.get("question").and_then(Value::as_str) else {
            return Ok(opaline_tools::error_output("missing required argument: question"));
        };
        let context = args.get("context").and_then(Value::as_str).unwrap_or("");
        match self.mentor.consult(question, context).await {
            Ok(guidance) => {
                let footer = format!("\n\n---\n[mentor {} answered]", self.mentor.label);
                Ok(opaline_tools::framework::cap_output(
                    format!("{guidance}{footer}"),
                    8 * 1024,
                    CONSULT_TOOL_NAME,
                    ctx,
                    false,
                ))
            }
            Err(e) => Ok(opaline_tools::error_output(format!("mentor consult failed: {e}"))),
        }
    }
}
