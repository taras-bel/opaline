//! End-to-end env-scrub regression (O3-16): a child command that dumps its
//! environment must find no credential material in it, even though the
//! parent process (opaline) legitimately holds the key. The test fails on
//! pre-scrub code by construction — the inherited env used to carry
//! everything through.

use opaline_tools::framework::Tool;
use serde_json::json;

fn ctx(tmp: &tempfile::TempDir) -> opaline_tools::ToolContext {
    let store = opaline_storage::Store::open_memory().unwrap();
    store.lock().execute(
        "INSERT INTO sessions (id, workspace, model, permission_mode, created_at, updated_at) VALUES ('s', 'w', 'm', 'ask', 0, 0)",
        [],
    ).unwrap();
    opaline_tools::ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(store),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    }
}

#[tokio::test]
async fn env_dump_contains_no_credential_material() {
    // a secret-shaped variable the parent process legitimately holds —
    // the suffix makes it credential material under the policy
    unsafe { std::env::set_var("OPALINE_TESTSCRUB_API_KEY", "sk-test-REAL-987654321") };
    // and a non-secret variable that must survive, proving scrubbing is
    // not blanket env destruction
    unsafe { std::env::set_var("OPALINE_TESTSCRUB_HARMLESS", "harmless-value") };

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let tool = opaline_tools::shell::Shell::default();
    // The dump goes to a FILE, not stdout: the shell tool's output cap
    // exists precisely because child output is unbounded, and a CI
    // runner's environment is enormous — alphabetically late variables
    // (OPALINE_*) never make it into the capped head. Redirect semantics
    // are the one shape cmd and sh share exactly.
    let out = tool
        .execute(json!({"command": "env > envdump.txt", "timeout_ms": 10000}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "env redirect runs: {}", out.content);
    let content = std::fs::read_to_string(tmp.path().join("envdump.txt")).expect("the dump file exists");

    assert!(
        !content.contains("sk-test-REAL-987654321"),
        "the child's env dump carries NO credential material — pre-scrub this exact test fails: {}",
        content
    );
    assert!(
        !content.contains("OPALINE_TESTSCRUB_API_KEY"),
        "even the NAME is absent — the variable does not exist for the child at all"
    );
    assert!(
        content.contains("harmless-value"),
        "non-secret variables survive: scrubbing is credential-shaped, not blanket destruction"
    );

    unsafe { std::env::remove_var("OPALINE_TESTSCRUB_API_KEY") };
    unsafe { std::env::remove_var("OPALINE_TESTSCRUB_HARMLESS") };
}
