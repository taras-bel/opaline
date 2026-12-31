//! Timing probe for the GUI freeze diagnosis: measures what
//! `switch_session` pays synchronously on the UI thread every time it
//! rebuilds a driver. Uses the REAL user-level ~/.opaline/mcp.json.
//!   cargo run -p opaline-tools --example mcp_spawn_timing --release
use std::time::Instant;

#[tokio::main]
async fn main() {
    let ws = std::path::Path::new(".");
    let specs = opaline_tools::mcp_client::load_mcp_specs(ws);
    println!("specs loaded: {} servers", specs.len());
    for (name, spec) in &specs {
        println!("  - {name}: url={:?} command={:?}", spec.url, spec.command);
    }
    println!("--- raw spawn_all (the pre-pool cost every switch paid):");
    for round in 1..=2 {
        let t = Instant::now();
        let (_conns, tools, _failures) = opaline_tools::mcp_client::spawn_all(specs.clone()).await;
        println!("round {round}: spawn_all took {:?} ({} tools)", t.elapsed(), tools.len());
    }
    println!("--- pooled mount (the fix): first pays once, repeats are Arc clones:");
    let pool = opaline_tools::mcp_client::McpPool::default();
    for round in 1..=4 {
        let t = Instant::now();
        let mount = pool.mount(specs.clone()).await;
        println!("round {round}: pool.mount took {:?} ({} tools)", t.elapsed(), mount.1.len());
    }
}
