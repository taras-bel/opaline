//! OpenCode Go inference proxy — one subscription, many upstreams.
//!
//! `opencode.ai/inference/go` is not one wire but a matrix: the catalog
//! (`GET {base}/openai/v1/models`, unified and self-describing) lists every
//! chat model with the api kind it speaks — `chat-completions` on the
//! openai-shaped base, `messages` on the anthropic-shaped one. This provider
//! is a composite: it resolves the wire per model off the live catalog and
//! delegates to the two canonical implementations.
//!
//! Hard-won wire facts, all probe-verified (2026-12, oc_sk_ key):
//! - `x-opencode-session` is REQUIRED on both wires — a request without it
//!   fails with 400 MissingSessionID "cannot be routed efficiently". The
//!   value is a routing-affinity token: any stable unique string per
//!   conversation works.
//! - The anthropic wire accepts the key as `x-api-key` (canonical) — no
//!   bearer needed.
//! - Errors are semantic and precise: a model outside the Go subscription
//!   says so by name ("isn't included in OpenCode Go").
//! - Usage carries `cost: 0` with `billing_source: "go"` when the
//!   subscription allowance covers the call.
//! - `responses`-api models (grok-4.7, gpt-6-luna) exist in the catalog but
//!   speak a third wire this crate does not implement — the catalog filter
//!   keeps them out of the picker rather than letting them fail at runtime.

use crate::types::CompletionRequest;
use crate::{Anthropic, EventStream, OpenAiCompatible, Provider};
use std::collections::HashMap;
use std::sync::Mutex;

pub const DEFAULT_BASE: &str = "https://opencode.ai/inference/go";

/// Which canonical implementation serves a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    ChatCompletions,
    Messages,
}

/// The catalog says which api kinds a model speaks. Only these two are
/// implemented here — everything else (responses, embeddings, systemone,
/// google interactions, media) is excluded from the picker rather than
/// failing mysteriously mid-conversation.
fn wire_of(model: &serde_json::Value) -> Option<Wire> {
    if model.get("type").and_then(|t| t.as_str()) != Some("chat") {
        return None;
    }
    let api = model.get("api")?.as_object()?;
    if api.contains_key("chat-completions") {
        return Some(Wire::ChatCompletions);
    }
    if api.contains_key("messages") {
        return Some(Wire::Messages);
    }
    None
}

/// GET {base}/openai/v1/models — the unified catalog: every Go model is
/// listed here regardless of which upstream base serves it, each carrying
/// its own api shape. Returns (model id, wire) for the implementable kinds.
pub async fn fetch_catalog(api_key: &str, base: &str) -> anyhow::Result<Vec<(String, Wire)>> {
    let base = if base.is_empty() { DEFAULT_BASE } else { base.trim_end_matches('/') };
    let url = format!("{base}/openai/v1/models");
    let response = crate::client_builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .expect("reqwest client builds")
        .get(&url)
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("opencode catalog unreachable at {url}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        anyhow::bail!("opencode catalog failed with {status}: {}", crate::truncate_on_boundary(&text, 300));
    }
    let body: serde_json::Value = response.json().await?;
    parse_catalog(&body)
}

/// The catalog body's useful slice, split out so tests pin the filter
/// against recorded real responses.
pub fn parse_catalog(body: &serde_json::Value) -> anyhow::Result<Vec<(String, Wire)>> {
    let models = body
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| anyhow::anyhow!("opencode catalog: no data array in the response"))?;
    let mut out: Vec<(String, Wire)> = models
        .iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_string();
            wire_of(m).map(|w| (id, w))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Model ids only — the shape the picker's catalog fetch expects.
pub async fn list_models(api_key: &str, base: &str) -> anyhow::Result<Vec<String>> {
    Ok(fetch_catalog(api_key, base).await?.into_iter().map(|(id, _)| id).collect())
}

/// Fallback wire table for when the catalog itself is unreachable, dated
/// from models.dev 2026-12: the messages-wire set of the Go subscription.
/// Drift here costs nothing silent — the live test suite compares it
/// against the real catalog and fails loudly.
const STATIC_MESSAGES_WIRE: [&str; 7] = [
    "claude-haiku-5-5",
    "minimax-m2.7",
    "minimax-m3",
    "minimax-m4",
    "qwen3.7-plus",
    "qwen3.8-flash",
    "qwen4-max",
];

/// The composite provider. Wire resolution is lazy and cached per instance:
/// the first completion fetches the catalog, later ones read the map. A
/// catalog that will not fetch degrades to the static table of known
/// messages-wire models, then to chat-completions — the majority wire —
/// where a wrong guess fails with the proxy's own precise error.
pub struct OpenCode {
    openai: OpenAiCompatible,
    anthropic: Anthropic,
    api_key: String,
    base: String,
    wires: Mutex<Option<HashMap<String, Wire>>>,
}

