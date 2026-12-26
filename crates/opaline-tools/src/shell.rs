//! The shell tool plus the destructive-command classifier.
//!
//! The classifier is a conservative pattern engine: commands are first split
//! into pipeline segments, and each segment is matched against known-danger
//! shapes. `rm -rf` is destructive; `rm file.txt` is a write; anything
//! touching force-push, disk devices, or mass permission changes is
//! destructive. Read-only commands (ls, cat, git status/log/diff without
//! mutation flags) classify as Read. Unknown mutations classify as Write —
//! the permission engine decides what each class means in the active mode.

use crate::framework::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput, SHELL_CAP};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};
use std::time::Duration;

pub struct Shell {
    pub default_timeout: Duration,
}

/// Hard capture floor for shell output collection, independent of the small
/// model-visible cap. The final display cap is 8KB, but evidence keeps a
/// useful diagnostic excerpt; it must still be finite. Without a floor the
/// reader tasks collect the entire lifetime output of a noisy process into
/// memory before cap_output ever gets a chance to truncate it — the audit's
/// `yes` failure mode.
const SHELL_CAPTURE_CAP: usize = 256 * 1024;
/// Model-supplied timeouts are a resource-control surface too. Long builds
/// legitimately need minutes, but no tool call needs an unbounded or
/// multi-hour sleep that can pin a session forever.
const MAX_SHELL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

impl Default for Shell {
    fn default() -> Self {
        Shell { default_timeout: Duration::from_secs(120) }
    }
}

