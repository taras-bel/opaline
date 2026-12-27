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
        "anthropic" => api_key.map(|key| Arc::new(build_anthropic(base_url, key)) as Arc<dyn Provider>),
        "gemini" => api_key.map(|key| Arc::new(build_gemini(base_url, key)) as Arc<dyn Provider>),
        "windsurf" => api_key.map(|key| {
            let w = crate::Windsurf::new(key.to_string());
            let w = if base_url.is_empty() { w } else { w.with_host(base_url) };
            Arc::new(w) as Arc<dyn Provider>
        }),
        "opencode" => api_key.map(|key| Arc::new(crate::OpenCode::new(key.to_string(), base_url)) as Arc<dyn Provider>),
        _ => None,
    }
}

fn build_anthropic(base_url: &str, api_key: &str) -> Anthropic {
    let provider = Anthropic::new(api_key.to_string());
    if base_url.is_empty() {
        return provider;
    }
    provider.with_base_url(base_url)
}

fn build_gemini(base_url: &str, api_key: &str) -> Gemini {
    let provider = Gemini::new(api_key.to_string());
    if base_url.is_empty() {
        return provider;
    }
    provider.with_base_url(base_url)
}

/// GET {base_url}/models — the OpenAI-compatible model listing. Returns
/// model ids sorted for stable pickers. Local servers (llama.cpp, Ollama,
/// LM Studio) answer this too, which is what makes it universal.
pub async fn fetch_models(base_url: &str, api_key: Option<&str>) -> anyhow::Result<Vec<String>> {
    fetch_models_with_hint(base_url, api_key).await.map(|(ids, _)| ids)
}

/// What a local server's own model listing says about it. Many engines
/// announce `owned_by` per model ("ollama", "lmstudio", "vllm") — when one
/// of the known signatures appears, discovery can name the engine even
/// when it runs on a nonstandard or shared port. Substring match on
/// purpose: engines suffix their owners.
const ENGINE_HINTS: [(&str, &str); 8] = [
    ("ollama", "Ollama"),
    ("lmstudio", "LM Studio"),
    ("vllm", "vLLM"),
    ("sglang", "SGLang"),
    ("jan", "Jan"),
    ("koboldcpp", "KoboldCpp"),
    // T7-09: both eras of the engine's self-identification — servers in the
    // wild run either binary during the transition window.
    ("onyxine", "Onyxine"),
    ("tensorhive", "Onyxine"),
];

/// Read the engine hint off a parsed /models body: the first model whose
/// `owned_by` matches a known signature names the engine. None is normal —
/// llama.cpp and friends don't announce themselves, and the port-guessed
/// title stays in charge.
pub fn engine_hint(body: &serde_json::Value) -> Option<&'static str> {
    // T7-09: the canonical self-identification channel — the namespaced
    // extension key the engine emits since the rebrand. `owned_by` cannot
    // carry this meaning honestly (it names the model's owner, not the
    // serving engine), so the vendor extension wins when present.
    if body.get("x_onyxine").and_then(|x| x.get("engine")).and_then(|e| e.as_str()).is_some() {
        return Some("Onyxine");
    }
    for model in body.get("data")?.as_array()? {
        let owner = model.get("owned_by")?.as_str()?.to_lowercase();
        for (signature, title) in ENGINE_HINTS {
            if owner.contains(signature) {
                return Some(title);
            }
        }
    }
    None
}

/// Model ids plus the engine hint the response itself carries. The hint
/// is best-effort by design: absence degrades to the port-based title,
/// never to an error.
pub async fn fetch_models_with_hint(
    base_url: &str,
    api_key: Option<&str>,
) -> anyhow::Result<(Vec<String>, Option<&'static str>)> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let client = crate::client_builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .expect("reqwest client builds");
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
    Ok((ids, engine_hint(&body)))
}

/// A cheap liveness probe: one-token completion would cost money, so the
/// models listing doubles as the connectivity check.
pub async fn ping(base_url: &str, api_key: Option<&str>) -> anyhow::Result<()> {
    fetch_models(base_url, api_key).await.map(|_| ())
}

