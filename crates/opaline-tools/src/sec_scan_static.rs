//! O5-06 — the `sec_scan` static security tool: deterministic scanning of
//! the workspace through the native tree-sitter lint (always available,
//! pure Rust) plus whichever external offline scanners the user has
//! installed. Distinct from `security_scan` (O3-14), which is the
//! kern-sandboxed nuclei NETWORK scanner — this one never touches the
//! network and never executes workspace code.
//!
//! Output discipline per the spec: the model receives a compact summary
//! (per-scanner counts + top findings), the full normalized report goes
//! to the evidence store, and secret findings NEVER carry secret values —
//! only rule id, file, line and the fact a secret of some type exists.
//! The baseline file `.opaline/sec-baseline.json` is read here but never
//! written — updating it is an explicit user action through the CLI.

use crate::framework::{error_output, EvidenceRefMeta, RiskClass, Tool, ToolContext, ToolOutput};
use crate::sec_exec::{resolve_scanner, run_scanner, validate_semgrep_config, ScannerExtra, ScannerKind};
use crate::sec_lint::lint_source;
use crate::sec_static::{dedup_findings, fingerprint, parse_osv_report, parse_sarif_report, SecFinding, SecSeverity};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct SecScanStatic;

const SCANNER_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_LINT_FILES: usize = 2000;
const MAX_LINT_FILE_BYTES: u64 = 2 * 1024 * 1024;
const TOP_FINDINGS_IN_CONTENT: usize = 20;

/// The scan never depends on scanner presence: the native layer is part
/// of the binary, so the tool is always registered. Unavailable scanners
/// are reported honestly in the output, never silently skipped.
pub struct ScanRunOutcome {
    pub findings: Vec<SecFinding>,
    pub suppressed_by_baseline: usize,
    /// (scanner, status line) — available-scanned, unavailable-with-hint,
    /// or failed-with-honest-error. Absence of silence is the contract.
    pub scanner_statuses: Vec<(String, String)>,
    pub warnings: Vec<String>,
}

#[async_trait::async_trait]
impl Tool for SecScanStatic {
    fn name(&self) -> &str {
        "sec_scan"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Statically scan the workspace for secrets, vulnerable dependencies and \
                 dangerous code patterns. Runs the built-in tree-sitter lint always, plus external \
                 offline scanners (gitleaks, osv-scanner, trivy, bandit, semgrep) that the user has \
                 installed — everything strictly offline, no workspace code is ever executed. \
                 Secret values are redacted before anything reaches you: you see the rule, file and \
                 line, never the secret. Findings already in the user's baseline are suppressed. \
                 The full normalized report is stored as evidence; this result is a compact summary. \
                 Native-lint findings are heuristics (confidence: local-heuristic), not proven \
                 vulnerabilities — verify before claiming."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "Optional workspace-relative paths to narrow the scan to. Default: whole workspace"},
                    "scanners": {"type": "array", "items": {"type": "string", "enum": ["native", "gitleaks", "osv-scanner", "trivy", "bandit", "semgrep"]}, "description": "Optional scanner subset. Default: native plus every available external scanner"},
                    "timeout_secs": {"type": "integer", "description": "Per-scanner timeout in seconds (default 120, max 600)", "default": 120}
                }
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Reads files, spawns read-only scanner processes, writes nothing
        // except the evidence row — never touches the workspace.
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        // Canonicalize once, up front: on Windows canonical paths carry
        // the \?\ prefix, and mixing canonical narrowing roots with a
        // raw workspace silently breaks every strip_prefix downstream.
        let workspace = ctx.cwd.canonicalize().unwrap_or_else(|_| ctx.cwd.clone());
        let scan_roots = match narrow_roots(&args, &workspace) {
            Ok(r) => r,
            Err(e) => return Ok(error_output(&format!("sec_scan: {e}"))),
        };
        let timeout = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .clamp(5, 600);
        let timeout = Duration::from_secs(timeout);
        let wanted = scanner_selection(&args);

        let mut outcome = ScanRunOutcome {
            findings: Vec::new(),
            suppressed_by_baseline: 0,
            scanner_statuses: Vec::new(),
            warnings: Vec::new(),
        };

        // --- native layer: always on, pure Rust, no process at all
        if wanted.iter().any(|w| w == "native") {
            let native = run_native_lint(&workspace, &scan_roots);
            outcome.scanner_statuses.push(("native".into(), format!("linted {} files", native.1)));
            outcome.warnings.extend(native.2);
            outcome.findings.extend(native.0);
        }

