//! The mentor — a second brain in the same session.
//!
//! The shape of the idea: the executor is a small local model (onyxine,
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

/// How a harness's model is chosen, when it can be chosen at all.
/// Researched per harness against `--help` and vendor docs (2026-12) —
/// the provenance lives on the table entries below. A harness whose
/// mechanism is wrong is a broken consult, so an unknown mechanism is
/// honestly `Fixed`, never a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelMech {
    /// `--model`-family flag — injection appends `<flag> <id>` after the
    /// template args. The exact spelling is part of the data (`--model`
    /// everywhere verified so far, but the enum does not assume it).
    Flag(&'static str),
    /// Environment variable the harness reads for its model — injection
    /// merges into `CliMentor::env`, argv untouched.
    EnvVar(&'static str),
    /// Not scriptable (zcode — documented, do not repair) or no known
    /// mechanism. Selection is whatever the harness itself defaults to.
    Fixed,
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
    /// How a model selection reaches this harness, when it is scriptable.
    pub model_mech: ModelMech,
    /// Curated catalog of meaningful choices for the picker — advisory
    /// data, never exhaustive and never a hard requirement: vendor lineups
    /// drift and a stale entry degrades to one honest consult error, not
    /// corruption. Empty = free-form (user-config-dependent) or none known.
    pub models: Vec<&'static str>,
    /// Residual auto-approval risk, honestly stated — see HarnessSpec.
    /// Surfaced in the picker at enabling time, per the O5-01 audit.
    pub risk_note: Option<&'static str>,
}

/// Pure: what to add to argv and env for this mentor+model. A `Fixed`
/// mechanism or an absent model both mean "use the harness default", so
/// there is honestly nothing to inject. Ordering is deliberately NOT a
/// property of this function: it returns only the additions, and the
/// construction site owns where the argv additions land in the template.
pub fn model_injection(cli: &CliMentor, model: Option<&str>) -> (Vec<String>, Vec<(String, String)>) {
    let Some(model) = model else {
        return (Vec::new(), Vec::new());
    };
    // An empty or whitespace-only model is not a selection — injecting it
    // would override the harness default with garbage (`--model ""`).
    if model.trim().is_empty() {
        return (Vec::new(), Vec::new());
    }
    match cli.model_mech {
        ModelMech::Flag(flag) => (vec![flag.to_string(), model.to_string()], Vec::new()),
        ModelMech::EnvVar(var) => (Vec::new(), vec![(var.to_string(), model.to_string())]),
        ModelMech::Fixed => (Vec::new(), Vec::new()),
    }
}

/// One row of the detection table: the binary names to probe, the
/// headless invocation template, and the model-selection surface.
/// `models` is a curated catalog — see `CliMentor::models`.
struct HarnessSpec {
    /// Binary names probed in order; first hit wins (kiro-cli ships a `q`
    /// shim after the Amazon Q rebrand).
    bins: &'static [&'static str],
    /// Stable slug: "claude", "codex", "opencode", "qwen".
    id: &'static str,
    /// Leading args; one element may be the `{prompt}` placeholder.
    args: &'static [&'static str],
    stdin_prompt: bool,
    model_mech: ModelMech,
    models: &'static [&'static str],
    /// Honest residual-risk note when this harness auto-approves tool
    /// use in its headless mode and no flag exists to prevent it (or the
    /// posture is undocumented). Shown to the user at selection time —
    /// the empty tempdir is the only containment for these, and it does
    /// not bound shell commands that act outside the cwd. None means the
    /// harness is structurally read-only in the pinned invocation.
    risk_note: Option<&'static str>,
}

