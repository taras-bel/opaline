//! `opaline subscriptions` against fixture environments — the detection
//! report end to end. PATH and LOCALAPPDATA are overridden in the child so
//! the scan surface is exactly the fixture: real files, real detection,
//! no mocks. The harness binaries are empty files because detection is a
//! presence probe — nothing ever executes them.

use std::path::Path;
use std::process::Command;

fn opaline_env(args: &[&str], env: &[(String, String)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_opaline"));
    cmd.args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("opaline binary runs")
}

/// An environment where nothing can be detected: PATH is one empty
/// directory, LOCALAPPDATA is another (so a real zcode install on the
/// host cannot leak into the fixture).
fn empty_env(tmp: &Path) -> Vec<(String, String)> {
    let path_dir = tmp.join("path");
    let local_dir = tmp.join("localappdata");
    std::fs::create_dir_all(&path_dir).unwrap();
    std::fs::create_dir_all(&local_dir).unwrap();
    vec![
        ("PATH".into(), path_dir.to_string_lossy().to_string()),
        ("LOCALAPPDATA".into(), local_dir.to_string_lossy().to_string()),
    ]
}

#[test]
fn empty_report_is_useful_not_blank() {
    let tmp = tempfile::tempdir().unwrap();
    let env = empty_env(tmp.path());
    let out = opaline_env(&["subscriptions"], &env);
    assert!(out.status.success(), "empty detection is a report, not an error: {}", String::from_utf8_lossy(&out.stderr));

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("no harnesses detected") || stdout.contains("no subscription harnesses"),
        "the emptiness is stated plainly: {stdout}");
    // Review Focus #5: the report names what was looked for — the PATH
    // scan and the fixed install locations — so "empty" reads as a fact
    // about the machine, not as a broken command.
    assert!(stdout.contains("PATH"), "names the PATH scan: {stdout}");
    assert!(stdout.contains("fixed install"), "names the fixed-location probes: {stdout}");
}

#[test]
fn fixture_harness_reports_surfaces_catalog_and_no_preset_action() {
    let tmp = tempfile::tempdir().unwrap();
    let env = empty_env(tmp.path());
    // The bare name probes on every platform — the empty extension is in
    // the probe list everywhere. qwen carries a static catalog, which
    // makes it the informative fixture.
    std::fs::write(tmp.path().join("path").join("qwen"), b"").unwrap();

    let out = opaline_env(&["subscriptions"], &env);
    assert!(out.status.success(), "report runs: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("qwen"), "the fixture harness appears: {stdout}");
    assert!(stdout.contains("mentor"), "the mentor surface is reported: {stdout}");
    assert!(stdout.contains("qwen3-coder-plus"), "the catalog rides the report: {stdout}");
    assert!(!stdout.contains("opaline providers add"), "no preset mapping — no next-action line: {stdout}");
}

/// zcode is never on PATH — its detection probes the fixed install
/// location under LOCALAPPDATA. The fixture builds that shape: the
/// electron binary plus the bundled cli script are the two files
/// detection checks.
#[cfg(windows)]
#[test]
fn zcode_fixture_yields_the_zai_next_action() {
    let tmp = tempfile::tempdir().unwrap();
    let env = empty_env(tmp.path());
    let zcode_root = tmp.path().join("localappdata").join("Programs").join("ZCode");
    std::fs::create_dir_all(zcode_root.join("resources").join("glm")).unwrap();
    std::fs::write(zcode_root.join("ZCode.exe"), b"").unwrap();
    std::fs::write(zcode_root.join("resources").join("glm").join("zcode.cjs"), b"").unwrap();

    let out = opaline_env(&["subscriptions"], &env);
    assert!(out.status.success(), "report runs: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("zcode"), "the fixed-location harness appears: {stdout}");
    // The whole point of the mapping: owning a zcode install implies a
    // GLM plan, and the report must end in the one command that turns it
    // into a configured provider.
    assert!(stdout.contains("opaline providers add zai"), "the zai preset action is the next step: {stdout}");
}
