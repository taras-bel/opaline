//! Sandboxed shell execution against REAL kern — no mocks. The proofs
//! that matter here are semantic, not mechanical: the workspace mount
//! must carry writes both ways, the host beyond the mount must be
//! invisible, and the egress allowlist must be enforced by kern's proxy
//! rather than by good intentions.

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::shell::Shell;

fn ctx(tmp: &tempfile::TempDir) -> ToolContext {
    ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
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
        eprintln!("kern not installed — skipping sandbox tests");
    }
    ok
}

#[tokio::test]
async fn sandbox_executes_in_linux_not_windows() {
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
async fn egress_allowlist_is_enforced() {
    if !kern_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    // wget is busybox-built into alpine. The allowlist names neverssl.com
    // only: a fetch there passes the proxy, anything else is refused —
    // the refusal is kern's proxy, so this test proves enforcement rather
    // than configuration. neverssl.com is the fixture host on purpose:
    // plain HTTP, always 200, no CDN mood — example.com started 403ing
    // proxied plain-wget clients and sank this test while the product
    // code was innocent.
    let out = Shell::default()
        .execute(
            serde_json::json!({
                "command": "wget -q -T 10 -O /dev/null http://neverssl.com && echo allowed-ok || echo allowed-FAIL; wget -q -T 10 -O /dev/null http://detectportal.firefox.com && echo other-LEAKED || echo other-blocked",
                "sandbox": true,
                "egress": "neverssl.com",
                "timeout_ms": 60000
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(
        out.content.contains("allowed-ok"),
        "the allowlisted host must be reachable: {}",
        out.content
    );
    assert!(
        out.content.contains("other-blocked") && !out.content.contains("other-LEAKED"),
        "a host outside the allowlist must be refused by the proxy: {}",
        out.content
    );
}
