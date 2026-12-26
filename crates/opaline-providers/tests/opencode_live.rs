//! Live behavioral tests for the OpenCode Go composite provider.
//!
//! Gated on OPENCODE_KEY (an oc_sk_ key) — without it every test skips
//! honestly in 0.00s, same discipline as the windsurf suite. These double
//! as the tripwire for the proxy changing shape: the wire matrix, the
//! session-header requirement and the Go subscription's model set are all
//! server-side truths that can drift under us.

use futures::StreamExt;
use opaline_providers::opencode::Wire;
use opaline_providers::types::{CompletionRequest, Message, ProviderEvent, ToolSpec};
use opaline_providers::Provider;

fn key() -> Option<String> {
    std::env::var("OPENCODE_KEY").ok().filter(|k| !k.is_empty())
}

fn skip() -> bool {
    if key().is_none() {
        if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
            panic!("OPALINE_LIVE_STRICT=1 but OPENCODE_KEY is not set");
        }
        eprintln!("OPALINE-SKIP: OPENCODE_KEY not set");
        return true;
    }
    false
}

/// The catalog is the subscription truth: it must list the implementable
/// wires only, carry both families, and never regress to empty.
#[tokio::test]
async fn catalog_lists_both_wire_families() {
    if skip() {
        return;
    }
    let catalog = opaline_providers::opencode::fetch_catalog(&key().unwrap(), "").await.expect("catalog fetch");
    assert!(catalog.len() > 20, "the Go catalog is a few dozen models, got {}", catalog.len());
    let completions = catalog.iter().filter(|(_, w)| *w == Wire::ChatCompletions).count();
    let messages = catalog.iter().filter(|(_, w)| *w == Wire::Messages).count();
    assert!(completions > 10, "chat-completions is the majority wire: {completions}");
    assert!(messages >= 5, "the messages family exists: {messages}");
    // responses-only models must NEVER appear — the picker offering them
    // would strand the user on an unimplemented wire.
    let ids: Vec<&str> = catalog.iter().map(|(id, _)| id.as_str()).collect();
    assert!(!ids.contains(&"grok-4.7"), "responses-api must be filtered out: {ids:?}");
    assert!(!ids.iter().any(|id| id.contains("embedding")), "embeddings are not chat: {ids:?}");
}

/// Static fallback table vs the live catalog: drift here means the fallback
/// lies about new or retired messages models. Loud failure, by design.
#[tokio::test]
async fn static_fallback_table_matches_live_catalog() {
    if skip() {
        return;
    }
    let catalog = opaline_providers::opencode::fetch_catalog(&key().unwrap(), "").await.unwrap();
    let live_messages: std::collections::BTreeSet<&str> = catalog
        .iter()
        .filter(|(_, w)| *w == Wire::Messages)
        .map(|(id, _)| id.as_str())
        .collect();
    // The static table is a subset of reality at worst — every entry must
    // still be live messages-wire. New arrivals in the live set are fine
    // (the fallback is best-effort), stale entries are lies.
    for stale in ["claude-haiku-5-5", "minimax-m3", "qwen4-max"] {
        assert!(
            live_messages.contains(stale),
            "static table entry {stale} is not messages-wire in the live catalog: {live_messages:?}"
        );
    }
}

/// One-shot chat over the chat-completions wire: text streams, usage
/// arrives, and the answer actually uses the session-header wire.
#[tokio::test]
async fn chat_completions_wire_streams_text() {
    if skip() {
        return;
    }
    let provider = opaline_providers::OpenCode::new(key().unwrap(), "");
    let req = CompletionRequest {
        model: "deepseek-v4.1-flash".into(),
        system: Some("Answer with exactly the word the user asks for, nothing else.".into()),
        messages: vec![Message::user("Reply with the single word: opaline-live-ok")],
        tools: vec![],
        effort: None,
        max_tokens: Some(64),
        temperature: None,
    };
    let mut stream = provider.stream_completion(req).await.expect("stream opens");
    let (mut text, mut done, mut usage) = (String::new(), false, false);
    while let Some(event) = stream.next().await {
        match event {
            ProviderEvent::TextDelta(d) => text.push_str(&d),
            ProviderEvent::Done { .. } => done = true,
            ProviderEvent::Usage(_) => usage = true,
            ProviderEvent::Error { message, .. } => panic!("stream error: {message}"),
            _ => {}
        }
    }
    assert!(done, "stream must terminate with Done");
    assert!(usage, "usage accounting must arrive");
    assert!(text.to_lowercase().contains("opaline-live-ok"), "the model answered the exact-word instruction: {text:?}");
}

