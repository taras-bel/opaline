//! Opaline desktop — the agentic development environment.

use opaline_desktop::app::{OpalineApp, ProviderConfig};
use cpui::Options;
use std::path::PathBuf;

fn main() -> Result<(), cpui::Error> {
    let workspace = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let config = ProviderConfig {
        base_url: std::env::var("OPALINE_BASE_URL")
            .unwrap_or_else(|_| "https://api.moonshot.ai/v1".into()),
        model: std::env::var("OPALINE_MODEL").unwrap_or_else(|_| "kimi-k3".into()),
        api_key: std::env::var("OPALINE_API_KEY").ok(),
    };
    let app = OpalineApp::new(workspace, config);
    cpui::run(Options::new("opaline").size(1100, 760), app)
}
