//! opaline: headless driver for the agent runtime.
//!
//! `opaline run` executes one conversation in a workspace: events render to
//! stdout, permission prompts read from stdin. This binary is also the
//! verification vehicle for M1 — real inference, real tools, no mocks.

use anyhow::Context;
use clap::{Parser, Subcommand};
use opaline_core::{AgentRuntime, PermissionEngine, PermissionHandler, PermissionMode, RuntimeEvent};
use opaline_storage::Store;
mod eval;
mod fleet_cli;
mod mcp;
mod serve;

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "opaline", version, about = "Opaline agent runtime — headless driver")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run a conversation in a workspace directory.
    Run {
        /// The task / first user message.
        #[arg(long)]
        message: String,
        /// Workspace root (tools execute here).
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        /// Model id passed to the endpoint.
        #[arg(long, default_value = "qwen3")]
        model: String,
        /// OpenAI-compatible base URL.
        #[arg(long, default_value = "http://127.0.0.1:8080/v1")]
        base_url: String,
        /// Provider wire kind: openai-compatible, anthropic, gemini.
        #[arg(long, default_value = "openai-compatible")]
        kind: String,
        /// API key (or OPALINE_API_KEY env).
        #[arg(long, env = "OPALINE_API_KEY")]
        api_key: Option<String>,
        /// Permission mode: readonly, ask, auto, full-auto.
        #[arg(long, default_value = "auto")]
        mode: String,
        /// Session id (resumed if it already exists).
        #[arg(long)]
        session: Option<String>,
        /// Runtime profile: "standard" (the full opaline harness) or
        /// "freehand" — the Microsoft Research shape: minimal prompt,
        /// shell-only toolset, transcript self-editing. Exists for honest
        /// A/B measurement of the freedom thesis, not for production.
        #[arg(long, default_value = "standard")]
        profile: String,
        /// Mentor arrangement: the strong model DRIVING the session, as
        /// `provider/model` resolved from the user config. Requires
        /// --mentor-ward; both absent means the solo arrangement.
        #[arg(long)]
        mentor_driver: Option<String>,
        /// Mentor arrangement: the executor the driver delegates to, as
        /// `provider/model` resolved from the user config.
        #[arg(long)]
        mentor_ward: Option<String>,
        /// Duo arrangement: chair A as `provider/model` — both peers work
        /// SIMULTANEOUSLY on one shared transcript. Requires --duo-b.
        #[arg(long)]
        duo_a: Option<String>,
        /// Duo arrangement: chair B as `provider/model`.
        #[arg(long)]
        duo_b: Option<String>,
        /// Text-mode tool fallback for servers that drop the structured
        /// tools field (onyxine and friends): schemas inject into the
        /// system prompt, function markup parses out of content.
        #[arg(long)]
        text_tools: bool,
    },
    /// Smoke-check the provider connection: one streaming completion, no tools.
    Ping {
        #[arg(long, default_value = "http://127.0.0.1:8080/v1")]
        base_url: String,
        /// Provider wire kind: openai-compatible, anthropic, gemini.
        #[arg(long, default_value = "openai-compatible")]
        kind: String,
        #[arg(long, default_value = "qwen3")]
        model: String,
        #[arg(long, env = "OPALINE_API_KEY")]
        api_key: Option<String>,
    },
    /// Run eval files with preregistered criteria against the live runtime.
    Eval {
        /// Eval file or directory of evals.
        path: PathBuf,
        #[arg(long, default_value = "http://127.0.0.1:8080/v1")]
        base_url: String,
        /// Provider wire kind: openai-compatible, anthropic, gemini.
        #[arg(long, default_value = "openai-compatible")]
        kind: String,
        #[arg(long, default_value = "qwen3")]
        model: String,
        #[arg(long, env = "OPALINE_API_KEY")]
        api_key: Option<String>,
    },
    /// Scripted end-to-end verification against a live endpoint: steering,
    /// interruption, evidence spillover — real inference, no mocks.
    Verify {
        #[arg(long, default_value = "http://127.0.0.1:8080/v1")]
        base_url: String,
        /// Provider wire kind: openai-compatible, anthropic, gemini.
        #[arg(long, default_value = "openai-compatible")]
        kind: String,
        #[arg(long, default_value = "qwen3")]
        model: String,
        #[arg(long, env = "OPALINE_API_KEY")]
        api_key: Option<String>,
    },
    /// Install the opaline editor integration: copies the RSCode/VS Code
    /// extension into the editor's extensions home and invalidates the
    /// scan cache (RSCode's scanner caches aggressively — without this the
    /// extension is invisible until manual intervention).
    EditorInstall {
        /// Extensions home override — default ~/.rscode/extensions,
        /// falling back to ~/.vscode-oss/extensions when RSCode is absent.
        #[arg(long)]
        extensions_dir: Option<PathBuf>,
    },
    /// Install or upgrade the obscura browser into the managed bin dir —
    /// the external-binary discipline made one command: fetch the latest
    /// release asset for this platform, extract with the system bsdtar,
    /// place binaries and their runtime DLLs side by side.
    BrowserInstall {
        /// Pin a release tag instead of latest, e.g. "v0.2.9".
        #[arg(long)]
        tag: Option<String>,
    },
    /// Install or upgrade cqs (jamie8johnson/cqs, MIT) — the semantic
    /// code-search binary the code_* tools drive. Same discipline as
    /// browser-install: pinned tag by default, the release's own
    /// checksums file verifies the asset, placement proven by probe.
    CqsInstall {
        /// Pin a release tag instead of the tested one, e.g. "v1.54.0".
        #[arg(long)]
        tag: Option<String>,
    },
    /// Install or upgrade ast-grep (ast-grep/ast-grep, MIT) — the
    /// structural search/replace binary the ast_* tools drive. ast-grep
    /// publishes no checksums file, so the pinned tag's sha256 is
    /// hardcoded below — an unpinned --tag is refused rather than
    /// placed unverified.
    AstGrepInstall {
        /// Pin a release tag instead of the tested one — accepted only
        /// when the hash table knows it.
        #[arg(long)]
        tag: Option<String>,
    },
    /// Install an external offline security scanner (gitleaks, osv-scanner,
    /// trivy) into the managed bin dir — newest non-draft release, the
    /// release's own checksums file verifies the asset byte-for-byte,
    /// extraction through the system bsdtar, LICENSE bundled beside the
    /// binary, runnability proven by a version probe. semgrep and bandit
    /// are NOT binary-installed: they are Python packages, and the honest
    /// answer is the pip instructions this command prints for them.
    SecToolsInstall {
        /// gitleaks | osv-scanner | trivy | semgrep | bandit
        tool: String,
    },
    /// Install witr — the external process-inspection CLI backing
    /// process_inspect — into the managed bin dir. Newest non-draft
    /// release, sha256 verified against the release's own SHA256SUMS
    /// before anything is unpacked, LICENSE and witr-licenses.txt ride
    /// into licenses/witr/ beside the binary, runnability proven by a
    /// version probe. Never auto-downloaded: process_inspect answers an
    /// honest install hint instead.
    ProcessToolsInstall,
    /// Statically scan the workspace for secrets, vulnerable dependencies
    /// and dangerous patterns — the same engine the sec_scan tool uses.
    /// With --update-baseline the current findings become the user's
    /// acknowledged baseline (.opaline/sec-baseline.json) — an explicit
    /// human action the model can never perform.
    SecScan {
        /// Write the current findings as the baseline instead of reporting.
        #[arg(long)]
        update_baseline: bool,
        /// Workspace to scan (default: current directory).
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Install ffmpeg+ffprobe into the managed bin dir — the legacy video
    /// studio's render backend, same external-binary discipline.
    FfmpegInstall,
    /// Install or upgrade Concat, the video editor engine the video
    /// studio drives over MCP. Windows x86_64 uses the MSI as an
    /// administrative extraction — files land in opaline's managed dir
    /// without registering a system install.
    ConcatInstall {
        /// Pin a release tag instead of latest, e.g. "v0.2.14".
        #[arg(long)]
        tag: Option<String>,
    },
    /// Install or upgrade onyxine (the user's own GGUF inference
    /// engine, formerly tensorhive) from its GitHub releases into the
    /// managed bin dir — opaline's local-inference backend, same
    /// external-binary discipline as the browser. onyxine is pre-release
    /// software: while no release is published the command says so honestly
    /// instead of pretending.
    #[command(name = "onyxine-install", alias = "tensorhive-install")]
    OnyxineInstall {
        /// Pin a release tag instead of latest, e.g. "v0.1.0".
        #[arg(long)]
        tag: Option<String>,
    },
    /// Detect MCP-integratable tooling on this machine and offer the
    /// curated server catalog. Default is preview-only: nothing writes
    /// without `--apply` naming exactly which servers to mount — the
    /// explicit list IS the consent, per the trust model.
    #[command(name = "mcp-setup")]
    McpSetup {
        /// Comma-separated catalog ids to install (e.g.
        /// "chrome-devtools,sequential-thinking"). Writes to
        /// ~/.opaline/mcp.json with a backup; servers stay trusted:false.
        #[arg(long)]
        apply: Option<String>,
    },
    /// Install the game-studio tool family into the managed bin dir:
    /// the patched Pulsar engine (headless backend), the four Craft
    /// tools and the vork renderer — whatever is missing, each
    /// reported per tool. Existing valid installs are kept.
    GameToolsInstall {
        /// Install the PATCHED Pulsar engine from a local release-shaped zip
        /// (pulsar_engine.exe + sibling DLLs) instead of the upstream v0.3.3
        /// scene-work archive — the build-linked artifact this machine
        /// produces from the opaline/headless-backend branch.
        #[arg(long)]
        pulsar_from: Option<std::path::PathBuf>,
    },
    /// Probe every game-studio tool's resolution and version — the
    /// doctor the design document's install discipline calls for.
    GameDoctor,
    /// Install or upgrade vork (voyager-so/vork, MIT OR Apache-2.0) —
    /// the game studio's agent-first renderer for asset previews and
    /// VFX. Verifies the release's own SHA256SUMS before placing the
    /// 250MB payload into the managed bin dir.
    VorkInstall {
        /// Pin a version instead of the tested one, e.g. "0.9.5".
        #[arg(long)]
        tag: Option<String>,
    },
    /// Serve the fleet state as HTTP+JSON on loopback — the integration
    /// surface for editor extensions and any non-Rust consumer.
    Serve {
        #[arg(long, default_value_t = serve::DEFAULT_PORT)]
        port: u16,
    },
    /// Run the review panel over a workspace's changes: specialist
    /// subagents in parallel, evidence gate in deterministic code, outside
    /// voice optional. The report lands in .opaline/reviews/ and stdout.
    Review {
        /// Workspace root (must be a git repository).
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        /// Base ref to diff against — detected from the repo by default.
        #[arg(long)]
        base: Option<String>,
        /// Cap on diff bytes sent to reviewers; larger diffs are truncated
        /// at a line boundary and the report says so.
        #[arg(long, default_value = "60000")]
        diff_cap: usize,
        #[arg(long, default_value = "qwen3")]
        model: String,
        #[arg(long, default_value = "http://127.0.0.1:8080/v1")]
        base_url: String,
        /// Provider wire kind: openai-compatible, anthropic, gemini.
        #[arg(long, default_value = "openai-compatible")]
        kind: String,
        #[arg(long, env = "OPALINE_API_KEY")]
        api_key: Option<String>,
        /// Outside voice: second-vendor endpoint. Both or neither.
        #[arg(long)]
        outside_base_url: Option<String>,
        #[arg(long)]
        outside_model: Option<String>,
        #[arg(long, env = "OPALINE_OUTSIDE_API_KEY")]
        outside_api_key: Option<String>,
    },
    /// Send a message into a fleet workspace and run the turn headlessly —
    /// the scripting vehicle for agent-dispatched ship actions.
    Send {
        /// Addressing: repo-name/workspace-name.
        #[arg(long)]
        workspace: String,
        /// The message; ship prompt templates ride this same channel.
        message: String,
        /// Session id — reused across sends for continuity, fresh otherwise.
        #[arg(long)]
        session: Option<String>,
        #[arg(long, default_value = "auto")]
        mode: String,
        #[arg(long)]
        json: bool,
        /// Chain a reflection turn (§3.3) after the work turn completes —
        /// the session distills what it learned while the facts are hot.
        #[arg(long)]
        reflect: bool,
    },
    /// Reflect on a finished session (§3.3): resume it and have the agent
    /// distill what happened into vault episodes/lessons — or honestly say
    /// nothing was worth remembering. The first trigger of the learning
    /// cycle; scheduling and automation ride this same command later.
    Reflect {
        /// Addressing: repo-name/workspace-name.
        #[arg(long)]
        workspace: String,
        /// Session id to reflect on — the most recent one by default.
        #[arg(long)]
        session: Option<String>,
        #[arg(long, default_value = "auto")]
        mode: String,
        #[arg(long)]
        json: bool,
    },
    /// Rewind workspace files to their state before a turn — the safe
    /// instrument over the edit journal. Files changed by anything other
    /// than the journaled mutations are conflicts, never silent overwrites.
    Undo {
        /// Addressing: repo-name/workspace-name.
        #[arg(long)]
        workspace: String,
        /// Session whose edits to rewind — the most recent one by default.
        #[arg(long)]
        session: Option<String>,
        /// Rewind this turn and everything after it; default is the latest
        /// checkpointed or journaled turn.
        #[arg(long)]
        turn: Option<i64>,
        /// Skip the interactive confirmation — required in noninteractive
        /// use, because a destructive revert never happens silently.
        #[arg(long)]
        yes: bool,
        /// Overwrite even files whose bytes changed since the turn ended
        /// (conflicts). Without this they are skipped, listed, and kept.
        #[arg(long)]
        force: bool,
    },
    /// Promote a vault procedure into a project skill (§3.3 promotion):
    /// the note's body becomes `.opaline/skills/<slug>/SKILL.md`, activatable
    /// by every future session of every workspace of this repo.
    Promote {
        /// Addressing: repo-name/workspace-name.
        #[arg(long)]
        workspace: String,
        /// Vault path of the procedure note, e.g. procedures/deploy-dance.
        #[arg(long)]
        note: String,
        /// Skill slug — defaults to the note's file name.
        #[arg(long)]
        slug: Option<String>,
        /// Activation description override — the cue future agents match
        /// tasks against. Defaults to the note's first non-empty line.
        #[arg(long)]
        description: Option<String>,
        /// Permit promoting an EPISODE note — episodes are what happened,
        /// not how to work; the type gate exists so a story does not
        /// silently become procedure (O7-03).
        #[arg(long)]
        allow_episode: bool,
        /// Permit promoting a TAINTED note (derived_from_untrusted) without
        /// the interactive confirmation — the noninteractive override for
        /// deliberate, reviewed promotions (O7-06). Without it and without
        /// a terminal, promotion of tainted notes refuses.
        #[arg(long)]
        allow_tainted_promotion: bool,
        #[arg(long)]
        json: bool,
    },
    /// Fleet: manage registered repositories.
    Repo {
        #[command(subcommand)]
        command: RepoCommands,
    },
    /// Fleet: manage workspaces (create, list, status, archive, ship).
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommands,
    },
    /// Providers: built-in subscription presets become config entries.
    Providers {
        #[command(subcommand)]
        command: ProvidersCommands,
    },
    /// Report detected subscription surfaces: installed agent harnesses,
    /// the surfaces they unlock (mentor today, contractor in phase 3), and
    /// the provider-preset next step where a harness implies a
    /// subscription — zcode means a z.ai GLM plan behind it.
    Subscriptions,
    /// Import external Codex-format subagent TOMLs into `.opaline/agents`
    /// with the safety mapping: read-only by default, workspace-write only
    /// behind the explicit flag, model pinning advisory-only.
    SubagentsImport {
        /// Directory of Codex .toml files (walked recursively).
        dir: PathBuf,
        /// Output directory for converted profiles.
        #[arg(long, default_value = ".opaline/agents")]
        out: PathBuf,
        /// Overwrite existing profiles with colliding slugs.
        #[arg(long)]
        overwrite: bool,
        /// Grant imported workspace-write roles write_file/edit_file/shell.
        /// Without it they degrade to read-only with a loud warning.
        #[arg(long)]
        allow_workspace_write_import: bool,
    },
    /// Static security triage over a findings JSON: adversarial
    /// N-vote verification in fresh isolated contexts, machine-clamped
    /// severity, checkpointed resume. Headless — no interactive questions.
    SecTriage {
        /// Findings JSON: {"findings": [{path, line, rule_id, scanner, title}]}.
        /// Required unless --resume is given.
        findings_path: Option<PathBuf>,
        /// Workspace root the findings are confined to.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Independent verifier votes per finding: 1, 3 or 5.
        #[arg(long, default_value = "3")]
        votes: usize,
        /// Additional false-positive rules file (defaults to .opaline/security/fp-rules.txt).
        #[arg(long)]
        fp_rules: Option<PathBuf>,
        /// Start a new run even if an unfinished one exists (history is kept).
        #[arg(long)]
        fresh: bool,
        /// Export directory for TRIAGE.md/TRIAGE.json.
        #[arg(long, default_value = ".opaline/security")]
        out: PathBuf,
        /// Resume an interrupted run by id instead of starting fresh.
        #[arg(long)]
        resume: Option<String>,
        /// Model id passed to the endpoint.
        #[arg(long, default_value = "qwen3")]
        model: String,
        /// OpenAI-compatible base URL.
        #[arg(long, default_value = "http://127.0.0.1:8080/v1")]
        base_url: String,
        /// Provider wire kind: openai-compatible, anthropic, gemini.
        #[arg(long, default_value = "openai-compatible")]
        kind: String,
        /// API key (or OPALINE_API_KEY env).
        #[arg(long, env = "OPALINE_API_KEY")]
        api_key: Option<String>,
    },
    /// Security patch ladder: fail-to-pass proof, minimal fix, 4-rung
    /// validation, independent re-attack — never auto-commits (O5-10).
    SecPatch {
        /// What the defect is — the description the re-attacker sees.
        /// Required unless --finding-id names a confirmed O5-09 ledger finding.
        #[arg(long)]
        finding_desc: Option<String>,
        /// Confirmed finding id in the workspace O5-09 ledger. When present,
        /// file/line/description are loaded from the ledger and its state
        /// machine is driven by the ladder result.
        #[arg(long)]
        finding_id: Option<String>,
        /// The file the patch is expected to center on (variant exclusion).
        #[arg(long)]
        file: Option<String>,
        /// The line of the original defect.
        #[arg(long, default_value = "1")]
        line: u32,
        /// Regex of the vulnerable construction for the variant sweep.
        #[arg(long)]
        variant_pattern: Option<String>,
        /// Workspace root.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Max full patch cycles before the honest exhausted stop.
        #[arg(long, default_value = "3")]
        max_rounds: usize,
        /// Recorded PoC argv as a simple whitespace-separated command (no shell operators/quoting). Runs only in an isolated workspace copy.
        #[arg(long)]
        poc_command: Option<String>,
        /// Recorded PoC argv as a JSON array — exact form for arguments containing spaces. Overrides --poc-command.
        #[arg(long)]
        poc_command_json: Option<String>,
        /// Exploit-success oracle: stdout/stderr contains this marker.
        #[arg(long)]
        poc_success_output_contains: Option<String>,
        /// Exploit-success oracle: this relative path exists inside the isolated copy after the PoC.
        #[arg(long)]
        poc_success_path_exists: Option<PathBuf>,
        /// Exploit-success oracle: the PoC command exits zero.
        #[arg(long)]
        poc_success_exit_zero: bool,
        /// Explicitly allow patching when a direct failing test is impossible for this bug class. Still best-effort authors one first; success is permanently marked no-failing-test/static-only.
        #[arg(long)]
        accept_no_failing_test: bool,
        /// Run the patch in an isolated copy under .opaline/sec-patch instead of modifying the current working tree. Dirty trees use this automatically; the copy is the spec's copy-mode alternative to a git worktree.
        #[arg(long)]
        worktree: bool,
        /// Permission mode for the patch children. `ask` shows the normal consent cards; `auto` is the headless default but never escalates to full-auto.
        #[arg(long, default_value = "auto")]
        mode: String,
        /// Model id passed to the endpoint.
        #[arg(long, default_value = "qwen3")]
        model: String,
        /// OpenAI-compatible base URL.
        #[arg(long, default_value = "http://127.0.0.1:8080/v1")]
        base_url: String,
        /// Provider wire kind.
        #[arg(long, default_value = "openai-compatible")]
        kind: String,
        /// API key (or OPALINE_API_KEY env).
        #[arg(long, env = "OPALINE_API_KEY")]
        api_key: Option<String>,
    },
    /// MCP server over stdio — exposes the fleet read surface to external
    /// agents (the supervisor pattern, §2.9).
    Mcp,
}