        // --- external scanners: the shared sequential loop, workspace
        // root always — narrowing is a post-normalization filter, never
        // a scanner-argv shape (the mediated-argv contract does not bend)
        let external_wanted: Vec<String> = wanted.iter().filter(|w| w.as_str() != "native").cloned().collect();
        let (external_findings, external_statuses, external_warnings) = run_external_scanners(&workspace, &external_wanted, timeout).await;
        outcome.findings.extend(external_findings);
        outcome.scanner_statuses.extend(external_statuses);
        outcome.warnings.extend(external_warnings);

        // Narrowing filter for narrowed scans: findings outside the
        // requested roots are dropped AFTER normalization, so the
        // narrowing semantics is uniform across scanners and the lint.
        if scan_roots.len() != 1 || scan_roots[0] != workspace {
            let prefixes: Vec<String> = scan_roots
                .iter()
                .filter_map(|r| r.strip_prefix(&workspace).ok())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .collect();
            if !prefixes.is_empty() {
                outcome.findings.retain(|f| {
                    prefixes.iter().any(|pre| {
                        let pre = pre.trim_end_matches('/');
                        f.path == pre || f.path.starts_with(&format!("{pre}/"))
                    })
                });
            }
        }

        outcome.findings = dedup_findings(outcome.findings);
        let baseline = load_baseline(&workspace);
        if let Some(base) = &baseline {
            let before = outcome.findings.len();
            outcome.findings.retain(|f| !base.contains(&f.fingerprint));
            outcome.suppressed_by_baseline = before - outcome.findings.len();
        }

        Ok(render_output(outcome, baseline.is_some(), ctx))
    }
}

fn render_output(outcome: ScanRunOutcome, baseline_active: bool, ctx: &ToolContext) -> ToolOutput {
    // The full normalized report is evidence; the content is the summary.
    let report_json = serde_json::to_string_pretty(&json!({
        "scanner_statuses": outcome.scanner_statuses,
        "suppressed_by_baseline": outcome.suppressed_by_baseline,
        "warnings": outcome.warnings,
        "findings": outcome.findings.iter().map(|f| json!({
            "scanner": f.scanner,
            "rule_id": f.rule_id,
            "severity": f.severity.as_str(),
            "path": f.path,
            "line": f.line,
            "column": f.column,
            "title": f.title,
            "detail": f.detail,
            "fingerprint": f.fingerprint,
            "is_secret": f.is_secret,
        })).collect::<Vec<_>>(),
    }))
    .unwrap_or_else(|_| "{}".into());
    let evidence = ctx
        .evidence
        .insert(&ctx.session_id, ctx.turn_seq, "sec_scan", &report_json)
        .ok()
        .map(|r| EvidenceRefMeta { id: r.id, byte_len: r.byte_len, hash: r.hash });

    let mut content = String::new();
    let total = outcome.findings.len();
    let crit = outcome.findings.iter().filter(|f| f.severity == SecSeverity::Critical).count();
    let major = outcome.findings.iter().filter(|f| f.severity == SecSeverity::Major).count();
    let minor = outcome.findings.iter().filter(|f| f.severity == SecSeverity::Minor).count();
    content.push_str(&format!("sec_scan: {total} findings ({crit} critical, {major} major, {minor} minor)"));
    if outcome.suppressed_by_baseline > 0 {
        content.push_str(&format!(", {} suppressed by user baseline", outcome.suppressed_by_baseline));
    }
    if baseline_active && outcome.suppressed_by_baseline == 0 {
        content.push_str(", baseline active");
    }
    content.push('\n');
    for (scanner, status) in &outcome.scanner_statuses {
        content.push_str(&format!("  {scanner}: {status}\n"));
    }
    for f in outcome.findings.iter().take(TOP_FINDINGS_IN_CONTENT) {
        content.push_str(&format!(
            "[{}] {}:{} — {} ({}:{}){}\n",
            f.severity.as_str(),
            f.path,
            f.line,
            f.title,
            f.scanner,
            f.rule_id,
            if f.is_secret { " — secret value redacted" } else { "" },
        ));
    }
    if total > TOP_FINDINGS_IN_CONTENT {
        content.push_str(&format!("… and {} more in the evidence report\n", total - TOP_FINDINGS_IN_CONTENT));
    }
    if let Some(ev) = &evidence {
        content.push_str(&format!("full report: evidence #{} ({} bytes) — evidence_fetch to read\n", ev.id, ev.byte_len));
    }
    if !outcome.warnings.is_empty() {
        content.push_str(&format!("normalization warnings: {}\n", outcome.warnings.len()));
    }
    ToolOutput { content, evidence, is_error: false, images: Vec::new() }
}