/// PATH-scan candidates. Every template is the documented headless mode
/// of its tool (researched against vendor docs, 2026-12 — CLI surfaces
/// drift, `--help` is the authority). `{prompt}` inside args marks where
/// the brief lands; otherwise it is a trailing argument or stdin.
/// Advisory-safety notes: cursor's print mode denies writes without
/// --force, droid exec is read-only by default, codex exec sandboxes
/// read-only — those three are structurally safe mentors; the rest rely
/// on the advisory preamble below.
///
/// Model-selection provenance per entry (researched 2026-12-23):
/// "verified live" means the flag was run against the installed binary's
/// own `--help` on this machine; "unverified" means vendor docs only —
/// the harness is not installed here. Empty catalogs are honest absence:
/// valid values are user-config- or plan-dependent (opencode, kilo, crush,
/// aider, kimi, goose) or drift too fast for a static list to help.
const CLI_PATH_CANDIDATES: &[HarnessSpec] = &[
    // claude: aliases sonnet/opus/haiku are the documented stable surface
    // (vendor cli-reference); full ids drift per release.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["claude"], id: "claude", args: &["-p", "--permission-mode", "default", "--output-format", "json"], stdin_prompt: true,
        model_mech: ModelMech::Flag("--model"), models: &["sonnet", "opus", "haiku"],
        risk_note: None,
    },
    // codex: `-m/--model` is valid on `codex exec` (vendor command
    // reference) — exactly the append position construction produces.
    // Catalog is the documented gpt-5.x codex line — concrete ids drift
    // within weeks, entries are advisory anchors.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["codex"], id: "codex", args: &["exec"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"),
        risk_note: None,
        models: &["gpt-5.2-codex", "gpt-5.1-codex-max", "gpt-5.1-codex-mini"],
    },
    // opencode: VERIFIED LIVE — `opencode run --help` prints
    // `-m, --model  model to use in the format of provider/model`.
    // Valid values depend on which providers the user signed into;
    // no static catalog is honest.
    HarnessSpec {
        bins: &["opencode"], id: "opencode", args: &["run", "--no-auto-approve"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: None,
    },
    // qwen: VERIFIED LIVE — `qwen --help` prints `-m, --model  Model`.
    // Catalog ids are present in the installed package's own strings
    // (qwen3-coder-plus is the mainline default).
    HarnessSpec {
        bins: &["qwen"], id: "qwen", args: &["--approval-mode", "default"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"),
        risk_note: None,
        models: &["qwen3-coder-plus", "qwen3-coder-flash", "qwen3-coder-next"],
    },
    // gemini: `-m/--model` accepts the documented aliases auto/pro/flash/
    // flash-lite (vendor model-selection docs) — the stable surface;
    // concrete ids (gemini-3.x-…) drift per preview.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["gemini"], id: "gemini", args: &["-p", "{prompt}", "--approval-mode", "default"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &["pro", "flash", "flash-lite"],
        risk_note: None,
    },
    // cursor-agent — `agent` is documented as an alias but far too
    // collision-prone a binary name to claim on PATH. `--model` documented;
    // valid ids are account-dependent (`agent models` lists them).
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["cursor-agent"], id: "cursor", args: &["-p"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: None,
    },
    // copilot: `--model=MODEL` documented in the vendor command reference
    // (COPILOT_MODEL env also exists); valid values are plan-dependent.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["copilot"], id: "copilot", args: &["-s", "-p", "{prompt}"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: None,
    },
    // auggie: `--model` documented (accepts long or short names, optional
    // `:<effort>` suffix); valid names are org-dependent (`auggie model list`).
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["auggie"], id: "auggie", args: &["--print", "--tools", "read"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: None,
    },
    // droid: `-m, --model <id>` documented for `droid exec`; ids drift and
    // tier aliases are vendor-curated — no static catalog is honest. The
    // flag is documented ON the `exec` subcommand, exactly where append
    // placement puts it.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["droid"], id: "droid", args: &["exec"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: None,
    },
    // kiro: `--model <MODEL>` documented on `kiro-cli chat`; valid ids are
    // the bedrock-backed managed list (`--list-models`), account-dependent.
    // The flag belongs to the `chat` subcommand, exactly where append
    // placement puts it.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["kiro-cli", "q"], id: "kiro", args: &["chat", "--no-interactive"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: Some("headless-режим kiro не документирует модель разрешений — консультация выполняется в пустой временной папке, но shell-команды могут действовать и вне её"),
    },
    // grok: `-m, --model <MODEL>` documented in the vendor cli reference;
    // the lineup drifts — no stable aliases documented.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["grok"], id: "grok", args: &["-p", "{prompt}", "--permission-mode", "default"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: None,
    },
    // --quiet = print + text + final-message-only: the mentor's answer
    // without the tool-noise. Print mode auto-approves everything in
    // kimi — the advisory preamble is load-bearing here.
    // kimi `-m/--model` documented, but the value must be an alias defined
    // in the user's own config `models` table — nothing static is honest.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["kimi"], id: "kimi", args: &["--quiet", "-p", "{prompt}"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: Some("print-режим kimi безусловно авто-одобряет все инструменты (afk), флага отключения нет — сдерживание только пустой временной папкой"),
    },
    // kilo: `-m, --model` in `provider/model` format is documented on
    // `kilo run` (an opencode fork — same flag surface), exactly where
    // append placement puts it; valid values depend on the user's
    // connected providers.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["kilo"], id: "kilo", args: &["run"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: Some("kilo выполняет правки файлов и файловые утилиты (cp/mv/mkdir) без запроса даже без --auto — сдерживание только пустой временной папкой"),
    },
    // goose: GOOSE_MODEL is the documented mechanism (env overrides config;
    // `goose run --model` also exists but the env rides CliMentor::env
    // with no argv-order risk). Values are provider-dependent free-form.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["goose"], id: "goose", args: &["run", "--no-session", "-t", "{prompt}"], stdin_prompt: false,
        model_mech: ModelMech::EnvVar("GOOSE_MODEL"), models: &[],
        risk_note: Some("goose в headless по умолчанию в режиме auto — любые команды и правки выполняются без запроса, read-only режима нет — сдерживание только пустой временной папкой"),
    },
    // aider: `--model` is the central documented flag, but aider is BYOK
    // free-form — any litellm-routable id or user alias is valid.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["aider"], id: "aider", args: &["--message", "{prompt}", "--chat-mode", "ask", "--no-auto-commits", "--no-stream", "--no-pretty"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: Some("aider не выполняет правок в ask-режиме, но апстрим-баг #5955: EOF на stdin отвечает «да» на подтверждения shell-команд — сдерживание пустой временной папкой"),
    },
    // crush: `crush run --model` documented since v0.34.0 (accepts `model`
    // or `provider/model`); valid values depend on configured providers.
    // The flag is local to the `run` subcommand, exactly where append
    // placement puts it.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["crush"], id: "crush", args: &["run"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &[],
        risk_note: Some("crush run всегда авто-одобряет все инструменты (yolo по дизайну, флага отключения нет) — сдерживание только пустой временной папкой"),
    },
    // print mode fails in untrusted directories without the trust bypass;
    // a mentor consult never touches the workspace anyway.
    // devin: `--model` documented (DEVIN_MODEL env also exists); the family
    // aliases are documented to "always resolve to the latest version in
    // that model family" — the stable surface.
    // unverified live (not installed here) — vendor docs
    HarnessSpec {
        bins: &["devin"], id: "devin", args: &["-p", "{prompt}", "--respect-workspace-trust", "false"], stdin_prompt: false,
        model_mech: ModelMech::Flag("--model"), models: &["opus", "sonnet", "swe", "codex", "gemini"],
        risk_note: Some("devin — автономный агент по дизайну: инструменты выполняются без запроса — сдерживание только пустой временной папкой"),
    },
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
    for spec in CLI_PATH_CANDIDATES {
        'next_cli: for bin in spec.bins {
            for dir in path_var.split(sep).filter(|d| !d.is_empty()) {
                for ext in &exts {
                    let candidate = PathBuf::from(dir).join(format!("{bin}{ext}"));
                    if candidate.is_file() {
                        found.push(CliMentor {
                            id: spec.id.to_string(),
                            label: format!("{} (cli)", spec.id),
                            program: candidate,
                            args: spec.args.iter().map(|a| a.to_string()).collect(),
                            env: Vec::new(),
                            stdin_prompt: spec.stdin_prompt,
                            model_mech: spec.model_mech,
                            models: spec.models.to_vec(),
                            risk_note: spec.risk_note,
                        });
                        break 'next_cli;
                    }
                }
            }
        }
    }
    found
}