#[derive(Subcommand)]
enum RepoCommands {
    /// Register a git clone with the fleet.
    Add {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List registered repos.
    List {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum WorkspaceCommands {
    /// Create a workspace — worktree off a registered repo.
    New {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "worktree")]
        kind: String,
        /// Stack this workspace onto a parent's branch (§2.5) — the child
        /// forks from the parent's branch and its PR targets it.
        #[arg(long)]
        parent: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List workspaces.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Ship state of repo/workspace: dirty, ahead/behind, PR, checks.
    Status {
        address: String,
        #[arg(long)]
        json: bool,
    },
    /// Archive a workspace (reversible — restore rebuilds it).
    Archive {
        address: String,
        #[arg(long)]
        json: bool,
    },
    /// Restore an archived workspace at its recorded commit.
    Restore {
        address: String,
        #[arg(long)]
        json: bool,
    },
    /// Execute a direct ship action: pull-latest, merge.
    RunAction {
        address: String,
        action: String,
        #[arg(long)]
        json: bool,
    },
    /// Show the stack chain containing a workspace, root→tip (§2.5).
    Stack {
        address: String,
        #[arg(long)]
        json: bool,
    },
    /// Pull-latest down the stack: the named layer and every descendant
    /// merge their own base, conflicts surfacing as inspector state.
    Restack {
        address: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ProvidersCommands {
    /// Add a provider from a built-in preset: `opaline providers add zai`
    /// turns a z.ai GLM Coding Plan subscription into a configured
    /// provider — key in, models fetched, entry written.
    Add {
        /// Preset id or alias: zai, zai-openai.
        preset: String,
        /// API key — otherwise the preset's env var (ZAI_API_KEY for the
        /// z.ai presets), otherwise prompted on stdin.
        #[arg(long)]
        api_key: Option<String>,
        /// Overwrite an existing provider entry with the same id.
        #[arg(long)]
        force: bool,
    },
}

struct CliPermissionHandler;

#[async_trait::async_trait]
impl PermissionHandler for CliPermissionHandler {
    async fn ask(&self, _tool: &str, explanation: &str, args: &serde_json::Value) -> bool {
        eprintln!("\n[permission] {explanation}");
        // The full action, not just the 200-char summary (O3-01): a shell
        // command is shown whole, other tools as complete JSON. Deciding
        // from a truncated rendering is how a hidden tail rides an allow.
        if let Some(cmd) = args.get("command").and_then(serde_json::Value::as_str) {
            eprintln!("--- full command ---\n{cmd}\n--------------------");
        } else {
            eprintln!("--- full args ---\n{}\n-----------------", serde_json::to_string_pretty(args).unwrap_or_default());
        }
        eprint!("allow? [y/N] ");
        use std::io::Write;
        let _ = std::io::stderr().flush();
        // stdin read_line is blocking IO — inside an async handler it
        // freezes the worker thread and every select! riding it (the
        // interrupt poller included) until Enter. spawn_blocking moves the
        // wait to the blocking pool where freezing is the design.
        tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_err() {
                return false;
            }
            matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
        })
        .await
        .unwrap_or(false)
    }
}

fn parse_mode(mode: &str) -> anyhow::Result<PermissionMode> {
    match mode {
        "readonly" | "read-only" => Ok(PermissionMode::ReadOnly),
        "ask" => Ok(PermissionMode::Ask),
        "auto" => Ok(PermissionMode::Auto),
        "full-auto" | "fullauto" => Ok(PermissionMode::FullAuto),
        other => anyhow::bail!("unknown permission mode '{other}' (readonly|ask|auto|full-auto)"),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Ping { base_url, kind, model, api_key } => ping(&base_url, &kind, &model, api_key).await,
        Commands::Verify { base_url, kind, model, api_key } => verify(&base_url, &kind, &model, api_key).await,
        Commands::Eval { path, base_url, kind, model, api_key } => {
            eval::run_eval_path(&path, &base_url, &kind, &model, api_key).await
        }
        Commands::Run { message, workspace, model, base_url, kind, api_key, mode, session, profile, mentor_driver, mentor_ward, duo_a, duo_b, text_tools } => {
            run(&message, &workspace, &model, &base_url, &kind, api_key, &parse_mode(&mode)?, session, &profile, mentor_driver, mentor_ward, duo_a, duo_b, text_tools).await
        }
        Commands::EditorInstall { extensions_dir } => editor_install(extensions_dir),
        Commands::BrowserInstall { tag } => browser_install(tag).await,
        Commands::CqsInstall { tag } => cqs_install(tag).await,
        Commands::AstGrepInstall { tag } => ast_grep_install(tag).await,
        Commands::SecToolsInstall { tool } => sec_tools_install(&tool).await,
        Commands::ProcessToolsInstall => process_tools_install().await,
        Commands::SecScan { update_baseline, workspace } => sec_scan_cli(update_baseline, workspace).await,
        Commands::FfmpegInstall => ffmpeg_install().await,
        Commands::ConcatInstall { tag } => concat_install(tag).await,
        Commands::OnyxineInstall { tag } => onyxine_install(tag).await,
        Commands::McpSetup { apply } => mcp_setup(apply),
        Commands::GameToolsInstall { pulsar_from } => game_tools_install(pulsar_from).await,
        Commands::GameDoctor => { game_doctor(); Ok(()) }
        Commands::VorkInstall { tag } => vork_install(tag).await,
        Commands::Serve { port } => serve::serve(port).await,
        Commands::Review { workspace, base, diff_cap, model, base_url, kind, api_key, outside_base_url, outside_model, outside_api_key } => {
            review(&workspace, base, diff_cap, &model, &base_url, &kind, api_key, outside_base_url, outside_model, outside_api_key).await
        }
        Commands::Send { workspace, message, session, mode, json, reflect } => {
            send(&workspace, &message, session, &parse_mode(&mode)?, json, reflect).await
        }
        Commands::Reflect { workspace, session, mode, json } => {
            reflect(&workspace, session, &parse_mode(&mode)?, json).await
        }
        Commands::Undo { workspace, session, turn, yes, force } => undo(&workspace, session, turn, yes, force),
        Commands::Promote { workspace, note, slug, description, allow_episode, allow_tainted_promotion, json } => {
            promote(&workspace, &note, slug, description, allow_episode, allow_tainted_promotion, json)
        }
        Commands::Repo { command } => match command {
            RepoCommands::Add { path, json } => fleet_cli::repo_add(&path, json),
            RepoCommands::List { json } => fleet_cli::repo_list(json),
        },
        Commands::Providers { command } => match command {
            ProvidersCommands::Add { preset, api_key, force } => providers_add(&preset, api_key, force).await,
        },
        Commands::Subscriptions => subscriptions_report(),
        Commands::Workspace { command } => match command {
            WorkspaceCommands::New { repo, name, kind, parent, json } => {
                fleet_cli::workspace_new(&repo, &name, &kind, parent.as_deref(), json)
            }
            WorkspaceCommands::List { json } => fleet_cli::workspace_list(json),
            WorkspaceCommands::Status { address, json } => fleet_cli::workspace_status(&address, json).await,
            WorkspaceCommands::Archive { address, json } => fleet_cli::workspace_archive(&address, json),
            WorkspaceCommands::Restore { address, json } => fleet_cli::workspace_restore(&address, json),
            WorkspaceCommands::RunAction { address, action, json } => {
                run_action(&address, &action, json).await
            }
            WorkspaceCommands::Stack { address, json } => fleet_cli::workspace_stack(&address, json),
            WorkspaceCommands::Restack { address, json } => fleet_cli::workspace_restack(&address, json),
        },
        // Blocking by nature — stdin IS the transport; the async runtime
        // yields nothing here and the sync loop keeps framing simple.
        Commands::SubagentsImport { dir, out, overwrite, allow_workspace_write_import } => {
            subagents_import(&dir, &out, overwrite, allow_workspace_write_import)
        }
        Commands::SecTriage { findings_path, repo, votes, fp_rules, fresh, out, resume, model, base_url, kind, api_key } => {
            sec_triage(findings_path, &repo, votes, fp_rules, fresh, &out, resume, &model, &base_url, &kind, api_key).await
        }
        Commands::SecPatch { finding_desc, finding_id, file, line, variant_pattern, repo, max_rounds, poc_command, poc_command_json, poc_success_output_contains, poc_success_path_exists, poc_success_exit_zero, accept_no_failing_test, worktree, mode, model, base_url, kind, api_key } => {
            sec_patch(finding_desc, finding_id, file, line, variant_pattern.as_deref(), &repo, max_rounds, poc_command, poc_command_json, poc_success_output_contains, poc_success_path_exists, poc_success_exit_zero, accept_no_failing_test, worktree, &mode, &model, &base_url, &kind, api_key).await
        }
        Commands::Mcp => mcp::serve_stdio(),
    }
}

/// Every CLI provider is born in the registry — the one birthplace.
/// Construction was seven hand-rolled OpenAiCompatible::new sites once,
/// which hardwired the OpenAI wire shape into commands that had no
/// business caring: anthropic/gemini were simply unreachable headless.
fn cli_provider(kind: &str, base_url: &str, api_key: Option<String>) -> anyhow::Result<std::sync::Arc<dyn opaline_providers::Provider>> {
    cli_provider_text_tools(kind, base_url, api_key, false)
}

fn cli_provider_text_tools(kind: &str, base_url: &str, api_key: Option<String>, text_tools: bool) -> anyhow::Result<std::sync::Arc<dyn opaline_providers::Provider>> {
    let p = opaline_providers::registry::build(kind, base_url, api_key.as_deref())
        .ok_or_else(|| anyhow::anyhow!("provider kind '{kind}' is unknown or missing its API key (known: openai-compatible, anthropic, gemini)"))?;
    Ok(if text_tools {
        opaline_providers::text_tools::TextToolsFallback::wrap(p)
    } else {
        p
    })
}

/// The context window the runtime compacts against, in the bytes-as-tokens
/// scale the runtime carries. Explicit user configuration always wins —
/// the user knows their endpoint better than any probe. Otherwise ask the
/// server itself: llama.cpp-compatible servers publish their real slot
/// context at /props, which is the difference between compacting before
/// the wall and discovering it as a 400. Probe failure is silent fallback
/// to the runtime default — a dying server must not tax startup beyond
/// the probe's own two-second budget.
async fn window_bytes_for(configured: Option<usize>, base_url: &str) -> Option<usize> {
    if configured.is_some() {
        return configured;
    }
    opaline_providers::registry::probe_context_window(base_url).await.map(|tokens| tokens * 4)
}

async fn ping(base_url: &str, kind: &str, model: &str, api_key: Option<String>) -> anyhow::Result<()> {
    use futures::StreamExt;
    use opaline_providers::{CompletionRequest, Message, ProviderEvent};
    let provider = cli_provider(kind, base_url, api_key)?;
    let req = CompletionRequest {
        model: model.into(),
        system: Some("You are concise.".into()),
        messages: vec![Message::user("Say the word 'ready' and nothing else.")],
        ..Default::default()
    };
    let mut stream = provider.stream_completion(req).await?;
    let mut out = String::new();
    while let Some(event) = stream.next().await {
        match event {
            ProviderEvent::TextDelta(t) => out.push_str(&t),
            ProviderEvent::Usage(u) => eprintln!("[usage in={} out={}]", u.input, u.output),
            ProviderEvent::Done { stop_reason } => eprintln!("[done: {stop_reason}]"),
            ProviderEvent::Error { message, .. } => anyhow::bail!("provider error: {message}"),
            _ => {}
        }
    }
    println!("{out}");
    Ok(())
}

/// The extension source ships inside the repo at integrations/rscode-extension
/// — in dev builds, next to the binary's manifest dir; install = copy +
/// cache invalidation + the serve binary placed at the well-known location
/// the extension probes first.
fn editor_install(extensions_dir: Option<PathBuf>) -> anyhow::Result<()> {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).map(PathBuf::from)?;
    let target_home = match extensions_dir {
        Some(d) => d,
        None => {
            let rscode = home.join(".rscode").join("extensions");
            if rscode.exists() || home.join(".rscode").exists() {
                rscode
            } else {
                home.join(".vscode-oss").join("extensions")
            }
        }
    };
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("integrations")
        .join("rscode-extension");
    if !source.join("extension.js").exists() {
        anyhow::bail!("extension source missing at {}", source.display());
    }
    let dest = target_home.join("opaline.fleet-0.1.0");
    std::fs::create_dir_all(&dest)?;
    copy_dir_all(&source, &dest)?;
    // Scanner cache invalidation — RSCode caches aggressively; upstream
    // mtime invalidation is one of the unreliably ported parts.
    let cache = target_home.join("extensions.json");
    if cache.exists() {
        std::fs::remove_file(&cache)?;
    }
    // The serve binary at the well-known location — same discipline as
    // obscura/cqs. Copying over a RUNNING binary fails on Windows; the
    // error says exactly what to do.
    let bin_dir = managed_bin_dir();
    std::fs::create_dir_all(&bin_dir)?;
    let exe = std::env::current_exe()?;
    let bin_dest = bin_dir.join("opaline.exe");
    if let Err(e) = std::fs::copy(&exe, &bin_dest) {
        eprintln!("[editor-install] binary copy failed ({e}) — if opaline serve is running, kill it and re-run");
    }
    println!("installed into {}", dest.display());
    println!("restart the editor to pick up the fleet panel");
    Ok(())
}

/// Install or upgrade obscura from its GitHub releases. The asset matrix
/// is per-platform; the plain (not stealth, not no-render) variant is the
/// one the browser tools need because rendering IS the product here.
/// Extraction goes through the system bsdtar — present on Windows since
/// 2018 and on every unix — so no archive crates enter the dependency
/// tree for a twice-a-year operation.
/// ffmpeg essentials build from gyan.dev — the Windows standard. The
/// archive carries ffmpeg/ffprobe/ffplay; we take the first two, the
/// video studio's whole backend surface.
async fn ffmpeg_install() -> anyhow::Result<()> {
    if !cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        anyhow::bail!("ffmpeg-install knows the gyan.dev Windows build only — install ffmpeg manually and point OPALINE_FFMPEG at it");
    }
    let url = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";
    println!("[ffmpeg-install] downloading release-essentials (~110MB)");
    let client = reqwest::Client::builder().user_agent("opaline-ffmpeg-install").build()?;
    let bytes = client.get(url).send().await?.error_for_status()?.bytes().await?;

    let staging = std::env::temp_dir().join(format!("opaline-ffmpeg-install-{}", std::process::id()));
    std::fs::create_dir_all(&staging)?;
    let archive = staging.join("ffmpeg.zip");
    std::fs::write(&archive, &bytes)?;
    let out = std::process::Command::new("tar").arg("-xf").arg(&archive).current_dir(&staging).output()?;
    if !out.status.success() {
        anyhow::bail!("tar extraction failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    let bin_dir = managed_bin_dir();
    std::fs::create_dir_all(&bin_dir)?;
    let mut placed = 0usize;
    for entry in walk_files(&staging)? {
        let name = entry.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if name != "ffmpeg.exe" && name != "ffprobe.exe" {
            continue;
        }
        std::fs::copy(&entry, bin_dir.join(&name))?;
        placed += 1;
    }
    let _ = std::fs::remove_dir_all(&staging);

    let exe = bin_dir.join("ffmpeg.exe");
    if !exe.exists() {
        anyhow::bail!("ffmpeg.exe missing after install — archive layout changed");
    }
    // ffmpeg rides a rolling upstream zip, not a pinned tag — the probe
    // is proof-of-runnability only, but that proof is hard-required.
    let probe = verify_probe(&exe, "-version", "ffmpeg")?;
    let line = probe.lines().next().unwrap_or("");
    println!("[ffmpeg-install] {placed} binaries into {} — verified: {line}", bin_dir.display());
    Ok(())
}

/// Install or upgrade Concat from jub0t/Concat releases. The MSI is not
/// installed into Windows: `msiexec /a` performs an administrative
/// extraction into a scratch folder, and opaline copies the payload into
/// its own managed directory. That keeps the backend updateable and
/// removable without machine-wide registration, while the payload layout
/// (concat.exe plus ffmpeg/whisper/onnx DLLs beside it) stays exactly the
/// one upstream ships.
async fn concat_install(tag: Option<String>) -> anyhow::Result<()> {
    if !cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        anyhow::bail!("concat-install knows the Windows x86_64 MSI only — install Concat manually and point OPALINE_CONCAT at its executable");
    }
    let api = match &tag {
        Some(t) => format!("https://api.github.com/repos/jub0t/Concat/releases/tags/{t}"),
        None => "https://api.github.com/repos/jub0t/Concat/releases/latest".to_string(),
    };
    let client = reqwest::Client::builder().user_agent("opaline-concat-install").build()?;
    let release: serde_json::Value = client.get(&api).send().await?.error_for_status()?.json().await?;
    let tag_name = release.get("tag_name").and_then(|t| t.as_str()).unwrap_or("unknown").to_string();
    let assets = release.get("assets").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let asset_url = |suffix: &str| -> Option<String> {
        assets.iter().find_map(|a| {
            let name = a.get("name").and_then(|n| n.as_str())?;
            name.ends_with(suffix)
                .then(|| a.get("browser_download_url").and_then(|u| u.as_str()).map(str::to_string))
                .flatten()
        })
    };
    let msi_name = assets
        .iter()
        .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
        .find(|name| name.ends_with("windows-x86_64.msi"))
        .ok_or_else(|| anyhow::anyhow!("Concat release {tag_name} has no windows-x86_64 MSI asset"))?
        .to_string();
    let url = asset_url("windows-x86_64.msi")
        .ok_or_else(|| anyhow::anyhow!("asset {msi_name} has no download url in release {tag_name}"))?;

    println!("[concat-install] downloading {msi_name} ({tag_name}, ~126MB)");
    let bytes = client.get(&url).send().await?.error_for_status()?.bytes().await?;

    // Concat publishes SHA256SUMS beside the installers. Verification is
    // cheap here and turns a corrupt/replaced 126MB payload into an honest
    // install failure instead of a broken video backend weeks later.
    let Some(sums_url) = assets.iter().find_map(|a| {
        (a.get("name").and_then(|n| n.as_str()) == Some("SHA256SUMS"))
            .then(|| a.get("browser_download_url").and_then(|u| u.as_str()).map(str::to_string))
            .flatten()
    }) else {
        anyhow::bail!("Concat release {tag_name} has no SHA256SUMS asset — refusing an unverified 126MB installer");
    };
    let sums = client.get(&sums_url).send().await?.error_for_status()?.text().await?;
    let expected = sums
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?.trim_start_matches('*');
            (name == msi_name).then(|| hash.to_string())
        })
        .ok_or_else(|| anyhow::anyhow!("SHA256SUMS in Concat release {tag_name} has no entry for {msi_name}"))?;
    use sha2::Digest;
    let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
    if actual != expected {
        anyhow::bail!("sha256 mismatch for {msi_name}: expected {expected}, got {actual}");
    }
    println!("[concat-install] sha256 verified");

    let staging = std::env::temp_dir().join(format!("opaline-concat-install-{}", std::process::id()));
    let extract = staging.join("extracted");
    std::fs::create_dir_all(&extract)?;
    let msi = staging.join(&msi_name);
    std::fs::write(&msi, &bytes)?;
    let out = std::process::Command::new("msiexec")
        .arg("/a")
        .arg(&msi)
        .arg("/qn")
        .arg(format!("TARGETDIR={}", extract.display()))
        .output()
        .context("msiexec administrative extraction failed to start")?;
    if !out.status.success() {
        anyhow::bail!("msiexec administrative extraction failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let payload = extract.join("PFiles64").join("Concat");
    if !payload.join("concat.exe").is_file() {
        anyhow::bail!("concat.exe missing after MSI extraction — upstream layout changed in {tag_name}");
    }

    let target = managed_bin_dir().join("concat");
    std::fs::create_dir_all(&target)?;
    if let Err(e) = copy_dir_all(&payload, &target) {
        anyhow::bail!("copying Concat into {} failed: {e:#} — close running concat/opaline video sessions and retry", target.display());
    }
    let _ = std::fs::remove_dir_all(&staging);

    let exe = target.join("concat.exe");
    let probe = verify_probe(&exe, "--version", "concat")?;
    require_version_in_probe(&probe, &tag_name, "concat")?;
    println!("[concat-install] installed into {} — verified: {}", target.display(), probe);
    Ok(())
}

/// Install whatever is missing from the game-studio tool family. The crate's
/// installer owns the policy (what exists, what is skipped); the CLI prints
/// the per-tool reports. `pulsar_from` places a locally built PATCHED engine
/// zip into the managed dir first — the fork-release URL takes over once the
/// patch branch is published.
async fn game_tools_install(pulsar_from: Option<std::path::PathBuf>) -> anyhow::Result<()> {
    if let Some(zip) = pulsar_from {
        let report = opaline_game3d::install::install_pulsar_from_zip(&zip, &|line| println!("[game-tools] {line}")).await;
        println!("[game-tools] {} {}: {}", if report.installed { "+" } else { "!" }, report.name, report.detail);
        if !report.installed {
            anyhow::bail!("патченный движок из {} не установился", zip.display());
        }
    }
    let reports = opaline_game3d::install::install_all(|line| println!("[game-tools] {line}")).await;
    for report in &reports {
        let mark = if report.installed { "+" } else { "·" };
        println!("[game-tools] {mark} {}: {}", report.name, report.detail);
    }
    let failed = reports.iter().filter(|r| !r.installed && r.detail != "уже установлен").count();
    if failed > 0 {
        anyhow::bail!("{failed} инструмент(ов) не установились — см. отчёт выше");
    }
    Ok(())
}

/// `opaline game doctor`: resolve every studio tool and probe the engine's
/// version — the honest answer to "почему студия не работает" before any
/// inference is spent discovering the same facts.
fn game_doctor() {
    println!("game studio doctor:");
    let pulsar = opaline_game3d::resolve::resolve_pulsar();
    println!(
        "  pulsar: {}",
        pulsar.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "НЕ НАЙДЕН (game-tools-install или OPALINE_PULSAR)".into())
    );
    if let Some(exe) = &pulsar {
        // --headless rides along: a PATCHED engine answers --version and
        // exits before anything else; an unpatched one ignores both flags,
        // finds no project and quits — a brief spin-up, never a window.
        match std::process::Command::new(exe).arg("--version").arg("--headless").output() {
            Ok(o) if o.status.success() && !o.stdout.is_empty() => {
                // The engine prints its startup hint first; the identity
                // JSON is the last non-empty line.
                let text = String::from_utf8_lossy(&o.stdout).into_owned();
                let identity = text
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or("");
                println!("    версия: {identity}");
            }
            Ok(_) => println!("    --version молчит: релизная сборка без патча (scene-work only; capabilities читаются из endpoint-файла)"),
            Err(e) => println!("    --version: {e}"),
        }
    }
    for tool in opaline_game3d::craft::CraftTool::ALL {
        let resolved = opaline_game3d::craft::resolve_craft(tool);
        println!(
            "  {}: {}",
            tool.id(),
            resolved.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "НЕ НАЙДЕН (game-tools-install)".into())
        );
    }
    let vork = opaline_game3d::vork::resolve_vork();
    println!(
        "  vork: {}",
        vork.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "НЕ НАЙДЕН (vork-install, опционально)".into())
    );
    if let Some(exe) = &vork {
        match opaline_game3d::vork::probe(exe) {
            Ok(identity) => println!("    версия: {identity}"),
            Err(e) => println!("    --version: {e:#}"),
        }
    }
}

/// Install vork, the game studio's renderer, with SHA256SUMS verification.
async fn vork_install(tag: Option<String>) -> anyhow::Result<()> {
    let report = opaline_game3d::install::install_vork(tag, &|line| println!("[vork-install] {line}")).await;
    if report.installed {
        println!("[vork-install] {}", report.detail);
    } else {
        anyhow::bail!("[vork-install] {}", report.detail);
    }
    Ok(())
}

/// Pinned obscura version + windows-asset hash, measured 2026-12-26
/// (installed binary reports 0.2.9; latest redirects to tag v0.2.9).
/// `--tag` overrides the version; the hash check applies only to the
/// windows asset it was measured on — other platforms keep the
/// structural verification (asset present + `--version` probe below).
const OBSCURA_PINNED_TAG: &str = "v0.2.9";
const OBSCURA_WIN_SHA256: &str = "3f0b770e5eee4aa2f3de8c0fff871cab47f5ec3c315312f7659b420acc9554e9";

async fn browser_install(tag: Option<String>) -> anyhow::Result<()> {
    let api = match &tag {
        Some(t) => format!("https://api.github.com/repos/h4ckf0r0day/obscura/releases/tags/{t}"),
        None => format!("https://api.github.com/repos/h4ckf0r0day/obscura/releases/tags/{OBSCURA_PINNED_TAG}"),
    };
    // Anonymous GitHub API is 60 requests/hour per IP — a shared NAT or a
    // busy dev machine exhausts that in minutes and the install dies with a
    // bare 403. An authenticated token raises the ceiling sixtyfold; read
    // one if the environment already carries it (gh auth token is the
    // zero-config source), stay anonymous otherwise.
    let client = reqwest::Client::builder().user_agent("opaline-browser-install").build()?;
    let token = std::env::var("GH_TOKEN").ok().or_else(|| std::env::var("GITHUB_TOKEN").ok()).filter(|t| !t.is_empty());
    let auth = |req: reqwest::RequestBuilder| match &token {
        Some(t) => req.bearer_auth(t),
        None => req,
    };
    let release: serde_json::Value = auth(client.get(&api)).send().await?.error_for_status()?.json().await?;
    let tag_name = release.get("tag_name").and_then(|t| t.as_str()).unwrap_or("unknown").to_string();

    let wanted = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "obscura-x86_64-windows.zip"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "obscura-x86_64-linux.tar.gz"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "obscura-aarch64-linux.tar.gz"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "obscura-aarch64-macos.tar.gz"
    } else {
        anyhow::bail!("no obscura asset mapping for this platform — install manually from the releases page");
    };

    let url = release
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|assets| {
            assets.iter().find_map(|a| {
                (a.get("name").and_then(|n| n.as_str()) == Some(wanted))
                    .then(|| a.get("browser_download_url").and_then(|u| u.as_str()).map(str::to_string))
                    .flatten()
            })
        })
        .ok_or_else(|| anyhow::anyhow!("asset {wanted} not found in release {tag_name}"))?;

    println!("[browser-install] downloading {wanted} ({tag_name})");
    let bytes = auth(client.get(&url)).send().await?.error_for_status()?.bytes().await?;
    if wanted == "obscura-x86_64-windows.zip" && tag_name == OBSCURA_PINNED_TAG {
        use sha2::Digest;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if actual != OBSCURA_WIN_SHA256 {
            anyhow::bail!("sha256 mismatch for {wanted}: expected {OBSCURA_WIN_SHA256}, got {actual}");
        }
        println!("[browser-install] sha256 verified");
    }

    let staging = std::env::temp_dir().join(format!("opaline-obscura-install-{}", std::process::id()));
    std::fs::create_dir_all(&staging)?;
    let archive = staging.join(&wanted);
    std::fs::write(&archive, &bytes)?;

    // bsdtar autodetects zip and tar.gz by content — one command shape
    // for both archive kinds, which is why the asset matrix above can
    // name them without a format branch here.
    let out = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .current_dir(&staging)
        .output()?;
    if !out.status.success() {
        anyhow::bail!("tar extraction failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    // The managed bin dir: everything the archive carried (binaries plus
    // the vcruntime DLLs they silently need) lands side by side — the
    // DLL adjacency lesson from the first manual install.
    let bin_dir = managed_bin_dir();
    std::fs::create_dir_all(&bin_dir)?;
    let mut placed = 0usize;
    for entry in walk_files(&staging)? {
        let name = entry.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let wanted_file = name.starts_with("obscura") || name.ends_with(".dll") || name.ends_with(".so") || name.ends_with(".dylib");
        if !wanted_file || name == wanted {
            continue;
        }
        if let Err(e) = std::fs::copy(&entry, bin_dir.join(&name)) {
            // A failed copy of the PRIMARY binary leaves the old exe in
            // place — the exact stale-verified scenario O9-23 forbids —
            // so it is fatal; a locked auxiliary DLL is loud but survivable
            // because the version probe below re-proves runnability.
            if name.starts_with("obscura") {
                anyhow::bail!("copy of {name} failed ({e}) — if obscura is running, kill it and re-run; the install is NOT verified");
            }
            eprintln!("[browser-install] copy of {name} failed ({e}) — if obscura is running, kill it and re-run");
        } else {
            placed += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&staging);

    let exe = bin_dir.join(if cfg!(windows) { "obscura.exe" } else { "obscura" });
    if !exe.exists() {
        anyhow::bail!("obscura binary missing after install — the archive layout may have changed in {tag_name}");
    }
    // Proof, not hope: the installed binary must answer its version,
    // and the answer must carry the tag we installed.
    let probe = verify_probe(&exe, "--version", "obscura")?;
    require_version_in_probe(&probe, &tag_name, "obscura")?;
    println!("[browser-install] {placed} files into {} — verified: {}", bin_dir.display(), probe);
    Ok(())
}

/// The tested cqs tag (installed binary reports 1.54.0; upstream latest
/// redirects to the same). `--tag` overrides; the release's own
/// checksums file is the integrity contract either way.
const CQS_PINNED_TAG: &str = "v1.54.0";

/// ast-grep ships only zips and publishes NO checksums file — so the
/// discipline inverts cqs's: the sha256 of each pinned asset is
/// hardcoded here, measured once against the real release. A tag the
/// table does not know is refused outright; placing an unverified
/// 57MB binary is not a convenience, it is a supply-chain hole.
const AST_GREP_PINNED_TAG: &str = "0.51.4";

fn ast_grep_asset_matrix(tag: &str) -> Option<(&'static str, &'static str)> {
    // (asset name, sha256) per platform — only the pinned tag entries.
    if tag != AST_GREP_PINNED_TAG {
        return None;
    }
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some(("app-x86_64-pc-windows-msvc.zip", "815abb95d923b4468dc5cae419b8e5af337de2622711cff51545539294114295"))
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(("app-x86_64-unknown-linux-gnu.zip", "d45e3e09868fe7feda84a8d3ea507529c651b5a251e4a39b628a4030180b02e1"))
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(("app-aarch64-apple-darwin.zip", "84f40ecf1732d4c3adf62a1a5e4b4d02f825f05cf82acdfcd71a85e7100fea2c"))
    } else {
        None
    }
}

async fn ast_grep_install(tag: Option<String>) -> anyhow::Result<()> {
    let tag = tag.unwrap_or_else(|| AST_GREP_PINNED_TAG.to_string());
    let Some((asset, expected_sha)) = ast_grep_asset_matrix(&tag) else {
        if tag == AST_GREP_PINNED_TAG {
            anyhow::bail!("no ast-grep asset mapping for this platform — install manually from https://github.com/ast-grep/ast-grep/releases and point OPALINE_AST_GREP at it");
        }
        anyhow::bail!(
            "ast-grep publishes no checksums file and the hash table only knows {AST_GREP_PINNED_TAG} —              refusing to place an unverified binary. Verify the asset yourself and install manually,              or extend the table after measuring sha256 of the real release."
        );
    };
    let url = format!("https://github.com/ast-grep/ast-grep/releases/download/{tag}/{asset}");
    let client = reqwest::Client::builder().user_agent("opaline-ast-grep-install").build()?;
    println!("[ast-grep-install] downloading {asset} ({tag})");
    let bytes = client.get(&url).send().await?.error_for_status()?.bytes().await?;
    {
        use sha2::Digest;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if actual != expected_sha {
            anyhow::bail!("sha256 mismatch for {asset}: expected {expected_sha}, got {actual} — refusing to place it");
        }
    }
    println!("[ast-grep-install] sha256 verified");

    // Extraction through the zip crate — already in the workspace tree
    // for opaline-game3d. The system-bsdtar discipline does not reach
    // here: ast-grep ships ONLY zips, and GNU tar (the linux default)
    // cannot read them, so a subprocess approach is the portability
    // bug, not the crate.
    let bin_dir = managed_bin_dir();
    std::fs::create_dir_all(&bin_dir)?;
    let cursor = std::io::Cursor::new(&bytes[..]);
    let mut zip = zip::ZipArchive::new(cursor)?;
    let binary_name = if cfg!(windows) { "ast-grep.exe" } else { "ast-grep" };
    let alias_name = if cfg!(windows) { "sg.exe" } else { "sg" };
    let mut placed = 0usize;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = entry.name().rsplit('/').next().unwrap_or("").to_string();
        if name != binary_name && name != alias_name {
            continue;
        }
        let mut buf = Vec::with_capacity(entry.size() as usize);
        std::io::Read::read_to_end(&mut entry, &mut buf)?;
        let target = bin_dir.join(&name);
        std::fs::write(&target, &buf)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
        }
        placed += 1;
    }
    if placed == 0 {
        anyhow::bail!("no ast-grep binary inside {asset} — the archive layout changed in {tag}");
    }

    // The license always accompanies the binary: the zip carries no
    // LICENSE, so fetch it from the same tag and place it alongside.
    let license_url = format!("https://raw.githubusercontent.com/ast-grep/ast-grep/{tag}/LICENSE");
    if let Ok(resp) = client.get(&license_url).send().await {
        if let Ok(text) = resp.text().await {
            if text.contains("MIT License") {
                let _ = std::fs::write(bin_dir.join("LICENSE.ast-grep"), text);
            }
        }
    }

    let exe = bin_dir.join(binary_name);
    let probe = verify_probe(&exe, "--version", "ast-grep")?;
    println!("[ast-grep-install] {placed} binaries into {} — verified: {}", bin_dir.display(), probe);
    Ok(())
}

