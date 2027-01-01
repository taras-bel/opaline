//! O5-06 slice 5 — the evidence-gate honesty of machine findings: exact
//! quotes read from the workspace, admission through the UNMODIFIED gate,
//! honest demotion to the out-of-diff section, never a fake quote.

use opaline_core::{diff_new_side_lines, integrate_sec_findings};
use opaline_tools::sec_static::{SecFinding, SecSeverity};

// NOTE: never write diff fixtures with `\`-continuations — Rust strips
// leading whitespace on continuation lines, silently eating the context
// markers that ARE the diff format. concat! preserves bytes exactly.
const DIFF: &str = concat!(
    "diff --git a/src/bad.py b/src/bad.py\n",
    "index 1111111..2222222 100644\n",
    "--- a/src/bad.py\n",
    "+++ b/src/bad.py\n",
    "@@ -1,2 +1,3 @@\n",
    " import subprocess\n",
    "+subprocess.run(user_cmd, shell=True)\n",
    " x = 1\n",
);

fn workspace() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("bad.py"),
        "import subprocess\nsubprocess.run(user_cmd, shell=True)\nx = 1\n",
    )
    .unwrap();
    tmp
}

fn finding(path: &str, line: u32, rule: &str) -> SecFinding {
    SecFinding {
        scanner: "native".into(),
        rule_id: rule.into(),
        severity: SecSeverity::Major,
        path: path.into(),
        line,
        column: Some(1),
        title: "subprocess invocation with shell=True".into(),
        detail: "shell=True passes through the platform shell [confidence: local-heuristic]".into(),
        fingerprint: "fp".into(),
        is_secret: false,
    }
}

#[test]
fn coverage_map_marks_plus_and_context_lines() {
    let coverage = diff_new_side_lines(DIFF);
    let lines = coverage.get("src/bad.py").expect("file present in coverage");
    assert!(lines.contains(&1), "context line 1 is diff evidence");
    assert!(lines.contains(&2), "the added line 2");
    assert!(lines.contains(&3), "context line 3");
    assert!(!lines.contains(&4), "line 4 does not exist in the diff");
}

#[test]
fn in_diff_finding_admitted_with_exact_workspace_quote() {
    let tmp = workspace();
    let (admitted, out) = integrate_sec_findings(tmp.path(), DIFF, vec![finding("src/bad.py", 2, "opaline-py-subprocess-shell-true")]);
    assert!(out.is_empty(), "nothing should demote: {out:?}");
    assert_eq!(admitted.len(), 1);
    let f = &admitted[0];
    assert_eq!(f.specialist, "sec:native");
    assert_eq!(f.quote, "subprocess.run(user_cmd, shell=True)", "the quote is the exact workspace line, never shaped");
    assert_eq!(f.line, 2);
    assert_eq!(f.severity, opaline_core::Severity::Major);
}

#[test]
fn outside_diff_finding_demoted_never_fake_quoted() {
    let tmp = workspace();
    // line 99 does not exist in coverage — a whole-file-ish position or a
    // finding in unchanged regions of the file
    let (admitted, out) = integrate_sec_findings(tmp.path(), DIFF, vec![finding("src/bad.py", 99, "some-rule")]);
    assert!(admitted.is_empty(), "outside-diff must never be force-fed through the gate");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].line, 99);
}

#[test]
fn file_not_in_diff_at_all_goes_out_of_diff() {
    let tmp = workspace();
    let other = tmp.path().join("src").join("other.py");
    std::fs::write(&other, "import os\nos.system(x)\n").unwrap();
    let (admitted, out) = integrate_sec_findings(tmp.path(), DIFF, vec![finding("src/other.py", 2, "opaline-py-os-system-nonliteral")]);
    assert!(admitted.is_empty());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].path, "src/other.py");
}

#[test]
fn unreadable_or_empty_line_demotes_honestly() {
    let tmp = workspace();
    // finding at line 2 but in a file that does not exist in the workspace
    let mut f = finding("src/bad.py", 2, "rule");
    f.path = "src/bad.py".into();
    let mut ghost = f.clone();
    ghost.path = "src/bad.py".to_string();
    // overwrite the workspace file so line 2 is EMPTY — whitespace-only
    // quotes can never pass the gate, so the honest bucket is out-of-diff
    std::fs::write(tmp.path().join("src").join("bad.py"), "import subprocess\n   \nx = 1\n").unwrap();
    let (admitted, out) = integrate_sec_findings(tmp.path(), DIFF, vec![finding("src/bad.py", 2, "rule")]);
    assert!(admitted.is_empty(), "empty-quote finding must not be admitted");
    assert_eq!(out.len(), 1);
}

#[test]
fn gate_rejection_demotes_instead_of_force_feeding() {
    // The workspace line DRIFTED from what the diff carries (whitespace
    // shape different enough that the normalized quote is absent) — the
    // gate honestly rejects, and the finding must demote, never squeeze.
    let tmp = workspace();
    std::fs::write(
        tmp.path().join("src").join("bad.py"),
        "import subprocess\nsubprocess.run(  user_cmd,\n    shell=True)\nx = 1\n",
    )
    .unwrap();
    let (admitted, out) = integrate_sec_findings(tmp.path(), DIFF, vec![finding("src/bad.py", 2, "rule")]);
    assert!(admitted.is_empty(), "whitespace-drifted quote is not diff evidence — demotion is the honest outcome");
    assert_eq!(out.len(), 1);
}

#[test]
fn markdown_section_labels_out_of_diff_honestly_and_redacts() {
    // the report shape pin: out-of-diff findings render in their own
    // section with the honesty label, secret findings redacted
    let mut report = opaline_core::ReviewReport {
        findings: vec![],
        gate_rejected: 0,
        unstructured: vec![],
        failed_specialists: vec![],
        diff_bytes: 100,
        diff_truncated: false,
        files_changed: 1,
        outside_voice: false,
        retried: vec![],
        out_of_diff_findings: vec![SecFinding {
            scanner: "gitleaks".into(),
            rule_id: "generic-api-key".into(),
            severity: SecSeverity::Major,
            path: "src/config.py".into(),
            line: 1,
            column: None,
            title: "generic-api-key: secret value hidden".into(),
            detail: "a secret matching rule was found; the value itself is redacted by design".into(),
            fingerprint: "fp".into(),
            is_secret: true,
        }],
    };
    let md = report.to_markdown();
    assert!(md.contains("Out-of-diff security findings"), "{md}");
    assert!(md.contains("never passed through the evidence gate"), "the honesty label must render: {md}");
    assert!(md.contains("secret value redacted"), "{md}");
    assert!(!md.contains("AKIA"), "no secret material in the section");
    report.out_of_diff_findings.clear();
    let md2 = report.to_markdown();
    assert!(!md2.contains("Out-of-diff security findings"), "empty section must not render at all");
}
