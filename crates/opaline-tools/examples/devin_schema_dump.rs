//! Dump the real input schemas of the devin session tools — argument
//! shapes are server truth, not guesses. Run once, paste into tests.
use opaline_tools::mcp_client::{McpConnection, McpServerSpec};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let key = std::env::var("DEVIN_MCP_KEY").expect("DEVIN_MCP_KEY");
    let spec = McpServerSpec {
        url: Some("https://mcp.devin.ai/mcp".into()),
        headers: [("Authorization".to_string(), format!("Bearer {key}"))].into_iter().collect(),
        timeout_secs: Some(30),
        ..Default::default()
    };
    let conn = McpConnection::spawn("devin", &spec).await?;
    for t in &conn.tools {
        if t.name.starts_with("devin_session") || t.name == "devin_bot_create" {
            println!("=== {} ===", t.name);
            println!("{}", serde_json::to_string_pretty(&t.input_schema)?);
        }
    }
    Ok(())
}