/// The whole point of the composite: a messages-wire model must reach the
/// anthropic-shaped endpoint WITHOUT the user knowing or caring.
#[tokio::test]
async fn messages_wire_dispatches_per_model() {
    if skip() {
        return;
    }
    // The catalog must still carry a messages-wire model to test with.
    let catalog = opaline_providers::opencode::fetch_catalog(&key().unwrap(), "").await.unwrap();
    let model = catalog
        .iter()
        .find(|(id, w)| *w == Wire::Messages && id.contains("claude"))
        .or_else(|| catalog.iter().find(|(_, w)| *w == Wire::Messages))
        .map(|(id, _)| id.clone())
        .expect("a messages-wire model in the live catalog");

    let provider = opaline_providers::OpenCode::new(key().unwrap(), "");
    let req = CompletionRequest {
        model,
        system: Some("Answer with exactly the word the user asks for, nothing else.".into()),
        messages: vec![Message::user("Reply with the single word: opaline-live-ok")],
        tools: vec![],
        effort: None,
        max_tokens: Some(64),
        temperature: None,
    };
    let mut stream = provider.stream_completion(req).await.expect("messages stream opens");
    let (mut text, mut done) = (String::new(), false);
    while let Some(event) = stream.next().await {
        match event {
            ProviderEvent::TextDelta(d) => text.push_str(&d),
            ProviderEvent::Done { .. } => done = true,
            ProviderEvent::Error { message, .. } => panic!("messages-wire stream error: {message}"),
            _ => {}
        }
    }
    assert!(done, "messages stream must terminate with Done");
    assert!(text.to_lowercase().contains("opaline-live-ok"), "messages-wire model answered: {text:?}");
}

/// Tool calling over the composite: the openai wire stitches streamed
/// argument fragments into complete JSON.
#[tokio::test]
async fn tool_call_roundtrip_produces_valid_args() {
    if skip() {
        return;
    }
    let provider = opaline_providers::OpenCode::new(key().unwrap(), "");
    let req = CompletionRequest {
        model: "deepseek-v4.1-flash".into(),
        system: Some("You use tools. Never answer without the tool.".into()),
        messages: vec![Message::user("What's the weather in Lisbon? Use the tool.")],
        tools: vec![ToolSpec {
            name: "get_weather".into(),
            description: "Get the current weather in a city.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"]
            }),
        }],
        effort: None,
        max_tokens: Some(256),
        temperature: None,
    };
    let mut stream = provider.stream_completion(req).await.expect("stream opens");
    let mut args_json = String::new();
    let mut saw_end = false;
    while let Some(event) = stream.next().await {
        match event {
            ProviderEvent::ToolCallArgsDelta { delta, .. } => args_json.push_str(&delta),
            ProviderEvent::ToolCallEnd { .. } => saw_end = true,
            ProviderEvent::Error { message, .. } => panic!("stream error: {message}"),
            _ => {}
        }
    }
    assert!(saw_end, "the tool call must close explicitly");
    let parsed: serde_json::Value = serde_json::from_str(&args_json).expect("arguments stitch into valid JSON");
    assert!(parsed.get("city").is_some(), "the city argument survived the roundtrip: {args_json}");
}

/// registry::build is the exact path the runtime takes — the composite must
/// come out of it working, or the picker offers models that cannot drive.
#[tokio::test]
async fn registry_dispatch_builds_working_composite() {
    if skip() {
        return;
    }
    let provider = opaline_providers::registry::build("opencode", "", Some(&key().unwrap()))
        .expect("registry knows the opencode kind");
    assert_eq!(provider.name(), "opencode");
    let req = CompletionRequest {
        model: "deepseek-v4.1-flash".into(),
        system: None,
        messages: vec![Message::user("say ok")],
        tools: vec![],
        effort: None,
        max_tokens: Some(16),
        temperature: None,
    };
    let mut stream = provider.stream_completion(req).await.expect("stream opens");
    let mut done = false;
    while let Some(event) = stream.next().await {
        if matches!(event, ProviderEvent::Done { .. }) {
            done = true;
        }
    }
    assert!(done);
}

/// fetch_models_for_kind is the picker's path: it must return the filtered
/// catalog, not the raw openai listing with its unimplementable wires.
#[tokio::test]
async fn kind_aware_fetch_feeds_the_picker() {
    if skip() {
        return;
    }
    let models = opaline_providers::registry::fetch_models_for_kind("opencode", "", Some(&key().unwrap()))
        .await
        .expect("kind-aware fetch");
    assert!(models.len() > 20, "picker gets the full implementable catalog");
    assert!(models.iter().any(|m| m == "kimi-k3" || m.contains("deepseek")), "strong chat models present");
    assert!(!models.iter().any(|m| m == "grok-4.7"), "unimplementable wires stay out of the picker");
}
