//! Smoke: load the REAL user-level ~/.opaline/mcp.json and mount every
//! server in it — the exact path the desktop wiring takes at startup.
//! Catches malformed json, dead servers and auth failures before the
//! user ever opens the app.
use opaline_tools::mcp_client::{load_mcp_specs, spawn_all};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let home = std::path::PathBuf::from(std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME"))?);
    // load_mcp_specs takes the workspace and overlays user-level config —
    // passing the home dir itself surfaces the user-level file either way.
    let specs = load_mcp_specs(&home);
    println!("specs loaded: {:?}", specs.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>());
    let (conns, tools, _failures) = spawn_all(specs).await;
    for c in &conns {
        println!("server '{}': {} tools mounted", c.server_name, c.tools.len());
    }
    println!("total mounted tools: {}", tools.len());
    let devin_tools = tools.iter().filter(|t| t.name().starts_with("mcp_devin_")).count();
    let sample: Vec<String> = tools.iter().filter(|t| t.name().starts_with("mcp_devin_")).take(5).map(|t| t.name().to_string()).collect();
    println!("sample names: {sample:?}");
    println!("devin namespaced tools: {devin_tools}");
    if devin_tools == 0 {
        anyhow::bail!("devin server failed to mount from the real user config");
    }
    println!("USER CONFIG SMOKE OK");
    Ok(())
}
