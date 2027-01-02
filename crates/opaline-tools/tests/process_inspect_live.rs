//! O8-09 live smoke — REAL witr against a REAL OS fact. The test binds
//! a TcpListener and asks process_inspect who listens on that port; the
//! answer must be this test process's own pid. When no witr binary is
//! available the test prints OPALINE-SKIP and does not count itself —
//! a fast green run with a skip is a compile check, not a verification
//! (the repo's verification-honesty rule applies verbatim).

use serde_json::json;

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::process_inspect::ProcessInspect;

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
async fn real_witr_attributes_a_live_port_to_this_process() {
    let Some(binary) = opaline_tools::process_inspect::resolve_witr() else {
        println!("OPALINE-SKIP: no witr binary resolvable — live attribution unverified");
        return;
    };
    println!("[live] witr resolved at {}", binary.display());

    // The real OS fact: this process listens on an ephemeral port.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let own_pid = std::process::id();

    let tmp = tempfile::tempdir().unwrap();
    let tool = ProcessInspect;
    let mut c = ctx(&tmp);
    let out = tool
        .execute(json!({"port": port}), &mut c)
        .await
        .expect("execute answers");

    assert!(
        !out.is_error,
        "a live listener must be attributable, not an error: {}",
        out.content
    );
    assert!(
        out.content.contains(&format!("pid {own_pid}")),
        "the answer names THIS process (pid {own_pid}) as the port owner:\n{}",
        out.content
    );
    assert!(
        out.content.contains("strictly read-only"),
        "the footer rides even live answers"
    );
    println!(
        "OPALINE-LIVE-OK: port {port} attributed to own pid {own_pid} by real witr — verified, not skipped"
    );
}
