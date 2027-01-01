//! O5-06 — scanner execution harness: how external offline scanners are
//! resolved, invoked and drained. The discipline is the spec's:
//!
//! - argv is ALWAYS a list, never a shell string — the model never shapes
//!   a scanner's command line, the harness owns every flag;
//! - output flows to files in a TempDir, stderr included — a pipe read
//!   without drainage is the classic deadlock shape, and stderr may
//!   carry secret material, so it is never streamed into logs: only its
//!   byte count and a hash survive a tool error;
//! - exit codes are semantics, not success theatre: gitleaks exits 1 to
//!   mean "findings exist" — the per-scanner table below is the only
//!   place that knows;
//! - a scan that outlives its timeout is killed, and kill-on-drop means
//!   the harness forgetting to wait is still safe;
//! - resolution order is the repo's uniform one: OPALINE_<TOOL> env,
//!   then PATH, then the managed bin dir.

use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScannerKind {
    Gitleaks,
    OsvScanner,
    Trivy,
    Bandit,
    Semgrep,
}

impl ScannerKind {
    pub fn binary_name(&self) -> &'static str {
        match self {
            ScannerKind::Gitleaks => "gitleaks",
            ScannerKind::OsvScanner => "osv-scanner",
            ScannerKind::Trivy => "trivy",
            ScannerKind::Bandit => "bandit",
            ScannerKind::Semgrep => "semgrep",
        }
    }

    pub fn env_override(&self) -> &'static str {
        match self {
            ScannerKind::Gitleaks => "OPALINE_GITLEAKS",
            ScannerKind::OsvScanner => "OPALINE_OSV_SCANNER",
            ScannerKind::Trivy => "OPALINE_TRIVY",
            ScannerKind::Bandit => "OPALINE_BANDIT_PYTHON",
            ScannerKind::Semgrep => "OPALINE_SEMGREP",
        }
    }

    /// Exit codes meaning "the scan completed and found things" — per
    /// scanner documentation, not guesswork. gitleaks documented 1 for
    /// leaks-present since v8; the rest report through files with 0.
    fn findings_exit_codes(&self) -> &'static [i32] {
        match self {
            ScannerKind::Gitleaks => &[1],
            _ => &[],
        }
    }
}

/// The managed-bin contract, mirrored from apps/opaline-cli: the installer
/// and the resolver must agree on one path or the install is invisible.
/// `%APPDATA%/opaline/bin` on Windows, `~/.local/share/opaline/bin` elsewhere.
pub fn managed_bin_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("opaline").join("bin"))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".local").join("share").join("opaline").join("bin"))
    }
}

