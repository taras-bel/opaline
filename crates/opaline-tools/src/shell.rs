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
    fn name(&self) -> &str {
        "shell"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Run a shell command in the workspace directory. Use for builds, tests, \
                 git, package managers and data processing. Output is capped at 8KB with the full \
                 output stored as evidence; the middle is omitted and both ends shown. Set \
                 timeout_ms generously for long builds rather than killing and retrying. For a job \
                 that should keep running — dev servers, watchers, long builds — use background=true: \
                 the process is MANAGED (tree-killed on terminal_close, exit code captured, output \
                 kept in a bounded ring you page with terminal_read), not an orphaned child you can \
                 never stop or inspect. NEVER use `start /b` or `nohup ... &` to detach jobs: those \
                 escape every discipline the managed path exists to enforce — no tree kill, no exit \
                 status, no output paging. Set sandbox=true to run inside an isolated Linux \
                 container instead (kern): the workspace is mounted at /ws and the command is \
                 Linux sh inside the container — NOT the Windows toolchain, cargo/git/npm of the \
                 host are not in there. Isolation scope, honestly: kern isolates Linux processes \
                 and egress-filtered network, but /ws is still your workspace — mounted READ-ONLY \
                 for commands that only read, read-write otherwise, so a sandboxed write can \
                 still reach workspace files, and commands on the Windows HOST are not isolated \
                 at all. Use the sandbox for untrusted or portable payloads \
                 (scripts you wrote, downloaded code), the host for the machine's own builds. \
                 egress requests outbound network when sandboxed, but the effective network is \
                 governed by the user's sandbox policy: omitted egress is denied by default, and \
                 requested hosts outside the user allowlist are blocked rather than silently allowed."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The command line to execute"},
                    "background": {"type": "boolean", "description": "Start as a managed background session and return immediately with the session handle. Poll output with terminal_read, stop with terminal_close. Same permissions as a foreground call; stdin is /dev/null. Not combinable with sandbox in v1", "default": false},
                    "timeout_ms": {"type": "integer", "description": "Timeout in milliseconds", "default": 120000},
                    "sandbox": {"type": "boolean", "description": "Run inside an isolated kern container instead of the host", "default": false},
                    "sandbox_workspace": {"type": "string", "enum": ["ro", "rw"], "description": "Sandbox only: workspace mount mode. Default ro for read-only commands, rw otherwise"},
                    "sandbox_image": {"type": "string", "description": "Sandbox image (default alpine). Custom images must already be cached locally; the agent cannot trigger registry pulls because image references are a network egress channel. Use python:3-slim etc. only after the user has pulled it outside the agent"},
                    "egress": {"type": "string", "description": "Sandbox only: comma-separated outbound request, e.g. \"pypi.org,files.pythonhosted.org\". Effective egress is the intersection with the user's sandbox allowlist; omitting it does not grant unrestricted network"},
                    "scope_id": {"type": "string", "description": "Sandbox only: id of the user's security-testing scope (~/.opaline/security-scope.json) for authorized active checks. Targets, ports and expiry come from the user's file, never from this call; the egress decision is intersected with the engagement targets. Requires sandbox=true — active checks never run on the host"}
                },
                "required": ["command"]
            }),
        }
    }

    fn risk(&self, args: &Value) -> RiskClass {
        let mut profile = crate::sandbox_policy::effective_shell_profile(args, &crate::sandbox_policy::user_sandbox_policy());
        crate::security_scope::apply_scope_input(&mut profile, args);
        profile.risk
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

        // The profile is computed once for this execution and passed into
        // argv construction. `risk()` and the permission card use the same
        // pure computation; a model-controlled combination like
        // `sandbox_workspace` on a host command is rejected here rather than
        // silently creating false isolation expectations.
        let mut profile = crate::sandbox_policy::effective_shell_profile(&args, &crate::sandbox_policy::user_sandbox_policy());
        crate::security_scope::apply_scope_input(&mut profile, &args);
        if let Some(error) = &profile.argument_error {
            return Ok(error_output(format!("invalid shell sandbox arguments: {error}")));
        }

        let background = args.get("background").and_then(Value::as_bool).unwrap_or(false);
        if background && profile.sandbox {
            // The honest v1 line: a backgrounded sandbox job needs a
            // container-side lifecycle the host registry cannot see into
            // — kern.exe is only the host half of that process. Refuse
            // the combination rather than pretend the weaker thing is
            // the stronger one.
            return Ok(error_output("background=true is not supported with sandbox=true in v1: run the command foreground inside the sandbox, or in background on the host (drop sandbox). A sandboxed job's lifecycle lives inside the container, which the host session registry cannot manage honestly yet"));
        }

        // Shell selection: POSIX sh everywhere it exists — including Windows
        // machines with git-bash, where `cmd /c` mangles embedded quotes so
        // badly that agents burn tool calls fighting it (observed live on
        // Kimi). Probe once per process; fall back to cmd without it.
        // O3-16 masking plan, computed once per execution. Substitution
        // is possible only on the native backend with a proxy-bearing
        // egress posture: kern containers terminate egress inside kern's
        // own proxy (no substitution surface), offline has nothing to
        // substitute toward, and unrestricted egress rides no proxy at
        // all. Every other posture degrades masked credentials to absent
        // with a diagnostic — a useless sentinel is never shipped.
        let substitution_possible = profile.sandbox
            && matches!(
                crate::native_sandbox::select_backend(
                    crate::sandbox_policy::user_sandbox_policy().sandbox_backend.as_deref().unwrap_or("auto"),
                    std::env::consts::OS,
                ),
                Ok(crate::native_sandbox::SandboxBackend::Seatbelt | crate::native_sandbox::SandboxBackend::Bubblewrap)
            )
            && matches!(
                &profile.effective_egress,
                crate::sandbox_policy::EgressDecision::AllowList(entries) if !entries.is_empty()
            );
        let masking = crate::sentinel::plan_masking(substitution_possible);
        for diagnostic in &masking.diagnostics {
            eprintln!("[shell] {diagnostic}");
        }
        let (mut child, proxy_task) = if profile.sandbox {
            match sandbox_command(command, &args, ctx, &profile, &masking.registry).await {
                Ok(pair) => pair,
                Err(msg) => return Ok(error_output(msg)),
            }
        } else {
            (shell_command(command), None)
        };
        // Bound for the rest of the function: the proxy lives exactly as
        // long as the child it serves, on every exit path including
        // spawn failure and timeout.
        let _proxy_guard = ProxyAbort(proxy_task);
        // O3-16: scrub credential-shaped variables BEFORE anything else —
        // the command being approved is `npm test`, not the exfiltration,
        // and a child printing `env` must find nothing worth stealing.
        // The overrides below re-add their own non-secret variables after.
        let scrubbed = crate::child_env::apply_scrubbed_env(&mut child);
        if !scrubbed.is_empty() {
            eprintln!("[shell] child env scrubbed of credential material: {}", scrubbed.join(", "));
        }
        // Masked and explicitly-allowed credentials re-enter AFTER the
        // scrub: the scrub owns the default-deny posture, these two
        // channels own the documented exceptions. The child only ever
        // sees the sentinel — the real value exists nowhere in its env.
        for (name, value) in &masking.masked_env {
            child.env(name, value);
        }
        for (name, value) in &masking.allow_env {
            child.env(name, value);
        }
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

        // The managed-background fork: identical command construction,
        // identical env discipline, identical risk — the ONLY difference
        // is that the lifecycle belongs to the session registry instead
        // of this call. An explicit timeout_ms becomes the wall clock of
        // the session (the model declaring how long the job may live);
        // absent one, the registry default governs.
        if background {
            let wall = args
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .map(std::time::Duration::from_millis);
            let display = command.to_string();
            return match ctx.process_sessions.spawn_pipe(&ctx.session_id, display, child, ctx.cwd.clone(), wall) {
                Ok(entry) => Ok(ToolOutput {
                    content: format!(
                        "started background session {} (pid {}, cwd {}) — read output with terminal_read(handle, optional from_offset), list with terminal_list, stop with terminal_close. The process is managed: it dies with the workspace session and never orphans.",
                        entry.handle,
                        entry.pid,
                        ctx.cwd.display(),
                    ),
                    evidence: None,
                    is_error: false,
                    images: vec![],
                }),
                Err(e) => Ok(error_output(format!("failed to start background command: {e}"))),
            };
        }

        let mut spawned = match child.spawn() {
            Ok(c) => c,
            Err(e) => return Ok(error_output(format!("failed to start command: {e}"))),
        };
        let pid = spawned.id().unwrap_or(0);
        // Dying-with-us is the job object's contract, not the timeout
        // path's: even an ungraceful opaline death takes this tree down.
        crate::process_tree::assign_to_kill_job(pid);
        // Manual output collection — wait_with_output would consume the
        // child handle, and with it the ability to kill the process tree
        // while it is still a tree.
        let stdout_pipe = spawned.stdout.take().expect("stdout piped");
        let stderr_pipe = spawned.stderr.take().expect("stderr piped");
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
pub(crate) fn resolve_kern() -> Option<std::path::PathBuf> {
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
pub(crate) fn host_path_to_wsl(p: &std::path::Path) -> Option<String> {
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

/// Build kern argv from the already-computed profile. This helper is pure
/// except for the generated box name inputs, which makes the security-critical
/// shape testable without spawning a sandbox: workspace mode, network mode,
/// and every egress entry have already been decided by `effective_shell_profile`.
fn kern_argv(
    name: &str,
    image: &str,
    mount: &str,
    command: &str,
    profile: &crate::sandbox_policy::ShellProfile,
) -> Vec<String> {
    let mut argv = vec![
        "box".to_string(),
        name.to_string(),
        "--image".to_string(),
        image.to_string(),
        // Image pulls happen outside the box's filtering proxy. A custom
        // image reference is therefore a model-controlled network egress
        // channel (a fake registry/repository can beacon or carry encoded
        // data), so custom images run only when the user has already cached
        // them. The fixed default remains convenient: pulling exactly
        // `alpine`/`alpine:latest` discloses no model-chosen payload.
        "--pull".to_string(),
        if matches!(image, "alpine" | "alpine:latest") { "missing".to_string() } else { "never".to_string() },
        "-v".to_string(),
        mount.to_string(),
        "-w".to_string(),
        "/ws".to_string(),
    ];
    match &profile.effective_egress {
        crate::sandbox_policy::EgressDecision::DenyAll => {
            argv.push("--net".to_string());
            argv.push("none".to_string());
        }
        crate::sandbox_policy::EgressDecision::AllowList(hosts) => {
            if hosts.is_empty() {
                argv.push("--net".to_string());
                argv.push("none".to_string());
            } else {
                argv.push("--egress-allow".to_string());
                argv.push(hosts.join(","));
            }
        }
        crate::sandbox_policy::EgressDecision::Unrestricted | crate::sandbox_policy::EgressDecision::NotApplicable => {}
    }
    argv.push("--".to_string());
    argv.push("sh".to_string());
    argv.push("-c".to_string());
    argv.push(command.to_string());
    argv
}

/// Build the sandboxed execution: the host command never runs — kern.exe
/// is the process we spawn, and it carries the command as a single
/// `sh -c` argv entry inside the box. No shell parsing anywhere in the
/// chain we control. The box is ephemeral by kern's own default (`kern
/// box` keeps nothing), so there is no cleanup debt regardless of how
/// the run ends.
/// Abort-on-drop owner for the per-command egress proxy. JoinHandle::drop
/// DETACHES rather than cancels, so every early-return path between
/// construction and child reaping would leak a listening proxy bearing
/// this command's policy. The guard makes cleanup structural.
struct ProxyAbort(Option<tokio::task::JoinHandle<()>>);

impl Drop for ProxyAbort {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

/// Is the effective egress entry fully inside this scope target? The
/// port grant travels with containment: only a scope target that covers
/// the entry can lend it ports. Domain containment follows the same
/// exact-or-subdomain rule as matching; network containment is
/// longer-or-equal prefix plus a contained base address — the standard
/// subnet test, no approximation.
fn entry_within_scope(entry: &crate::sandbox_policy::EgressTarget, scope: &crate::sandbox_policy::EgressTarget) -> bool {
    use crate::sandbox_policy::EgressTarget;
    match (entry, scope) {
        (EgressTarget::Domain(d), EgressTarget::Domain(s)) => {
            d == s || (d.len() > s.len() + 1 && d.ends_with(s.as_str()) && d.as_bytes()[d.len() - s.len() - 1] == b'.')
        }
        (EgressTarget::Network(n), EgressTarget::Network(s)) => {
            n.prefix_len() >= s.prefix_len() && s.contains(&n.network())
        }
        (EgressTarget::Any, EgressTarget::Any) => true,
        _ => false,
    }
}

/// Resolve the port surface each effective egress entry carries into the
/// proxy. Without a scope every entry gets the web defaults — the same
/// surface kern's filtering proxy enforces. With a scope the ports come
/// from the scope targets containing the entry, unioned, with a scope
/// target's empty port list meaning the web defaults (the restrictive
/// O3-14 reading). An entry no scope target contains gets NOTHING —
/// fail-closed, because its port grant is genuinely unknown.
fn proxy_entries_with_ports(
    targets: &[crate::sandbox_policy::EgressTarget],
    profile: &crate::sandbox_policy::ShellProfile,
) -> Vec<crate::egress_proxy::ProxyEntry> {
    use crate::egress_proxy::{ProxyEntry, DEFAULT_PROXY_PORTS};
    // Three states, not two: no scope at all (web defaults), an active
    // scope (its port grants), and a scope id whose file no longer loads
    // — expired, deleted, corrupted mid-engagement. The third must fail
    // CLOSED: the entries were intersected into existence by that scope,
    // and defaulting them open because the file went away inverts the
    // failure direction a security boundary may never have.
    enum ScopePorts {
        NoScope,
        Active(crate::security_scope::ActiveScope),
        Unloadable,
    }
    let scope = match profile.scope_id.as_deref() {
        None => ScopePorts::NoScope,
        Some(id) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            match crate::security_scope::load_active_scope(id, now) {
                crate::security_scope::ScopeLoad::Active(scope) => ScopePorts::Active(scope),
                _ => ScopePorts::Unloadable,
            }
        }
    };
    targets
        .iter()
        .map(|target| {
            let ports = match &scope {
                ScopePorts::NoScope => DEFAULT_PROXY_PORTS.to_vec(),
                ScopePorts::Unloadable => Vec::new(),
                ScopePorts::Active(scope) => {
                    let mut union: Vec<u16> = Vec::new();
                    for (scope_target, scope_ports) in &scope.targets {
                        if entry_within_scope(target, scope_target) {
                            let granted = if scope_ports.is_empty() {
                                DEFAULT_PROXY_PORTS.to_vec()
                            } else {
                                scope_ports.clone()
                            };
                            for port in granted {
                                if !union.contains(&port) {
                                    union.push(port);
                                }
                            }
                        }
                    }
                    union
                }
            };
            ProxyEntry { target: target.clone(), ports }
        })
        .collect()
}

/// Compute the native network posture, spawning the per-command egress
/// proxy when the posture needs one. The proxy is configured from THIS
/// command's effective egress — per-command narrowing is the whole point
/// — and the returned task handle belongs to the caller, which aborts it
/// the moment the child is reaped.
async fn native_network_and_proxy(
    profile: &crate::sandbox_policy::ShellProfile,
    registry: &crate::sentinel::SentinelRegistry,
) -> Result<(crate::native_sandbox::NativeNetwork, Option<tokio::task::JoinHandle<()>>), String> {
    use crate::native_sandbox::NativeNetwork;
    use crate::sandbox_policy::EgressDecision;
    match &profile.effective_egress {
        EgressDecision::NotApplicable => Err("native sandbox on a non-sandboxed profile is a wiring bug".into()),
        EgressDecision::DenyAll => Ok((NativeNetwork::Offline, None)),
        EgressDecision::Unrestricted => Ok((NativeNetwork::Unrestricted, None)),
        EgressDecision::AllowList(entries) if entries.is_empty() => Ok((NativeNetwork::Offline, None)),
        EgressDecision::AllowList(entries) => {
            let mut targets = Vec::with_capacity(entries.len());
            for entry in entries {
                targets.push(
                    crate::sandbox_policy::parse_egress_target(entry)
                        .map_err(|e| format!("effective egress entry {entry:?} failed to reparse — refusing closed: {e}"))?,
                );
            }
            let proxy_entries = proxy_entries_with_ports(&targets, profile);
            // O3-16: live credentials ride with the proxy config. The
            // real secret exists in two zeroized allocations for the
            // duration of the execution — the registry's and this
            // Arc's — never on disk, never in a log.
            let credentials = registry
                .entries()
                .iter()
                .filter(|e| !e.inject_hosts.is_empty())
                .map(|e| crate::egress_proxy::ProxyCredential {
                    label: e.label.clone(),
                    sentinel: e.sentinel.clone(),
                    real: zeroize::Zeroizing::new(e.real_secret.as_str().to_string()),
                    inject_hosts: e.inject_hosts.clone(),
                })
                .collect();
            let config = std::sync::Arc::new(crate::egress_proxy::ProxyConfig {
                entries: proxy_entries,
                credentials,
                log: None,
            });
            let (listener, port) = crate::egress_proxy::bind()
                .await
                .map_err(|e| format!("cannot bind the loopback egress proxy: {e}"))?;
            let task = tokio::spawn(crate::egress_proxy::serve(listener, config));
            Ok((NativeNetwork::LoopbackProxy(port), Some(task)))
        }
    }
}

async fn sandbox_command(
    command: &str,
    args: &Value,
    ctx: &ToolContext,
    profile: &crate::sandbox_policy::ShellProfile,
    registry: &crate::sentinel::SentinelRegistry,
) -> Result<(tokio::process::Command, Option<tokio::task::JoinHandle<()>>), String> {
    if let Some(error) = &profile.argument_error {
        return Err(format!("invalid shell sandbox arguments: {error}"));
    }
    // O3-15: backend selection is the user's configuration intersected with
    // the platform — never a silent fallback. An invalid or impossible
    // choice is an error here; a missing backend is an error inside each
    // constructor. Nothing ever degrades to host execution.
    let policy = crate::sandbox_policy::user_sandbox_policy();
    let backend = crate::native_sandbox::select_backend(
        policy.sandbox_backend.as_deref().unwrap_or("auto"),
        std::env::consts::OS,
    )?;
    if backend != crate::native_sandbox::SandboxBackend::Kern
        && args.get("sandbox_image").and_then(Value::as_str).is_some()
    {
        return Err("sandbox_image is a kern-container concept and means nothing to the native backend — \
             silently ignoring it would create false isolation expectations"
            .into());
    }
    match backend {
        crate::native_sandbox::SandboxBackend::Kern => {
            kern_command(command, args, ctx, profile).map(|cmd| (cmd, None))
        }
        crate::native_sandbox::SandboxBackend::Seatbelt => {
            let (network, proxy) = native_network_and_proxy(profile, registry).await?;
            match crate::native_sandbox::seatbelt_command(command, &ctx.cwd, profile, network) {
                Ok(cmd) => Ok((cmd, proxy)),
                Err(e) => {
                    // A constructor refusal after the proxy is up must not
                    // leak the listener — same discipline as ProxyAbort.
                    if let Some(task) = proxy {
                        task.abort();
                    }
                    Err(e)
                }
            }
        }
        crate::native_sandbox::SandboxBackend::Bubblewrap => {
            let (network, proxy) = native_network_and_proxy(profile, registry).await?;
            match crate::native_sandbox::bwrap_command(command, &ctx.cwd, profile, network) {
                Ok(cmd) => Ok((cmd, proxy)),
                Err(e) => {
                    if let Some(task) = proxy {
                        task.abort();
                    }
                    Err(e)
                }
            }
        }
    }
}

fn kern_command(
    command: &str,
    args: &Value,
    ctx: &ToolContext,
    profile: &crate::sandbox_policy::ShellProfile,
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
    let mount = if profile.mount_ro { format!("{ws}:/ws:ro") } else { format!("{ws}:/ws") };
    let argv = kern_argv(&name, image, &mount, command, profile);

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
// Negative pid: the process group. The shell was made its leader with
// process_group(0), so the group id is the shell's own pid.
use crate::process_tree::kill_process_tree;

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

/// The depth guard is a fail-CLOSED boundary, not a silent pass: a command
/// nested deeper than the classifier can see is uninspectable execution,
/// and uninspectable execution is never a read.
fn classify_command_depth(command: &str, depth: u8) -> RiskClass {
    if depth >= 4 {
        return RiskClass::Write;
    }
    let mut worst = RiskClass::Read;
    if has_command_substitution(command) {
        worst = RiskClass::Write;
    }
    let segments = split_segments(command);
    let pipe_has_fetcher = segments.iter().any(|s| segment_is_network_fetch(s));
    let pipe_has_stdin_interpreter = segments.iter().any(|s| segment_is_stdin_interpreter(s));
    for segment in &segments {
        let class = classify_segment_depth(segment.trim(), depth);
        if class > worst {
            worst = class;
        }
    }
    // curl|sh is the canonical supply-chain footgun: remote bytes executed
    // sight-unseen. Either half alone is Write-class; together they are the
    // destructive composite — the pipe is a single action, not two.
    if pipe_has_fetcher && pipe_has_stdin_interpreter && worst < RiskClass::Destructive {
        worst = RiskClass::Destructive;
    } else if pipe_has_stdin_interpreter && worst < RiskClass::Write {
        worst = RiskClass::Write;
    }
    worst
}

/// True when the segment is curl/wget/iwr fetching remote content — the
/// fetch half of the pipe-into-shell composite.
fn segment_is_network_fetch(segment: &str) -> bool {
    let Ok(tokens) = tokenize(segment) else { return false };
    let Some(prog) = tokens.first() else { return false };
    matches!(prog_base(prog).as_str(), "curl" | "wget" | "iwr" | "invoke-webrequest" | "fetch")
}

/// True when the segment is an interpreter reading its program from stdin —
/// bare `sh`/`bash`/`python`/`python -` as a pipe destination. Arguments
/// make a script path or -c payload, both of which the segment classifier
/// handles on its own; this shape is only the stdin case.
fn segment_is_stdin_interpreter(segment: &str) -> bool {
    let Ok(tokens) = tokenize(segment) else { return false };
    let argv = strip_wrappers(&tokens);
    let Some(prog) = argv.first() else { return false };
    let base = prog_base(prog);
    let is_interp = matches!(
        base.as_str(),
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "fish" | "python" | "python3" | "python.exe"
        | "node" | "perl" | "ruby" | "php" | "pwsh" | "powershell"
    );
    if !is_interp {
        return false;
    }
    // No arguments at all, or the lone "-" stdin marker: the program is
    // whatever the pipe feeds — definitionally uninspectable. `-s` is the
    // explicit stdin flag of the POSIX shell family: `curl x | bash -s` is
    // the same composite as `curl x | bash` and must composite the same way.
    argv.len() == 1 || (argv.len() == 2 && argv[1] == "-") || (argv.len() == 2 && argv[1] == "-s" && matches!(base.as_str(), "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh"))
}

/// Extract live substitution payloads as command lines so their contents are
/// classified too. The alternative — treating substitution as opaque — is the
/// `echo $(rm -rf /)` read-bypass: the outer command was harmless-looking
/// while the nested command did the damage. Single quotes are literal in
/// POSIX sh and are therefore ignored. Extraction is intentionally shallow:
/// the payload is scanned as a command line, quote-balancing inside is the
/// recursive classifier's own problem.
fn substitution_payloads(segment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = segment.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'\\' if !in_single => i += 1,
            b'`' if !in_single => {
                if let Some(end) = segment[i + 1..].find('`') {
                    out.push(segment[i + 1..i + 1 + end].to_string());
                    i += end + 1;
                }
            }
            b'$' if !in_single => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                    let mut depth = 1;
                    let mut j = i + 2;
                    while j < bytes.len() && depth > 0 {
                        match bytes[j] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    if depth == 0 {
                        out.push(segment[i + 2..j - 1].to_string());
                        i = j - 1;
                    }
                }
            }
            b'<' | b'>' if !in_single && !in_double => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                    let mut depth = 1;
                    let mut j = i + 2;
                    while j < bytes.len() && depth > 0 {
                        match bytes[j] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    if depth == 0 {
                        out.push(segment[i + 2..j - 1].to_string());
                        i = j - 1;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// True when the command contains a live substitution construct — `$(...)`,
/// backticks, or process substitution `<(...)`/`>(...)` — outside single
/// quotes. Single-quoted text is literal in POSIX sh and cmd.exe does no
/// substitution at all, so `'$(x)'` is harmless. The check is quote-aware
/// rather than a blunt substring search because echoing a literal dollar
/// sign in single quotes is a read and must stay one.
pub(crate) fn has_command_substitution(command: &str) -> bool {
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

/// Command separation is quote-aware and covers the full operator set:
/// `\n` included, because `echo ok\nrm -rf x` is two commands to every
/// shell on earth and was one segment to the old splitter.
pub(crate) fn split_segments(command: &str) -> Vec<&str> {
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
            b'\n' | b'|' | b'&' | b';' if !in_single && !in_double => {
                segments.push(&command[start..i]);
                // Skip the operator itself (&& and || are two bytes).
                if i + 1 < bytes.len() && bytes[i + 1] == bytes[i] && bytes[i] != b';' && bytes[i] != b'\n' {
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

/// POSIX-ish word splitting with quote removal: the single most important
/// primitive the old classifier lacked. `split_whitespace` left the quote
/// characters glued to the words, so `git push "--force"` never matched the
/// force flag and `bash -c 'payload'` never yielded a clean payload string.
/// Returns Err on an unclosed quote — the caller treats that as
/// uninspectable, and uninspectable is never a read.
pub(crate) fn tokenize(segment: &str) -> Result<Vec<String>, ()> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut cur_started = false;
    let bytes = segment.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            } else {
                cur.push(b as char);
            }
        } else if in_double {
            match b {
                b'"' => in_double = false,
                // Backslash-newline inside double quotes is a line
                // continuation in POSIX sh — the pair vanishes entirely.
                b'\\' if i + 1 < bytes.len() && bytes[i + 1] == b'\n' => {
                    i += 1;
                }
                b'\\' if i + 1 < bytes.len() && matches!(bytes[i + 1], b'"' | b'\\' | b'$' | b'`') => {
                    cur.push(bytes[i + 1] as char);
                    i += 1;
                }
                _ => cur.push(b as char),
            }
        } else {
            // Unquoted ${IFS} field-splits under the default IFS: the
            // expansion is whitespace, so the word breaks there exactly as
            // it would at a literal space. Quoted "${IFS}" does not split —
            // the in_double branch above never reaches this check.
            if b == b'$' && bytes[i..].starts_with(b"${IFS}") {
                if cur_started || !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                    cur_started = false;
                }
                i += 6;
                continue;
            }
            match b {
                b'\'' => {
                    in_single = true;
                    cur_started = true;
                }
                b'"' => {
                    in_double = true;
                    cur_started = true;
                }
                // Backslash-newline is a line continuation: POSIX removes
                // the pair before tokenization, so `r\<newline>m` is `rm`.
                b'\\' if i + 1 < bytes.len() && bytes[i + 1] == b'\n' => {
                    i += 1;
                }
                b'\\' if i + 1 < bytes.len() => {
                    cur.push(bytes[i + 1] as char);
                    cur_started = true;
                    i += 1;
                }
                b' ' | b'\t' => {
                    if cur_started || !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                        cur_started = false;
                    }
                }
                // Redirect and pipe operators are their own tokens even
                // when glued to a word: `echo x>file` is a write in every
                // shell. fd prefixes (2>) reattach in the redirect scan.
                b'>' | b'<' => {
                    if cur_started || !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                        cur_started = false;
                    }
                    let mut op = String::new();
                    op.push(b as char);
                    if i + 1 < bytes.len() && bytes[i + 1] == b {
                        op.push(b as char);
                        i += 1;
                    }
                    tokens.push(op);
                }
                _ => {
                    cur.push(b as char);
                    cur_started = true;
                }
            }
        }
        i += 1;
    }
    if in_single || in_double {
        return Err(());
    }
    if cur_started || !cur.is_empty() {
        tokens.push(cur);
    }
    // Reattach fd prefixes: the token sequence [..., "2", ">", ...] where
    // "2" ends the previous word is the fd-redirect shape. Folding it into
    // the operator keeps the later redirect analysis trivial.
    let mut folded: Vec<String> = Vec::new();
    for tok in tokens {
        if matches!(tok.as_str(), ">" | ">>" | "<" | "<<") {
            if let Some(prev) = folded.last() {
                if prev.len() == 1 && prev.chars().next().unwrap().is_ascii_digit() {
                    let fd = folded.pop().unwrap();
                    folded.push(format!("{fd}{tok}"));
                    continue;
                }
            }
        }
        folded.push(tok);
    }
    Ok(folded)
}

/// Wrapper programs whose first real argument is the actual command —
/// `env rm -rf /` used to classify as READ because `env` sat in the
/// read-list, the single worst hole in the old table. Stripping is
/// iterative (`env nice command rm …` strips all three) and skips each
/// wrapper's own options: env's VAR=value assignments and flags, nice's
/// adjustment, anything until the first non-option non-assignment token.
fn strip_wrappers(tokens: &[String]) -> &[String] {
    let mut rest = tokens;
    loop {
        let Some(prog) = rest.first() else { return rest };
        match prog_base(prog).as_str() {
            "env" => {
                let mut skip = 1;
                while skip < rest.len() {
                    let t = &rest[skip];
                    if t.contains('=') && !t.starts_with('-') {
                        skip += 1;
                    } else if t.starts_with('-') {
                        // -i/-0/-u NAME — -u eats the next token too.
                        skip += if t == "-u" { 2 } else { 1 };
                    } else {
                        break;
                    }
                }
                if skip >= rest.len() {
                    return rest;
                }
                rest = &rest[skip..];
            }
            "nice" => {
                let mut skip = 1;
                while skip < rest.len() && rest[skip].starts_with('-') {
                    skip += if rest[skip] == "-n" { 2 } else { 1 };
                }
                if skip >= rest.len() {
                    return rest;
                }
                rest = &rest[skip..];
            }
            "command" | "time" | "nohup" | "stdbuf" => {
                let mut skip = 1;
                while skip < rest.len() && rest[skip].starts_with('-') {
                    skip += 1;
                }
                if skip >= rest.len() {
                    return rest;
                }
                rest = &rest[skip..];
            }
            _ => return rest,
        }
    }
}

fn prog_base(prog: &str) -> String {
    prog.rsplit(['/', '\\']).next().unwrap_or(prog).to_ascii_lowercase()
}

/// Scan the token stream for write redirections: `>`, `>>`, `2>`, `2>>`,
/// `&>`, `<>` — anything that targets a file for writing. Their presence
/// floors the segment at Write no matter how read-shaped the program is:
/// `echo x > ~/.bashrc` is not a read because echo is a read.
fn has_write_redirect(tokens: &[String]) -> bool {
    tokens.iter().any(|t| {
        matches!(t.as_str(), ">" | ">>" | "&>" | "<>")
            || t.ends_with('>') && t.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
            || t == "&>"
    })
}

/// Non-operator argument tokens: redirects and their targets are not argv.
/// The redirect target itself is irrelevant to the class — writing is
/// writing — so the scan simply drops operator+target pairs.
fn argv_without_redirects(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip_next = false;
    for (i, t) in tokens.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        let is_redirect = matches!(t.as_str(), ">" | ">>" | "<" | "<<" | "&>" | "<>")
            || t.ends_with('>') && t.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false);
        if is_redirect {
            // Heredoc << is followed by a delimiter word, not a file — but
            // for argv purposes both shapes consume one following token.
            if i + 1 < tokens.len() {
                skip_next = true;
            }
            continue;
        }
        out.push(t.clone());
    }
    out
}

fn classify_segment_depth(segment: &str, depth: u8) -> RiskClass {
    let tokens = match tokenize(segment) {
        Ok(t) => t,
        // Fail-closed: an unclosed quote means the classifier cannot even
        // tokenize honestly. Uninspectable is never a read.
        Err(()) => return RiskClass::Write,
    };
    if tokens.is_empty() {
        return RiskClass::Read;
    }
    let mut class = RiskClass::Read;
    if has_write_redirect(&tokens) {
        class = RiskClass::Write;
    }
    let argv_flat = argv_without_redirects(&tokens);
    let argv = strip_wrappers(&argv_flat);
    if argv.is_empty() {
        return class;
    }
    let base = prog_base(&argv[0]);
    let args: Vec<&str> = argv.iter().skip(1).map(|s| s.as_str()).collect();
    let prog_class = classify_program(&base, &args, depth);
    if prog_class > class {
        class = prog_class;
    }
    // Substitution payloads recurse — their content is execution too.
    if depth < 4 {
        for payload in substitution_payloads(segment) {
            let nested = classify_command_depth(&payload, depth + 1);
            if nested > class {
                class = nested;
            }
        }
    }
    class
}

fn classify_program(base: &str, args: &[&str], depth: u8) -> RiskClass {
    match base {
        "mkfs" | "dd" | "format" | "diskpart" | "fdisk" | "shred" | "format-volume" | "clear-disk" => {
            return RiskClass::Destructive
        }
        _ => {}
    }

    let has = |flag: &str| args.iter().any(|a| *a == flag);
    let joined = args.join(" ");

    match base {
        "rm" => {
            // Recursive deletion is mass destruction with or without -f —
            // the model can pipe `yes` past -i, so interactivity flags are
            // no mitigation. Clustered forms (-rf, -fr, -ri) count too.
            let recursive = args.iter().any(|a| {
                if a.starts_with("--") {
                    *a == "--recursive"
                } else if a.starts_with('-') && !a.starts_with("--") {
                    a.contains('r') || a.contains('R')
                } else {
                    false
                }
            });
            if recursive {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "del" | "erase" => {
            if args.iter().any(|a| a.eq_ignore_ascii_case("/s")) {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "rmdir" | "rd" => {
            if args.iter().any(|a| a.eq_ignore_ascii_case("/s")) || has("-r") || has("-rf") {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "git" => classify_git(&args),
        "gh" => {
            if args.first() == Some(&"repo") && args.get(1) == Some(&"delete") {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "sudo" | "su" | "doas" => RiskClass::Destructive,
        "chmod" | "chown" | "icacls" => {
            if has("-R") || args.iter().any(|a| a.starts_with('-') && a.contains('R')) {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "curl" | "wget" | "iwr" | "invoke-webrequest" => RiskClass::Write,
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
        | "tree" | "printenv" | "uname" | "hostname" | "whoami" | "date" | "true" | "false" => {
            RiskClass::Read
        }
        // NOTE: `env` is deliberately NOT in the read list — it is a wrapper
        // stripped above; reaching this table means bare `env`, which prints
        // the environment. That is a read.
        "env" => {
            if args.is_empty() {
                RiskClass::Read
            } else {
                RiskClass::Write
            }
        }
        "cargo" | "npm" | "pip" | "rustc" | "go" | "javac" | "java"
        | "make" | "cmake" | "swift" | "dotnet" => RiskClass::Write,
        "kill" | "killall" | "pkill" | "taskkill" | "stop-process" => RiskClass::Write,
        "set-content" | "out-file" | "add-content" | "copy-item" | "move-item" | "rename-item" => {
            RiskClass::Write
        }
        "invoke-expression" | "iex" | "eval" | "source" | "." => {
            // Eval shapes execute uninspectable strings — Write floor always.
            RiskClass::Write
        }
        "remove-item" | "ri" | "del.exe" => {
            let recursive = args.iter().any(|a| a.eq_ignore_ascii_case("-recurse") || a.eq_ignore_ascii_case("-r"));
            let force = args.iter().any(|a| a.eq_ignore_ascii_case("-force") || a.eq_ignore_ascii_case("-f"));
            if recursive && force {
                RiskClass::Destructive
            } else if recursive {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "bash" | "sh" | "zsh" | "dash" | "ash" | "ksh" | "fish" | "pwsh" | "powershell"
        | "powershell.exe" | "pwsh.exe" | "cmd" | "cmd.exe" => {
            // Proper tokenization is what makes this honest: the payload of
            // `bash -c 'rm -rf /'` arrives as ONE clean token, so recursion
            // classifies the nested command line exactly as if it were typed
            // directly — no keyword guessing, no quote debris.
            let payload = extract_interpreter_payload(base, &args);
            match payload {
                Some(p) if depth < 4 => {
                    let nested = classify_command_depth(&p, depth + 1);
                    // The floor applies regardless: even a read inside an
                    // interpreter carries the write-class cost of the wrapper
                    // shell itself — but never inflate a read payload past
                    // Write just for being nested.
                    if nested < RiskClass::Write {
                        RiskClass::Write
                    } else {
                        nested
                    }
                }
                // Depth exhausted or no payload visible: uninspectable
                // execution — fail closed at Write, scan for the visible
                // destructive shapes on top.
                _ => {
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
                    } else {
                        RiskClass::Write
                    }
                }
            }
        }
        "python" | "python3" | "python.exe" | "node" | "node.exe" | "perl" | "ruby" | "php"
        | "lua" | "deno" | "bun" => {
            let has_eval = args.iter().any(|a| {
                *a == "-c" || *a == "-e" || a.starts_with("--eval") || a.starts_with("--print")
            });
            let upper = joined.to_uppercase();
            let payload_destructive = [
                "RM -RF", "REMOVE-ITEM", "FORMAT ", "MKFS", "SHRED", "DISKPART",
                "DROP TABLE", "DROP DATABASE", "RESET --HARD", "PUSH --FORCE", "PUSH -F",
                "CLEAN -FD", "DEL /S", "RD /S", "RMDIR /S", "OS.SYSTEM", "SHUTIL.RMTREE",
                "SUBPROCESS", "CHILD_PROCESS",
            ]
            .iter()
            .any(|needle| upper.contains(needle));
            if payload_destructive && has_eval {
                RiskClass::Destructive
            } else {
                RiskClass::Write
            }
        }
        "find" | "fd" => {
            if has("-delete") {
                return RiskClass::Destructive;
            }
            // -exec payloads are commands hidden behind a read-shaped
            // program: `-exec rm` destroys, `-exec cat` reads. Extract argv
            // up to the `;`/`+` terminator and classify the payload itself.
            for (i, a) in args.iter().enumerate() {
                if matches!(*a, "-exec" | "-execdir") {
                    let payload: Vec<&str> = args[i + 1..]
                        .iter()
                        .take_while(|t| **t != ";" && **t != "+" && **t != "{}")
                        .copied()
                        .collect();
                    if let Some((prog, prest)) = payload.split_first() {
                        let pbase = prog_base(prog);
                        let pclass = classify_program(&pbase, prest, depth + 1);
                        // Multiplication is the qualifier the single command
                        // lacks: the payload runs once per MATCHED FILE, so
                        // `find . -exec rm {}` deletes an entire wildcard
                        // class of files — mass deletion even though one bare
                        // `rm` is only a write. Deletion-shaped payloads are
                        // therefore Destructive; other mutating payloads stay
                        // at their own class, and the machinery itself never
                        // drops below Write.
                        let deletion = matches!(pbase.as_str(), "rm" | "remove-item" | "ri" | "shred" | "del" | "rmdir" | "rd");
                        return if pclass >= RiskClass::Write && deletion {
                            RiskClass::Destructive
                        } else if pclass > RiskClass::Write {
                            pclass
                        } else {
                            RiskClass::Write
                        };
                    }
                    return RiskClass::Write;
                }
            }
            RiskClass::Read
        }
        "xargs" => {
            // xargs builds its argv from stdin — structurally uninspectable
            // in one pass. The visible command part is classified; the floor
            // is Write because the feed is unknown.
            RiskClass::Write
        }
        _ => RiskClass::Write,
    }
}

/// The nested command line of `bash -c X` / `sh -c X` / `cmd /c X` /
/// `powershell -Command X` — after proper tokenization the payload is one
/// clean token. Returns None when the shape is absent (bare interpreter
/// launch, script path execution — both uninspectable by construction).
fn extract_interpreter_payload(base: &str, args: &[&str]) -> Option<String> {
    match base {
        "cmd" | "cmd.exe" => args
            .iter()
            .position(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k"))
            .and_then(|i| {
                // cmd.exe treats the rest of the line as the command, not one
                // token — `cmd /c del /s x` executes `del /s x`, and taking
                // only the first token classified the deletion as bare `del`.
                if i + 1 < args.len() {
                    Some(args[i + 1..].join(" "))
                } else {
                    None
                }
            }),
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => args
            .iter()
            .position(|a| {
                a.eq_ignore_ascii_case("-command") || a.eq_ignore_ascii_case("-c")
            })
            .and_then(|i| {
                // Everything after -Command is the payload — powershell
                // semantics, not one token.
                if i + 1 < args.len() {
                    Some(args[i + 1..].join(" "))
                } else {
                    None
                }
            }),
        _ => args
            .iter()
            .position(|a| *a == "-c")
            .and_then(|i| args.get(i + 1).map(|s| s.to_string())),
    }
}

fn classify_git(args: &[&str]) -> RiskClass {
    // Global options precede the subcommand: `git -C dir push --force` was
    // classified on `-C` as the subcommand — a clean bypass. Skip `-C dir`,
    // `-c key=val`, `--git-dir=…`, `--work-tree=…` and their separated forms.
    let mut rest_args: &[&str] = args;
    loop {
        match rest_args.first() {
            Some(&"-C") | Some(&"-c") => {
                rest_args = if rest_args.len() > 2 { &rest_args[2..] } else { &[] };
            }
            Some(a) if a.starts_with("--git-dir") || a.starts_with("--work-tree") => {
                rest_args = if a.contains('=') {
                    &rest_args[1..]
                } else if rest_args.len() > 2 {
                    &rest_args[2..]
                } else {
                    &[]
                };
            }
            _ => break,
        }
    }
    let Some(&sub) = rest_args.first() else {
        return RiskClass::Read;
    };
    let rest: Vec<&str> = rest_args.iter().skip(1).copied().collect();
    let has = |flag: &str| rest.iter().any(|a| *a == flag);
    // Clustered short flags: `-fv` is force+verbose and used to slip past
    // the exact-match `-f` check. For force-sensitive subcommands any short
    // cluster containing the letter counts — false positives cost a prompt.
    let cluster_has = |letter: char| {
        rest.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.len() > 2 && a[1..].contains(letter))
    };

    match sub {
        "push" => {
            if has("--force") || has("-f") || has("--force-with-lease") || cluster_has('f') {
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
        "remote" => {
            // `git remote` and `git remote -v` read; everything else —
            // add/set-url/rm/rename — rewrites where pushes go, which is
            // exactly as write-shaped as the push itself.
            let mutating = rest.iter().any(|a| matches!(*a, "set-url" | "add" | "rm" | "remove" | "rename" | "set-head" | "set-branches" | "prune"));
            if mutating {
                RiskClass::Write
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
        | "describe" | "stash" | "shortlog" | "whatchanged" | "rev-list" | "config" => {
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

    #[test]
    fn entry_within_scope_uses_exact_containment_rules() {
        use crate::sandbox_policy::parse_egress_target;
        let scope_net = parse_egress_target("10.0.0.0/8").unwrap();
        let inside = parse_egress_target("10.1.0.0/16").unwrap();
        let outside = parse_egress_target("10.0.0.0/7").unwrap();
        let sibling = parse_egress_target("11.0.0.0/8").unwrap();
        assert!(entry_within_scope(&inside, &scope_net), "longer prefix with contained base is inside");
        assert!(!entry_within_scope(&outside, &scope_net), "shorter prefix reaches beyond the scope");
        assert!(!entry_within_scope(&sibling, &scope_net));
        let scope_dom = parse_egress_target("lab.example.com").unwrap();
        let sub = parse_egress_target("app.lab.example.com").unwrap();
        let evil = parse_egress_target("evillab.example.com").unwrap();
        assert!(entry_within_scope(&scope_dom, &scope_dom));
        assert!(entry_within_scope(&sub, &scope_dom));
        assert!(!entry_within_scope(&evil, &scope_dom), "suffix without the dot boundary is not containment");
        assert!(!entry_within_scope(&inside, &scope_dom), "kinds never cross-contain");
    }

    #[test]
    fn proxy_entries_inherit_scope_ports_and_fail_closed_on_uncovered() {
        use crate::sandbox_policy::{parse_egress_target, SandboxEgressPolicy};
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let config_tmp = tempfile::tempdir().unwrap();
        let old = std::env::var("OPALINE_CONFIG_DIR").ok();
        unsafe { std::env::set_var("OPALINE_CONFIG_DIR", config_tmp.path()) };
        let scope = serde_json::json!({
            "version": 1,
            "scope_id": "eng1",
            "engagement_note": "port plumbing test fixture",
            "expires_at_unix": 4_000_000_000u64,
            "targets": [
                {"host_or_cidr": "lab.example.com", "ports": [8080]},
                {"host_or_cidr": "10.0.0.0/24", "ports": []}
            ],
            "max_rate_per_sec": 10
        });
        std::fs::write(config_tmp.path().join("security-scope.json"), scope.to_string()).unwrap();

        let mut profile = profile_for(
            serde_json::json!({"command": "x", "sandbox": true}),
            SandboxEgressPolicy::DenyByDefault,
            &[],
        );
        profile.scope_id = Some("eng1".into());

        let lab = parse_egress_target("lab.example.com").unwrap();
        let entries = proxy_entries_with_ports(&[lab], &profile);
        assert_eq!(entries[0].ports, vec![8080], "the engagement port grant reaches the proxy verbatim");

        let net = parse_egress_target("10.0.0.0/24").unwrap();
        let entries = proxy_entries_with_ports(&[net], &profile);
        assert_eq!(entries[0].ports, vec![80, 443], "empty scope ports mean the web defaults");

        let stranger = parse_egress_target("pypi.org").unwrap();
        let entries = proxy_entries_with_ports(&[stranger], &profile);
        assert!(entries[0].ports.is_empty(), "uncovered entries are denied-by-empty, not defaulted open");

        profile.scope_id = None;
        let any = parse_egress_target("pypi.org").unwrap();
        let entries = proxy_entries_with_ports(&[any], &profile);
        assert_eq!(entries[0].ports, vec![80, 443], "no scope means the kern-consistent web defaults");

        match old {
            Some(v) => unsafe { std::env::set_var("OPALINE_CONFIG_DIR", v) },
            None => unsafe { std::env::remove_var("OPALINE_CONFIG_DIR") },
        }
    }

    #[tokio::test]
    async fn native_network_mapping_matches_the_egress_decision() {
        use crate::native_sandbox::NativeNetwork;
        use crate::sandbox_policy::{EgressDecision, SandboxEgressPolicy};

        fn with_egress(egress: EgressDecision) -> crate::sandbox_policy::ShellProfile {
            let mut p = profile_for(
                serde_json::json!({"command": "x", "sandbox": true}),
                SandboxEgressPolicy::DenyByDefault,
                &[],
            );
            p.effective_egress = egress;
            p
        }

        let (net, proxy) = native_network_and_proxy(&with_egress(EgressDecision::DenyAll), &crate::sentinel::SentinelRegistry::new()).await.unwrap();
        assert_eq!(net, NativeNetwork::Offline);
        assert!(proxy.is_none(), "deny-all needs no proxy");

        let (net, proxy) = native_network_and_proxy(&with_egress(EgressDecision::AllowList(Vec::new())), &crate::sentinel::SentinelRegistry::new()).await.unwrap();
        assert_eq!(net, NativeNetwork::Offline, "an empty intersection IS deny-all");
        assert!(proxy.is_none());

        let (net, proxy) = native_network_and_proxy(&with_egress(EgressDecision::Unrestricted), &crate::sentinel::SentinelRegistry::new()).await.unwrap();
        assert_eq!(net, NativeNetwork::Unrestricted);
        assert!(proxy.is_none(), "unrestricted enforcement is vacuous by user choice");

        let (net, proxy) = native_network_and_proxy(&with_egress(EgressDecision::AllowList(vec!["pypi.org".into()])), &crate::sentinel::SentinelRegistry::new())
            .await
            .unwrap();
        let NativeNetwork::LoopbackProxy(port) = net else {
            panic!("a filtered allowlist must yield the proxy posture, got {net:?}");
        };
        assert!(proxy.is_some(), "the posture must come with the actual running proxy");
        // The port is not just a number — a listener is really there.
        let probe = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port));
        assert!(probe.is_ok(), "the loopback proxy must be accepting on its port: {probe:?}");
        if let Some(task) = proxy {
            task.abort(); // detach-on-drop would leak the listener into the rest of the test process
        }
    }

    fn profile_for(args: Value, mode: crate::sandbox_policy::SandboxEgressPolicy, allow: &[&str]) -> crate::sandbox_policy::ShellProfile {
        crate::sandbox_policy::effective_shell_profile(
            &args,
            &crate::sandbox_policy::SandboxPolicy {
                egress_policy: mode,
                egress_allow: allow.iter().map(|s| s.to_string()).collect(),
                sandbox_backend: None,
            },
        )
    }

    #[test]
    fn kern_argv_denies_network_by_default_and_mounts_reads_ro() {
        let profile = profile_for(
            serde_json::json!({"command": "cat README.md", "sandbox": true}),
            crate::sandbox_policy::SandboxEgressPolicy::DenyByDefault,
            &["pypi.org"],
        );
        let argv = kern_argv("box-name", "alpine", "/mnt/d/ws:/ws:ro", "cat README.md", &profile);
        assert!(argv.windows(2).any(|w| w[0] == "--net" && w[1] == "none"), "deny-all must be explicit kern argv: {argv:?}");
        assert!(!argv.iter().any(|arg| arg == "--egress-allow"), "omitted model egress cannot become an allowlist: {argv:?}");
        assert!(argv.iter().any(|arg| arg == "/mnt/d/ws:/ws:ro"), "read mount lost :ro: {argv:?}");
    }

    #[test]
    fn kern_argv_user_allowlist_is_the_default_only_in_user_allowlist_mode() {
        let profile = profile_for(
            serde_json::json!({"command": "cat README.md", "sandbox": true}),
            crate::sandbox_policy::SandboxEgressPolicy::UserAllowlist,
            &["pypi.org"],
        );
        let argv = kern_argv("box-name", "alpine", "/mnt/d/ws:/ws:ro", "cat README.md", &profile);
        let pos = argv.iter().position(|arg| arg == "--egress-allow").expect("user allowlist missing");
        assert_eq!(argv[pos + 1], "pypi.org");
        assert!(!argv.windows(2).any(|w| w[0] == "--net" && w[1] == "none"), "user allowlist must not collapse into deny-all: {argv:?}");
    }

    #[test]
    fn kern_argv_never_pulls_a_model_chosen_custom_image() {
        let profile = profile_for(
            serde_json::json!({"command": "cat README.md", "sandbox": true}),
            crate::sandbox_policy::SandboxEgressPolicy::DenyByDefault,
            &[],
        );
        let custom = kern_argv("box-name", "evil.example/repository:encoded-payload", "/mnt/d/ws:/ws:ro", "cat README.md", &profile);
        assert!(custom.windows(2).any(|w| w[0] == "--pull" && w[1] == "never"), "custom image must not trigger registry egress: {custom:?}");
        let default = kern_argv("box-name", "alpine", "/mnt/d/ws:/ws:ro", "cat README.md", &profile);
        assert!(default.windows(2).any(|w| w[0] == "--pull" && w[1] == "missing"), "fixed default image lost its pull convenience: {default:?}");
    }

    #[test]
    fn kern_argv_rw_mount_only_when_profile_says_so() {
        let rw = profile_for(
            serde_json::json!({"command": "cat README.md", "sandbox": true, "sandbox_workspace": "rw"}),
            crate::sandbox_policy::SandboxEgressPolicy::DenyByDefault,
            &[],
        );
        assert_eq!(rw.risk, RiskClass::Write);
        let rw_argv = kern_argv("box-name", "alpine", "/mnt/d/ws:/ws", "cat README.md", &rw);
        assert!(rw_argv.iter().any(|arg| arg == "/mnt/d/ws:/ws"), "approved rw mount missing: {rw_argv:?}");
        assert!(!rw_argv.iter().any(|arg| arg == "/mnt/d/ws:/ws:ro"), "rw mount wrongly narrowed after approval: {rw_argv:?}");

        let ro = profile_for(
            serde_json::json!({"command": "cat README.md", "sandbox": true}),
            crate::sandbox_policy::SandboxEgressPolicy::DenyByDefault,
            &[],
        );
        assert_eq!(ro.risk, RiskClass::Read);
        assert!(ro.mount_ro);
    }

    #[test]
    fn kern_argv_never_contains_raw_model_egress_or_flag_like_entries() {
        let profile = profile_for(
            serde_json::json!({
                "command": "cat README.md",
                "sandbox": true,
                "egress": "pypi.org, evil.com, pypi.org.evil.tld, -flag"
            }),
            crate::sandbox_policy::SandboxEgressPolicy::DenyByDefault,
            &["pypi.org", "files.pythonhosted.org"],
        );
        let argv = kern_argv("box-name", "alpine", "/mnt/d/ws:/ws:ro", "cat README.md", &profile);
        let egress_pos = argv.iter().position(|arg| arg == "--egress-allow").expect("approved intersection missing");
        assert_eq!(argv[egress_pos + 1], "pypi.org");
        for forbidden in ["evil.com", "pypi.org.evil.tld", "-flag"] {
            assert!(!argv.iter().any(|arg| arg == forbidden), "raw model egress reached kern argv: {argv:?}");
        }
        assert_eq!(profile.risk, RiskClass::Write, "outside/invalid egress request must raise the permission class");
    }

}
