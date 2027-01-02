//! todo_write against a real store: validation is the tool's contract,
//! persistence is the roundtrip — no mocks because the state IS sqlite.

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::todo::TodoWrite;

fn setup() -> (opaline_storage::Store, ToolContext) {
    let store = opaline_storage::Store::open_memory().unwrap();
    // The todos table references sessions — the row must exist, exactly
    // as the apps create it before running a driver.
    store.lock().execute(
        "INSERT INTO sessions (id, workspace, model, permission_mode, created_at, updated_at) VALUES ('s', 'w', 'm', 'ask', 0, 0)",
        [],
    ).unwrap();
    let ctx = ToolContext {
        cwd: std::path::PathBuf::from("."),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(store.clone()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    };
    (store, ctx)
}

fn write_args(items: &[(&str, &str)]) -> serde_json::Value {
    serde_json::json!({
        "todos": items.iter().map(|(c, s)| serde_json::json!({"content": c, "status": s})).collect::<Vec<_>>()
    })
}

#[tokio::test]
async fn valid_list_persists_and_replaces_atomically() {
    let (store, mut ctx) = setup();
    let tool = TodoWrite::new(store.clone());
    let out = tool
        .execute(write_args(&[("first step", "completed"), ("second step", "in_progress"), ("third step", "pending")]), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "valid list accepted: {}", out.content);
    assert!(out.content.contains("3 items") && out.content.contains("1 completed"));

    let payload = opaline_storage::todos::TodoStore::new(store.clone()).get("s").unwrap().unwrap();
    let parsed: Vec<serde_json::Value> = serde_json::from_str(&payload).unwrap();
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[1]["content"], "second step");

    // Replacement IS the state — the second write is the whole truth.
    tool.execute(write_args(&[("only step", "in_progress")]), &mut ctx).await.unwrap();
    let payload = opaline_storage::todos::TodoStore::new(store).get("s").unwrap().unwrap();
    let parsed: Vec<serde_json::Value> = serde_json::from_str(&payload).unwrap();
    assert_eq!(parsed.len(), 1, "atomic replacement, not append");
}

#[tokio::test]
async fn exactly_one_in_progress_is_enforced() {
    let (store, mut ctx) = setup();
    let tool = TodoWrite::new(store);
    let out = tool
        .execute(write_args(&[("a", "in_progress"), ("b", "in_progress")]), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "two in_progress rejected");
    assert!(out.content.contains("exactly one"));
    let out = tool.execute(write_args(&[("a", "pending")]), &mut ctx).await.unwrap();
    assert!(out.is_error, "zero in_progress rejected");
}

#[tokio::test]
async fn invalid_status_and_empty_content_rejected_with_guidance() {
    let (store, mut ctx) = setup();
    let tool = TodoWrite::new(store);
    let out = tool.execute(write_args(&[("a", "doing")]), &mut ctx).await.unwrap();
    assert!(out.is_error && out.content.contains("invalid status"), "bad status: {}", out.content);
    let out = tool.execute(write_args(&[("", "pending")]), &mut ctx).await.unwrap();
    assert!(out.is_error && out.content.contains("empty content"), "empty content: {}", out.content);
}
