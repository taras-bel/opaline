//! `process_inspect` (O8-09) — read-only diagnosis of processes, ports
//! and file locks. Two honest backends: `witr` (Apache-2.0 external CLI,
//! machine-readable JSON) for port/pid/name, and the Win32 Restart
//! Manager for "who holds this file" on Windows. Never a regex over
//! localized netstat/tasklist output — table headers are not a contract.
//!
//! The JSON shapes below are copied field-for-field from the Go structs
//! in `research/pranshuparmar__witr/pkg/model/` — PascalCase keys, since
//! Go's encoding/json uses the field names verbatim where no tag says
//! otherwise. Every struct is `#[serde(default)]` with unknown fields
//! tolerated: a newer witr must never break the tool.

use serde::Deserialize;

/// One process as witr reports it — a subset of `pkg/model/process.go`.
/// Everything optional: the fields we render are the ones witr fills on
/// every platform, but absence must never panic the parse.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WitrProcess {
    #[serde(rename = "PID")]
    pub pid: i64,
    #[serde(rename = "PPID")]
    pub ppid: i64,
    #[serde(rename = "Command")]
    pub command: String,
    #[serde(rename = "Cmdline")]
    pub cmdline: String,
    #[serde(rename = "Exe")]
    pub exe: String,
    #[serde(rename = "StartedAt")]
    pub started_at: String,
    #[serde(rename = "User")]
    pub user: String,
    #[serde(rename = "Health")]
    pub health: String,
    #[serde(rename = "Service")]
    pub service: String,
    #[serde(rename = "Container")]
    pub container: String,
    #[serde(rename = "ParentExited")]
    pub parent_exited: bool,
    #[serde(rename = "Sockets")]
    pub sockets: Vec<WitrSocket>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WitrSocket {
    #[serde(rename = "Port")]
    pub port: i64,
    #[serde(rename = "Address")]
    pub address: String,
    #[serde(rename = "State")]
    pub state: String,
    #[serde(rename = "Protocol")]
    pub protocol: String,
}

/// `pkg/model/target.go` — what the query was answering.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WitrTarget {
    #[serde(rename = "Type")]
    pub kind: String,
    #[serde(rename = "Value")]
    pub value: String,
}

/// `pkg/model/source.go` — what started the process, when traceable.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WitrSource {
    #[serde(rename = "Type")]
    pub kind: String,
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Description")]
    pub description: String,
}

/// `pkg/model/result.go` — the single-target lookup answer.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WitrResult {
    #[serde(rename = "Target")]
    pub target: WitrTarget,
    #[serde(rename = "Process")]
    pub process: WitrProcess,
    #[serde(rename = "Ancestry")]
    pub ancestry: Vec<WitrProcess>,
    #[serde(rename = "Source")]
    pub source: WitrSource,
    #[serde(rename = "Warnings")]
    pub warnings: Vec<String>,
    #[serde(rename = "Error")]
    pub error: String,
}

/// `pkg/model/snapshot.go` — the `witr all` answer: every match at once.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WitrSnapshot {
    #[serde(rename = "Total")]
    pub total: i64,
    // v0.5.x serializes this as `Results`; v0.6.0 renamed the key to
    // `Processes`. Both spellings are accepted — a witr upgrade must
    // never silently empty the answer, which is exactly what an
    // unrecognized rename does to a strict parser.
    #[serde(rename = "Results", alias = "Processes")]
    pub results: Vec<WitrResult>,
    #[serde(rename = "Errors")]
    pub errors: Vec<WitrSnapshotError>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WitrSnapshotError {
    #[serde(rename = "Error")]
    pub error: String,
}

