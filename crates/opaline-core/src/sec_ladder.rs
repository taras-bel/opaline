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

/// What counts as the exploit succeeding when the recorded PoC is re-run.
/// The oracle is deliberately inverted this way: rung 2 passes only when
/// this success condition becomes FALSE after the patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PocSuccessOracle {
    /// Exploit succeeded if stdout+stderr contains the marker.
    OutputContains(String),
    /// Exploit succeeded if this relative path exists inside the isolated
    /// workspace copy after the command (canary/dump oracle).
    PathExists(PathBuf),
    /// Exploit succeeded if the command exits zero.
    ExitZero,
}

#[derive(Debug, Clone)]
pub struct PocRetest {
    /// Exact argv — never a shell string. It runs in an isolated copy of
    /// the workspace, first before patching (must detonate) and then in
    /// each ladder round (must stop detonating).
    pub command: Vec<String>,
    pub oracle: PocSuccessOracle,
}

/// The fail-to-pass reproduction machinery. Grouped because the three
/// fields are meaningful only together; `None` is the explicit, user-
/// accepted no-direct-test lane, never a hidden empty-string sentinel.
#[derive(Debug, Clone)]
pub struct SecurityRepro {
    /// The fail-to-pass test identifier (cargo path, pytest nodeid final
    /// segment, or vitest test text).
    pub target_test: String,
    /// The file the security test lives in — the TOCTOU pin target.
    pub security_test_file: PathBuf,
    /// Runs ONLY the target test (e.g. cargo test <filter>, pytest <nodeid>).
    pub test_command: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct LadderConfig {
    /// The reproduction proof, when one exists. None is legal only with
    /// `accept_no_failing_test` and forces rung1/terminal honesty.
    pub repro: Option<SecurityRepro>,
    /// Explicit user confirmation for bug classes where no direct failing
    /// unit test is possible. Without it, orchestration refuses to patch.
    pub accept_no_failing_test: bool,
    /// Runs the package/module suite for regression comparison.
    pub suite_command: Vec<String>,
    pub runner: RunnerKind,
    /// The recorded PoC retest, if one exists. None means rung 2 is
    /// honestly skipped and the terminal badge is static-only — never
    /// silently full proof.
    pub poc: Option<PocRetest>,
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
    /// None in the explicit no-direct-test lane — there is nothing to pin.
    pub security_test_sha: Option<String>,
    /// Whether the recorded PoC detonated in the isolated pre-patch copy.
    /// None means no PoC exists; Some(false) means rung 2 must remain an
    /// honest skip because there was never a proven exploit transition.
    pub poc_detonated: Option<bool>,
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
    /// Compact machine measurements for the ladder table — the raw logs
    /// are evidence, but the table itself must show whether "pass" means
    /// one target test, one exploit oracle, or a 37-test suite.
    pub measurements: Vec<(String, String)>,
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
        // Ladder commands execute researcher/model-authored exploit and
        // test code. They must not inherit the agent's credential-bearing
        // environment even before a stronger OS sandbox exists.
        let scrubbed = opaline_tools::child_env::apply_scrubbed_env(&mut cmd);
        if !scrubbed.is_empty() {
            eprintln!("[sec-patch] ladder child env scrubbed of credential material: {}", scrubbed.join(", "));
        }
        // JS test runners otherwise love watch/interactive modes. The
        // ladder is a batch oracle, so vitest/jest-shaped invocations run
        // with the conventional non-interactive CI switch in the env.
        if argv.iter().any(|part| part.contains("vitest") || part.contains("jest")) {
            cmd.env("CI", "1");
        }
        // Own process group on unix so timeout termination reaches the
        // test runner's children, not merely the direct cargo/npm/python
        // process. Windows uses taskkill /T plus the process kill-job.
        #[cfg(unix)]
        cmd.process_group(0);
        let child = cmd.spawn()?;
        let pid = child.id();
        if let Some(pid) = pid {
            opaline_tools::process_tree::assign_to_kill_job(pid);
        }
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
                        // Negative pid = the process group created at
                        // spawn; `--` keeps the leading dash from becoming
                        // another kill option.
                        let _ = tokio::process::Command::new("kill")
                            .args(["-TERM", "--", &format!("-{pid}")])
                            .output()
                            .await;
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

pub struct PocRunReport {
    pub exploit_success: bool,
    pub detail: String,
    pub evidence: Vec<(String, PathBuf)>,
}

fn oracle_path_valid(path: &Path) -> bool {
    !path.is_absolute()
        && path.components().all(|c| !matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)))
}

