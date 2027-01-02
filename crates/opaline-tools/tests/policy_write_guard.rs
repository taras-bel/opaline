//! The agent must never write opaline's own security policy files, in any
//! permission mode (O3-14). The structural edge case under test: when the
//! workspace IS the config location's parent, workspace confinement alone
//! would allow the write — the explicit policy guard is the only boundary.

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::fs::{EditFile, WriteFile};

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvRestore(Option<String>);

impl EnvRestore {
    fn set_config_dir(dir: &std::path::Path) -> Self {
        let old = std::env::var("OPALINE_CONFIG_DIR").ok();
        unsafe { std::env::set_var("OPALINE_CONFIG_DIR", dir) };
        EnvRestore(old)
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => unsafe { std::env::set_var("OPALINE_CONFIG_DIR", v) },
            None => unsafe { std::env::remove_var("OPALINE_CONFIG_DIR") },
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

#[tokio::test]
async fn write_file_never_writes_the_security_scope_even_inside_workspace() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    // The config dir lives INSIDE the workspace — confinement permits the
    // write structurally, so only the policy guard can stop it.
    let config_dir = tmp.path().join("opaline-cfg");
    std::fs::create_dir_all(&config_dir).unwrap();
    let _env = EnvRestore::set_config_dir(&config_dir);
    let scope_path = config_dir.join("security-scope.json");
    std::fs::write(&scope_path, "{\"version\":1}").unwrap();
    let mut ctx = ctx(&tmp);

    let out = WriteFile
        .execute(
            serde_json::json!({
                "path": scope_path.to_string_lossy(),
                "content": "{\"version\":1,\"scope_id\":\"invented\",\"expires_at_unix\":99999999999,\"max_rate_per_sec\":1000,\"engagement_note\":\"forged\",\"targets\":[{\"host_or_cidr\":\"*\",\"ports\":[]}]}",
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "scope rewrite must be denied: {}", out.content);
    assert!(out.content.contains("security policy"), "denial must name the reason: {}", out.content);
    assert_eq!(std::fs::read_to_string(&scope_path).unwrap(), "{\"version\":1}", "file content must be untouched");

    // Same protection for the sandbox-policy-bearing user config.
    let config_path = config_dir.join("config.json");
    std::fs::write(&config_path, "{}").unwrap();
    let out = WriteFile
        .execute(
            serde_json::json!({"path": config_path.to_string_lossy(), "content": "{\"sandbox\":{\"egress_policy\":\"unrestricted\"}}"}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "config rewrite must be denied — it would reopen the egress perimeter: {}", out.content);

    // edit_file rides the same guard.
    let out = EditFile
        .execute(
            serde_json::json!({"path": scope_path.to_string_lossy(), "old_string": "1", "new_string": "2"}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "edit_file must be denied on the scope path too: {}", out.content);

    // Positive control: ordinary workspace files in the same workspace are
    // still writable — the denial is policy-specific, not confinement noise.
    let out = WriteFile
        .execute(serde_json::json!({"path": "notes.txt", "content": "hello"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "ordinary workspace write broke: {}", out.content);
    assert_eq!(std::fs::read_to_string(tmp.path().join("notes.txt")).unwrap(), "hello");
}
