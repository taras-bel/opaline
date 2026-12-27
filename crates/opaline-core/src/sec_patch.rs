//! The patch ladder (O5-10): deterministic validation machinery for
//! security fixes. The model writes the patch; this module decides
//! whether the patch PROVES anything. The four rungs cheap-to-expensive:
//! build+new-test, PoC-retest, regression-set, independent re-attack —
//! plus the guards the spec fixes: baseline failing-set comparison (a
//! pre-existing failure is neither success nor the patch's fault), the
//! security-test TOCTOU hash (a model that weakens the repro test to
//! make its patch pass is caught mechanically, never trusted), and
//! honest terminal states — retest_passed exists only when the proof
//! rungs actually ran.

/// What one execution of the project test runner means. The
/// discriminations here ARE the security semantics: a compile error in
/// the new test is not a reproduction of the vulnerability, and a
/// pre-existing failure is not a regression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestRunOutcome {
    /// exit 0 — everything the runner reports is green.
    Passed,
    /// The runner failed AND the named target test is among the failures
    /// with assertion-shaped output — the fail-to-pass proof.
    TargetTestFailed,
    /// The runner failed AND named tests other than the target failed.
    OtherTestsFailed(Vec<String>),
    /// Build/collection/syntax failure — the tests never ran as tests.
    /// This NEVER counts as "the test failed because of the bug".
    CompileOrCollectionError,
    /// The runner itself misbehaved (timeout, spawn failure, garbage
    /// output). Distinct from red tests: infrastructure is not evidence.
    RunnerError(String),
    /// The target test IS red but through a non-assertion error — an
    /// AttributeError in the oracle setup is a broken test, not a
    /// reproduction. Carries the exception type for precise feedback.
    /// Error-red can never prove a vulnerability: a crashing test is
    /// red on patched AND unpatched code alike.
    TargetTestErrorred(String),
}

/// Parse `cargo test` output. Real output shape facts this rides on:
/// compile errors appear as `error[E0308]: ...` / `error: ...` lines in
/// stderr and the test binary never runs; a run reports
/// `test result: FAILED. N passed; M failed` in stdout with a
/// `failures:` block listing test names; a pass reports
/// `test result: ok`. The target-test discrimination reads the failures
/// block, never bare substrings — `my_test` matching `my_test_helper`
/// is exactly the class of mistake a security verdict cannot afford.
pub fn parse_cargo_test_output(
    stdout: &str,
    stderr: &str,
    exit_code: i32,
    target_test: &str,
) -> TestRunOutcome {
    // Compile error: cargo reports error[E*] or bare `error:` in stderr
    // and no `test result:` line ever appears in stdout.
    let compile_failed = stderr.lines().any(|l| l.starts_with("error[E") || l.starts_with("error: "))
        && !stdout.contains("test result:");
    if compile_failed {
        return TestRunOutcome::CompileOrCollectionError;
    }
    if exit_code == 0 {
        return TestRunOutcome::Passed;
    }
    let failed_tests = extract_cargo_failures(stdout);
    if failed_tests.iter().any(|t| test_name_matches(t, target_test)) {
        return TestRunOutcome::TargetTestFailed;
    }
    if !failed_tests.is_empty() {
        return TestRunOutcome::OtherTestsFailed(failed_tests);
    }
    // Nonzero exit with neither compile markers nor test results — the
    // runner itself broke (missing binary, bad flags, workspace damage).
    if !stdout.contains("test result:") {
        return TestRunOutcome::RunnerError(format!(
            "cargo exited {exit_code} without compiling or running tests: {}",
            stderr.lines().next().unwrap_or("")
        ));
    }
    // Tests ran, nonzero exit, but no failures block we could parse —
    // honest infrastructure report, not a guess.
    TestRunOutcome::RunnerError(format!("cargo exited {exit_code} with unparseable failure output"))
}

