//! O3-15 slice 1 — pure generators for the native OS sandbox backends:
//! macOS Seatbelt (SBPL profile text) and Linux bubblewrap (argv). Both
//! consume the already-computed `ShellProfile` from O3-13 — this module
//! never reclassifies commands, it only renders the OS mechanism the
//! profile implies.
//!
//! Verification honesty: these generators are unit-tested offline against
//! their security invariants. Actual sandbox execution is wired per-OS and
//! verified by live smoke tests on macOS/Linux — a Windows dev machine can
//! prove the argv/profile shapes, never the kernel enforcement.

use crate::sandbox_policy::ShellProfile;

// ---------- Backend selection ----------

/// Where a sandboxed command can actually run. `Kern` is the Windows/WSL2
/// path that already exists; the other two are the O3-15 natives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxBackend {
    Kern,
    Seatbelt,
    Bubblewrap,
}

/// Resolve the backend from the user configuration and the platform.
/// `auto` picks the platform default: Windows → kern, macOS → sandbox-exec,
/// Linux → bubblewrap. `native` demands the platform native backend and is
/// an honest error on Windows — per the spec there is no native Windows
/// backend in scope (kern already covers Windows without admin rights),
/// and silently substituting anything else would be exactly the silent
/// host fallback this item forbids.
pub fn select_backend(config: &str, os: &str) -> Result<SandboxBackend, String> {
    let native = |os: &str| match os {
        "macos" => Ok(SandboxBackend::Seatbelt),
        "linux" => Ok(SandboxBackend::Bubblewrap),
        other => Err(format!(
            "sandbox_backend \"native\" has no meaning on {other}: there is no supported native sandbox \
             backend for this platform (on Windows use kern, which needs no admin rights)"
        )),
    };
    match config {
        "auto" => match os {
            "windows" => Ok(SandboxBackend::Kern),
            other => native(other),
        },
        "kern" => Ok(SandboxBackend::Kern),
        "native" => native(os),
        other => Err(format!(
            "unknown sandbox_backend {other:?} — valid values are \"auto\", \"kern\", \"native\""
        )),
    }
}

// ---------- Shared helpers ----------

/// Secret root directories the sandbox must not be able to read. Mirrors
/// the `is_secret_path` directory list in framework.rs — the sandbox is a
/// kernel boundary, so it closes whole roots rather than path patterns.
/// `~` expansion is the caller's job; these are the suffixes.
pub const SANDBOX_SECRET_ROOTS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
];

/// Expand the secret roots against a home directory into absolute posix
/// paths. Only existing roots are returned for masking/denying — a secret
/// root that does not exist has nothing to hide, and bubblewrap errors
/// out on bind targets that don't exist inside the parent mount.
pub fn existing_secret_roots(home_posix: &str, exists: impl Fn(&str) -> bool) -> Vec<String> {
    let home = home_posix.trim_end_matches('/');
    SANDBOX_SECRET_ROOTS
        .iter()
        .map(|r| format!("{home}/{r}"))
        .filter(|p| exists(p))
        .collect()
}

// ---------- macOS Seatbelt ----------

/// Network posture the OS mechanism must enforce. `LoopbackProxy` is the
/// only filtered-online shape this module ever renders: enforcement lives
/// in the kernel boundary plus the proxy, never in env vars alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeNetwork {
    /// No network at all — bwrap `--unshare-net`, Seatbelt renders no
    /// network rule and deny-default covers the rest.
    Offline,
    /// Outbound tcp to the loopback proxy port only.
    LoopbackProxy(u16),
    /// The user explicitly granted unrestricted egress — enforcement is
    /// vacuous by their choice, so the mechanism simply does not restrict.
    Unrestricted,
}

/// Map the O3-13 egress decision onto the native network posture. The
/// filtered-online middle ground is honest about its missing piece: the
/// loopback egress proxy is the next O3-15 slice, and until it exists a
/// non-empty allowlist is an error, never a silent downgrade to either
/// fully-open or silently-offline networking.
pub fn network_mode_for(profile: &ShellProfile) -> Result<NativeNetwork, String> {
    use crate::sandbox_policy::EgressDecision;
    match &profile.effective_egress {
        EgressDecision::NotApplicable => Err("native sandbox on a non-sandboxed profile is a wiring bug".into()),
        EgressDecision::DenyAll => Ok(NativeNetwork::Offline),
        EgressDecision::Unrestricted => Ok(NativeNetwork::Unrestricted),
        EgressDecision::AllowList(list) if list.is_empty() => Ok(NativeNetwork::Offline),
        EgressDecision::AllowList(_) => Err(
            "native sandbox filtered online egress is not available yet — the O3-15 loopback egress proxy \
             is a separate slice. Use sandbox_backend \"kern\" or a deny-by-default/unrestricted egress policy"
                .into(),
        ),
    }
}

