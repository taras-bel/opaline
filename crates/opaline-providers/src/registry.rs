//! Building providers from user configuration, and listing their models.
//!
//! The picker should never make the user type a model id when the provider
//! can list them — every OpenAI-compatible endpoint has GET /models, and
//! that one wire covers most of the industry's vendors.

use crate::{Anthropic, Gemini, OpenAiCompatible, Provider};
use std::sync::Arc;

/// What the GUI needs to construct a live provider from a config entry.
/// Kept mirror-free of opaline-core's config types: the providers crate
/// stays usable without the runtime.
pub fn build(kind: &str, base_url: &str, api_key: Option<&str>) -> Option<Arc<dyn Provider>> {
    match kind {
        "openai-compatible" => Some(Arc::new(OpenAiCompatible::new(
            base_url.to_string(),
            api_key.map(str::to_string),
        ))),
        "anthropic" => api_key.map(|key| Arc::new(Anthropic::new(key.to_string())) as Arc<dyn Provider>),
        "gemini" => api_key.map(|key| Arc::new(Gemini::new(key.to_string())) as Arc<dyn Provider>),
        _ => None,
    }
}

/// GET {base_url}/models — the OpenAI-compatible model listing. Returns
/// model ids sorted for stable pickers. Local servers (llama.cpp, Ollama,
/// LM Studio) answer this too, which is what makes it universal.
pub async fn fetch_models(base_url: &str, api_key: Option<&str>) -> anyhow::Result<Vec<String>> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let client = reqwest::Client::new();
    let mut request = client.get(&url);
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await?;
    if !response.status().is_success() {
        anyhow::bail!("GET {url} — HTTP {}", response.status());
    }
    let body: serde_json::Value = response.json().await?;
    let mut ids: Vec<String> = body
        .get("data")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(serde_json::Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    Ok(ids)
}

/// A cheap liveness probe: one-token completion would cost money, so the
/// models listing doubles as the connectivity check.
pub async fn ping(base_url: &str, api_key: Option<&str>) -> anyhow::Result<()> {
    fetch_models(base_url, api_key).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_builds_openai_compatible() {
        assert!(build("openai-compatible", "http://x/v1", None).is_some());
    }

    #[test]
    fn factory_requires_keys_where_the_wire_does() {
        assert!(build("anthropic", "", None).is_none());
        assert!(build("anthropic", "", Some("k")).is_some());
        assert!(build("gemini", "", Some("k")).is_some());
    }

    #[test]
    fn factory_rejects_unknown_kinds() {
        assert!(build("aws-bedrock", "x", None).is_none());
    }
}