fn scanner_selection(args: &Value) -> Vec<String> {
    let default: Vec<String> = ["native", "gitleaks", "osv-scanner", "trivy", "bandit", "semgrep"].iter().map(|s| s.to_string()).collect();
    match args.get("scanners").and_then(Value::as_array) {
        Some(arr) => arr.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        None => default,
    }
}

fn external_kinds(wanted: &[String]) -> Vec<ScannerKind> {
    let mut kinds = Vec::new();
    for w in wanted {
        let kind = match w.as_str() {
            "gitleaks" => Some(ScannerKind::Gitleaks),
            "osv-scanner" => Some(ScannerKind::OsvScanner),
            "trivy" => Some(ScannerKind::Trivy),
            "bandit" => Some(ScannerKind::Bandit),
            "semgrep" => Some(ScannerKind::Semgrep),
            _ => None,
        };
        if let Some(k) = kind {
            kinds.push(k);
        }
    }
    kinds
}

fn unavailable_hint(kind: ScannerKind) -> String {
    match kind {
        ScannerKind::Gitleaks => "unavailable — install with `opaline sec-tools-install gitleaks` or set OPALINE_GITLEAKS".into(),
        ScannerKind::OsvScanner => "unavailable — install with `opaline sec-tools-install osv-scanner` or set OPALINE_OSV_SCANNER".into(),
        ScannerKind::Trivy => "unavailable (optional heavy scanner) — install with `opaline sec-tools-install trivy` or set OPALINE_TRIVY".into(),
        ScannerKind::Bandit => "unavailable — bandit is a Python module: `pip install bandit` into the user environment, or set OPALINE_BANDIT_PYTHON to a python that has it".into(),
        ScannerKind::Semgrep => "unavailable — semgrep runs only with the USER's own local rule config (.opaline/semgrep.yaml or OPALINE_SEMGREP_CONFIG) and a semgrep on PATH; registry configs are forbidden by design".into(),
    }
}