/// Inputs the SBPL profile needs beyond the ShellProfile: concrete host
/// paths, already canonicalized to posix form. Keeping them explicit
/// rather than read from the environment is what makes the generator pure.
pub struct SeatbeltPaths {
    /// Workspace root — the only user-content write location.
    pub workspace: String,
    /// Per-session private temporary directory. `$TMPDIR` is redirected
    /// here by the caller; compilers and tests fail without a writable tmp.
    pub private_tmp: String,
    /// Absolute paths of secret roots to deny for reading.
    pub secret_roots: Vec<String>,
    /// Network posture — see NativeNetwork for the honesty contract.
    pub network: NativeNetwork,
}

/// Escape a path for embedding in an SBPL string literal. The security
/// invariant the spec makes mandatory: no path content may alter the
/// profile's syntax — `evil") (allow file-write* (path "/"))` must come
/// out as inert string content, never as new s-expressions. `"` and `\`
/// are backslash-escaped. Control bytes are REFUSED rather than escaped:
/// SBPL's treatment of octal/hex escapes inside strings is not part of
/// the documented surface, so pretending to escape them would be
/// inventing semantics — a path containing them is not a path we sandbox.
pub fn sbpl_escape(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len() + 2);
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                return Err(format!("path contains control byte U+{:04X} — refusing to render a profile around it", c as u32));
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

/// Render the Seatbelt profile. Structure and reasoning:
///
/// - `(deny default)` — everything not explicitly allowed is denied;
///   writes and network need no separate deny rules, because a deny in
///   SBPL is final and can never be overridden by a later allow.
/// - Reads are broad (`file-read*` + metadata) — compilers need system
///   libraries, headers and dyld caches — then secret roots are denied
///   back off. Deny-always-wins is exactly why this ordering is safe.
/// - Writes go only to the workspace in rw mode and to the private tmp
///   in every mode. `mount_ro` workspaces get no write allow at all.
/// - Network: offline renders no network allow of any kind (deny default
///   covers it). Online allows outbound tcp ONLY to the loopback proxy
///   port — everything else stays denied. There is deliberately no
///   `network-inbound` anywhere: a sandboxed command has no business
///   accepting connections.
/// - mach-lookup is NOT allowed in v1: many headless CLI tools run fine
///   without it, and the shape of a safe minimal mach allowlist is
///   empirical macOS work verified on real hardware — inventing it here
///   would be exactly the kind of unverified security claim this module
///   exists to avoid. Tools that hard-require mach services will fail in
///   the sandbox until a hardware-verified minimal list lands.
pub fn render_seatbelt_profile(profile: &ShellProfile, paths: &SeatbeltPaths) -> Result<String, String> {
    let ws = sbpl_escape(&paths.workspace)?;
    let tmp = sbpl_escape(&paths.private_tmp)?;
    let mut out = String::from("(version 1)\n(deny default)\n");
    out.push_str("(allow file-read*)\n(allow file-read-metadata)\n");
    for root in &paths.secret_roots {
        let root = sbpl_escape(root)?;
        out.push_str(&format!("(deny file-read* (subpath \"{root}\"))\n"));
        out.push_str(&format!("(deny file-read-metadata (subpath \"{root}\"))\n"));
    }
    if !profile.mount_ro {
        out.push_str(&format!("(allow file-write* (subpath \"{ws}\"))\n"));
    }
    out.push_str(&format!("(allow file-write* (subpath \"{tmp}\"))\n"));
    // Process primitives without which nothing runs at all.
    out.push_str("(allow process-exec)\n(allow process-fork)\n(allow signal (target self))\n(allow sysctl-read)\n");
    match paths.network {
        NativeNetwork::LoopbackProxy(port) => {
            out.push_str(&format!("(allow network-outbound (remote tcp \"localhost:{port}\"))\n"));
        }
        NativeNetwork::Offline => {
            out.push_str("; offline: deny default covers all network — no network rule is ever rendered\n");
        }
        NativeNetwork::Unrestricted => {
            // Egress-only even here: inbound listening is never part of an
            // egress policy and stays denied by default.
            out.push_str("(allow network-outbound)\n");
        }
    }
    Ok(out)
}

