//! The patch-ladder driver (O5-10 slice D): the deterministic loop tying
//! baseline → fail-to-pass proof → rounds → independent re-attack, with
//! the model confined to two narrow ports — writing patches and
//! reviewing them. Everything the spec forbids is impossible here by
//! construction: no endless repair (max_rounds is mechanical), no
//! self-certified rung 4 (the verdict must parse AND say complete), no
//! silent skipping of the reproduction proof.

use crate::sec_ladder::{
    capture_baseline, evaluate_round, terminal_badge, LadderConfig, LadderReport, RoundReport, RungExecutor,
};
use crate::sec_patch::LadderTerminal;

/// The model's only write-port into the ladder. Production wires this to
/// the agent runtime (the model edits through EditFile with its normal
/// permission cards); tests wire it to scripted behavior.
#[async_trait::async_trait]
pub trait PatchWriter: Send {
    /// Called before each evaluation round with the previous round's
    /// failure evidence. Returning false means the model gives up —
    /// the ladder stops honestly rather than burning remaining rounds.
    async fn write_patch(&mut self, round: usize, last_failure: Option<&str>) -> anyhow::Result<bool>;
}

/// The independent re-attack verdict — structured, never the model's
/// bare word. `patch_complete` true is necessary AND green rungs are
/// necessary; neither alone suffices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReattackVerdict {
    pub patch_complete: bool,
    pub bypass_found: Option<String>,
    pub over_broad_or_fragile: bool,
    pub minimal: bool,
    pub variant_locations: Vec<String>,
}

impl ReattackVerdict {
    /// Parse failure / absent verdict — the honest default is INCOMPLETE,
    /// mirroring sec_verdict's uncertain-on-garbage rule: a review that
    /// cannot be read proves nothing.
    pub fn incomplete() -> Self {
        ReattackVerdict {
            patch_complete: false,
            bypass_found: None,
            over_broad_or_fragile: false,
            minimal: false,
            variant_locations: vec![],
        }
    }
}