/// Resolution per scanner, including the two with special shapes:
/// bandit is a python module (binary = interpreter), semgrep is useless
/// without the user's own config file — resolving the binary alone is
/// not enough for either.
fn resolve_external(kind: ScannerKind, workspace: &Path) -> Option<(PathBuf, ScannerExtra)> {
    match kind {
        ScannerKind::Bandit => {
            let python = resolve_bandit_python()?;
            // Honest probe — the interpreter existing does not mean the
            // module does. Cheap and decisive.
            let probe = std::process::Command::new(&python)
                .args(["-m", "bandit", "--version"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            match probe {
                Ok(s) if s.success() => Some((python, ScannerExtra::default())),
                _ => None,
            }
        }
        ScannerKind::Semgrep => {
            let binary = resolve_scanner(kind)?;
            let config = semgrep_user_config(workspace)?;
            if validate_semgrep_config(&config).is_err() {
                return None;
            }
            Some((binary, ScannerExtra { cache_dir: None, semgrep_config: Some(config) }))
        }
        ScannerKind::Trivy => {
            let binary = resolve_scanner(kind)?;
            Some((binary, ScannerExtra::default()))
        }
        _ => {
            let binary = resolve_scanner(kind)?;
            Some((binary, ScannerExtra::default()))
        }
    }
}

fn resolve_bandit_python() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("OPALINE_BANDIT_PYTHON") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    for name in ["python", "python3"] {
        let paths = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&paths) {
            for candidate in [dir.join(format!("{name}.exe")), dir.join(name)] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// The semgrep config contract: user's own file only. Workspace
/// `.opaline/semgrep.yaml` is the documented convention, the env var the
/// explicit override. There is NO default config shipped — the rules
/// license forbids redistribution, so no config means no semgrep.
fn semgrep_user_config(workspace: &Path) -> Option<String> {
    if let Some(explicit) = std::env::var_os("OPALINE_SEMGREP_CONFIG") {
        let s = explicit.to_string_lossy().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    let convention = workspace.join(".opaline").join("semgrep.yaml");
    if convention.is_file() {
        return Some(convention.to_string_lossy().to_string());
    }
    None
}

fn narrow_roots(args: &Value, workspace: &Path) -> Result<Vec<PathBuf>, String> {
    match args.get("paths").and_then(Value::as_array) {
        Some(arr) if !arr.is_empty() => {
            let mut roots = Vec::new();
            for entry in arr {
                let Some(raw) = entry.as_str() else { continue };
                let mut full = workspace.join(raw);
                if !full.exists() {
                    return Err(format!("narrowing path '{raw}' does not exist in the workspace"));
                }
                if let Ok(canon) = full.canonicalize() {
                    full = canon;
                }
                let ws_canon = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
                if !full.starts_with(&ws_canon) {
                    return Err(format!("narrowing path '{raw}' escapes the workspace — refused"));
                }
                roots.push(full);
            }
            if roots.is_empty() {
                Err("paths array was present but held no usable entries".into())
            } else {
                Ok(roots)
            }
        }
        _ => Ok(vec![workspace.to_path_buf()]),
    }
}

fn parse_report(kind: ScannerKind, workspace: &Path, bytes: &[u8]) -> anyhow::Result<(Vec<SecFinding>, Vec<String>)> {
    let code_line_of = |path: &str, line: u32| -> Option<String> {
        let full = workspace.join(path);
        let content = std::fs::read_to_string(full).ok()?;
        content.lines().nth(line.saturating_sub(1) as usize).map(|l| l.to_string())
    };
    match kind {
        ScannerKind::OsvScanner => parse_osv_report(workspace, bytes),
        ScannerKind::Gitleaks => parse_sarif_report("gitleaks", workspace, bytes, true, &code_line_of),
        ScannerKind::Trivy => parse_sarif_report("trivy", workspace, bytes, true, &code_line_of),
        ScannerKind::Bandit => parse_sarif_report("bandit", workspace, bytes, false, &code_line_of),
        ScannerKind::Semgrep => parse_sarif_report("semgrep", workspace, bytes, false, &code_line_of),
    }
}

/// Native lint over the scan roots: gitignore-aware walking, caps on
/// file count and size, Rust and Python only. Returns (findings, files
/// linted, warnings).
pub fn run_native_lint(workspace: &Path, roots: &[PathBuf]) -> (Vec<SecFinding>, usize, Vec<String>) {
    let mut findings = Vec::new();
    let mut warnings = Vec::new();
    let mut files = 0usize;
    for root in roots {
        let mut builder = ignore::WalkBuilder::new(root);
        builder.hidden(true).git_ignore(true).git_exclude(true).require_git(false);
        // the shadow repo and scan output dir are never scan targets
        builder.filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            name != ".git" && name != ".opaline-shadow" && name != "target" && name != "node_modules"
        });
        for entry in builder.build().flatten() {
            if files >= MAX_LINT_FILES {
                warnings.push(format!("native lint stopped at {MAX_LINT_FILES} files — coverage truncated honestly"));
                break;
            }
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext != "rs" && ext != "py" {
                continue;
            }
            if entry.metadata().map(|m| m.len() > MAX_LINT_FILE_BYTES).unwrap_or(true) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(workspace) else { continue };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let Ok(source) = std::fs::read_to_string(path) else { continue };
            files += 1;
            for lint in lint_source(&rel_str, &source) {
                let code_line = source.lines().nth(lint.line.saturating_sub(1) as usize);
                findings.push(SecFinding {
                    scanner: "native".into(),
                    rule_id: lint.rule_id.clone(),
                    severity: lint.severity,
                    path: rel_str.clone(),
                    line: lint.line,
                    column: lint.column,
                    title: lint.title,
                    detail: lint.detail,
                    fingerprint: fingerprint(&lint.rule_id, &rel_str, lint.line, code_line),
                    is_secret: false,
                });
            }
        }
    }
    (findings, files, warnings)
}

/// External scanners over the workspace root, sequential, honest status
/// per scanner — the shared loop of the tool surface and the CLI's
/// baseline-update scan. Returns (findings, (scanner, status) lines).
pub async fn run_external_scanners(
    workspace: &Path,
    wanted: &[String],
    timeout: Duration,
) -> (Vec<SecFinding>, Vec<(String, String)>, Vec<String>) {
    let mut findings = Vec::new();
    let mut statuses = Vec::new();
    let mut warnings = Vec::new();
    for kind in external_kinds(wanted) {
        let name = kind.binary_name().to_string();
        let Some((binary, extra)) = resolve_external(kind, workspace) else {
            statuses.push((name.clone(), unavailable_hint(kind)));
            continue;
        };
        let Ok(work) = tempfile::TempDir::new() else {
            statuses.push((name, "failed: tempdir unavailable".into()));
            continue;
        };
        match run_scanner(kind, &binary, workspace, work.path(), timeout, &extra).await {
            crate::sec_exec::ScanOutcome::Findings { report_file } => {
                match std::fs::read(&report_file).ok().and_then(|bytes| parse_report(kind, workspace, &bytes).ok()) {
                    Some((mut parsed, mut warns)) => {
                        let count = parsed.len();
                        findings.append(&mut parsed);
                        warnings.append(&mut warns);
                        statuses.push((name, format!("scanned: {count} raw findings")));
                    }
                    None => statuses.push((name, "report unparseable".into())),
                }
            }
            crate::sec_exec::ScanOutcome::Clean | crate::sec_exec::ScanOutcome::NoReport => {
                statuses.push((name, "scanned: no findings".into()));
            }
            crate::sec_exec::ScanOutcome::TimedOut => {
                statuses.push((name, format!("timed out after {}s — killed", timeout.as_secs())));
            }
            crate::sec_exec::ScanOutcome::Failed { detail, .. } => {
                // osv-scanner in strict --offline mode without a staged
                // local database fails — that failure is EXPECTED unless
                // the user performed the explicit staging step, so the
                // status names the remedy instead of reporting a mystery
                let remediation = if kind == ScannerKind::OsvScanner {
                    " — if the offline database is not staged yet: `osv-scanner scan source --offline --download-offline-databases <cache-dir>` once, or place the ecosystem all.zip under OSV_SCANNER_LOCAL_DB_CACHE_DIRECTORY; online fallback is forbidden by design"
                } else {
                    ""
                };
                statuses.push((name, format!("failed: {detail}{remediation}")));
            }
        }
    }
    (findings, statuses, warnings)
}

// ---------------------------------------------------------------- review integration

/// The review-mode scan (O5-06 slice 5): deterministic findings feeding
/// the review panel's evidence gate. No evidence-store plumbing — the
/// panel report itself is the persistence. Native lint narrows to the
/// changed files (the honest performance/relevance shape); external
/// scanners, when installed, scan the workspace root because their own
/// narrowing interfaces are scanner-specific and the mediated-argv
/// contract does not bend per call — out-of-diff findings are exactly
/// what the report's dedicated section exists for.
pub async fn scan_for_review(workspace: &Path, changed_rel_paths: &[String]) -> Vec<SecFinding> {
    let mut findings = Vec::new();
    // --- native lint on changed files only
    for rel in changed_rel_paths {
        if !(rel.ends_with(".rs") || rel.ends_with(".py")) {
            continue;
        }
        let full = workspace.join(rel);
        let Ok(source) = std::fs::read_to_string(&full) else { continue };
        if source.len() as u64 > MAX_LINT_FILE_BYTES {
            continue;
        }
        for lint in lint_source(rel, &source) {
            let code_line = source.lines().nth(lint.line.saturating_sub(1) as usize);
            findings.push(SecFinding {
                scanner: "native".into(),
                rule_id: lint.rule_id.clone(),
                severity: lint.severity,
                path: rel.clone(),
                line: lint.line,
                column: lint.column,
                title: lint.title,
                detail: lint.detail,
                fingerprint: fingerprint(&lint.rule_id, rel, lint.line, code_line),
                is_secret: false,
            });
        }
    }
    // --- external scanners, when installed: the shared sequential loop
    let wanted: Vec<String> = ["gitleaks", "osv-scanner", "trivy", "bandit", "semgrep"].iter().map(|s| s.to_string()).collect();
    let (mut external, _statuses, _warnings) = run_external_scanners(workspace, &wanted, SCANNER_TIMEOUT).await;
    findings.append(&mut external);
    dedup_findings(findings)
}

/// The CLI's whole-workspace scan (baseline updates and `opaline
/// sec-scan`): native lint across everything the walker accepts, plus
/// whatever external scanners are installed. No evidence plumbing —
/// the CLI renders or baselines the result directly.
pub async fn scan_workspace(workspace: &Path, timeout: Duration) -> (Vec<SecFinding>, Vec<(String, String)>) {
    let roots = vec![workspace.to_path_buf()];
    let (mut findings, _files, _warnings) = run_native_lint(workspace, &roots);
    let wanted: Vec<String> = ["gitleaks", "osv-scanner", "trivy", "bandit", "semgrep"].iter().map(|s| s.to_string()).collect();
    let (mut external, statuses, _warnings) = run_external_scanners(workspace, &wanted, timeout).await;
    findings.append(&mut external);
    (dedup_findings(findings), statuses)
}

// ---------------------------------------------------------------- baseline

/// `.opaline/sec-baseline.json` — the user's acknowledged-finding set.
/// The tool reads it; only the CLI's explicit user action ever writes it.
pub fn load_baseline(workspace: &Path) -> Option<std::collections::HashSet<String>> {
    let path = workspace.join(".opaline").join("sec-baseline.json");
    let content = std::fs::read_to_string(path).ok()?;
    let parsed: Value = serde_json::from_str(&content).ok()?;
    let fps = parsed.get("fingerprints")?.as_array()?;
    Some(fps.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

/// The write side, exposed for the CLI's explicit `--update-baseline`
/// user action — NEVER reachable through the tool surface: the model
/// cannot reclassify existing findings as accepted.
pub fn write_baseline(workspace: &Path, fingerprints: &[String]) -> anyhow::Result<PathBuf> {
    let dir = workspace.join(".opaline");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("sec-baseline.json");
    let mut fps = fingerprints.to_vec();
    fps.sort();
    fps.dedup();
    let doc = json!({
        "version": 1,
        "note": "acknowledged sec_scan findings — updated only by explicit user action, never by the model",
        "fingerprints": fps,
    });
    std::fs::write(&path, serde_json::to_string_pretty(&doc)?)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_roundtrip_and_suppression_semantics() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(load_baseline(tmp.path()).is_none(), "no file must mean no baseline, not an empty one");
        write_baseline(tmp.path(), &["fp-b".into(), "fp-a".into(), "fp-a".into()]).unwrap();
        let loaded = load_baseline(tmp.path()).unwrap();
        assert!(loaded.contains("fp-a"));
        assert!(loaded.contains("fp-b"));
        assert_eq!(loaded.len(), 2, "duplicates must collapse");
        // and the file is honestly labeled machine-readable, not hidden
        let raw = std::fs::read_to_string(tmp.path().join(".opaline").join("sec-baseline.json")).unwrap();
        assert!(raw.contains("never by the model"));
    }

    #[test]
    fn baseline_corrupt_file_is_absence_not_crash() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join(".opaline")).unwrap();
        std::fs::write(tmp.path().join(".opaline").join("sec-baseline.json"), "not json").unwrap();
        assert!(load_baseline(tmp.path()).is_none());
    }

    #[test]
    fn native_lint_walks_workspace_and_respects_gitignore() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("bad.py"), "import subprocess\nsubprocess.run(c, shell=True)\n").unwrap();
        std::fs::write(src.join("clean.py"), "x = 1\n").unwrap();
        std::fs::write(tmp.path().join(".gitignore"), "ignored.py\n").unwrap();
        std::fs::write(tmp.path().join("ignored.py"), "import subprocess\nsubprocess.run(c, shell=True)\n").unwrap();
        let (findings, files, _) = run_native_lint(tmp.path(), &[tmp.path().to_path_buf()]);
        assert!(files >= 2, "linted {files}");
        assert!(findings.iter().any(|f| f.path == "src/bad.py"), "{findings:?}");
        assert!(!findings.iter().any(|f| f.path.contains("ignored")), "gitignored file must not be scanned: {findings:?}");
    }

    #[test]
    fn narrow_roots_refuses_escape() {
        let tmp = tempfile::TempDir::new().unwrap();
        let args = json!({"paths": ["../outside"]});
        // the escape path does not exist — but even before existence, a
        // path that resolves outside must be refused. Create it so the
        // confinement check itself is what fires.
        let outside = tmp.path().parent().unwrap().join("outside");
        std::fs::create_dir_all(&outside).ok();
        let result = narrow_roots(&args, tmp.path());
        assert!(result.is_err(), "escape must be refused, got {result:?}");
        let err = result.unwrap_err();
        assert!(err.contains("escapes") || err.contains("does not exist"), "{err}");
        std::fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn scanner_statuses_never_silent() {
        // the honesty contract's shape: unavailable scanners produce a
        // status line with the install hint, not silence
        for kind in [ScannerKind::Gitleaks, ScannerKind::OsvScanner, ScannerKind::Trivy, ScannerKind::Bandit, ScannerKind::Semgrep] {
            let hint = unavailable_hint(kind);
            assert!(hint.starts_with("unavailable"), "{hint}");
            assert!(hint.len() > 40, "hint must carry the remediation: {hint}");
        }
    }
}