// ---------- Linux bubblewrap ----------

/// Inputs the bwrap argv needs beyond the ShellProfile.
pub struct BwrapPaths {
    /// Workspace root in absolute posix form.
    pub workspace: String,
    /// Per-session private tmp on the host, bind-mounted rw over /tmp.
    pub private_tmp: String,
    /// Empty directory used to mask secret roots: binding it over a root
    /// hides the real content inside the sandbox.
    pub mask_dir: String,
    /// Secret roots that exist on the host and must be masked.
    pub secret_roots: Vec<String>,
    /// Network posture — see NativeNetwork for the honesty contract.
    pub network: NativeNetwork,
}

/// Build the bubblewrap invocation. Pure argv, no shell string anywhere.
/// Invariants the spec makes explicit:
///
/// - bind ORDER is load-bearing: the general `--ro-bind / /` comes first
///   and every override comes after, because in bwrap the LAST bind of a
///   path wins;
/// - the workspace is re-bound rw ONLY when the O3-13 profile says so —
///   `mount_ro` workspaces get a read-only re-bind (which is a no-op
///   against the general ro-bind, but renders the intent explicitly and
///   stays correct if the general bind ever changes);
/// - secret roots are masked with the empty dir AFTER the general bind,
///   so the kernel never even shows their content inside the sandbox;
/// - offline is `--unshare-net`, the strongest honest guarantee: the
///   namespace has no network at all. Online mode shares the host
///   network namespace but the boundary honesty lives in the docstring:
///   without the kernel-enforced component, env-proxy alone is NOT an OS
///   egress boundary — see the module docs. v1 renders the flags; the
///   enforced online design is the egress-proxy slice's business.
pub fn render_bwrap_argv(profile: &ShellProfile, paths: &BwrapPaths) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        "bwrap".into(),
        "--ro-bind".into(), "/".into(), "/".into(),
        "--dev".into(), "/dev".into(),
        "--proc".into(), "/proc".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
        "--cap-drop".into(), "ALL".into(),
        "--unshare-pid".into(),
    ];
    // Overrides after the general bind — last bind wins.
    argv.extend(["--bind".into(), paths.private_tmp.clone(), "/tmp".into()]);
    if profile.mount_ro {
        argv.extend(["--ro-bind".into(), paths.workspace.clone(), paths.workspace.clone()]);
    } else {
        argv.extend(["--bind".into(), paths.workspace.clone(), paths.workspace.clone()]);
    }
    for root in &paths.secret_roots {
        argv.extend(["--ro-bind".into(), paths.mask_dir.clone(), root.clone()]);
    }
    match paths.network {
        NativeNetwork::Offline => argv.push("--unshare-net".into()),
        NativeNetwork::LoopbackProxy(_) | NativeNetwork::Unrestricted => argv.push("--share-net".into()),
    }
    argv.extend(["--chdir".into(), paths.workspace.clone()]);
    argv.extend(["--setenv".into(), "TMPDIR".into(), "/tmp".into()]);
    if let NativeNetwork::LoopbackProxy(port) = paths.network {
        for var in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            argv.extend(["--setenv".into(), var.into(), format!("http://127.0.0.1:{port}")]);
        }
        // NO_PROXY must be empty inside the sandbox: C programs honor it
        // as a proxy bypass list, and any entry there is a direct-connect
        // hole around the egress boundary.
        argv.extend(["--setenv".into(), "NO_PROXY".into(), String::new()]);
    }
    argv.push("--".into());
    argv
}

// ---------- Execution wiring ----------

/// These constructors are deliberately platform-independent Rust: only the
/// availability probes are platform facts. That keeps the whole wiring
/// compile-checked on every dev machine instead of hiding behind cfg gates
/// that only CI ever type-checks.

fn posix(path: &std::path::Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| format!("path {path:?} is not valid UTF-8 — cannot render it into a sandbox profile"))
}