/// What one witr invocation honestly means — the official exit-code
/// table from witr's README, encoded so no call site can reinterpret it:
/// 0 found, 1 found-with-warnings (NOT a failure — the gitleaks lesson,
/// inverted: here 1 carries no verdict either way), 2 not found, 3
/// permission denied, 4 ambiguous, 5 internal error, 6 found but the
/// source could not be traced.
#[derive(Debug, Clone, PartialEq)]
pub enum WitrOutcome {
    /// Exit 0/1 — processes parsed; warnings ride along visibly.
    Found {
        results: Vec<WitrResult>,
        warnings: Vec<String>,
    },
    /// Exit 2 — nothing matched. A normal diagnostic answer, never an
    /// error: the model must not fall back to netstat over this.
    NotFound,
    /// Exit 3 — the OS refused inspection (other user/admin process).
    PermissionDenied,
    /// Exit 4 — the name is ambiguous; the answer is to re-run wider.
    Ambiguous,
    /// Exit 5 or unparseable stdout — tool-level failure.
    Failed(String),
    /// Exit 6 — process found, its origin untraced. Partial truth,
    /// honestly labelled — never collapsed into a generic failure.
    FoundSourceUntraced { results: Vec<WitrResult> },
}

/// Interpret one finished witr invocation strictly by the exit table.
/// stdout is expected to carry JSON on every path (even failures carry
/// `{Target, Error}`); stderr is only evidence for exit 5, truncated.
pub fn interpret_witr_exit(code: i32, stdout: &str, stderr: &str) -> WitrOutcome {
    let trimmed = stdout.trim();
    // Failure-shape detection first: `{Target, Error}` with an Error
    // string is how witr answers a failed lookup in JSON mode.
    let parsed: Option<WitrResult> = serde_json::from_str(trimmed).ok();
    let error_field = parsed.as_ref().map(|r| r.error.clone()).unwrap_or_default();

    match code {
        0 | 1 => {
            let warnings = if code == 1 {
                parsed
                    .as_ref()
                    .map(|r| r.warnings.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if let Some(result) = parsed {
                if result.process.pid != 0 || !result.ancestry.is_empty() {
                    return WitrOutcome::Found {
                        results: vec![result],
                        warnings,
                    };
                }
            }
            // A snapshot-shaped answer (witr all) parses separately.
            if let Ok(snapshot) = serde_json::from_str::<WitrSnapshot>(trimmed) {
                if !snapshot.results.is_empty() {
                    return WitrOutcome::Found {
                        results: snapshot.results,
                        warnings,
                    };
                }
            }
            WitrOutcome::Failed(format!(
                "exit {code} but stdout carried no process — witr answered with a shape this build cannot read"
            ))
        }
        2 => WitrOutcome::NotFound,
        3 => WitrOutcome::PermissionDenied,
        4 => WitrOutcome::Ambiguous,
        6 => {
            if let Some(result) = parsed {
                return WitrOutcome::FoundSourceUntraced {
                    results: vec![result],
                };
            }
            if let Ok(snapshot) = serde_json::from_str::<WitrSnapshot>(trimmed) {
                if !snapshot.results.is_empty() {
                    return WitrOutcome::FoundSourceUntraced {
                        results: snapshot.results,
                    };
                }
            }
            WitrOutcome::Failed("exit 6 but stdout carried no process".into())
        }
        _ => {
            let detail = if !error_field.is_empty() {
                error_field
            } else {
                let clean: String = stderr.trim().chars().take(300).collect();
                if clean.is_empty() {
                    format!("witr exited {code} with no output")
                } else {
                    clean
                }
            };
            WitrOutcome::Failed(detail)
        }
    }
}

/// Redact secret-bearing command line values before the model ever sees
/// them — a process list is exactly where deployed systems leak their
/// keys (`node server.js --api-key=sk-live-...`). Single-pass scanner
/// over the RAW text: everything outside a secret value survives
/// byte-identical, quotes included — a tokenize-and-rejoin pass would
/// mangle whitespace and, worse, split a quoted `"my pass"` back into
/// two half-leaked words. Flag set and `<redacted>` literal per spec;
/// boundary rules protect `--tokenize` and friends from collateral.
pub fn redact_cmdline(cmdline: &str) -> String {
    const FLAGS: &[&str] = &[
        "--password", "--token", "--api-key", "--api_key", "--secret", "--auth", "--key", "-k",
    ];
    const ENV_KEYS: &[&str] = &["PASSWORD", "TOKEN", "API_KEY", "APIKEY", "SECRET", "AUTH", "KEY"];

    let bytes = cmdline.as_bytes();
    let mut out = String::with_capacity(cmdline.len());
    let mut i = 0;
    while i < cmdline.len() {
        // Try env-style KEY=value at a token boundary first.
        let at_boundary = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if at_boundary {
            let mut matched = false;
            for key in ENV_KEYS {
                let pat = format!("{key}=");
                if cmdline[i..].starts_with(&pat) {
                    let vstart = i + pat.len();
                    let vend = value_span_end(cmdline, vstart);
                    if vend > vstart {
                        out.push_str(&pat);
                        out.push_str("<redacted>");
                        i = vend;
                        matched = true;
                        break;
                    }
                }
            }
            if matched {
                continue;
            }
        }
        // Try secret flags at a token boundary.
        let mut flag_hit: Option<&str> = None;
        if at_boundary {
            for flag in FLAGS {
                if cmdline[i..].starts_with(flag) {
                    let after = &cmdline[i + flag.len()..];
                    if after.is_empty()
                        || after.starts_with('=')
                        || after.starts_with(char::is_whitespace)
                    {
                        flag_hit = Some(flag);
                        break;
                    }
                }
            }
        }
        let Some(flag) = flag_hit else {
            // Copy one char verbatim — multi-byte safe by slicing at the
            // char boundary.
            let ch_len = cmdline[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            out.push_str(&cmdline[i..i + ch_len]);
            i += ch_len;
            continue;
        };
        out.push_str(flag);
        i += flag.len();
        let after = &cmdline[i..];
        if let Some(eq) = after.strip_prefix('=') {
            // --flag=value — value ends at unquoted whitespace.
            out.push('=');
            let vstart = i + 1;
            let vend = value_span_end(cmdline, vstart);
            out.push_str("<redacted>");
            i = vend;
            let _ = eq;
        } else if after.starts_with(char::is_whitespace) {
            // --flag value — copy the gap, redact the whole value token
            // INCLUDING its quotes when quoted (a quoted "my pass" is one
            // value, not two half-leaked words).
            let ws_end = i + (after.len() - after.trim_start().len());
            out.push_str(&cmdline[i..ws_end]);
            let vend = value_span_end(cmdline, ws_end);
            if vend > ws_end {
                out.push_str("<redacted>");
                i = vend;
            } else {
                i = ws_end;
            }
        }
        // Bare flag at end of string — nothing follows, nothing to redact.
    }
    out
}

/// End index of a value starting at `start`: a quote-opened value runs
/// to its closing quote, a bare one to the next whitespace. Never past
/// the end of the string; an unterminated quote consumes the rest —
/// redacting MORE rather than less is the safe direction.
fn value_span_end(cmdline: &str, start: usize) -> usize {
    let rest = &cmdline[start..];
    if rest.is_empty() {
        return start;
    }
    let first = rest.chars().next().unwrap();
    if first == '"' || first == '\'' {
        let after_quote = &rest[first.len_utf8()..];
        return match after_quote.find(first) {
            Some(pos) => start + first.len_utf8() + pos + first.len_utf8(),
            None => cmdline.len(),
        };
    }
    match rest.find(char::is_whitespace) {
        Some(pos) => start + pos,
        None => cmdline.len(),
    }
}
// ---------------------------------------------------------------------------
// Slice 2 — the witr execution harness: resolution, exact argv, and a
// timeout that is real enforcement rather than a polite request.
// ---------------------------------------------------------------------------

use std::path::{Path, PathBuf};

/// The query shapes witr answers. `file` is deliberately absent — the
/// Restart Manager path never involves witr at all.
#[derive(Debug, Clone, PartialEq)]
pub enum InspectQuery {
    Port(u32),
    Pid(u32),
    Name(String),
}

/// Resolution order per spec: OPALINE_WITR env (existing file only),
/// PATH, the managed install dir. First hit wins; absence is data for
/// the honest install error, never a silent skip.
pub fn resolve_witr() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("OPALINE_WITR") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let name = "witr";
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for candidate in exe_candidates(&dir, name) {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    if let Some(dir) = crate::sec_exec::managed_bin_dir() {
        for candidate in exe_candidates(&dir, name) {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn exe_candidates(dir: &Path, name: &str) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        vec![dir.join(format!("{name}.exe")), dir.join(name.to_string())]
    }
    #[cfg(not(windows))]
    {
        vec![dir.join(name.to_string())]
    }
}

/// Exact argv construction — arrays, never shell string interpolation.
/// `all <name> --json` for names per the witr README's own guidance for
/// ambiguous names (exit 4 says: re-run with --pid, or use witr all);
/// `--tree` is NOT passed in json mode because the ancestry chain is
/// already inside the JSON (README:672).
pub fn build_witr_argv(query: &InspectQuery) -> Vec<String> {
    match query {
        InspectQuery::Port(port) => vec!["--port".into(), port.to_string(), "--json".into()],
        InspectQuery::Pid(pid) => vec!["--pid".into(), pid.to_string(), "--json".into()],
        InspectQuery::Name(name) => vec!["all".into(), name.clone(), "--json".into()],
    }
}

/// One invocation, honestly bounded: `wait_with_output` drains both
/// pipes concurrently (no full-pipe deadlock by construction) and
/// kill_on_drop makes the timeout real — a witr that outlives its
/// deadline dies, it does not get to hang the agent's turn.
pub async fn run_witr(
    binary: &Path,
    argv: &[String],
    timeout: std::time::Duration,
) -> Result<(i32, String, String), String> {
    run_witr_with_env(binary, argv, &[], timeout).await
}

/// The env-parameterized half — production passes nothing extra, tests
/// pass the fixture configuration. This is what keeps the test suite
/// parallel-safe: no test ever mutates process-global env to talk to
/// its own fixture child.
pub async fn run_witr_with_env(
    binary: &Path,
    argv: &[String],
    extra_env: &[(&str, &str)],
    timeout: std::time::Duration,
) -> Result<(i32, String, String), String> {
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(argv)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // witr reads process state, nothing more — but the non-interactive
    // environment discipline applies to every child we spawn.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let child = cmd.spawn().map_err(|e| format!("spawn {}: {e}", binary.display()))?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => {
            let code = output.status.code().unwrap_or(-1);
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            Ok((code, stdout, stderr))
        }
        Ok(Err(e)) => Err(format!("wait: {e}")),
        Err(_) => Err(format!(
            "witr did not answer within {}s — killed; a hung diagnostic must never hang the diagnosis",
            timeout.as_secs()
        )),
    }
}

// ---------------------------------------------------------------------------
// Slice 4 — the model-facing `process_inspect` tool.
// ---------------------------------------------------------------------------

use serde_json::{json, Value};

use crate::framework::{error_output, RiskClass, Tool, ToolContext, ToolOutput};

/// One validated request — the pure half of validation, separated so
/// the zero-spawn discipline is provable: when validate() fails,
/// execute() returns before resolve_witr() or any Command ever runs.
#[derive(Debug, Clone, PartialEq)]
pub enum InspectTarget {
    Port(u32),
    Pid(u32),
    Name(String),
    File(std::path::PathBuf),
}

/// Exactly one of port/pid/name/file — no more, no fewer. Range checks
/// ride here so a nonsense port never reaches argv construction.
pub fn validate_request(args: &Value) -> Result<(InspectTarget, usize), String> {
    let port = args.get("port").and_then(Value::as_u64);
    let pid = args.get("pid").and_then(Value::as_u64);
    let name = args.get("name").and_then(Value::as_str).filter(|s| !s.trim().is_empty());
    let file = args.get("file").and_then(Value::as_str).filter(|s| !s.trim().is_empty());
    let present = port.iter().count() + pid.iter().count() + name.iter().count() + file.iter().count();
    if present != 1 {
        return Err("specify exactly one of port, pid, name, file".into());
    }
    let max_processes = args
        .get("max_processes")
        .and_then(Value::as_u64)
        .unwrap_or(10)
        .clamp(1, 50) as usize;
    if let Some(p) = port {
        if !(1..=65535).contains(&p) {
            return Err(format!("port must be 1..65535, got {p}"));
        }
        return Ok((InspectTarget::Port(p as u32), max_processes));
    }
    if let Some(p) = pid {
        if p == 0 || p > u32::MAX as u64 {
            return Err(format!("pid must be 1..{}, got {p}", u32::MAX));
        }
        return Ok((InspectTarget::Pid(p as u32), max_processes));
    }
    if let Some(n) = name {
        return Ok((InspectTarget::Name(n.to_string()), max_processes));
    }
    Ok((
        InspectTarget::File(std::path::PathBuf::from(file.expect("exactly one"))),
        max_processes,
    ))
}

fn text_output(text: String) -> ToolOutput {
    ToolOutput {
        content: text,
        evidence: None,
        is_error: false,
        images: vec![],
    }
}

/// The closing line of EVERY answer — the model must never walk away
/// from process_inspect believing it changed something, or that killing
/// what it found is implied consent.
const READ_ONLY_FOOTER: &str =
    "note: process_inspect is strictly read-only — it never stops or signals anything. \
     Stopping a foreign process is a separate explicit decision for the user.";

/// Compact per-process rendering: identity, exe, redacted cmdline,
/// sockets, ancestry 1–3 levels, source/service/container when known.
fn render_process(result: &WitrResult) -> String {
    let p = &result.process;
    let mut lines = Vec::new();
    let command_label = if p.command.is_empty() { "?" } else { &p.command };
    let mut head = format!("pid {} \"{}\"", p.pid, command_label);
    if !p.started_at.is_empty() {
        head.push_str(&format!(" — started {}", p.started_at));
    }
    if !p.user.is_empty() {
        head.push_str(&format!(" · user {}", redact_cmdline(&p.user)));
    }
    if !p.health.is_empty() {
        head.push_str(&format!(" · {}", p.health));
    }
    lines.push(head);
    if !p.exe.is_empty() {
        lines.push(format!("  exe: {}", p.exe));
    }
    if !p.cmdline.is_empty() && p.cmdline != p.command {
        lines.push(format!("  cmdline: {}", redact_cmdline(&p.cmdline)));
    }
    for sock in p.sockets.iter().take(4) {
        lines.push(format!(
            "  socket: {}:{} {} {}",
            sock.address, sock.port, sock.protocol, sock.state
        ));
    }
    if !result.ancestry.is_empty() {
        let chain: Vec<String> = result
            .ancestry
            .iter()
            .take(3)
            .map(|a| format!("{} {}", a.pid, a.command))
            .collect();
        let more = if result.ancestry.len() > 3 {
            format!(" ({} more)", result.ancestry.len() - 3)
        } else {
            String::new()
        };
        lines.push(format!("  ancestry: {}{more}", chain.join(" <- ")));
    }
    if !result.source.kind.is_empty() || !result.source.name.is_empty() {
        lines.push(format!(
            "  source: {} {} {}",
            result.source.kind, result.source.name, result.source.description
        ).trim_end().to_string());
    }
    if !p.service.is_empty() {
        lines.push(format!("  service: {}", p.service));
    }
    if !p.container.is_empty() {
        lines.push(format!("  container: {}", p.container));
    }
    for warning in &result.warnings {
        lines.push(format!("  warning: {}", redact_cmdline(warning)));
    }
    lines.join("\n")
}

fn render_outcome(target_desc: &str, outcome: &WitrOutcome, max_processes: usize) -> ToolOutput {
    match outcome {
        WitrOutcome::Found { results, warnings } => {
            let mut lines = Vec::new();
            for (i, r) in results.iter().take(max_processes).enumerate() {
                if i > 0 {
                    lines.push(String::new());
                }
                lines.push(render_process(r));
            }
            if results.len() > max_processes {
                lines.push(format!(
                    "… and {} more matching processes (max_processes={}, raise it up to 50 to see more)",
                    results.len() - max_processes,
                    max_processes
                ));
            }
            for w in warnings {
                lines.push(format!("warning: {w}"));
            }
            lines.push(READ_ONLY_FOOTER.into());
            text_output(lines.join("\n"))
        }
        WitrOutcome::FoundSourceUntraced { results } => {
            let mut lines = Vec::new();
            for r in results.iter().take(max_processes) {
                lines.push(render_process(r));
            }
            lines.push(
                "source_untraced: the process was found, but what launched it could not be traced".into(),
            );
            lines.push(READ_ONLY_FOOTER.into());
            text_output(lines.join("\n"))
        }
        WitrOutcome::NotFound => text_output(format!(
            "{target_desc}: nothing found — the port is free / no such pid / no process matches. \
             This is a normal answer, not a tool failure.\n{READ_ONLY_FOOTER}"
        )),
        WitrOutcome::PermissionDenied => error_output(format!(
            "{target_desc}: the OS denied process inspection (permission denied) — the process \
             may belong to another user or run elevated. Not retrying with elevated privileges; \
             that is a decision for the user, not for a read-only diagnostic."
        )),
        WitrOutcome::Ambiguous => error_output(format!(
            "{target_desc}: ambiguous or invalid input — for a name that matches several \
             processes, pass the exact pid instead."
        )),
        WitrOutcome::Failed(detail) => error_output(format!(
            "{target_desc}: witr failed — {}",
            redact_cmdline(detail)
        )),
    }
}

/// `process_inspect` — read-only diagnosis of who owns a port, what a
/// pid is, which processes match a name, or who holds a file open.
pub struct ProcessInspect;

#[async_trait::async_trait]
impl Tool for ProcessInspect {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "process_inspect"
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_providers::ToolSpec {
            name: self.name().into(),
            description: "Read-only diagnosis of processes, ports and file locks. Exactly one of \
                 port/pid/name/file per call. Use it when a build or server fails with 'address in \
                 use' or 'access denied' — it answers WHO holds the resource (pid, exe, ancestry, \
                 what launched it) instead of guessing through netstat/tasklist. It NEVER kills, \
                 stops or signals anything: stopping a process it finds is a separate explicit \
                 decision the user makes. Requires the witr binary for port/pid/name (opaline \
                 process-tools-install); file-lock inspection is native on Windows."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "port": {"type": "integer", "description": "TCP/UDP port to attribute (1-65535)"},
                    "pid": {"type": "integer", "description": "Process id to inspect"},
                    "name": {"type": "string", "description": "Process name to find — matches may be multiple"},
                    "file": {"type": "string", "description": "File path — which processes hold it open (Windows Restart Manager)"},
                    "max_processes": {"type": "integer", "description": "Cap on results (default 10, max 50)", "default": 10}
                }
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Reading process state is pure observation. The module contains
        // no process-termination path anywhere — the read-only invariant
        // is structural, not a promise.
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let _ = ctx;
        // Validation first — a malformed request must cost zero spawns.
        let (target, max_processes) = match validate_request(&args) {
            Ok(v) => v,
            Err(msg) => return Ok(error_output(msg)),
        };

        match target {
            InspectTarget::File(path) => render_file_locks(&path),
            InspectTarget::Port(port) => inspect_via_witr(InspectQuery::Port(port), format!("port {port}"), max_processes).await,
            InspectTarget::Pid(pid) => inspect_via_witr(InspectQuery::Pid(pid), format!("pid {pid}"), max_processes).await,
            InspectTarget::Name(name) => inspect_via_witr(InspectQuery::Name(name.clone()), format!("name {name:?}"), max_processes).await,
        }
    }
}

async fn inspect_via_witr(
    query: InspectQuery,
    target_desc: String,
    max_processes: usize,
) -> anyhow::Result<ToolOutput> {
    let Some(binary) = resolve_witr() else {
        return Ok(error_output(format!(
            "{target_desc}: the witr binary is not installed — process inspection needs it for \
             port/pid/name queries. Ask the user to run `opaline process-tools-install` (it \
             downloads a verified release; the tool never auto-downloads)."
        )));
    };
    let argv = build_witr_argv(&query);
    match run_witr(&binary, &argv, std::time::Duration::from_secs(8)).await {
        Ok((code, stdout, stderr)) => {
            let outcome = interpret_witr_exit(code, &stdout, &stderr);
            Ok(render_outcome(&target_desc, &outcome, max_processes))
        }
        Err(e) => Ok(error_output(format!("{target_desc}: {e}"))),
    }
}

fn render_file_locks(path: &std::path::Path) -> anyhow::Result<ToolOutput> {
    match crate::who_locks::who_locks_file(path) {
        Ok(holders) if holders.is_empty() => Ok(text_output(format!(
            "no process holds {} open right now — the lock you hit is already gone, \
             or the conflict came from something else (antivirus scan, indexer, a \
             just-exited builder).\n{READ_ONLY_FOOTER}",
            path.display()
        ))),
        Ok(holders) => {
            let mut lines = vec![format!(
                "{} is held open by {} process{}:",
                path.display(),
                holders.len(),
                if holders.len() == 1 { "" } else { "es" }
            )];
            for h in holders {
                let service = h
                    .service_short_name
                    .map(|s| format!(" (service: {s})"))
                    .unwrap_or_default();
                lines.push(format!("  pid {} \"{}\"{service}", h.pid, h.app_name));
            }
            lines.push(READ_ONLY_FOOTER.into());
            Ok(text_output(lines.join("\n")))
        }
        Err(e) => Ok(error_output(format!("file {}: {e}", path.display()))),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Real-shaped fixture: one process with an ancestry chain, lifted
    /// from the Go struct fields verbatim (PascalCase, witr's own
    /// marshalling). Kept inline so the fixture and the struct it pins
    /// review in the same diff.
    const FOUND_JSON: &str = r#"{
  "Target": {"Type": "port", "Value": "8080"},
  "ResolvedTarget": "8080",
  "Process": {
    "PID": 4210,
    "PPID": 1900,
    "Command": "node",
    "Cmdline": "node server.js --port 8080",
    "Exe": "C:\\nodejs\\node.exe",
    "StartedAt": "2026-12-30T10:15:00Z",
    "User": "DESKTOP\\dev",
    "Health": "healthy",
    "Sockets": [
      {"Port": 8080, "Address": "127.0.0.1", "State": "LISTEN", "Protocol": "TCP"}
    ]
  },
  "RestartCount": 0,
  "Ancestry": [
    {"PID": 4210, "PPID": 1900, "Command": "node", "Cmdline": "node server.js --port 8080"},
    {"PID": 1900, "PPID": 812, "Command": "cmd", "Cmdline": "cmd.exe"},
    {"PID": 812, "PPID": 0, "Command": "Code", "Cmdline": "Code.exe"}
  ],
  "Source": {"Type": "shell", "Name": "cmd.exe", "Description": "interactive shell"},
  "Warnings": []
}"#;

    const ERROR_JSON: &str = r#"{"Target": {"Type": "pid", "Value": "99999"}, "Error": "no such process"}"#;

    const UNTRACED_JSON: &str = r#"{
  "Target": {"Type": "pid", "Value": "4210"},
  "Process": {"PID": 4210, "Command": "node", "Cmdline": "node server.js"},
  "Ancestry": [{"PID": 4210, "Command": "node"}],
  "Source": {"Type": "unknown"},
  "Warnings": []
}"#;

    const SNAPSHOT_JSON: &str = r#"{
  "CapturedAt": "2026-12-30T10:15:00Z",
  "Hostname": "DESKTOP",
  "Version": "0.5.0",
  "Total": 140,
  "Results": [
    {"Process": {"PID": 100, "Command": "node"}, "Ancestry": [], "Source": {}, "Warnings": [], "Target": {}},
    {"Process": {"PID": 200, "Command": "node"}, "Ancestry": [], "Source": {}, "Warnings": [], "Target": {}}
  ],
  "Errors": []
}"#;

    #[test]
    fn parses_found_result_with_ancestry_and_survives_unknown_fields() {
        let with_future_fields = FOUND_JSON.replace("\"Warnings\": []", "\"Warnings\": [], \"FutureField\": {\"nested\": true}");
        let r: WitrResult = serde_json::from_str(&with_future_fields).unwrap();
        assert_eq!(r.process.pid, 4210);
        assert_eq!(r.process.command, "node");
        assert_eq!(r.ancestry.len(), 3);
        assert_eq!(r.ancestry[2].command, "Code");
        assert_eq!(r.source.kind, "shell");
        assert_eq!(r.process.sockets[0].port, 8080);
        assert_eq!(r.process.sockets[0].state, "LISTEN");
    }

    #[test]
    fn missing_optional_fields_never_panic() {
        let minimal = r#"{"Process": {"PID": 5}}"#;
        let r: WitrResult = serde_json::from_str(minimal).unwrap();
        assert_eq!(r.process.pid, 5);
        assert!(r.ancestry.is_empty());
        assert!(r.warnings.is_empty());
        assert_eq!(r.source.kind, "");
    }

    #[test]
    fn exit_table_is_the_official_readme_contract() {
        // 0 — found, no warnings.
        match interpret_witr_exit(0, FOUND_JSON, "") {
            WitrOutcome::Found { results, warnings } => {
                assert_eq!(results[0].process.pid, 4210);
                assert!(warnings.is_empty());
            }
            other => panic!("exit 0 must be Found: {other:?}"),
        }
        // 1 — found WITH warnings, still not a failure. A naive
        // status.success() check fails this pin — exactly why it exists.
        let warned = FOUND_JSON.replace("\"Warnings\": []", "\"Warnings\": [\"high memory\"]");
        match interpret_witr_exit(1, &warned, "") {
            WitrOutcome::Found { results, warnings } => {
                assert_eq!(results[0].process.pid, 4210);
                assert_eq!(warnings, vec!["high memory"]);
            }
            other => panic!("exit 1 must be Found with warnings: {other:?}"),
        }
        // 2 — not found: normal diagnostic answer, never an error.
        assert_eq!(interpret_witr_exit(2, ERROR_JSON, ""), WitrOutcome::NotFound);
        // 3 / 4 / 5 — tool-level errors.
        assert_eq!(interpret_witr_exit(3, ERROR_JSON, ""), WitrOutcome::PermissionDenied);
        assert_eq!(interpret_witr_exit(4, ERROR_JSON, ""), WitrOutcome::Ambiguous);
        match interpret_witr_exit(5, "", "boom".repeat(200).as_str()) {
            WitrOutcome::Failed(detail) => {
                assert!(detail.len() <= 300, "stderr truncated");
            }
            other => panic!("exit 5 must fail: {other:?}"),
        }
        // 6 — partial: found but source untraced, honestly labelled.
        match interpret_witr_exit(6, UNTRACED_JSON, "") {
            WitrOutcome::FoundSourceUntraced { results } => {
                assert_eq!(results[0].process.pid, 4210);
            }
            other => panic!("exit 6 must be partial-truth: {other:?}"),
        }
    }

    #[test]
    fn snapshot_shaped_answers_parse_through_all_mode() {
        match interpret_witr_exit(0, SNAPSHOT_JSON, "") {
            WitrOutcome::Found { results, .. } => {
                assert_eq!(results.len(), 2);
                assert_eq!(results[0].process.pid, 100);
            }
            other => panic!("snapshot must parse: {other:?}"),
        }
    }

    #[test]
    fn error_json_shape_extracts_target_and_error() {
        let r: WitrResult = serde_json::from_str(ERROR_JSON).unwrap();
        assert_eq!(r.target.kind, "pid");
        assert_eq!(r.target.value, "99999");
        assert_eq!(r.error, "no such process");
    }

    #[test]
    fn redaction_covers_every_spec_form_without_leaking() {
        let input = "node app.js --token=sk-abcdef123456 --port 3000 --password \"my pass\"";
        let out = redact_cmdline(input);
        assert!(out.contains("--port 3000"), "innocent flags survive: {out}");
        assert!(out.contains("<redacted>"), "replacement present: {out}");
        assert!(!out.contains("sk-abcdef123456"), "token value gone: {out}");
        assert!(!out.contains("my pass"), "quoted password gone as ONE unit: {out}");

        // Separate-value form.
        let out2 = redact_cmdline("deploy --token abc123 --api-key xyz789");
        assert!(!out2.contains("abc123") && !out2.contains("xyz789"), "{out2}");
        assert_eq!(out2.matches("<redacted>").count(), 2, "{out2}");

        // Env-assignment form.
        let out3 = redact_cmdline("TOKEN=sk-live-999 python serve.py");
        assert!(!out3.contains("sk-live-999"), "{out3}");
        assert!(out3.contains("TOKEN=<redacted>"), "{out3}");

        // Boundary protection: --tokenize is not --token.
        let innocent = "lexer --tokenize input.txt";
        assert_eq!(redact_cmdline(innocent), innocent);

        // Quoting is preserved verbatim outside redacted spans.
        let out4 = redact_cmdline("run --name \"my app\" --secret=top");
        assert!(out4.contains("\"my app\""), "quotes survive: {out4}");
        assert!(!out4.contains("top\""), "{out4}");
    }
}