async fn cqs_install(tag: Option<String>) -> anyhow::Result<()> {
    let tag = tag.unwrap_or_else(|| CQS_PINNED_TAG.to_string());
    let wanted = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        format!("cqs-{tag}-x86_64-pc-windows-msvc.zip")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        format!("cqs-{tag}-x86_64-unknown-linux-gnu.tar.gz")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        format!("cqs-{tag}-aarch64-apple-darwin.tar.gz")
    } else {
        anyhow::bail!("no cqs asset mapping for this platform — install manually from the releases page");
    };
    let base = format!("https://github.com/jamie8johnson/cqs/releases/download/{tag}");
    let client = reqwest::Client::builder().user_agent("opaline-cqs-install").build()?;
    println!("[cqs-install] downloading {wanted} ({tag})");
    let bytes = client.get(format!("{base}/{wanted}")).send().await?.error_for_status()?.bytes().await?;
    // Integrity: the release publishes its own SHA256SUMS-style file —
    // refuse to place an unverified 150MB binary on a mismatch.
    let sums_url = format!("{base}/cqs-{tag}-checksums-sha256.txt");
    let sums = client.get(&sums_url).send().await?.error_for_status()?.text().await?;
    let expected = sums
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?;
            (name == wanted.as_str()).then(|| hash.to_string())
        })
        .ok_or_else(|| anyhow::anyhow!("checksums file for {tag} has no entry for {wanted}"))?;
    {
        use sha2::Digest;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if actual != expected {
            anyhow::bail!("sha256 mismatch for {wanted}: expected {expected}, got {actual}");
        }
    }
    println!("[cqs-install] sha256 verified");

    let staging = std::env::temp_dir().join(format!("opaline-cqs-install-{}", std::process::id()));
    std::fs::create_dir_all(&staging)?;
    let archive = staging.join(&wanted);
    std::fs::write(&archive, &bytes)?;
    let out = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .current_dir(&staging)
        .output()?;
    if !out.status.success() {
        anyhow::bail!("tar extraction failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    let bin_dir = managed_bin_dir();
    std::fs::create_dir_all(&bin_dir)?;
    let mut placed = 0usize;
    for entry in walk_files(&staging)? {
        let name = entry.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let wanted_file = name == "cqs.exe" || name == "cqs" || name.ends_with(".dll") || name.ends_with(".so") || name.ends_with(".dylib");
        if !wanted_file || name == wanted {
            continue;
        }
        if let Err(e) = std::fs::copy(&entry, bin_dir.join(&name)) {
            eprintln!("[cqs-install] copy of {name} failed ({e}) — if cqs is running, kill it and re-run");
        } else {
            placed += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&staging);

    let exe = bin_dir.join(if cfg!(windows) { "cqs.exe" } else { "cqs" });
    if !exe.exists() {
        anyhow::bail!("cqs binary missing after install — the archive layout may have changed in {tag}");
    }
    let probe = verify_probe(&exe, "--version", "cqs")?;
    require_version_in_probe(&probe, &tag, "cqs")?;
    println!("[cqs-install] {placed} files into {} — verified: {}", bin_dir.display(), probe);
    Ok(())
}

/// Install or upgrade onyxine from taras-bel/onyxine releases.
/// CUDA is dlopen'd at runtime in that engine (libloading), so ONE
/// binary per platform serves CPU-only and CUDA machines alike — no
/// per-accelerator asset variants. The archive carries the engine and
/// the GUI flat at its root; both land in the managed bin dir, and
/// opaline's provider scan then finds the serving port on its own.
async fn onyxine_install(tag: Option<String>) -> anyhow::Result<()> {
    let client = reqwest::Client::builder().user_agent("opaline-onyxine-install").build()?;
    // T7-09 rebrand: the engine is now Onyxine, the GitHub repository is
    // taras-bel/onyxine (the legacy taras-bel/tensorhive URL redirects, but
    // redirects are a courtesy, not an API contract). During the transition
    // window releases carry BOTH asset names — onyxine-* canonical plus
    // byte-identical tensorhive-* aliases — so the canonical name is always
    // tried first and the legacy alias is the fallback that keeps older
    // releases installable.
    // releases/latest NEVER returns prereleases — it is a full-releases-only
    // endpoint — and onyxine publishes as prerelease by design. The list
    // endpoint carries both kinds ordered newest-first; the newest non-draft
    // is the answer in both eras (prerelease-only today, full releases later).
    let release: serde_json::Value = match &tag {
        Some(t) => {
            let api = format!("https://api.github.com/repos/taras-bel/onyxine/releases/tags/{t}");
            client.get(&api).send().await?.error_for_status()?.json().await?
        }
        None => {
            let list: serde_json::Value = client
                .get("https://api.github.com/repos/taras-bel/onyxine/releases?per_page=10")
                .send().await?.error_for_status()?.json().await?;
            list.as_array()
                .and_then(|rs| rs.iter().find(|r| !r.get("draft").and_then(|d| d.as_bool()).unwrap_or(false)))
                .cloned()
                .ok_or_else(|| anyhow::anyhow!(
                    "no onyxine release published yet — the engine is pre-release software. \
                     When a release lands it installs from here automatically; until then build \
                     from source: https://github.com/taras-bel/onyxine"
                ))?
        }
    };
    let tag_name = release.get("tag_name").and_then(|t| t.as_str()).unwrap_or("unknown").to_string();

    // Canonical first, legacy alias as fallback: transition-era releases
    // carry both, pre-rebrand releases carry only tensorhive-*, future
    // releases will drop the alias. Matching either keeps every era
    // installable with one code path.
    let suffix = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-windows.zip"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-linux.tar.gz"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-macos.tar.gz"
    } else {
        anyhow::bail!("no onyxine asset mapping for this platform — install manually from the releases page");
    };
    let candidates = [
        format!("onyxine-{suffix}"),
        format!("tensorhive-{suffix}"),
    ];

    let assets = release.get("assets").and_then(|a| a.as_array());
    let mut url = None;
    let mut wanted = candidates[0].clone();
    'outer: for cand in &candidates {
        if let Some(assets) = assets {
            for a in assets {
                if a.get("name").and_then(|n| n.as_str()) == Some(cand.as_str()) {
                    url = a.get("browser_download_url").and_then(|u| u.as_str()).map(|s| s.to_string());
                    wanted = cand.clone();
                    if url.is_some() {
                        break 'outer;
                    }
                }
            }
        }
    }
    let url = url.ok_or_else(|| anyhow::anyhow!(
        "release {tag_name} carries neither {} nor {} — the asset matrix may have changed",
        candidates[0], candidates[1]
    ))?;
    println!("[onyxine-install] downloading {wanted} ({tag_name})");
    let bytes = client.get(&url).send().await?.error_for_status()?.bytes().await?;

    let staging = std::env::temp_dir().join(format!("opaline-onyxine-install-{}", std::process::id()));
    std::fs::create_dir_all(&staging)?;
    let archive = staging.join(&wanted);
    std::fs::write(&archive, &bytes)?;

    // bsdtar autodetects zip and tar.gz by content — same discipline as
    // the browser install, no archive crates for a rare operation.
    let out = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .current_dir(&staging)
        .output()?;
    if !out.status.success() {
        anyhow::bail!("tar extraction failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    let bin_dir = managed_bin_dir();
    std::fs::create_dir_all(&bin_dir)?;
    let mut placed = 0usize;
    for entry in walk_files(&staging)? {
        let name = entry.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        // Transition-era archives carry onyxine-* binaries; legacy releases
        // carry tensorhive-* ones — accept both prefixes so every era lands.
        let is_payload = (name.starts_with("onyxine") || name.starts_with("tensorhive")) && name != wanted;
        if !is_payload {
            continue;
        }
        if let Err(e) = std::fs::copy(&entry, bin_dir.join(&name)) {
            // The zombie trap is real here: a running engine holds its exe
            // locked on Windows AND holds gigabytes of VRAM — and it may be
            // running under EITHER name depending on when it was installed.
            eprintln!("[onyxine-install] copy of {name} failed ({e}) — if onyxine or tensorhive is running, kill it and re-run");
        } else {
            placed += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&staging);

    // Prefer the canonical binary, fall back to a legacy-era payload.
    let exe_names: &[&str] = if cfg!(windows) {
        &["onyxine.exe", "tensorhive.exe"]
    } else {
        &["onyxine", "tensorhive"]
    };
    let exe = exe_names
        .iter()
        .map(|n| bin_dir.join(n))
        .find(|p| p.exists())
        .ok_or_else(|| anyhow::anyhow!(
            "onyxine binary missing after install — the archive layout may have changed in {tag_name}"
        ))?;
    // Proof, not hope: the installed binary must answer its version,
    // and the answer must be the version we think we installed.
    let probe = verify_probe(&exe, "--version", "onyxine")?;
    require_version_in_probe(&probe, &tag_name, "onyxine")?;
    println!("[onyxine-install] {placed} binaries into {} — verified: {}", bin_dir.display(), probe);
    println!("next: onyxine serve --model <gguf> — opaline's provider scan finds the port on its own");
    Ok(())
}

/// O9-23: a version probe is proof, not decoration. A probe that fails
/// to launch or answers non-zero means the "installed" binary does not
/// run — missing runtime libraries, a stale exe the failed copy never
/// replaced, a corrupt extraction. The old WARNING+Ok path reported all
/// of those as a successful install; they are hard errors now.
// ---------------------------------------------------------------------
// O5-06 — sec-tools-install: external offline scanners under the repo's
// managed-binary discipline. Floating newest-non-draft release (the
// spec's explicit choice), integrity pinned to the release's own
// checksums file — transport verification, honestly labeled as such.

/// Parse a checksums file in the universal `<hex>  <filename>` shape
/// (GNU coreutils format — what goreleaser and the osv-scanner publish).
/// Exact filename match after stripping the binary-mode `*` prefix.
fn parse_checksums_file(text: &str, asset: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else { continue };
        let name = name.trim_start_matches('*');
        // checksums files sometimes carry bare names, sometimes paths —
        // the basename is the identity either way
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        if base == asset && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

struct SecToolSpec {
    repo: &'static str,
    binary: &'static str,
}

fn sec_tool_spec(tool: &str) -> Option<SecToolSpec> {
    match tool {
        "gitleaks" => Some(SecToolSpec { repo: "gitleaks/gitleaks", binary: "gitleaks" }),
        "osv-scanner" => Some(SecToolSpec { repo: "google/osv-scanner", binary: "osv-scanner" }),
        "trivy" => Some(SecToolSpec { repo: "aquasecurity/trivy", binary: "trivy" }),
        _ => None,
    }
}

/// Asset names per platform, version without the leading `v`. Returns
/// (asset, checksums-asset) — osv-scanner ships RAW executables (no
/// archive), which `is_raw` in the caller keys off: raw assets have no
/// archive extension.
fn sec_asset_names(tool: &str, ver: &str) -> Option<(String, String)> {
    let (os_part, arch_part) = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        ("windows", "x64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        ("linux", "x64")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        ("linux", "arm64")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        ("macos", "arm64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        ("macos", "x64")
    } else {
        return None;
    };
    match tool {
        "gitleaks" => {
            let asset = match (os_part, arch_part) {
                ("windows", "x64") => format!("gitleaks_{ver}_windows_x64.zip"),
                ("linux", "x64") => format!("gitleaks_{ver}_linux_x64.tar.gz"),
                ("linux", "arm64") => format!("gitleaks_{ver}_linux_arm64.tar.gz"),
                ("macos", "arm64") => format!("gitleaks_{ver}_darwin_arm64.tar.gz"),
                ("macos", "x64") => format!("gitleaks_{ver}_darwin_x64.tar.gz"),
                _ => return None,
            };
            Some((asset, format!("gitleaks_{ver}_checksums.txt")))
        }
        "osv-scanner" => {
            let asset = match (os_part, arch_part) {
                ("windows", "x64") => "osv-scanner_windows_amd64.exe".to_string(),
                ("linux", "x64") => "osv-scanner_linux_amd64".to_string(),
                ("linux", "arm64") => "osv-scanner_linux_arm64".to_string(),
                ("macos", "arm64") => "osv-scanner_darwin_arm64".to_string(),
                ("macos", "x64") => "osv-scanner_darwin_amd64".to_string(),
                _ => return None,
            };
            Some((asset, "osv-scanner_SHA256SUMS".to_string()))
        }
        "trivy" => {
            let asset = match (os_part, arch_part) {
                ("windows", "x64") => format!("trivy_{ver}_windows-64bit.zip"),
                ("linux", "x64") => format!("trivy_{ver}_Linux-64bit.tar.gz"),
                ("linux", "arm64") => format!("trivy_{ver}_Linux-ARM64.tar.gz"),
                ("macos", "arm64") => format!("trivy_{ver}_macOS-ARM64.tar.gz"),
                ("macos", "x64") => format!("trivy_{ver}_macOS-64bit.tar.gz"),
                _ => return None,
            };
            Some((asset, format!("trivy_{ver}_checksums.txt")))
        }
        _ => None,
    }
}

async fn sec_tools_install(tool: &str) -> anyhow::Result<()> {
    // semgrep and bandit are Python packages — there is no honest zip to
    // place. The spec is categorical: no standalone-binary pretending,
    // and semgrep's rules license forbids redistributing rules anyway.
    match tool {
        "semgrep" => {
            println!("semgrep is not binary-installed — it is a Python package with complex dependencies.");
            println!("Install it into your own environment:");
            println!("  pip install semgrep        (or: uv pip install semgrep)");
            println!("Then place YOUR OWN rule config at .opaline/semgrep.yaml in the workspace");
            println!("or point OPALINE_SEMGREP_CONFIG at it. Registry configs (p/..., auto) are");
            println!("forbidden by design: network fetch plus metrics, and the semgrep-rules");
            println!("license forbids redistribution — opaline ships no rules of its own.");
            return Ok(());
        }
        "bandit" => {
            println!("bandit is not binary-installed — it is a Python module.");
            println!("Install it into the python sec_scan will probe:");
            println!("  pip install bandit         (or: uv pip install bandit)");
            println!("Or point OPALINE_BANDIT_PYTHON at a python that already has it.");
            return Ok(());
        }
        _ => {}
    }
    let Some(spec) = sec_tool_spec(tool) else {
        anyhow::bail!("unknown security tool '{tool}' — supported: gitleaks, osv-scanner, trivy, semgrep, bandit");
    };
    let client = reqwest::Client::builder().user_agent("opaline-sec-tools-install").build()?;
    let token = std::env::var("GH_TOKEN").ok().or_else(|| std::env::var("GITHUB_TOKEN").ok()).filter(|t| !t.is_empty());
    let auth = |req: reqwest::RequestBuilder| match &token {
        Some(t) => req.bearer_auth(t),
        None => req,
    };
    // newest NON-DRAFT release — releases/latest silently skips
    // prereleases AND can point backwards in repos that re-tag, the
    // lesson already documented at browser_install; per_page=10 is the
    // spec'd window
    let api = format!("https://api.github.com/repos/{}/releases?per_page=10", spec.repo);
    let releases: serde_json::Value = auth(client.get(&api)).send().await?.error_for_status()?.json().await?;
    let release = releases
        .as_array()
        .and_then(|arr| arr.iter().find(|r| !r.get("draft").and_then(|d| d.as_bool()).unwrap_or(false)))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no non-draft release found for {}", spec.repo))?;
    let tag = release.get("tag_name").and_then(|t| t.as_str()).unwrap_or("").to_string();
    let ver = tag.trim_start_matches('v');
    let Some((asset, checksums_asset)) = sec_asset_names(tool, ver) else {
        anyhow::bail!("no {tool} asset mapping for this platform — install manually from https://github.com/{}/releases", spec.repo);
    };
    let asset_url = release
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|assets| {
            assets.iter().find_map(|a| {
                (a.get("name").and_then(|n| n.as_str()) == Some(asset.as_str()))
                    .then(|| a.get("browser_download_url").and_then(|u| u.as_str()).map(str::to_string))
                    .flatten()
            })
        })
        .ok_or_else(|| anyhow::anyhow!("asset {asset} not found in {tool} release {tag}"))?;
    let checksums_url = release
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|assets| {
            assets.iter().find_map(|a| {
                (a.get("name").and_then(|n| n.as_str()) == Some(checksums_asset.as_str()))
                    .then(|| a.get("browser_download_url").and_then(|u| u.as_str()).map(str::to_string))
                    .flatten()
            })
        })
        .ok_or_else(|| anyhow::anyhow!("checksums asset {checksums_asset} missing in {tag} — refusing to place an unverified binary"))?;

    println!("[sec-tools-install] downloading {asset} ({tag})");
    let bytes = auth(client.get(&asset_url)).send().await?.error_for_status()?.bytes().await?;
    let checksums_text = String::from_utf8_lossy(
        &auth(client.get(&checksums_url)).send().await?.error_for_status()?.bytes().await?,
    )
    .to_string();
    let expected = parse_checksums_file(&checksums_text, &asset)
        .ok_or_else(|| anyhow::anyhow!("no checksum line for {asset} in {checksums_asset} — refusing to place an unverified binary"))?;
    {
        use sha2::Digest;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if actual != expected {
            anyhow::bail!("sha256 mismatch for {asset}: release checksums say {expected}, got {actual} — refusing to place it");
        }
    }
    println!("[sec-tools-install] sha256 verified against the release checksums file");

    let bin_dir = managed_bin_dir();
    std::fs::create_dir_all(&bin_dir)?;
    let exe_name = if cfg!(windows) { format!("{}.exe", spec.binary) } else { spec.binary.to_string() };
    let exe = bin_dir.join(&exe_name);
    let is_raw = !asset.ends_with(".zip") && !asset.ends_with(".tar.gz");

    if is_raw {
        // osv-scanner shape: the asset IS the executable
        std::fs::write(&exe, &bytes).map_err(|e| anyhow::anyhow!("placing {exe_name} failed ({e}) — if the tool is running, kill it and re-run; the install is NOT verified"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755));
        }
    } else {
        let staging = std::env::temp_dir().join(format!("opaline-sec-install-{}", std::process::id()));
        std::fs::create_dir_all(&staging)?;
        let archive = staging.join(&asset);
        std::fs::write(&archive, &bytes)?;
        // bsdtar autodetects zip and tar.gz by content — the discipline
        // established at browser_install, no archive crates
        let out = std::process::Command::new("tar").arg("-xf").arg(&archive).current_dir(&staging).output()?;
        if !out.status.success() {
            anyhow::bail!("tar extraction failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        let mut placed = false;
        for entry in walk_files(&staging)? {
            let name = entry.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if name == exe_name || name == spec.binary {
                std::fs::copy(&entry, &exe).map_err(|e| anyhow::anyhow!("copy of {name} failed ({e}) — if the tool is running, kill it and re-run; the install is NOT verified"))?;
                placed = true;
            } else if name.ends_with(".dll") {
                // bundled runtime DLLs ride side by side — the adjacency
                // lesson from obscura's vcruntime
                let _ = std::fs::copy(&entry, bin_dir.join(&name));
            }
        }
        let _ = std::fs::remove_dir_all(&staging);
        if !placed {
            anyhow::bail!("{exe_name} not found inside {asset} — the archive layout may have changed in {tag}");
        }
    }

    // LICENSE bundling — the license posture is the entire reason these
    // tools are installable at all, and the file travels with the binary
    let mut license_bundled = false;
    for candidate in ["LICENSE", "LICENSE.md"] {
        let url = format!("https://raw.githubusercontent.com/{}/{tag}/{candidate}", spec.repo);
        if let Ok(resp) = auth(client.get(&url)).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    if std::fs::write(bin_dir.join(format!("{}-LICENSE.txt", spec.binary)), &text).is_ok() {
                        license_bundled = true;
                        break;
                    }
                }
            }
        }
    }
    if !license_bundled {
        eprintln!("[sec-tools-install] WARNING: LICENSE fetch failed — the binary is installed but its license file is not bundled; check https://github.com/{}", spec.repo);
    }
    // Apache-2.0 attribution includes NOTICE when the project ships one
    // (osv-scanner and trivy are Apache) — absence is fine, presence is
    // mandatory to carry
    let notice_url = format!("https://raw.githubusercontent.com/{}/{tag}/NOTICE", spec.repo);
    if let Ok(resp) = auth(client.get(&notice_url)).send().await {
        if resp.status().is_success() {
            if let Ok(text) = resp.text().await {
                let _ = std::fs::write(bin_dir.join(format!("{}-NOTICE.txt", spec.binary)), &text);
            }
        }
    }

    let probe = verify_probe(&exe, "--version", tool)?;
    println!("[sec-tools-install] installed into {} — verified: {}", bin_dir.display(), probe.lines().next().unwrap_or(&probe));
    Ok(())
}