impl OpenCode {
    pub fn new(api_key: impl Into<String>, base_url: &str) -> Self {
        let key = api_key.into();
        let base =
            if base_url.is_empty() { DEFAULT_BASE.to_string() } else { base_url.trim_end_matches('/').to_string() };
        // Session affinity: stable per provider instance, unique across
        // conversations. The proxy uses it for cache-friendly routing;
        // correctness never depends on it.
        let affinity = format!(
            "opaline-{:x}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let openai = OpenAiCompatible::new(format!("{base}/openai/v1"), Some(key.clone()))
            .with_header("x-opencode-session", affinity.clone());
        let anthropic = Anthropic::new(key.clone())
            .with_base_url(format!("{base}/anthropic/v1"))
            .with_header("x-opencode-session", affinity);
        OpenCode {
            openai,
            anthropic,
            api_key: key,
            base,
            wires: Mutex::new(None),
        }
    }

    async fn wire_for(&self, model: &str) -> Wire {
        {
            if let Some(map) = self.wires.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref() {
                return map.get(model).copied().unwrap_or(Wire::ChatCompletions);
            }
        }
        if let Ok(catalog) = fetch_catalog(&self.api_key, &self.base).await {
            let wire = catalog
                .iter()
                .find(|(id, _)| id == model)
                .map(|(_, w)| *w)
                .unwrap_or(Wire::ChatCompletions);
            *self.wires.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(catalog.into_iter().collect());
            return wire;
        }
        // Catalog unreachable: the dated static table beats a blind guess
        // for the models it knows.
        if STATIC_MESSAGES_WIRE.contains(&model) { Wire::Messages } else { Wire::ChatCompletions }
    }
}

#[async_trait::async_trait]
impl Provider for OpenCode {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        match self.wire_for(&req.model).await {
            Wire::ChatCompletions => self.openai.stream_completion(req).await,
            Wire::Messages => self.anthropic.stream_completion(req).await,
        }
    }

    fn name(&self) -> &str {
        "opencode"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The filter reads a recorded slice of the real catalog shape: one
    /// model per wire decision that matters.
    fn catalog_fixture() -> serde_json::Value {
        json!({
            "object": "list",
            "data": [
                {"id": "kimi-k3", "type": "chat", "recommended_api": "chat-completions",
                 "api": {"chat-completions": {"base_url": "https://opencode.ai/inference/go/openai/v1"}}},
                {"id": "claude-haiku-5-5", "type": "chat", "recommended_api": "messages",
                 "api": {"messages": {"base_url": "https://opencode.ai/inference/go/anthropic/v1"}}},
                {"id": "grok-4.7", "type": "chat", "recommended_api": "responses",
                 "api": {"responses": {"base_url": "https://opencode.ai/inference/go/openai/v1"}}},
                {"id": "qwen3-embedding-8b", "type": "embedding",
                 "api": {"embeddings": {"base_url": "https://opencode.ai/inference/go/openai/v1"}}},
                {"id": "jev-1.14", "type": "chat",
                 "api": {"systemone": {"base_url": "https://opencode.ai/inference/go/systemone/v1"}}},
            ]
        })
    }

    #[test]
    fn catalog_keeps_only_the_implementable_chat_wires() {
        let parsed = parse_catalog(&catalog_fixture()).unwrap();
        let ids: Vec<&str> = parsed.iter().map(|(id, _)| id.as_str()).collect();
        assert!(ids.contains(&"kimi-k3"), "chat-completions is in");
        assert!(ids.contains(&"claude-haiku-5-5"), "messages is in");
        assert!(!ids.contains(&"grok-4.7"), "responses-only is OUT — not implementable here");
        assert!(!ids.contains(&"qwen3-embedding-8b"), "embeddings are not chat");
        assert!(!ids.contains(&"jev-1.14"), "systemone-only is OUT");
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn catalog_wires_resolve_per_model() {
        let parsed = parse_catalog(&catalog_fixture()).unwrap();
        let map: HashMap<String, Wire> = parsed.into_iter().collect();
        assert_eq!(map["kimi-k3"], Wire::ChatCompletions);
        assert_eq!(map["claude-haiku-5-5"], Wire::Messages);
    }

    #[test]
    fn catalog_parse_survives_hostile_shapes() {
        assert!(parse_catalog(&json!({})).is_err(), "no data array is an error, not an empty list");
        // Entries with garbage shapes are skipped, never panic.
        let hostile = json!({"data": [{"id": 42}, {"type": "chat"}, null, {"id": "ok", "type": "chat", "api": {"chat-completions": {}}}]});
        let parsed = parse_catalog(&hostile).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "ok");
    }

    #[test]
    fn composite_constructs_with_default_and_custom_bases() {
        let _default = OpenCode::new("oc_sk_x", "");
        let _custom = OpenCode::new("oc_sk_x", "https://proxy.example/go/");
    }
}
