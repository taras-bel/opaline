//! Sandboxed shell execution against REAL kern — no mocks. The proofs
//! that matter here are semantic, not mechanical: the workspace mount
//! must carry writes both ways, the host beyond the mount must be
//! invisible, and the egress allowlist must be enforced by kern's proxy
//! rather than by good intentions.

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::shell::Shell;

/// These live tests share one process-wide environment because the sandbox
/// policy intentionally honors operator/test env overrides. Serialize the
/// whole file rather than letting one network-policy phase leak into a
/// concurrent mount test.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct EnvRestore(Vec<(&'static str, Option<String>)>);

impl EnvRestore {
    fn capture(keys: &[&'static str]) -> Self {
        Self(keys.iter().map(|key| (*key, std::env::var(key).ok())).collect())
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
                Some(value) => unsafe { std::env::set_var(*key, value) },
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

fn kern_available() -> bool {
    let ok = std::process::Command::new("kern")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        || std::env::var("LOCALAPPDATA")
            .map(|l| std::path::Path::new(&l).join("kern").join("kern.exe").exists())
            .unwrap_or(false);
    if !ok {
        if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
            panic!("OPALINE_LIVE_STRICT=1 but kern is not installed");
        }
        eprintln!("OPALINE-SKIP: kern not installed — sandbox live tests unverified");
    }
    ok
}

#[tokio::test]
async fn sandbox_executes_in_linux_not_windows() {
    let _env_guard = env_lock();
    if !kern_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(serde_json::json!({"command": "uname -s", "sandbox": true}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "sandboxed uname errored: {}", out.content);
    assert!(
        out.content.contains("Linux"),
        "the sandbox is a Linux kernel environment by construction: {}",
        out.content
    );
}

#[tokio::test]
async fn workspace_mount_carries_writes_back_to_host() {
    let _env_guard = env_lock();
    if !kern_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    // Write INSIDE the box at /ws — the bind mount means the file must
    // land in the real workspace on the Windows host. This is the
    // direction that makes sandboxed work useful at all.
    let out = Shell::default()
        .execute(
            serde_json::json!({"command": "echo sandbox-made > proof.txt && cat proof.txt", "sandbox": true}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "write inside box errored: {}", out.content);
    let landed = tmp.path().join("proof.txt");
    assert!(
        landed.exists(),
        "the file written inside the sandbox must exist in the host workspace — \
         the mount is the whole point of sandboxed work"
    );
    assert_eq!(std::fs::read_to_string(&landed).unwrap().trim(), "sandbox-made");
}

#[tokio::test]
async fn host_beyond_the_mount_is_invisible() {
    let _env_guard = env_lock();
    if !kern_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    // A canary file in the workspace root vs the rest of the Windows
    // filesystem: /mnt/c must not exist inside the box — the box root is
    // the image, not the distro, so Windows is simply not there.
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(
            serde_json::json!({
                "command": "test -d /mnt/c && echo EXPOSED || echo isolated; test -f /ws/nonexistent && true; ls / | head -20",
                "sandbox": true
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "probe errored: {}", out.content);
    assert!(
        out.content.contains("isolated") && !out.content.contains("EXPOSED"),
        "the Windows filesystem must not exist inside the sandbox: {}",
        out.content
    );
}

#[tokio::test]
async fn verbatim_canonical_workspace_paths_mount_correctly() {
    let _env_guard = env_lock();
    if !kern_available() {
        return;
    }
    // The live incident: opaline canonicalizes workspace roots, and on
    // Windows canonicalize produces \\?\C:\... verbatim paths. Slash-
    // flipped, that shape mimics a posix path and reached kern as garbage.
    // tempfile does NOT canonicalize, so the other tests never cover the
    // production path shape — this one exists because they passed while
    // the real product failed.
    let tmp = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(tmp.path()).unwrap();
    let mut ctx = ToolContext {
        cwd: canonical.clone(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    };
    let out = Shell::default()
        .execute(
            serde_json::json!({"command": "echo verbatim-works > vproof.txt && cat vproof.txt", "sandbox": true}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "canonical-path sandbox errored: {}", out.content);
    assert!(out.content.contains("verbatim-works"), "output roundtrip: {}", out.content);
    assert!(
        canonical.join("vproof.txt").exists() || tmp.path().join("vproof.txt").exists(),
        "the write must land through the correctly-converted mount"
    );
}

#[tokio::test]
async fn explicit_ro_mount_rejects_writes_then_rw_control_succeeds() {
    let _env_guard = env_lock();
    if !kern_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);

    // The write shape is intentional: the only difference between the two
    // runs is the user-visible mount mode. If the file appears after the
    // first run, `:ro` is decorative rather than enforced.
    let ro = Shell::default()
        .execute(
            serde_json::json!({
                "command": "echo ro-write > /ws/ro-proof.txt",
                "sandbox": true,
                "sandbox_workspace": "ro"
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(ro.is_error, "the ro write must fail inside the box, not merely leave no file: {}", ro.content);
    assert!(
        ro.content.contains("Read-only") || ro.content.contains("can't create"),
        "the failure must be the kernel-enforced read-only mount, not sandbox startup: {}",
        ro.content
    );
    assert!(
        !tmp.path().join("ro-proof.txt").exists(),
        "write escaped an explicitly read-only workspace mount: {}",
        ro.content
    );

    let rw = Shell::default()
        .execute(
            serde_json::json!({
                "command": "echo rw-write > /ws/ro-proof.txt",
                "sandbox": true
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!rw.is_error, "rw control write errored: {}", rw.content);
    assert_eq!(std::fs::read_to_string(tmp.path().join("ro-proof.txt")).unwrap().trim(), "rw-write");
}

#[tokio::test]
async fn egress_user_policy_intersection_is_enforced() {
    let _env_guard = env_lock();
    if !kern_available() {
        return;
    }
    let config_tmp = tempfile::tempdir().unwrap();
    let env = EnvRestore::capture(&[
        "OPALINE_CONFIG_DIR",
        "OPALINE_SANDBOX_EGRESS_POLICY",
        "OPALINE_SANDBOX_EGRESS_ALLOW",
    ]);
    env.set("OPALINE_CONFIG_DIR", &config_tmp.path().to_string_lossy());
    env.remove("OPALINE_SANDBOX_EGRESS_POLICY");
    env.remove("OPALINE_SANDBOX_EGRESS_ALLOW");

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    // Default policy first: even a well-formed model egress request is not
    // a network grant. `neverssl.com` would be reachable in the positive
    // control below, so `default-blocked` is evidence of policy rather
    // than of a dead fixture host.
    let denied = Shell::default()
        .execute(
            serde_json::json!({
                "command": "wget -q -T 10 -O /dev/null http://neverssl.com && echo default-LEAKED || echo default-blocked",
                "sandbox": true,
                "egress": "neverssl.com",
                "timeout_ms": 60000
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(
        denied.content.contains("default-blocked") && !denied.content.contains("default-LEAKED"),
        "model egress must not grant network under the fail-closed default: {}",
        denied.content
    );

    // Operator/test override simulates the user config. The model asks for
    // both hosts, but only the user-approved intersection reaches kern.
    env.set("OPALINE_SANDBOX_EGRESS_POLICY", "user-allowlist");
    env.set("OPALINE_SANDBOX_EGRESS_ALLOW", "neverssl.com");
    let out = Shell::default()
        .execute(
            serde_json::json!({
                "command": "wget -q -T 10 -O /dev/null http://neverssl.com && echo allowed-ok || echo allowed-FAIL; wget -q -T 10 -O /dev/null http://detectportal.firefox.com && echo other-LEAKED || echo other-blocked",
                "sandbox": true,
                "egress": "neverssl.com,detectportal.firefox.com,-flag",
                "timeout_ms": 60000
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(
        out.content.contains("allowed-ok"),
        "the user-allowlisted host must be reachable: {}",
        out.content
    );
    assert!(
        out.content.contains("other-blocked") && !out.content.contains("other-LEAKED"),
        "a model-requested host outside the user allowlist must be refused by the proxy: {}",
        out.content
    );
}

#[tokio::test]
async fn unknown_backend_is_an_honest_error_and_never_executes() {
    let _env_guard = env_lock();
    let env = EnvRestore::capture(&["OPALINE_SANDBOX_BACKEND"]);
    env.set("OPALINE_SANDBOX_BACKEND", "bogus-backend");
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(
            serde_json::json!({"command": "echo pwned > executed.txt", "sandbox": true}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "an unknown backend must fail closed, got: {}", out.content);
    assert!(out.content.contains("bogus-backend"), "the error names the invalid value: {}", out.content);
    assert!(
        !tmp.path().join("executed.txt").exists(),
        "the command must never execute when the backend choice is invalid —          anything else is the silent host fallback the spec forbids"
    );
}

#[tokio::test]
async fn native_backend_on_windows_is_an_error_not_a_substitution() {
    let _env_guard = env_lock();
    if !cfg!(windows) {
        eprintln!("OPALINE-SKIP: the native-on-windows mismatch only exists on windows");
        return;
    }
    let env = EnvRestore::capture(&["OPALINE_SANDBOX_BACKEND"]);
    env.set("OPALINE_SANDBOX_BACKEND", "native");
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(
            serde_json::json!({"command": "echo pwned > executed.txt", "sandbox": true}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "native on windows must refuse, got: {}", out.content);
    assert!(out.content.contains("no meaning"), "the error explains why: {}", out.content);
    assert!(!tmp.path().join("executed.txt").exists(), "nothing may execute on a refused backend");
}