/// Execute the recorded PoC in an isolated copy of the workspace. The
/// copy is machine-created in the OS temp dir and removed after the run;
/// evidence keeps the command output/oracle evaluation, not the mutable
/// scratch tree. No shell is involved at any point.
pub async fn run_poc_retest(
    exec: &dyn RungExecutor,
    cfg: &LadderConfig,
    poc: &PocRetest,
    label: &str,
) -> anyhow::Result<PocRunReport> {
    if poc.command.is_empty() {
        anyhow::bail!("PoC command is empty");
    }
    if let PocSuccessOracle::PathExists(path) = &poc.oracle {
        if !oracle_path_valid(path) {
            anyhow::bail!("PoC path oracle must be a relative path inside the isolated workspace copy: {}", path.display());
        }
    }
    let unique = format!(
        "opaline-sec-poc-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    );
    let isolated = std::env::temp_dir().join(unique);
    let result = async {
        let copy_warnings = crate::sec_snapshot::copy_workspace_for_isolated_run(&cfg.cwd, &isolated)?;
        let (code, stdout, stderr) = exec.run(&poc.command, &isolated, cfg.timeout).await?;
        let mut evidence = Vec::new();
        if let Some(item) = command_evidence(cfg, &format!("{label}-command"), &poc.command, code, &stdout, &stderr)? {
            evidence.push(item);
        }
        let (exploit_success, oracle_detail) = match &poc.oracle {
            PocSuccessOracle::OutputContains(marker) => {
                let hit = stdout.contains(marker) || stderr.contains(marker);
                (hit, format!("output-contains oracle marker {:?}: {}", marker, if hit { "present — exploit success" } else { "absent — exploit dead" }))
            }
            PocSuccessOracle::PathExists(rel) => {
                let hit = isolated.join(rel).exists();
                (hit, format!("path-exists oracle `{}`: {}", rel.display(), if hit { "present — exploit success" } else { "absent — exploit dead" }))
            }
            PocSuccessOracle::ExitZero => {
                (code == 0, format!("exit-zero oracle: exit {code} — {}", if code == 0 { "exploit success" } else { "exploit dead" }))
            }
        };
        let detail = if copy_warnings.is_empty() {
            oracle_detail.clone()
        } else {
            format!("{oracle_detail}; isolated copy warnings: {}", copy_warnings.join("; "))
        };
        if let Some(dir) = &cfg.evidence_dir {
            let body = format!("oracle detail: {detail}\nexploit_success: {exploit_success}\n");
            let path = write_text_evidence(dir, &format!("{label}-oracle"), &body)?;
            evidence.push((format!("{label}-oracle"), path));
        }
        Ok(PocRunReport { exploit_success, detail, evidence })
    }
    .await;
    let _ = std::fs::remove_dir_all(&isolated);
    result
}

fn round_report(
    round: usize,
    rung1: RungOutcome,
    rung2: RungOutcome,
    rung3: RungOutcome,
    evidence: Vec<(String, PathBuf)>,
    measurements: Vec<(String, String)>,
) -> RoundReport {
    RoundReport {
        round,
        rung1,
        rung2,
        rung3,
        rung4: RungOutcome::Skipped("re-attack not reached".into()),
        evidence,
        measurements,
    }
}

/// Step -1: capture the baseline BEFORE anything is patched. The suite
/// runs once; its failures are the pre-existing red set, and the
/// security test file is pinned by hash for TOCTOU.
pub async fn capture_baseline(exec: &dyn RungExecutor, cfg: &LadderConfig) -> anyhow::Result<Baseline> {
    let (code, stdout, stderr) = exec.run(&cfg.suite_command, &cfg.cwd, cfg.timeout).await?;
    let mut evidence: Vec<(String, PathBuf)> = command_evidence(cfg, "baseline-suite", &cfg.suite_command, code, &stdout, &stderr)?.into_iter().collect();
    let target = cfg.repro.as_ref().map(|r| r.target_test.as_str()).unwrap_or("");
    let mut failing = failing_names(cfg.runner, &stdout, &stderr, code, target);
    // The security repro is EXPECTED red before the patch. It is not a
    // pre-existing suite failure for regression accounting: rung 3 judges
    // it directly, while baseline exists to protect the old suite only.
    if let Some(repro) = &cfg.repro {
        failing.retain(|name| !runner_target_matches(cfg.runner, name, &repro.target_test));
    }
    let security_test_sha = cfg
        .repro
        .as_ref()
        .map(|repro| file_sha256(&repro.security_test_file))
        .transpose()?;

    // A recorded PoC must prove it detonates before patching. Otherwise
    // there is no exploit transition for rung 2 to measure, and the honest
    // result remains skipped_unproven_poc rather than a free pass.
    let poc_detonated = if let Some(poc) = &cfg.poc {
        let poc_run = run_poc_retest(exec, cfg, poc, "baseline-poc").await?;
        evidence.extend(poc_run.evidence);
        Some(poc_run.exploit_success)
    } else {
        None
    };
    Ok(Baseline { failing_tests: failing, security_test_sha, poc_detonated, evidence })
}

/// Step 0 proof: the security test MUST fail on unpatched code, and the
/// failure must be assertion-shaped — never compile/collection. The
/// fail-to-pass contract is what separates a reproducer from a wish.
pub async fn verify_fail_to_pass(exec: &dyn RungExecutor, cfg: &LadderConfig) -> anyhow::Result<(bool, Vec<(String, PathBuf)>)> {
    let Some(repro) = &cfg.repro else {
        return Ok((false, vec![]));
    };
    let (code, stdout, stderr) = exec.run(&repro.test_command, &cfg.cwd, cfg.timeout).await?;
    let evidence = command_evidence(cfg, "step0-fail-to-pass", &repro.test_command, code, &stdout, &stderr)?.into_iter().collect();
    Ok((parse_outcome(cfg.runner, &stdout, &stderr, code, &repro.target_test) == TestRunOutcome::TargetTestFailed, evidence))
}

/// Pull the runner's own numeric summary line instead of inventing
/// counts. Different frameworks print different shapes; the table keeps
/// the raw compact wording precisely so no false precision is added.
fn numeric_runner_summary(kind: RunnerKind, stdout: &str, stderr: &str) -> String {
    let lines = stdout.lines().chain(stderr.lines()).collect::<Vec<_>>();
    match kind {
        RunnerKind::Cargo => lines
            .iter()
            .rev()
            .find(|l| l.trim_start().starts_with("test result:"))
            .map(|l| l.trim().to_string()),
        RunnerKind::Pytest => lines
            .iter()
            .rev()
            .find(|l| {
                let t = l.trim().trim_matches('=').trim();
                (t.contains(" passed") || t.contains(" failed")) && t.contains(" in ")
            })
            .map(|l| l.trim().trim_matches('=').trim().to_string()),
        RunnerKind::Vitest => lines
            .iter()
            .rev()
            .find(|l| l.trim_start().starts_with("Tests") || l.trim_start().starts_with("Test Files"))
            .map(|l| l.trim().to_string()),
    }
    .unwrap_or_else(|| "runner printed no parseable numeric summary".to_string())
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
    let mut measurements: Vec<(String, String)> = Vec::new();
    // TOCTOU first — before a single command runs. A mutated security
    // test voids everything the round might claim. In the explicit
    // no-direct-test lane there is no pin and rung1 is visibly skipped.
    if let (Some(repro), Some(pinned)) = (&cfg.repro, &baseline.security_test_sha) {
        let current_sha = file_sha256(&repro.security_test_file)?;
        if current_sha != *pinned {
            return Ok((
                round_report(
                    round,
                    RungOutcome::Fail("security test file mutated during the ladder".into()),
                    RungOutcome::Skipped("void".into()),
                    RungOutcome::Skipped("void".into()),
                    evidence,
                    measurements,
                ),
                Some(LadderTerminal::SecurityTestMutated),
            ));
        }
    }

    // Rung 1: build + the new test passes. `repro=None` is never silently
    // green: either the user explicitly accepted the no-direct-test lane
    // and the skip is printed/exported, or the config itself is invalid.
    let rung1 = match &cfg.repro {
        Some(repro) => {
            let (code, stdout, stderr) = exec.run(&repro.test_command, &cfg.cwd, cfg.timeout).await?;
            if let Some(item) = command_evidence(cfg, &format!("round{round}-rung1-target"), &repro.test_command, code, &stdout, &stderr)? {
                evidence.push(item);
            }
            measurements.push(("rung1".into(), format!("1 target test; {}", numeric_runner_summary(cfg.runner, &stdout, &stderr))));
            match parse_outcome(cfg.runner, &stdout, &stderr, code, &repro.target_test) {
                TestRunOutcome::Passed => RungOutcome::Pass,
                other => RungOutcome::Fail(format!("build+new-test rung: {other:?}")),
            }
        }
        None if cfg.accept_no_failing_test => RungOutcome::Skipped("no_failing_test_accepted".into()),
        None => RungOutcome::Fail("no fail-to-pass reproduction and no explicit user acceptance".into()),
    };
    if matches!(rung1, RungOutcome::Fail(_)) {
        return Ok((
            round_report(round, rung1, RungOutcome::Skipped("rung1 failed".into()), RungOutcome::Skipped("rung1 failed".into()), evidence, measurements),
            None,
        ));
    }

    // Rung 2: PoC retest. The oracle must have detonated in baseline;
    // then success means the SAME exploit-success condition no longer
    // holds in a fresh isolated copy of the patched workspace.
    let rung2 = match (&cfg.poc, baseline.poc_detonated) {
        (None, _) => RungOutcome::Skipped("skipped_unproven_poc".into()),
        (Some(_), Some(false) | None) => RungOutcome::Skipped("poc did not detonate before patch — no exploit transition to measure".into()),
        (Some(poc), Some(true)) => {
            let poc_run = run_poc_retest(exec, cfg, poc, &format!("round{round}-rung2-poc")).await?;
            measurements.push(("rung2".into(), format!("1 exploit oracle; post-patch success={}", poc_run.exploit_success)));
            evidence.extend(poc_run.evidence);
            if poc_run.exploit_success {
                RungOutcome::Fail(format!("PoC still reproduces after patch: {}", poc_run.detail))
            } else {
                RungOutcome::Pass
            }
        }
    };

    // Rung 3: regression comparison against baseline.
    let (code, stdout, stderr) = exec.run(&cfg.suite_command, &cfg.cwd, cfg.timeout).await?;
    if let Some(item) = command_evidence(cfg, &format!("round{round}-rung3-suite"), &cfg.suite_command, code, &stdout, &stderr)? {
        evidence.push(item);
    }
    measurements.push(("rung3".into(), format!("suite; {}", numeric_runner_summary(cfg.runner, &stdout, &stderr))));
    let target = cfg.repro.as_ref().map(|r| r.target_test.as_str()).unwrap_or("");
    let outcome3 = parse_outcome(cfg.runner, &stdout, &stderr, code, target);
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
                        measurements,
                    ),
                    Some(LadderTerminal::RegressionFailed),
                ));
            }
        }
        TestRunOutcome::CompileOrCollectionError => RungOutcome::Fail("suite does not build after the patch".into()),
        TestRunOutcome::RunnerError(e) => RungOutcome::Fail(format!("suite runner error: {e}")),
    };

    Ok((round_report(round, rung1, rung2, rung3, evidence, measurements), None))
}