/// Kind-aware model listing: every wire family enumerates its own way —
/// OpenAI-compatible has GET /models, windsurf has the Connect-RPC catalog.
/// Anything the picker shows must come through here or the user is typing
/// model ids by hand, which is the failure this function exists to prevent.
pub async fn fetch_models_for_kind(kind: &str, base_url: &str, api_key: Option<&str>) -> anyhow::Result<Vec<String>> {
    match kind {
        "anthropic" => {
            // The anthropic wire authenticates with x-api-key (+ version
            // header), NOT bearer — the generic /models fetch above sent
            // bearer unconditionally, which strict anthropic-fronted
            // gateways (z.ai) reject, leaving the model list silently
            // empty while the key itself is valid. Kind-aware auth here,
            // mirroring the chat path's headers exactly.
            let key = api_key.ok_or_else(|| anyhow::anyhow!("anthropic needs an api key"))?;
            let base = if base_url.is_empty() { "https://api.anthropic.com/v1" } else { base_url.trim_end_matches('/') };
            let url = format!("{base}/models");
            let client = crate::client_builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("reqwest client builds");
            let response = client
                .get(&url)
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .send()
                .await?;
            if !response.status().is_success() {
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                anyhow::bail!("GET {url} — HTTP {status}: {}", crate::truncate_on_boundary(&text, 300));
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
        "windsurf" => {
            let key = api_key.ok_or_else(|| anyhow::anyhow!("windsurf needs the cog_ personal access token"))?;
            let host = if base_url.is_empty() { "https://server.codeium.com" } else { base_url };
            crate::windsurf::list_enabled_models(key, host).await
        }
        "opencode" => {
            let key = api_key.ok_or_else(|| anyhow::anyhow!("opencode needs the oc_sk_ api key"))?;
            crate::opencode::list_models(key, base_url).await
        }
        _ => fetch_models(base_url, api_key).await,
    }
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
    fn anthropic_kind_honors_custom_base_url() {
        let provider = build_anthropic("https://api.z.ai/api/anthropic", "k");
        assert_eq!(provider.base_url(), "https://api.z.ai/api/anthropic");
    }

    #[test]
    fn anthropic_kind_keeps_default_base_url_without_override() {
        let provider = build_anthropic("", "k");
        assert_eq!(provider.base_url(), "https://api.anthropic.com/v1");
    }

    #[test]
    fn gemini_kind_honors_custom_base_url() {
        let provider = build_gemini("https://gemini.example/v1beta", "k");
        assert_eq!(provider.base_url(), "https://gemini.example/v1beta");
    }

    #[test]
    fn gemini_kind_keeps_default_base_url_without_override() {
        let provider = build_gemini("", "k");
        assert_eq!(provider.base_url(), "https://generativelanguage.googleapis.com/v1beta");
    }

    #[test]
    fn factory_rejects_unknown_kinds() {
        assert!(build("aws-bedrock", "x", None).is_none());
    }

    #[test]
    fn engine_hint_reads_owned_by() {
        let ollama = serde_json::json!({
            "data": [
                {"id": "gemma4:latest", "owned_by": "ollama"},
                {"id": "qwen3:8b", "owned_by": "library"}
            ]
        });
        assert_eq!(engine_hint(&ollama), Some("Ollama"));

        let lmstudio = serde_json::json!({
            "data": [{"id": "qwen2.5-7b-instruct", "owned_by": "lmstudio"}]
        });
        assert_eq!(engine_hint(&lmstudio), Some("LM Studio"));

        // No announcement — llama.cpp never claims an owner.
        let bare = serde_json::json!({"data": [{"id": "model"}]});
        assert_eq!(engine_hint(&bare), None);
        assert_eq!(engine_hint(&serde_json::json!({})), None);
    }

    #[test]
    fn engine_hint_prefers_vendor_extension_key() {
        // T7-09: x_onyxine is the canonical channel — it must win even when
        // owned_by says nothing, and must not confuse owner-strings.
        let branded = serde_json::json!({
            "data": [{"id": "qwen4-35b", "owned_by": "local"}],
            "x_onyxine": {"engine": "onyxine", "version": "0.2.1"}
        });
        assert_eq!(engine_hint(&branded), Some("Onyxine"));

        // Legacy builds emit no extension — owner-string fallback still
        // covers the transition-era servers in the wild.
        let legacy = serde_json::json!({
            "data": [{"id": "qwen4-35b", "owned_by": "tensorhive"}]
        });
        assert_eq!(engine_hint(&legacy), Some("Onyxine"));
    }

    #[test]
    fn engine_hint_survives_hostile_shapes() {
        // owned_by that is not a string, data that is not a list — the
        // hint degrades to None, never panics.
        let hostile = serde_json::json!({"data": [{"id": "x", "owned_by": 42}]});
        assert_eq!(engine_hint(&hostile), None);
        let not_list = serde_json::json!({"data": "hello"});
        assert_eq!(engine_hint(&not_list), None);
    }
}

/// Best-effort discovery of the server's real context window. llama.cpp
/// exposes it at GET /props as `default_generation_settings.n_ctx` — the
/// slot context the server was actually started with, not the model's
/// training maximum and not a guessed table entry. Everything about the
/// probe is defensive by contract: any transport failure, any missing or
/// non-positive field, any schema drift is simply None, and the caller
/// falls back to the configured or default window. Two seconds of budget —
/// startup must never hang on a dying server.
///
/// The window the probe reports is the honest ceiling for compaction
/// decisions: exceeding it is what produces the provider's 400, so a
/// runtime that knows it compacts BEFORE the wall instead of after.
pub async fn probe_context_window(base_url: &str) -> Option<usize> {
    let parsed = reqwest::Url::parse(base_url).ok()?;
    let origin = format!(
        "{}://{}{}",
        parsed.scheme(),
        parsed.host_str()?,
        parsed.port().map(|p| format!(":{p}")).unwrap_or_default()
    );
    let url = format!("{origin}/props");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .ok()?;
    let body: serde_json::Value = client.get(&url).send().await.ok()?.json().await.ok()?;
    let n_ctx = body
        .get("default_generation_settings")
        .and_then(|d| d.get("n_ctx"))
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)?;
    Some(n_ctx as usize)
}