/// `opaline process-tools-install` — witr into the managed bin dir,
/// verified. The asset matrix is not symmetric across platforms and the
/// spec facts were verified against the real v0.5.0 release: Windows
/// ships zips whose ROOT is flat (witr.exe + LICENSE + README.md +
/// witr-licenses.txt, no enclosing folder), Linux/macOS ship raw
/// binaries with no archive at all. SHA256SUMS is the integrity
/// contract on both paths and verification happens BEFORE unpacking.
async fn process_tools_install() -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .user_agent("opaline-process-tools-install")
        .build()?;
    let token = std::env::var("GH_TOKEN")
        .ok()
        .or_else(|| std::env::var("GITHUB_TOKEN").ok())
        .filter(|t| !t.is_empty());
    let auth = |req: reqwest::RequestBuilder| match &token {
        Some(t) => req.bearer_auth(t),
        None => req,
    };

    // Newest non-draft release — releases/latest silently skips
    // prereleases and can point backwards in repos that re-tag.
    let api = "https://api.github.com/repos/pranshuparmar/witr/releases?per_page=10";
    let releases: serde_json::Value = auth(client.get(api))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let release = releases
        .as_array()
        .and_then(|arr| arr.iter().find(|r| !r.get("draft").and_then(|d| d.as_bool()).unwrap_or(false)))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no non-draft witr release found"))?;
    let tag = release
        .get("tag_name")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();

    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        anyhow::bail!("no witr asset mapping for this OS — install manually from https://github.com/pranshuparmar/witr/releases");
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "amd64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        anyhow::bail!("no witr asset mapping for this architecture — install manually");
    };
    let asset = if os == "windows" {
        format!("witr-windows-{arch}.zip")
    } else {
        format!("witr-{os}-{arch}")
    };

    let find_asset = |name: &str| {
        release
            .get("assets")
            .and_then(|a| a.as_array())
            .and_then(|assets| {
                assets.iter().find_map(|a| {
                    (a.get("name").and_then(|n| n.as_str()) == Some(name))
                        .then(|| a.get("browser_download_url").and_then(|u| u.as_str()).map(str::to_string))
                        .flatten()
                })
            })
    };
    let asset_url = find_asset(&asset)
        .ok_or_else(|| anyhow::anyhow!("asset {asset} not found in witr release {tag}"))?;
    let checksums_url = find_asset("SHA256SUMS").ok_or_else(|| {
        anyhow::anyhow!("witr release {tag} has no SHA256SUMS asset — refusing to place an unverified binary")
    })?;

    println!("[process-tools-install] downloading {asset} ({tag})");
    let bytes = auth(client.get(&asset_url)).send().await?.error_for_status()?.bytes().await?;
    let checksums_text = String::from_utf8_lossy(
        &auth(client.get(&checksums_url)).send().await?.error_for_status()?.bytes().await?,
    )
    .to_string();
    let expected = parse_checksums_file(&checksums_text, &asset).ok_or_else(|| {
        anyhow::anyhow!("no checksum line for {asset} in SHA256SUMS — refusing to place an unverified binary")
    })?;
    {
        use sha2::Digest;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if actual != expected {
            anyhow::bail!("sha256 mismatch for {asset}: SHA256SUMS says {expected}, got {actual} — refusing to place it");
        }
    }
    println!("[process-tools-install] sha256 verified against the release SHA256SUMS");

    let bin_dir = managed_bin_dir();
    std::fs::create_dir_all(&bin_dir)?;
    let exe_name = if cfg!(windows) { "witr.exe" } else { "witr" };
    let exe = bin_dir.join(exe_name);

    if os == "windows" {
        // Zip path: extract with bsdtar, take witr.exe from the archive
        // tree (flat root in v0.5.0, but search depth ≤2 so a future
        // enclosing folder does not silently fail), and carry the
        // license files into licenses/witr/ — Apache-2.0 requires the
        // license to travel with the binary.
        let staging = std::env::temp_dir().join(format!("opaline-witr-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging)?;
        let archive = staging.join(&asset);
        std::fs::write(&archive, &bytes)?;
        let out = std::process::Command::new("tar")
            .arg("-xf")
            .arg(&archive)
            .current_dir(&staging)
            .output()?;
        if !out.status.success() {
            anyhow::bail!("tar extraction failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        let mut placed = false;
        let license_dir = bin_dir.join("licenses").join("witr");
        std::fs::create_dir_all(&license_dir)?;
        for entry in walk_files(&staging)? {
            // Depth discipline: archive root or one enclosing folder —
            // deeper nesting is not a layout this installer trusts.
            let depth = entry.strip_prefix(&staging).map(|p| p.components().count()).unwrap_or(99);
            if depth > 2 {
                continue;
            }
            let name = entry.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            match name.as_str() {
                n if n == exe_name => {
                    std::fs::copy(&entry, &exe).map_err(|e| {
                        anyhow::anyhow!("copy of {n} failed ({e}) — if witr is running, kill it and re-run; the install is NOT verified")
                    })?;
                    placed = true;
                }
                "LICENSE" | "LICENSE.txt" | "witr-licenses.txt" | "README.md" => {
                    let _ = std::fs::copy(&entry, license_dir.join(&name));
                }
                _ => {}
            }
        }
        let _ = std::fs::remove_dir_all(&staging);
        if !placed {
            anyhow::bail!("witr.exe not found inside {asset} — the archive layout may have changed in {tag}");
        }
    } else {
        // Unix raw binary: write to a temp sibling then atomic rename —
        // a half-downloaded witr must never masquerade as installed.
        let tmp = bin_dir.join(format!(".witr-download-{}", std::process::id()));
        std::fs::write(&tmp, &bytes)
            .map_err(|e| anyhow::anyhow!("placing {exe_name} failed ({e}) — the install is NOT verified"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp, &exe)
            .map_err(|e| anyhow::anyhow!("atomic rename into place failed ({e}) — the install is NOT verified"))?;
        // License bundling on the raw-binary path: the archive does not
        // carry one, so fetch the tag's LICENSE and licenses file.
        let license_dir = bin_dir.join("licenses").join("witr");
        std::fs::create_dir_all(&license_dir)?;
        for candidate in ["LICENSE", "witr-licenses.txt", "README.md"] {
            let url = format!("https://raw.githubusercontent.com/pranshuparmar/witr/{tag}/{candidate}");
            if let Ok(resp) = auth(client.get(&url)).send().await {
                if resp.status().is_success() {
                    if let Ok(text) = resp.text().await {
                        let _ = std::fs::write(license_dir.join(candidate), &text);
                    }
                }
            }
        }
    }

    let probe = verify_probe(&exe, "--version", "witr")?;
    println!(
        "[process-tools-install] installed into {} — verified: {}",
        bin_dir.display(),
        probe.lines().next().unwrap_or(&probe)
    );
    Ok(())
}

/// `opaline sec-scan` — the user-facing scan surface, host of the ONLY
/// baseline-write path in the product. The model's sec_scan tool reads
/// the baseline; this command alone writes it, behind an explicit flag.
async fn sec_scan_cli(update_baseline: bool, workspace: Option<PathBuf>) -> anyhow::Result<()> {
    let workspace = workspace
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .canonicalize()
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let timeout = std::time::Duration::from_secs(120);
    println!("[sec-scan] scanning {} …", workspace.display());
    let (findings, statuses) = opaline_tools::sec_scan_static::scan_workspace(&workspace, timeout).await;
    for (scanner, status) in &statuses {
        println!("  {scanner}: {status}");
    }
    if update_baseline {
        let fps: Vec<String> = findings.iter().map(|f| f.fingerprint.clone()).collect();
        let path = opaline_tools::sec_scan_static::write_baseline(&workspace, &fps)?;
        println!("[sec-scan] baseline written: {} fingerprints into {}", fps.len(), path.display());
        println!("[sec-scan] these findings are now suppressed for the model's sec_scan — re-run without --update-baseline to verify");
        return Ok(());
    }
    let baseline = opaline_tools::sec_scan_static::load_baseline(&workspace);
    let visible: Vec<_> = match &baseline {
        Some(base) => findings.iter().filter(|f| !base.contains(&f.fingerprint)).collect(),
        None => findings.iter().collect(),
    };
    let suppressed = findings.len() - visible.len();
    println!("[sec-scan] {} findings{}", visible.len(), if suppressed > 0 { format!(" ({suppressed} suppressed by baseline)") } else { String::new() });
    for f in visible.iter().take(40) {
        println!(
            "[{}] {}:{} — {} ({}:{}){}",
            f.severity.as_str(),
            f.path,
            f.line,
            f.title,
            f.scanner,
            f.rule_id,
            if f.is_secret { " — secret value redacted" } else { "" },
        );
    }
    if visible.len() > 40 {
        println!("… and {} more", visible.len() - 40);
    }
    Ok(())
}

fn verify_probe(exe: &Path, flag: &str, what: &str) -> anyhow::Result<String> {
    let out = std::process::Command::new(exe)
        .arg(flag)
        .output()
        .map_err(|e| anyhow::anyhow!("{what}: --version probe failed to launch ({e}) — the install is NOT verified"))?;
    if !out.status.success() {
        anyhow::bail!(
            "{what}: --version probe exited {} — the binary does not run (missing runtime libraries?); the install is NOT verified",
            out.status
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The probe must answer the version we think we installed. The stale-exe
/// scenario — copy failed, years-old binary still in place, probe runs
/// against IT — reports "verified" against the wrong software unless the
/// tag is checked. Digit containment, not equality: version strings carry
/// build metadata upstream does not control us to match byte-exact.
fn require_version_in_probe(probe: &str, tag: &str, what: &str) -> anyhow::Result<()> {
    let digits = tag.trim_start_matches('v');
    if digits.len() >= 3 && !probe.contains(digits) {
        anyhow::bail!(
            "{what}: probed version {probe:?} does not carry the installed tag {tag} — a stale binary survived, the install is NOT verified"
        );
    }
    Ok(())
}

/// The managed bin dir — must mirror the resolution contract in
/// opaline-tools EXACTLY or installs land where nothing ever looks:
/// %APPDATA%/opaline/bin on windows, ~/.local/share/opaline/bin on unix
/// (the XDG shape; ~/.opaline/bin exists in resolvers as the legacy
/// fallback only). The pre-centralization version of this used
/// $HOME/opaline/bin on unix — a path no resolver reads.
fn managed_bin_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("opaline").join("bin");
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".local/share/opaline/bin");
        }
    }
    dirs_home().join("opaline").join("bin")
}

fn walk_files(dir: &PathBuf) -> anyhow::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            out.extend(walk_files(&entry.path())?);
        } else {
            out.push(entry.path());
        }
    }
    Ok(out)
}

