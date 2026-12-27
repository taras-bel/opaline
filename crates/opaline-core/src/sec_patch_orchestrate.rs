//! Production orchestration for the patch ladder (O5-10): the CLI flow
//! wiring delegated children into the driver's ports. The separation IS
//! the honesty: the model children EDIT files through normal tools with
//! normal permission cards — but the test commands are executed by the
//! machine (SystemExecutor), never by the model, so no child can lie
//! about a test result its own hands never ran.

use crate::sec_ladder::{LadderConfig, PocRetest, RunnerKind, RungExecutor, SecurityRepro, SystemExecutor};
use crate::sec_patch::LadderTerminal;
use crate::sec_patch_run::{drive_ladder, PatchTask, PatchWriter, ReAttacker};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Framework detection by project markers — the spec's runner-choice
/// rule (cargo for Rust, pytest for Python, vitest/jest by lockfile).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framework {
    Cargo,
    Pytest,
    Vitest,
}

impl Framework {
    pub fn detect(workspace: &Path) -> Option<Framework> {
        if workspace.join("Cargo.toml").exists() {
            return Some(Framework::Cargo);
        }
        if workspace.join("pytest.ini").exists()
            || workspace.join("pyproject.toml").exists()
            || workspace.join("setup.py").exists()
        {
            return Some(Framework::Pytest);
        }
        if workspace.join("package.json").exists() {
            return Some(Framework::Vitest);
        }
        None
    }

    pub fn runner_kind(&self) -> RunnerKind {
        match self {
            Framework::Cargo => RunnerKind::Cargo,
            Framework::Pytest => RunnerKind::Pytest,
            Framework::Vitest => RunnerKind::Vitest,
        }
    }

    /// The target-test command for one named test.
    pub fn test_command(&self, test_name: &str) -> Vec<String> {
        match self {
            Framework::Cargo => vec!["cargo".into(), "test".into(), test_name.into()],
            Framework::Pytest => vec!["python".into(), "-m".into(), "pytest".into(), test_name.into(), "-x".into(), "-q".into()],
            Framework::Vitest => vec!["npx".into(), "vitest".into(), "run".into(), "-t".into(), test_name.into()],
        }
    }

    /// The suite command — the existing test set, never watch mode.
    pub fn suite_command(&self) -> Vec<String> {
        match self {
            Framework::Cargo => vec!["cargo".into(), "test".into()],
            Framework::Pytest => vec!["python".into(), "-m".into(), "pytest".into(), "-q".into()],
            // CI=1 kills watch mode on jest-shaped setups; vitest run is
            // already one-shot, the env var is the belt to its suspenders.
            Framework::Vitest => vec!["npx".into(), "vitest".into(), "run".into()],
        }
    }
}

/// A compact redacted tail for corrective authoring feedback. The point
/// is not evidence storage (the ladder owns that); it is to tell the
/// author which concrete import/syntax/runner mistake the machine saw,
/// instead of making it guess from a lossy one-word classification.
fn output_tail(stdout: &str, stderr: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.extend(stdout.lines().rev().take(18).collect::<Vec<_>>().into_iter().rev().map(|l| format!("stdout| {l}")));
    lines.extend(stderr.lines().rev().take(10).collect::<Vec<_>>().into_iter().rev().map(|l| format!("stderr| {l}")));
    let joined = lines.join("\n");
    let truncated: String = joined.chars().take(2400).collect();
    crate::sec_redact::redact_secrets(&truncated)
}

/// Parse the test-author child's contract lines. The child reports where
/// it put the reproduction — machine-parseable, never implied:
///   TEST_FILE: relative/path/test_x.rs
///   TEST_NAME: tests::sec_repro  (or nodeid final segment / vitest text)
pub fn parse_test_contract(report: &str) -> Option<(String, String)> {
    let mut file = None;
    let mut name = None;
    for line in report.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("TEST_FILE:") {
            file = Some(rest.trim().to_string());
        }
        if let Some(rest) = t.strip_prefix("TEST_NAME:") {
            name = Some(rest.trim().to_string());
        }
    }
    match (file, name) {
        (Some(f), Some(n)) if !f.is_empty() && !n.is_empty() => Some((f, n)),
        _ => None,
    }
}

/// A contract-reported path is untrusted input. It must name a file
/// inside the workspace: no absolute paths, drive prefixes, rooted paths,
/// or parent traversal. This is separate from the child's write-tool
/// confinement — the orchestrator itself reads and, in the explicit
/// no-test cleanup lane, may delete machine-created candidates.
fn safe_contract_relative_path(raw: &str) -> Result<std::path::PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("empty TEST_FILE path".to_string());
    }
    // Validate lexically across BOTH slash styles. std::path semantics are
    // platform-dependent, while the contract is not: "C:/x" must be unsafe
    // in Linux CI exactly as it is on the Windows host, and "..\\x" must
    // be unsafe on Unix exactly as it is on Windows.
    let bytes = raw.as_bytes();
    let windows_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\');
    let rooted = raw.starts_with('/') || raw.starts_with('\\') || windows_drive;
    let traverses = raw.split(['/', '\\']).any(|part| part == "..");
    if rooted || traverses {
        return Err(format!("TEST_FILE must be a confined relative path inside the workspace, got {raw:?}"));
    }
    Ok(std::path::PathBuf::from(raw))
}

