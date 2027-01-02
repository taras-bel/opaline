//! O5-06 slice 4 — end-to-end pins of the `sec_scan` static tool: the
//! native lint against real workspace files, the external-scanner path
//! against a fake gitleaks binary in a TempDir (per the spec: stubs, not
//! real scanners), canary-secret redaction through the whole pipeline
//! including the evidence row, and user-baseline suppression semantics.

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::sec_scan_static::{write_baseline, SecScanStatic};
use opaline_tools::sec_static::fingerprint;

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvRestore(Vec<(&'static str, Option<String>)>);

impl EnvRestore {
    fn capture(keys: &[&'static str]) -> Self {
        Self(keys.iter().map(|k| (*k, std::env::var(k).ok())).collect())
    }
    fn set(&self, key: &'static str, value: &str) {
        unsafe { std::env::set_var(key, value) };
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, old) in &self.0 {
            match old {
                Some(v) => unsafe { std::env::set_var(*key, v) },
                None => unsafe { std::env::remove_var(*key) },
            }
        }
    }
}

fn ctx(tmp: &tempfile::TempDir) -> ToolContext {
    // evidence rows are FK-bound to sessions: the memory-store harness
    // must create the session honestly, exactly like production does
    let store = opaline_storage::Store::open_memory().unwrap();
    store
        .lock()
        .execute("INSERT INTO sessions (id, workspace, created_at, updated_at) VALUES ('sec-test', '/tmp/ws', 1, 1)", [])
        .unwrap();
    ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "sec-test".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(store),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    }
}

const CANARY: &str = "AKIAIOSFODNN7EXAMPLE";

/// SARIF with one secret finding at src/config.py:1. Written to wherever
/// `--report-path` says, exit 1 (gitleaks semantics: findings exist).
/// No percent signs or shell-hostile characters anywhere in the JSON —
/// both fixture languages can carry it verbatim in one echo line.
fn sarif_json() -> String {
    serde_json::json!({
        "version": "2.1.0",
        "runs": [{
            "tool": {"driver": {"name": "gitleaks", "rules": [
                {"id": "generic-api-key", "shortDescription": {"text": "Generic API Key"}}
            ]}},
            "results": [{
                "ruleId": "generic-api-key",
                "level": "warning",
                "message": {"text": "secret detected"},
                "locations": [{"physicalLocation": {
                    "artifactLocation": {"uri": "src/config.py"},
                    "region": {"startLine": 1, "startColumn": 5}
                }}]
            }]
        }]
    })
    .to_string()
}

fn write_fake_gitleaks(dir: &std::path::Path) -> std::path::PathBuf {
    let sarif = sarif_json();
    #[cfg(windows)]
    {
        let path = dir.join("fake-gitleaks.bat");
        let content = format!(
            "@echo off\r\nset REPORT=\r\n:loop\r\nif \"%~1\"==\"\" goto write\r\nif \"%~1\"==\"--report-path\" set REPORT=%~2\r\nshift\r\ngoto loop\r\n:write\r\necho {sarif}> \"%REPORT%\"\r\nexit /b 1\r\n"
        );
        std::fs::write(&path, content).unwrap();
        path
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("fake-gitleaks");
        let content = format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"--report-path\" ]; then REPORT=\"$2\"; fi\n  shift\ndone\necho '{sarif}' > \"$REPORT\"\nexit 1\n"
        );
        std::fs::write(&path, &content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

fn plant_workspace(tmp: &tempfile::TempDir) {
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("config.py"), format!("API_KEY = \"{CANARY}\"\n")).unwrap();
    std::fs::write(src.join("runner.py"), "import subprocess\nsubprocess.run(user_cmd, shell=True)\n").unwrap();
}

#[tokio::test]
async fn native_only_scan_finds_plant_and_stores_evidence() {
    let tmp = tempfile::TempDir::new().unwrap();
    plant_workspace(&tmp);
    let mut ctx = ctx(&tmp);
    let out = SecScanStatic
        .execute(serde_json::json!({"scanners": ["native"]}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("opaline-py-subprocess-shell-true"), "{}", out.content);
    assert!(out.content.contains("src/runner.py"), "{}", out.content);
    let ev = out.evidence.expect("full report must land in evidence");
    let body = ctx.evidence.fetch(ev.id, 0, usize::MAX).unwrap().expect("evidence row readable");
    assert!(body.contains("opaline-py-subprocess-shell-true"));
    assert!(body.contains("scanner_statuses"), "status lines are part of the honesty contract");
    assert!(body.contains("\"native\""));
}

#[tokio::test]
async fn fake_gitleaks_end_to_end_and_canary_never_leaks() {
    let _guard = ENV_LOCK.lock().unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    plant_workspace(&tmp);
    let bin_dir = tempfile::TempDir::new().unwrap();
    let fake = write_fake_gitleaks(bin_dir.path());
    let env = EnvRestore::capture(&["OPALINE_GITLEAKS"]);
    env.set("OPALINE_GITLEAKS", &fake.to_string_lossy());

    let mut ctx = ctx(&tmp);
    let out = SecScanStatic
        .execute(serde_json::json!({"scanners": ["gitleaks"]}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("generic-api-key"), "finding must reach the summary: {}", out.content);
    assert!(out.content.contains("src/config.py"), "{}", out.content);
    assert!(out.content.contains("secret value redacted"), "{}", out.content);
    // The canary is the pin's whole point: the workspace file contains it,
    // the scanner reported the line — and still no surface may carry it.
    assert!(!out.content.contains(CANARY), "canary leaked into content: {}", out.content);
    let ev = out.evidence.expect("evidence must exist");
    let body = ctx.evidence.fetch(ev.id, 0, usize::MAX).unwrap().expect("readable");
    assert!(!body.contains(CANARY), "canary leaked into the evidence row");
    assert!(body.contains("generic-api-key"));
}

#[tokio::test]
async fn gitleaks_warning_level_secret_is_at_least_major() {
    // the severity allowlist pin end-to-end: gitleaks says "warning"
    // (normally Major) — but even a hypothetical lower level on a secret
    // finding must floor at Major. Here warning maps Major either way;
    // the category floor is unit-pinned in sec_static.
    let _guard = ENV_LOCK.lock().unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    plant_workspace(&tmp);
    let bin_dir = tempfile::TempDir::new().unwrap();
    let fake = write_fake_gitleaks(bin_dir.path());
    let env = EnvRestore::capture(&["OPALINE_GITLEAKS"]);
    env.set("OPALINE_GITLEAKS", &fake.to_string_lossy());
    let mut ctx = ctx(&tmp);
    let out = SecScanStatic
        .execute(serde_json::json!({"scanners": ["gitleaks"]}), &mut ctx)
        .await
        .unwrap();
    assert!(out.content.contains("[major]"), "secret findings floor at major: {}", out.content);
}

#[tokio::test]
async fn user_baseline_suppresses_and_reports_honestly() {
    let _guard = ENV_LOCK.lock().unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    plant_workspace(&tmp);
    // Baseline the exact finding the fake scanner will produce: the
    // fingerprint recipe is spec-fixed (rule, path, line, secret-free
    // normalized code line) — compute it through the same public function.
    // secret-class findings fingerprint POSITIONALLY by design — the
    // snippet can quote the secret itself, so the spec's recipe for them
    // is (rule, path, line) with no code input at all
    let fp = fingerprint("generic-api-key", "src/config.py", 1, None);
    write_baseline(tmp.path(), &[fp]).unwrap();

    let bin_dir = tempfile::TempDir::new().unwrap();
    let fake = write_fake_gitleaks(bin_dir.path());
    let env = EnvRestore::capture(&["OPALINE_GITLEAKS"]);
    env.set("OPALINE_GITLEAKS", &fake.to_string_lossy());
    let mut ctx = ctx(&tmp);
    let out = SecScanStatic
        .execute(serde_json::json!({"scanners": ["gitleaks"]}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.content.contains("generic-api-key]"), "baselined finding still shown: {}", out.content);
    assert!(out.content.contains("suppressed by user baseline"), "suppression must be visible, not silent: {}", out.content);
}

#[tokio::test]
async fn narrowing_limits_native_lint_to_requested_paths() {
    let tmp = tempfile::TempDir::new().unwrap();
    plant_workspace(&tmp);
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("also_bad.py"), "import subprocess\nsubprocess.run(x, shell=True)\n").unwrap();
    let mut ctx = ctx(&tmp);
    let out = SecScanStatic
        .execute(serde_json::json!({"scanners": ["native"], "paths": ["src"]}), &mut ctx)
        .await
        .unwrap();
    assert!(out.content.contains("src/runner.py"), "{}", out.content);
    assert!(!out.content.contains("also_bad"), "narrowed scan leaked outside findings: {}", out.content);
}

#[tokio::test]
async fn unavailable_scanners_report_status_not_silence() {
    let _guard = ENV_LOCK.lock().unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    plant_workspace(&tmp);
    // Point every override at a nonexistent path and rely on CI machines
    // not having these scanners installed — but if one IS present, the
    // scan simply reports scanned instead; either way the contract is
    // that a status line EXISTS for each requested scanner.
    let env = EnvRestore::capture(&["OPALINE_GITLEAKS", "OPALINE_OSV_SCANNER", "OPALINE_TRIVY"]);
    let missing = tmp.path().join("definitely-not-a-scanner");
    env.set("OPALINE_GITLEAKS", &missing.to_string_lossy());
    env.set("OPALINE_OSV_SCANNER", &missing.to_string_lossy());
    env.set("OPALINE_TRIVY", &missing.to_string_lossy());
    let mut ctx = ctx(&tmp);
    let out = SecScanStatic
        .execute(serde_json::json!({"scanners": ["native", "gitleaks", "osv-scanner", "trivy"]}), &mut ctx)
        .await
        .unwrap();
    for scanner in ["gitleaks", "osv-scanner", "trivy"] {
        assert!(
            out.content.contains(&format!("{scanner}:")),
            "no status line for {scanner} — silence is the forbidden shape: {}",
            out.content
        );
    }
}
