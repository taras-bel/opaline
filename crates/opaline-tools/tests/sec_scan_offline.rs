//! Offline refusal paths of the security_scan tool (O3-14 slice E). Every
//! refusal here happens before any launch decision, so no kern and no
//! nuclei binary are needed — the tests prove the gate ordering itself.

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::sec_scan::{scan_tool_available, SecurityScan};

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
    ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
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

fn fake_installation(config_dir: &std::path::Path) {
    let dir = config_dir.join("nuclei");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nuclei"), b"fake-linux-binary").unwrap();
    std::fs::create_dir_all(dir.join("templates")).unwrap();
}

#[tokio::test]
async fn scan_refuses_without_scope() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let config_tmp = tempfile::tempdir().unwrap();
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = SecurityScan
        .execute(serde_json::json!({"scope_id": "lab-1"}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "a missing scope file must refuse the scan: {}", out.content);
    assert!(out.content.contains("no active scope"), "honest reason: {}", out.content);
}

#[tokio::test]
async fn scan_refuses_out_of_scope_narrowing_without_needing_kern() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let config_tmp = tempfile::tempdir().unwrap();
    write_scope(config_tmp.path(), serde_json::json!([{"host_or_cidr": "lab.example.com", "ports": []}]));
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    // The narrowing is pure validation: the refusal must fire even on a
    // machine with neither kern nor nuclei, and must name the boundary.
    let out = SecurityScan
        .execute(serde_json::json!({"scope_id": "lab-1", "targets": ["evil.example.com"]}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "out-of-scope narrowing must refuse: {}", out.content);
    assert!(out.content.contains("outside engagement"), "the refusal names the boundary: {}", out.content);

    // Subdomain of a scoped host is inside — narrowing validation passes,
    // and the refusal that follows is about the missing installation,
    // which proves ordering: pure validation first, environment second.
    let out = SecurityScan
        .execute(serde_json::json!({"scope_id": "lab-1", "targets": ["www.lab.example.com"]}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "no installation on this fixture: {}", out.content);
    assert!(
        out.content.contains("installation incomplete"),
        "in-scope narrowing must pass validation and fail on environment instead: {}",
        out.content
    );
}

#[tokio::test]
async fn scan_reports_missing_installation_honestly() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let config_tmp = tempfile::tempdir().unwrap();
    write_scope(config_tmp.path(), serde_json::json!([{"host_or_cidr": "lab.example.com", "ports": []}]));
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = SecurityScan.execute(serde_json::json!({"scope_id": "lab-1"}), &mut ctx).await.unwrap();
    assert!(out.is_error);
    assert!(out.content.contains("linux nuclei binary not found"), "names exactly what is missing: {}", out.content);
    assert!(out.content.contains("templates"), "names the templates too: {}", out.content);
}

#[tokio::test]
async fn scan_refuses_wildcard_scope() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let config_tmp = tempfile::tempdir().unwrap();
    write_scope(config_tmp.path(), serde_json::json!([{"host_or_cidr": "*", "ports": []}]));
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = SecurityScan.execute(serde_json::json!({"scope_id": "lab-1"}), &mut ctx).await.unwrap();
    assert!(out.is_error, "a wildcard engagement is not scannable: {}", out.content);
    assert!(out.content.contains("wildcard"), "honest reason: {}", out.content);
}

#[test]
fn registration_gate_follows_the_installation() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let config_tmp = tempfile::tempdir().unwrap();
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());
    assert!(!scan_tool_available(), "empty config dir — the tool stays invisible");

    fake_installation(config_tmp.path());
    assert!(scan_tool_available(), "explicit preload makes the tool appear");

    // The registration itself: the tool must be in the default catalog now.
    let tools = opaline_tools::default_tools();
    let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    assert!(names.contains(&"security_scan"), "registered when installation present: {names:?}");
}