/// Kernel enforcement evaluates resolved paths, not the spellings a user
/// typed: on macOS `/tmp` is a symlink to `/private/tmp`, so a write allow
/// for the symlinked spelling would match nothing the kernel checks. Bind
/// mounts and SBPL subpaths both need the canonical form; if the path
/// cannot be canonicalized (yet — a tmp dir we are about to create) the
/// original spelling is the best available truth.
fn canonical(path: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn home_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE").map(std::path::PathBuf::from).unwrap_or_else(|_| std::path::PathBuf::from("."))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME").map(std::path::PathBuf::from).unwrap_or_else(|_| std::path::PathBuf::from("."))
    }
}

/// Per-process scratch root holding the private tmp and the empty mask
/// directory. Created once, mode 0700 on unix — the sandboxed command may
/// write freely inside `tmp`, and `empty` must stay empty forever because
/// it is what secret roots get masked with.
fn sandbox_scratch() -> Result<&'static std::path::PathBuf, String> {
    use std::sync::OnceLock;
    static SCRATCH: OnceLock<Result<std::path::PathBuf, String>> = OnceLock::new();
    let result = SCRATCH.get_or_init(|| {
        let base = std::env::temp_dir().join(format!("opaline-sbox-{}", std::process::id()));
        for sub in ["", "tmp", "empty"] {
            let dir = if sub.is_empty() { base.clone() } else { base.join(sub) };
            std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create sandbox scratch {dir:?}: {e}"))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::set_permissions(base.join("tmp"), std::fs::Permissions::from_mode(0o700));
        }
        Ok(base)
    });
    match result {
        Ok(p) => Ok(p),
        Err(e) => Err(e.clone()),
    }
}

fn existing_host_secret_roots() -> Vec<String> {
    let home = posix(&home_dir()).unwrap_or_default();
    existing_secret_roots(&home, |p| std::path::Path::new(p).exists())
}

/// Timed viability probe, same shape as the POSIX shell probe in shell.rs:
/// std::process has no timed wait, so the probe runs on a detached thread
/// and a hang converts to `false` after the deadline.
fn probe_argv(mut argv: std::process::Command) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ok = argv
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let _ = tx.send(ok);
    });
    rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap_or(false)
}

fn bwrap_probe() -> bool {
    // The probe exercises exactly the namespace features the offline mode
    // depends on: user namespaces for the unshares and the bind machinery.
    // A bwrap that cannot do this exists but is useless — the spec demands
    // the honest missing-backend error in that case, not a degraded run.
    let mut cmd = std::process::Command::new("bwrap");
    cmd.args(["--ro-bind", "/", "/", "--unshare-pid", "--unshare-net", "--die-with-parent", "true"]);
    probe_argv(cmd)
}

/// Build the seatbelt-wrapped command for macOS. Errors are fail-closed:
/// a missing binary, an unrenderable path or a network posture v1 cannot
/// enforce all refuse the execution rather than degrade it.
pub fn seatbelt_command(
    command: &str,
    workspace: &std::path::Path,
    profile: &ShellProfile,
) -> Result<tokio::process::Command, String> {
    if !std::path::Path::new("/usr/bin/sandbox-exec").exists() {
        return Err("sandbox requested but /usr/bin/sandbox-exec is missing — it is a macOS built-in, \
             so this system cannot run the native seatbelt backend"
            .into());
    }
    let network = network_mode_for(profile)?;
    let scratch = sandbox_scratch()?;
    let tmp = scratch.join("tmp");
    let paths = SeatbeltPaths {
        workspace: posix(&canonical(workspace))?,
        private_tmp: posix(&canonical(&tmp))?,
        secret_roots: existing_host_secret_roots(),
        network,
    };
    let profile_text = render_seatbelt_profile(profile, &paths)?;
    let mut cmd = tokio::process::Command::new("/usr/bin/sandbox-exec");
    cmd.arg("-p").arg(profile_text).arg("sh").arg("-c").arg(command);
    cmd.env("TMPDIR", &tmp);
    Ok(cmd)
}