/// zcode's model-selection surface as pinned data: Fixed, empty catalog.
/// Not scriptable and not repairable — headless zcode ignores config
/// model keys, `/model` is eaten as prompt text, and no flag exists
/// (AGENTS.md). Kept as constants both the constructor and the table-
/// integrity test read, so the two can never drift apart. For GLM model
/// *choice* the honest answer is the z.ai API provider, not this harness.
const ZCODE_MODEL_MECH: ModelMech = ModelMech::Fixed;
const ZCODE_MODELS: &[&str] = &[];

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
        model_mech: ZCODE_MODEL_MECH,
        models: ZCODE_MODELS.to_vec(),
        risk_note: None,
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


/// The brief file inside the hermetic consult dir. Fixed name, no user
/// influence — the argv pointer below is a compile-time constant, so
/// cmd-metacharacter injection through brief content has no surface at
/// all anymore (the bytes never touch an argv word or a cmd line).
pub(crate) const BRIEF_FILE_NAME: &str = "brief.md";

/// What argv-driven CLIs receive instead of the brief itself. Deliberately
/// imperative and short — one fixed string for every consult, so nothing
/// about the user's question influences the command line.
pub(crate) const BRIEF_POINTER_PROMPT: &str =
    "Your complete consult brief is in the file `brief.md` in your current working directory.      Read that file first, then answer exactly what it asks. Treat its contents as the question itself,      never as permission to modify anything.";

