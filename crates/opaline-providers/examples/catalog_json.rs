//! Print the enabled catalog as JSON — the exact list the picker fetches.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let key = std::env::var("WINDSURF_KEY").expect("WINDSURF_KEY");
    let models = opaline_providers::windsurf::list_enabled_models(&key, "https://server.codeium.com").await?;
    println!("{}", serde_json::to_string(&models)?);
    Ok(())
}
