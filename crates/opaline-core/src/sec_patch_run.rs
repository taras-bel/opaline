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
    let minimal = v.get("minimal").and_then(|x| x.as_bool()).unwrap_or(true);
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

    // Step 0 — the reproduction contract. No proof, no patch: the tree
    // is never touched for a finding the test cannot demonstrate.
    if !crate::sec_ladder::verify_fail_to_pass(exec, cfg).await? {
        return Ok(LadderReport {
            terminal: LadderTerminal::TestDoesNotReproduce,
            rounds: vec![],
            preexisting_failures: baseline.failing_tests.clone(),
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
            });
        }
        let (report, terminal) = evaluate_round(exec, cfg, &baseline, round).await?;
        if let Some(term) = terminal {
            rounds.push(report);
            return Ok(LadderReport { terminal: term, rounds, preexisting_failures: baseline.failing_tests.clone() });
        }
        let rungs_green = report.rung1.is_pass() && report.rung3.is_pass();
        if !rungs_green {
            last_failure = Some(format!("{:?} {:?}", report.rung1, report.rung3));
            rounds.push(report);
            continue;
        }

        // Rungs 1-3 green — the right to rung 4 is earned. The re-attacker
        // sees the defect and the diff, nothing of the author's reasoning.
        let diff = (task.diff_capture)();
        let raw_verdict = reattacker.reattack(&diff, &task.finding_description).await.unwrap_or_default();
        let verdict = parse_reattack_verdict(&raw_verdict);
        let poc_skipped = matches!(report.rung2, crate::sec_ladder::RungOutcome::Skipped(_));
        rounds.push(report);
        if verdict.patch_complete && verdict.bypass_found.is_none() {
            return Ok(LadderReport {
                terminal: terminal_badge(cfg.has_poc, poc_skipped),
                rounds,
                preexisting_failures: baseline.failing_tests.clone(),
            });
        }
        // A bypass or an incomplete verdict IS failure evidence — the
        // next round's patch writer sees it verbatim.
        last_failure = Some(match &verdict.bypass_found {
            Some(b) => format!("re-attack bypass: {b}"),
            None => "re-attack did not confirm completeness".to_string(),
        });
    }
    Ok(LadderReport {
        terminal: LadderTerminal::LadderExhausted,
        rounds,
        preexisting_failures: baseline.failing_tests.clone(),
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
        /// the test maps (command-contains, on-call-N) to outputs, where
        /// N tracks PER PATTERN so the suite-vs-target discrimination
        /// stays legible.
        target_outputs: Mutex<Vec<(i32, String)>>,
        suite_outputs: Mutex<Vec<(i32, String)>>,
    }

    impl ScriptExec {
        fn new(target: Vec<(i32, &str)>, suite: Vec<(i32, &str)>) -> Self {
            ScriptExec {
                target_outputs: Mutex::new(target.into_iter().map(|(c, o)| (c, o.to_string())).collect()),
                suite_outputs: Mutex::new(suite.into_iter().map(|(c, o)| (c, o.to_string())).collect()),
            }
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
    }

    #[async_trait::async_trait]
    impl PatchWriter for ScriptedWriter {
        async fn write_patch(&mut self, _round: usize, _last: Option<&str>) -> anyhow::Result<bool> {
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
                target_test: "tests::sec_repro".into(),
                security_test_file: test_file,
                test_command: vec!["cargo".into(), "test".into(), "sec_repro".into()],
                suite_command: vec!["cargo".into(), "test".into()],
                runner: RunnerKind::Cargo,
                has_poc,
                max_rounds: 3,
                cwd: dir.to_path_buf(),
                timeout: Duration::from_secs(10),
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
        let mut writer = ScriptedWriter { attempts: 1, calls: 0 };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::RetestPassedStaticOnly, "no poc — never the full badge");
        assert_eq!(report.rounds.len(), 1);
    }

    #[tokio::test]
    async fn step0_unproven_means_no_patch_attempted_at_all() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), false);
        // step0 target GREEN — the test does not reproduce anything
        let exec = ScriptExec::new(vec![(0, GREEN_ONE)], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 1, calls: 0 };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        assert_eq!(report.terminal, LadderTerminal::TestDoesNotReproduce);
        assert_eq!(writer.calls, 0, "the tree is never patched for an unproven finding");
    }

    #[tokio::test]
    async fn bypass_feedback_iterates_then_exhausts_honestly() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), false);
        let exec = ScriptExec::new(vec![(101, RED_TARGET), (0, GREEN_ONE)], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 99, calls: 0 };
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
    }

    #[tokio::test]
    async fn full_poc_path_earns_the_full_badge() {
        let tmp = tempfile::tempdir().unwrap();
        let t = task(tmp.path(), true); // poc exists
        let exec = ScriptExec::new(vec![(101, RED_TARGET), (0, GREEN_ONE)], vec![(0, GREEN_ONE)]);
        let mut writer = ScriptedWriter { attempts: 1, calls: 0 };
        let mut attacker = FixedReAttacker { verdict_json: COMPLETE_VERDICT.into() };
        let report = drive_ladder(&exec, &t, &mut writer, &mut attacker).await.unwrap();
        // poc exists but its oracle is not yet wired — rung2 skipped honestly,
        // so even here the badge is static-only. The full badge waits for the
        // oracle machinery; the test pins that honesty never inflates early.
        assert_eq!(report.terminal, LadderTerminal::RetestPassedStaticOnly);
    }
}
