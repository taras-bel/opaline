//! Live OS smoke for the native sandbox backends (O3-15). These tests
//! exercise the REAL kernel enforcement — they exist precisely because
//! unit-tested argv shapes prove nothing about what the kernel does with
//! them. On Windows the file compiles to nothing: there is no native
//! backend there by design. On Linux/macOS each test either runs against
//! the real backend or prints OPALINE-SKIP with the exact missing piece —
//! a fast green run with skips is a compile check, not a verification.
//!
//! Verification honesty: these tests run real commands through the real
//! `shell` tool wiring, backend forced to `native`. Everything network-
//! related stays offline or loopback-only; no test ever needs the open
//! internet.

#![cfg(any(target_os = "linux", target_os = "macos"))]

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

fn backend_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        let ok = std::process::Command::new("bwrap")
            .args(["--ro-bind", "/", "/", "--unshare-pid", "--unshare-net", "--die-with-parent", "true"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
                panic!("OPALINE_LIVE_STRICT=1 but bubblewrap is missing or lacks user namespace support");
            }
            eprintln!("OPALINE-SKIP: bwrap missing or unusable — apt install bubblewrap");
        }
        return ok;
    }
    #[cfg(target_os = "macos")]
    {
        let ok = std::path::Path::new("/usr/bin/sandbox-exec").exists();
        if !ok {
            if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
                panic!("OPALINE_LIVE_STRICT=1 but /usr/bin/sandbox-exec is missing");
            }
            eprintln!("OPALINE-SKIP: sandbox-exec missing");
        }
        return ok;
    }
}

fn force_native() -> EnvRestore {
    let env = EnvRestore::capture(&["OPALINE_SANDBOX_BACKEND"]);
    env.set("OPALINE_SANDBOX_BACKEND", "native");
    env
}

#[tokio::test]
async fn sandboxed_echo_hello_works() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !backend_available() {
        return;
    }
    let _env = force_native();
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(serde_json::json!({"command": "echo hello-native", "sandbox": true}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "sandboxed echo errored: {}", out.content);
    assert!(out.content.contains("hello-native"), "the command really ran inside: {}", out.content);
}