fn same_project_path(a: &Path, b: &Path) -> bool {
    a.display().to_string().replace('\\', "/") == b.display().to_string().replace('\\', "/")
}

fn looks_like_test_file(rel: &Path, framework: Framework) -> bool {
    let normalized = rel.display().to_string().replace('\\', "/").to_ascii_lowercase();
    let name = rel.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match framework {
        Framework::Pytest => normalized.starts_with("tests/") && name.starts_with("test_") && name.ends_with(".py"),
        Framework::Cargo => normalized.starts_with("tests/") && name.ends_with(".rs"),
        Framework::Vitest => name.contains(".test.") || name.contains(".spec.") || normalized.starts_with("tests/") || normalized.starts_with("__tests__/"),
    }
}

/// Remove superseded test files the author itself created. A first
/// broken oracle must not ride into the final diff beside the second,
/// valid reproduction — and an unreported no-contract file must not
/// strand the run in an ordering violation the child cannot repair (it
/// has no delete tool). Only files proven absent in the pre-authoring
/// manifest are removable; user-owned pre-existing files are untouchable.
fn cleanup_stale_authoring_candidates(
    workspace: &Path,
    snapshot: &crate::sec_snapshot::WorkspaceSnapshot,
    candidates: &[PathBuf],
    keep: &Path,
    framework: Framework,
) {
    let mut stale: Vec<(PathBuf, bool)> = candidates.iter().map(|p| (p.clone(), true)).collect();
    for changed in snapshot.diff_since().changed_files {
        if looks_like_test_file(&changed, framework) && !stale.iter().any(|(p, _)| same_project_path(p, &changed)) {
            stale.push((changed, false));
        }
    }
    for (rel, explicit_candidate) in stale {
        let machine_authored_test = explicit_candidate || looks_like_test_file(&rel, framework);
        if same_project_path(&rel, keep) || snapshot.manifest.contains_key(&rel) || !machine_authored_test {
            continue;
        }
        let path = workspace.join(&rel);
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Files the authoring phase changed beyond its one reproduction test.
/// The baseline snapshot predates the child, so this is mechanical order
/// enforcement rather than trust in the instruction "do not modify
/// source yet". Any hit voids the authoring attempt before the probe.
pub fn authoring_changes_outside(snapshot: &crate::sec_snapshot::WorkspaceSnapshot, test_file_rel: &Path) -> Vec<PathBuf> {
    snapshot
        .diff_since()
        .changed_files
        .into_iter()
        .filter(|changed| !same_project_path(changed, test_file_rel))
        .collect()
}

/// Ground truth over reports: the test names physically present in the
/// file the author wrote, per framework convention. The machine reads
/// the file — it never trusts the child's word for what exists.
pub fn extract_test_names(file_contents: &str, framework: Framework) -> Vec<String> {
    match framework {
        Framework::Pytest => {
            let re = regex::Regex::new(r"(?m)^def (test_\w+)").unwrap();
            re.captures_iter(file_contents).map(|c| c[1].to_string()).collect()
        }
        Framework::Cargo => {
            let re = regex::Regex::new(r"(?m)^\s*(?:pub\s+)?fn (\w+)").unwrap();
            re.captures_iter(file_contents).map(|c| c[1].to_string()).collect()
        }
        Framework::Vitest => {
            let re = regex::Regex::new(r#"(?:test|it)\(\s*["']([^"']+)"#).unwrap();
            re.captures_iter(file_contents).map(|c| c[1].to_string()).collect()
        }
    }
}

/// Pytest reproductions must use pytest's unique `tmp_path` root. The
/// live ladder failure mode this prevents is subtle and expensive: a
/// fixed canary immediately outside `tempfile.mkdtemp()` lands in the
/// SHARED system temp parent, survives the failing run, and every later
/// run fails on a stale artifact regardless of whether the patch works.
/// That is not evidence — it is test-authored environmental contamination.
fn pytest_repro_hygiene_error(contents: &str) -> Option<&'static str> {
    if !contents.contains("tmp_path") {
        return Some("pytest reproduction must use the built-in tmp_path fixture as its single controlled temporary root");
    }
    if contents.contains("tempfile.mkdtemp") || contents.contains("TemporaryDirectory") {
        return Some("do not use tempfile.mkdtemp/TemporaryDirectory in the reproduction; create every experiment inside tmp_path so pytest gives each run a unique clean tree");
    }
    None
}

/// Resolve the reproductions real identity: the reported name wins when
/// it exists in the file; exactly-one-test files are unambiguous even
/// when the report was sloppy (the file is ground truth, not the report);
/// anything else is an honest refusal. Returns (display_name, runnable_target).
pub fn resolve_test_identity(
    reported_file: &str,
    reported_name: &str,
    file_contents: &str,
    framework: Framework,
) -> Result<(String, String), String> {
    let real_names = extract_test_names(file_contents, framework);
    if real_names.iter().any(|n| n.as_str() == reported_name || reported_name.ends_with(n.as_str())) {
        let matched = real_names.iter().find(|n| n.as_str() == reported_name || reported_name.ends_with(n.as_str())).unwrap().clone();
        return Ok((matched.clone(), runnable_target(reported_file, &matched, framework)));
    }
    if real_names.len() == 1 {
        // One test in the file: the child wrote exactly what it was told
        // to write and merely misreported the name. The file — not the
        // report — is what the machine runs.
        let only = real_names[0].clone();
        return Ok((only.clone(), runnable_target(reported_file, &only, framework)));
    }
    Err(format!(
        "reported TEST_NAME '{reported_name}' not found in {reported_file}; file contains: {}",
        if real_names.is_empty() { "no tests at all".to_string() } else { real_names.join(", ") }
    ))
}

/// The framework-correct invocation target: pytest needs file::name
/// nodeids, cargo a substring filter, vitest the test text.
fn runnable_target(file: &str, name: &str, framework: Framework) -> String {
    match framework {
        Framework::Pytest => format!("{}::{}", file.replace('\\', "/"), name),
        _ => name.to_string(),
    }
}

/// The patch-writer port over a delegated child. One session across all
/// rounds — the child remembers its own failed attempts, which is exactly
/// what iteration needs. The failure feedback goes in verbatim.
pub struct DelegatedPatchWriter<F> {
    pub run_round: F,
}

#[async_trait::async_trait]
impl<F, Fut> PatchWriter for DelegatedPatchWriter<F>
where
    F: FnMut(usize, Option<String>) -> Fut + Send,
    Fut: std::future::Future<Output = anyhow::Result<bool>> + Send,
{
    async fn write_patch(&mut self, round: usize, last_failure: Option<&str>) -> anyhow::Result<bool> {
        (self.run_round)(round, last_failure.map(|s| s.to_string())).await
    }
}

/// The re-attacker port over a fresh delegated child.
pub struct DelegatedReAttacker<F> {
    pub run_once: F,
}

#[async_trait::async_trait]
impl<F, Fut> ReAttacker for DelegatedReAttacker<F>
where
    F: FnMut(String, String) -> Fut + Send,
    Fut: std::future::Future<Output = anyhow::Result<String>> + Send,
{
    async fn reattack(&mut self, diff: &str, finding_description: &str) -> anyhow::Result<String> {
        (self.run_once)(diff.to_string(), finding_description.to_string()).await
    }
}

/// Derive the cheap pattern-level variant template from the PRE-PATCH
/// snapshot line when the caller did not provide a richer normalized
/// pattern. The exact vulnerable operation is literalized, never treated
/// as regex syntax — a user override remains the way to express a broader
/// class pattern deliberately.
fn derive_variant_pattern(
    workspace: &Path,
    snapshot: &crate::sec_snapshot::WorkspaceSnapshot,
    patched_file: &Path,
    patched_line: u32,
) -> Option<String> {
    if patched_line == 0 {
        return None;
    }
    let rel = if patched_file.is_absolute() {
        patched_file.strip_prefix(workspace).ok()?.to_path_buf()
    } else {
        patched_file.to_path_buf()
    };
    let before = std::fs::read_to_string(snapshot.snapshot_dir.join(rel)).ok()?;
    let line = before.lines().nth((patched_line - 1) as usize)?.trim();
    if line.len() < 6 {
        return None;
    }
    Some(regex::escape(line))
}

/// Read-only repository baseline required by the spec. The hash-manifest
/// snapshot is the non-git equivalent; these git facts make provenance
/// explicit when a repository does exist.
#[derive(Debug, Clone)]
pub struct RepoBaseline {
    pub is_git: bool,
    pub head: Option<String>,
    pub status_porcelain: String,
    pub dirty_entries: Vec<String>,
}

fn git_read(workspace: &Path, args: &[&str]) -> Option<String> {
    let mut argv: Vec<String> = vec!["git".into(), "-C".into(), workspace.display().to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    if !crate::sec_ladder::git_invocation_allowed(&argv) {
        return None;
    }
    let out = std::process::Command::new("git").args(&argv[1..]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn capture_repo_baseline(workspace: &Path) -> RepoBaseline {
    let head = git_read(workspace, &["rev-parse", "HEAD"]);
    let status = git_read(workspace, &["status", "--porcelain"]).unwrap_or_default();
    let dirty_entries = status.lines().filter(|l| !l.trim().is_empty()).map(|l| l.to_string()).collect();
    RepoBaseline { is_git: head.is_some(), head, status_porcelain: status, dirty_entries }
}

/// One read-only history hint for class-level variant review. This is
/// context, not evidence: a prior fix/CVE commit tells the reviewer where
/// this bug class hurt before, while the mechanical sweep remains the
/// source of concrete candidate locations.
pub fn git_security_history(workspace: &Path) -> Option<String> {
    git_read(
        workspace,
        &[
            "log",
            "--oneline",
            "--max-count=20",
            "--regexp-ignore-case",
            "--grep=fix",
            "--grep=cve",
            "--grep=security",
        ],
    )
    .filter(|s| !s.is_empty())
}

/// The full orchestrated run. `author_test` is the phase-A child call,
/// `patch_round` the iterating writer, `reattack` the fresh reviewer —
/// the CLI wires them to run_delegated; tests can script them.
pub async fn orchestrate_patch<A, AFut, P, PFut, R, RFut>(
    workspace: &Path,
    finding_description: &str,
    variant_pattern: Option<&str>,
    patched_file_hint: &Path,
    patched_line: u32,
    max_rounds: usize,
    poc: Option<PocRetest>,
    accept_no_failing_test: bool,
    repo_baseline_override: Option<RepoBaseline>,
    author_test: A,
    patch_round: P,
    reattack: R,
) -> anyhow::Result<PatchOutcome>
where
    A: FnMut(Option<String>) -> AFut + Send,
    AFut: std::future::Future<Output = anyhow::Result<String>> + Send,
    P: FnMut(usize, Option<String>) -> PFut + Send,
    PFut: std::future::Future<Output = anyhow::Result<bool>> + Send,
    R: FnMut(String, String) -> RFut + Send,
    RFut: std::future::Future<Output = anyhow::Result<String>> + Send,
{
    let framework = Framework::detect(workspace)
        .ok_or_else(|| anyhow::anyhow!("no recognized test framework (Cargo.toml/pytest.ini/package.json) in {}", workspace.display()))?;
    let repo_baseline = repo_baseline_override.unwrap_or_else(|| capture_repo_baseline(workspace));

    // The run artifact directory exists before the first child writes
    // anything: the baseline snapshot must precede even the reproduction
    // test, or the final diff cannot honestly include that test as added.
    let evidence_run = format!(
        "run-{}-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
        std::process::id()
    );
    let evidence_dir = workspace.join(".opaline").join("sec-patch").join(evidence_run);
    let snapshot = crate::sec_snapshot::capture_workspace_snapshot(workspace, &evidence_dir.join("baseline-files"))?;

    // Phase A — the reproduction contract: the child authors the minimal
    // failing test BEFORE any patching. Authoring is NOT an evidence
    // step (the ladder is) — retrying it with corrective feedback costs
    // tokens, never honesty. Up to 3 attempts; every failure mode feeds
    // back verbatim so the child can correct what it actually did wrong.
    let mut author_test = author_test;
    let mut feedback: Option<String> = None;
    let mut contracted: Option<(String, String, String)> = None;
    let mut authored_candidates: Vec<std::path::PathBuf> = Vec::new();
    let mut test_file = workspace.join("__nonexistent__");
    for attempt in 1..=3u32 {
        let author_report = author_test(feedback.clone()).await?;
        let Some((test_file_rel, test_name)) = parse_test_contract(&author_report) else {
            let changed = snapshot.diff_since().changed_files;
            let test_like = changed.iter().filter(|p| looks_like_test_file(p, framework)).collect::<Vec<_>>();
            let non_test = changed.iter().filter(|p| !looks_like_test_file(p, framework)).map(|p| p.display().to_string()).collect::<Vec<_>>();
            feedback = Some(if !non_test.is_empty() {
                format!(
                    "Ordering violation: before proving a reproduction you modified non-test files: {}. Restore them byte-for-byte. You also omitted the required contract lines. The reproduction phase may add exactly one test file and nothing else.",
                    non_test.join(", ")
                )
            } else if test_like.len() == 1 {
                format!(
                    "Your report contained no TEST_FILE/TEST_NAME contract lines, although you appear to have written {}. If that is the reproduction file, verify/fix it and end with exactly:\nTEST_FILE: {}\nTEST_NAME: <exact test function name copied character-for-character from the file>",
                    test_like[0].display(),
                    test_like[0].display()
                )
            } else {
                "Your report contained no TEST_FILE/TEST_NAME contract lines. You MUST actually write the file using the write_file tool and end with exactly:\nTEST_FILE: <relative path>\nTEST_NAME: <exact test function name copied character-for-character from the file>"
                    .to_string()
            });
            eprintln!("[sec-patch] author attempt {attempt}: no contract lines in report");
            continue;
        };
        let safe_test_rel = match safe_contract_relative_path(&test_file_rel) {
            Ok(path) => path,
            Err(err) => {
                feedback = Some(format!(
                    "Your TEST_FILE report is unsafe: {err}. Report a relative path confined inside the workspace and actually create the test there."
                ));
                eprintln!("[sec-patch] author attempt {attempt}: unsafe TEST_FILE path rejected");
                continue;
            }
        };
        authored_candidates.push(safe_test_rel.clone());
        test_file = workspace.join(&safe_test_rel);
        if !test_file.exists() {
            feedback = Some(format!(
                "You reported TEST_FILE {test_file_rel} but that file does not exist — you never wrote it. Actually create it with the write_file tool this time, then report the contract."
            ));
            eprintln!("[sec-patch] author attempt {attempt}: reported file missing on disk");
            continue;
        }
        let contents = std::fs::read_to_string(&test_file)?;
        cleanup_stale_authoring_candidates(workspace, &snapshot, &authored_candidates, &safe_test_rel, framework);
        let outside_authoring = authoring_changes_outside(&snapshot, &safe_test_rel);
        if !outside_authoring.is_empty() {
            let names = outside_authoring.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
            feedback = Some(format!(
                "Ordering violation: before the reproduction was proven you modified files outside TEST_FILE: {names}. Restore those files byte-for-byte to their original content. The reproduction phase may add exactly one test file and nothing else."
            ));
            eprintln!("[sec-patch] author attempt {attempt}: source modified before reproduction proof — ordering rejected");
            continue;
        }
        if framework == Framework::Pytest {
            if let Some(hygiene) = pytest_repro_hygiene_error(&contents) {
                feedback = Some(format!(
                    "Reproduction hygiene violation: {hygiene}. A stale canary in the shared system temp directory is environmental contamination, not a measurable exploit transition. Rewrite the test accordingly and keep the contract lines."
                ));
                eprintln!("[sec-patch] author attempt {attempt}: {hygiene}");
                continue;
            }
        }
        match resolve_test_identity(&test_file_rel, &test_name, &contents, framework) {
            Ok((resolved_name, runnable)) => {
                if resolved_name != test_name {
                    eprintln!("[sec-patch] contract note: reported '{test_name}' — file ground truth '{resolved_name}', running the file");
                }
                // The reproduction proof is part of AUTHORING, verified by
                // the machine before the ladder ever starts: the test must
                // be assertion-red on the current, unpatched code. A green
                // repro is a broken oracle — the child gets the mechanical
                // outcome verbatim and re-authors. Authoring is not evidence;
                // iterating it costs tokens, never honesty.
                let probe_cfg = crate::sec_ladder::LadderConfig {
                    repro: Some(SecurityRepro {
                        target_test: runnable.clone(),
                        security_test_file: test_file.clone(),
                        test_command: framework.test_command(&runnable),
                    }),
                    accept_no_failing_test: false,
                    suite_command: framework.suite_command(),
                    runner: framework.runner_kind(),
                    poc: None,
                    max_rounds: 1,
                    cwd: workspace.to_path_buf(),
                    timeout: std::time::Duration::from_secs(300),
                    evidence_dir: None,
                };
                // Run the probe with the full outcome, not just the bool —
                // error-red and green are different diseases needing
                // different medicine in the feedback.
                let probe = {
                    let exec = crate::sec_ladder::SystemExecutor;
                    match exec.run(&probe_cfg.repro.as_ref().unwrap().test_command, &probe_cfg.cwd, probe_cfg.timeout).await {
                        Ok((code, stdout, stderr)) => Some((crate::sec_ladder::parse_outcome(framework.runner_kind(), &stdout, &stderr, code, &runnable), stdout, stderr)),
                        Err(_) => None,
                    }
                };
                match probe {
                    Some((crate::sec_patch::TestRunOutcome::TargetTestFailed, _, _)) => {
                        contracted = Some((test_file_rel.clone(), resolved_name, runnable));
                        break;
                    }
                    Some((crate::sec_patch::TestRunOutcome::TargetTestErrorred(err), stdout, stderr)) => {
                        feedback = Some(format!(
                            "Your test CRASHES with {err} before it can test anything — the bug is in the TEST CODE ITSELF, not the oracle logic. Common cause: tempfile.TemporaryDirectory() yields a plain str, not a Path — wrap it: Path(tmpdir).parent. Runner output tail:\n{}\nFix the test so it runs to completion and FAILS by assertion on the current vulnerable code.",
                            output_tail(&stdout, &stderr)
                        ));
                        eprintln!("[sec-patch] author attempt {attempt}: test crashes with {err} — broken test code, retrying");
                        continue;
                    }
                    Some((crate::sec_patch::TestRunOutcome::CompileOrCollectionError, stdout, stderr)) => {
                        feedback = Some(format!(
                            "Your test does not even collect/compile, so it proves nothing. This is broken TEST CODE — read the target source file, copy the exact function/module names that actually exist, and fix the import or syntax. Runner output tail:\n{}",
                            output_tail(&stdout, &stderr)
                        ));
                        eprintln!("[sec-patch] author attempt {attempt}: collection/compile error — broken test code, retrying");
                        continue;
                    }
                    Some((crate::sec_patch::TestRunOutcome::RunnerError(err), stdout, stderr)) => {
                        feedback = Some(format!(
                            "The test runner itself failed before producing evidence: {err}. Fix the test or invocation shape; do not treat this as reproduction. Runner output tail:\n{}",
                            output_tail(&stdout, &stderr)
                        ));
                        eprintln!("[sec-patch] author attempt {attempt}: runner error — no evidence, retrying");
                        continue;
                    }
                    _ => {
                        feedback = Some(format!(
                            "Your test {runnable} PASSED on the current vulnerable code — it does not reproduce the defect. The oracle is wrong: check WHERE the escaped canary actually lands relative to the extraction destination — '../' escapes exactly ONE directory level per component, and the canary lands inside the temp tree you control, so assert against a path INSIDE your TemporaryDirectory tree, never its parent. Rewrite the test so it FAILS by assertion on the current code. Keep the same contract lines."
                        ));
                        eprintln!("[sec-patch] author attempt {attempt}: test green on vulnerable code — broken oracle, retrying");
                        continue;
                    }
                }
            }
            Err(e) => {
                feedback = Some(format!("Contract invalid: {e}. Write exactly one failing test and report its true name."));
                eprintln!("[sec-patch] author attempt {attempt}: {e}");
                continue;
            }
        }
    }
    let (repro, test_file_rel, test_name) = match contracted {
        Some((test_file_rel, resolved_name, runnable)) => {
            let repro = SecurityRepro {
                target_test: runnable.clone(),
                security_test_file: test_file,
                test_command: framework.test_command(&runnable),
            };
            (Some(repro), Some(test_file_rel), Some(resolved_name))
        }
        None if accept_no_failing_test => {
            // Broken authoring attempts are machine-generated artifacts,
            // not patch content. Remove only files proven absent from the
            // pre-authoring snapshot; anything the user already owned is
            // untouchable even if the child violated the add-only contract.
            cleanup_stale_authoring_candidates(workspace, &snapshot, &authored_candidates, Path::new("__no_reproduction_test__"), framework);
            eprintln!("[sec-patch] WARNING: no valid fail-to-pass test after 3 attempts; continuing only because --accept-no-failing-test was explicit — rung1 will be marked skipped_no_failing_test_accepted and the result can never be full proof");
            (None, None, None)
        }
        None => anyhow::bail!("test-author never produced a valid reproduction contract in 3 attempts — refusing to patch without proof machinery"),
    };

    let cfg = LadderConfig {
        repro,
        accept_no_failing_test,
        suite_command: framework.suite_command(),
        runner: framework.runner_kind(),
        poc,
        max_rounds,
        cwd: workspace.to_path_buf(),
        timeout: Duration::from_secs(600),
        evidence_dir: Some(evidence_dir),
    };

    let derived_variant_pattern = derive_variant_pattern(workspace, &snapshot, patched_file_hint, patched_line);

    // The diff is computed against the pre-authoring snapshot, not against
    // git HEAD: untracked repro tests are real diff entries, non-git
    // workspaces work identically, and user-dirty content already present
    // at baseline is never attributed to the patch.
    let latest_diff = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let latest_diff_writer = latest_diff.clone();
    let snapshot_for_diff = snapshot.clone();
    let diff_capture = Box::new(move || {
        let diff = snapshot_for_diff.diff_since().unified_diff;
        *latest_diff_writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = diff.clone();
        diff
    }) as Box<dyn Fn() -> String + Send>;

    let task = PatchTask { cfg, finding_description: finding_description.to_string(), diff_capture };
    let exec = SystemExecutor;
    let mut writer = DelegatedPatchWriter { run_round: patch_round };
    let mut attacker = DelegatedReAttacker { run_once: reattack };

    let report = drive_ladder(&exec, &task, &mut writer, &mut attacker).await?;

    // The final diff is owed on failure exactly as on success. Rung 4 is
    // the only consumer that needed it mid-loop; a run exhausted at
    // rung1/2/3 otherwise used to export an empty diff even though the
    // writer's partial patch was physically present. Recompute from the
    // pinned baseline after the drive instead of trusting capture timing.
    let diff = snapshot.diff_since().unified_diff;
    *latest_diff.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = diff.clone();

    // Variant sweep runs only when the ladder earned it — a failed patch
    // proves nothing about the class. The final diff feeds fix-site
    // exclusion: the surviving vulnerable-looking call directly inside
    // the patch hunk is the guarded original site, not a sibling variant.
    let variants = if matches!(report.terminal, LadderTerminal::RetestPassed | LadderTerminal::RetestPassedStaticOnly) {
        match variant_pattern.map(str::to_string).or(derived_variant_pattern) {
            Some(pat) => crate::sec_variant::variant_sweep(workspace, &pat, patched_file_hint, patched_line, Some(&diff)).unwrap_or_default(),
            None => vec![],
        }
    } else {
        vec![]
    };
    Ok(PatchOutcome { report, variants, test_file_rel, test_name, repo_baseline, diff, workspace_root: workspace.to_path_buf() })
}

pub struct PatchOutcome {
    pub report: crate::sec_ladder::LadderReport,
    pub variants: Vec<crate::sec_variant::VariantHit>,
    /// Workspace the sweep physically scanned. In copy mode this is the
    /// isolated copy; user-facing variant coordinates are made relative
    /// to it so they name the original project's paths, not ephemeral
    /// machine directories.
    pub workspace_root: PathBuf,
    /// Final snapshot diff exactly as the independent reviewer saw it.
    pub diff: String,
    /// None only in the explicit user-accepted no-direct-test lane.
    pub test_file_rel: Option<String>,
    pub test_name: Option<String>,
    pub repo_baseline: RepoBaseline,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framework_detection_prefers_cargo_then_python_then_node() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(Framework::detect(tmp.path()), None);
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]").unwrap();
        assert_eq!(Framework::detect(tmp.path()), Some(Framework::Cargo));
    }

    #[test]
    fn contract_paths_are_confined_to_workspace_relative_paths() {
        assert!(super::safe_contract_relative_path("tests/security/test_x.py").is_ok());
        assert!(super::safe_contract_relative_path("../outside.py").is_err());
        assert!(super::safe_contract_relative_path("/tmp/outside.py").is_err());
        assert!(super::safe_contract_relative_path("C:/Windows/evil.py").is_err());
    }

    #[test]
    fn contract_parser_requires_both_coordinates() {
        assert_eq!(
            parse_test_contract("done\nTEST_FILE: tests/sec_test.rs\nTEST_NAME: tests::sec_repro\n"),
            Some(("tests/sec_test.rs".to_string(), "tests::sec_repro".to_string()))
        );
        assert_eq!(parse_test_contract("TEST_FILE: x.rs"), None, "missing name — no contract");
        assert_eq!(parse_test_contract("I wrote the test you wanted"), None, "prose is not a contract");
    }

    #[test]
    fn ground_truth_resolution_reads_the_file_not_the_report() {
        let body = "import os

def test_path_traversal_in_extract_archive():
    assert False
";
        // exact report resolves to the pytest nodeid
        let (name, runnable) = resolve_test_identity("tests/test_unpack.py", "test_path_traversal_in_extract_archive", body, Framework::Pytest).unwrap();
        assert_eq!(name, "test_path_traversal_in_extract_archive");
        assert_eq!(runnable, "tests/test_unpack.py::test_path_traversal_in_extract_archive");
        // sloppy report but exactly one test in the file — file is ground truth
        let (name2, _) = resolve_test_identity("tests/test_unpack.py", "test_path_traversal_in_extract_archive_fails_if_vuln_exists", body, Framework::Pytest).unwrap();
        assert_eq!(name2, "test_path_traversal_in_extract_archive");
        // sloppy report with MULTIPLE tests — ambiguous, honest refusal
        let multi = "def test_a():
    pass
def test_b():
    pass
";
        assert!(resolve_test_identity("tests/x.py", "test_nonexistent", multi, Framework::Pytest).is_err());
        // windows backslashes normalize in the nodeid
        let (_, r3) = resolve_test_identity("tests\test_unpack.py", "test_path_traversal_in_extract_archive", body, Framework::Pytest).unwrap();
        assert!(!r3.contains(92u8 as char), "{r3}");
    }

    #[test]
    fn variant_pattern_derives_from_the_prepatch_snapshot_line() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("src/unpack.py"), "import os\n\n        target = os.path.join(dest, name)\n").unwrap();
        let snap = crate::sec_snapshot::capture_workspace_snapshot(tmp.path(), &tmp.path().join(".opaline/test-snap")).unwrap();
        let derived = derive_variant_pattern(tmp.path(), &snap, &tmp.path().join("src/unpack.py"), 3).unwrap();
        assert_eq!(derived, regex::escape("target = os.path.join(dest, name)"));
        assert!(regex::Regex::new(&derived).unwrap().is_match("target = os.path.join(dest, name)"));
        assert!(derive_variant_pattern(tmp.path(), &snap, &tmp.path().join("src/unpack.py"), 0).is_none());
    }

    #[test]
    fn authoring_boundary_sees_source_edits_but_allows_the_one_test_file() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("src.py"), "vulnerable\n").unwrap();
        let snap = crate::sec_snapshot::capture_workspace_snapshot(tmp.path(), &tmp.path().join(".opaline/snap")).unwrap();
        std::fs::create_dir_all(tmp.path().join("tests")).unwrap();
        std::fs::write(tmp.path().join("tests/test_sec.py"), "def test_sec():\n    assert False\n").unwrap();
        assert!(authoring_changes_outside(&snap, Path::new("tests/test_sec.py")).is_empty());
        std::fs::write(tmp.path().join("src.py"), "premature edit\n").unwrap();
        let outside = authoring_changes_outside(&snap, Path::new("tests/test_sec.py"));
        assert_eq!(outside, vec![PathBuf::from("src.py")], "premature source edit must be named exactly: {outside:?}");
    }

    #[test]
    fn stale_authoring_candidates_are_removed_only_when_machine_created() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = crate::sec_snapshot::capture_workspace_snapshot(tmp.path(), &tmp.path().join(".opaline/snap")).unwrap();
        std::fs::write(tmp.path().join("old_test.py"), "broken\n").unwrap();
        std::fs::write(tmp.path().join("new_test.py"), "valid\n").unwrap();
        cleanup_stale_authoring_candidates(tmp.path(), &snap, &[PathBuf::from("old_test.py"), PathBuf::from("new_test.py")], Path::new("new_test.py"), Framework::Pytest);
        assert!(!tmp.path().join("old_test.py").exists(), "superseded machine-created test must not enter the final diff");
        assert!(tmp.path().join("new_test.py").exists());

        std::fs::write(tmp.path().join("user_test.py"), "user owned\n").unwrap();
        let snap2 = crate::sec_snapshot::capture_workspace_snapshot(tmp.path(), &tmp.path().join(".opaline/snap2")).unwrap();
        std::fs::write(tmp.path().join("user_test.py"), "overwritten\n").unwrap();
        cleanup_stale_authoring_candidates(tmp.path(), &snap2, &[PathBuf::from("user_test.py")], Path::new("new_test.py"), Framework::Pytest);
        assert!(tmp.path().join("user_test.py").exists(), "pre-existing user files are never cleanup targets");
    }

    #[test]
    fn unreported_machine_created_test_orphans_are_cleanup_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = crate::sec_snapshot::capture_workspace_snapshot(tmp.path(), &tmp.path().join(".opaline/snap")).unwrap();
        std::fs::create_dir_all(tmp.path().join("tests")).unwrap();
        std::fs::write(tmp.path().join("tests/test_orphan.py"), "broken unreported oracle\n").unwrap();
        std::fs::write(tmp.path().join("tests/test_current.py"), "valid oracle\n").unwrap();
        cleanup_stale_authoring_candidates(tmp.path(), &snap, &[], Path::new("tests/test_current.py"), Framework::Pytest);
        assert!(!tmp.path().join("tests/test_orphan.py").exists(), "no-contract author artifacts must not poison later attempts or final diffs");
        assert!(tmp.path().join("tests/test_current.py").exists());
    }

    #[test]
    fn pytest_hygiene_rejects_shared_temp_parent_canaries() {
        let dirty = "import tempfile\n\ndef test_x():\n    root = tempfile.mkdtemp()\n    assert root\n";
        assert!(pytest_repro_hygiene_error(dirty).is_some());
        let shared_temp_even_with_tmp_path = "def test_x(tmp_path):\n    root = tempfile.mkdtemp()\n    assert root\n";
        assert!(pytest_repro_hygiene_error(shared_temp_even_with_tmp_path).unwrap().contains("tempfile"));
        let clean = "def test_x(tmp_path):\n    root = tmp_path / 'case'\n    assert root\n";
        assert_eq!(pytest_repro_hygiene_error(clean), None);
    }

    #[tokio::test]
    async fn hallucinated_contract_is_refused_before_any_patching() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]").unwrap();
        // the child claims a test file that does not exist
        let result = orchestrate_patch(
            tmp.path(),
            "traversal in unpack",
            None,
            Path::new("src/unpack.rs"),
            10,
            3,
            None,
            false,
            None,
            |_| async { Ok("TEST_FILE: nonexistent/test.rs\nTEST_NAME: x".to_string()) },
            |_, _| async { Ok(true) },
            |_, _| async { Ok(String::new()) },
        )
        .await;
        assert!(result.is_err());
        let dbg = format!("{:?}", result.err());
        assert!(dbg.contains("never produced a valid reproduction contract"), "{dbg}");
    }
}