#[async_trait::async_trait]
impl Tool for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Run a shell command in the workspace directory. Use for builds, tests, \
                 git, package managers and data processing. Output is capped at 8KB with the full \
                 output stored as evidence; the middle is omitted and both ends shown. Set \
                 timeout_ms generously for long builds rather than killing and retrying. For a job \
                 that should keep running, start it detached and poll its log: on Windows \
                 `start /b CMD > LOG 2>&1`, in the sandbox `nohup CMD > LOG 2>&1 &` — then read LOG \
                 in later calls. Set sandbox=true to run inside an isolated Linux \
                 container instead (kern): the workspace is mounted at /ws and the command is \
                 Linux sh inside the container — NOT the Windows toolchain, cargo/git/npm of the \
                 host are not in there. Use the sandbox for untrusted or portable payloads \
                 (scripts you wrote, downloaded code), the host for the machine's own builds. \
                 egress restricts outbound network to a comma-separated domain allowlist when \
                 sandboxed."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The command line to execute"},
                    "timeout_ms": {"type": "integer", "description": "Timeout in milliseconds", "default": 120000},
                    "sandbox": {"type": "boolean", "description": "Run inside an isolated kern container instead of the host", "default": false},
                    "sandbox_image": {"type": "string", "description": "Sandbox image (default alpine). Use python:3-slim etc. when the payload needs a runtime"},
                    "egress": {"type": "string", "description": "Sandbox only: comma-separated outbound allowlist, e.g. \"pypi.org,files.pythonhosted.org\". Omit for unrestricted"}
                },
                "required": ["command"]
            }),
        }
    }

    fn risk(&self, args: &Value) -> RiskClass {
        args.get("command")
            .and_then(Value::as_str)
            .map(classify_command)
            .unwrap_or(RiskClass::Write)
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(command) = args.get("command").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: command"));
        };
        let timeout = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map(Duration::from_millis)
            .unwrap_or(self.default_timeout)
            .min(MAX_SHELL_TIMEOUT);

        // Shell selection: POSIX sh everywhere it exists — including Windows
        // machines with git-bash, where `cmd /c` mangles embedded quotes so
        // badly that agents burn tool calls fighting it (observed live on
        // Kimi). Probe once per process; fall back to cmd without it.
        let sandbox = args.get("sandbox").and_then(Value::as_bool).unwrap_or(false);
        let mut child = if sandbox {
            match sandbox_command(command, &args, ctx) {
                Ok(cmd) => cmd,
                Err(msg) => return Ok(error_output(msg)),
            }
        } else {
            shell_command(command)
        };
        child
            .current_dir(&ctx.cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            // Non-interactive by construction: the agent can never answer
            // an editor or a credential prompt, so the honest environment
            // says so up front instead of hanging the turn on one. Observed
            // live: `git commit` mid-merge opened an editor and the agent
            // had to diagnose the hang and recover by hand.
            .env("GIT_EDITOR", "true")
            .env("EDITOR", "true")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never");

        let mut spawned = match child.spawn() {
            Ok(c) => c,
            Err(e) => return Ok(error_output(format!("failed to start command: {e}"))),
        };
        let pid = spawned.id().unwrap_or(0);
        // Manual output collection — wait_with_output would consume the
        // child handle, and with it the ability to kill the process tree
        // while it is still a tree.
        let mut stdout_pipe = spawned.stdout.take().expect("stdout piped");
        let mut stderr_pipe = spawned.stderr.take().expect("stderr piped");
        let stdout_reader = tokio::spawn(async move {
            read_limited(stdout_pipe, SHELL_CAPTURE_CAP).await
        });
        let stderr_reader = tokio::spawn(async move {
            read_limited(stderr_pipe, SHELL_CAPTURE_CAP).await
        });

        enum Outcome {
            Exited(std::process::ExitStatus),
            TimedOut,
        }
        let outcome = tokio::select! {
            status = spawned.wait() => {
                match status {
                    Ok(s) => Outcome::Exited(s),
                    Err(_) => Outcome::TimedOut, // unreachable-ish: wait errors are spawn errors
                }
            }
            _ = tokio::time::sleep(timeout) => {
                if pid != 0 {
                    kill_process_tree(pid);
                }
                let _ = spawned.kill().await;
                Outcome::TimedOut
            }
        };
        let _ = spawned.wait().await; // reap, whatever happened
        let stdout_bytes = stdout_reader.await.unwrap_or_default();
        let stderr_bytes = stderr_reader.await.unwrap_or_default();
        let result: Result<Result<std::process::Output, std::io::Error>, ()> = match outcome {
            Outcome::Exited(status) => Ok(Ok(std::process::Output {
                status,
                stdout: stdout_bytes,
                stderr: stderr_bytes,
            })),
            Outcome::TimedOut => Err(()),
        };
        let output = match result {
            Ok(Ok(out)) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                let status = out.status.code().unwrap_or(-1);
                let mut combined = String::new();
                if !stdout.is_empty() {
                    combined.push_str(&stdout);
                }
                if !stderr.is_empty() {
                    if !combined.is_empty() {
                        combined.push_str("\n[stderr]\n");
                    }
                    combined.push_str(&stderr);
                }
                if combined.is_empty() {
                    combined = "(no output)".to_string();
                }
                if status != 0 {
                    combined = format!("[exit code {status}]\n{combined}");
                }
                cap_output(combined, SHELL_CAP, &format!("shell:{command}"), ctx, status != 0)
            }
            Ok(Err(e)) => error_output(format!("command execution error: {e}")),
            Err(()) => error_output(format!("command timed out after {}ms", timeout.as_millis())),
        };
        Ok(output)
    }
}

/// Read a child pipe up to a finite capture floor; beyond the cap the
/// bytes are drained and DISCARDed, never accumulated. Draining matters as
/// much as bounding: stopping consumption leaves the child blocked on a
/// full pipe until the timeout kills it, turning every legitimately
/// chatty-but-finite command (a verbose build) into a spurious timeout.
/// Memory stays capped at `cap`; the child never blocks on us.
async fn read_limited<R>(mut pipe: R, cap: usize) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::with_capacity(cap.min(8192));
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                let room = cap.saturating_sub(buf.len());
                if room > 0 {
                    buf.extend_from_slice(&chunk[..n.min(room)]);
                }
                // else: drained and discarded — see the doc comment.
            }
            Err(_) => break,
        }
    }
    buf
}