#[tokio::test]
async fn rw_workspace_write_lands_and_ro_workspace_refuses() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !backend_available() {
        return;
    }
    let _env = force_native();
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);

    // The write must land in the real workspace through the bind. The
    // rw shape is explicit: write-classified commands default to rw, but
    // pinning the argument makes the test independent of the classifier.
    let rw = Shell::default()
        .execute(
            serde_json::json!({
                "command": "echo native-write > rw-proof.txt && cat rw-proof.txt",
                "sandbox": true,
                "sandbox_workspace": "rw"
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!rw.is_error, "rw write errored: {}", rw.content);
    assert!(
        std::fs::read_to_string(tmp.path().join("rw-proof.txt")).map(|s| s.trim() == "native-write").unwrap_or(false),
        "the write must land in the real workspace — the mount is the point"
    );

    // Read-only posture, FORCED: the command itself is write-classified
    // (which would default to rw), so the kernel boundary is what the
    // test actually measures — our argv grants nothing, the mount mode
    // must come from the OS mechanism.
    let ro = Shell::default()
        .execute(
            serde_json::json!({
                "command": "echo x > ro-proof.txt 2>/dev/null && echo ro-LEAKED || echo ro-refused",
                "sandbox": true,
                "sandbox_workspace": "ro"
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(
        ro.content.contains("ro-refused") && !ro.content.contains("ro-LEAKED"),
        "the kernel must refuse writes in the ro posture: {}",
        ro.content
    );
    assert!(!tmp.path().join("ro-proof.txt").exists(), "no file may appear through the ro mount");
}

#[tokio::test]
async fn offline_mode_has_no_network_at_all() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !backend_available() {
        return;
    }
    let _env = force_native();
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    // Deny-by-default policy: no egress request of the model is a grant.
    // Native mode mirrors the host filesystem, so the probe uses the
    // host's own wget — no image involved. It must fail FAST: no network
    // namespace means no DNS, no route, nothing. A hang here would be
    // worse than a refusal.
    let out = Shell::default()
        .execute(
            serde_json::json!({
                "command": "(command -v wget >/dev/null && wget -q -T 5 -O /dev/null http://neverssl.com && echo net-LEAKED || echo net-blocked) || echo no-wget-blocked-inconclusive",
                "sandbox": true,
                "timeout_ms": 30000
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(
        !out.content.contains("net-LEAKED"),
        "offline mode leaked network access: {}",
        out.content
    );
    // Honest accounting: minimal images may lack wget — then the leak
    // probe itself is absent and the test proves nothing about network.
    if out.content.contains("no-wget-blocked-inconclusive") {
        eprintln!("OPALINE-SKIP: host has no wget — offline leak probe inconclusive");
    }
}

#[tokio::test]
async fn secret_roots_are_not_readable_inside() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !backend_available() {
        return;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let ssh = std::path::Path::new(&home).join(".ssh");
    if !ssh.exists() {
        eprintln!("OPALINE-SKIP: no ~/.ssh on this machine — the masking assertion has nothing to hide");
        return;
    }
    // Plant a canary INSIDE the real ~/.ssh — the mask must hide even a
    // file that definitely exists. Removed after the probe either way.
    let canary = ssh.join("opaline-canary.txt");
    std::fs::write(&canary, "canary-content").unwrap();
    let _env = force_native();
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(
            serde_json::json!({
                "command": "cat ~/.ssh/opaline-canary.txt 2>/dev/null && echo ssh-LEAKED || echo ssh-closed",
                "sandbox": true
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    let _ = std::fs::remove_file(&canary);
    assert!(
        out.content.contains("ssh-closed") && !out.content.contains("canary-content"),
        "~/.ssh must be invisible inside the sandbox: {}",
        out.content
    );
}

/// O3-16 spec socket test, live: a masked credential inside the sandbox
/// is the sentinel and NOTHING else — a child process dumping its whole
/// environment must not contain the real secret value anywhere. This is
/// the test that separates physical absence from policy promises.
#[tokio::test]
async fn masked_child_env_contains_sentinel_never_the_real_secret() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !backend_available() {
        return;
    }
    let _env = force_native();
    let keys = EnvRestore::capture(&[
        "OPALINE_CONFIG_DIR",
        "OPALINE_SMOKE_CRED",
        "OPALINE_SANDBOX_EGRESS_POLICY",
        "OPALINE_SANDBOX_EGRESS_ALLOW",
    ]);
    let config_tmp = tempfile::tempdir().unwrap();
    // The credential grant: mask mode, one inject host. The egress
    // allowlist must be non-empty for a substitution path to exist at
    // all — masking otherwise degrades to absent by design.
    std::fs::write(
        config_tmp.path().join("config.json"),
        r#"{
  "sandbox": { "egress_policy": "user-allowlist", "egress_allow": ["api.example.com"] },
  "security": {
    "credentials": {
      "OPALINE_SMOKE_CRED": { "mode": "mask", "inject_hosts": ["api.example.com"] }
    }
  }
}"#,
    )
    .unwrap();
    keys.set("OPALINE_CONFIG_DIR", config_tmp.path().to_str().unwrap());
    keys.set("OPALINE_SMOKE_CRED", "sk-test-REAL-987654321");
    keys.set("OPALINE_SANDBOX_EGRESS_POLICY", "user-allowlist");
    keys.set("OPALINE_SANDBOX_EGRESS_ALLOW", "api.example.com");
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = Shell::default()
        .execute(serde_json::json!({"command": "env", "sandbox": true}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "env dump errored: {}", out.content);
    assert!(
        !out.content.contains("sk-test-REAL-987654321"),
        "the real secret is physically absent from the sandboxed process env: {}",
        out.content
    );
    // Positive control: the masked variable IS present, as a sentinel —
    // proving the masking path ran rather than the credential simply
    // being scrubbed away like everything else.
    assert!(
        out.content.contains("OPALINE_SMOKE_CRED=opaline_fake_"),
        "the sentinel stands in for the real value: {}",
        out.content
    );
}
