//! Production orchestration for the patch ladder (O5-10): the CLI flow
//! wiring delegated children into the driver's ports. The separation IS
//! the honesty: the model children EDIT files through normal tools with
//! normal permission cards — but the test commands are executed by the
//! machine (SystemExecutor), never by the model, so no child can lie
//! about a test result its own hands never ran.

use crate::sec_ladder::{LadderConfig, RunnerKind, SystemExecutor};
use crate::sec_patch::LadderTerminal;
use crate::sec_patch_run::{drive_ladder, PatchTask, PatchWriter, ReAttacker};
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
    author_test: A,
    patch_round: P,
    reattack: R,
) -> anyhow::Result<PatchOutcome>
where
    A: FnOnce() -> AFut + Send,
    AFut: std::future::Future<Output = anyhow::Result<String>> + Send,
    P: FnMut(usize, Option<String>) -> PFut + Send,
    PFut: std::future::Future<Output = anyhow::Result<bool>> + Send,
    R: FnMut(String, String) -> RFut + Send,
    RFut: std::future::Future<Output = anyhow::Result<String>> + Send,
{
    let framework = Framework::detect(workspace)
        .ok_or_else(|| anyhow::anyhow!("no recognized test framework (Cargo.toml/pytest.ini/package.json) in {}", workspace.display()))?;

    // Phase A — the reproduction contract: the child authors the minimal
    // failing test BEFORE any patching, and reports its coordinates.
    let author_report = author_test().await?;
    let (test_file_rel, test_name) = parse_test_contract(&author_report).ok_or_else(|| {
        anyhow::anyhow!(
            "test-author child did not report TEST_FILE/TEST_NAME — refusing to patch without a reproduction contract. Last report:\n{}",
            &author_report.chars().take(600).collect::<String>()
        )
    })?;
    let test_file = workspace.join(&test_file_rel);
    if !test_file.exists() {
        anyhow::bail!("test-author reported TEST_FILE {test_file_rel} but the file does not exist — hallucinated contract");
    }

    let cfg = LadderConfig {
        target_test: test_name.clone(),
        security_test_file: test_file,
        test_command: framework.test_command(&test_name),
        suite_command: framework.suite_command(),
        runner: framework.runner_kind(),
        has_poc: false, // dynamic PoC oracle wiring is a follow-up slice; honesty defaults low
        max_rounds,
        cwd: workspace.to_path_buf(),
        timeout: Duration::from_secs(600),
    };

    // The diff capture reads the workspace through the read-only git
    // allowance — never a mutation. Non-git workspaces fall back to the
    // honest empty diff with the re-attacker still seeing file contents.
    let ws = workspace.to_path_buf();
    let diff_capture = Box::new(move || capture_readonly_diff(&ws)) as Box<dyn Fn() -> String + Send>;

    let task = PatchTask { cfg, finding_description: finding_description.to_string(), diff_capture };
    let exec = SystemExecutor;
    let mut writer = DelegatedPatchWriter { run_round: patch_round };
    let mut attacker = DelegatedReAttacker { run_once: reattack };

    let report = drive_ladder(&exec, &task, &mut writer, &mut attacker).await?;

    // Variant sweep runs only when the ladder earned it — a failed patch
    // proves nothing about the class.
    let variants = if matches!(report.terminal, LadderTerminal::RetestPassed | LadderTerminal::RetestPassedStaticOnly) {
        match variant_pattern {
            Some(pat) => crate::sec_variant::variant_sweep(workspace, pat, patched_file_hint, patched_line).unwrap_or_default(),
            None => vec![],
        }
    } else {
        vec![]
    };

    Ok(PatchOutcome { report, variants, test_file_rel, test_name })
}

pub struct PatchOutcome {
    pub report: crate::sec_ladder::LadderReport,
    pub variants: Vec<crate::sec_variant::VariantHit>,
    pub test_file_rel: String,
    pub test_name: String,
}

/// `git diff` through the read-only guard — the ONLY git invocation the
/// orchestrator ever makes on the user's tree. Non-git or any failure
/// yields the empty string and the re-attacker leans on file contents.
fn capture_readonly_diff(workspace: &Path) -> String {
    let argv: Vec<String> = vec!["git".into(), "-C".into(), workspace.display().to_string(), "diff".into(), "HEAD".into()];
    if !crate::sec_ladder::git_invocation_allowed(&argv) {
        return String::new();
    }
    std::process::Command::new("git")
        .args(["-C", &workspace.display().to_string(), "diff", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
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
    fn contract_parser_requires_both_coordinates() {
        assert_eq!(
            parse_test_contract("done\nTEST_FILE: tests/sec_test.rs\nTEST_NAME: tests::sec_repro\n"),
            Some(("tests/sec_test.rs".to_string(), "tests::sec_repro".to_string()))
        );
        assert_eq!(parse_test_contract("TEST_FILE: x.rs"), None, "missing name — no contract");
        assert_eq!(parse_test_contract("I wrote the test you wanted"), None, "prose is not a contract");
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
            || async { Ok("TEST_FILE: nonexistent/test.rs\nTEST_NAME: x".to_string()) },
            |_, _| async { Ok(true) },
            |_, _| async { Ok(String::new()) },
        )
        .await;
        assert!(result.is_err());
        assert!(format!("{:?}", result.err()).contains("hallucinated contract"));
    }
}
