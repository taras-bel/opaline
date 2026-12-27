//! One-shot wire probe against the real devin MCP server — public mode
//! (no valid key), proving the transport against production framing:
//! chunked SSE from uvicorn, real TLS, real latency. Not a test — a
//! manual verification binary, run once per transport change:
//!   cargo run -p opaline-tools --example devin_wire_probe

use opaline_tools::mcp_client::{McpConnection, McpServerSpec};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let spec = McpServerSpec {
        url: Some("https://mcp.devin.ai/mcp".into()),
        headers: [("Authorization".to_string(), "Bearer public-probe".to_string())]
            .into_iter()
            .collect(),
        timeout_secs: Some(30),
        ..Default::default()
    };
    let conn = McpConnection::spawn("devin", &spec).await?;
    let names: Vec<&str> = conn.tools.iter().map(|t| t.name.as_str()).collect();
    println!("handshake ok — {} tools visible in anonymous mode", conn.tools.len());
    println!("wiki tools: {:?}", names.iter().filter(|n| n.contains("wiki")).collect::<Vec<_>>());
    println!("devin_* visible anonymously: {:?}", names.iter().filter(|n| n.starts_with("devin_")).collect::<Vec<_>>());

    // A real read-only call against the real server: wiki structure of a
    // public repo. This is the end-to-end proof — request, SSE parse,
    // id-matching, content flattening, all against production bytes.
    if names.iter().any(|n| *n == "read_wiki_structure") {
        let (text, is_error, _) = conn
            .call_tool("read_wiki_structure", serde_json::json!({"repoName": "sst/opencode"}))
            .await?;
        println!("read_wiki_structure is_error={is_error}, {} chars", text.len());
        println!("excerpt: {}", &text.chars().take(200).collect::<String>());
    }
    // The anonymous-mode failure shape: devin_* tools are LISTED for
    // everyone but must refuse without a real key — documenting what the
    // user sees when their key is wrong or expired.
    let (text, is_error, _) = conn
        .call_tool("devin_session_search", serde_json::json!({"query": "test"}))
        .await?;
    println!("devin_session_search anonymous: is_error={is_error}");
    println!("refusal shape: {}", &text.chars().take(200).collect::<String>());
    Ok(())
}
