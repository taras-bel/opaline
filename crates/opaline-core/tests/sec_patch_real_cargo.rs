use opaline_core::sec_ladder::{LadderConfig, RunnerKind, SecurityRepro, SystemExecutor};
use opaline_core::sec_patch::LadderTerminal;
use opaline_core::sec_patch_run::{drive_ladder, PatchTask, PatchWriter, ReAttacker};
use std::path::{Path, PathBuf};
use std::time::Duration;

struct RealPatchWriter {
    lib_path: PathBuf,
    calls: usize,
}

#[async_trait::async_trait]
impl PatchWriter for RealPatchWriter {
    async fn write_patch(&mut self, _round: usize, _last: Option<&str>) -> anyhow::Result<bool> {
        self.calls += 1;
        if self.calls > 1 {
            return Ok(false);
        }
        std::fs::write(
            &self.lib_path,
            r#"pub fn accepts_input(input: &str) -> bool {
    !input.contains("..")
}

#[cfg(test)]
mod tests {
    #[test]
    fn benign_input_still_works() {
        assert!(super::accepts_input("safe/input.txt"));
    }
}
"#,
        )?;
        Ok(true)
    }
}

struct CompleteReattack;

#[async_trait::async_trait]
impl ReAttacker for CompleteReattack {
    async fn reattack(&mut self, _diff: &str, _desc: &str) -> anyhow::Result<String> {
        Ok(r#"{"patch_complete": true, "bypass_found": null, "over_broad_or_fragile": false, "minimal": true, "variant_locations": []}"#.to_string())
    }
}

fn write_fixture(root: &Path) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "sec-fixture"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        r#"pub fn accepts_input(input: &str) -> bool {
    let _ = input;
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn benign_input_still_works() {
        assert!(super::accepts_input("safe/input.txt"));
    }
}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("tests/sec_repro.rs"),
        r#"#[test]
fn sec_repro() {
    assert!(!sec_fixture::accepts_input("../canary"), "path traversal input was accepted");
}
"#,
    )
    .unwrap();
}

#[tokio::test]
async fn real_cargo_processes_drive_fail_to_pass_to_static_only_success() {
    let tmp = tempfile::tempdir().unwrap();
    write_fixture(tmp.path());
    let security_file = tmp.path().join("tests/sec_repro.rs");
    let task = PatchTask {
        cfg: LadderConfig {
            repro: Some(SecurityRepro {
                target_test: "sec_repro".into(),
                security_test_file: security_file,
                test_command: vec!["cargo".into(), "test".into(), "sec_repro".into()],
            }),
            accept_no_failing_test: false,
            suite_command: vec!["cargo".into(), "test".into()],
            runner: RunnerKind::Cargo,
            poc: None,
            max_rounds: 2,
            cwd: tmp.path().to_path_buf(),
            timeout: Duration::from_secs(120),
            evidence_dir: Some(tmp.path().join("evidence")),
        },
        finding_description: "path traversal input is accepted without validation".into(),
        diff_capture: Box::new(|| "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@\n+    !input.contains(\"..\")\n".to_string()),
    };
    let exec = SystemExecutor;
    let mut writer = RealPatchWriter { lib_path: tmp.path().join("src/lib.rs"), calls: 0 };
    let mut attacker = CompleteReattack;
    let report = drive_ladder(&exec, &task, &mut writer, &mut attacker).await.unwrap();
    assert_eq!(report.terminal, LadderTerminal::RetestPassedStaticOnly, "{report:?}");
    assert_eq!(report.rounds.len(), 1, "{report:?}");
    assert!(report.preexisting_failures.is_empty(), "the red security test is proof, not pre-existing regression blame: {report:?}");
    assert!(report.evidence_dir.as_ref().unwrap().join("baseline-suite.log").exists());
    assert!(report.evidence_dir.as_ref().unwrap().join("round1-rung3-suite.log").exists());
}