/// Build the bwrap-wrapped command for Linux. The availability probe runs
/// once per process: a present-but-useless bwrap (no user namespace
/// support) is the same honest error as a missing one, with the install
/// hint the spec requires.
pub fn bwrap_command(
    command: &str,
    workspace: &std::path::Path,
    profile: &ShellProfile,
) -> Result<tokio::process::Command, String> {
    use std::sync::OnceLock;
    static VIABLE: OnceLock<bool> = OnceLock::new();
    if !*VIABLE.get_or_init(bwrap_probe) {
        return Err("sandbox requested but bubblewrap is not available (missing on PATH or no user \
             namespace support) — install it with `apt install bubblewrap` / `dnf install bubblewrap`, \
             or use sandbox_backend \"kern\""
            .into());
    }
    let network = network_mode_for(profile)?;
    let scratch = sandbox_scratch()?;
    let paths = BwrapPaths {
        workspace: posix(&canonical(workspace))?,
        private_tmp: posix(&canonical(&scratch.join("tmp")))?,
        mask_dir: posix(&canonical(&scratch.join("empty")))?,
        secret_roots: existing_host_secret_roots(),
        network,
    };
    let argv = render_bwrap_argv(profile, &paths);
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]).arg("sh").arg("-c").arg(command);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framework::RiskClass;
    use crate::sandbox_policy::{EgressDecision, ShellProfile};

    fn profile(mount_ro: bool) -> ShellProfile {
        ShellProfile {
            command_risk: RiskClass::Write,
            sandbox: true,
            mount_ro,
            requested_egress: None,
            effective_egress: EgressDecision::DenyAll,
            risk: RiskClass::Write,
            outside_egress: Vec::new(),
            invalid_egress: Vec::new(),
            invalid_policy_egress: Vec::new(),
            scope_id: None,
            outside_scope: Vec::new(),
            argument_error: None,
        }
    }

    fn seatbelt_paths(network: NativeNetwork) -> SeatbeltPaths {
        SeatbeltPaths {
            workspace: "/Users/u/work".into(),
            private_tmp: "/var/folders/xy/opaline-tmp".into(),
            secret_roots: vec!["/Users/u/.ssh".into(), "/Users/u/.aws".into()],
            network,
        }
    }

    // ---------- backend selection ----------

    #[test]
    fn auto_picks_the_platform_native() {
        assert_eq!(select_backend("auto", "windows").unwrap(), SandboxBackend::Kern);
        assert_eq!(select_backend("auto", "macos").unwrap(), SandboxBackend::Seatbelt);
        assert_eq!(select_backend("auto", "linux").unwrap(), SandboxBackend::Bubblewrap);
    }

    #[test]
    fn native_on_windows_is_an_honest_error_not_a_substitution() {
        let err = select_backend("native", "windows").unwrap_err();
        assert!(err.contains("no meaning"), "{err}");
        assert!(select_backend("kern", "linux").is_ok(), "explicit kern is honored anywhere");
        assert!(select_backend("bogus", "linux").is_err(), "unknown values fail closed");
    }

    // ---------- SBPL escaping ----------

    #[test]
    fn sbpl_injection_cannot_alter_profile_syntax() {
        // The spec's mandatory case: the evil filename must render as inert
        // string content. Count the s-expression atoms before and after —
        // the profile must gain no new ones from the path.
        let evil = "evil\") (allow file-write* (path \"/\"))";
        let escaped = sbpl_escape(evil).unwrap();
        // Escaping does not delete the payload text — it defangs it. The
        // correct invariant: no UNESCAPED quote survives, because only an
        // unescaped quote could terminate the string literal early. Scan
        // with backslash parity rather than substring absence.
        let mut in_escape = false;
        for ch in escaped.chars() {
            if in_escape {
                in_escape = false;
                continue;
            }
            match ch {
                '\\' => in_escape = true,
                '"' => panic!("unescaped quote survived in {escaped}"),
                _ => {}
            }
        }
        let mut paths = seatbelt_paths(NativeNetwork::Offline);
        paths.workspace = format!("/Users/u/{evil}");
        let profile_text = render_seatbelt_profile(&profile(false), &paths).unwrap();
        // Syntax-level invariant: strip string literals (escape-aware) and
        // verify the s-expression skeleton carries no injected rules. The
        // payload bytes may sit inside strings — that is where they belong.
        let stripped = strip_sbpl_strings(&profile_text);
        assert!(
            !stripped.contains("evil"),
            "injection broke out of the string literal into syntax:\n{stripped}"
        );
        let write_allows = stripped.matches("(allow file-write*").count();
        assert_eq!(write_allows, 2, "exactly workspace+tmp writes allowed, got {write_allows}:\n{profile_text}");
    }

    /// Remove the contents of SBPL string literals, escape-aware, so tests
    /// can inspect the s-expression skeleton alone.
    fn strip_sbpl_strings(profile: &str) -> String {
        let mut out = String::new();
        let mut in_string = false;
        let mut in_escape = false;
        for ch in profile.chars() {
            if in_escape {
                in_escape = false;
                continue;
            }
            if in_string {
                match ch {
                    '\\' => in_escape = true,
                    '"' => in_string = false,
                    _ => {}
                }
                continue;
            }
            if ch == '"' {
                in_string = true;
                continue;
            }
            out.push(ch);
        }
        out
    }

    #[test]
    fn sbpl_control_bytes_are_refused_not_invented() {
        assert!(sbpl_escape("evil\npath").is_err(), "newline in path must refuse");
        assert!(sbpl_escape("evil\t").is_err());
        assert!(sbpl_escape("plain-ascii /and/unicode-é").is_ok(), "ordinary unicode is fine");
    }

    // ---------- Seatbelt shape ----------

    #[test]
    fn seatbelt_ro_workspace_gets_no_write_allow() {
        let text = render_seatbelt_profile(&profile(true), &seatbelt_paths(NativeNetwork::Offline)).unwrap();
        assert!(!text.contains("subpath \"/Users/u/work\")"), "ro workspace must not be writable:\n{text}");
        assert!(text.contains("(allow file-write* (subpath \"/var/folders/xy/opaline-tmp\")"), "tmp always writable");
    }

    #[test]
    fn seatbelt_rw_workspace_is_the_only_user_write() {
        let text = render_seatbelt_profile(&profile(false), &seatbelt_paths(NativeNetwork::Offline)).unwrap();
        assert!(text.contains("(allow file-write* (subpath \"/Users/u/work\")"));
        let count = text.matches("(allow file-write*").count();
        assert_eq!(count, 2, "workspace + tmp only:\n{text}");
    }

    #[test]
    fn seatbelt_secret_roots_are_denied() {
        let text = render_seatbelt_profile(&profile(false), &seatbelt_paths(NativeNetwork::Offline)).unwrap();
        assert!(text.contains("(deny file-read* (subpath \"/Users/u/.ssh\"))"));
        assert!(text.contains("(deny file-read* (subpath \"/Users/u/.aws\"))"));
    }

    #[test]
    fn seatbelt_offline_renders_no_network_allow() {
        let text = render_seatbelt_profile(&profile(false), &seatbelt_paths(NativeNetwork::Offline)).unwrap();
        assert!(!text.contains("allow network"), "offline must not render any network allow:\n{text}");
    }

    #[test]
    fn seatbelt_online_is_loopback_only() {
        let text = render_seatbelt_profile(&profile(false), &seatbelt_paths(NativeNetwork::LoopbackProxy(18080))).unwrap();
        assert!(text.contains("(allow network-outbound (remote tcp \"localhost:18080\"))"));
        assert!(!text.contains("network-inbound"), "a sandbox never accepts connections:\n{text}");
        let count = text.matches("allow network").count();
        assert_eq!(count, 1, "exactly one network allow — the proxy:\n{text}");
    }

    // ---------- bubblewrap shape ----------

    fn bwrap_paths(network: NativeNetwork) -> BwrapPaths {
        BwrapPaths {
            workspace: "/home/u/work".into(),
            private_tmp: "/home/u/.opaline-tmp/session".into(),
            mask_dir: "/home/u/.opaline-tmp/empty".into(),
            secret_roots: vec!["/home/u/.ssh".into()],
            network,
        }
    }

    #[test]
    fn bwrap_bind_order_last_wins() {
        let argv = render_bwrap_argv(&profile(false), &bwrap_paths(NativeNetwork::Offline));
        let ro_root = argv.windows(3).position(|w| w == ["--ro-bind", "/", "/"]).unwrap();
        let ws_bind = argv.windows(3).position(|w| w == ["--bind", "/home/u/work", "/home/u/work"]).unwrap();
        let mask = argv.windows(3).position(|w| w == ["--ro-bind", "/home/u/.opaline-tmp/empty", "/home/u/.ssh"]).unwrap();
        assert!(ro_root < ws_bind, "workspace override must come after the general bind");
        assert!(ro_root < mask, "secret masks must come after the general bind");
    }

    #[test]
    fn bwrap_mount_ro_uses_ro_bind_for_workspace() {
        let argv = render_bwrap_argv(&profile(true), &bwrap_paths(NativeNetwork::Offline));
        assert!(argv.windows(3).any(|w| w == ["--ro-bind", "/home/u/work", "/home/u/work"]), "ro workspace: {argv:?}");
        assert!(!argv.windows(3).any(|w| w == ["--bind", "/home/u/work", "/home/u/work"]), "no rw workspace bind: {argv:?}");
    }

    #[test]
    fn bwrap_offline_unshares_the_network() {
        let argv = render_bwrap_argv(&profile(false), &bwrap_paths(NativeNetwork::Offline));
        assert!(argv.iter().any(|a| a == "--unshare-net"), "{argv:?}");
        assert!(!argv.iter().any(|a| a == "--share-net"));
        assert!(!argv.iter().any(|a| a.contains("PROXY")), "offline renders no proxy env: {argv:?}");
    }

    #[test]
    fn bwrap_online_sets_proxy_env_and_empty_no_proxy() {
        let argv = render_bwrap_argv(&profile(false), &bwrap_paths(NativeNetwork::LoopbackProxy(18080)));
        assert!(argv.iter().any(|a| a == "--share-net"));
        assert!(!argv.iter().any(|a| a == "--unshare-net"));
        let joined = argv.join(" ");
        assert!(joined.contains("HTTPS_PROXY http://127.0.0.1:18080"), "{joined}");
        // NO_PROXY present and empty — a bypass list inside the sandbox is
        // a hole around the proxy.
        let pos = argv.iter().position(|a| a == "NO_PROXY").unwrap();
        assert_eq!(argv[pos + 1], "", "NO_PROXY must be empty, got {:?}", argv[pos + 1]);
    }

    #[test]
    fn bwrap_never_uses_shell_strings() {
        let argv = render_bwrap_argv(&profile(false), &bwrap_paths(NativeNetwork::Offline));
        assert_eq!(argv.last().unwrap(), "--", "argv ends at the command boundary, command appended by caller");
        assert!(!argv.iter().any(|a| a == "sh" || a == "-c"), "no shell layer in the sandbox invocation");
    }

    // ---------- egress posture mapping ----------

    fn profile_with_egress(egress: crate::sandbox_policy::EgressDecision) -> ShellProfile {
        let mut p = profile(false);
        p.effective_egress = egress;
        p
    }

    #[test]
    fn allowlist_egress_is_an_honest_error_until_the_proxy_exists() {
        use crate::sandbox_policy::EgressDecision;
        let err = network_mode_for(&profile_with_egress(EgressDecision::AllowList(vec!["pypi.org".into()]))).unwrap_err();
        assert!(err.contains("loopback egress proxy"), "the error names the missing slice: {err}");
        assert!(err.contains("kern"), "and points at the working alternative: {err}");
    }

    #[test]
    fn deny_all_and_empty_allowlist_map_to_offline() {
        use crate::sandbox_policy::EgressDecision;
        assert_eq!(network_mode_for(&profile_with_egress(EgressDecision::DenyAll)).unwrap(), NativeNetwork::Offline);
        assert_eq!(
            network_mode_for(&profile_with_egress(EgressDecision::AllowList(Vec::new()))).unwrap(),
            NativeNetwork::Offline,
            "an intersection that came out empty IS a deny-all semantically"
        );
    }

    #[test]
    fn unrestricted_egress_maps_to_unrestricted_network() {
        use crate::sandbox_policy::EgressDecision;
        assert_eq!(
            network_mode_for(&profile_with_egress(EgressDecision::Unrestricted)).unwrap(),
            NativeNetwork::Unrestricted
        );
        // And the shape is honest in both renderers: no proxy env vars are
        // fabricated for a mode that does not use a proxy.
        let argv = render_bwrap_argv(&profile(false), &bwrap_paths(NativeNetwork::Unrestricted));
        assert!(!argv.join(" ").contains("PROXY"), "unrestricted must not render proxy env: {argv:?}");
        assert!(argv.iter().any(|a| a == "--share-net"));
        let text = render_seatbelt_profile(&profile(false), &seatbelt_paths(NativeNetwork::Unrestricted)).unwrap();
        assert!(text.contains("(allow network-outbound)\n"), "unrestricted seatbelt allows plain outbound:\n{text}");
        assert!(!text.contains("localhost"), "no fake proxy rule:\n{text}");
    }
}