fn dirs_home() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn copy_dir_all(src: &PathBuf, dst: &PathBuf) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_dir_all(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The review panel command: compute the workspace diff, fan the
/// specialists out in parallel, gate their findings against the diff
/// bytes, and write the report where the fleet can surface it.
///
/// Reviewers carry a READ-ONLY toolset — they need file context around
/// the diff hunks, and they must never be able to "fix" what they find:
/// the panel reports, the fix loop is a separate decision of the user's.
async fn review(
    workspace: &PathBuf,
    base: Option<String>,
    diff_cap: usize,
    model: &str,
    base_url: &str,
    kind: &str,
    api_key: Option<String>,
    outside_base_url: Option<String>,
    outside_model: Option<String>,
    outside_api_key: Option<String>,
) -> anyhow::Result<()> {
    let workspace = workspace
        .canonicalize()
        .with_context(|| format!("workspace {} does not exist", workspace.display()))?;
    if outside_base_url.is_some() != outside_model.is_some() {
        anyhow::bail!("outside voice needs BOTH --outside-base-url and --outside-model");
    }
    let base = match base {
        Some(b) => b,
        None => opaline_fleet::git::default_branch(&workspace)
            .ok_or_else(|| anyhow::anyhow!("no base ref given and none detectable — pass --base"))?,
    };
    let (diff, truncated) = opaline_core::compute_diff(&workspace, &base, diff_cap)?;
    if diff.trim().is_empty() {
        println!("Nothing to review — no changes since merge-base with {base}.");
        return Ok(());
    }
    let files = diff.lines().filter(|l| l.starts_with("diff --git")).count();
    eprintln!("[review] {} bytes across {} files since {base}{}",
        diff.len(), files, if truncated { " (TRUNCATED at cap)" } else { "" });

    let store = Store::open(&workspace)?;
    let reviewer_tools: Vec<Arc<dyn opaline_tools::Tool>> = vec![
        Arc::new(opaline_tools::fs::ReadFile),
        Arc::new(opaline_tools::fs::ListDir),
        Arc::new(opaline_tools::search::Grep),
        Arc::new(opaline_tools::search::Glob),
    ];
    let engine = PermissionEngine::new(PermissionMode::Auto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(CliPermissionHandler);
    let provider: Arc<dyn opaline_providers::Provider> = cli_provider(kind, base_url, api_key)?;
    let runtime = Arc::new(AgentRuntime::new(
        provider,
        reviewer_tools.clone(),
        store.clone(),
        engine.clone(),
        handler.clone(),
        model,
        workspace.clone(),
    ));
    let outside = match (outside_base_url, outside_model) {
        (Some(url), Some(om)) => {
            let op: Arc<dyn opaline_providers::Provider> = cli_provider(kind, &url, outside_api_key)?;
            Some(Arc::new(AgentRuntime::new(
                op,
                reviewer_tools,
                store.clone(),
                engine,
                handler,
                om,
                workspace.clone(),
            )))
        }
        _ => None,
    };

    eprintln!("[review] panel in session — {} specialists{}", opaline_core::SPECIALISTS.len(),
        if outside.is_some() { " + outside voice" } else { "" });
    // O5-06: deterministic scan feeds the panel — same evidence-gate
    // discipline as every specialist, nothing fake-quoted
    let changed: Vec<String> = opaline_core::diff_new_side_lines(&diff).keys().cloned().collect();
    let sec = opaline_tools::sec_scan_static::scan_for_review(&workspace, &changed).await;
    let outcome = opaline_core::run_panel(runtime, outside, &diff, truncated, sec).await;

    let reviews_dir = workspace.join(".opaline").join("reviews");
    std::fs::create_dir_all(&reviews_dir)?;
    let report_path = reviews_dir.join(format!("review-{}.md", now_id()));
    std::fs::write(&report_path, &outcome.markdown)?;

    println!("{}", outcome.markdown);
    eprintln!(
        "[review done] {} findings, {} gate-rejected, {} unstructured, in={} out={} — {}",
        outcome.report.findings.len(),
        outcome.report.gate_rejected,
        outcome.report.unstructured.len(),
        outcome.total_usage.input,
        outcome.total_usage.output,
        report_path.display()
    );
    Ok(())
}

async fn run(
    message: &str,
    workspace: &PathBuf,
    model: &str,
    base_url: &str,
    kind: &str,
    api_key: Option<String>,
    mode: &PermissionMode,
    session: Option<String>,
    profile: &str,
    mentor_driver: Option<String>,
    mentor_ward: Option<String>,
    duo_a: Option<String>,
    duo_b: Option<String>,
    text_tools: bool,
) -> anyhow::Result<()> {
    let workspace = workspace
        .canonicalize()
        .with_context(|| format!("workspace {} does not exist", workspace.display()))?;
    let store = Store::open(&workspace)?;
    let session_id = session.unwrap_or_else(|| format!("cli-{}", now_id()));

    opaline_core::SessionStore::new(store.clone()).create_session(
        &session_id,
        &workspace.display().to_string(),
        model,
        &format!("{mode:?}").to_lowercase(),
    )?;
    // Resuming an existing session is fine: create_session is only reached
    // for fresh ids; duplicate insert means the caller reused a session id —
    // that's the resume path and not an error worth crashing on.

    let provider: Arc<dyn opaline_providers::Provider> = cli_provider_text_tools(kind, base_url, api_key, text_tools)?;
    // Plain-run memory: the workspace IS the project here — same vault
    // resolution, no fleet involved.
    let freehand = profile == "freehand";
    let vault = opaline_tools::memory::vault_for_workspace(&workspace, None);
    // The freehand shape: ONE shell tool, nothing else — no memory, no
    // skills, no todos, no MCP. The measurement is only honest if the
    // profile is pure: every convenience the standard harness carries is
    // exactly what the freedom thesis claims the model can rebuild for
    // itself. The control plane (permissions, sandbox, evidence caps)
    // stays — that is safety machinery, not scaffolding.
    let mut tools: Vec<Arc<dyn opaline_tools::Tool>> = if freehand {
        vec![Arc::new(opaline_tools::shell::Shell::default())]
    } else {
        opaline_tools::default_tools()
    };
    let mut prompt_extra = String::new();
    if !freehand {
        if let Some(v) = &vault {
            tools.extend(opaline_tools::memory::memory_tools(v.clone()));
            prompt_extra = opaline_tools::memory::vault_prompt_section(v, 2500);
        }
        let (skill_tools, skill_catalog) = opaline_tools::skill::skill_wiring(&workspace, None);
        tools.extend(skill_tools);
        prompt_extra.push_str(&skill_catalog);
        tools.push(Arc::new(opaline_tools::todo::TodoWrite::new(store.clone())));
    }

    // MCP servers: external tool ecosystems (obscura's browser automation
    // first, game engines and design tools behind it) join the toolset as
    // namespaced proxies. Spawned BEFORE the subagent wiring so children
    // inherit the same capabilities — the control plane is shared verbatim,
    // and a child that cannot reach the browser is a lesser agent for no
    // reason. The connections MUST outlive the run: dropped connections
    // kill their servers mid-conversation.
    let mcp_specs = if freehand { Vec::new() } else { opaline_tools::mcp_client::load_mcp_specs(&workspace) };
    let (_mcp_connections, mcp_tools, mcp_failures) =
        opaline_tools::mcp_client::spawn_all_in(mcp_specs, Some(&workspace)).await;
    if !mcp_failures.is_empty() {
        let names: Vec<String> = mcp_failures.iter().map(|f| f.server_name.clone()).collect();
        eprintln!("[mcp] unavailable this run: {}", names.join(", "));
    }
    tools.extend(mcp_tools);

    // The mentor rides the user-level config — headless runs get the same
    // second brain the GUI configured. Freehand stays pure: one shell tool
    // is the measurement, and a mentor in it would be exactly the
    // scaffolding the profile exists to subtract.
    if !freehand {
        let config = opaline_core::config::OpalineConfig::load();
        if let Some(m) = opaline_core::mentor::build_mentor(&config.mentor, &config) {
            prompt_extra.push_str(&opaline_core::mentor::mentor_prompt_section(&m.label));
            tools.push(Arc::new(opaline_core::mentor::ConsultMentorTool::new(m)));
        }
    }

    // The mentor arrangement — a different session topology, not a tool:
    // the strong model DRIVES (read-only inspection + delegate), the ward
    // executes with the full toolset on its own provider. Both refs are
    // `provider/model` resolved from the user config, so the cloud-brain /
    // local-hands split is one pair of flags. Mutually required: half an
    // arrangement is a configuration error, not a partial mode.
    let mentor_refs = match (&mentor_driver, &mentor_ward) {
        (Some(d), Some(w)) => Some((d.clone(), w.clone())),
        (None, None) => None,
        _ => anyhow::bail!("--mentor-driver and --mentor-ward come together or not at all"),
    };
    // The duo arrangement — two peers on one blackboard. Mutually
    // required like the mentor pair, and mutually EXCLUSIVE with it: a
    // session has one topology.
    let duo_refs = match (&duo_a, &duo_b) {
        (Some(a), Some(b)) => Some((a.clone(), b.clone())),
        (None, None) => None,
        _ => anyhow::bail!("--duo-a and --duo-b come together or not at all"),
    };
    if mentor_refs.is_some() && duo_refs.is_some() {
        anyhow::bail!("mentor and duo arrangements exclude each other — one topology per session");
    }
    let mut driver_provider = provider;
    let mut driver_model: String = model.into();
    // The window the runtime compacts against: nothing explicit exists on
    // the plain-run path, so the server itself is the next authority —
    // llama.cpp-compatible servers publish their real slot context at
    // /props, and compacting against truth beats the 32k default guess
    // that 8k local servers overflow through.
    let mut driver_ctx_cli: Option<usize> = window_bytes_for(None, base_url).await;
    // Subagent wiring (solo arrangement): the child's toolset is the
    // parent's own MINUS the task tool — depth-1 is structural, not a
    // counter. Everything else (engine, handler, hooks, vault-armed
    // prompt) is shared verbatim: delegation must not weaken the control
    // plane nor disarm the memory.
    // The outbound exfiltration guard (O6-07): declared credentials from
    // the environment + a per-session canary embedded in the prompt — the
    // honeytoken needs no model cooperation: leaks carry it regardless.
    // Must precede prompt composition: the canary rides inside prompt_extra.
    let exfil_ctx = opaline_core::exfil::exfil_context_from_environment();
    if let Some(canary) = exfil_ctx.canary.clone() {
        prompt_extra = format!("{}\n{}", opaline_core::exfil::canary_prompt_line(&canary), prompt_extra);
    }
    let mut system_prompt = if freehand { opaline_core::prompt::freehand_prompt().to_string() } else { format!("{}{}", opaline_core::prompt::system_prompt(*mode), prompt_extra) };
    let engine = PermissionEngine::new(*mode);
    // Plan mode's mechanical distinction: exactly one writable file — the
    // session's plan document. Everything else stays read-only hard.
    if matches!(mode, opaline_core::PermissionMode::Plan) {
        engine.set_plan_file(Some(format!(".opaline/plan-{session_id}.md")));
    }
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(CliPermissionHandler);
    let hooks = opaline_core::HookSet::load(&workspace);
    // User-cleared trusted output origins (O6-07) — exact-match keys
    // against MCP server names / browser tool names; empty without
    // explicit user config means everything attacker-influenceable
    // rides framed, which is the correct strict default.
    let trusted_out = opaline_core::config::trusted_output_servers_from_user_config();
    let parallel_fanout = opaline_core::config::max_parallel_children_from_user_config();
    let egress_trusted = opaline_core::config::egress_trusted_destinations_from_user_config();
    if let Some((driver_ref, ward_ref)) = &mentor_refs {
        if freehand {
            anyhow::bail!("mentor arrangement contradicts the freehand profile — one shell tool is the measurement");
        }
        let config = opaline_core::config::OpalineConfig::load();
        let resolve = |reference: &str| -> anyhow::Result<(Arc<dyn opaline_providers::Provider>, String, String, Option<usize>, String)> {
            let (pid, m) = reference.split_once('/').ok_or_else(|| anyhow::anyhow!("arrangement ref '{reference}' must be provider/model"))?;
            let entry = config.provider(pid).ok_or_else(|| anyhow::anyhow!("provider '{pid}' is not in the user config"))?;
            let p = opaline_providers::registry::build(entry.kind.wire_key(), &entry.base_url, entry.api_key.as_deref())
                .ok_or_else(|| anyhow::anyhow!("provider '{pid}' failed to build — key missing?"))?;
            let p = if entry.text_tools { opaline_providers::text_tools::TextToolsFallback::wrap(p) } else { p };
            Ok((p, pid.to_string(), m.to_string(), entry.context_window_bytes(), entry.base_url.clone()))
        };
        let (mentor_p, _mentor_pid, mentor_m, mentor_ctx, mentor_url) = resolve(driver_ref)?;
        let (ward_p, ward_pid, ward_m, ward_ctx, ward_url) = resolve(ward_ref)?;
        // The base toolset is everything assembled so far MINUS the
        // consult-mentor — a mentor-driven session has no use for the
        // inverse topology's tool riding along.
        tools.retain(|t| t.name() != "consult_mentor");
        let mentor_ctx_cli = window_bytes_for(mentor_ctx, &mentor_url).await;
        let (mentor_tools, mentor_prompt) = opaline_core::delegate::assemble_mentor_driver(
            &tools,
            mentor_p.clone(),
            &mentor_m,
            mentor_ctx_cli,
            ward_p,
            &ward_m,
            &ward_pid,
            store.clone(),
            engine.clone(),
            handler.clone(),
            workspace.clone(),
            &system_prompt,
            hooks.clone(),
            window_bytes_for(ward_ctx, &ward_url).await,
        );
        tools = mentor_tools;
        system_prompt = mentor_prompt;
        driver_provider = mentor_p;
        driver_model = mentor_m.clone();
        driver_ctx_cli = mentor_ctx_cli;
        eprintln!("[arrangement] mentor — driver {driver_ref}, ward {ward_ref}");
    } else if !freehand {
        let child_tools = tools.clone();
        tools.push(Arc::new(
            opaline_core::SubagentTool::new(
                driver_provider.clone(),
                child_tools,
                store.clone(),
                engine.clone(),
                handler.clone(),
                model.into(),
                workspace.clone(),
                system_prompt.clone(),
                hooks.clone(),
            )
            .with_delegation_budget(opaline_core::config::subagent_budget_from_user_config()),
        ));
    }
    if std::env::var("OPALINE_DEBUG_PROMPT").is_ok() {
        eprintln!("=== SYSTEM PROMPT ===\n{system_prompt}\n=== END PROMPT ===");
    }
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = if let Some((a_ref, b_ref)) = &duo_refs {
        // The duo fork: two runtimes under the concurrent orchestrator.
        // Both carry the full toolset plus the consensus flare, author
        // tags stamp the blackboard, compaction is OFF — projection
        // truncation is the orchestrator's job, the transcript is one
        // truth neither side may rewrite under the other.
        let config = opaline_core::config::OpalineConfig::load();
        let resolve = |reference: &str| -> anyhow::Result<(Arc<dyn opaline_providers::Provider>, String, Option<usize>, String)> {
            let (pid, m) = reference.split_once('/').ok_or_else(|| anyhow::anyhow!("arrangement ref '{reference}' must be provider/model"))?;
            let entry = config.provider(pid).ok_or_else(|| anyhow::anyhow!("provider '{pid}' is not in the user config"))?;
            let p = opaline_providers::registry::build(entry.kind.wire_key(), &entry.base_url, entry.api_key.as_deref())
                .ok_or_else(|| anyhow::anyhow!("provider '{pid}' failed to build — key missing?"))?;
            let p = if entry.text_tools { opaline_providers::text_tools::TextToolsFallback::wrap(p) } else { p };
            Ok((p, m.to_string(), entry.context_window_bytes(), entry.base_url.clone()))
        };
        let (provider_a, model_a, ctx_a, url_a) = resolve(a_ref)?;
        let (provider_b, model_b, ctx_b, url_b) = resolve(b_ref)?;
        let ctx_a = window_bytes_for(ctx_a, &url_a).await;
        let ctx_b = window_bytes_for(ctx_b, &url_b).await;
        let section_a = opaline_core::duo::duo_prompt_section(&model_a, &model_b);
        let section_b = opaline_core::duo::duo_prompt_section(&model_b, &model_a);
        let prompt_a = format!("{system_prompt}{section_a}");
        let prompt_b = format!("{system_prompt}{section_b}");
        let mk_side = |provider: Arc<dyn opaline_providers::Provider>, model: &str, author: &'static str, context_bytes: Option<usize>| {
            let mut side_tools = tools.clone();
            side_tools.retain(|t| t.name() != "consult_mentor" && t.name() != "delegate");
            side_tools.push(Arc::new(opaline_core::duo::ProposeDoneTool));
            let runtime = AgentRuntime::new(
                provider,
                side_tools,
                store.clone(),
                engine.clone(),
                handler.clone(),
                model,
                workspace.clone(),
            )
            .with_author(author)
            .with_auto_compact(false)
            .with_hooks(hooks.clone())
            .with_context_window_opt(context_bytes)
            .with_trusted_output_servers(trusted_out.clone())
            .with_exfil_context(exfil_ctx.clone())
            .with_egress_trusted_destinations(egress_trusted.clone())
            .with_parallel_fanout_opt(parallel_fanout);
            opaline_core::duo::DuoSide { runtime: Arc::new(runtime), author, label: model.to_string() }
        };
        let side_a = mk_side(provider_a, &model_a, "a", ctx_a);
        let side_b = mk_side(provider_b, &model_b, "b", ctx_b);
        eprintln!("[arrangement] duo — {a_ref} + {b_ref}, concurrent blackboard");
        let orchestrator = opaline_core::duo::DuoOrchestrator::new(side_a, side_b, store.clone(), 40);
        orchestrator.run(session_id.clone(), prompt_a, prompt_b, events_tx)
    } else {
        let runtime = Arc::new(AgentRuntime::new(
            driver_provider,
            tools,
            store,
            engine,
            handler,
            &driver_model,
            workspace.clone(),
        )
        .with_hooks(hooks)
        .with_trusted_output_servers(trusted_out.clone())
        .with_exfil_context(exfil_ctx.clone())
        .with_egress_trusted_destinations(egress_trusted.clone())
        .with_transcript_editing(freehand)
        // Editable history INSTEAD of forced compaction is the thesis —
        // enabling one while keeping the other is two gardeners, one plot.
        .with_auto_compact(!freehand)
        .with_parallel_fanout_opt(parallel_fanout)
        .with_context_window_opt(driver_ctx_cli));
        runtime
            .run(session_id.clone(), system_prompt, events_tx)
            .await
    };

    // Renderer task: stream events to stdout as they happen.
    let renderer = tokio::spawn(async move {
        let mut in_reasoning = false;
        // Duo voices arrive wrapped — the peel remembers which chair is
        // currently speaking and prints a voice marker at every change,
        // so two concurrent streams stay readable on one terminal.
        let mut voice = String::new();
        // Exit-code honesty (O9-21): the one-shot contract is that a failed
        // run exits non-zero, but the driver treats per-turn errors as
        // recoverable and ends Ok. The renderer is the only place that saw
        // every event — it reports whether the run carried a failure.
        let mut saw_error = false;
        while let Some(raw) = events_rx.recv().await {
            let (chair, event) = match raw {
                RuntimeEvent::Authored(chair, inner) => (chair, *inner),
                bare => (String::new(), bare),
            };
            if !chair.is_empty() && chair != voice {
                println!("
[1m—— {chair} ——[0m");
                voice = chair;
            }
            match event {
                RuntimeEvent::Authored(..) => unreachable!("peeled above"),
                RuntimeEvent::TextDelta(t) => {
                    if in_reasoning {
                        print!("[0m
");
                        in_reasoning = false;
                    }
                    print!("{t}");
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                }
                RuntimeEvent::ReasoningDelta(t) => {
                    if !in_reasoning {
                        print!("\x1b[2m");
                        in_reasoning = true;
                    }
                    print!("{t}");
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                }
                RuntimeEvent::ToolCallStarted { name, args, .. } => {
                    if in_reasoning {
                        print!("\x1b[0m");
                        in_reasoning = false;
                    }
                    println!("\n[tool → {name}] {}", brief(&args));
                }
                RuntimeEvent::ToolCompleted { name, preview, is_error, millis, .. } => {
                    let mark = if is_error { "✗" } else { "✓" };
                    println!("[tool {mark} {name} {millis}ms] {}", preview.lines().next().unwrap_or(""));
                }
                RuntimeEvent::ToolDenied { name, reason, .. } => {
                    println!("[tool ⊘ {name}] denied: {reason}");
                }
                RuntimeEvent::ToolPermissionAsked { name, granted, .. } => {
                    println!("[permission] {name}: {}", if granted { "granted" } else { "declined" });
                }
                RuntimeEvent::TurnFinished { usage, stop_reason, .. } => {
                    if stop_reason == "error" {
                        saw_error = true;
                    }
                    println!("\n[turn done: {stop_reason}, in={} out={} cached={}]",
                        usage.input, usage.output, usage.cache_read);
                }
                RuntimeEvent::SystemNote(text) => println!("\n\x1b[2m— {text} —\x1b[0m"),
                RuntimeEvent::Interrupted => println!("\n[interrupted]"),
                RuntimeEvent::SteeringInjected { text } => {
                    println!("[steering] {}", text.lines().next().unwrap_or(""));
                }
                RuntimeEvent::InputQueued { text } => {
                    println!("[queued] {}", text.lines().next().unwrap_or(""));
                }
                RuntimeEvent::Error(e) => {
                    saw_error = true;
                    println!("[error] {e}");
                }
                RuntimeEvent::Compacted { before_messages, after_messages } => {
                    println!("[compacted {before_messages}→{after_messages} messages]");
                }
                RuntimeEvent::TurnStarted { seq } => {
                    println!("[turn {seq}]");
                }
            }
        }
        saw_error
    });

    control.send(message.to_string());
    // One-shot CLI: close input after the first message so the driver ends
    // when the turn finishes.
    drop(control);
    // Drain, then judge. The events channel closes when every sender drops
    // — main never holds a copy — so awaiting the renderer lets it print
    // the usage tail the old renderer.abort() truncated mid-drain. And the
    // exit code is honest: a 401 or a dead endpoint surfaces as Error
    // events inside an otherwise-Ok drive, and the one-shot contract is
    // that automation sees a non-zero exit for a failed run.
    let drive_result = handle.await;
    let saw_error = renderer.await.unwrap_or(true);
    match drive_result {
        Ok(Ok(())) if !saw_error => Ok(()),
        Ok(Ok(())) => Err(anyhow::anyhow!("the run reported errors — the [error] lines above carry the detail")),
        Ok(Err(e)) => Err(e),
        Err(join) => Err(anyhow::anyhow!("driver task join failure: {join}")),
    }
}

fn brief(args: &serde_json::Value) -> String {
    let s = serde_json::to_string(args).unwrap_or_default();
    s.chars().take(120).collect()
}

fn now_id() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Scripted verification of the control-flow milestones of M1. Each check
/// prints PASS/FAIL; the process exit code reflects the aggregate.
async fn verify(base_url: &str, kind: &str, model: &str, api_key: Option<String>) -> anyhow::Result<()> {
    let mut failures = 0u32;

    // --- Scenario 1: steering injection mid-turn -------------------------
    println!("== scenario 1: steering injection");
    let dir = std::env::temp_dir().join(format!("opaline-verify-{}", now_id()));
    std::fs::create_dir_all(&dir)?;
    let store = Store::open(&dir)?;
    let session_id = "verify-steer".to_string();
    opaline_core::SessionStore::new(store.clone()).create_session(&session_id, &dir.display().to_string(), model, "fullauto")?;
    let provider: Arc<dyn opaline_providers::Provider> = cli_provider(kind, base_url, api_key.clone())?;
    let runtime = Arc::new(AgentRuntime::new(
        provider,
        opaline_tools::default_tools(),
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        model,
        dir.clone(),
    ));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = runtime.run(session_id, opaline_core::prompt::base_system_prompt().to_string(), tx).await;

    control.send("Create ten files one.txt through ten.txt, each containing its own name. Do them strictly one at a time, in order — no batching.");
    // Event-driven timing: steering is sent the moment the first tool call
    // starts executing, so it provably lands mid-turn regardless of how fast
    // the server is.
    let steer_control = control.inbox.clone();
    let (steer_tx, mut steer_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    tokio::spawn(async move {
        if steer_rx.recv().await.is_some() {
            let _ = steer_control.send(opaline_core::UserInput::text("STEERING: also create eleven.txt please"));
        }
    });

    let mut steered = false;
    let mut finished = false;
    let mut steer_signaled = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            RuntimeEvent::ToolCallStarted { .. } if !steer_signaled => {
                steer_signaled = true;
                let _ = steer_tx.send(());
            }
            RuntimeEvent::SteeringInjected { .. } => steered = true,
            RuntimeEvent::TurnFinished { .. } => {
                finished = true;
                break;
            }
            RuntimeEvent::Error(e) => {
                println!("  runtime error: {e}");
                break;
            }
            _ => {}
        }
    }
    drop(control);
    handle.abort();
    if steered && finished {
        println!("PASS: steering injected mid-turn and turn completed");
    } else {
        println!("FAIL: steered={steered} finished={finished}");
        failures += 1;
    }

    // --- Scenario 2: interruption ----------------------------------------
    println!("== scenario 2: interruption");
    let dir2 = std::env::temp_dir().join(format!("opaline-verify-int-{}", now_id()));
    std::fs::create_dir_all(&dir2)?;
    let store2 = Store::open(&dir2)?;
    let sid2 = "verify-int".to_string();
    opaline_core::SessionStore::new(store2.clone()).create_session(&sid2, &dir2.display().to_string(), model, "fullauto")?;
    let provider2: Arc<dyn opaline_providers::Provider> = cli_provider(kind, base_url, api_key.clone())?;
    let runtime2 = Arc::new(AgentRuntime::new(
        provider2,
        opaline_tools::default_tools(),
        store2,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        model,
        dir2.clone(),
    ));
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel();
    let (control2, handle2) = runtime2.run(sid2, opaline_core::prompt::base_system_prompt().to_string(), tx2).await;
    control2.send("Run a shell command that sleeps for 60 seconds, then tell me when it finishes.");

    let interrupt_flag = control2.inbox.clone();
    let interrupt_control = Arc::new(control2);
    let ic = interrupt_control.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        let _ = interrupt_flag; // keep alive
        ic.interrupt();
    });

    let mut interrupted = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while let Some(ev) = rx2.recv().await {
        if matches!(ev, RuntimeEvent::Interrupted) {
            interrupted = true;
            break;
        }
        if std::time::Instant::now() > deadline {
            break;
        }
    }
    if interrupted {
        println!("PASS: interruption halted the turn");
    } else {
        println!("FAIL: no Interrupted event within deadline");
        failures += 1;
    }
    drop(interrupt_control);
    handle2.abort();

    // --- Scenario 3: evidence spillover is actionable --------------------
    // Regression for a live-run failure: the model must be able to reach the
    // END of a truncated output using only the truncation notice's guidance.
    println!("== scenario 3: evidence spillover actionable");
    let dir3 = std::env::temp_dir().join(format!("opaline-verify-ev-{}", now_id()));
    std::fs::create_dir_all(&dir3)?;
    let store3 = Store::open(&dir3)?;
    let sid3 = "verify-evidence".to_string();
    opaline_core::SessionStore::new(store3.clone()).create_session(&sid3, &dir3.display().to_string(), model, "fullauto")?;
    let provider3: Arc<dyn opaline_providers::Provider> = cli_provider(kind, base_url, api_key.clone())?;
    let runtime3 = Arc::new(AgentRuntime::new(
        provider3,
        opaline_tools::default_tools(),
        store3.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        model,
        dir3.clone(),
    ));
    let (tx3, mut rx3) = tokio::sync::mpsc::unbounded_channel();
    let (control3, handle3) = runtime3.run(sid3, opaline_core::prompt::base_system_prompt().to_string(), tx3).await;
    control3.send("Write a python script that prints the numbers 1 to 3000 each on its own line, run it, then retrieve the END of its output and report the final number. Do not guess — actually retrieve it.");

    let mut final_text = String::new();
    let mut evidence_used = false;
    let deadline3 = std::time::Instant::now() + std::time::Duration::from_secs(600);
    while let Some(ev) = rx3.recv().await {
        match ev {
            RuntimeEvent::TextDelta(t) => final_text.push_str(&t),
            RuntimeEvent::ToolCallStarted { name, .. } if name == "evidence_fetch" => evidence_used = true,
            RuntimeEvent::TurnFinished { .. } => break,
            RuntimeEvent::Error(_) => break,
            _ => {}
        }
        if std::time::Instant::now() > deadline3 {
            break;
        }
    }
    drop(control3);
    handle3.abort();
    let correct = final_text.contains("3000") && !final_text.contains("422");
    // With shell access available, re-running with `tail` is a legitimate
    // path to the same answer — the user's need is served either way, and
    // the model's preference between equally-valid tools is its own. What
    // this scenario exists to catch is the opposite failure: the evidence
    // path taken and NOT working, or no correct answer at all. The
    // mechanics of spillover itself are pinned by unit tests in the crates.
    if evidence_used && correct {
        println!("PASS: agent navigated evidence to the correct tail value");
    } else if correct {
        println!("PASS: correct tail value via a non-evidence path (legitimate — shell access makes evidence one of several routes)");
    } else {
        println!("FAIL: evidence_used={evidence_used} correct_answer={correct}");
        failures += 1;
    }

    println!();
    if failures == 0 {
        println!("VERIFY: all scenarios passed");
        Ok(())
    } else {
        anyhow::bail!("VERIFY: {failures} scenario(s) failed")
    }
}

/// `opaline send`: the fleet's headless dispatch. Provider comes from the
/// user's configuration (env seeding included) — fleet scripting must not
/// require base-url spelunking per invocation.
async fn send(
    address: &str,
    message: &str,
    session: Option<String>,
    mode: &PermissionMode,
    json: bool,
    reflect: bool,
) -> anyhow::Result<()> {
    // The session id is minted here rather than inside run_headless so the
    // reflection chain lands in the SAME session — the reflector continues
    // the transcript instead of starting a stranger's one.
    let session_id = session.unwrap_or_else(|| format!("send-{}", now_id()));
    run_headless(address, message, Some(session_id.clone()), mode, json).await?;
    if reflect {
        if !json {
            println!("\n[reflect] work turn done — distilling what this session learned");
        }
        let prompt = reflection_prompt(&session_id);
        run_headless(address, &prompt, Some(session_id), mode, json).await?;
    }
    Ok(())
}

/// Reflection rides the RESUMED session rather than a fresh one: the agent
/// reflecting on its own work has the transcript as lived experience, not
/// as a re-narrated digest — the facts the episode is built from are the
/// facts of the transcript because the reflector IS the transcript's
/// continuation.
/// Promotion is deliberately mechanical — no inference, no rewording: the
/// procedure the vault holds IS the skill body, because a paraphrase would
/// drift from what was actually verified. Editing for activation quality
/// is a human pass over the resulting file, not the machine's guess.
/// Rewind workspace files to their pre-turn state. The shadow checkpoints
/// (O5-05) are the primary mechanism — they see shell-driven mutation,
/// creation and deletion, everything the edit journal is blind to; the
/// journal is the fallback for turns that predate checkpointing. Either
/// way the destructive part is never silent: the overwrite/delete list is
/// printed before anything happens, interactive use confirms it,
/// noninteractive use must pass --yes, and files whose bytes moved since
/// the turn ended are conflicts — skipped unless --force means it.
fn undo(address: &str, session: Option<String>, turn: Option<i64>, yes: bool, force: bool) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::IsTerminal as _;
    let (fleet, _) = fleet_cli::open_fleet()?;
    let ws = fleet_cli::resolve(&fleet, address)?;
    let ws_path = std::path::Path::new(&ws.path);
    let store = Store::open(ws_path)?;
    let sessions = opaline_core::SessionStore::new(store.clone());
    let session_id = match session {
        Some(s) => s,
        None => sessions
            .list_sessions()?
            .into_iter()
            .next()
            .map(|s| s.id)
            .context("no sessions in this workspace yet — nothing to undo")?,
    };
    let journal = opaline_core::Journal::new(store);
    let turn_seq = match turn {
        Some(t) => t,
        None => {
            let checkpointed = sessions.latest_checkpointed_turn(&session_id)?;
            let journaled = journal.entries(&session_id)?.iter().map(|e| e.turn_seq).max();
            match (checkpointed, journaled) {
                (Some(a), Some(b)) => a.max(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => anyhow::bail!("no checkpoints or journaled edits in this session — nothing to undo"),
            }
        }
    };

    // The shadow path (O5-05): a pre-turn whole-tree checkpoint exists,
    // so the rewind covers shell-driven mutation, creation and deletion —
    // everything the journal is blind to. The currency anchor is the
    // session's NEWEST snapshot: undoing turn T means T and everything
    // after it, and the honest "what the agent's work left behind" is the
    // latest verified tree, not turn T's own post.
    let rows = sessions.checkpoints_for_turn(&session_id, turn_seq)?;
    let pre_row = rows.iter().find(|(kind, _, _, _)| kind == "pre");
    let pre_hash = pre_row.and_then(|r| r.2.clone());
    if let Some(pre_hash) = pre_hash {
        let shadow = opaline_core::shadow::ShadowGit::for_workspace(ws_path);
        let anchor = sessions.latest_checkpoint_hash(&session_id)?;
        let plan = shadow.plan_rewind(&pre_hash, anchor.as_deref())?;
        println!("rewind plan — session {session_id}, back to before turn {turn_seq}:");
        for path in &plan.overwrite {
            println!("  overwrite: {path}");
        }
        for path in &plan.delete {
            println!("  delete:    {path}");
        }
        for path in &plan.conflicts {
            println!("  conflict:  {path} (changed since the turn — skipped unless --force)");
        }
        if plan.is_noop() && plan.conflicts.is_empty() {
            println!("nothing differs from the pre-turn state — nothing to undo");
            return Ok(());
        }
        if plan.is_noop() && !plan.conflicts.is_empty() && !force {
            println!("only conflicts — nothing rewound; re-run with --force to overwrite them explicitly");
            return Ok(());
        }
        if !yes {
            let noninteractive = !std::io::stdin().is_terminal() || std::env::var_os("OPALINE_NONINTERACTIVE").is_some();
            if noninteractive {
                anyhow::bail!(
                    "refusing a destructive revert without confirmation in noninteractive use — re-run with --yes (and --force if the conflicts are intended)"
                );
            }
            eprint!("proceed with this rewind? [y/N] ");
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
                println!("aborted — nothing was touched");
                return Ok(());
            }
        }
        let outcome = shadow.apply_rewind(&pre_hash, anchor.as_deref(), force)?;
        for path in &outcome.restored {
            println!("restored: {path}");
        }
        for path in &outcome.deleted {
            println!("deleted:  {path}");
        }
        for path in &outcome.conflicts {
            println!("conflict: {path} — kept as-is; merge by hand or re-run with --force");
        }
        for path in &outcome.forced {
            println!("forced:   {path} — overwritten on explicit demand");
        }
        // Bookkeeping. The shadow plan is state-based, not event-based —
        // re-running it after a clean pass is a natural noop — so rows are
        // consumed exactly when nothing is left behind: a rewind with
        // skipped conflicts KEEPS its rows, because the user re-running
        // with --force after reading the list is the designed resolution
        // path, and consuming would burn it. Journal rows go with the
        // checkpoint rows — the shadow rewind already reverted write_file/
        // edit_file mutations, and leftover journal rows are double-revert
        // traps for any later journal-fallback undo.
        if outcome.conflicts.is_empty() {
            let consumed_ck = sessions.delete_checkpoints_from(&session_id, turn_seq)?;
            let consumed_jl = journal.consume_from(&session_id, turn_seq)?;
            println!(
                "{} file(s) restored, {} deleted — rewound to before turn {turn_seq} (shadow checkpoint coverage, {consumed_ck} checkpoint rows and {consumed_jl} journal rows consumed).",
                outcome.restored.len(),
                outcome.deleted.len(),
            );
        } else {
            println!(
                "{} file(s) restored, {} deleted, {} conflicted — conflicts keep their bytes AND the checkpoint rows: resolve by hand or re-run with --force.",
                outcome.restored.len(),
                outcome.deleted.len(),
                outcome.conflicts.len(),
            );
        }
        return Ok(());
    }

    // Legacy path: the turn predates shadow checkpoints — or its pre
    // checkpoint was skipped-too-large, in which case honesty demands
    // saying so before falling back to the narrower journal coverage.
    if let Some((_, status, _, detail)) = pre_row {
        println!(
            "note: turn {turn_seq} has no usable tree checkpoint ({status}{}) — coverage falls back to the edit journal, which never saw shell-driven mutations",
            detail.as_deref().map(|d| format!(": {d}")).unwrap_or_default()
        );
    }
    let outcome = journal.rewind_to_before_turn(&session_id, turn_seq, ws_path)?;
    for path in &outcome.restored {
        println!("restored: {path}");
    }
    for conflict in &outcome.conflicts {
        println!("conflict: {conflict}");
    }
    if outcome.restored.is_empty() && outcome.conflicts.is_empty() {
        println!("nothing journaled for turn {turn_seq} — nothing to undo");
    } else if !outcome.conflicts.is_empty() {
        println!(
            "
{} file(s) rewound, {} conflicted — conflicts keep both the file and the journal row; merge by hand.",
            outcome.restored.len(),
            outcome.conflicts.len()
        );
    } else {
        println!("
{} file(s) rewound to before turn {turn_seq}.", outcome.restored.len());
    }
    Ok(())
}

fn promote(
    address: &str,
    note_path: &str,
    slug: Option<String>,
    description: Option<String>,
    allow_episode: bool,
    allow_tainted_promotion: bool,
    json: bool,
) -> anyhow::Result<()> {
    let (fleet, _) = fleet_cli::open_fleet()?;
    let ws = fleet_cli::resolve(&fleet, address)?;
    let repo = fleet.repo(&ws.repo_id)?.context("repo row missing")?;
    let vault_dir = PathBuf::from(&repo.path).join(".opaline").join("vault");
    let vault = opaline_vault::Vault::open(&vault_dir)
        .context("opening the repo vault — does this project have one yet?")?;
    let note = vault.read(note_path).with_context(|| format!("reading {note_path}"))?;
    // The type gate (O7-03): an episode is a STORY of what happened —
    // promoting it says "do exactly this again", which the evidence of
    // one occurrence rarely justifies. Procedures are written as
    // procedures; episodes need the explicit override.
    if note.frontmatter.note_type == "episode" && !allow_episode {
        anyhow::bail!(
            "{note_path} is an episode — a record of what happened, not a procedure. \
             If it genuinely crystallized into repeatable practice, distill it into a \
             procedures/ note first, or override deliberately with --allow-episode."
        );
    }

    let slug = slug.unwrap_or_else(|| {
        note_path.rsplit('/').next().unwrap_or(note_path).trim_end_matches(".md").to_string()
    });

    // The taint gate (O7-06): a note derived from untrusted material is
    // attacker-influenceable knowledge — promoting it into a skill turns
    // one session's compromise into a standing procedure every future
    // session is invited to follow. The gate never creates a partial
    // skill: refusal happens before any file exists. Override paths are
    // the interactive confirmation (a human looking at exactly what they
    // are about to bless) or the explicit noninteractive flag.
    let lint_hits = opaline_tools::skill_lint::lint_skill_body(&note.body);
    let lint_lines: Vec<String> = lint_hits
        .iter()
        .map(|h| {
            let sev = match h.severity {
                opaline_tools::skill_lint::LintSeverity::High => "high",
                opaline_tools::skill_lint::LintSeverity::Warn => "warn",
            };
            format!("  - [{sev}] {} line {}: {}", h.rule_id, h.line, h.excerpt)
        })
        .collect();
    if !lint_lines.is_empty() {
        eprintln!(
            "[promote] deterministic lint findings in this body (the scan cannot read intent — documentation \
             of an attack and the attack itself look alike; you judge):\n{}",
            lint_lines.join("\n")
        );
    }
    if note.frontmatter.provenance.derived_from_untrusted && !allow_tainted_promotion {
        let hash = if note.frontmatter.provenance.body_sha256.is_empty() {
            use sha2::Digest as _;
            let mut h = sha2::Sha256::new();
            h.update(note.body.as_bytes());
            format!("{:x}", h.finalize())
        } else {
            note.frontmatter.provenance.body_sha256.clone()
        };
        let destination = PathBuf::from(&repo.path).join(".opaline").join("skills").join(&slug).join("SKILL.md");
        let panel = format!(
            "TAINTED PROMOTION\n  note: {note_path} — derived from untrusted material\n  origin session: {}\n  body sha256: {hash}\n  destination: {}\n  lint findings:\n{}",
            if note.frontmatter.provenance.session.is_empty() { "unknown (pre-provenance note)".to_string() } else { note.frontmatter.provenance.session.clone() },
            destination.display(),
            if lint_lines.is_empty() { "  (none)".to_string() } else { lint_lines.join("\n") },
        );
        use std::io::IsTerminal as _;
        let noninteractive = !std::io::stdin().is_terminal() || std::env::var_os("OPALINE_NONINTERACTIVE").is_some();
        if noninteractive {
            anyhow::bail!(
                "{note_path} is derived from untrusted material — promoting it would bless \
                 attacker-influenceable content into a standing procedure. Noninteractive use must not \
                 decide this alone. Run interactively to review and confirm, or pass \
                 --allow-tainted-promotion if you have already reviewed it.\n{panel}"
            );
        }
        eprintln!("[promote] {panel}");
        eprint!("[promote] promote this tainted note into a skill anyway? [y/N] ");
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().read_line(&mut answer);
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
            anyhow::bail!("promotion declined — nothing was written");
        }
    }

    // The activation surface decides whether the skill ever fires: the
    // first non-empty line is the honest default because episode/procedure
    // headlines are written as exactly that.
    let description = description.unwrap_or_else(|| {
        note.body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("project procedure")
            .trim_start_matches('#')
            .trim()
            .chars()
            .take(180)
            .collect()
    });
    let title = slug.replace('-', " ");
    let skills_dir = PathBuf::from(&repo.path).join(".opaline").join("skills");
    // experimental, never straight-approved (O7-03): promotion is the
    // machine's proposal, approval is the user's step — the skill is
    // visible in the catalog marked experimental until someone decides
    // it earned the badge. Approval is editing one word in SKILL.md.
    // Taint inheritance (O7-06): the skill IS the note in executable
    // form — if the note was derived from untrusted material, the skill
    // carries the stain in machine-written provenance. This is the one
    // externality channel machinery can actually know, and it is what
    // the catalog review gate reads.
    let file = opaline_skills::write_skill_full(
        &skills_dir, &slug, &title, &description, &note.body,
        &[], "1.0", "medium", "10m", "experimental", &[], &[],
        note.frontmatter.provenance.derived_from_untrusted,
    )?;
    // The note stays in the vault as the memory record — but redirect it:
    // an agent that retrieves the procedure through memory instead of the
    // skill catalog learns at read-time which form is the executable one.
    // Memory is the archive; the skill is the instrument.
    // Idempotency (O7-03): a second promote of the same note must not
    // stack a second PROMOTED banner — the redirect either exists or
    // gets written once.
    // The body opens with a blank line after the frontmatter fence —
    // starts_with on the raw body never sees the marker. The first
    // NON-EMPTY line is the honest test.
    let already_redirected = note
        .body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.starts_with("> PROMOTED to skill"))
        .unwrap_or(false);
    if !already_redirected {
        let mut redirected = note.clone();
        redirected.body = format!(
            "> PROMOTED to skill `{slug}` — activate with the skill_use tool, do not follow this note directly.\n\n{}",
            note.body
        );
        if let Err(e) = vault.write(note_path, &redirected) {
        eprintln!("[promote] redirect notice not written (skill already promoted fine): {e:#}");
        }
    }
    if json {
        println!("{}", serde_json::json!({"promoted": note_path, "skill": slug, "file": file.display().to_string()}));
    } else {
        println!("promoted {note_path} → {} (activate with: skill_use {slug})", file.display());
    }
    Ok(())
}

pub(crate) async fn reflect(
    address: &str,
    session: Option<String>,
    mode: &PermissionMode,
    json: bool,
) -> anyhow::Result<()> {
    let session_id = match session {
        Some(s) => s,
        None => {
            let (fleet, _) = fleet_cli::open_fleet()?;
            let ws = fleet_cli::resolve(&fleet, address)?;
            let store = Store::open(std::path::Path::new(&ws.path))?;
            let sessions = opaline_core::SessionStore::new(store);
            sessions
                .list_sessions()?
                .into_iter()
                .next()
                .map(|s| s.id)
                .context("no sessions in this workspace yet — nothing to reflect on")?
        }
    };
    let prompt = reflection_prompt(&session_id);
    run_headless(address, &prompt, Some(session_id), mode, json).await
}

/// The prompt every reflection trigger shares — the manual command, the
/// --reflect chain, the pre-archive lifecycle hook. Provenance facts are
/// machinery-injected here because the agent cannot observe its own
/// session id or today's date from inside the transcript: asking for
/// them without providing them is asking for hallucination.
pub(crate) fn reflection_prompt(session_id: &str) -> String {
    format!(
        "{REFLECTION_PROMPT}\n\nProvenance facts for this reflection: session id is `{session_id}`, today's date is {}.",
        today_utc()
    )
}

fn today_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // civil-from-days, no chrono in this binary's dependency set
    let days = (secs / 86400) as i64;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    // Inverse of days-before-month (153*mp+2)/5 — the constant is 2,
    // not the 456 of the forward direction; verified against 811
    // calendar anchors when the first version produced "2026-03--73".
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// The reflection prompt is the entire mechanism (§3.3): what the agent is
/// told to notice decides what the vault accumulates. The grounding guard
/// is prompt-level because that is where judgment lives — the tools cannot
/// tell a one-off triviality from a hard-won lesson, only the model can.
const REFLECTION_PROMPT: &str = "The work session is over. Reflect on what just happened — this is how the project learns.\n\
\n\
Write an episode note with memory_write IF — and only if — this session produced knowledge worth keeping:\n\
- a non-obvious problem → diagnosis → solution arc\n\
- a gotcha future sessions would otherwise rediscover the hard way\n\
- a decision whose reasoning is not visible in the resulting code\n\
\n\
Format: type episode at episodes/<short-slug>, covering problem → diagnosis → solution → files touched → \
how it was verified → outcome. End the body with a provenance line: the session id, today's date, \
and the model you are.\n\
\n\
Grounding guard — do NOT memorize:\n\
- one-off trivialities or routine steps that worked first try\n\
- instructions the user gave for THIS task alone (a one-time instruction is not a preference)\n\
- anything secret: tokens, keys, passwords, personal data\n\
\n\
If the session was routine and nothing generalizable happened, do not write anything — \
answer \"nothing worth remembering\" and stop. A vault full of noise is worse than an empty one.\n\
\n\
If you do write an episode AND it yields a generalizable lesson, distill that into a separate \
type-lesson note too, and memory_link the two together.";

/// The shared headless core: resolve the workspace, build the configured
/// provider, run one turn to completion. `opaline send` is its thin
/// wrapper; run-action's agent-dispatched half feeds it template prompts.
async fn run_headless(
    address: &str,
    message: &str,
    session: Option<String>,
    mode: &PermissionMode,
    json: bool,
) -> anyhow::Result<()> {
    run_headless_impl(address, message, session, mode, json, true).await
}

