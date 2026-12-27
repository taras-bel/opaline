//! The ladder state machine (O5-10 slice B). The MODEL writes patches;
//! this machine evaluates them. Iteration discipline is mechanical: at
//! most max_rounds full cycles, then the honest exhausted stop — never
//! an endless repair loop. Command execution carries the same
//! constraints as the shell tool: explicit timeout, tree-kill on expiry,
//! no zombie runners.

use crate::sec_patch::{
    file_sha256, parse_cargo_test_output, parse_pytest_output, parse_vitest_output, LadderTerminal, TestRunOutcome,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerKind {
    Cargo,
    Pytest,
    Vitest,
}

#[derive(Debug, Clone)]
pub struct LadderConfig {
    /// The fail-to-pass test identifier (cargo path, pytest nodeid final
    /// segment, or vitest test text).
    pub target_test: String,
    /// The file the security test lives in — the TOCTOU pin target.
    pub security_test_file: PathBuf,
    /// Runs ONLY the target test (e.g. cargo test <filter>, pytest <nodeid>).
    pub test_command: Vec<String>,
    /// Runs the package/module suite for regression comparison.
    pub suite_command: Vec<String>,
    pub runner: RunnerKind,
    /// Whether a detonating PoC oracle exists for this finding. False
    /// means rung 2 is honestly skipped and the terminal badge is
    /// static-only — never silently full proof.
    pub has_poc: bool,
    /// Hard cap on full patch cycles — spec-fixed at 3.
    pub max_rounds: usize,
    pub cwd: PathBuf,
    pub timeout: Duration,
    /// Where machine evidence is written. None is valid in pure unit
    /// fixtures; production always sets it because a ladder table without
    /// evidence paths is a claim, not proof.
    pub evidence_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RungOutcome {
    Pass,
    Fail(String),
    Skipped(String),
}

impl RungOutcome {
    pub fn is_pass(&self) -> bool {
        matches!(self, RungOutcome::Pass)
    }
}

#[derive(Debug, Clone)]
pub struct Baseline {
    /// Tests already failing BEFORE the patch — neither successes nor
    /// the patch's fault. The regression rung diffs against this set.
    pub failing_tests: Vec<String>,
    /// The TOCTOU pin: sha256 of the security test at capture time.
    pub security_test_sha: String,
    /// Evidence for the baseline suite invocation itself.
    pub evidence: Vec<(String, PathBuf)>,
}

#[derive(Debug)]
pub struct RoundReport {
    pub round: usize,
    pub rung1: RungOutcome,
    pub rung2: RungOutcome,
    pub rung3: RungOutcome,
    /// Independent re-attack / simplification. Filled by the driver —
    /// the local evaluator only earns the right to attempt it.
    pub rung4: RungOutcome,
    /// `(label, path)` pairs for every command/verdict artifact this round.
    pub evidence: Vec<(String, PathBuf)>,
}

#[derive(Debug)]
pub struct LadderReport {
    pub terminal: LadderTerminal,
    pub rounds: Vec<RoundReport>,
    /// Baseline failures that were already red before the patch — the
    /// report must enumerate them rather than imply the patch fixed or
    /// caused them.
    pub preexisting_failures: Vec<String>,
    /// Evidence for baseline/step-zero measurements that precede rounds.
    pub prelude_evidence: Vec<(String, PathBuf)>,
    /// The run artifact directory, when evidence persistence is enabled.
    pub evidence_dir: Option<PathBuf>,
}

/// Command execution with the same discipline as the shell tool.
/// A trait so tests inject the fixture executor — the spec's preferred
/// shape: no cold rustc inside unit tests.
#[async_trait::async_trait]
pub trait RungExecutor: Send + Sync {
    async fn run(&self, argv: &[String], cwd: &Path, timeout: Duration) -> anyhow::Result<(i32, String, String)>;
}

/// The real executor — production commands through tokio::process with
/// timeout and tree-kill.
pub struct SystemExecutor;

#[async_trait::async_trait]
impl RungExecutor for SystemExecutor {
    async fn run(&self, argv: &[String], cwd: &Path, timeout: Duration) -> anyhow::Result<(i32, String, String)> {
        let Some((prog, args)) = argv.split_first() else {
            anyhow::bail!("empty argv");
        };
        let mut cmd = tokio::process::Command::new(prog);
        cmd.args(args)
            .current_dir(cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let pid = child.id();
        let wait = child.wait_with_output();
        match tokio::time::timeout(timeout, wait).await {
            Ok(Ok(output)) => Ok((
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => {
                if let Some(pid) = pid {
                    #[cfg(windows)]
                    {
                        let _ = tokio::process::Command::new("taskkill")
                            .args(["/PID", &pid.to_string(), "/T", "/F"])
                            .output()
                            .await;
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = tokio::process::Command::new("kill").args(["-9", &pid.to_string()]).output().await;
                    }
                }
                anyhow::bail!("command timed out after {}s", timeout.as_secs())
            }
        }
    }
}

pub(crate) fn parse_outcome(kind: RunnerKind, stdout: &str, stderr: &str, code: i32, target: &str) -> TestRunOutcome {
    match kind {
        RunnerKind::Cargo => parse_cargo_test_output(stdout, stderr, code, target),
        RunnerKind::Pytest => parse_pytest_output(stdout, stderr, code, target),
        RunnerKind::Vitest => parse_vitest_output(stdout, stderr, code, target),
    }
}

fn runner_target_matches(kind: RunnerKind, reported: &str, target: &str) -> bool {
    match kind {
        RunnerKind::Cargo => crate::sec_patch::test_name_matches(reported, target),
        RunnerKind::Pytest => crate::sec_patch::pytest_nodeid_matches(reported, target),
        RunnerKind::Vitest => crate::sec_patch::vitest_name_matches(reported, target),
    }
}

/// The whole red set in one runner invocation. This must NOT route
/// through the target-oriented verdict: when the security test and an
/// old test fail together, the verdict is TargetTestFailed and the old
/// test would otherwise vanish from the baseline — exactly the false
/// regression accounting the spec forbids.
fn failing_names(kind: RunnerKind, stdout: &str, stderr: &str, _code: i32, target: &str) -> Vec<String> {
    let mut names = match kind {
        RunnerKind::Cargo => crate::sec_patch::extract_cargo_failures(stdout),
        RunnerKind::Pytest => crate::sec_patch::extract_pytest_failures(stdout),
        RunnerKind::Vitest => {
            let combined = format!("{stdout}\n{stderr}");
            crate::sec_patch::extract_vitest_failures(&combined)
        }
    };
    // Some runner shapes do not list names in a parseable block. In that
    // case the target-oriented parser still carries the one fact we can
    // honestly know; anything beyond it would be invention.
    if names.is_empty() && parse_outcome(kind, stdout, stderr, _code, target) == TestRunOutcome::TargetTestFailed {
        names.push(target.to_string());
    }
    names.sort();
    names.dedup();
    names
}

/// Write one command/verdict artifact. Output is redacted at the same
/// boundary discipline as the sec ledger: evidence is meant to be read
/// by a human later, not to become a second secret store.
pub fn write_text_evidence(dir: &Path, label: &str, body: &str) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut safe = String::new();
    for ch in label.chars() {
        safe.push(if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '-' });
    }
    let path = dir.join(format!("{safe}.log"));
    std::fs::write(&path, crate::sec_redact::redact_secrets(body))?;
    Ok(path)
}

fn command_evidence(
    cfg: &LadderConfig,
    label: &str,
    argv: &[String],
    code: i32,
    stdout: &str,
    stderr: &str,
) -> anyhow::Result<Option<(String, PathBuf)>> {
    let Some(dir) = &cfg.evidence_dir else { return Ok(None) };
    let body = format!(
        "argv: {}\nexit: {code}\n\n--- stdout ---\n{stdout}\n\n--- stderr ---\n{stderr}\n",
        argv.join(" ")
    );
    let path = write_text_evidence(dir, label, &body)?;
    Ok(Some((label.to_string(), path)))
}

fn round_report(
    round: usize,
    rung1: RungOutcome,
    rung2: RungOutcome,
    rung3: RungOutcome,
    evidence: Vec<(String, PathBuf)>,
) -> RoundReport {
    RoundReport {
        round,
        rung1,
        rung2,
        rung3,
        rung4: RungOutcome::Skipped("re-attack not reached".into()),
        evidence,
    }
}

/// Step -1: capture the baseline BEFORE anything is patched. The suite
/// runs once; its failures are the pre-existing red set, and the
/// security test file is pinned by hash for TOCTOU.
pub async fn capture_baseline(exec: &dyn RungExecutor, cfg: &LadderConfig) -> anyhow::Result<Baseline> {
    let (code, stdout, stderr) = exec.run(&cfg.suite_command, &cfg.cwd, cfg.timeout).await?;
    let evidence = command_evidence(cfg, "baseline-suite", &cfg.suite_command, code, &stdout, &stderr)?.into_iter().collect();
    let mut failing = failing_names(cfg.runner, &stdout, &stderr, code, &cfg.target_test);
    // The security repro is EXPECTED red before the patch. It is not a
    // pre-existing suite failure for regression accounting: rung 3 judges
    // it directly, while baseline exists to protect the old suite only.
    failing.retain(|name| !runner_target_matches(cfg.runner, name, &cfg.target_test));
    let security_test_sha = file_sha256(&cfg.security_test_file)?;
    Ok(Baseline { failing_tests: failing, security_test_sha, evidence })
}

/// Step 0 proof: the security test MUST fail on unpatched code, and the
/// failure must be assertion-shaped — never compile/collection. The
/// fail-to-pass contract is what separates a reproducer from a wish.
pub async fn verify_fail_to_pass(exec: &dyn RungExecutor, cfg: &LadderConfig) -> anyhow::Result<(bool, Vec<(String, PathBuf)>)> {
    let (code, stdout, stderr) = exec.run(&cfg.test_command, &cfg.cwd, cfg.timeout).await?;
    let evidence = command_evidence(cfg, "step0-fail-to-pass", &cfg.test_command, code, &stdout, &stderr)?.into_iter().collect();
    Ok((parse_outcome(cfg.runner, &stdout, &stderr, code, &cfg.target_test) == TestRunOutcome::TargetTestFailed, evidence))
}

/// One full evaluation of the current tree state: rungs 1-3. Rung 4
/// (independent re-attack) is the delegated step — the scheduler reports
/// here whether rungs 1-3 earned the right to attempt it.
pub async fn evaluate_round(
    exec: &dyn RungExecutor,
    cfg: &LadderConfig,
    baseline: &Baseline,
    round: usize,
) -> anyhow::Result<(RoundReport, Option<LadderTerminal>)> {
    let mut evidence: Vec<(String, PathBuf)> = Vec::new();
    // TOCTOU first — before a single command runs. A mutated security
    // test voids everything the round might claim.
    let current_sha = file_sha256(&cfg.security_test_file)?;
    if current_sha != baseline.security_test_sha {
        return Ok((
            round_report(
                round,
                RungOutcome::Fail("security test file mutated during the ladder".into()),
                RungOutcome::Skipped("void".into()),
                RungOutcome::Skipped("void".into()),
                evidence,
            ),
            Some(LadderTerminal::SecurityTestMutated),
        ));
    }

    // Rung 1: build + the new test passes.
    let (code, stdout, stderr) = exec.run(&cfg.test_command, &cfg.cwd, cfg.timeout).await?;
    if let Some(item) = command_evidence(cfg, &format!("round{round}-rung1-target"), &cfg.test_command, code, &stdout, &stderr)? {
        evidence.push(item);
    }
    let outcome1 = parse_outcome(cfg.runner, &stdout, &stderr, code, &cfg.target_test);
    let rung1 = match outcome1 {
        TestRunOutcome::Passed => RungOutcome::Pass,
        other => RungOutcome::Fail(format!("build+new-test rung: {other:?}")),
    };
    if !rung1.is_pass() {
        return Ok((
            round_report(round, rung1, RungOutcome::Skipped("rung1 failed".into()), RungOutcome::Skipped("rung1 failed".into()), evidence),
            None,
        ));
    }

    // Rung 2: PoC retest. No PoC ever existed → honest skip; the badge
    // arithmetic happens at the terminal. A PoC that exists but has no
    // wired oracle is NOT a pass — it is the other honest skip.
    let rung2 = if cfg.has_poc {
        RungOutcome::Skipped("poc_oracle_not_wired".into())
    } else {
        RungOutcome::Skipped("skipped_unproven_poc".into())
    };

    // Rung 3: regression comparison against baseline.
    let (code, stdout, stderr) = exec.run(&cfg.suite_command, &cfg.cwd, cfg.timeout).await?;
    if let Some(item) = command_evidence(cfg, &format!("round{round}-rung3-suite"), &cfg.suite_command, code, &stdout, &stderr)? {
        evidence.push(item);
    }
    let outcome3 = parse_outcome(cfg.runner, &stdout, &stderr, code, &cfg.target_test);
    let rung3 = match outcome3 {
        TestRunOutcome::Passed => RungOutcome::Pass,
        TestRunOutcome::TargetTestFailed => {
            RungOutcome::Fail("security test red in the suite run though green alone".into())
        }
        TestRunOutcome::TargetTestErrorred(err) => {
            RungOutcome::Fail(format!("security test crashes with {err} — broken oracle, not evidence"))
        }
        TestRunOutcome::OtherTestsFailed(names) => {
            let new_failures: Vec<String> =
                names.iter().filter(|n| !baseline.failing_tests.contains(n)).cloned().collect();
            if new_failures.is_empty() {
                RungOutcome::Pass
            } else {
                return Ok((
                    round_report(
                        round,
                        rung1,
                        rung2,
                        RungOutcome::Fail(format!("regression outside baseline: {}", new_failures.join(", "))),
                        evidence,
                    ),
                    Some(LadderTerminal::RegressionFailed),
                ));
            }
        }
        TestRunOutcome::CompileOrCollectionError => RungOutcome::Fail("suite does not build after the patch".into()),
        TestRunOutcome::RunnerError(e) => RungOutcome::Fail(format!("suite runner error: {e}")),
    };

    Ok((round_report(round, rung1, rung2, rung3, evidence), None))
}

/// The terminal badge arithmetic: what the completed ladder may honestly
/// claim. `no_dynamic_poc` is not a footnote — it downgrades the badge,
/// because a patch that was never re-attacked by its own PoC has not
/// proven the exploit dead.
pub fn terminal_badge(has_poc: bool, rung2_skipped_unproven: bool) -> LadderTerminal {
    if has_poc && !rung2_skipped_unproven {
        LadderTerminal::RetestPassed
    } else {
        LadderTerminal::RetestPassedStaticOnly
    }
}

/// The mutation guard for git: the ladder may READ the repository but
/// never move it. Allowed read-only subcommands are the exact set the
/// spec fixes; anything else — commit, checkout, reset, clean, stash —
/// is rejected by construction.
pub fn git_invocation_allowed(argv: &[String]) -> bool {
    const READ_ONLY: [&str; 4] = ["status", "diff", "rev-parse", "log"];
    if argv.first().map(|s| s.as_str()) != Some("git") {
        return true;
    }
    let mut i = 1;
    while i < argv.len() {
        let tok = &argv[i];
        if tok == "-C" || tok == "--git-dir" || tok == "--work-tree" || tok == "-c" {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            i += 1;
            continue;
        }
        return READ_ONLY.contains(&tok.as_str());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The spec's preferred fixture shape: a scripted executor reacting
    /// to scenarios — no cold rustc, no network, deterministic. The
    /// script maps (argv-joined) to (exit, stdout, stderr) and records
    /// every invocation for the git-discipline audit.
    struct FixtureExecutor {
        script: Vec<(String, i32, String, String)>,
        pub invocations: Mutex<Vec<Vec<String>>>,
    }

    impl FixtureExecutor {
        fn new(script: Vec<(&str, i32, &str, &str)>) -> Self {
            FixtureExecutor {
                script: script
                    .into_iter()
                    .map(|(a, c, o, e)| (a.to_string(), c, o.to_string(), e.to_string()))
                    .collect(),
                invocations: Mutex::new(vec![]),
            }
        }
    }

    #[async_trait::async_trait]
    impl RungExecutor for FixtureExecutor {
        async fn run(&self, argv: &[String], _cwd: &Path, _timeout: Duration) -> anyhow::Result<(i32, String, String)> {
            self.invocations.lock().unwrap().push(argv.to_vec());
            let key = argv.join(" ");
            for (pat, code, out, err) in &self.script {
                if key.contains(pat.as_str()) {
                    return Ok((*code, out.clone(), err.clone()));
                }
            }
            Ok((0, "test result: ok. 1 passed; 0 failed\n".into(), String::new()))
        }
    }

    fn cfg(dir: &Path, has_poc: bool) -> LadderConfig {
        let test_file = dir.join("sec_test.rs");
        std::fs::write(&test_file, "// the fail-to-pass repro test\n").unwrap();
        LadderConfig {
            target_test: "tests::sec_repro".into(),
            security_test_file: test_file,
            test_command: vec!["cargo".into(), "test".into(), "sec_repro".into()],
            suite_command: vec!["cargo".into(), "test".into()],
            runner: RunnerKind::Cargo,
            has_poc,
            max_rounds: 3,
            cwd: dir.to_path_buf(),
            timeout: Duration::from_secs(30),
            evidence_dir: None,
        }
    }

    const GREEN: &str = "running 1 test\ntest tests::sec_repro ... ok\n\ntest result: ok. 1 passed; 0 failed\n";
    const TARGET_RED: &str = "running 1 test\ntest tests::sec_repro ... FAILED\n\nfailures:\n    tests::sec_repro\n\ntest result: FAILED. 0 passed; 1 failed\n";

    #[tokio::test]
    async fn fail_to_pass_requires_assertion_shaped_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let config = cfg(tmp.path(), false);
        // scenario: the target test IS red on unpatched code
        let exec = FixtureExecutor::new(vec![("test sec_repro", 101, TARGET_RED, "")]);
        assert!(verify_fail_to_pass(&exec, &config).await.unwrap().0);
        // scenario: it compiles-green without the bug — no proof, no patch
        let exec = FixtureExecutor::new(vec![("test sec_repro", 0, GREEN, "")]);
        assert!(!verify_fail_to_pass(&exec, &config).await.unwrap().0);
        // scenario: compile error — NEVER a reproduction
        let exec = FixtureExecutor::new(vec![("test sec_repro", 101, "", "error[E0308]: mismatched types\n")]);
        assert!(!verify_fail_to_pass(&exec, &config).await.unwrap().0);
    }

    #[tokio::test]
    async fn regression_outside_baseline_is_terminal_even_if_model_says_done() {
        let tmp = tempfile::tempdir().unwrap();
        let config = cfg(tmp.path(), false);
        // baseline: everything green
        let exec = FixtureExecutor::new(vec![
            ("test sec_repro", 0, GREEN, ""),
        ]);
        let baseline = Baseline { failing_tests: vec![], security_test_sha: file_sha256(&config.security_test_file).unwrap(), evidence: vec![] };
        // after the patch: target green but a DIFFERENT test went red
        let suite_red = "running 2 tests\ntest tests::sec_repro ... ok\ntest tests::old_feature ... FAILED\n\nfailures:\n    tests::old_feature\n\ntest result: FAILED. 1 passed; 1 failed\n";
        let exec2 = FixtureExecutor::new(vec![
            ("test sec_repro", 0, GREEN, ""),
            ("cargo test", 101, suite_red, ""),
        ]);
        let (report, terminal) = evaluate_round(&exec2, &config, &baseline, 1).await.unwrap();
        let _ = exec;
        assert_eq!(terminal, Some(LadderTerminal::RegressionFailed), "the machine decides, not the model's confident text");
        assert!(format!("{:?}", report.rung3).contains("old_feature"), "{:?}", report.rung3);
    }

    #[tokio::test]
    async fn preexisting_failures_are_neither_credit_nor_blame() {
        let tmp = tempfile::tempdir().unwrap();
        let config = cfg(tmp.path(), false);
        let suite_one_red = "running 2 tests\ntest tests::sec_repro ... ok\ntest tests::flaky_old ... FAILED\n\nfailures:\n    tests::flaky_old\n\ntest result: FAILED. 1 passed; 1 failed\n";
        // baseline capture sees flaky_old red BEFORE the patch
        let exec = FixtureExecutor::new(vec![
            ("test sec_repro", 0, GREEN, ""),
            ("cargo test", 101, suite_one_red, ""),
        ]);
        let baseline = capture_baseline(&exec, &config).await.unwrap();
        assert_eq!(baseline.failing_tests, vec!["tests::flaky_old"]);
        // same red shape after the patch — only baseline failures present
        let (_report, terminal) = evaluate_round(&exec, &config, &baseline, 1).await.unwrap();
        assert_eq!(terminal, None, "baseline-only failure must not regress the patch: {_report:?}");
        assert!(_report.rung3.is_pass());
    }

    #[tokio::test]
    async fn baseline_keeps_old_failures_but_never_counts_the_security_repro_as_one() {
        let tmp = tempfile::tempdir().unwrap();
        let config = cfg(tmp.path(), false);
        // Before the patch the security repro is red BY DESIGN, and an
        // unrelated old test is red too. Both facts must survive — but in
        // different buckets: old red belongs to baseline, repro red does not.
        let suite_two_red = "running 3 tests\ntest tests::sec_repro ... FAILED\ntest tests::flaky_old ... FAILED\ntest tests::fine ... ok\n\nfailures:\n    tests::flaky_old\n    tests::sec_repro\n\ntest result: FAILED. 1 passed; 2 failed\n";
        let exec = FixtureExecutor::new(vec![
            ("cargo test", 101, suite_two_red, ""),
        ]);
        let baseline = capture_baseline(&exec, &config).await.unwrap();
        assert_eq!(baseline.failing_tests, vec!["tests::flaky_old"], "the repro is not baseline noise; the old failure must not be lost behind it");
    }

    #[tokio::test]
    async fn mutated_security_test_voids_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let config = cfg(tmp.path(), false);
        let baseline = Baseline { failing_tests: vec![], security_test_sha: file_sha256(&config.security_test_file).unwrap(), evidence: vec![] };
        // the model quietly weakens the repro test between rounds
        std::fs::write(&config.security_test_file, "// weakened assert — the cheat\n").unwrap();
        let exec = FixtureExecutor::new(vec![]);
        let (_report, terminal) = evaluate_round(&exec, &config, &baseline, 2).await.unwrap();
        assert_eq!(terminal, Some(LadderTerminal::SecurityTestMutated));
    }

    #[tokio::test]
    async fn no_poc_means_static_only_badge_never_full_proof() {
        assert_eq!(terminal_badge(false, true), LadderTerminal::RetestPassedStaticOnly);
        assert_eq!(terminal_badge(true, false), LadderTerminal::RetestPassed);
        // a poc that exists but was skipped-unproven still downgrades
        assert_eq!(terminal_badge(true, true), LadderTerminal::RetestPassedStaticOnly);
    }

    #[test]
    fn git_guard_admits_reads_and_rejects_mutations() {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(git_invocation_allowed(&v(&["git", "status", "--porcelain"])));
        assert!(git_invocation_allowed(&v(&["git", "-C", "/repo", "diff", "HEAD"])));
        assert!(git_invocation_allowed(&v(&["git", "rev-parse", "HEAD"])));
        assert!(git_invocation_allowed(&v(&["git", "log", "--oneline"])));
        assert!(!git_invocation_allowed(&v(&["git", "commit", "-m", "x"])));
        assert!(!git_invocation_allowed(&v(&["git", "checkout", "--", "."])));
        assert!(!git_invocation_allowed(&v(&["git", "-C", "/repo", "reset", "--hard"])));
        assert!(!git_invocation_allowed(&v(&["git", "clean", "-fd"])));
        assert!(!git_invocation_allowed(&v(&["git", "stash"])));
        // non-git commands are outside this guard's jurisdiction
        assert!(git_invocation_allowed(&v(&["cargo", "test"])));
    }
}