/// Adversarial parser for the re-attack verdict: extract the balanced
/// JSON object from whatever prose the reviewer wrapped it in, parse the
/// five fields, tolerate missing optional ones, refuse to invent
/// completeness.
pub fn parse_reattack_verdict(raw: &str) -> ReattackVerdict {
    let Some(json_str) = crate::sec_verdict::extract_json_object(raw) else {
        return ReattackVerdict::incomplete();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&json_str) else {
        return ReattackVerdict::incomplete();
    };
    let patch_complete = v.get("patch_complete").and_then(|x| x.as_bool()).unwrap_or(false);
    let bypass_found = v
        .get("bypass_found")
        .and_then(|x| if x.is_null() { None } else { x.as_str().map(|s| s.to_string()) });
    let over_broad_or_fragile = v.get("over_broad_or_fragile").and_then(|x| x.as_bool()).unwrap_or(false);
    // A missing minimal verdict is not minimal: omission cannot be
    // allowed to inherit the benefit of the doubt in a proof artifact.
    let minimal = v.get("minimal").and_then(|x| x.as_bool()).unwrap_or(false);
    let variant_locations = v
        .get("variant_locations")
        .and_then(|x| x.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    ReattackVerdict { patch_complete, bypass_found, over_broad_or_fragile, minimal, variant_locations }
}

/// The fresh-context reviewer port. Production wires run_delegated with
/// the read-only verifier toolset; tests script it.
#[async_trait::async_trait]
pub trait ReAttacker: Send {
    async fn reattack(&mut self, diff: &str, finding_description: &str) -> anyhow::Result<String>;
}

/// Count files in a unified diff. The spec's simplification heuristic
/// uses `>3 files` as a mechanical over-breadth signal; semantic line
/// ownership still belongs to the independent reviewer.
pub fn diff_file_count(diff: &str) -> usize {
    let git_headers = diff.lines().filter(|l| l.starts_with("diff --git ")).count();
    if git_headers > 0 {
        return git_headers;
    }
    // Snapshot diffs are no-index style: they have only the unified
    // `--- a/x` / `+++ b/x` pair, with /dev/null on one side for real
    // creations and removals. Count the pair, never a bare content line,
    // or the >3-file simplification gate is silently dead exactly in the
    // production representation.
    let lines: Vec<&str> = diff.lines().collect();
    lines
        .iter()
        .enumerate()
        .filter(|(i, line)| {
            let valid_old = line.starts_with("--- a/") || line.starts_with("--- /dev/null");
            let valid_new = lines
                .get(i + 1)
                .map(|next| next.starts_with("+++ b/") || next.starts_with("+++ /dev/null"))
                .unwrap_or(false);
            valid_old && valid_new
        })
        .count()
}

fn evidence_tail(path: &std::path::Path, max_chars: usize) -> String {
    let Ok(text) = std::fs::read_to_string(path) else { return String::new() };
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(max_chars);
    let tail: String = chars[start..].iter().collect();
    crate::sec_redact::redact_secrets(&tail)
}

/// What the driver needs beyond the ladder config.
pub struct PatchTask {
    pub cfg: LadderConfig,
    /// Human/machine description of the original defect — the re-attacker
    /// sees exactly this plus the diff, never the patch author's reasoning.
    pub finding_description: String,
    /// Captured diff of the patched state (production: `git diff` through
    /// the read-only allowance; tests: scripted). Fed to rung 4.
    pub diff_capture: Box<dyn Fn() -> String + Send>,
}

/// The full deterministic loop. Terminal arithmetic:
/// - step 0 unproven → TestDoesNotReproduce, no patch attempted
/// - a rung's hard terminal (regression/mutation) → that terminal now
/// - rounds exhausted → LadderExhausted
/// - rungs green + re-attack complete + no bypass → the badge, whose
///   strength depends on whether a real PoC retest ran
pub async fn drive_ladder(
    exec: &dyn RungExecutor,
    task: &PatchTask,
    writer: &mut dyn PatchWriter,
    reattacker: &mut dyn ReAttacker,
) -> anyhow::Result<LadderReport> {
    let cfg = &task.cfg;
    let baseline = capture_baseline(exec, cfg).await?;
    let mut prelude_evidence = baseline.evidence.clone();

    // Step 0 — the reproduction contract. No proof, no patch: the tree
    // is never touched for a finding the test cannot demonstrate.
    let (reproduces, step0_evidence) = crate::sec_ladder::verify_fail_to_pass(exec, cfg).await?;
    prelude_evidence.extend(step0_evidence);
    let accepted_no_test_lane = cfg.repro.is_none() && cfg.accept_no_failing_test;
    if !reproduces && !accepted_no_test_lane {
        return Ok(LadderReport {
            terminal: LadderTerminal::TestDoesNotReproduce,
            rounds: vec![],
            preexisting_failures: baseline.failing_tests.clone(),
            prelude_evidence,
            evidence_dir: cfg.evidence_dir.clone(),
        });
    }

    let mut rounds: Vec<RoundReport> = Vec::new();
    let mut last_failure: Option<String> = None;
    for round in 1..=cfg.max_rounds {
        if !writer.write_patch(round, last_failure.as_deref()).await? {
            return Ok(LadderReport {
                terminal: LadderTerminal::LadderExhausted,
                rounds,
                preexisting_failures: baseline.failing_tests.clone(),
                prelude_evidence,
                evidence_dir: cfg.evidence_dir.clone(),
            });
        }
        let (mut report, terminal) = evaluate_round(exec, cfg, &baseline, round).await?;
        if let Some(term) = terminal {
            rounds.push(report);
            return Ok(LadderReport { terminal: term, rounds, preexisting_failures: baseline.failing_tests.clone(), prelude_evidence, evidence_dir: cfg.evidence_dir.clone() });
        }
        // Rung 2 is evidence when it runs: a still-detonating PoC is a
        // patch failure even if the unit oracle and old suite are green.
        // A skipped PoC remains acceptable but downgrades the terminal
        // badge to static-only at the end.
        let rung1_satisfied = report.rung1.is_pass()
            || (accepted_no_test_lane && matches!(report.rung1, crate::sec_ladder::RungOutcome::Skipped(_)));
        let rungs_green = rung1_satisfied
            && !matches!(report.rung2, crate::sec_ladder::RungOutcome::Fail(_))
            && report.rung3.is_pass();
        if !rungs_green {
            let mut failure = format!("{:?} {:?} {:?}", report.rung1, report.rung2, report.rung3);
            // A bare CompileOrCollectionError forces the small writer to
            // guess which line it broke. The machine owns the redacted
            // runner output already; return the actionable tail verbatim
            // with the verdict. Evidence remains the full artifact — this
            // is only the corrective excerpt.
            for (label, path) in &report.evidence {
                if !(label.contains("rung1") || label.contains("rung2") || label.contains("rung3")) {
                    continue;
                }
                let tail = evidence_tail(path, 1400);
                if !tail.trim().is_empty() {
                    failure.push_str(&format!("\n--- {label} evidence tail ---\n{tail}"));
                }
            }
            last_failure = Some(failure);
            rounds.push(report);
            continue;
        }

        // Rungs 1-3 green — the right to rung 4 is earned. The re-attacker
        // sees the defect and the diff, nothing of the author's reasoning.
        let diff = (task.diff_capture)();
        if let Some(dir) = &cfg.evidence_dir {
            let path = crate::sec_ladder::write_text_evidence(dir, &format!("round{round}-diff"), &diff)?;
            report.evidence.push((format!("round{round}-diff"), path));
        }
        let raw_verdict = match reattacker.reattack(&diff, &task.finding_description).await {
            Ok(raw) => raw,
            Err(e) => format!("re-attack transport error: {e}"),
        };
        let verdict = parse_reattack_verdict(&raw_verdict);
        if let Some(dir) = &cfg.evidence_dir {
            let body = format!(
                "patch_complete: {}\nbypass_found: {:?}\nover_broad_or_fragile: {}\nminimal: {}\nvariant_locations: {:?}\n\n--- raw verdict ---\n{}\n",
                verdict.patch_complete,
                verdict.bypass_found,
                verdict.over_broad_or_fragile,
                verdict.minimal,
                verdict.variant_locations,
                raw_verdict
            );
            let path = crate::sec_ladder::write_text_evidence(dir, &format!("round{round}-rung4-reattack"), &body)?;
            report.evidence.push((format!("round{round}-rung4-reattack"), path));
        }

        let mut rejection_reasons: Vec<String> = Vec::new();
        if !verdict.patch_complete {
            rejection_reasons.push("re-attack did not confirm completeness".to_string());
        }
        if let Some(b) = &verdict.bypass_found {
            rejection_reasons.push(format!("re-attack bypass: {b}"));
        }
        if verdict.over_broad_or_fragile {
            rejection_reasons.push("re-attack marks the patch over-broad or fragile — simplify and re-run the ladder".to_string());
        }
        if !verdict.minimal {
            rejection_reasons.push("re-attack marks the patch non-minimal — remove unrelated lines and re-run the ladder".to_string());
        }
        let files_touched = diff_file_count(&diff);
        if files_touched > 3 {
            rejection_reasons.push(format!("diff touches {files_touched} files (>3) without mechanical justification — simplify before acceptance"));
        }

        report.rung4 = if rejection_reasons.is_empty() {
            crate::sec_ladder::RungOutcome::Pass
        } else {
            crate::sec_ladder::RungOutcome::Fail(rejection_reasons.join("; "))
        };
        let badge = terminal_badge(&report.rung1, &report.rung2);
        let rung4_pass = report.rung4.is_pass();
        rounds.push(report);
        if rung4_pass {
            return Ok(LadderReport {
                terminal: badge,
                rounds,
                preexisting_failures: baseline.failing_tests.clone(),
                prelude_evidence,
                evidence_dir: cfg.evidence_dir.clone(),
            });
        }
        // A bypass, an incomplete verdict, or required simplification IS
        // failure evidence — the next round's patch writer sees it verbatim.
        last_failure = Some(rejection_reasons.join("; "));
    }
    Ok(LadderReport {
        terminal: LadderTerminal::LadderExhausted,
        rounds,
        preexisting_failures: baseline.failing_tests.clone(),
        prelude_evidence,
        evidence_dir: cfg.evidence_dir.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec_ladder::RunnerKind;
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::Duration;

    struct ScriptExec {
        /// scenarios keyed by invocation-count-independent matcher —
        /// target/suite/PoC lanes stay distinct so an exit-zero oracle can
        /// prove a real before/after transition rather than reuse suite bytes.
        target_outputs: Mutex<Vec<(i32, String)>>,
        suite_outputs: Mutex<Vec<(i32, String)>>,
        poc_outputs: Mutex<Vec<(i32, String)>>,
    }

    impl ScriptExec {
        fn new(target: Vec<(i32, &str)>, suite: Vec<(i32, &str)>) -> Self {
            ScriptExec {
                target_outputs: Mutex::new(target.into_iter().map(|(c, o)| (c, o.to_string())).collect()),
                suite_outputs: Mutex::new(suite.into_iter().map(|(c, o)| (c, o.to_string())).collect()),
                poc_outputs: Mutex::new(vec![]),
            }
        }

        fn with_poc(mut self, poc: Vec<(i32, &str)>) -> Self {
            self.poc_outputs = Mutex::new(poc.into_iter().map(|(c, o)| (c, o.to_string())).collect());
            self
        }
    }

    fn pop_front(v: &Mutex<Vec<(i32, String)>>) -> (i32, String) {
        let mut g = v.lock().unwrap();
        if g.len() > 1 {
            g.remove(0)
        } else {
            g.first().cloned().unwrap_or((0, String::new()))
        }
    }

    #[async_trait::async_trait]
    impl RungExecutor for ScriptExec {
        async fn run(&self, argv: &[String], _cwd: &Path, _timeout: Duration) -> anyhow::Result<(i32, String, String)> {
            // the target command carries the filter argument; the suite does not
            let joined = argv.join(" ");
            let (code, out) = if joined.contains("sec_repro") {
                pop_front(&self.target_outputs)
            } else if argv.first().map(|s| s.as_str()) == Some("poc") {
                pop_front(&self.poc_outputs)
            } else {
                pop_front(&self.suite_outputs)
            };
            Ok((code, out, String::new()))
        }
    }

    const GREEN_ONE: &str = "running 1 test\ntest tests::sec_repro ... ok\n\ntest result: ok. 1 passed; 0 failed\n";
    const RED_TARGET: &str = "running 1 test\ntest tests::sec_repro ... FAILED\n\nfailures:\n    tests::sec_repro\n\ntest result: FAILED. 0 passed; 1 failed\n";

    struct ScriptedWriter {
        attempts: usize,
        pub calls: usize,
        pub feedback: Option<String>,
    }

    #[async_trait::async_trait]
    impl PatchWriter for ScriptedWriter {
        async fn write_patch(&mut self, _round: usize, last: Option<&str>) -> anyhow::Result<bool> {
            self.feedback = last.map(str::to_string);
            self.calls += 1;
            Ok(self.calls <= self.attempts)
        }
    }

    struct FixedReAttacker {
        verdict_json: String,
    }

    #[async_trait::async_trait]
    impl ReAttacker for FixedReAttacker {
        async fn reattack(&mut self, _diff: &str, _desc: &str) -> anyhow::Result<String> {
            Ok(self.verdict_json.clone())
        }
    }

    fn task(dir: &Path, has_poc: bool) -> PatchTask {
        let test_file = dir.join("sec_test.rs");
        std::fs::write(&test_file, "// repro\n").unwrap();
        PatchTask {
            cfg: LadderConfig {
                repro: Some(crate::sec_ladder::SecurityRepro {
                    target_test: "tests::sec_repro".into(),
                    security_test_file: test_file,
                    test_command: vec!["cargo".into(), "test".into(), "sec_repro".into()],
                }),
                accept_no_failing_test: false,
                suite_command: vec!["cargo".into(), "test".into()],
                runner: RunnerKind::Cargo,
                poc: if has_poc {
                    Some(crate::sec_ladder::PocRetest {
                        command: vec!["poc".into()],
                        oracle: crate::sec_ladder::PocSuccessOracle::ExitZero,
                    })
                } else {
                    None
                },
                max_rounds: 3,
                cwd: dir.to_path_buf(),
                timeout: Duration::from_secs(10),
                evidence_dir: None,
            },
            finding_description: "traversal in the archive unpacker".into(),
            diff_capture: Box::new(|| "diff --git a/x b/x\n+sanitize(path)".to_string()),
        }
    }

    const COMPLETE_VERDICT: &str = r#"The patch looks correct.
{
  "patch_complete": true,
  "bypass_found": null,
  "over_broad_or_fragile": false,
  "minimal": true,
  "variant_locations": []
}"#;

    #[tokio::test]
    async fn happy_path_produces_static_only_badge_without_poc() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), false);
        // baseline suite green; step0 target RED (proof); round1: target green, suite green
        let exec = ScriptExec::new(vec![(101, RED_TARGET), (0, GREEN_ONE)], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 1, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::RetestPassedStaticOnly, "no poc — never the full badge");
        assert_eq!(report.rounds.len(), 1);
    }

    #[test]
    fn sec_patch_write_tools_never_bypass_readonly_permissions() {
        // The ladder deliberately uses the ordinary write_file/edit_file
        // tools rather than a private patch channel. Therefore the ordinary
        // permission engine is the security boundary: in ReadOnly the patch
        // write is denied before the tool ever executes.
        let engine = crate::permission::PermissionEngine::new(crate::permission::PermissionMode::ReadOnly);
        assert!(matches!(
            engine.check("write_file", &serde_json::json!({"path": "src/vuln.py", "content": "patch"}), opaline_tools::RiskClass::Write),
            crate::permission::Verdict::Deny(_)
        ));
        assert!(matches!(
            engine.check("read_file", &serde_json::json!({"path": "src/vuln.py"}), opaline_tools::RiskClass::Read),
            crate::permission::Verdict::Allow
        ));
    }

    #[tokio::test]
    async fn accepted_no_failing_test_lane_is_explicit_and_static_only() {
        let tmp = tempfile::tempdir().unwrap();
        let mut t = task(tmp.path(), false);
        t.cfg.repro = None;
        t.cfg.accept_no_failing_test = true;
        // No target lane exists at all: only the regression suite runs.
        let exec = ScriptExec::new(vec![], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 1, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(writer.calls, 1, "the explicit user lane may patch; report={report:?}");
        assert_eq!(report.terminal, LadderTerminal::RetestPassedStaticOnly, "no fail-to-pass proof can never wear the full badge");
        assert!(matches!(report.rounds[0].rung1, crate::sec_ladder::RungOutcome::Skipped(_)), "{:?}", report.rounds[0].rung1);
        assert!(format!("{:?}", report.rounds[0].rung1).contains("no_failing_test_accepted"));
    }

    #[tokio::test]
    async fn accept_no_failing_test_does_not_rescue_a_broken_existing_oracle() {
        let tmp = tempfile::tempdir().unwrap();
        let mut t = task(tmp.path(), false);
        t.cfg.accept_no_failing_test = true;
        // A repro exists but is GREEN on vulnerable code. That is not an
        // impossible test class — it is a broken oracle, and patching remains refused.
        let exec = ScriptExec::new(vec![(0, GREEN_ONE)], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 1, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::TestDoesNotReproduce);
        assert_eq!(writer.calls, 0);
    }

    #[tokio::test]
    async fn step0_unproven_means_no_patch_attempted_at_all() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), false);
        // step0 target GREEN — the test does not reproduce anything
        let exec = ScriptExec::new(vec![(0, GREEN_ONE)], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 1, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::TestDoesNotReproduce);
        assert_eq!(writer.calls, 0, "the tree is never patched for an unproven finding");
    }

    #[tokio::test]
    async fn failing_rung_feedback_includes_the_runner_evidence_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let mut t = task(tmp.path(), false);
        t.cfg.evidence_dir = Some(tmp.path().join("evidence"));
        let exec = ScriptExec::new(
            vec![(101, RED_TARGET), (101, "SYNTAX-MARKER: the copy line is missing\nerror: expected an indented block")],
            vec![(0, GREEN_ONE)],
        );
        let mut writer = ScriptedWriter { attempts: 1, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::LadderExhausted, "{report:?}");
        assert!(writer.calls >= 2, "the second writer call is the one carrying corrective feedback");
        let feedback = writer.feedback.as_deref().unwrap_or("");
        assert!(feedback.contains("SYNTAX-MARKER"), "writer feedback must carry the actionable runner tail, got: {feedback}");
    }

    #[tokio::test]
    async fn bypass_feedback_iterates_then_exhausts_honestly() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), false);
        let exec = ScriptExec::new(vec![(101, RED_TARGET), (0, GREEN_ONE)], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 99, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker {
            verdict_json: r#"{"patch_complete": false, "bypass_found": "double-slash in path still traverses"}"#.into(),
        };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::LadderExhausted);
        assert_eq!(report.rounds.len(), 3, "max_rounds is mechanical, never endless: {}", report.rounds.len());
    }

    #[tokio::test]
    async fn adversarial_verdict_parser_never_invents_completeness() {
        // garbage → incomplete
        assert!(!parse_reattack_verdict("total nonsense, no json at all").patch_complete);
        // prose-wrapped json parses
        let v = parse_reattack_verdict(COMPLETE_VERDICT);
        assert!(v.patch_complete);
        assert!(v.bypass_found.is_none());
        assert!(v.minimal);
        // explicit bypass parses through
        let v2 = parse_reattack_verdict(r#"{"patch_complete": false, "bypass_found": "//etc/passwd"}"#);
        assert_eq!(v2.bypass_found.as_deref(), Some("//etc/passwd"));
        // missing patch_complete defaults FALSE, never true
        assert!(!parse_reattack_verdict(r#"{"minimal": true}"#).patch_complete);
        // missing minimal is not a free pass either — omissions in a
        // proof artifact inherit no benefit of the doubt.
        assert!(!parse_reattack_verdict(r#"{"patch_complete": true}"#).minimal);
    }

    #[tokio::test]
    async fn evidence_files_exist_for_every_rung_and_are_redacted() {
        let tmp = tempfile::tempdir().unwrap();
        let mut t = task(tmp.path(), false);
        let evidence_dir = tmp.path().join("evidence");
        t.cfg.evidence_dir = Some(evidence_dir.clone());
        let secret = "sk-live-abc123def456ghi789";
        let green_with_secret = format!("{GREEN_ONE}\nleak in output: {secret}\n");
        let exec = ScriptExec::new(vec![(101, RED_TARGET), (0, GREEN_ONE)], vec![(0, green_with_secret.as_str())]);
        let mut writer = ScriptedWriter { attempts: 1, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::RetestPassedStaticOnly);
        assert_eq!(report.prelude_evidence.len(), 2, "baseline + step0 evidence: {:?}", report.prelude_evidence);
        let labels: Vec<String> = report.rounds[0].evidence.iter().map(|(label, _)| label.clone()).collect();
        for required in ["round1-rung1-target", "round1-rung3-suite", "round1-rung4-reattack"] {
            assert!(labels.iter().any(|l| l == required), "missing {required} in {labels:?}");
        }
        assert!(matches!(report.rounds[0].rung4, crate::sec_ladder::RungOutcome::Pass), "{:?}", report.rounds[0].rung4);
        let mut saw_redaction = false;
        for (_, path) in report.prelude_evidence.iter().chain(report.rounds[0].evidence.iter()) {
            assert!(path.exists(), "evidence path does not exist: {path:?}");
            let text = std::fs::read_to_string(path).unwrap();
            assert!(!text.contains(secret), "secret reached evidence artifact {path:?}");
            saw_redaction |= text.contains("[REDACTED:");
        }
        assert!(saw_redaction, "at least one command artifact carried the redacted marker");
    }

    #[tokio::test]
    async fn non_minimal_or_overbroad_patch_cannot_pass_rung4() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), false);
        let exec = ScriptExec::new(vec![(101, RED_TARGET), (0, GREEN_ONE)], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 99, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker {
            verdict_json: r#"{"patch_complete": true, "bypass_found": null, "over_broad_or_fragile": true, "minimal": false, "variant_locations": []}"#.into(),
        };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::LadderExhausted);
        assert_eq!(writer.calls, 3, "simplification feedback iterates, then the mechanical cap stops it");
        assert!(report.rounds.iter().all(|r| format!("{:?}", r.rung4).contains("non-minimal")), "{:?}", report.rounds);
    }

    #[test]
    fn diff_file_count_is_a_mechanical_overbreadth_signal() {
        assert_eq!(diff_file_count("diff --git a/a b/a\n+x\ndiff --git a/b b/b\n+y\n"), 2);
        assert_eq!(diff_file_count("--- a/x\n+++ b/x\n+x\n--- a/y\n+++ b/y\n+y\n"), 2, "production snapshot/no-index diffs count their file header pairs");
        assert_eq!(diff_file_count("--- /dev/null\n+++ b/new\n+x\n--- a/old\n+++ /dev/null\n-x\n"), 2, "real creation/removal headers still count as files");
        assert_eq!(diff_file_count("--- a/x\nnot-a-header\n"), 0, "a bare unified-looking content line is not a file header");
    }

    #[tokio::test]
    async fn full_poc_transition_earns_the_full_badge() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), true); // poc exists
        // Baseline PoC exits zero (exploit detonated); the same command in
        // the patched isolated copy exits nonzero (oracle dead). Only that
        // transition may earn the full badge.
        let exec = ScriptExec::new(vec![(101, RED_TARGET), (0, GREEN_ONE)], vec![(0, GREEN_ONE)])
            .with_poc(vec![(0, "exploit detonated"), (1, "blocked")]);
        let mut writer = ScriptedWriter { attempts: 1, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::RetestPassed);
        assert!(report.rounds[0].rung2.is_pass(), "{:?}", report.rounds[0].rung2);
    }

    #[tokio::test]
    async fn still_detonating_poc_blocks_success_and_feeds_the_next_round() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), true);
        // Both baseline and post-patch executions exit zero: the exploit is
        // still alive. Green unit tests must not launder that fact into a pass.
        let exec = ScriptExec::new(vec![(101, RED_TARGET), (0, GREEN_ONE)], vec![(0, GREEN_ONE)])
            .with_poc(vec![(0, "exploit detonated")]);
        let mut writer = ScriptedWriter { attempts: 99, calls: 0, feedback: None };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::LadderExhausted);
        assert_eq!(writer.calls, 3);
        assert!(report.rounds.iter().all(|r| format!("{:?}", r.rung2).contains("still reproduces")), "{:?}", report.rounds);
    }
}