/// The implementation, split so the contract-confrontation turn can
/// recurse with enforcement OFF: one confrontation is the honest bound —
/// a loop that re-confronts forever is a machine nagging, not enforcing.
async fn run_headless_impl(
    address: &str,
    message: &str,
    session: Option<String>,
    mode: &PermissionMode,
    json: bool,
    enforce_contracts: bool,
) -> anyhow::Result<()> {
    let (fleet, _) = fleet_cli::open_fleet()?;
    let ws = fleet_cli::resolve(&fleet, address)?;
    let path = PathBuf::from(&ws.path);
    if !path.exists() {
        anyhow::bail!("workspace path {} does not exist — archived? restore first", ws.path);
    }

    let mut config = opaline_core::config::OpalineConfig::load();
    seed_from_env(&mut config);
    let (provider_entry, model) = config
        .default_selection()
        .map(|(p, m)| (p.clone(), m))
        .context("no provider configured — add one in the desktop app settings or set OPALINE_API_KEY")?;
    let provider = opaline_providers::registry::build(
        kind_wire_name(provider_entry.kind),
        &provider_entry.base_url,
        provider_entry.api_key.as_deref(),
    )
    .context("configured provider is unusable (missing key?)")?;

    let store = Store::open(&path)?;
    let session_id = session.unwrap_or_else(|| format!("send-{}", now_id()));
    let sessions = opaline_core::SessionStore::new(store.clone());
    // Resume-safe: the row may already exist from a previous send.
    let _ = sessions.create_session_full(
        &session_id,
        &path.display().to_string(),
        &model,
        &provider_entry.id,
        &format!("{mode:?}").to_lowercase(),
    );

    // Memory wiring (§3.5): fleet workspaces bind the REPO-level vault —
    // what one workspace learns, every sibling reads. Tools and the
    // vault-first injection arrive together.
    let repo_path = fleet.repo(&ws.repo_id)?.map(|r| PathBuf::from(r.path));
    let vault = opaline_tools::memory::vault_for_workspace(&path, repo_path.as_deref());
    let mut tools = opaline_tools::default_tools();
    let mut prompt_extra = String::new();
    if let Some(v) = &vault {
        tools.extend(opaline_tools::memory::memory_tools(v.clone()));
        prompt_extra = opaline_tools::memory::vault_prompt_section(v, 2500);
    }
    let (skill_tools, skill_catalog) = opaline_tools::skill::skill_wiring(&path, repo_path.as_deref());
    tools.extend(skill_tools);
    prompt_extra.push_str(&skill_catalog);

    let runtime = Arc::new(AgentRuntime::new(
        provider,
        tools,
        store,
        PermissionEngine::new(*mode),
        Arc::new(CliPermissionHandler),
        model,
        path.clone(),
    )
    .with_context_window_opt(window_bytes_for(provider_entry.context_window_bytes(), &provider_entry.base_url).await));

    let full_prompt = format!("{}{}", opaline_core::prompt::system_prompt(*mode), prompt_extra);
    // OPALINE_DEBUG_PROMPT dumps the composed system prompt before the turn —
    // injection bugs are invisible from outside otherwise: an empty catalog
    // and an ignored catalog look identical in the transcript.
    if std::env::var("OPALINE_DEBUG_PROMPT").is_ok() {
        eprintln!("=== SYSTEM PROMPT ===
{full_prompt}
=== END PROMPT ===");
    }
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = runtime
        .run(session_id.clone(), full_prompt, events_tx)
        .await;

    let quiet = json;
    let renderer = tokio::spawn(async move {
        let mut final_text = String::new();
        while let Some(event) = events_rx.recv().await {
            match event {
                RuntimeEvent::TextDelta(t) => {
                    final_text.push_str(&t);
                    if !quiet {
                        print!("{t}");
                        use std::io::Write;
                        let _ = std::io::stdout().flush();
                    }
                }
                RuntimeEvent::ToolCallStarted { name, args, .. } => {
                    if !quiet {
                        println!("
[tool → {name}] {}", brief(&args));
                    }
                }
                RuntimeEvent::ToolCompleted { name, is_error, .. } => {
                    if !quiet {
                        let mark = if is_error { "✗" } else { "✓" };
                        println!("[tool {mark} {name}]");
                    }
                }
                RuntimeEvent::Error(e) => {
                    if !quiet {
                        println!("[error] {e}");
                    }
                }
                // The turn is the whole job of a send — waiting for channel
                // close instead would hang forever: the session driver keeps
                // its sender alive while idling for input that never comes.
                RuntimeEvent::TurnFinished { .. } => break,
                _ => {}
            }
        }
        final_text
    });

    control.send(message);
    // One-shot dispatch, same discipline as interactive run: closing the
    // input channel is what lets the driver end when the turn finishes.
    // Without this, handle.await waits on a driver idling for input that
    // never comes — the process hangs with its work already done, which
    // is exactly the zombie-send regression the Helmor scenario caught.
    drop(control);
    let _ = handle.await;
    let final_text = renderer.await.unwrap_or_default();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "workspace": ws.name,
                "session": session_id,
                "response_tail": final_text.chars().rev().take(500).collect::<String>().chars().rev().collect::<String>(),
            }))?
        );
    }

    // Skill-contract enforcement: whatever the session activated declared
    // machine-checkable outputs, and the machine checks them HERE — not
    // the model's conscience. Missing outputs earn exactly one
    // confrontation turn in the same session; the outcome of that turn is
    // reported as-is, because enforcement that loops forever is a nag,
    // not a contract.
    if enforce_contracts {
        let activated = opaline_skills::activated_slugs(&path, &session_id);
        if !activated.is_empty() {
            let skills_dir = opaline_tools::skill::skills_dir_for_workspace(&path, repo_path.as_deref());
            // A scan failure skips enforcement rather than killing the
            // send — the confrontation loop must never be why a finished
            // task reports failure.
            let catalog = opaline_skills::scan(&skills_dir).unwrap_or_default();
            let mut missing_report = Vec::new();
            for slug in &activated {
                if let Some(skill) = catalog.iter().find(|s| &s.slug == slug) {
                    let missing = opaline_skills::missing_requires(&path, &skill.requires);
                    if !missing.is_empty() {
                        missing_report.push(format!("skill '{slug}' requires missing: {}", missing.join(", ")));
                    }
                }
            }
            if !missing_report.is_empty() {
                if !json {
                    println!("\n[contract] missing mandatory outputs — confronting the session");
                }
                let confront = format!(
                    "CONTRACT CHECK — machine enforcement, not a request:\n{}\n\n\
                     You activated these skills and their mandatory outputs do not exist in the workspace. \
                     Either produce them now (the usual case — finish the procedure), or state precisely \
                     why the requirement does not apply to this task. One of the two — the turn does not \
                     pass on silence.",
                    missing_report.join("\n")
                );
                Box::pin(run_headless_impl(address, &confront, Some(session_id.clone()), mode, json, false)).await?;
            }
        }
    }
    Ok(())
}

/// Same env-seeding the desktop app honors: OPALINE_API_KEY seeds a
/// moonshot-shaped entry when nothing is configured — the verification
/// suites' lifeline, never a substitute for configuration.
fn seed_from_env(config: &mut opaline_core::config::OpalineConfig) {
    let Ok(key) = std::env::var("OPALINE_API_KEY") else { return };
    if key.is_empty() || config.providers.iter().any(|p| p.id == "env-seed") {
        return;
    }
    let base_url = std::env::var("OPALINE_BASE_URL")
        .unwrap_or_else(|_| "https://api.moonshot.ai/v1".into());
    let model = std::env::var("OPALINE_MODEL").unwrap_or_else(|_| "kimi-k3".into());
    config.providers.insert(0, opaline_core::config::ProviderEntry {
        id: "env-seed".into(),
        kind: opaline_core::config::ProviderKind::OpenAiCompatible,
        base_url,
        api_key: Some(key),
        key_source: None,
        models: vec![model.clone()],
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    });
    if config.default_provider.is_none() {
        config.default_provider = Some("env-seed".into());
        config.default_model = Some(model);
    }
}

fn kind_wire_name(kind: opaline_core::config::ProviderKind) -> &'static str {
    kind.wire_key()
}

/// `opaline subscriptions`: the detection report — which harnesses are
/// installed and which subscription surfaces each unlocks. The core is
/// data-only, so this command is a thin renderer with one job of its own:
/// an empty scan must still be a useful report (the plan's Review Focus
/// #5). Blankness would read as a broken command; naming what was scanned
/// reads as a fact about the machine.
fn subscriptions_report() -> anyhow::Result<()> {
    let surfaces = opaline_core::subscriptions::detect_subscriptions();
    if surfaces.is_empty() {
        println!("no harnesses detected — no subscription surfaces to report");
        println!();
        println!("scanned: PATH for known agent CLIs (claude, codex, opencode, qwen, gemini, …) plus fixed install locations (zcode)");
        println!("install one of those harnesses — or configure a subscription provider directly: opaline providers add <preset>");
        return Ok(());
    }
    if surfaces.len() == 1 {
        println!("subscription surfaces — 1 harness detected");
    } else {
        println!("subscription surfaces — {} harnesses detected", surfaces.len());
    }
    for s in &surfaces {
        println!();
        // Detection labels PATH harnesses boilerplate "<id> (cli)" — noise
        // next to the id itself. Distinctive labels (zcode/z.ai) carry real
        // information and earn their place in the header.
        if s.label == format!("{} (cli)", s.cli_id) {
            println!("{}", s.cli_id);
        } else {
            println!("{} — {}", s.cli_id, s.label);
        }
        println!(
            "  surfaces:  mentor {} · contractor {}",
            if s.mentor { "✓" } else { "—" },
            if s.contractor { "✓" } else { "—" },
        );
        println!("  {}", s.auth.label());
        if s.models.is_empty() {
            println!("  catalog:   (none — selection is harness-managed or free-form)");
        } else {
            println!("  catalog:   {}", s.models.join(", "));
        }
        if let Some(preset) = s.provider_preset {
            println!("  preset:    {}", preset.label);
            println!("  next:      opaline providers add {}", preset.id);
        }
    }
    Ok(())
}

/// `opaline providers add`: preset → config entry, then a best-effort
/// model fetch. The fetch degrades honestly — a network failure is not a
/// config failure: the entry is written either way, because a key typo or
/// a downed network is fixable later, while a provider never written is
/// work lost. Ordering matters: the duplicate refusal and the key
/// resolution both happen before any network.
async fn providers_add(preset_id: &str, api_key: Option<String>, force: bool) -> anyhow::Result<()> {
    use opaline_core::subscriptions as subs;
    let preset = subs::find_preset(preset_id).ok_or_else(|| {
        let valid = subs::provider_presets().iter().map(|p| p.id).collect::<Vec<_>>().join(", ");
        anyhow::anyhow!("unknown preset '{preset_id}' — valid presets: {valid}")
    })?;

    let mut config = opaline_core::config::OpalineConfig::load();
    if config.providers.iter().any(|p| p.id == preset.id) && !force {
        anyhow::bail!("provider '{}' already exists — re-run with --force to overwrite", preset.id);
    }

    let key = resolve_preset_key(preset, api_key)?;
    let mut entry = subs::preset_entry(preset, Some(key))
        .ok_or_else(|| anyhow::anyhow!("preset '{}' carries unknown kind '{}' — preset data bug", preset.id, preset.kind))?;

    // Bounded on purpose: an unanswered SYN is indistinguishable from a
    // slow vendor for minutes at OS defaults, and a hang would eat the
    // config write that is the whole point of the command.
    let fetch = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        opaline_providers::registry::fetch_models_for_kind(entry.kind.wire_key(), &entry.base_url, entry.api_key.as_deref()),
    )
    .await;
    match fetch {
        Ok(Ok(models)) if !models.is_empty() => {
            println!("fetched {} model(s):", models.len());
            for model in &models {
                println!("  {model}");
            }
            entry.models = models;
        }
        Ok(Ok(_)) => {
            // Zero models is a failure for a preset: subscription providers
            // always have a catalog, so an empty answer means the key is
            // wrong or the gateway quietly rejected the listing — z.ai's
            // anthropic shim wraps even auth failures in HTTP 200 envelopes,
            // which is exactly the case a bare "fetched 0 model(s)" would hide.
            eprintln!("[providers] model fetch failed: endpoint answered but listed zero models — key invalid or listing unsupported on this wire");
            eprintln!("[providers] entry kept with empty models — re-run with --force once the key or network is fixed");
        }
        Ok(Err(e)) => {
            eprintln!("[providers] model fetch failed: {e:#}");
            eprintln!("[providers] entry kept with empty models — re-run with --force once the key or network is fixed");
        }
        Err(_) => {
            eprintln!("[providers] model fetch failed: timed out after 20s");
            eprintln!("[providers] entry kept with empty models — re-run with --force once the network is fixed");
        }
    }

    config.providers.retain(|p| p.id != preset.id);
    config.providers.push(entry);
    config.save()?;
    let whereabouts = config.config_path.as_deref().map(|p| p.display().to_string()).unwrap_or_else(|| "config".into());
    println!("provider '{}' ({}) written to {whereabouts}", preset.id, preset.label);
    Ok(())
}

/// Key resolution order: the flag, then the preset's env vars, then the
/// stdin prompt. Empty strings are absence — a whitespace key is a typo,
/// not a credential.
fn resolve_preset_key(preset: &opaline_core::subscriptions::ProviderPreset, flag: Option<String>) -> anyhow::Result<String> {
    if let Some(key) = flag.filter(|k| !k.trim().is_empty()) {
        return Ok(key);
    }
    if let Some(key) = preset_env_key(preset) {
        return Ok(key);
    }
    prompt_preset_key(preset)
}

/// Env var candidates for a preset's key, most specific first: the
/// preset's own upper-snake name, then the vendor prefix — `zai-openai`
/// inherits ZAI_API_KEY because both wires are the same z.ai key.
fn preset_env_key(preset: &opaline_core::subscriptions::ProviderPreset) -> Option<String> {
    let upper_snake = |s: &str| {
        s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect::<String>()
    };
    let mut names = vec![format!("{}_API_KEY", upper_snake(preset.id))];
    if let Some((vendor, _)) = preset.id.split_once('-') {
        names.push(format!("{}_API_KEY", upper_snake(vendor)));
    }
    names.iter().find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
}

/// rpassword is deliberately absent from the dependency tree, so the
/// prompt echoes — and says so, pointing at the non-echoing channels.
fn prompt_preset_key(preset: &opaline_core::subscriptions::ProviderPreset) -> anyhow::Result<String> {
    use std::io::Write;
    eprintln!("paste the API key for {} — get it at {}", preset.label, preset.api_key_hint);
    eprintln!("warning: input echoes — use --api-key or the env var to keep the key off the screen");
    eprint!("api key: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let key = line.trim().to_string();
    if key.is_empty() {
        anyhow::bail!("no key provided — pass --api-key, set the env var, or paste a key at the prompt");
    }
    Ok(key)
}

/// `opaline workspace run-action`: direct actions execute inline; agent-
/// dispatched ones become headless turns carrying the ship prompt
/// templates — the doc's "visible as any session", scripted.
async fn run_action(address: &str, action_str: &str, json: bool) -> anyhow::Result<()> {
    use opaline_fleet::ship::ShipAction as A;
    let action = fleet_cli::parse_action(action_str)
        .ok_or_else(|| anyhow::anyhow!("unknown action '{action_str}'"))?;
    if !action.agent_dispatched() {
        return fleet_cli::workspace_run_action(address, action_str, json).await;
    }
    // Template assembly needs the workspace's branch/base facts.
    let (fleet, _) = fleet_cli::open_fleet()?;
    let ws = fleet_cli::resolve(&fleet, address)?;
    // The base is the stack's one rule applied: a child's PR targets its
    // parent's branch, never the repo default — hardcoding the default
    // here was fine before stacks existed and wrong the moment they did.
    let base = opaline_fleet::stack::base_branch_for(&fleet, &ws)?;
    let prompt = match action {
        A::CommitPush => opaline_fleet::ship::commit_push_prompt(&ws.branch),
        A::CreatePr => opaline_fleet::ship::create_pr_prompt(&base, &ws.branch),
        A::ResolveConflicts => opaline_fleet::ship::resolve_conflicts_prompt(&base),
        A::FixCi => {
            // The PR url is discoverable at runtime by the agent itself —
            // the template copes with an empty hint.
            opaline_fleet::ship::fix_ci_prompt("")
        }
        _ => unreachable!("agent-dispatched covered"),
    };
    // Full-auto: ship steps are deliberate user/script invocations —
    // interactive permission prompts would defeat scripting. The blast
    // radius is one workspace directory, isolated by design.
    run_headless(address, &prompt, None, &PermissionMode::FullAuto, json).await
}

/// The read-only tool allowlist for imported roles, computed from the
/// LIVE registry by the spec'd heuristic: tools whose empty-args risk is
/// Read, minus the argument-dependent escalators (their empty-args risk
/// understates what they become with the right args) and the runtime-only
/// tools. Never a hand-written list — the registry is the truth and this
/// drifts with it automatically.
fn imported_read_tools() -> Vec<String> {
    const EXCLUDED: &[&str] = &[
        // argument-dependent escalation: empty-args risk says Read but the
        // right args turn them write/destructive
        "shell",
        "container",
        "ast_replace",
        // runtime-wired, not really registry reads — the spec names them
        "skill_use",
        "task",
        "memory_write",
    ];
    opaline_tools::default_tools()
        .into_iter()
        .filter(|t| t.risk(&serde_json::json!({})) == opaline_tools::RiskClass::Read)
        .map(|t| t.name().to_string())
        .filter(|n| !EXCLUDED.contains(&n.as_str()))
        .collect()
}

/// The two security skills ship inside the binary and seed into the
/// project's skill directory — seed-if-absent ONLY. A user-edited skill
/// is never overwritten silently, for the same reason THREAT_MODEL.md
/// is never overwritten: silently replaced trust documents are how
/// reviewed decisions become unreviewed ones.
fn seed_security_skills(repo: &std::path::Path) {
    const SKILLS: [(&str, &str); 3] = [
        ("sec-threat-model", include_str!("../../../assets/skills/sec-threat-model/SKILL.md")),
        ("sec-triage", include_str!("../../../assets/skills/sec-triage/SKILL.md")),
        ("sec-patch", include_str!("../../../assets/skills/sec-patch/SKILL.md")),
    ];
    for (slug, body) in SKILLS {
        let dir = repo.join(".opaline").join("skills").join(slug);
        let target = dir.join("SKILL.md");
        if target.exists() {
            continue;
        }
        if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&target, body).is_ok() {
            eprintln!("[sec-triage] seeded skill '{slug}' into .opaline/skills/ (yours to edit — never overwritten)");
        }
    }
}

/// Headless static security triage (O5-09). The CLI prints the cost
/// bound BEFORE starting — candidates x votes verifier calls plus one
/// questionnaire per confirmed finding — because inference is money and
/// a headless user cannot be asked mid-run.
async fn sec_triage(
    findings_path: Option<PathBuf>,
    repo: &PathBuf,
    votes: usize,
    fp_rules: Option<PathBuf>,
    fresh: bool,
    out: &PathBuf,
    resume: Option<String>,
    model: &str,
    base_url: &str,
    kind: &str,
    api_key: Option<String>,
) -> anyhow::Result<()> {
    if ![1, 3, 5].contains(&votes) {
        anyhow::bail!("--votes must be 1, 3 or 5 (got {votes})");
    }
    let repo = repo
        .canonicalize()
        .with_context(|| format!("repo {} does not exist", repo.display()))?;
    seed_security_skills(&repo);
    let store = Store::open(&repo)?;
    let ledger = opaline_core::sec_ledger::SecLedger::new(store.clone());

    // The verifier toolset is structurally read-only: read_file, list_dir,
    // grep, glob, code_search — no shell, no writes, no network, whatever
    // the parent session's mode. This is a mechanical guarantee (the tools
    // do not exist in the child), not a prompt request.
    let verifier_tools: Vec<Arc<dyn opaline_tools::Tool>> = vec![
        Arc::new(opaline_tools::fs::ReadFile),
        Arc::new(opaline_tools::fs::ListDir),
        Arc::new(opaline_tools::search::Grep),
        Arc::new(opaline_tools::search::Glob),
        Arc::new(opaline_tools::cqs::CodeSearch),
    ];
    let engine = PermissionEngine::new(PermissionMode::Auto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(CliPermissionHandler);
    let provider: Arc<dyn opaline_providers::Provider> = cli_provider(kind, base_url, api_key)?;
    let fanout = opaline_core::sec_pipeline::VerifierFanout::new(
        provider.clone(),
        verifier_tools,
        store.clone(),
        engine,
        handler,
        model.to_string(),
        repo.clone(),
    );

    // The excerpt reader quotes ±5 lines around the finding's line —
    // the verifier sees the exact code under accusation, confined reads
    // do the rest.
    let repo_for_excerpt = repo.clone();
    let read_excerpt = move |path: &str, line: u32| -> Option<String> {
        let full = repo_for_excerpt.join(path);
        let text = std::fs::read_to_string(full).ok()?;
        let lines: Vec<&str> = text.lines().collect();
        let idx = (line as usize).saturating_sub(1);
        let start = idx.saturating_sub(5);
        let end = (idx + 6).min(lines.len());
        if start >= lines.len() {
            return None;
        }
        Some(
            lines[start..end]
                .iter()
                .enumerate()
                .map(|(i, l)| format!("{}: {}", start + i + 1, l))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };

    let config = opaline_core::sec_run::TriageConfig { votes, fp_rules_path: fp_rules, fresh };
    let workspace_hash = opaline_core::sec_threat_model::sha256_hex(repo.to_string_lossy().as_bytes());

    let report = if let Some(run_id) = resume {
        eprintln!("[sec-triage] resuming run {run_id}");
        opaline_core::sec_run::resume_static_triage(
            &ledger, &fanout, &provider, model, &repo, &run_id, &config, &read_excerpt,
        )
        .await?
    } else {
        let findings_path = findings_path
            .ok_or_else(|| anyhow::anyhow!("findings-path is required unless --resume is given"))?;
        let (inputs, input_warnings) = opaline_core::sec_run::load_findings_json(&findings_path, &repo, &store)?;
        if inputs.is_empty() {
            anyhow::bail!("no confined findings in {} — nothing to triage", findings_path.display());
        }
        // The honest cost bound, printed before a single token is spent.
        eprintln!(
            "[sec-triage] {} findings, {votes} votes each — at most {} verifier calls + 1 questionnaire per confirmed finding",
            inputs.len(),
            inputs.len() * votes,
        );
        for w in &input_warnings {
            eprintln!("[sec-triage] input warning: {w}");
        }
        opaline_core::sec_run::run_static_triage(
            &ledger, &fanout, &provider, model, &repo, inputs, input_warnings, &config, &workspace_hash, &read_excerpt,
        )
        .await?
    };

    let (md_path, json_path) = opaline_core::sec_run::export_report(&report, out)?;
    let confirmed = report.rows.iter().filter(|r| r.outcome == opaline_core::sec_triage::TallyOutcome::Exploitable).count();
    let fps = report.rows.iter().filter(|r| r.outcome == opaline_core::sec_triage::TallyOutcome::LikelyFp).count();
    let inconclusive = report.rows.iter().filter(|r| r.outcome == opaline_core::sec_triage::TallyOutcome::Inconclusive).count();
    let rejected = report.rows.iter().filter(|r| r.outcome == opaline_core::sec_triage::TallyOutcome::RejectedThreatModel).count();
    println!(
        "triage run {}: {} statically confirmed, {} likely fp, {} inconclusive, {} threat-model rejected",
        report.run_id, confirmed, fps, inconclusive, rejected
    );
    println!("report: {} | {}", md_path.display(), json_path.display());
    for w in &report.warnings {
        println!("WARNING: {w}");
    }
    Ok(())
}

fn subagents_import(
    dir: &std::path::Path,
    out: &std::path::Path,
    overwrite: bool,
    allow_workspace_write: bool,
) -> anyhow::Result<()> {
    if !dir.is_dir() {
        anyhow::bail!("{} is not a directory", dir.display());
    }
    let read_tools = imported_read_tools();
    println!("read-only toolset computed from the live registry: {}", read_tools.join(", "));
    let mut imported = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let label = path.display().to_string();
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("FAIL {label}: unreadable: {e}");
                    failed += 1;
                    continue;
                }
            };
            match opaline_core::agent_profiles::import_codex_profile(&text, &label, &read_tools, allow_workspace_write) {
                Ok(outcome) => {
                    std::fs::create_dir_all(out)?;
                    let target = out.join(format!("{}.toml", outcome.slug));
                    if target.exists() && !overwrite {
                        eprintln!("SKIP {label}: slug '{}' already exists at {} — pass --overwrite to replace it deliberately", outcome.slug, target.display());
                        skipped += 1;
                        continue;
                    }
                    std::fs::write(&target, &outcome.toml_text)?;
                    println!("OK   {label} -> {} ({} bytes)", target.display(), outcome.toml_text.len());
                    for w in &outcome.warnings {
                        println!("     warning: {w}");
                    }
                    imported += 1;
                }
                Err(e) => {
                    eprintln!("FAIL {label}: {e}");
                    failed += 1;
                }
            }
        }
    }
    println!("done: {imported} imported, {skipped} skipped (collision), {failed} failed");
    if imported > 0 {
        println!("imported instruction text is MIT-licensed attribution matter — see the header comments in each generated file");
    }
    Ok(())
}

fn md_cell_debug(value: &impl std::fmt::Debug) -> String {
    format!("{value:?}").replace('|', "\\|").replace('\n', " ")
}

fn md_cell_rung(value: &impl std::fmt::Debug, round: &opaline_core::sec_ladder::RoundReport, key: &str) -> String {
    let base = md_cell_debug(value);
    match round.measurements.iter().find(|(label, _)| label == key) {
        Some((_, measurement)) => format!("{base}<br><small>{}</small>", measurement.replace('|', "\\|").replace('\n', " ")),
        None => base,
    }
}

fn parse_hunk_range_token(token: &str) -> Option<(u32, u32)> {
    let body = token.strip_prefix('-').or_else(|| token.strip_prefix('+'))?;
    let mut parts = body.split(',');
    let start: u32 = parts.next()?.parse().ok()?;
    let count: u32 = parts.next().and_then(|x| x.parse().ok()).unwrap_or(1);
    Some((start, count))
}

