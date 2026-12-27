//! End-to-end binding of the security scope into shell execution (O3-14):
//! rejection paths run offline; the positive enforcement path drives real
//! kern with a scoped host, because a proxy intersection proven by mocks
//! proves nothing.

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::shell::Shell;

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvRestore(Vec<(&'static str, Option<String>)>);

impl EnvRestore {
    fn capture(keys: &[&'static str]) -> Self {
        Self(keys.iter().map(|k| (*k, std::env::var(k).ok())).collect())
    }
    fn set(&self, key: &'static str, value: &str) {
        unsafe { std::env::set_var(key, value) };
    }
    fn remove(&self, key: &'static str) {
        unsafe { std::env::remove_var(key) };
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
    ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
    }
}

fn write_scope(dir: &std::path::Path, targets: serde_json::Value) {
    let scope = serde_json::json!({
        "version": 1,
        "scope_id": "lab-1",
        "engagement_note": "test fixture engagement",
        "expires_at_unix": 4_000_000_000u64,
        "targets": targets,
        "max_rate_per_sec": 10
    });
    std::fs::write(dir.join("security-scope.json"), scope.to_string()).unwrap();
}

#[tokio::test]
async fn missing_scope_refuses_before_execution() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let config_tmp = tempfile::tempdir().unwrap();
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(
            serde_json::json!({"command": "echo hi", "sandbox": true, "scope_id": "lab-1"}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "a missing scope file must refuse the call: {}", out.content);
    assert!(out.content.contains("security scope unavailable"), "honest reason: {}", out.content);
    assert!(!tmp.path().join("hi").exists(), "nothing ran");
}

#[tokio::test]
async fn scope_id_on_host_execution_is_rejected() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let config_tmp = tempfile::tempdir().unwrap();
    write_scope(config_tmp.path(), serde_json::json!([{"host_or_cidr": "neverssl.com", "ports": []}]));
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    // No sandbox flag: active checks never run on the host, even with a
    // perfectly valid scope file behind them.
    let out = Shell::default()
        .execute(serde_json::json!({"command": "echo hi > hostwrote.txt", "scope_id": "lab-1"}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "host-side scope usage must be rejected: {}", out.content);
    assert!(out.content.contains("scope_id requires sandbox=true"), "honest reason: {}", out.content);
    assert!(!tmp.path().join("hostwrote.txt").exists(), "the host command ran despite the scope argument error");
}

#[tokio::test]
async fn live_scope_intersection_is_enforced_by_kern() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let kern_ok = std::process::Command::new("kern")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        || std::env::var("LOCALAPPDATA")
            .map(|l| std::path::Path::new(&l).join("kern").join("kern.exe").exists())
            .unwrap_or(false);
    if !kern_ok {
        if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
            panic!("OPALINE_LIVE_STRICT=1 but kern is not installed");
        }
        eprintln!("OPALINE-SKIP: kern not installed — scope live test unverified");
        return;
    }

    let config_tmp = tempfile::tempdir().unwrap();
    // Scope covers neverssl.com only; the user sandbox policy is
    // unrestricted so the engagement file alone decides the perimeter.
    write_scope(config_tmp.path(), serde_json::json!([{"host_or_cidr": "neverssl.com", "ports": []}]));
    std::fs::write(
        config_tmp.path().join("config.json"),
        serde_json::json!({"sandbox": {"egress_policy": "unrestricted", "egress_allow": []}}).to_string(),
    )
    .unwrap();
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(
            serde_json::json!({
                "command": "wget -q -T 10 -O /dev/null http://neverssl.com && echo scoped-ok || echo scoped-FAIL; wget -q -T 10 -O /dev/null http://detectportal.firefox.com && echo outside-LEAKED || echo outside-blocked",
                "sandbox": true,
                "scope_id": "lab-1",
                "timeout_ms": 60000
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(
        out.content.contains("scoped-ok"),
        "the scoped host must be reachable through the engagement: {}",
        out.content
    );
    assert!(
        out.content.contains("outside-blocked") && !out.content.contains("outside-LEAKED"),
        "a host outside the engagement must be refused by the real proxy: {}",
        out.content
    );
}