#[test]
fn registration_gate_absent_by_default() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let config_tmp = tempfile::tempdir().unwrap();
    let env = EnvRestore::capture(&["OPALINE_CONFIG_DIR"]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());
    let tools = opaline_tools::default_tools();
    let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    assert!(!names.contains(&"security_scan"), "off by default — absent without the explicit preload");
}

/// Optional live verification (O3-14 spec: never a green verification by
/// absence). Runs only when the operator explicitly opts in with
/// OPALINE_LIVE_NUCLEI_TARGET — a host THEY are authorized to scan — plus
/// a real nuclei installation and kern. Anything less prints OPALINE-SKIP;
/// OPALINE_LIVE_STRICT=1 converts a missing environment into a panic.
#[tokio::test]
async fn live_scan_against_operator_authorized_target() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let strict = std::env::var("OPALINE_LIVE_STRICT").as_deref() == Ok("1");
    let kern_probe = std::process::Command::new(if cfg!(windows) { "where" } else { "which" })
        .arg("kern")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
        || std::env::var("LOCALAPPDATA")
            .map(|l| std::path::Path::new(&l).join("kern").join("kern.exe").exists())
            .unwrap_or(false);
    let ready = scan_tool_available() && kern_probe;
    let target = std::env::var("OPALINE_LIVE_NUCLEI_TARGET").ok();
    let skip_reason = match (&target, ready) {
        (Some(_), true) => None,
        (None, _) => Some("OPALINE_LIVE_NUCLEI_TARGET unset — no operator-authorized scan target declared"),
        (Some(_), false) => Some("nuclei installation or kern missing"),
    };
    let Some(target) = target.filter(|_| skip_reason.is_none()) else {
        let reason = skip_reason.unwrap_or("unknown");
        if strict {
            panic!("OPALINE_LIVE_STRICT=1 and the live scan environment is missing: {reason}");
        }
        eprintln!("OPALINE-SKIP: live nuclei scan not verified — {reason}");
        return;
    };

    // The operator's target becomes a one-host engagement fixture; the
    // scan must complete inside kern and land structured evidence.
    let config_tmp = tempfile::tempdir().unwrap();
    // NOTE: the real installation lives in the default config dir, so this
    // fixture does NOT override OPALINE_CONFIG_DIR — the scope file is
    // written into a temp copy of the real config location instead. When
    // the operator opts into this test they accept a temporary
    // security-scope.json in their real ~/.opaline for the duration.
    let scope_path = opaline_tools::security_scope::security_scope_path();
    let backup = std::fs::read_to_string(&scope_path).ok();
    let scope = serde_json::json!({
        "version": 1,
        "scope_id": "live-scan",
        "engagement_note": "operator-authorized live verification",
        "expires_at_unix": 4_000_000_000u64,
        "targets": [{"host_or_cidr": target, "ports": []}],
        "max_rate_per_sec": 5
    });
    if let Some(parent) = scope_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&scope_path, scope.to_string()).unwrap();
    let restore = scope_restore(scope_path.clone(), backup);

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = SecurityScan
        .execute(serde_json::json!({"scope_id": "live-scan", "timeout_secs": 300}), &mut ctx)
        .await
        .unwrap();
    drop(restore);
    assert!(
        !out.is_error,
        "live scan against the operator-authorized target failed: {}",
        out.content
    );
    assert!(out.content.contains("security scan complete"), "honest summary shape: {}", out.content);
    let evidence = tmp.path().join(".opaline").join("sec-scan");
    assert!(evidence.exists(), "scan evidence landed nowhere: {}", out.content);
}

struct ScopeRestore {
    path: std::path::PathBuf,
    backup: Option<String>,
}

impl Drop for ScopeRestore {
    fn drop(&mut self) {
        match &self.backup {
            Some(content) => {
                let _ = std::fs::write(&self.path, content);
            }
            None => {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

fn scope_restore(path: std::path::PathBuf, backup: Option<String>) -> ScopeRestore {
    ScopeRestore { path, backup }
}