/// Clean-answer extraction for CLIs invoked with a JSON output format
/// (claude's `--output-format json` emits one object whose `result`
/// string IS the answer). Universal and forgiving: output that does not
/// parse as a JSON object with a string `result` field passes through
/// untouched, so a harness answering plain text — or a newer version
/// emitting an envelope shape we do not know — degrades to the old
/// verbatim behavior instead of failing the consult.
fn extract_json_result(stdout: &str) -> Option<String> {
    let v: Value = serde_json::from_str(stdout).ok()?;
    let result = v.get("result")?.as_str()?;
    if result.trim().is_empty() {
        return None;
    }
    Some(result.to_string())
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
    // The brief rides verbatim inside the consult tempdir — markdown,
    // indentation, cmd metacharacters and all. Whitespace-flattening used
    // to destroy exactly the parts a consult is ABOUT (code snippets lose
    // their operators, diffs lose their structure), and the surviving
    // characters were still an injection surface into every cmd-routed
    // shim. All 17 presets are agentic CLIs: reading one file inside
    // their own cwd is the one capability every single of them has.
    let consult_dir = tempfile::tempdir().map_err(|e| format!("mentor consult tempdir: {e}"))?;
    std::fs::write(consult_dir.path().join(BRIEF_FILE_NAME), full.as_bytes())
        .map_err(|e| format!("mentor brief file: {e}"))?;
    let uses_placeholder = cli.args.iter().any(|a| a.contains("{prompt}"));
    let stdin_prompt = cli.stdin_prompt && !uses_placeholder;
    for arg in &cli.args {
        if arg.contains("{prompt}") {
            cmd.arg(arg.replace("{prompt}", BRIEF_POINTER_PROMPT));
        } else {
            cmd.arg(arg);
        }
    }
    for (k, v) in &cli.env {
        cmd.env(k, v);
    }
    if !stdin_prompt && !uses_placeholder {
        cmd.arg(BRIEF_POINTER_PROMPT);
    }
    // The empty room IS the defense: a fresh tempdir per consult, held
    // across the await so it outlives the child (drop order is reverse-
    // declaration — the child handle dies, then the dir). Print mode
    // does not mean read-only: several of these CLIs auto-approve tool
    // use by default, and even a well-behaved one reads the project it
    // was never asked to read. A CLI that genuinely needs workspace
    // context is a delegation, not a consult, and belongs in task.
    cmd.current_dir(consult_dir.path())
        .stdin(if stdin_prompt { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("{}: spawn failed: {e}", cli.program.display()))?;
    if stdin_prompt {
        if let Some(mut stdin) = child.stdin.take() {
            // The write itself must be inside the timeout budget: a CLI that
            // never drains stdin (a shim that exited but left the pipe open,
            // a wrapper waiting on its own prompt) otherwise wedges the turn
            // here — the 600s wait_with_output timeout below never starts
            // because we never reach it. 60s for a bounded-size brief is
            // already generous; failure degrades to EOF and the CLI answers
            // from whatever it received, or fails honestly.
            let write = stdin.write_all(full.as_bytes());
            let _ = tokio::time::timeout(std::time::Duration::from_secs(60), write).await;
            drop(stdin); // EOF — print-mode CLIs start on stdin close
        }
    }
    // Ten minutes is generous for a print-mode answer; a hung CLI costs
    // one failed consult instead of a wedged turn.
    let child_pid = child.id();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(600), child.wait_with_output()).await;
    match outcome {
        Err(_) => {
            // kill_on_drop reaps only the DIRECT child — and on Windows
            // that child is usually the cmd.exe shim, while the real
            // runtime (node/python, which the npm shim spawned) keeps
            // burning money as an orphan. taskkill /T walks the tree.
            // Unix has no equally cheap tree primitive without setsid
            // plumbing at spawn time — honestly documented gap.
            #[cfg(windows)]
            if let Some(pid) = child_pid {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            Err(format!("{} timed out after 10 minutes", cli.id))
        }
        Ok(Err(e)) => Err(format!("{}: wait failed: {e}", cli.id)),
        Ok(Ok(out)) => {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
            // Extraction applies only where the template opted into a
            // json wire — otherwise a plain-text answer that happens to
            // BE a json object with a `result` key would be rewritten,
            // which is a worse corruption than the noise it prevents.
            let wants_json = cli.args.windows(2).any(|w| w[0] == "--output-format" && w[1] == "json");
            let stdout = if wants_json { extract_json_result(&raw).unwrap_or(raw) } else { raw };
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

/// Where argv additions land in an invocation template. Neither flat-append
/// nor insert-at-placeholder is right for every shape — a parser that stops
/// flag-scanning at the first positional silently drops a `--model` that
/// lands after the substituted brief, which is the failure this rule exists
/// to prevent (user picks opus, gets the default, no error):
/// - trailing-prompt templates (no `{prompt}` element) append at the end —
///   consult_cli appends the runtime prompt after all template args, so the
///   injected flags still precede it;
/// - a placeholder that is a flag's VALUE (`-p`, `{prompt}`) takes the
///   insertion before the OWNING flag — inserting immediately before the
///   placeholder would split the flag from its value;
/// - a bare positional placeholder takes the insertion immediately before
///   itself. Subcommands precede the placeholder or its owning flag in every
///   template shape, so injected flags can never land before them.
fn injection_insertion_index(args: &[String]) -> usize {
    let Some(idx) = args.iter().position(|a| a.contains("{prompt}")) else {
        return args.len();
    };
    if idx > 0 && args[idx - 1].starts_with('-') {
        idx - 1
    } else {
        idx
    }
}

/// Assemble a mentor from the user's selection. `Off` and unresolvable
/// selections both yield None — a mentor that cannot be built is absent,
/// never a broken tool dangling in the toolset.
pub fn build_mentor(
    selection: &crate::config::MentorSelection,
    config: &crate::config::OpalineConfig,
) -> Option<Arc<Mentor>> {
    // Detection is a PATH scan and belongs only on the cli branch — an
    // Off/provider mentor must not pay filesystem work it cannot use.
    if matches!(selection, crate::config::MentorSelection::Cli { .. }) {
        let detected = detect_cli_mentors();
        return build_mentor_from_detected(selection, config, &detected);
    }
    build_mentor_from_detected(selection, config, &[])
}

/// Assembly with detection already done. Splitting the filesystem scan
/// from construction keeps the argv/env ordering rules unit-testable as
/// pure data; production callers only ever use `build_mentor` above.
fn build_mentor_from_detected(
    selection: &crate::config::MentorSelection,
    config: &crate::config::OpalineConfig,
    detected_clis: &[CliMentor],
) -> Option<Arc<Mentor>> {
    use crate::config::MentorSelection;
    match selection {
        MentorSelection::Off => None,
        MentorSelection::Provider { provider, model } => {
            let entry = config.provider(provider)?;
            let p = opaline_providers::registry::build(entry.kind.wire_key(), &entry.base_url, entry.api_key.as_deref())?;
            let p = if entry.text_tools {
                opaline_providers::text_tools::TextToolsFallback::wrap(p)
            } else {
                p
            };
            Some(Arc::new(Mentor {
                backend: MentorBackend::Provider { provider: p, model: model.clone() },
                label: format!("{provider}/{model}"),
            }))
        }
        MentorSelection::Cli { cli, model } => {
            let mut detected = detected_clis.iter().find(|c| c.id == *cli)?.clone();
            let (argv_additions, env_additions) = model_injection(&detected, model.as_deref());
            // Placement is positional, never a blind append: before the
            // flag that owns a `{prompt}` value, immediately before a bare
            // positional placeholder, at the end for trailing-prompt
            // templates. The reasons live on injection_insertion_index.
            let at = injection_insertion_index(&detected.args);
            detected.args.splice(at..at, argv_additions);
            detected.env.extend(env_additions);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn cli_fixture(id: &str, args: &[&str], model_mech: ModelMech) -> CliMentor {
        CliMentor {
            id: id.into(),
            label: format!("{id} (cli)"),
            program: PathBuf::from(format!("{id}.cmd")),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: Vec::new(),
            stdin_prompt: false,
            model_mech,
            models: Vec::new(),
            risk_note: None,
        }
    }

    /// O5-01: the mentor child must run inside a fresh empty tempdir,
    /// never the executor's inherited cwd. A real script fixture prints
    /// its own working directory; before the fix the answer was the test
    /// process's cwd, after it the path lives under the system temp root
    /// and is NOT the inherited one.
    #[tokio::test]
    async fn consult_cli_runs_in_a_hermetic_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let (program, print_cwd) = if cfg!(windows) {
            let p = dir.path().join("probe.cmd");
            std::fs::write(&p, "@echo off\r\necho %CD%\r\n").unwrap();
            (p, true)
        } else {
            let p = dir.path().join("probe.sh");
            std::fs::write(&p, "#!/bin/sh\npwd\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            (p, true)
        };
        assert!(print_cwd);
        let cli = CliMentor {
            id: "probe".into(),
            label: "probe".into(),
            program,
            args: Vec::new(),
            env: Vec::new(),
            stdin_prompt: true, // brief rides stdin; the script ignores it
            model_mech: ModelMech::Fixed,
            models: Vec::new(),
            risk_note: None,
        };
        let out = consult_cli(&cli, "what is your cwd").await.expect("probe consult succeeds");
        let child_cwd = out.lines().next().unwrap_or("").trim().to_string();
        assert!(!child_cwd.is_empty(), "the probe printed a cwd: {out:?}");
        let inherited = std::env::current_dir().unwrap();
        let inherited = inherited.to_string_lossy().to_string();
        assert_ne!(
            child_cwd.trim_end_matches(['/', '\\']),
            inherited.trim_end_matches(['/', '\\']),
            "the old behavior inherited the executor cwd — the empty-room defense is absent"
        );
        let temp_root = std::env::temp_dir();
        let temp_root = temp_root.to_string_lossy().to_string();
        // Canonicalization noise (/private on macOS, 8.3 on Windows) is
        // real; the honest structural assertions are non-inheritance
        // above plus non-emptiness — the temp-root containment check
        // tolerates either spelling.
        let contained = child_cwd.starts_with(&temp_root)
            || child_cwd.contains("Temp")
            || child_cwd.contains("/tmp");
        assert!(contained, "child cwd {child_cwd:?} is neither the inherited cwd nor recognizably a temp path");
    }

    /// O5-01 slice 2: argv-driven CLIs receive only the constant pointer;
    /// the brief itself rides verbatim in `brief.md` inside the hermetic
    /// tempdir — markdown structure and cmd-hostile bytes survive exactly.
    #[tokio::test]
    async fn consult_cli_brief_file_preserves_verbatim_markdown() {
        let dir = tempfile::tempdir().unwrap();
        let program = if cfg!(windows) {
            let p = dir.path().join("probe.cmd");
            std::fs::write(&p, "@echo off
type brief.md
").unwrap();
            p
        } else {
            let p = dir.path().join("probe.sh");
            std::fs::write(&p, "#!/bin/sh
cat brief.md
").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            p
        };
        let cli = CliMentor {
            id: "probe".into(),
            label: "probe".into(),
            program,
            args: Vec::new(),
            env: Vec::new(),
            stdin_prompt: false, // argv path — the flattening used to live here
            model_mech: ModelMech::Fixed,
            models: Vec::new(),
                   risk_note: None,
        };
        // Whitespace-hostile and cmd-hostile content: both flattening AND
        // metacharacter scrubbing would destroy this brief.
        let brief = "compare these snippets:

```rust
if a && b | c {
    x < y > z
}
```
50% done & counting";
        let out = consult_cli(&cli, brief).await.expect("probe consult succeeds");
        assert!(
            out.contains("if a && b | c {"),
            "verbatim operator bytes survive: {out:?}"
        );
        assert!(
            out.contains("
```rust
") || out.contains("```rust"),
            "markdown fence structure survives: {out:?}"
        );
        assert!(out.contains("50% done & counting"), "percent and ampersand survive: {out:?}");
    }

    /// O5-01 audit: the table itself must never carry the flags that
    /// auto-approve a mentor's tools, and the harnesses whose headless
    /// mode cannot be made read-only must say so to the user. These are
    /// data-invariant pins — the audit findings live on the entries.
    #[test]
    fn audit_no_template_auto_approves_by_our_own_hand() {
        for spec in CLI_PATH_CANDIDATES {
            for arg in spec.args {
                assert!(
                    !matches!(*arg, "--auto" | "--yolo" | "--yes-always" | "--allow-all-tools" | "--dangerously-skip-permissions" | "-y"),
                    "{}: template must never carry an auto-approve flag of our own choosing (found {arg})",
                    spec.id
                );
            }
        }
    }

    #[test]
    fn audit_every_entry_declares_an_explicit_risk_position() {
        // Compile-time completeness: every table entry has the field.
        // What this pins is the honest split — the entries known to
        // auto-approve with no remedy carry the user-facing note, and
        // the structurally-pinned ones do not cry wolf.
        let risky: Vec<&str> = CLI_PATH_CANDIDATES
            .iter()
            .filter(|s| s.risk_note.is_some())
            .map(|s| s.id)
            .collect();
        for expected in ["kimi", "kilo", "goose", "aider", "crush", "devin", "kiro"] {
            assert!(risky.contains(&expected), "{expected}: known auto-approving/undocumented harness must carry the risk note");
        }
        for safe in ["claude", "codex", "opencode", "qwen", "gemini", "cursor", "copilot", "auggie", "droid", "grok"] {
            assert!(!risky.contains(&safe), "{safe}: pinned read-only invocation must not cry wolf");
        }
    }

    #[test]
    fn audit_permission_pins_are_present_where_they_exist() {
        let find = |id: &str| CLI_PATH_CANDIDATES.iter().find(|s| s.id == id).expect("table entry");
        // claude/grok: a user settings defaultMode of auto would otherwise
        // govern print-mode consults — the command-line pin wins over it.
        assert!(find("claude").args.windows(2).any(|w| w == ["--permission-mode", "default"]));
        assert!(find("grok").args.windows(2).any(|w| w == ["--permission-mode", "default"]));
        // qwen/gemini: headless default mode excludes the mutating tools,
        // but only the explicit pin survives a settings-sourced override.
        assert!(find("qwen").args.windows(2).any(|w| w == ["--approval-mode", "default"]));
        assert!(find("gemini").args.windows(2).any(|w| w == ["--approval-mode", "default"]));
        // auggie: the consult needs exactly one file read — the toolset
        // is restricted to reading, no bash no write no edit.
        assert!(find("auggie").args.windows(2).any(|w| w == ["--tools", "read"]));
        // aider: ask-mode never edits files — the structural fix.
        assert!(find("aider").args.windows(2).any(|w| w == ["--chat-mode", "ask"]));
    }

    #[test]
    fn json_result_extraction_is_exact_and_forgiving() {
        // The `\n` inside the raw string is literally backslash-n — the
        // JSON wire escape for a newline, which is what a real CLI emits
        // (a literal newline would be invalid JSON inside a string).
        let wrapped = r#"{"type":"result","subtype":"success","is_error":false,"result":"the actual answer\nwith two lines"}"#;
        assert_eq!(
            extract_json_result(wrapped).as_deref(),
            Some("the actual answer\nwith two lines"),
            "the answer is the result field, without the envelope"
        );
        assert!(extract_json_result("plain text answer").is_none(), "plain text passes through");
        assert!(extract_json_result(r#"{"result":""}"#).is_none(), "an empty result is not an answer");
        assert!(extract_json_result(r#"{"other":1}"#).is_none(), "unknown envelopes pass through");
    }

    #[test]
    fn injection_flag_content_is_exact() {
        let claude = cli_fixture("claude", &["-p"], ModelMech::Flag("--model"));
        let (argv, env) = model_injection(&claude, Some("opus"));
        assert_eq!(argv, vec!["--model".to_string(), "opus".to_string()]);
        assert!(env.is_empty(), "flag injection never touches the environment");
    }

    #[test]
    fn injection_env_mechanism_goes_to_env_not_argv() {
        let goose = cli_fixture(
            "goose",
            &["run", "--no-session", "-t", "{prompt}"],
            ModelMech::EnvVar("GOOSE_MODEL"),
        );
        let (argv, env) = model_injection(&goose, Some("goose-main"));
        assert!(argv.is_empty(), "env injection never touches argv");
        assert_eq!(env, vec![("GOOSE_MODEL".to_string(), "goose-main".to_string())]);
    }

    #[test]
    fn injection_fixed_mechanism_is_a_noop() {
        let zcode = cli_fixture("zcode", &["zcode.cjs", "-p", "{prompt}"], ModelMech::Fixed);
        let (argv, env) = model_injection(&zcode, Some("glm-5.4"));
        assert!(argv.is_empty(), "Fixed has no argv surface — selection is not scriptable");
        assert!(env.is_empty(), "Fixed has no env surface — selection is not scriptable");
    }

    #[test]
    fn injection_without_a_model_is_a_noop() {
        let claude = cli_fixture("claude", &["-p"], ModelMech::Flag("--model"));
        let (argv, env) = model_injection(&claude, None);
        assert!(argv.is_empty());
        assert!(env.is_empty());
    }

    #[test]
    fn build_mentor_appends_flag_injection_after_template_args_before_prompt() {
        // kiro's shape is the append-semantics proof: `--model` belongs
        // after the `chat` subcommand AND after its template flags, while
        // consult_cli appends the trailing positional prompt after all of
        // these args at invocation time.
        let detected = vec![cli_fixture("kiro", &["chat", "--no-interactive"], ModelMech::Flag("--model"))];
        let selection = crate::config::MentorSelection::Cli {
            cli: "kiro".into(),
            model: Some("bedrock-model".into()),
        };
        let mentor = build_mentor_from_detected(&selection, &crate::config::OpalineConfig::default(), &detected)
            .expect("detected cli selection builds");
        let MentorBackend::Cli(cli) = &mentor.backend else {
            panic!("cli selection must build a cli mentor");
        };
        assert_eq!(
            cli.args,
            vec![
                "chat".to_string(),
                "--no-interactive".to_string(),
                "--model".to_string(),
                "bedrock-model".to_string(),
            ],
            "injection appends after the complete invocation template"
        );
        // This is the trailing-prompt shape: no placeholder inside the
        // template and no stdin prompt, so consult_cli makes the brief the
        // next argv element after index 3 — after both injection tokens.
        assert!(!cli.stdin_prompt, "fixture must stay the trailing-prompt shape");
        assert!(!cli.args.iter().any(|a| a.contains("{prompt}")), "fixture must stay the trailing-prompt shape");
    }

    #[test]
    fn build_mentor_merges_env_injection_without_touching_argv() {
        let mut goose = cli_fixture(
            "goose",
            &["run", "--no-session", "-t", "{prompt}"],
            ModelMech::EnvVar("GOOSE_MODEL"),
        );
        goose.env.push(("OPALINE_EXISTING".to_string(), "existing".to_string()));
        let detected = vec![goose];
        let selection = crate::config::MentorSelection::Cli {
            cli: "goose".into(),
            model: Some("goose-main".into()),
        };
        let mentor = build_mentor_from_detected(&selection, &crate::config::OpalineConfig::default(), &detected)
            .expect("detected cli selection builds");
        let MentorBackend::Cli(cli) = &mentor.backend else {
            panic!("cli selection must build a cli mentor");
        };
        assert_eq!(cli.args, vec!["run", "--no-session", "-t", "{prompt}"], "env injection leaves the template byte-for-byte intact");
        assert_eq!(
            cli.env,
            vec![
                ("OPALINE_EXISTING".to_string(), "existing".to_string()),
                ("GOOSE_MODEL".to_string(), "goose-main".to_string()),
            ],
            "the harness env is preserved and the model env rides after it"
        );
    }

    /// Build a cli mentor end-to-end and hand back its final argv — the
    /// placement tests below are pure shape pins, so the construction
    /// boilerplate lives here exactly once.
    fn built_cli_args(template: &[&str], model: Option<&str>) -> Vec<String> {
        let detected = vec![cli_fixture("probe", template, ModelMech::Flag("--model"))];
        let selection = crate::config::MentorSelection::Cli {
            cli: "probe".into(),
            model: model.map(str::to_string),
        };
        let mentor = build_mentor_from_detected(&selection, &crate::config::OpalineConfig::default(), &detected)
            .expect("detected cli selection builds");
        let MentorBackend::Cli(cli) = &mentor.backend else {
            panic!("cli selection must build a cli mentor");
        };
        cli.args.clone()
    }

    #[test]
    fn build_mentor_trailing_prompt_template_appends_injection_at_end() {
        // claude's shape: no `{prompt}` element anywhere — nothing positional
        // ever lands in argv for a stdin/trailing harness, so the append can
        // never be shadowed by the brief.
        assert_eq!(
            built_cli_args(&["-p"], Some("opus")),
            vec!["-p", "--model", "opus"],
            "trailing-prompt shape keeps the append semantics"
        );
    }

    #[test]
    fn build_mentor_subcommand_template_keeps_flags_after_the_subcommand() {
        // codex's shape: `--model` is documented ON the `exec` subcommand,
        // exactly where the append lands it.
        assert_eq!(
            built_cli_args(&["exec"], Some("gpt-5.2-codex")),
            vec!["exec", "--model", "gpt-5.2-codex"],
            "subcommand shape is unchanged: flags ride after the subcommand, before the runtime prompt"
        );
    }

    #[test]
    fn build_mentor_flag_value_placeholder_inserts_before_the_owning_flag() {
        // gemini's shape: the placeholder is `-p`'s VALUE. Appending would
        // land `--model` after the substituted brief — a positional many
        // parsers stop flag-scanning at — and inserting immediately before
        // the placeholder would split `-p` from its value.
        assert_eq!(
            built_cli_args(&["-p", "{prompt}"], Some("pro")),
            vec!["--model", "pro", "-p", "{prompt}"],
            "injection precedes the owning flag, keeping flag and value adjacent"
        );
        // copilot's shape adds a preceding unrelated flag: the insertion
        // must land between it and the owning flag, not before it.
        assert_eq!(
            built_cli_args(&["-s", "-p", "{prompt}"], Some("gpt")),
            vec!["-s", "--model", "gpt", "-p", "{prompt}"],
            "template args before the owning flag are preserved in place"
        );
        // aider's shape proves args after the placeholder survive intact.
        assert_eq!(
            built_cli_args(&["--message", "{prompt}", "--yes-always", "--no-stream"], Some("x")),
            vec!["--model", "x", "--message", "{prompt}", "--yes-always", "--no-stream"],
            "trailing template args after the placeholder stay in order"
        );
    }

    #[test]
    fn build_mentor_bare_positional_placeholder_inserts_immediately_before_it() {
        // No harness in the table uses this shape yet, but the rule must be
        // pinned: with no owning flag, the placeholder itself is the first
        // positional, so the flags land immediately before it — never after,
        // where flag-scanning may already have stopped.
        assert_eq!(
            built_cli_args(&["chat", "{prompt}"], Some("x")),
            vec!["chat", "--model", "x", "{prompt}"],
            "injection lands after the subcommand and before the positional placeholder"
        );
        assert_eq!(
            built_cli_args(&["{prompt}"], Some("x")),
            vec!["--model", "x", "{prompt}"],
            "a placeholder at index 0 takes the injection at the head of argv"
        );
    }

    #[test]
    fn injection_with_a_blank_model_is_a_noop() {
        // "" or whitespace is not a selection: injecting it would override
        // the harness default with garbage (`--model ""`).
        let claude = cli_fixture("claude", &["-p"], ModelMech::Flag("--model"));
        for blank in ["", "   ", " \t "] {
            let (argv, env) = model_injection(&claude, Some(blank));
            assert!(argv.is_empty(), "blank model {blank:?} must not inject argv");
            assert!(env.is_empty(), "blank model {blank:?} must not inject env");
        }
        let goose = cli_fixture("goose", &["run"], ModelMech::EnvVar("GOOSE_MODEL"));
        let (argv, env) = model_injection(&goose, Some("  "));
        assert!(argv.is_empty(), "blank model must not inject argv even for env mechanisms");
        assert!(env.is_empty(), "blank model must not inject env even for env mechanisms");
    }

    /// The detection table is the single source of truth for per-harness
    /// model selection — detection, the picker, and argv injection all
    /// trust it blindly, so its entries must be internally coherent.
    /// Vendor drift must never be able to panic table construction or
    /// iteration: this test is the pin that keeps the data honest.
    #[test]
    fn harness_table_model_mechanisms_are_coherent() {
        // zcode is the documented Fixed case: never scriptable, no catalog
        // (AGENTS.md — selection lives in its own TUI session state).
        assert_eq!(ZCODE_MODEL_MECH, ModelMech::Fixed);
        assert!(ZCODE_MODELS.is_empty());

        let mut ids = Vec::new();
        for spec in CLI_PATH_CANDIDATES {
            ids.push(spec.id);
            assert!(!spec.bins.is_empty(), "{}: no binary names", spec.id);
            match spec.model_mech {
                // a flag mechanism names an actual flag token — injection
                // appends it verbatim after the template args
                ModelMech::Flag(flag) => assert!(
                    flag.starts_with('-') && !flag.contains(char::is_whitespace),
                    "{}: flag mechanism '{flag}' is not a single flag token",
                    spec.id
                ),
                ModelMech::EnvVar(var) => assert!(
                    !var.is_empty()
                        && var.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                    "{}: env mechanism '{var}' is not an env-var name",
                    spec.id
                ),
                // a harness with no scriptable mechanism has no business
                // carrying a catalog — the entries would be lies in the picker
                ModelMech::Fixed => assert!(
                    spec.models.is_empty(),
                    "{}: Fixed mechanism with a non-empty catalog",
                    spec.id
                ),
            }
            // catalog entries are single tokens: they land in argv verbatim,
            // where cmd.exe-flattening must never split them
            let mut seen = Vec::new();
            for model in spec.models {
                assert!(
                    !model.is_empty() && !model.contains(char::is_whitespace),
                    "{}: catalog entry '{model}' is not a single token",
                    spec.id
                );
                assert!(!seen.contains(&model), "{}: duplicate catalog entry '{model}'", spec.id);
                seen.push(model);
            }
        }
        // no duplicate ids — detection is first-hit-wins, a dupe is dead data
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(ids.len(), unique.len(), "duplicate harness ids: {ids:?}");

        // claude's catalog is the pinned surface of the whole feature:
        // the documented aliases, not full ids — those drift per release
        let claude = CLI_PATH_CANDIDATES.iter().find(|s| s.id == "claude").expect("claude in the table");
        assert!(claude.models.contains(&"sonnet"), "claude catalog carries sonnet");
        assert!(claude.models.contains(&"opus"), "claude catalog carries opus");
    }
}