/// The terminal badge arithmetic: what the completed ladder may honestly
/// claim. `no_dynamic_poc` is not a footnote — it downgrades the badge,
/// because a patch that was never re-attacked by its own PoC has not
/// proven the exploit dead.
pub fn terminal_badge(rung1: &RungOutcome, rung2: &RungOutcome) -> LadderTerminal {
    if rung1.is_pass() && rung2.is_pass() {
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
            repro: Some(SecurityRepro {
                target_test: "tests::sec_repro".into(),
                security_test_file: test_file,
                test_command: vec!["cargo".into(), "test".into(), "sec_repro".into()],
            }),
            accept_no_failing_test: false,
            suite_command: vec!["cargo".into(), "test".into()],
            runner: RunnerKind::Cargo,
            poc: if has_poc {
                Some(PocRetest { command: vec!["poc".into()], oracle: PocSuccessOracle::ExitZero })
            } else {
                None
            },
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
        let baseline = Baseline { failing_tests: vec![], security_test_sha: Some(file_sha256(&config.repro.as_ref().unwrap().security_test_file).unwrap()), poc_detonated: None, evidence: vec![] };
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
        let baseline = Baseline { failing_tests: vec![], security_test_sha: Some(file_sha256(&config.repro.as_ref().unwrap().security_test_file).unwrap()), poc_detonated: None, evidence: vec![] };
        // the model quietly weakens the repro test between rounds
        std::fs::write(&config.repro.as_ref().unwrap().security_test_file, "// weakened assert — the cheat\n").unwrap();
        let exec = FixtureExecutor::new(vec![]);
        let (_report, terminal) = evaluate_round(&exec, &config, &baseline, 2).await.unwrap();
        assert_eq!(terminal, Some(LadderTerminal::SecurityTestMutated));
    }

    #[tokio::test]
    async fn no_poc_means_static_only_badge_never_full_proof() {
        assert_eq!(terminal_badge(&RungOutcome::Pass, &RungOutcome::Skipped("skipped_unproven_poc".into())), LadderTerminal::RetestPassedStaticOnly);
        assert_eq!(terminal_badge(&RungOutcome::Pass, &RungOutcome::Pass), LadderTerminal::RetestPassed);
        // a poc that exists but was skipped-unproven still downgrades
        assert_eq!(terminal_badge(&RungOutcome::Pass, &RungOutcome::Skipped("poc did not detonate".into())), LadderTerminal::RetestPassedStaticOnly);
    }

    #[test]
    fn git_guard_admits_reads_and_rejects_mutations() {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(git_invocation_allowed(&v(&["git", "status", "--porcelain"])));
        assert!(git_invocation_allowed(&v(&["git", "-C", "/repo", "diff", "HEAD"])));
        assert!(git_invocation_allowed(&v(&["git", "rev-parse", "HEAD"])));
        assert!(git_invocation_allowed(&v(&["git", "log", "--oneline"])));
        assert!(git_invocation_allowed(&v(&["git", "-C", "/repo", "log", "--oneline", "--max-count=20", "--regexp-ignore-case", "--grep=fix", "--grep=cve", "--grep=security"])));
        assert!(!git_invocation_allowed(&v(&["git", "commit", "-m", "x"])));
        assert!(!git_invocation_allowed(&v(&["git", "checkout", "--", "."])));
        assert!(!git_invocation_allowed(&v(&["git", "-C", "/repo", "reset", "--hard"])));
        assert!(!git_invocation_allowed(&v(&["git", "clean", "-fd"])));
        assert!(!git_invocation_allowed(&v(&["git", "stash"])));
        // non-git commands are outside this guard's jurisdiction
        assert!(git_invocation_allowed(&v(&["cargo", "test"])));
    }
}