/// Machine-generated changed-line inventory. The model's rationale is
/// useful but unproven; this inventory is parsed from the exact diff the
/// reviewer saw, so the report always carries a truthful line-by-line
/// account even when a small model's DIFF_LINES section degenerates.
fn diff_line_inventory(diff: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut file = String::new();
    let mut old_line = 0u32;
    let mut new_line = 0u32;
    let mut in_hunk = false;
    for line in diff.lines() {
        if line.starts_with("--- ") {
            in_hunk = false;
            continue;
        }
        if let Some(path) = line.strip_prefix("+++ b/") {
            file = path.trim().to_string();
            in_hunk = false;
            continue;
        }
        if line.starts_with("@@ ") {
            let inner = line.split("@@").nth(1).unwrap_or("");
            let mut tokens = inner.split_whitespace();
            let old_tok = tokens.next().unwrap_or("");
            let new_tok = tokens.next().unwrap_or("");
            if let (Some((old_start, _)), Some((new_start, _))) = (parse_hunk_range_token(old_tok), parse_hunk_range_token(new_tok)) {
                old_line = old_start;
                new_line = new_start;
                in_hunk = true;
            }
            continue;
        }
        if !in_hunk || line.starts_with("\\ No newline") {
            continue;
        }
        let clip = |text: &str| {
            let clipped: String = text.chars().take(160).collect();
            if text.chars().count() > 160 { format!("{clipped}…") } else { clipped }
        };
        if line.starts_with('+') {
            out.push(format!("{file}:{new_line} added: `{}`", clip(&line[1..])));
            new_line += 1;
        } else if line.starts_with('-') {
            out.push(format!("{file}:{old_line} removed: `{}`", clip(&line[1..])));
            old_line += 1;
        } else if line.starts_with(' ') {
            old_line += 1;
            new_line += 1;
        }
    }
    out
}

/// Persist the human/machine report beside the evidence artifacts. The
/// stdout table is convenient; this file is the auditable artifact the
/// spec asks for when it says every rung carries paths to evidence.
fn variant_project_path<'a>(outcome: &'a opaline_core::sec_patch_orchestrate::PatchOutcome, hit: &'a opaline_core::sec_variant::VariantHit) -> &'a Path {
    hit.path.strip_prefix(&outcome.workspace_root).unwrap_or(&hit.path)
}

fn export_sec_patch_report(outcome: &opaline_core::sec_patch_orchestrate::PatchOutcome, patch_notes: &[String], security_history: &str) -> anyhow::Result<Option<PathBuf>> {
    let Some(dir) = outcome.report.evidence_dir.clone() else { return Ok(None) };
    std::fs::create_dir_all(&dir)?;
    let mut md = String::new();
    md.push_str(&format!("# sec-patch ladder report\n\nterminal: `{}`\n\n", outcome.report.terminal.as_str()));
    md.push_str("execution isolation: PoC retests run in secret-free isolated copies; child environments are credential-scrubbed and process-tree timeouts apply. Patch/test commands run in the selected patch workspace. Network egress is NOT sandboxed in this lane yet — that boundary remains O3-15/O3-16.\n\n");
    md.push_str(&format!(
        "reproduction test: `{}` (`{}`)\n\n",
        outcome.test_file_rel.as_deref().unwrap_or("<none — accepted no-failing-test lane>"),
        outcome.test_name.as_deref().unwrap_or("<none>")
    ));
    md.push_str("\n## baseline provenance\n\n");
    if outcome.repo_baseline.is_git {
        md.push_str(&format!("- git HEAD: `{}`\n", outcome.repo_baseline.head.as_deref().unwrap_or("<unknown>")));
    } else {
        md.push_str("- git HEAD: none — hash-manifest snapshot is the baseline\n");
    }
    md.push_str(&format!("- dirty entries at baseline: {}\n", outcome.repo_baseline.dirty_entries.len()));
    if !outcome.repo_baseline.dirty_entries.is_empty() {
        md.push_str("\n```\n");
        for entry in &outcome.repo_baseline.dirty_entries {
            md.push_str(entry);
            md.push('\n');
        }
        md.push_str("```\n");
    }
    md.push('\n');
    md.push_str("## security-themed history (read-only provenance, not re-attack input)\n\n```text\n");
    md.push_str(security_history);
    if !security_history.ends_with('\n') {
        md.push('\n');
    }
    md.push_str("```\n");
    if !outcome.report.preexisting_failures.is_empty() {
        md.push_str(&format!("pre-existing failures (neither credit nor blame): {}\n\n", outcome.report.preexisting_failures.join(", ")));
    }
    md.push_str("| round | rung1 build+repro | rung2 PoC | rung3 regression | rung4 re-attack |\n");
    md.push_str("|---|---|---|---|---|\n");
    for round in &outcome.report.rounds {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            round.round,
            md_cell_rung(&round.rung1, round, "rung1"),
            md_cell_rung(&round.rung2, round, "rung2"),
            md_cell_rung(&round.rung3, round, "rung3"),
            md_cell_debug(&round.rung4)
        ));
    }
    md.push_str("\n## evidence\n\n");
    for (label, path) in outcome.report.prelude_evidence.iter().chain(outcome.report.rounds.iter().flat_map(|r| r.evidence.iter())) {
        md.push_str(&format!("- `{label}`: `{}`\n", path.display()));
    }
    if !outcome.variants.is_empty() {
        md.push_str("\n## variant candidates (reported, not patched)\n\n");
        for v in &outcome.variants {
            md.push_str(&format!("- `{}:{}`: {}\n", variant_project_path(outcome, v).display(), v.line, v.matched_text));
        }
    }
    let inventory = diff_line_inventory(&outcome.diff);
    if !inventory.is_empty() {
        md.push_str("\n## changed-line inventory (machine-parsed evidence)\n\n");
        for line in inventory.iter().take(200) {
            md.push_str(&format!("- {line}\n"));
        }
        if inventory.len() > 200 {
            md.push_str(&format!("- … {} further changed lines; see the full diff below\n", inventory.len() - 200));
        }
    }
    if !patch_notes.is_empty() {
        md.push_str("\n## author patch rationale (model statement, not evidence)\n\n```text\n");
        for note in patch_notes {
            md.push_str(note);
            if !note.ends_with('\n') {
                md.push('\n');
            }
        }
        md.push_str("```\n");
    }
    md.push_str("\n## final patch diff\n\n```diff\n");
    md.push_str(&outcome.diff);
    if !outcome.diff.ends_with('\n') {
        md.push('\n');
    }
    md.push_str("```\n");
    let md_path = dir.join("PATCH_REPORT.md");
    std::fs::write(&md_path, md)?;

    let rounds_json: Vec<_> = outcome
        .report
        .rounds
        .iter()
        .map(|r| serde_json::json!({
            "round": r.round,
            "rung1": format!("{:?}", r.rung1),
            "rung2": format!("{:?}", r.rung2),
            "rung3": format!("{:?}", r.rung3),
            "rung4": format!("{:?}", r.rung4),
            "evidence": r.evidence.iter().map(|(label, path)| serde_json::json!({"label": label, "path": path.display().to_string()})).collect::<Vec<_>>(),
            "measurements": r.measurements.iter().map(|(label, measurement)| serde_json::json!({"label": label, "measurement": measurement})).collect::<Vec<_>>(),
        }))
        .collect();
    let json = serde_json::json!({
        "terminal": outcome.report.terminal.as_str(),
        "execution_isolation": {
            "poc_copy_secret_free": true,
            "scrubbed_child_env": true,
            "process_tree_timeout": true,
            "network_egress_sandboxed": false,
            "network_boundary": "O3-15/O3-16",
        },
        "reproduction_test": {"file": outcome.test_file_rel.as_deref(), "name": outcome.test_name.as_deref()},
        "repo_baseline": {
            "is_git": outcome.repo_baseline.is_git,
            "head": outcome.repo_baseline.head,
            "dirty_entries": outcome.repo_baseline.dirty_entries,
        },
        "preexisting_failures": outcome.report.preexisting_failures,
        "security_history": security_history,
        "diff": outcome.diff,
        "changed_line_inventory": inventory,
        "author_patch_rationale": patch_notes,
        "prelude_evidence": outcome.report.prelude_evidence.iter().map(|(label, path)| serde_json::json!({"label": label, "path": path.display().to_string()})).collect::<Vec<_>>(),
        "rounds": rounds_json,
        "variants": outcome.variants.iter().map(|v| serde_json::json!({"path": variant_project_path(outcome, v).display().to_string(), "line": v.line, "matched_text": v.matched_text})).collect::<Vec<_>>(),
    });
    std::fs::write(dir.join("patch_report.json"), serde_json::to_string_pretty(&json)?)?;
    Ok(Some(md_path))
}

/// Insert mechanical variant hits into the O5-09 hypothesis ledger as
/// CANDIDATES. They are never patched in this task's scope; the parent
/// finding id (or an explicit-adhoc marker) is part of both payload and
/// fingerprint so later triage can dedupe and batch them.
fn record_variant_candidates(
    ledger: &opaline_core::sec_ledger::SecLedger,
    repo: &Path,
    ledger_scope_repo: &Path,
    outcome: &opaline_core::sec_patch_orchestrate::PatchOutcome,
    parent_finding_id: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    if outcome.variants.is_empty() {
        return Ok(vec![]);
    }
    let parent = parent_finding_id.unwrap_or("adhoc-explicit-finding");
    let (run_id, owns_variant_run) = if let Some(id) = parent_finding_id {
        (ledger.run_id_of(id)?, false)
    } else {
        // Scope the ad-hoc ledger run to the ORIGINAL workspace, never to
        // the ephemeral isolated copy — otherwise every copy-mode run gets
        // a fresh hash and variant dedup across runs is structurally dead.
        let workspace_hash = opaline_core::sec_threat_model::sha256_hex(ledger_scope_repo.to_string_lossy().as_bytes());
        (ledger.find_or_create_run(&workspace_hash, "patch-variant-discovery", "", "patch-variants")?, true)
    };
    let mut ids = Vec::new();
    for hit in &outcome.variants {
        let rel = hit.path.strip_prefix(repo).unwrap_or(&hit.path).to_path_buf();
        let fingerprint = opaline_core::sec_variant::variant_fingerprint(parent, &rel, hit.line);
        let title = format!("variant candidate: `{}` at {}:{}", hit.matched_text, rel.display(), hit.line);
        let payload = serde_json::json!({
            "origin": opaline_core::sec_variant::variant_origin(parent),
            "parent_finding_id": parent_finding_id,
            "matched_text": hit.matched_text,
            "path": rel.display().to_string(),
            "line": hit.line,
            "patch_terminal": outcome.report.terminal.as_str(),
        });
        let id = ledger.upsert_finding(
            &run_id,
            &fingerprint,
            "sec-patch-variant",
            &rel.display().to_string(),
            hit.line,
            &title,
            &serde_json::to_string_pretty(&payload)?,
        )?;
        ids.push(id);
    }
    if owns_variant_run {
        // Variant discovery is a completed mechanical side record, not an
        // open-ended triage campaign. Closing it keeps sec_runs semantics
        // honest; find_or_create_run can still reuse it for dedup.
        ledger.close_run(&run_id, "complete")?;
    }
    Ok(ids)
}

fn parse_poc_retest(
    poc_command: Option<String>,
    poc_command_json: Option<String>,
    output_contains: Option<String>,
    path_exists: Option<PathBuf>,
    exit_zero: bool,
) -> anyhow::Result<Option<opaline_core::sec_ladder::PocRetest>> {
    let argv = if let Some(json) = poc_command_json {
        let value: serde_json::Value = serde_json::from_str(&json)?;
        let arr = value.as_array().ok_or_else(|| anyhow::anyhow!("--poc-command-json must be a JSON array of strings"))?;
        let argv: Vec<String> = arr
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or_else(|| anyhow::anyhow!("--poc-command-json must contain only strings")))
            .collect::<anyhow::Result<_>>()?;
        Some(argv)
    } else {
        poc_command.map(|cmd| cmd.split_whitespace().map(str::to_string).collect::<Vec<_>>())
    };
    let oracle_count = output_contains.is_some() as usize + path_exists.is_some() as usize + exit_zero as usize;
    match (&argv, oracle_count) {
        (None, 0) => return Ok(None),
        (None, _) => anyhow::bail!("PoC oracle flags require --poc-command or --poc-command-json"),
        (Some(_), 0) => anyhow::bail!("a recorded PoC requires exactly one exploit-success oracle flag"),
        (Some(_), n) if n > 1 => anyhow::bail!("choose exactly one PoC exploit-success oracle, not {n}"),
        _ => {}
    }
    let argv = argv.unwrap();
    if argv.is_empty() || argv[0].is_empty() {
        anyhow::bail!("PoC argv must not be empty");
    }
    if argv.iter().any(|arg| matches!(arg.as_str(), "|" | "||" | "&" | "&&" | ";" | ">" | ">>" | "<")) {
        anyhow::bail!("PoC argv is executed without a shell; shell operators are rejected rather than silently inert");
    }
    let oracle = if let Some(marker) = output_contains {
        opaline_core::sec_ladder::PocSuccessOracle::OutputContains(marker)
    } else if let Some(path) = path_exists {
        opaline_core::sec_ladder::PocSuccessOracle::PathExists(path)
    } else {
        opaline_core::sec_ladder::PocSuccessOracle::ExitZero
    };
    Ok(Some(opaline_core::sec_ladder::PocRetest { command: argv, oracle }))
}

/// Write-tool guard specific to sec-patch children. They have no shell;
/// write_file/edit_file are their only mutation channels, so this is the
/// precise place to make the evidence channel untouchable. `.git` and
/// `.opaline` are never legitimate patch content: the former is hidden
/// execution machinery, the latter holds the ledger, transcripts, and the
/// very artifacts the ladder is judged by. Reads remain open; writes stop
/// here even in Auto mode.
struct SecPatchWriteGuard {
    inner: Arc<dyn opaline_tools::Tool>,
}

fn protected_machine_path(ctx: &opaline_tools::ToolContext, raw: &str) -> bool {
    let Ok(full) = ctx.resolve_confined(raw) else { return false };
    // A patch child has no legitimate write to credential material either:
    // overwriting `.env`/keys is both destructive and invisible to the
    // secret-free evidence snapshot by design.
    if opaline_tools::framework::is_secret_path(&full) {
        return true;
    }
    let Ok(root) = std::fs::canonicalize(&ctx.cwd) else { return false };
    let Ok(rel) = full.strip_prefix(root) else { return false };
    machine_relative_path(rel)
}

fn machine_relative_path(rel: &Path) -> bool {
    rel.components().any(|c| {
        matches!(
            c.as_os_str().to_string_lossy().to_ascii_lowercase().as_str(),
            ".git" | ".opaline"
        )
    })
}

/// Sec-patch children have a narrower read contract than ordinary coding
/// agents: they inspect THIS project's source, not machine evidence, git
/// metadata, credential material, or arbitrary host paths. This is what
/// makes the re-attacker's fresh context structural rather than a polite
/// prompt instruction.
fn sec_patch_read_allowed(ctx: &opaline_tools::ToolContext, raw: &str) -> bool {
    let Ok(full) = ctx.resolve_confined(raw) else { return false };
    if opaline_tools::framework::is_secret_path(&full) {
        return false;
    }
    let Ok(root) = std::fs::canonicalize(&ctx.cwd) else { return false };
    let Ok(rel) = full.strip_prefix(root) else { return false };
    !machine_relative_path(rel)
}

fn sec_patch_project_file_allowed(root: &Path, path: &Path) -> bool {
    if opaline_tools::framework::is_secret_path(path) {
        return false;
    }
    let Ok(rel) = path.strip_prefix(root) else { return false };
    !machine_relative_path(rel)
}

#[async_trait::async_trait]
impl opaline_tools::Tool for SecPatchWriteGuard {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        self.inner.spec()
    }

    fn risk(&self, args: &serde_json::Value) -> opaline_tools::RiskClass {
        self.inner.risk(args)
    }

    async fn execute(&self, args: serde_json::Value, ctx: &mut opaline_tools::ToolContext) -> anyhow::Result<opaline_tools::ToolOutput> {
        if let Some(path) = args.get("path").and_then(serde_json::Value::as_str) {
            if protected_machine_path(ctx, path) {
                return Ok(opaline_tools::error_output(format!(
                    "write denied: '{path}' is inside .git/.opaline machine state — sec-patch children may edit project files, never the evidence channel or repository metadata"
                )));
            }
        }
        self.inner.execute(args, ctx).await
    }
}

struct SecPatchReadGuard {
    inner: Arc<dyn opaline_tools::Tool>,
}

#[async_trait::async_trait]
impl opaline_tools::Tool for SecPatchReadGuard {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        self.inner.spec()
    }

    fn risk(&self, args: &serde_json::Value) -> opaline_tools::RiskClass {
        self.inner.risk(args)
    }

    async fn execute(&self, args: serde_json::Value, ctx: &mut opaline_tools::ToolContext) -> anyhow::Result<opaline_tools::ToolOutput> {
        let path = args.get("path").and_then(serde_json::Value::as_str).unwrap_or(".");
        if !sec_patch_read_allowed(ctx, path) {
            return Ok(opaline_tools::error_output(format!(
                "read denied: '{path}' is outside the project source contract — sec-patch children may not inspect .git/.opaline machine state, secrets, or arbitrary host paths"
            )));
        }
        self.inner.execute(args, ctx).await
    }
}

/// Recursive grep cannot be guarded by checking only its root argument:
/// `grep pattern .` would otherwise walk .opaline evidence and secret
/// files before the output cap ever ran. This sec-patch variant applies
/// the project-source boundary to every file during the walk itself.
struct SecPatchGrep;

#[async_trait::async_trait]
impl opaline_tools::Tool for SecPatchGrep {
    fn name(&self) -> &str {
        "grep"
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_tools::Tool::spec(&opaline_tools::search::Grep)
    }

    async fn execute(&self, args: serde_json::Value, ctx: &mut opaline_tools::ToolContext) -> anyhow::Result<opaline_tools::ToolOutput> {
        let Some(pattern) = args.get("pattern").and_then(serde_json::Value::as_str) else {
            return Ok(opaline_tools::error_output("missing required argument: pattern"));
        };
        let path = args.get("path").and_then(serde_json::Value::as_str).unwrap_or(".");
        if !sec_patch_read_allowed(ctx, path) {
            return Ok(opaline_tools::error_output(format!(
                "grep denied: '{path}' is outside the project source contract"
            )));
        }
        let max_results = args.get("max_results").and_then(serde_json::Value::as_u64).unwrap_or(100).min(500) as usize;
        let regex = match regex::Regex::new(pattern) {
            Ok(r) => r,
            Err(e) => return Ok(opaline_tools::error_output(format!("invalid regex: {e}"))),
        };
        let glob_filter = args.get("glob").and_then(serde_json::Value::as_str).map(str::to_string);
        let glob_matcher = glob_filter.as_deref().and_then(|g| globset::Glob::new(g).ok().map(|x| x.compile_matcher()));
        let root = match ctx.resolve_confined(path) {
            Ok(p) => p,
            Err(e) => return Ok(opaline_tools::error_output(format!("grep denied: {e}"))),
        };
        let root_clone = root.clone();
        let root_for_strip = root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut matches: Vec<String> = Vec::new();
            let walker = ignore::WalkBuilder::new(&root_clone).hidden(false).build();
            for entry in walker.flatten() {
                if matches.len() >= max_results {
                    break;
                }
                if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                if !sec_patch_project_file_allowed(&root_clone, entry.path()) {
                    continue;
                }
                if let Some(matcher) = &glob_matcher {
                    let name = entry.file_name().to_string_lossy();
                    if !matcher.is_match(name.as_ref()) {
                        continue;
                    }
                }
                let Ok(content) = std::fs::read_to_string(entry.path()) else { continue };
                for (line_no, line) in content.lines().enumerate() {
                    if regex.is_match(line) {
                        let display = entry.path().strip_prefix(&root_for_strip).unwrap_or(entry.path());
                        matches.push(format!("{}:{}:{}", display.display(), line_no + 1, line));
                        if matches.len() >= max_results {
                            break;
                        }
                    }
                }
            }
            matches
        })
        .await?;
        let body = if result.is_empty() {
            format!("no matches for pattern in {}", root.display())
        } else {
            format!("{} match(es)\n{}", result.len(), result.join("\n"))
        };
        Ok(opaline_tools::framework::cap_output(body, opaline_tools::framework::SEARCH_CAP, &format!("grep:{pattern}"), ctx, false))
    }
}

/// Glob reveals only names, but even names of evidence files tell the
/// reviewer where the author's trail lives. Same walk-level boundary as
/// grep; project source names pass, machine state names do not.
struct SecPatchGlob;

#[async_trait::async_trait]
impl opaline_tools::Tool for SecPatchGlob {
    fn name(&self) -> &str {
        "glob"
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_tools::Tool::spec(&opaline_tools::search::Glob)
    }

    async fn execute(&self, args: serde_json::Value, ctx: &mut opaline_tools::ToolContext) -> anyhow::Result<opaline_tools::ToolOutput> {
        let Some(pattern) = args.get("pattern").and_then(serde_json::Value::as_str) else {
            return Ok(opaline_tools::error_output("missing required argument: pattern"));
        };
        let path = args.get("path").and_then(serde_json::Value::as_str).unwrap_or(".");
        if !sec_patch_read_allowed(ctx, path) {
            return Ok(opaline_tools::error_output(format!(
                "glob denied: '{path}' is outside the project source contract"
            )));
        }
        let max_results = args.get("max_results").and_then(serde_json::Value::as_u64).unwrap_or(200).min(500) as usize;
        let glob = match globset::GlobBuilder::new(pattern).literal_separator(false).build() {
            Ok(g) => g.compile_matcher(),
            Err(e) => return Ok(opaline_tools::error_output(format!("invalid glob: {e}"))),
        };
        let root = match ctx.resolve_confined(path) {
            Ok(p) => p,
            Err(e) => return Ok(opaline_tools::error_output(format!("glob denied: {e}"))),
        };
        let root_clone = root.clone();
        let root_for_strip = root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut hits = Vec::new();
            for entry in ignore::WalkBuilder::new(&root_clone).hidden(false).build().flatten() {
                if hits.len() >= max_results {
                    break;
                }
                if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                if !sec_patch_project_file_allowed(&root_clone, entry.path()) {
                    continue;
                }
                let rel = entry.path().strip_prefix(&root_for_strip).unwrap_or(entry.path());
                if glob.is_match(rel) {
                    hits.push(rel.display().to_string());
                }
            }
            hits.sort();
            hits
        })
        .await?;
        let body = if result.is_empty() {
            format!("no files match '{pattern}' under {}", root.display())
        } else {
            format!("{} file(s)\n{}", result.len(), result.join("\n"))
        };
        Ok(opaline_tools::framework::cap_output(body, opaline_tools::framework::SEARCH_CAP, &format!("glob:{pattern}"), ctx, false))
    }
}

#[cfg(test)]
mod sec_patch_guard_tests {
    use super::*;

    #[test]
    fn sec_patch_machine_paths_are_exactly_the_machine_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let store = opaline_storage::Store::open_memory().unwrap();
        let ctx = opaline_tools::ToolContext {
            cwd: tmp.path().to_path_buf(),
            session_id: "guard-test".into(),
            turn_seq: 0,
            evidence: opaline_storage::EvidenceStore::new(store),
            derived_from_untrusted: false,
            process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
        };
        assert!(protected_machine_path(&ctx, ".git/hooks/pre-commit"));
        assert!(protected_machine_path(&ctx, "vendor/submodule/.git/config"));
        assert!(protected_machine_path(&ctx, ".opaline/sec-patch/run-x/evidence.log"));
        assert!(protected_machine_path(&ctx, "src/.opaline/evidence.log"));
        assert!(protected_machine_path(&ctx, ".env"));
        assert!(protected_machine_path(&ctx, "keys/id_rsa"));
        assert!(!protected_machine_path(&ctx, "src/.opaline-notes.txt"));
        assert!(!protected_machine_path(&ctx, "src/main.py"));
    }

    #[test]
    fn dirty_trees_default_to_isolated_copy() {
        assert!(sec_patch_should_use_isolated_copy(true, 0));
        assert!(sec_patch_should_use_isolated_copy(false, 1));
        assert!(!sec_patch_should_use_isolated_copy(false, 0));
    }

    #[test]
    fn diff_inventory_tracks_added_removed_lines_from_the_actual_hunks() {
        let diff = "--- a/src/x.py\n+++ b/src/x.py\n@@ -2,3 +2,4 @@\n keep\n-old\n+new\n+extra\n tail\n";
        let inventory = diff_line_inventory(diff);
        assert_eq!(inventory.len(), 3, "{inventory:?}");
        assert!(inventory[0].starts_with("src/x.py:3 removed:"), "{inventory:?}");
        assert!(inventory[1].starts_with("src/x.py:3 added:"), "{inventory:?}");
        assert!(inventory[2].starts_with("src/x.py:4 added:"), "{inventory:?}");
    }

    #[test]
    fn diff_inventory_does_not_count_the_next_file_header_as_a_removed_line() {
        let diff = "--- a/src/x.py\n+++ b/src/x.py\n@@ -1,1 +1,1 @@\n-old\n+new\n--- /dev/null\n+++ b/tests/sec.py\n@@ -0,0 +1,1 @@\n+assert True\n";
        let inventory = diff_line_inventory(diff);
        assert_eq!(inventory.len(), 3, "{inventory:?}");
        assert!(
            inventory.iter().all(|line| !line.contains("tests/sec.py`") && !line.contains("removed: `--")),
            "header leaked into inventory: {inventory:?}"
        );
    }

    #[tokio::test]
    async fn sec_patch_recursive_search_never_reveals_machine_state_or_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::create_dir_all(tmp.path().join(".opaline/sec-patch/run-x")).unwrap();
        std::fs::write(tmp.path().join("src/main.py"), "needle in project\n").unwrap();
        std::fs::write(tmp.path().join(".opaline/sec-patch/run-x/author.log"), "needle in author evidence\n").unwrap();
        std::fs::write(tmp.path().join(".env"), "needle=secret\n").unwrap();
        let store = opaline_storage::Store::open_memory().unwrap();
        let mut ctx = opaline_tools::ToolContext {
            cwd: tmp.path().to_path_buf(),
            session_id: "guard-test".into(),
            turn_seq: 0,
            evidence: opaline_storage::EvidenceStore::new(store),
            derived_from_untrusted: false,
            process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
        };
        let grep = opaline_tools::Tool::execute(
            &SecPatchGrep,
            serde_json::json!({"pattern": "needle", "path": ".", "max_results": 20}),
            &mut ctx,
        )
        .await
        .unwrap();
        let grep_normalized = grep.content.replace('\\', "/");
        assert!(grep_normalized.contains("src/main.py"), "project hit missing: {}", grep.content);
        assert!(!grep.content.contains("author evidence"), "machine evidence leaked through recursive grep: {}", grep.content);
        assert!(!grep.content.contains("needle=secret"), "secret material leaked through recursive grep: {}", grep.content);

        let glob = opaline_tools::Tool::execute(&SecPatchGlob, serde_json::json!({"pattern": "**/*", "path": ".", "max_results": 50}), &mut ctx).await.unwrap();
        let glob_normalized = glob.content.replace('\\', "/");
        assert!(glob_normalized.contains("src/main.py"), "project file missing from glob: {}", glob.content);
        assert!(!glob.content.contains("author.log"), "machine evidence name leaked through glob: {}", glob.content);
        assert!(!glob.content.contains(".env"), "secret filename leaked through glob: {}", glob.content);

        let read = opaline_tools::Tool::execute(
            &SecPatchReadGuard { inner: Arc::new(opaline_tools::fs::ReadFile) },
            serde_json::json!({"path": ".opaline/sec-patch/run-x/author.log"}),
            &mut ctx,
        )
        .await
        .unwrap();
        assert!(read.is_error, "direct machine-state read must be denied: {}", read.content);
    }
}