/// Resolution priority: env override, PATH, managed dir. First hit wins;
/// absence is data — the caller reports the scanner as unavailable with
/// the honest install command, never silently skipping coverage.
pub fn resolve_scanner(kind: ScannerKind) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os(kind.env_override()) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(found) = search_path(kind.binary_name()) {
        return Some(found);
    }
    if let Some(dir) = managed_bin_dir() {
        for candidate in exe_candidates(&dir, kind.binary_name()) {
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

/// Minimal PATH search — deliberately not the `which` crate: three lines
/// of std, no new dependency for what is a directory scan.
fn search_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        for candidate in exe_candidates(&dir, name) {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// What one scanner invocation produced. `Clean` and `Findings` are both
/// successes — the spec is explicit that findings are not a tool error.
/// `Unavailable` and `Failed` are the honest negative shapes, and the
/// report bytes NEVER live here: they are read from the report file by
/// the caller, because megabyte SARIF has no business in memory twice.
#[derive(Debug)]
pub enum ScanOutcome {
    Clean,
    Findings { report_file: PathBuf },
    /// No report at all — the scanner ran clean but wrote nothing, or
    /// wrote an empty file: honest absence, distinct from a parseable
    /// zero-findings report.
    NoReport,
    Failed { exit: Option<i32>, stderr_sha256: String, stderr_len: usize, detail: String },
    TimedOut,
}

/// argv construction per scanner — every mandatory flag is here and
/// NOWHERE else, so the offline/telemetry/redaction guarantees are
/// auditable in one table. `report_file` is the harness-chosen output
/// path inside the scan's TempDir; `scan_root` is the workspace or the
/// diff-narrowed file set's common root.
pub fn build_argv(
    kind: ScannerKind,
    binary: &Path,
    scan_root: &Path,
    report_file: &Path,
    extra: &ScannerExtra,
) -> Vec<String> {
    let bin = binary.to_string_lossy().to_string();
    let root = scan_root.to_string_lossy().to_string();
    let report = report_file.to_string_lossy().to_string();
    match kind {
        ScannerKind::Gitleaks => vec![
            bin, "dir".into(), root,
            "--report-format".into(), "sarif".into(),
            "--report-path".into(), report,
            // redact is the default and stays that way — the flag is
            // passed explicitly because a default THIS important does
            // not get trusted to vendor drift
            "--redact".into(),
            "--max-target-megabytes".into(), "10".into(),
        ],
        ScannerKind::OsvScanner => vec![
            bin, "scan".into(), "source".into(),
            "-r".into(), root,
            "--format".into(), "json".into(),
            // strictly --offline: not --offline-vulnerabilities (which
            // still permits other network calls), never the default
            // online mode that ships package identities to OSV.dev
            "--offline".into(),
            "--output-file".into(), report,
        ],
        ScannerKind::Trivy => vec![
            bin, "fs".into(),
            "--scanners".into(), "vuln,secret".into(),
            "--format".into(), "sarif".into(),
            "-o".into(), report,
            // --offline-scan alone does NOT stop the DB download — both
            // flags are required, this is documented trivy behavior
            "--skip-db-update".into(),
            "--offline-scan".into(),
            // check.trivy.dev phone-home is real; both are mandatory
            "--skip-version-check".into(),
            "--disable-telemetry".into(),
            "--cache-dir".into(), extra.cache_dir.clone().unwrap_or_else(|| root.clone()),
            root,
        ],
        ScannerKind::Bandit => vec![
            // bandit is a Python module, never a standalone binary:
            // binary here is the interpreter, argv[1] is the module flag
            bin, "-m".into(), "bandit".into(),
            "-r".into(), root,
            "-f".into(), "sarif".into(),
            "-o".into(), report,
            // no -q: quiet would suppress the wrong stream and the
            // harness reads files anyway
        ],
        ScannerKind::Semgrep => {
            let config = extra.semgrep_config.clone().unwrap_or_default();
            vec![
                bin, "scan".into(),
                "--config".into(), config,
                "--metrics=off".into(),
                "--disable-version-check".into(),
                // --sarif selects the format, --output the file: the
                // combination is stable across semgrep versions, unlike
                // the format-specific output flags that come and go
                "--sarif".into(),
                "--output".into(), report,
                root,
            ]
        }
    }
}

#[derive(Default)]
pub struct ScannerExtra {
    pub cache_dir: Option<String>,
    pub semgrep_config: Option<String>,
}

/// The semgrep config gate (spec-categorical): local user files only.
/// `auto`, `p/...` registry shortcuts, URLs — all network-shaped, all
/// forbidden. The rules license forbids redistribution, so opaline ships
/// no config of its own: the user's file or no semgrep at all.
pub fn validate_semgrep_config(config: &str) -> Result<(), String> {
    let c = config.trim();
    if c.is_empty() {
        return Err("semgrep requires an explicit local config file — none given".into());
    }
    if c == "auto" || c.starts_with("p/") || c.starts_with("r/") {
        return Err(format!("registry config '{c}' is forbidden — network fetch plus metrics, and the rules license forbids redistribution"));
    }
    if c.starts_with("http://") || c.starts_with("https://") {
        return Err(format!("remote config '{c}' is forbidden — semgrep runs offline or not at all"));
    }
    if !Path::new(c).is_file() {
        return Err(format!("semgrep config '{c}' is not an existing local file"));
    }
    Ok(())
}

/// Execute one scanner. stderr goes to its own file in the tempdir —
/// drained by construction, never piped into memory unbounded, never
/// streaming into logs where a leaked secret would land in transcripts.
pub async fn run_scanner(
    kind: ScannerKind,
    binary: &Path,
    scan_root: &Path,
    work: &Path,
    timeout: Duration,
    extra: &ScannerExtra,
) -> ScanOutcome {
    let report_file = work.join(format!("{}-report", kind.binary_name()));
    let stderr_file = work.join(format!("{}-stderr", kind.binary_name()));
    let argv = build_argv(kind, binary, scan_root, &report_file, extra);
    let Some(program) = argv.first() else {
        return ScanOutcome::Failed { exit: None, stderr_sha256: String::new(), stderr_len: 0, detail: "empty argv".into() };
    };
    let stderr_target = match std::fs::File::create(&stderr_file) {
        Ok(f) => f,
        Err(e) => return ScanOutcome::Failed { exit: None, stderr_sha256: String::new(), stderr_len: 0, detail: format!("stderr file: {e}") },
    };
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(&argv[1..])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(stderr_target))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ScanOutcome::Failed { exit: None, stderr_sha256: String::new(), stderr_len: 0, detail: format!("spawn {}: {e}", binary.display()) }
        }
    };
    let waited = tokio::time::timeout(timeout, child.wait_with_output()).await;
    let output = match waited {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return ScanOutcome::Failed { exit: None, stderr_sha256: String::new(), stderr_len: 0, detail: format!("wait: {e}") }
        }
        Err(_) => {
            // kill_on_drop: the child handle dies with the timeout future,
            // taking the process with it — the timeout is real enforcement,
            // not a polite request
            return ScanOutcome::TimedOut;
        }
    };
    let stderr_meta = std::fs::metadata(&stderr_file);
    let stderr_len = stderr_meta.as_ref().map(|m| m.len() as usize).unwrap_or(0);
    let stderr_sha = std::fs::read(&stderr_file)
        .map(|bytes| {
            use sha2::Digest as _;
            format!("{:x}", sha2::Sha256::digest(&bytes))
        })
        .unwrap_or_default();
    let code = output.status.code();
    let report_present = report_file.is_file() && std::fs::metadata(&report_file).map(|m| m.len() > 0).unwrap_or(false);
    match code {
        Some(0) => {
            if report_present {
                ScanOutcome::Findings { report_file }
            } else {
                ScanOutcome::NoReport
            }
        }
        Some(c) if kind.findings_exit_codes().contains(&c) => {
            if report_present {
                ScanOutcome::Findings { report_file }
            } else {
                ScanOutcome::Failed {
                    exit: Some(c),
                    stderr_sha256: stderr_sha.clone(),
                    stderr_len,
                    detail: format!("{} exited {c} (findings) but wrote no report", kind.binary_name()),
                }
            }
        }
        other => {
            let detail = format!("{} failed with exit {other:?}; stderr held {stderr_len} bytes (sha256 {:.16}) — contents never logged, they may carry secrets", kind.binary_name(), stderr_sha);
            ScanOutcome::Failed { exit: other, stderr_sha256: stderr_sha, stderr_len, detail }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake scanner is a script the platform can execute directly:
    /// .bat through cmd on Windows (CreateProcess resolves batch files),
    /// a chmod+x sh script elsewhere. The report path the harness will
    /// use is deterministic — `<work>/<kind-binary>-report` — so the
    /// fixture embeds it at generation time and never parses argv.
    fn write_fake(dir: &Path, name: &str, body_lines: &[String]) -> PathBuf {
        #[cfg(windows)]
        {
            let path = dir.join(format!("{name}.bat"));
            let mut content = String::from("@echo off\r\n");
            for line in body_lines {
                content.push_str(line);
                content.push_str("\r\n");
            }
            std::fs::write(&path, content).unwrap();
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let path = dir.join(name);
            let mut content = String::from("#!/bin/sh\n");
            for line in body_lines {
                content.push_str(line);
                content.push('\n');
            }
            std::fs::write(&path, &content).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
    }

    fn emit_report_line(report: &Path) -> String {
        let p = report.to_string_lossy().replace('\\', "\\\\");
        #[cfg(windows)]
        {
            format!("echo {{\"version\":\"2.1.0\",\"runs\":[]}} > \"{p}\"")
        }
        #[cfg(not(windows))]
        {
            format!("echo '{{\"version\":\"2.1.0\",\"runs\":[]}}' > \"{p}\"")
        }
    }

    fn exit_line(code: i32) -> String {
        #[cfg(windows)]
        {
            format!("exit /b {code}")
        }
        #[cfg(not(windows))]
        {
            format!("exit {code}")
        }
    }

    fn sleep_line() -> String {
        #[cfg(windows)]
        {
            "ping -n 30 127.0.0.1 >nul".to_string()
        }
        #[cfg(not(windows))]
        {
            "sleep 30".to_string()
        }
    }

    #[tokio::test]
    async fn findings_exit_code_with_report_is_findings_not_error() {
        // gitleaks semantics: exit 1 means leaks exist — the spec is
        // emphatic that this is NOT a tool failure
        let tmp = tempfile::TempDir::new().unwrap();
        let work = tmp.path().join("scan");
        std::fs::create_dir_all(&work).unwrap();
        let report = work.join("gitleaks-report");
        let fake = write_fake(tmp.path(), "fakegitleaks", &[emit_report_line(&report), exit_line(1)]);
        let outcome = run_scanner(ScannerKind::Gitleaks, &fake, tmp.path(), &work, Duration::from_secs(10), &ScannerExtra::default()).await;
        match outcome {
            ScanOutcome::Findings { report_file } => {
                assert_eq!(report_file, report);
                assert!(report_file.is_file());
            }
            other => panic!("expected Findings, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn clean_exit_without_report_is_honest_no_report() {
        let tmp = tempfile::TempDir::new().unwrap();
        let work = tmp.path().join("scan");
        std::fs::create_dir_all(&work).unwrap();
        let fake = write_fake(tmp.path(), "fakeclean", &[exit_line(0)]);
        let outcome = run_scanner(ScannerKind::Gitleaks, &fake, tmp.path(), &work, Duration::from_secs(10), &ScannerExtra::default()).await;
        assert!(matches!(outcome, ScanOutcome::NoReport), "{outcome:?}");
    }

    #[tokio::test]
    async fn unexpected_exit_is_failure_with_hash_never_content() {
        // stderr content may carry secrets — the failure shape carries
        // length and hash for debuggability, NEVER the content itself
        let tmp = tempfile::TempDir::new().unwrap();
        let work = tmp.path().join("scan");
        std::fs::create_dir_all(&work).unwrap();
        let secret = "AKIAIOSFODNN7EXAMPLE";
        let noise = if cfg!(windows) {
            format!("echo {secret} 1>&2")
        } else {
            format!("echo {secret} >&2")
        };
        let fake = write_fake(tmp.path(), "fakefail", &[noise, exit_line(2)]);
        let outcome = run_scanner(ScannerKind::Gitleaks, &fake, tmp.path(), &work, Duration::from_secs(10), &ScannerExtra::default()).await;
        match outcome {
            ScanOutcome::Failed { exit, stderr_len, detail, .. } => {
                assert_eq!(exit, Some(2));
                assert!(stderr_len > 0);
                assert!(!detail.contains(secret), "stderr content leaked into detail: {detail}");
                assert!(detail.contains("never logged"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn timeout_kills_the_scan() {
        let tmp = tempfile::TempDir::new().unwrap();
        let work = tmp.path().join("scan");
        std::fs::create_dir_all(&work).unwrap();
        let fake = write_fake(tmp.path(), "fakesleeper", &[sleep_line()]);
        let started = std::time::Instant::now();
        let outcome = run_scanner(ScannerKind::Gitleaks, &fake, tmp.path(), &work, Duration::from_millis(500), &ScannerExtra::default()).await;
        assert!(matches!(outcome, ScanOutcome::TimedOut), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "timeout never fired");
    }

    #[tokio::test]
    async fn large_stderr_does_not_deadlock() {
        // the classic pipe deadlock: child fills stderr, parent never
        // reads, both wait forever. stderr-to-file makes it impossible
        // by construction — this pin would hang forever if it regressed
        let tmp = tempfile::TempDir::new().unwrap();
        let work = tmp.path().join("scan");
        std::fs::create_dir_all(&work).unwrap();
        let mut lines: Vec<String> = Vec::new();
        if cfg!(windows) {
            lines.push("for /l %%i in (1,1,400) do @echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1>&2".to_string());
        } else {
            lines.push("i=0; while [ $i -lt 400 ]; do echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa >&2; i=$((i+1)); done".to_string());
        }
        lines.push(exit_line(0));
        let fake = write_fake(tmp.path(), "fakespew", &lines);
        let outcome = run_scanner(ScannerKind::Gitleaks, &fake, tmp.path(), &work, Duration::from_secs(30), &ScannerExtra::default()).await;
        assert!(matches!(outcome, ScanOutcome::NoReport), "{outcome:?}");
        let stderr_len = std::fs::metadata(work.join("gitleaks-stderr")).unwrap().len();
        assert!(stderr_len > 20_000, "stderr file only {stderr_len} bytes — drainage broken");
    }

    #[test]
    fn argv_carries_every_mandatory_offline_flag() {
        let bin = Path::new("scanner");
        let root = Path::new("root");
        let report = Path::new("report");
        let extra = ScannerExtra::default();
        let osv = build_argv(ScannerKind::OsvScanner, bin, root, report, &extra);
        assert!(osv.iter().any(|a| a == "--offline"), "{osv:?}");
        assert!(!osv.iter().any(|a| a == "--offline-vulnerabilities"), "the partial flag must never appear — it still permits network");
        let trivy = build_argv(ScannerKind::Trivy, bin, root, report, &extra);
        for flag in ["--skip-db-update", "--offline-scan", "--skip-version-check", "--disable-telemetry"] {
            assert!(trivy.iter().any(|a| a == flag), "trivy argv missing {flag}: {trivy:?}");
        }
        let gitleaks = build_argv(ScannerKind::Gitleaks, bin, root, report, &extra);
        assert!(gitleaks.iter().any(|a| a == "--redact"));
        let semgrep = build_argv(ScannerKind::Semgrep, bin, root, report, &extra);
        assert!(semgrep.iter().any(|a| a == "--metrics=off"));
        assert!(semgrep.iter().any(|a| a == "--disable-version-check"));
    }

    #[test]
    fn semgrep_config_gate_rejects_network_shapes() {
        assert!(validate_semgrep_config("auto").is_err());
        assert!(validate_semgrep_config("p/rust").is_err());
        assert!(validate_semgrep_config("r/sql-injection").is_err());
        assert!(validate_semgrep_config("https://example.com/rules.yaml").is_err());
        assert!(validate_semgrep_config("").is_err());
        assert!(validate_semgrep_config("definitely-not-existing-rules.yaml").is_err());
        let tmp = tempfile::TempDir::new().unwrap();
        let local = tmp.path().join("rules.yaml");
        std::fs::write(&local, "rules: []").unwrap();
        assert!(validate_semgrep_config(local.to_str().unwrap()).is_ok());
    }

    #[test]
    fn resolution_prefers_env_override() {
        let tmp = tempfile::TempDir::new().unwrap();
        let fake = tmp.path().join("myscanner.exe");
        std::fs::write(&fake, b"fake").unwrap();
        // trivy is near-certainly absent from CI PATH and managed dirs,
        // so its override slot is the clean testbed
        // unsafe: process-global env mutation — sound here because the
        // variable is unique to this test and scanner resolution is
        // single-threaded inside the call
        unsafe { std::env::set_var("OPALINE_TRIVY", &fake) };
        let resolved = resolve_scanner(ScannerKind::Trivy);
        unsafe { std::env::remove_var("OPALINE_TRIVY") };
        assert_eq!(resolved, Some(fake));
    }
}