/// kern binary resolution, external-binary discipline: explicit env,
/// PATH, then the documented install dir. No managed install — kern owns
/// its distro and self-update; opaline drives whatever is there.
fn resolve_kern() -> Option<std::path::PathBuf> {
    if let Ok(explicit) = std::env::var("OPALINE_KERN") {
        let p = std::path::PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    if which_exists("kern.exe") || which_exists("kern") {
        return Some(std::path::PathBuf::from("kern"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = std::path::PathBuf::from(local).join("kern").join("kern.exe");
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// `D:\foo\bar` → `/mnt/d/foo/bar` — the path the same directory carries
/// inside any WSL2 distro, kern's included. Already-posix paths pass
/// through for the day opaline itself runs inside Linux.
///
/// The verbatim prefix is the trap this function exists for: Rust's
/// canonicalize on Windows produces `\\?\C:\...`, and naively slash-
/// flipped that is `//?/C:/...` — which STARTS WITH `/` and would pass
/// the posix passthrough straight into kern as garbage with a colon in
/// the `-v` spec. Strip the prefix first, always.
fn host_path_to_wsl(p: &std::path::Path) -> Option<String> {
    let clean = crate::framework::strip_verbatim(p);
    let s = clean.to_string_lossy().replace('\\', "/");
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        return Some(format!("/mnt/{drive}{}", &s[2..]));
    }
    if s.starts_with('/') {
        return Some(s);
    }
    None
}

/// Build the sandboxed execution: the host command never runs — kern.exe
/// is the process we spawn, and it carries the command as a single
/// `sh -c` argv entry inside the box. No shell parsing anywhere in the
/// chain we control. The box is ephemeral by kern's own default (`kern
/// box` keeps nothing), so there is no cleanup debt regardless of how
/// the run ends.
fn sandbox_command(
    command: &str,
    args: &Value,
    ctx: &ToolContext,
) -> Result<tokio::process::Command, String> {
    let Some(kern) = resolve_kern() else {
        return Err("sandbox requested but kern is not installed — install from https://getkern.dev \
             (irm https://getkern.dev/install.ps1 | iex) or set OPALINE_KERN"
            .into());
    };
    let Some(ws) = host_path_to_wsl(&ctx.cwd) else {
        return Err(format!(
            "sandbox cannot map workspace path {:?} into the WSL filesystem — drive-letter paths only",
            ctx.cwd
        ));
    };
    let image = args.get("sandbox_image").and_then(Value::as_str).unwrap_or("alpine");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let name = format!("opaline-sb-{}-{nanos}", std::process::id());

    let mut argv = vec![
        "box".to_string(),
        name,
        "--image".to_string(),
        image.to_string(),
        "-v".to_string(),
        format!("{ws}:/ws"),
        "-w".to_string(),
        "/ws".to_string(),
    ];
    if let Some(egress) = args.get("egress").and_then(Value::as_str) {
        if !egress.trim().is_empty() {
            argv.push("--egress-allow".to_string());
            argv.push(egress.to_string());
        }
    }
    argv.push("--".to_string());
    argv.push("sh".to_string());
    argv.push("-c".to_string());
    argv.push(command.to_string());

    let mut cmd = tokio::process::Command::new(kern);
    cmd.args(&argv);
    Ok(cmd)
}

/// Viability probe for a POSIX shell candidate: run `exit 0` and require a
/// success exit within a short deadline. Runs on a detached thread because
/// std::process has no timed wait; a candidate that hangs the probe times
/// out to `false` and the thread is simply abandoned (it dies with the
/// process, and the candidate is never retried thanks to the OnceLock).
fn probe_shell(candidate: &str) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let cand = candidate.to_string();
    std::thread::spawn(move || {
        let ok = std::process::Command::new(&cand)
            .arg("-c")
            .arg("exit 0")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let _ = tx.send(ok);
    });
    rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false)
}

fn shell_command(command: &str) -> tokio::process::Command {
    use std::sync::OnceLock;
    #[cfg(windows)]
    {
        static SH: OnceLock<Option<String>> = OnceLock::new();
        let sh = SH.get_or_init(|| {
            for candidate in ["sh.exe", "bash.exe"] {
                // Existence is not viability: a broken WSL relay shim named
                // sh.exe can sit in PATH passing every file-exists probe
                // while failing every actual exec. Probe by running the
                // cheapest possible command once (cached for the process).
                if which_exists(candidate) && probe_shell(candidate) {
                    return Some(candidate.to_string());
                }
            }
            None
        });
        if let Some(sh) = sh {
            let mut c = tokio::process::Command::new(sh);
            c.arg("-c").arg(command);
            return c;
        }
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/c").arg(command);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        // Group leader: a timeout must be able to kill the whole tree —
        // a command's grandchildren outliving it is exactly the orphan
        // leak this exists to prevent.
        c.process_group(0);
        c
    }
}

/// Kill the process and everything it spawned. Direct-child kill leaks
/// grandchildren — observed live: `git commit` opening vi survived the
/// shell's death and held the session's pipes hostage. Windows gets the
/// tree-kill primitive; unix gets the process group the shell was made
/// leader of at spawn.
fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        // Negative pid: the process group. The shell was made its leader
        // with process_group(0), so the group id is the shell's own pid.
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn which_exists(program: &str) -> bool {
    // A real PATH probe, not a spawn — executing a binary to learn whether
    // it exists is a side effect, not a check. Callers carry the platform
    // extension themselves ("sh.exe", "kern"), so a plain file-exists test
    // in each PATH directory is exact. (First bug the public CI ever caught:
    // this was cfg(windows)-only while resolve_kern compiles everywhere —
    // Linux couldn't build the workspace at all.)
    let name = std::path::Path::new(program);
    if name.components().count() > 1 {
        return name.exists();
    }
    let Some(paths) = std::env::var_os("PATH") else { return false };
    std::env::split_paths(&paths).any(|dir| dir.join(program).exists())
}

/// Split a command line into pipeline segments on `|`, `&&`, `||`, `;`
/// outside quotes. Each segment is classified independently; the worst class
/// wins.
///
/// Two pre-checks run BEFORE any segment analysis, because they defeat the
/// segment model itself:
///
/// 1. Command substitution — `$(...)`, backticks, `<(...)`. The splitter
///    does not see inside them, so `echo $(rm -rf /)` would classify as the
///    first token (`echo` → Read) while the substitution executes with full
///    shell power. ANY substitution outside single quotes therefore forces
///    the floor to Write: substitution is execution, and execution of
///    uninspectable content is never a read. (Inside single quotes the
///    substitution does not expand in POSIX sh — cmd.exe never expands them
///    at all, so they are literal text there too.)
/// 2. Interpreter-escape shapes — `bash -c "..."`, `python -c`, `powershell
///    -Command`, `cmd /c` — hand a STRING to a nested interpreter, and the
///    classifier cannot see inside the string without reimplementing the
///    nested parser. These are handled in classify_segment as their own
///    shapes; destructive keywords inside the payload still surface because
///    the payload tokens are scanned as part of the segment.
pub fn classify_command(command: &str) -> RiskClass {
    classify_command_depth(command, 0)
}

fn classify_command_depth(command: &str, depth: u8) -> RiskClass {
    let mut worst = RiskClass::Read;
    if has_command_substitution(command) {
        worst = RiskClass::Write;
    }
    for segment in split_segments(command) {
        let mut class = classify_segment(segment.trim());
        if depth < 4 {
            for payload in substitution_payloads(segment) {
                let nested = classify_command_depth(&payload, depth + 1);
                if nested > class {
                    class = nested;
                }
            }
        }
        if class > worst {
            worst = class;
        }
    }
    worst
}

/// Extract live substitution payloads as command lines so their contents are
/// classified too. The alternative — treating substitution as opaque — is the
/// `echo $(rm -rf /)` read-bypass: the outer command was harmless-looking
/// while the nested command did the damage. Single quotes are literal in
/// POSIX sh and are therefore ignored. Extraction is intentionally shallow:
/// the nested string is passed back through the same classifier rather than
/// interpreted here.
fn substitution_payloads(segment: &str) -> Vec<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'\\' if !in_single => i += 1,
            b'`' if !in_single => {
                if let Some(end) = find_matching_backtick(segment, i + 1) {
                    out.push(segment[i + 1..end].to_string());
                    i = end;
                }
            }
            b'$' if !in_single => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                    if let Some(end) = find_matching_paren(segment, i + 1) {
                        out.push(segment[i + 2..end].to_string());
                        i = end;
                    }
                }
            }
            b'<' | b'>' if !in_single && !in_double => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                    if let Some(end) = find_matching_paren(segment, i + 1) {
                        out.push(segment[i + 2..end].to_string());
                        i = end;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

fn find_matching_backtick(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'\\' if !in_single => i += 1,
            b'`' if !in_single => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_matching_paren(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'\\' if !in_single => i += 1,
            b'(' if !in_single => depth += 1,
            b')' if !in_single => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// True when the command contains a live substitution construct — `$(...)`,
/// backticks, or process substitution `<(...)`/`>(...)` — outside single
/// quotes. Single-quoted text is literal in POSIX sh and cmd.exe does no
/// substitution at all, so `'$(x)'` is harmless. The check is quote-aware
/// rather than a blunt substring search because echoing a literal dollar
/// sign in single quotes is a read and must stay one.
fn has_command_substitution(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'\\' if !in_single => i += 1,
            b'`' if !in_single => return true,
            b'$' if !in_single => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                    return true;
                }
            }
            b'<' | b'>' if !in_single && !in_double => {
                // Process substitution <(...) / >(...) — POSIX-only, but the
                // cost of a false positive is one permission prompt while the
                // cost of a false negative is execution.
                if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn split_segments(command: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    let bytes = command.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'|' | b'&' | b';' if !in_single && !in_double => {
                segments.push(&command[start..i]);
                // Skip the operator itself (&& and || are two bytes).
                if i + 1 < bytes.len() && bytes[i + 1] == bytes[i] && bytes[i] != b';' {
                    i += 1;
                }
                start = i + 1;
            }
            b'\\' if !in_single => i += 1,
            _ => {}
        }
        i += 1;
    }
    segments.push(&command[start..]);
    segments
}

fn classify_segment(segment: &str) -> RiskClass {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    let Some(&prog) = tokens.first() else {
        return RiskClass::Read;
    };
    let prog_base = prog.rsplit(['/', '\\']).next().unwrap_or(prog);
    let prog_key = prog_base.to_ascii_lowercase();
    let args: Vec<&str> = tokens.iter().skip(1).copied().collect();

    match prog_base {
        // Explicitly destructive programs.
        "mkfs" | "dd" | "format" | "diskpart" | "fdisk" | "shred" => return RiskClass::Destructive,
        _ => {}
    }

    let has = |flag: &str| args.iter().any(|a| *a == flag);
    let has_prefix = |pre: &str| args.iter().any(|a| a.starts_with(pre));
    let joined = args.join(" ");

    match prog_base {
        "rm" | "del" | "rmdir" | "rd" => {
            if has("-rf") || has("-fr") || has("-r") && has("-f") || has("/s") || joined.contains("-rf") {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "git" => classify_git(&args),
        "gh" => {
            // PR/issue creation is outward-facing but not destructive; repo
            // deletion is.
            if args.first() == Some(&"repo") && args.get(1) == Some(&"delete") {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "sudo" | "su" | "doas" => RiskClass::Destructive,
        "chmod" | "chown" | "icacls" => {
            if has("-R") || has_prefix("/t") {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "curl" | "wget" | "iwr" | "Invoke-WebRequest" => {
            // Piping remote content into a shell is the classic supply-chain
            // footgun; downloads alone are writes.
            RiskClass::Write
        }
        "psql" | "mysql" | "sqlite3" | "sqlcmd" => {
            let upper = joined.to_uppercase();
            if upper.contains("DROP TABLE") || upper.contains("DROP DATABASE") || upper.contains("TRUNCATE") {
                RiskClass::Destructive
            } else if upper.contains("DELETE") || upper.contains("UPDATE") || upper.contains("INSERT") || upper.contains("ALTER") {
                RiskClass::Write
            } else {
                RiskClass::Read
            }
        }
        "ls" | "dir" | "cat" | "type" | "head" | "tail" | "grep" | "rg" | "which"
        | "where" | "echo" | "pwd" | "cd" | "wc" | "sort" | "uniq" | "diff" | "file" | "stat"
        | "tree" | "env" | "printenv" | "uname" | "hostname" | "whoami" | "date" | "true" | "false" => {
            RiskClass::Read
        }
        "cargo" | "npm" | "pip" | "rustc" | "go" | "javac" | "java"
        | "make" | "cmake" | "swift" | "dotnet" => {
            // Build tools mostly write build artifacts — reversible writes.
            RiskClass::Write
        }
        "kill" | "killall" | "pkill" | "taskkill" => RiskClass::Write,
        _ if matches!(prog_key.as_str(), "remove-item" | "ri") => {
            // PowerShell deletion is commonly invoked as a bare cmdlet rather
            // than through `powershell -Command`; recursive/forced removal is
            // mass deletion, while plain file removal remains a normal write.
            let recursive = args.iter().any(|a| a.eq_ignore_ascii_case("-recurse") || a.eq_ignore_ascii_case("-r"));
            let force = args.iter().any(|a| a.eq_ignore_ascii_case("-force") || a.eq_ignore_ascii_case("-f"));
            if recursive && force {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        // Interpreter-escape shapes: the payload is a string the classifier
        // cannot parse without reimplementing the nested interpreter. The
        // conservative floor is Write (never Read — `bash -c "ls"` is the
        // read-disguise the floor exists to catch), and destructive keywords
        // anywhere in the visible payload escalate to Destructive. Tokens
        // keep their quote characters here (split_whitespace, not shell
        // word-splitting), which is fine for keyword detection and wrong in
        // the safe direction everywhere else.
        "bash" | "sh" | "zsh" | "dash" | "ash" | "ksh" | "fish" | "pwsh" | "powershell"
        | "powershell.exe" | "pwsh.exe" | "cmd" | "cmd.exe" => {
            let has_nested = match prog_base {
                "cmd" | "cmd.exe" => args.iter().any(|a| {
                    a.trim_start_matches('"').starts_with("/c") || a.trim_start_matches('"').starts_with("/k")
                }),
                "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => {
                    // No -c/-Command/encoded payload → interactive shell launch,
                    // which is still not inspectable: Write floor regardless.
                    true
                }
                _ => args.iter().any(|a| {
                    let t = a.trim_start_matches('"');
                    t == "-c" || t.starts_with("-c ") || t.starts_with("-lc")
                }),
            };
            let upper = joined.to_uppercase();
            let payload_destructive = [
                "RM -RF", "REMOVE-ITEM", "FORMAT ", "MKFS", "SHRED", "DISKPART",
                "DROP TABLE", "DROP DATABASE", "RESET --HARD", "PUSH --FORCE", "PUSH -F",
                "CLEAN -FD", "DEL /S", "RD /S", "RMDIR /S",
            ]
            .iter()
            .any(|needle| upper.contains(needle));
            if payload_destructive {
                RiskClass::Destructive
            } else if has_nested {
                RiskClass::Write
            } else {
                // Bare interpreter invocation (interactive shell / script path):
                // not inspectable either, same floor.
                RiskClass::Write
            }
        }
        "python" | "python3" | "python.exe" | "node" | "node.exe" | "perl" | "ruby" | "php"
        | "lua" | "deno" | "bun" => {
            let has_eval = args.iter().any(|a| {
                let t = a.trim_start_matches('"');
                t == "-c" || t == "-e" || t.starts_with("--eval") || t.starts_with("--print")
            });
            let upper = joined.to_uppercase();
            let payload_destructive = [
                "RM -RF", "REMOVE-ITEM", "FORMAT ", "MKFS", "SHRED", "DISKPART",
                "DROP TABLE", "DROP DATABASE", "RESET --HARD", "PUSH --FORCE", "PUSH -F",
                "CLEAN -FD", "DEL /S", "RD /S", "RMDIR /S", "OS.SYSTEM",
            ]
            .iter()
            .any(|needle| upper.contains(needle));
            if payload_destructive && has_eval {
                // An eval payload that visibly shells out or names destructive
                // commands is not a generic script write — it is the same
                // interpreter-escape bypass as bash -c, one language deeper.
                RiskClass::Destructive
            } else if has_eval {
                RiskClass::Write
            } else {
                // Script-file execution — the project's own builds ride on
                // these (cargo scripts, node tools), so the floor stays the
                // legacy Write default either way; the branch exists so the
                // -c/-e distinction is documented rather than lost.
                RiskClass::Write
            }
        }
        "find" | "fd" => {
            if has("-delete") || has("-exec") || has("-execdir") {
                // `find … -exec rm {} ;` is a mutation engine hidden behind a
                // read-shaped program; -delete is the same in one flag.
                RiskClass::Destructive
            } else {
                RiskClass::Read
            }
        }
        _ => RiskClass::Write,
    }
}

fn classify_git(args: &[&str]) -> RiskClass {
    let Some(&sub) = args.first() else {
        return RiskClass::Read;
    };
    let rest: Vec<&str> = args.iter().skip(1).copied().collect();
    let has = |flag: &str| rest.iter().any(|a| *a == flag);
    let has_prefix = |pre: &str| rest.iter().any(|a| a.starts_with(pre));

    match sub {
        "push" => {
            if has("--force") || has("-f") || has_prefix("--force") {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "reset" => {
            if has("--hard") {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "clean" => {
            if rest.iter().any(|a| a.starts_with('-') && a.contains('f') && a.contains('d')) {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "rebase" | "filter-branch" | "filter-repo" | "update-ref" => RiskClass::Destructive,
        // Bare reflog is a history READ — only expire/delete mutate it. The
        // blanket-destructive classification made read-only investigation
        // trigger permission prompts in headless ship runs.
        "reflog" => {
            if rest.iter().any(|a| matches!(*a, "expire" | "delete")) {
                RiskClass::Destructive
            } else {
                RiskClass::Read
            }
        }
        "branch" | "tag" => {
            if rest.iter().any(|a| a.starts_with('-') && (a.contains('d') || a.contains('D'))) {
                RiskClass::Write
            } else {
                RiskClass::Read
            }
        }
        "status" | "log" | "diff" | "show" | "blame" | "grep" | "ls-files" | "ls-tree" | "rev-parse"
        | "describe" | "remote" | "stash" | "shortlog" | "whatchanged" | "rev-list" | "config" => {
            // `git config` writes when given a value; reads when only a key.
            if sub == "config" && rest.len() >= 2 && !rest.iter().any(|a| a.starts_with("--get") || a.starts_with("--list") || *a == "-l") {
                RiskClass::Write
            } else if sub == "stash" && rest.first().map(|a| !matches!(*a, "list" | "show")).unwrap_or(true) {
                RiskClass::Write
            } else {
                RiskClass::Read
            }
        }
        _ => RiskClass::Write,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_read_commands() {
        assert_eq!(classify_command("ls -la"), RiskClass::Read);
        assert_eq!(classify_command("git status"), RiskClass::Read);
        assert_eq!(classify_command("git log --oneline -10"), RiskClass::Read);
        assert_eq!(classify_command("cat file.rs | grep fn"), RiskClass::Read);
    }

    #[test]
    fn classifies_write_commands() {
        assert_eq!(classify_command("git add ."), RiskClass::Write);
        assert_eq!(classify_command("git commit -m x"), RiskClass::Write);
        assert_eq!(classify_command("cargo build"), RiskClass::Write);
        assert_eq!(classify_command("rm temp.txt"), RiskClass::Write);
    }

    #[test]
    fn classifies_destructive_commands() {
        assert_eq!(classify_command("rm -rf target/"), RiskClass::Destructive);
        assert_eq!(classify_command("git push --force origin main"), RiskClass::Destructive);
        assert_eq!(classify_command("git reflog"), RiskClass::Read);
        assert_eq!(classify_command("git reflog | cat"), RiskClass::Read);
        assert_eq!(classify_command("git reflog expire --all"), RiskClass::Destructive);
        assert_eq!(classify_command("git push -f"), RiskClass::Destructive);
        assert_eq!(classify_command("git reset --hard HEAD~3"), RiskClass::Destructive);
        assert_eq!(classify_command("git clean -fd"), RiskClass::Destructive);
        assert_eq!(classify_command("sudo rm -rf /"), RiskClass::Destructive);
        assert_eq!(classify_command("sqlite3 db.sqlite 'DROP TABLE users'"), RiskClass::Destructive);
    }

    #[test]
    fn segments_classify_independently_and_worst_wins() {
        assert_eq!(classify_command("ls && rm -rf x"), RiskClass::Destructive);
        assert_eq!(classify_command("echo 'rm -rf /'"), RiskClass::Read);
    }

    #[test]
    fn quotes_hide_operators() {
        // The pipe inside quotes must not split; echo is Read.
        assert_eq!(classify_command("echo 'a|b'"), RiskClass::Read);
    }

    #[test]
    fn substitution_payload_is_scanned_for_destructive_commands() {
        // A substitution is never invisible: even if the outer command is a
        // read, the payload is itself a command line and is classified.
        assert_eq!(classify_command("echo $(rm -rf /)"), RiskClass::Destructive);
        assert_eq!(classify_command("echo `rm -rf /`"), RiskClass::Destructive);
        assert_eq!(classify_command("cat <(rm -rf /)"), RiskClass::Destructive);
        // Substitution without obvious destructive payload still cannot be a
        // read — an unseen command executes.
        assert_eq!(classify_command("echo $(date)"), RiskClass::Write);
        // Single quotes are literal in POSIX sh: no substitution happens.
        assert_eq!(classify_command("echo '$(rm -rf /)'"), RiskClass::Read);
    }

    #[test]
    fn interpreter_payload_is_scanned_as_a_command_line() {
        assert_eq!(classify_command("bash -c 'rm -rf /'"), RiskClass::Destructive);
        assert_eq!(classify_command("sh -c \"rm -rf /\""), RiskClass::Destructive);
        assert_eq!(classify_command("python -c \"import os; os.system('rm -rf /')\""), RiskClass::Destructive);
        assert_eq!(classify_command("powershell -Command Remove-Item -Recurse -Force x"), RiskClass::Destructive);
    }

    #[test]
    fn find_delete_and_windows_remove_item_are_destructive() {
        assert_eq!(classify_command("find . -name target -delete"), RiskClass::Destructive);
        assert_eq!(classify_command("powershell -Command Remove-Item -Recurse -Force x"), RiskClass::Destructive);
        assert_eq!(classify_command("pwsh -c Remove-Item -Recurse -Force x"), RiskClass::Destructive);
        // Bare PowerShell removal commands are recognized case-insensitively,
        // including the built-in `ri` alias. Recursive/forced mass removal is
        // destructive; plain single-file removal is still a write.
        assert_eq!(classify_command("Remove-Item -Recurse -Force x"), RiskClass::Destructive);
        assert_eq!(classify_command("remove-item -recurse -force x"), RiskClass::Destructive);
        assert_eq!(classify_command("ri -Recurse -Force x"), RiskClass::Destructive);
        assert_eq!(classify_command("Remove-Item temp.txt"), RiskClass::Write);
    }

}
