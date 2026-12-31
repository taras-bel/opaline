//! Opaline desktop — the agentic development environment.

use cpui::Options;
use opaline_core::config::OpalineConfig;
use opaline_desktop::app::OpalineApp;
use std::path::PathBuf;

fn main() -> Result<(), cpui::Error> {
    // Hidden worker mode: the same binary serves as the isolated preview
    // parser. One-shot — parse, print JSON, exit. See preview.rs for why
    // this is a process boundary, not a thread.
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--preview-one") {
        let path = args.get(pos + 1).map(std::path::PathBuf::from);
        let code = match path {
            Some(p) => opaline_desktop::preview::run_worker(&p),
            None => 2,
        };
        std::process::exit(code);
    }

    let workspace = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let mut config = OpalineConfig::load();
    seed_from_env(&mut config);

    let app = OpalineApp::new(workspace, config);
    cpui::run(
        Options::new("opaline")
            .size(1180, 800)
            // The shell adapts: the inspector steps aside, then the sidebar
            // folds to a rail — narrow windows stay usable.
            .min_size(720, 520)
            .themes(opaline_desktop::opaline_light_theme(), opaline_desktop::opaline_theme()),
        app,
    )
}

/// Environment variables seed an in-memory provider entry — useful for
/// development shells and CI, never a substitute for configured providers.
fn seed_from_env(config: &mut OpalineConfig) {
    let Ok(key) = std::env::var("OPALINE_API_KEY") else { return };
    if config.providers.iter().any(|p| p.id == "env-seed") {
        return;
    }
    let base_url = std::env::var("OPALINE_BASE_URL")
        .unwrap_or_else(|_| "https://api.moonshot.ai/v1".into());
    let model = std::env::var("OPALINE_MODEL").unwrap_or_else(|_| "kimi-k3".into());
    config.providers.insert(0, opaline_core::config::ProviderEntry {
        id: "env-seed".into(),
        kind: opaline_core::config::ProviderKind::OpenAiCompatible,
        base_url,
        api_key: Some(key),
        key_source: None,
        models: vec![model.clone()],
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        fallbacks: Vec::new(),
    });
    if config.default_provider.is_none() {
        config.default_provider = Some("env-seed".into());
        config.default_model = Some(model);
    }
}
