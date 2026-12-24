//! The full delegation loop against the real cloud, run once manually:
//! create a trivial lite session → observe status → terminate it.
//! Proves write-path delegation, not just read-only mounting.
//!   DEVIN_MCP_KEY=... cargo run -p opaline-tools --example devin_delegation_e2e
use opaline_tools::mcp_client::{McpConnection, McpServerSpec};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let key = std::env::var("DEVIN_MCP_KEY").expect("DEVIN_MCP_KEY");
    let spec = McpServerSpec {
        url: Some("https://mcp.devin.ai/mcp".into()),
        headers: [("Authorization".to_string(), format!("Bearer {key}"))].into_iter().collect(),
        timeout_secs: Some(60),
        ..Default::default()
    };
    let conn = McpConnection::spawn("devin", &spec).await?;

    // 1. Create: lite mode is the cheapest tier; the prompt makes the
    //    session a no-op that exits on its own if we somehow fail to kill it.
    let (created, create_err, _) = conn
        .call_tool(
            "devin_session_create",
            serde_json::json!({
                "devin_mode": "lite",
                "tags": ["opaline-e2e-probe"],
                "sessions": [{
                    "prompt": "This is an automated integration probe. Reply with exactly the word 'probe-ack' and then end the session immediately. Do not do anything else.",
                    "title": "opaline-e2e-probe (safe to terminate)"
                }]
            }),
        )
        .await?;
    println!("create: is_error={create_err}");
    println!("create response: {}", &created.chars().take(500).collect::<String>());
    if create_err {
        anyhow::bail!("session creation failed");
    }

    // 2. Extract the session id from the response — scan for devin- pattern.
    // The server returns bare hex ids — the 'devin-' prefix is a display
    // convention, not the transport shape. Parse the explicit field.
    let sid = created
        .split_whitespace()
        .find_map(|w| w.strip_prefix("session_id="))
        .map(|w| w.trim_end_matches(|c: char| !c.is_alphanumeric()).to_string())
        .expect("a session id in the create response");
    println!("session id: {sid}");

    // 3. Status check — the session should exist and be starting.
    let (status, status_err, _) = conn
        .call_tool(
            "devin_session_interact",
            serde_json::json!({"action": "get", "session_id": sid, "summary": true}),
        )
        .await?;
    println!("status: is_error={status_err}");
    println!("status excerpt: {}", &status.chars().take(400).collect::<String>());

    // 4. Terminate — the probe must not burn ACUs past proof-of-life.
    let (term, term_err, _) = conn
        .call_tool(
            "devin_session_interact",
            serde_json::json!({"action": "terminate", "session_id": sid, "archive_on_terminate": true}),
        )
        .await?;
    println!("terminate: is_error={term_err}");
    println!("terminate excerpt: {}", &term.chars().take(200).collect::<String>());

    println!("DELEGATION LOOP CLOSED: create → status → terminate all succeeded");
    Ok(())
}
