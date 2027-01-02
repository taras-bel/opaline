//! Container tools against the REAL docker engine — no mocks. The fixture
//! is the smallest honest workload: an alpine image that echoes a marker.
//! Everything the tests create is named uniquely per-run and force-removed
//! after — the user's machine runs a fleet of their own containers and
//! none of them is ever touched.

use opaline_tools::container::Container;
use opaline_tools::framework::{RiskClass, Tool, ToolContext};
use std::process::Command;

fn ctx(tmp: &tempfile::TempDir) -> ToolContext {
    ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    }
}

fn docker_available() -> bool {
    // Not just any engine: the fixtures are linux images, and a windows-
    // containers engine (what windows CI runners carry) answers docker
    // version happily and then cannot pull alpine — no matching manifest
    // for windows/amd64. Probe what the engine actually runs.
    let ok = Command::new("docker")
        .args(["info", "--format", "{{.OSType}}"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "linux")
        .unwrap_or(false);
    if !ok {
        eprintln!("linux-container engine unavailable — skipping container tests");
    }
    ok
}

/// Unique-per-run names so parallel or repeated runs never collide, and
/// the cleanup helper knows exactly what it owns.
struct Run {
    tag: String,
    name: String,
}

impl Run {
    fn new() -> Self {
        let pid = std::process::id();
        Run { tag: format!("opaline-test:{pid}"), name: format!("opaline-test-{pid}") }
    }
    /// Force-remove both the container and the image. Failures are
    /// ignored — cleanup must never mask the test's own verdict.
    fn cleanup(&self) {
        for args in [
            vec!["rm", "-f", &self.name],
            vec!["rmi", "-f", &self.tag],
        ] {
            let _ = Command::new("docker")
                .args(&args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

fn fixture_dockerfile(tmp: &tempfile::TempDir) {
    std::fs::write(
        tmp.path().join("Dockerfile"),
        "FROM alpine:latest\nRUN echo built > /built.txt\nCMD cat /built.txt\n",
    )
    .unwrap();
}

#[tokio::test]
async fn build_and_run_captures_real_output() {
    if !docker_available() {
        return;
    }
    let run = Run::new();
    let tmp = tempfile::tempdir().unwrap();
    fixture_dockerfile(&tmp);
    let mut ctx = ctx(&tmp);

    let build = Container
        .execute(serde_json::json!({"action": "build", "tag": run.tag, "path": "."}), &mut ctx)
        .await
        .unwrap();
    if build.is_error {
        run.cleanup();
        panic!("build failed: {}", build.content);
    }

    // Non-detached run with --rm: the container's stdout IS the proof the
    // image works — "built" was baked in at build time, not mounted.
    let out = Container
        .execute(
            serde_json::json!({"action": "run", "image": run.tag, "command": "cat /built.txt"}),
            &mut ctx,
        )
        .await;
    run.cleanup();
    let out = out.unwrap();
    assert!(!out.is_error, "run failed: {}", out.content);
    assert!(out.content.contains("built"), "container stdout must carry the baked-in marker: {}", out.content);
}

#[tokio::test]
async fn detached_service_lifecycle_exec_logs_stop() {
    if !docker_available() {
        return;
    }
    let run = Run::new();
    let tmp = tempfile::tempdir().unwrap();
    fixture_dockerfile(&tmp);
    let mut ctx = ctx(&tmp);

    let build = Container
        .execute(serde_json::json!({"action": "build", "tag": run.tag, "path": "."}), &mut ctx)
        .await
        .unwrap();
    assert!(!build.is_error, "build: {}", build.content);

    let start = Container
        .execute(
            serde_json::json!({
                "action": "run", "image": run.tag, "name": run.name,
                "detach": true, "command": "sleep 300"
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    if start.is_error {
        run.cleanup();
        panic!("detached run failed: {}", start.content);
    }

    // exec inside the live container: the marker file proves we are in
    // OUR container, and ps must list it by name.
    let exec = Container
        .execute(
            serde_json::json!({"action": "exec", "name": run.name, "command": "cat /built.txt"}),
            &mut ctx,
        )
        .await
        .unwrap();
    let ps = Container
        .execute(serde_json::json!({"action": "ps"}), &mut ctx)
        .await
        .unwrap();
    let stop = Container
        .execute(serde_json::json!({"action": "stop", "name": run.name}), &mut ctx)
        .await
        .unwrap();
    run.cleanup();

    assert!(!exec.is_error && exec.content.contains("built"), "exec: {}", exec.content);
    assert!(!ps.is_error && ps.content.contains(&run.name), "ps must list the running container: {}", ps.content);
    assert!(!stop.is_error, "stop: {}", stop.content);
}

#[tokio::test]
async fn workspace_mount_carries_files_into_container() {
    if !docker_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("marker.txt"), "workspace-content").unwrap();
    let mut ctx = ctx(&tmp);

    let out = Container
        .execute(
            serde_json::json!({
                "action": "run", "image": "alpine:latest",
                "mounts": [{"host": ".", "container": "/ws", "readonly": true}],
                "command": "cat /ws/marker.txt"
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "run with mount failed: {}", out.content);
    assert!(
        out.content.contains("workspace-content"),
        "the file written in the workspace must be readable inside the container: {}",
        out.content
    );
}

#[tokio::test]
async fn sensitive_mounts_are_refused_before_the_engine() {
    if !docker_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);

    // The docker socket first — the host-root escape. Nothing must reach
    // the engine: the refusal is structural, in the tool.
    for host in ["/var/run/docker.sock", "~/.ssh"] {
        let out = Container
            .execute(
                serde_json::json!({
                    "action": "run", "image": "alpine:latest",
                    "mounts": [{"host": host, "container": "/x"}],
                    "command": "true"
                }),
                &mut ctx,
            )
            .await
            .unwrap();
        assert!(out.is_error, "mount of {host} must be refused");
        assert!(out.content.contains("refused"), "the refusal explains itself: {}", out.content);
    }
}

#[test]
fn risk_classification_is_honest_per_action() {
    use serde_json::json;
    let c = Container;
    assert_eq!(c.risk(&json!({"action": "ps"})), RiskClass::Read);
    assert_eq!(c.risk(&json!({"action": "images"})), RiskClass::Read);
    assert_eq!(c.risk(&json!({"action": "logs", "name": "x"})), RiskClass::Read);
    assert_eq!(c.risk(&json!({"action": "build", "tag": "x"})), RiskClass::Write);
    assert_eq!(
        c.risk(&json!({"action": "run", "image": "x", "mounts": [{"host": ".", "container": "/ws"}]})),
        RiskClass::Write
    );
    // Outside-workspace mounts reach state the edit journal cannot roll
    // back — the permission engine must see them as what they are.
    assert_eq!(
        c.risk(&json!({"action": "run", "image": "x", "mounts": [{"host": "C:\\other", "container": "/x"}]})),
        RiskClass::Destructive
    );
    assert_eq!(c.risk(&json!({"action": "rm", "name": "x"})), RiskClass::Destructive);
}