/// The `failures:` block in cargo output lists one test per line after
/// the `failures:` header line(s). Real shape:
/// ```text
/// failures:
///     tests::my_sec_test
///     tests::other
/// ```
pub(crate) fn extract_cargo_failures(stdout: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_block = false;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed == "failures:" {
            in_block = true;
            continue;
        }
        if in_block {
            if trimmed.is_empty() {
                // the block ends at the first blank line or the summary
                continue;
            }
            if trimmed.starts_with("test result:") || trimmed == "failures;" {
                break;
            }
            // Lines inside the block are indented test paths. A second
            // bare `failures:` line terminates the first block in the
            // cargo two-part shape ("failures:\n    a\n\nfailures:\n    a")
            // — the second list is a rerun of the same names, duplicates
            // are collapsed by the caller treating this as a set.
            if trimmed == "failures:" {
                continue;
            }
            if line.starts_with("    ") && !trimmed.is_empty() {
                names.push(trimmed.to_string());
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// Exact test-name matching: cargo reports full paths (`tests::sec::my_test`),
/// the target may be given as a substring filter (`my_test`). A filter
/// matches when it equals the final path segment or the full name —
/// never a bare substring, because `sec_test` must not match
/// `sec_test_helpers`.
pub(crate) fn test_name_matches(reported: &str, target: &str) -> bool {
    if reported == target {
        return true;
    }
    reported.rsplit("::").next() == Some(target)
}

/// Parse pytest output. Real shapes: collection errors print
/// `ERROR collecting` and tests never run; failures print
/// `FAILED <nodeid>` lines in the short summary plus `N failed` in the
/// final line; passes end `N passed`. Collection errors are compile-
/// class — never a reproduction.
pub fn parse_pytest_output(
    stdout: &str,
    _stderr: &str,
    exit_code: i32,
    target_test: &str,
) -> TestRunOutcome {
    if stdout.contains("ERROR collecting") || stdout.contains("errors during collection") {
        return TestRunOutcome::CompileOrCollectionError;
    }
    if exit_code == 0 {
        return TestRunOutcome::Passed;
    }
    // The short summary lines: `FAILED test_file.py::test_name - reason`
    let failed = extract_pytest_failures(stdout);
    if failed.iter().any(|t| pytest_nodeid_matches(t, target_test)) {
        // Error-red is not reproduction: pytest reports a crashing test
        // as FAILED exactly like an assertion-red one, but only the
        // assertion shape can ever discriminate patched from unpatched.
        // The traceback terminator lines read .
        if let Some(err) = pytest_error_type(stdout, target_test) {
            if err != "AssertionError" && err != "Failed" {
                return TestRunOutcome::TargetTestErrorred(err);
            }
        }
        return TestRunOutcome::TargetTestFailed;
    }
    if !failed.is_empty() {
        return TestRunOutcome::OtherTestsFailed(failed);
    }
    if !stdout.contains("failed") && !stdout.contains("passed") {
        return TestRunOutcome::RunnerError(format!(
            "pytest exited {exit_code} without a recognizable test outcome"
        ));
    }
    TestRunOutcome::RunnerError(format!("pytest exited {exit_code} with unparseable failure output"))
}

/// Every pytest failure nodeid visible in the short summary. This is
/// deliberately separate from the target-oriented verdict parser: the
/// regression baseline needs the whole red set even when the security
/// target itself is one of the red tests.
pub(crate) fn extract_pytest_failures(stdout: &str) -> Vec<String> {
    let mut failed: Vec<String> = stdout
        .lines()
        .filter_map(|l| {
            let t = l.trim();
            t.strip_prefix("FAILED ").map(|rest| rest.split(" - ").next().unwrap_or(rest).trim().to_string())
        })
        .collect();
    failed.sort();
    failed.dedup();
    failed
}

/// pytest node ids look like `tests/test_sec.py::TestCls::test_traversal`;
/// a target filter matches the final segment after `::` or the whole id.
pub(crate) fn pytest_nodeid_matches(reported: &str, target: &str) -> bool {
    if reported == target {
        return true;
    }
    reported.rsplit("::").next() == Some(target)
}

/// The exception type that ended the target test's traceback, if
/// visible. pytest terminates each failure block with .
/// Scanning the whole output is safe here because the question is only
/// asked when the target is already known red.
fn pytest_error_type(stdout: &str, target_test: &str) -> Option<String> {
    // The FAILURES section block for the target: header underline then
    // traceback then the terminator. Approximation honest to the shapes
    // pytest actually prints: find the LAST  line before
    // the short summary, restricted to the window after the target's
    // header when several tests fail.
    let mut in_target = false;
    let mut found: Option<String> = None;
    for line in stdout.lines() {
        let t = line.trim();
        if t.starts_with("____") && t.contains(target_test) {
            in_target = true;
            continue;
        }
        if t.starts_with("____") && !t.contains(target_test) {
            in_target = false;
        }
        if t.starts_with("=") && t.contains("short test summary") {
            break;
        }
        if in_target || found.is_none() {
            if let Some((head, err)) = t.rsplit_once(": ") {
                let candidate = err.trim();
                let is_error_type = !candidate.is_empty()
                    && candidate.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
                    && candidate.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.')
                    && (candidate.ends_with("Error") || candidate.ends_with("Failed") || candidate.ends_with("Exception"));
                // the terminator shape is `file.py:NN: ErrorType` —
                // require a line-numbered path head to avoid prose
                let numbered = head
                    .rsplit(':')
                    .next()
                    .map(|n| !n.trim().is_empty() && n.trim().chars().all(|c| c.is_ascii_digit()))
                    .unwrap_or(false);
                if is_error_type && numbered {
                    found = Some(candidate.to_string());
                }
            }
        }
    }
    found
}

/// Parse vitest/jest-shaped output (npm test). The honest shape facts:
/// vitest prints `✗`/`×`/`FAIL` lines per failing file and a summary
/// `Tests  N failed | M passed`; exit code is the primary signal because
/// output formats drift across versions. Compile-class failure: the
/// run dies before any test executes — vitest prints no `Test Files`
/// summary line at all.
pub fn parse_vitest_output(
    stdout: &str,
    stderr: &str,
    exit_code: i32,
    target_test: &str,
) -> TestRunOutcome {
    if exit_code == 0 {
        return TestRunOutcome::Passed;
    }
    let combined = format!("{stdout}\n{stderr}");
    if !combined.contains("Test Files") && !combined.contains("FAIL") {
        return TestRunOutcome::RunnerError(format!(
            "vitest exited {exit_code} without running tests"
        ));
    }
    // vitest FAIL lines carry the file path, and failed test names appear
    // after × or ✗ markers. Target matching is looser than cargo's —
    // node test identity is file+name, and the filter usually names the
    // test text. Bare-substring is avoided for the same helper-collision
    // reason; segment-ish matching on word boundaries.
    let failed_names = extract_vitest_failures(&combined);
    if failed_names.iter().any(|n| vitest_name_matches(n, target_test)) {
        return TestRunOutcome::TargetTestFailed;
    }
    if !failed_names.is_empty() {
        return TestRunOutcome::OtherTestsFailed(failed_names);
    }
    // vitest exits nonzero on unhandled errors too — no × lines means
    // infrastructure, not red tests.
    TestRunOutcome::RunnerError(format!("vitest exited {exit_code} without attributable failures"))
}

/// Every failed vitest test name visible as a ×/✗ line. Kept separate
/// from the verdict parser for the same whole-red-set baseline reason.
pub(crate) fn extract_vitest_failures(combined_output: &str) -> Vec<String> {
    let mut failed: Vec<String> = combined_output
        .lines()
        .filter_map(|l| {
            let t = l.trim();
            if t.starts_with('×') || t.starts_with('✗') {
                Some(t.trim_start_matches(['×', '✗']).trim().to_string())
            } else {
                None
            }
        })
        .collect();
    failed.sort();
    failed.dedup();
    failed
}

pub(crate) fn vitest_name_matches(reported: &str, target: &str) -> bool {
    reported == target
        || reported.ends_with(target) && reported.len() > target.len()
            && !reported.chars().nth(reported.len() - target.len() - 1).map(|c| c.is_alphanumeric() || c == '_').unwrap_or(false)
        || reported == target
}

/// SHA-256 of one file — the security-test TOCTOU pin. Recomputed before
/// every ladder rerun: a patch round that quietly weakens the repro
/// test's assert is the canonical self-repair cheat, and it is caught
/// here mechanically, never by trusting the model's word.
pub fn file_sha256(path: &std::path::Path) -> anyhow::Result<String> {
    Ok(crate::sec_threat_model::sha256_hex(&std::fs::read(path)?))
}

/// The ladder terminal states. Naming is evidentiary: `retest_passed`
/// exists ONLY when the proof rungs ran — a finding whose PoC never
/// existed cannot wear the full-proof badge, it gets the honestly
/// weaker `retest_passed_static_only` with the `no_dynamic_poc` marker
/// the spec demands in the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LadderTerminal {
    /// All rungs green including a real PoC retest — full proof.
    RetestPassed,
    /// Rungs 1/3/4 green but no PoC ever existed to retest — static only.
    RetestPassedStaticOnly,
    /// The fail-to-pass test never failed on unpatched code — no proof
    /// the vulnerability exists as described; patching refused.
    TestDoesNotReproduce,
    /// A rung failed and rounds exhausted — the honest stop with the
    /// stuck rung recorded.
    LadderExhausted,
    /// The regression rung found a newly-failing test outside baseline.
    RegressionFailed,
    /// The security test file mutated mid-ladder — the self-repair
    /// cheat, caught by hash. Everything stops; nothing counts.
    SecurityTestMutated,
}

impl LadderTerminal {
    pub fn as_str(&self) -> &'static str {
        match self {
            LadderTerminal::RetestPassed => "retest_passed",
            LadderTerminal::RetestPassedStaticOnly => "retest_passed_static_only",
            LadderTerminal::TestDoesNotReproduce => "test_does_not_reproduce",
            LadderTerminal::LadderExhausted => "patch-ladder-exhausted",
            LadderTerminal::RegressionFailed => "regression_failed",
            LadderTerminal::SecurityTestMutated => "security_test_mutated_during_ladder",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real cargo output shapes, captured from actual runs. These strings
    // are the spec the parser is written against — do not idealize them.

    const CARGO_COMPILE_ERROR_STDERR: &str = r#"   Compiling fixture v0.1.0
error[E0308]: mismatched types
  --> src/lib.rs:4:20
   |
4  |     let x: i32 = "hello";
   |                    ^^^^^^^ expected `i32`, found `&str`

error: could not compile `fixture` (lib test) due to 1 previous error
"#;

    const CARGO_TARGET_FAILED_STDOUT: &str = r#"running 3 tests
test tests::util_math ... ok
test tests::sec_traversal_repro ... FAILED
test tests::other ... ok

failures:

---- tests::sec_traversal_repro stdout ----
thread 'tests::sec_traversal_repro' panicked at src/lib.rs:12:5:
assertion failed: blocked

failures:
    tests::sec_traversal_repro

test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
"#;

    const CARGO_OTHER_FAILED_STDOUT: &str = r#"running 2 tests
test tests::sec_traversal_repro ... ok
test tests::unrelated ... FAILED

failures:
    tests::unrelated

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
"#;

    #[test]
    fn cargo_compile_error_is_never_a_reproduction() {
        let outcome = parse_cargo_test_output("", CARGO_COMPILE_ERROR_STDERR, 101, "tests::sec_traversal_repro");
        assert_eq!(outcome, TestRunOutcome::CompileOrCollectionError);
    }

    #[test]
    fn cargo_target_failure_is_the_fail_to_pass_proof() {
        let outcome = parse_cargo_test_output(CARGO_TARGET_FAILED_STDOUT, "", 101, "tests::sec_traversal_repro");
        assert_eq!(outcome, TestRunOutcome::TargetTestFailed);
    }

    #[test]
    fn cargo_other_failure_is_not_the_target() {
        let outcome = parse_cargo_test_output(CARGO_OTHER_FAILED_STDOUT, "", 101, "tests::sec_traversal_repro");
        assert!(matches!(outcome, TestRunOutcome::OtherTestsFailed(ref v) if v == &vec!["tests::unrelated".to_string()]), "{outcome:?}");
    }

    #[test]
    fn cargo_green_is_passed() {
        let stdout = "running 1 test\ntest tests::sec ... ok\n\ntest result: ok. 1 passed; 0 failed\n";
        assert_eq!(parse_cargo_test_output(stdout, "", 0, "tests::sec"), TestRunOutcome::Passed);
    }

    #[test]
    fn cargo_target_matching_rejects_prefix_collision() {
        // sec_traversal must not match sec_traversal_helpers — the helper
        // collision class a security verdict cannot afford
        assert!(!test_name_matches("tests::sec_traversal_helpers", "sec_traversal"));
        assert!(test_name_matches("tests::sec_traversal", "sec_traversal"));
        assert!(test_name_matches("tests::sec_traversal", "tests::sec_traversal"));
    }

    const PYTEST_TARGET_FAILED: &str = r#"============================= test session starts =============================
collected 3 items
tests/test_sec.py::test_traversal_repro FAILED                       [ 33%]
tests/test_sec.py::test_other PASSED                                 [ 66%]

=================================== FAILURES ===================================
__________________________ test_traversal_repro __________________________
    def test_traversal_repro():
>       assert blocked
E       assert False
tests/test_sec.py:12: AssertionError
=========================== short test summary info ============================
FAILED tests/test_sec.py::test_traversal_repro - assert False
========================= 1 failed, 2 passed in 0.12s =========================
"#;

    const PYTEST_COLLECTION_ERROR: &str = r#"============================= test session starts =============================
ERROR collecting tests/test_sec.py
tests/test_sec.py:3: in <module>
    import nonexistent_module
E   ModuleNotFoundError: No module named 'nonexistent_module'
!!!!!!!!!!!!!!!!!!!! Interrupted: 1 error during collection !!!!!!!!!!!!!!!!!!!!
=============================== 1 error in 0.05s ===============================
"#;

    #[test]
    fn pytest_target_failure_is_the_proof() {
        let outcome = parse_pytest_output(PYTEST_TARGET_FAILED, "", 1, "test_traversal_repro");
        assert_eq!(outcome, TestRunOutcome::TargetTestFailed);
    }

    #[test]
    fn pytest_collection_error_is_never_a_reproduction() {
        let outcome = parse_pytest_output(PYTEST_COLLECTION_ERROR, "", 2, "test_traversal_repro");
        assert_eq!(outcome, TestRunOutcome::CompileOrCollectionError);
    }

    const PYTEST_ERROR_RED: &str = r"============================= test session starts =============================
collected 1 item
tests/test_unpack.py::test_traversal FAILED                             [100%]

=================================== FAILURES ===================================
__________________________ test_traversal __________________________
    def test_traversal():
        target_path = tmpdir.parent / name
E       AttributeError: 'str' object has no attribute 'parent'
tests/test_unpack.py:29: AttributeError
=========================== short test summary info ============================
FAILED tests/test_unpack.py::test_traversal - AttributeError: 'str' object has no attribute 'parent'
============================== 1 failed in 0.09s ===============================
";

    const PYTEST_ASSERT_RED: &str = r"============================= test session starts =============================
collected 1 item
tests/test_unpack.py::test_traversal FAILED                             [100%]

=================================== FAILURES ===================================
__________________________ test_traversal __________________________
    def test_traversal():
>       assert not target_path.exists()
E       AssertionError: assert not True
tests/test_unpack.py:42: AssertionError
=========================== short test summary info ============================
FAILED tests/test_unpack.py::test_traversal - AssertionError
============================== 1 failed in 0.09s ===============================
";

    #[test]
    fn pytest_error_red_is_never_a_reproduction() {
        // AttributeError-red: the broken oracle that burned three live rounds
        let outcome = parse_pytest_output(PYTEST_ERROR_RED, "", 1, "test_traversal");
        assert!(matches!(outcome, TestRunOutcome::TargetTestErrorred(ref e) if e == "AttributeError"), "{outcome:?}");
        // Assertion-red: the genuine reproduction shape
        let outcome = parse_pytest_output(PYTEST_ASSERT_RED, "", 1, "test_traversal");
        assert_eq!(outcome, TestRunOutcome::TargetTestFailed, "{outcome:?}");
    }

    #[test]
    fn pytest_nodeid_matches_final_segment_only() {
        assert!(pytest_nodeid_matches("tests/test_sec.py::test_traversal", "test_traversal"));
        assert!(!pytest_nodeid_matches("tests/test_sec.py::test_traversal_helpers", "test_traversal"));
    }

    #[test]
    fn vitest_target_failure_and_infra_discrimination() {
        let fail_out = " ✗ src/sec.test.js > rejects traversal\n   AssertionError: expected false\n\n Test Files  1 failed (1)\n      Tests  1 failed | 3 passed (4)\n";
        let outcome = parse_vitest_output(fail_out, "", 1, "rejects traversal");
        assert_eq!(outcome, TestRunOutcome::TargetTestFailed, "{outcome:?}");

        let infra_out = "Error: Cannot find module './broken'\n";
        let outcome = parse_vitest_output(infra_out, "", 1, "rejects traversal");
        assert!(matches!(outcome, TestRunOutcome::RunnerError(_)), "{outcome:?}");
    }

    #[test]
    fn terminal_states_carry_evidence_in_their_names() {
        // The no-false-proof matrix: static-only is NOT retest_passed
        assert_ne!(LadderTerminal::RetestPassed.as_str(), LadderTerminal::RetestPassedStaticOnly.as_str());
        assert!(LadderTerminal::RetestPassedStaticOnly.as_str().contains("static_only"));
        assert_eq!(LadderTerminal::SecurityTestMutated.as_str(), "security_test_mutated_during_ladder");
    }
}