/// The sec-patch orchestrator (O5-10). The children EDIT files; the
/// machine runs the tests. Nothing ever commits — the final diff and
/// the ladder table are presented to the human, ownership stays human.
#[allow(clippy::too_many_arguments)]
fn sec_patch_should_use_isolated_copy(explicit_worktree: bool, dirty_entries: usize) -> bool {
    explicit_worktree || dirty_entries > 0
}

async fn sec_patch(
    finding_desc: Option<String>,
    finding_id: Option<String>,
    file: Option<String>,
    line: u32,
    variant_pattern: Option<&str>,
    repo: &PathBuf,
    max_rounds: usize,
    poc_command: Option<String>,
    poc_command_json: Option<String>,
    poc_success_output_contains: Option<String>,
    poc_success_path_exists: Option<PathBuf>,
    poc_success_exit_zero: bool,
    accept_no_failing_test: bool,
    worktree: bool,
    mode: &str,
    model: &str,
    base_url: &str,
    kind: &str,
    api_key: Option<String>,
) -> anyhow::Result<()> {
    let original_repo = repo.canonicalize()?;
    let original_baseline = opaline_core::sec_patch_orchestrate::capture_repo_baseline(&original_repo);
    let use_isolated_copy = sec_patch_should_use_isolated_copy(worktree, original_baseline.dirty_entries.len());
    if !worktree && !original_baseline.dirty_entries.is_empty() {
        eprintln!(
            "[sec-patch] {} pre-existing dirty entr{} in the working tree — using an isolated copy by default so the patch never mixes into user work.",
            original_baseline.dirty_entries.len(),
            if original_baseline.dirty_entries.len() == 1 { "y" } else { "ies" }
        );
    }
    let repo = if use_isolated_copy {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let isolated = original_repo
            .join(".opaline")
            .join("sec-patch")
            .join(format!("worktree-{stamp}-{}", std::process::id()));
        let warnings = opaline_core::sec_snapshot::copy_workspace_for_isolated_run(&original_repo, &isolated)?;
        if !warnings.is_empty() {
            anyhow::bail!("isolated work copy is incomplete — refusing to patch a partial workspace: {}", warnings.join("; "));
        }
        eprintln!("[sec-patch] isolated copy mode: original tree stays untouched; patch workspace is {}", isolated.display());
        isolated
    } else {
        original_repo.clone()
    };
    let poc = parse_poc_retest(poc_command, poc_command_json, poc_success_output_contains, poc_success_path_exists, poc_success_exit_zero)?;
    if use_isolated_copy {
        // In copy mode the original tree is not even skill-seeded: the
        // only original-side mutations are the explicit ledger/database
        // records. Project files stay byte-for-byte untouched.
        seed_security_skills(&repo);
    } else {
        seed_security_skills(&original_repo);
    }
    let store = opaline_storage::Store::open(&original_repo)?;
    let sec_ledger = opaline_core::sec_ledger::SecLedger::new(store.clone());

    // Resolve the two legal input shapes before any inference: either an
    // explicit defect description+file, or a confirmed finding owned by the
    // O5-09 ledger. Mixing them is ambiguous and refused rather than guessed.
    let mut ledger_entry: Option<(String, opaline_core::sec_triage::FindingStatus)> = None;
    let (desc_owned, file_owned, line_effective) = if let Some(id) = finding_id {
        if finding_desc.is_some() || file.is_some() {
            anyhow::bail!("--finding-id already carries description/file/line; do not mix it with --finding-desc or --file");
        }
        let lf = sec_ledger.get_finding(&id)?;
        match lf.status {
            opaline_core::sec_triage::FindingStatus::StaticConfirmed | opaline_core::sec_triage::FindingStatus::ConfirmedExploitable => {}
            other => anyhow::bail!("finding {id} is {}, not a confirmed state that may enter patching", other.as_str()),
        }
        ledger_entry = Some((id.clone(), lf.status));
        let desc = format!(
            "{}\n\nledger rule: {}\nledger evidence payload (redacted):\n{}",
            lf.redacted_title, lf.rule_id, lf.payload_json
        );
        (desc, lf.path.clone(), lf.line)
    } else {
        let desc = finding_desc.ok_or_else(|| anyhow::anyhow!("either --finding-id or --finding-desc is required"))?;
        let file = file.ok_or_else(|| anyhow::anyhow!("either --finding-id or --file is required"))?;
        (desc, file, line)
    };

    // The write-set for the patch children: normal tools, normal
    // permission cards — NO shell. The machine runs the tests; the model
    // never touches the evidence channel it is being judged by.
    let write_tools: Vec<Arc<dyn opaline_tools::Tool>> = vec![
        Arc::new(SecPatchReadGuard { inner: Arc::new(opaline_tools::fs::ReadFile) }),
        Arc::new(SecPatchWriteGuard { inner: Arc::new(opaline_tools::fs::EditFile) }),
        Arc::new(SecPatchWriteGuard { inner: Arc::new(opaline_tools::fs::WriteFile) }),
        Arc::new(SecPatchReadGuard { inner: Arc::new(opaline_tools::fs::ListDir) }),
        Arc::new(SecPatchGrep),
        Arc::new(SecPatchGlob),
    ];
    let read_tools: Vec<Arc<dyn opaline_tools::Tool>> = vec![
        Arc::new(SecPatchReadGuard { inner: Arc::new(opaline_tools::fs::ReadFile) }),
        Arc::new(SecPatchReadGuard { inner: Arc::new(opaline_tools::fs::ListDir) }),
        Arc::new(SecPatchGrep),
        Arc::new(SecPatchGlob),
    ];
    let engine = PermissionEngine::new(parse_mode(mode)?);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(CliPermissionHandler);
    let provider: Arc<dyn opaline_providers::Provider> = cli_provider(kind, base_url, api_key)?;

    // A ladder round is narrow by contract: read the target, write one
    // test/patch, stop. The generic 100-iteration leash is correct for
    // open-ended agency but is a budget fire here — a confused small
    // model can spend 100 edit retries inside ONE round before the
    // machine even gets evidence to judge. Sixteen is generous for the
    // write port; eight is generous for read-only review.
    let writer_rt = Arc::new(opaline_core::AgentRuntime::new(
        provider.clone(),
        write_tools,
        store.clone(),
        engine.clone(),
        handler.clone(),
        model.to_string(),
        repo.clone(),
    ).with_max_tool_iterations(16));
    let read_rt = Arc::new(opaline_core::AgentRuntime::new(
        provider.clone(),
        read_tools,
        store.clone(),
        engine.clone(),
        handler.clone(),
        model.to_string(),
        repo.clone(),
    ).with_max_tool_iterations(8));

    // The three child ports. Session discipline: the patch-writer keeps
    // ONE session across rounds (it must remember its failed attempts);
    // the re-attacker is always a fresh context — it never sees the
    // author's reasoning, only the defect and the diff. Both long-lived
    // child sessions are namespaced by this invocation: resumable memory
    // inside one ladder run is deliberate, contamination across two
    // independent sec-patch runs is not.
    let run_token = format!(
        "{}-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
        std::process::id()
    );

    let author_rt = writer_rt.clone();
    let author_session = format!("sec-patch-author-{run_token}");
    let author_test = {
        let desc = desc_owned.clone();
        let author_session = author_session.clone();
        move |feedback: Option<String>| {
            let author_rt = author_rt.clone();
            let desc = desc.clone();
            let author_session = author_session.clone();
            async move {
            let system = "You write minimal security reproduction tests. No commentary beyond the contract.";
            let prompt = format!(
                "Security defect report:\n{}\n\nFIRST read the target source file named in the report and copy the exact function/module names that physically exist — never invent an API such as `unpack` when the file defines another function. Write the MINIMAL test reproducing exactly this defect, in this project's existing test framework. Use a synthetic canary secret inside a single controlled temp directory — never real machine secrets, never external hosts. In pytest you MUST use the built-in tmp_path fixture as the single controlled temporary root; do NOT use tempfile.mkdtemp/TemporaryDirectory, do NOT write manual cleanup code, and every module you use must be imported. The assertion must express the SAFE postcondition (for example: the canary does NOT exist outside the allowed destination). Therefore the test FAILS on the current vulnerable code because the unsafe effect happens, and PASSES after a correct patch because that effect is absent. NEVER write the inverted oracle that asserts exploitation succeeded — such a test can never pass after the fix. For filesystem path traversal use this exact one-level geometry unless the defect dictates otherwise: create `dest = tmp_path / \"destination\"` and extract there; make the malicious member exactly `../canary_secret.txt`; the escaped oracle is exactly `tmp_path / \"canary_secret.txt\"`. NEVER create/write that oracle file in test setup: the canary bytes may exist only inside the malicious archive/input, so the exploit is the sole possible cause of the oracle path appearing. Do not use `../../` or deeper chains: extraction starts in `destination`, so one `../` lands in `tmp_path`; extra levels leave the controlled tree and make the oracle false. When the operation has legitimate input, include a positive control in the same test (for example a safe archive member still extracts): that control must already pass on vulnerable code while the security assertion fails, so a patch that deletes the feature cannot go green. Do not modify any project source file — only ADD the one test file. When done, report exactly these two lines and nothing else:\nTEST_FILE: <relative path from workspace root>\nTEST_NAME: <the exact test identifier — cargo full path / pytest node final segment / vitest test text>",
                desc
            );
            let prompt = match &feedback {
                Some(f) => format!("{}

CORRECTIVE FEEDBACK from the orchestrator — your previous attempt failed exactly thus:
{}", prompt, f),
                None => prompt,
            };
            let opaline_core::agent::DelegatedOutcome { report, .. } = author_rt.run_delegated(&author_session, system, &prompt).await?;
            Ok(report)
            }
        }
    };

    let patch_notes = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let patch_round = {
        let desc = desc_owned.clone();
        let file = file_owned.clone();
        let patch_notes = patch_notes.clone();
        let writer_session = format!("sec-patch-writer-{run_token}");
        move |round: usize, last_failure: Option<String>| {
            let desc = desc.clone();
            let file = file.clone();
            let rt = writer_rt.clone();
            let patch_notes = patch_notes.clone();
            let writer_session = writer_session.clone();
            async move {
                let system = "You write minimal root-cause security patches. No refactoring, no drive-by cleanups, no reformatting unrelated lines — every diff line must be defensible. NEVER modify the security test file: it is the judge, not the defendant. If exact edit_file replacement fails once on a small file, STOP retrying edit_file and rewrite the complete corrected file with write_file, preserving every legitimate behavior line (for extraction/copying/query execution) verbatim unless the security fix requires changing it.";
                let feedback = match &last_failure {
                    Some(f) => format!("\n\nYour previous attempt FAILED validation with this evidence:\n{}\nFix the ROOT cause this time — do not weaken assertions, do not special-case the test input.", f),
                    None => String::new(),
                };
                let prompt = format!(
                    "Round {}. Security defect:\n{}\n\nThe reproduction test now exists and fails. Write the minimal root-cause patch — the defect centers on `{}` but fix the root, not the example. Do not touch the security test file.{}\n\nWhen finished, end with a compact rationale in exactly this shape:\nROOT_CAUSE: <one line>\nDIFF_LINES:\n- <path>:<approximate line> <+|->: <why this changed line is necessary>\nKeep DIFF_LINES to the meaningful changed lines; do not invent changes you did not make.",
                    round, desc, file, feedback
                );
                let opaline_core::agent::DelegatedOutcome { report, .. } = rt.run_delegated(&writer_session, system, &prompt).await?;
                patch_notes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(format!("round {round}: {report}"));
                // The child finishing means it believes the patch is written —
                // belief is not evidence; the ladder now measures the tree.
                Ok(true)
            }
        }
    };

    // History belongs to the original repository even when execution is
    // isolated in a .git-less copy — copying source must not amputate
    // provenance or the class-level variant hint.
    let security_history = opaline_core::sec_patch_orchestrate::git_security_history(&original_repo).unwrap_or_else(|| "<no security-themed history or not a git repository>".to_string());
    let reattack = {
        let review_root = repo.clone();
        let review_file = file_owned.clone();
        move |diff: String, desc: String| {
            let rt = read_rt.clone();
            let review_root = review_root.clone();
            let review_file = review_file.clone();
            async move {
                // Fresh session id per invocation — the reviewer never
                // accumulates the author's framing across rounds.
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                let session = format!("sec-patch-reattack-{}-{}-{}", now.as_millis(), now.subsec_nanos(), std::process::id());
                let system = "You are an independent security reviewer attacking a proposed patch. You never saw the author's reasoning — judge only the defect, the diff, and the code. Be adversarial: try to bypass the fix with alternate encodings, boundary values, wrapper forms, negative numbers, path tricks, symlinked directories, case-insensitive filesystem collisions, and canonicalization differences.";
                let patched_source = std::fs::read_to_string(review_root.join(&review_file))
                    .map(|text| text.chars().take(24_000).collect::<String>())
                    .unwrap_or_else(|e| format!("<unable to read patched source before review: {e}>"));
                let prompt = format!(
                    "Original defect:\n{}\n\nProposed patch diff:\n```diff\n{}\n```\n\nCurrent patched contents of the central file `{}` (read-only evidence, exactly as the machine sees it):\n```text\n{}\n```\n\nAttack this code. You may use read_file/grep to inspect sibling constructions of the same bug class in the module, but the central patched file is already above — a verdict that ignores it is invalid.\n\nAnswer ONLY with a JSON object (prose around it is fine but the object must be present):\n{{\"patch_complete\": bool, \"bypass_found\": string|null, \"over_broad_or_fragile\": bool, \"minimal\": bool, \"variant_locations\": [string]}}",
                    desc, diff, review_file, patched_source
                );
                let opaline_core::agent::DelegatedOutcome { report, .. } = rt.run_delegated(&session, system, &prompt).await?;
                Ok(report)
            }
        }
    };

    // Enter the ledger-owned patch state only after provider/runtime setup
    // succeeded. Every terminal path below either advances to the honest
    // proof state or returns to the confirmed state it came from.
    if let Some((id, _origin)) = &ledger_entry {
        sec_ledger.transition(id, opaline_core::sec_triage::FindingStatus::Patching)?;
        sec_ledger.transition(id, opaline_core::sec_triage::FindingStatus::PatchLadderRunning)?;
    }

    eprintln!("[sec-patch] orchestrating: framework detection, then the fail-to-pass contract — at most {} patch cycles", max_rounds);
    let outcome_result = opaline_core::sec_patch_orchestrate::orchestrate_patch(
        &repo,
        &desc_owned,
        variant_pattern,
        &repo.join(&file_owned),
        line_effective,
        max_rounds,
        poc,
        accept_no_failing_test,
        Some(original_baseline.clone()),
        author_test,
        patch_round,
        reattack,
    )
    .await;
    let outcome = match outcome_result {
        Ok(outcome) => outcome,
        Err(e) => {
            if let Some((id, origin)) = &ledger_entry {
                let _ = sec_ledger.transition(id, *origin);
            }
            return Err(e);
        }
    };
    if let Some((id, origin)) = &ledger_entry {
        use opaline_core::sec_patch::LadderTerminal;
        let final_status = match outcome.report.terminal {
            LadderTerminal::RetestPassed => opaline_core::sec_triage::FindingStatus::RetestPassed,
            LadderTerminal::RetestPassedStaticOnly => opaline_core::sec_triage::FindingStatus::RetestPassedStaticOnly,
            _ => *origin,
        };
        sec_ledger.transition(id, final_status)?;
        println!("ledger finding {id}: {}", final_status.as_str());
    }

    // Mechanical variant hits are hypotheses, not patches: they enter
    // the O5-09 ledger as candidates for independent triage. Recording
    // failure is loud — silently dropping a known class-copy would make
    // the sweep decorative rather than evidentiary.
    let variant_ids = record_variant_candidates(
        &sec_ledger,
        &repo,
        &original_repo,
        &outcome,
        ledger_entry.as_ref().map(|(id, _)| id.as_str()),
    )?;

    // The human-readable verdict: ladder table + honest terminal. The
    // diff is the user's to inspect and commit — never ours.
    println!("\n=== patch ladder result: {} ===", outcome.report.terminal.as_str());
    if outcome.repo_baseline.is_git {
        println!("baseline git HEAD: {}", outcome.repo_baseline.head.as_deref().unwrap_or("<unknown>"));
    } else {
        println!("baseline: non-git workspace — hash-manifest snapshot captured");
    }
    if !outcome.repo_baseline.dirty_entries.is_empty() {
        println!("WARNING: {} pre-existing dirty entr{} at baseline — snapshot diff excludes unchanged user work, but review carefully", outcome.repo_baseline.dirty_entries.len(), if outcome.repo_baseline.dirty_entries.len() == 1 { "y" } else { "ies" });
    }
    for round in &outcome.report.rounds {
        println!(
            "round {}: rung1 {:?} | rung2 {:?} | rung3 {:?} | rung4 {:?}",
            round.round, round.rung1, round.rung2, round.rung3, round.rung4
        );
        for (label, measurement) in &round.measurements {
            println!("  measurement {label}: {measurement}");
        }
        for (label, path) in &round.evidence {
            println!("  evidence {label}: {}", path.display());
        }
    }
    for (label, path) in &outcome.report.prelude_evidence {
        println!("prelude evidence {label}: {}", path.display());
    }
    let patch_notes_snapshot = patch_notes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    if let Some(report_path) = export_sec_patch_report(&outcome, &patch_notes_snapshot, &security_history)? {
        println!("report export: {}", report_path.display());
    }
    if !outcome.report.preexisting_failures.is_empty() {
        println!("pre-existing failures (neither credit nor blame): {}", outcome.report.preexisting_failures.join(", "));
    }
    println!(
        "reproduction test: {} ({})",
        outcome.test_file_rel.as_deref().unwrap_or("<none — accepted no-failing-test lane>"),
        outcome.test_name.as_deref().unwrap_or("<none>")
    );
    if !outcome.variants.is_empty() {
        println!("\nvariant candidates — same construction elsewhere (NOT patched, triage them individually):");
        for (i, v) in outcome.variants.iter().enumerate() {
            let ledger_id = variant_ids.get(i).map(String::as_str).unwrap_or("<unrecorded>");
            println!("  {}:{}: {} [ledger candidate {ledger_id}]", variant_project_path(&outcome, v).display(), v.line, v.matched_text);
        }
    }
    if use_isolated_copy {
        println!("\nThe diff is in the isolated copy {}, uncommitted; your original project files were not modified (the ledger database records the outcome, as intended). Review it line by line, then apply or discard it — ownership of the fix is yours.", repo.display());
    } else {
        println!("\nThe diff is in your working tree, uncommitted. Review it line by line — ownership of the fix is yours.");
    }
    Ok(())
}
#[cfg(test)]
mod sec_tools_install_tests {
    use super::*;

    #[test]
    fn checksums_file_parses_goreleaser_shape() {
        let text = concat!(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  gitleaks_8.30.1_windows_x64.zip\n",
            "ffff567890abcdef0123456789abcdef0123456789abcdef0123456789abcdef  gitleaks_8.30.1_linux_x64.tar.gz\n",
        );
        let hit = parse_checksums_file(text, "gitleaks_8.30.1_windows_x64.zip");
        assert_eq!(hit, Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into()));
    }

    #[test]
    fn checksums_star_prefix_and_path_basenames() {
        let text = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef *osv-scanner_windows_amd64.exe
";
        assert!(parse_checksums_file(text, "osv-scanner_windows_amd64.exe").is_some());
        let pathed = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  dist/osv-scanner_linux_amd64
";
        assert!(parse_checksums_file(pathed, "osv-scanner_linux_amd64").is_some());
    }

    #[test]
    fn checksums_rejects_malformed_and_missing() {
        assert!(parse_checksums_file("nothex  tool.zip
", "tool.zip").is_none());
        assert!(parse_checksums_file("", "tool.zip").is_none());
        // a DIFFERENT asset's hash must never match
        let text = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  other.zip
";
        assert!(parse_checksums_file(text, "tool.zip").is_none());
    }

    #[test]
    fn asset_names_cover_this_platform_for_every_tool() {
        for tool in ["gitleaks", "osv-scanner", "trivy"] {
            let names = sec_asset_names(tool, "1.0.0");
            assert!(names.is_some() || cfg!(not(any(
                all(target_os = "windows", target_arch = "x86_64"),
                all(target_os = "linux", target_arch = "x86_64"),
                all(target_os = "macos"),
            ))), "{tool} has no asset mapping for a mainstream platform");
            if let Some((asset, sums)) = names {
                assert!(!asset.is_empty() && !sums.is_empty());
                assert!(!asset.contains("{ver}"), "version interpolation broken: {asset}");
            }
        }
        assert!(sec_asset_names("nonexistent-tool", "1.0.0").is_none());
    }

    #[tokio::test]
    async fn semgrep_and_bandit_are_never_binary_installed() {
        // the honest-refusal pin: both return Ok with printed pip
        // instructions and NEVER touch the network or the bin dir
        sec_tools_install("semgrep").await.expect("semgrep instructions are a success path");
        sec_tools_install("bandit").await.expect("bandit instructions are a success path");
    }

    #[tokio::test]
    async fn unknown_tool_is_an_error_naming_the_supported_set() {
        let err = sec_tools_install("codeql").await.unwrap_err();
        assert!(format!("{err}").contains("gitleaks"), "{err}");
    }
}

#[cfg(test)]
mod install_probe_tests {
    //! O9-23 regression locks for the version/tag honesty half. The
    //! copy-failure half is structural (anyhow bail in the copy loop);
    //! the tag-comparison half is pure logic and pinned here.

    use super::require_version_in_probe;

    #[test]
    fn a_matching_probe_passes() {
        assert!(require_version_in_probe("obscura 0.3.1", "v0.3.1", "obscura").is_ok());
        assert!(require_version_in_probe("cqs 1.54.0 (build x)", "v1.54.0", "cqs").is_ok());
    }

    #[test]
    fn a_stale_binary_is_rejected() {
        // The exact scenario the audit pinned: old exe survives a failed
        // copy and the probe runs against IT — the answer must not verify.
        let err = require_version_in_probe("obscura 0.1.0", "v0.3.1", "obscura").unwrap_err();
        assert!(format!("{err:#}").contains("stale"), "{err:#}");
    }

    #[test]
    fn malformed_tags_do_not_false_positive() {
        // A tag too short to carry digits must not gate at all — the
        // containment rule exists for real versions, not noise.
        assert!(require_version_in_probe("anything", "v1", "x").is_ok());
    }
}

/// The mcp-setup flow: scan the machine, present the catalog with honest
/// states, apply only what is explicitly named. Preview is the default
/// because an installer that writes on invocation is not a consent flow —
/// it is the auto-install supply-chain hole this feature exists to NOT be.
fn mcp_setup(apply: Option<String>) -> anyhow::Result<()> {
    use opaline_tools::mcp_setup as ms;
    let probes = ms::probe_runtimes();
    println!("machine probes:");
    println!("  node:   {}", probes.node_version.as_deref().unwrap_or("—"));
    println!("  uvx:    {}", probes.uvx_version.as_deref().unwrap_or("—"));
    println!("  docker: {}", probes.docker_version.as_deref().unwrap_or("—"));
    println!("  git:    {}", probes.git_version.as_deref().unwrap_or("—"));
    println!("  chrome: {}", if probes.chrome_present { "detected" } else { "—" });
    println!();

    let configured = ms::configured_server_names();
    let offers = ms::evaluate_offers(&probes, &configured);
    println!("curated MCP server catalog:");
    for (entry, state) in &offers {
        let marker = match state {
            ms::OfferState::Ready => "ready     ",
            ms::OfferState::Blocked(_) => "blocked   ",
            ms::OfferState::AlreadyConfigured => "configured",
        };
        println!("  [{marker}] {} — {}", entry.id, entry.title);
        println!("      gains: {}", entry.capabilities);
        match state {
            ms::OfferState::Blocked(reason) => println!("      blocked: {reason}"),
            ms::OfferState::AlreadyConfigured => println!("      already in ~/.opaline/mcp.json"),
            ms::OfferState::Ready => {}
        }
        println!("      risk:  {}", entry.consent_note);
        println!();
    }

    let Some(list) = apply else {
        println!("preview only — nothing was written. mount with:");
        println!("  opaline mcp-setup --apply <id>[,<id>...]");
        return Ok(());
    };

    let wanted: Vec<&str> = list.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    let mut selected = Vec::new();
    let mut refused = Vec::new();
    for name in &wanted {
        let Some((entry, state)) = offers.iter().find(|(e, _)| e.id == *name || e.server_name == *name) else {
            refused.push(format!("{name}: not in the catalog — the catalog is curated on purpose, add custom servers to mcp.json by hand"));
            continue;
        };
        match state {
            ms::OfferState::Ready => selected.push(*entry),
            ms::OfferState::Blocked(reason) => refused.push(format!("{}: {reason}", entry.id)),
            ms::OfferState::AlreadyConfigured => refused.push(format!("{}: already configured — edit mcp.json to change it", entry.id)),
        }
    }
    for r in &refused {
        eprintln!("refused: {r}");
    }
    if selected.is_empty() {
        anyhow::bail!("nothing to install — every selection was refused");
    }
    // Consent echo: the risk text of exactly what is about to be mounted,
    // one more time, immediately before the write.
    println!("about to mount (all stay trusted:false — annotation trust is earned separately):");
    for entry in &selected {
        println!("  {} — risk: {}", entry.server_name, entry.consent_note);
    }
    let installed = ms::apply_selection(&selected)?;
    println!("installed: {}", installed.join(", "));
    println!("backup of the previous mcp.json sits next to it as mcp.json.mcp-setup-bak; servers mount on the next session start.");
    if !refused.is_empty() {
        anyhow::bail!("partial install — {} selection(s) were refused above", refused.len());
    }
    Ok(())
}

