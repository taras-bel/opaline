//! Live behavioral tests for the windsurf (server.codeium.com) provider.
//!
//! Gated on WINDSURF_KEY — without it every test skips honestly in 0.00s,
//! so a fast green run is meaningless, same discipline as the desktop live
//! suite. The key is a Devin personal access token (cog_...); the wire is
//! reverse-engineered and undocumented, so these tests double as the tripwire
//! for Cognition changing something under us.

use futures::StreamExt;
use opaline_providers::types::{CompletionRequest, Message, ProviderEvent, ToolSpec};
use opaline_providers::Provider;

fn key() -> Option<String> {
    std::env::var("WINDSURF_KEY").ok().filter(|k| !k.is_empty())
}

fn skip() -> bool {
    if key().is_none() {
        if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
            panic!("OPALINE_LIVE_STRICT=1 but WINDSURF_KEY is not set");
        }
        eprintln!("OPALINE-SKIP: WINDSURF_KEY not set");
        return true;
    }
    false
}

/// The catalog is the account truth — the picker depends on it, and the
/// swe-2 family being enabled is the whole point of this provider.
#[tokio::test]
async fn catalog_lists_enabled_swe2_family() {
    if skip() {
        return;
    }
    let models = opaline_providers::windsurf::list_enabled_models(&key().unwrap(), "https://server.codeium.com")
        .await
        .expect("catalog fetch");
    assert!(!models.is_empty(), "catalog must not be empty for a valid key");
    // The user's actual requirement: the free swe-2.1 family must be there.
    let swe21 = models.iter().filter(|m| m.contains("swe-2-1")).count();
    assert!(swe21 > 0, "expected swe-2-1 family entries, got: {models:?}");
    // Catalog-enabled == chat-available: verified live (swe-1-6 accepts chat
    // while swe-1-6-slow, absent from the catalog, is rejected server-side).
    // So a catalog uid must never carry a "-slow" suffix the cloud retired.
    assert!(
        !models.iter().any(|m| m.ends_with("-slow")),
        "retired -slow variants must not be in the catalog: {models:?}"
    );
}

#[tokio::test]
async fn chat_streams_visible_text_and_done() {
    if skip() {
        return;
    }
    let provider = opaline_providers::Windsurf::new(key().unwrap());
    let models = opaline_providers::windsurf::list_enabled_models(&std::env::var("WINDSURF_KEY").unwrap(), "https://server.codeium.com")
        .await
        .unwrap();
    let model = models
        .iter()
        .find(|m| m.contains("swe-2") && m.contains("medium"))
        .or_else(|| models.iter().find(|m| m.contains("swe-2")))
        .cloned()
        .expect("an swe-2 uid in the catalog");

    let req = CompletionRequest {
        model,
        system: Some("Answer with exactly the word the user asks for, nothing else.".into()),
        messages: vec![Message::user("Reply with the single word: opaline-live-ok")],
        tools: vec![],
        effort: None,
        max_tokens: Some(64),
        temperature: None,
    };
    let mut stream = provider.stream_completion(req).await.expect("stream opens");
    let mut text = String::new();
    let mut saw_done = false;
    let mut saw_usage = false;
    let mut usage_seen = opaline_providers::types::Usage::default();
    while let Some(event) = stream.next().await {
        match event {
            ProviderEvent::TextDelta(delta) => text.push_str(&delta),
            ProviderEvent::Done { .. } => saw_done = true,
            ProviderEvent::Usage(u) => {
                saw_usage = true;
                usage_seen = u;
            }
            ProviderEvent::Error { message, .. } => panic!("stream error: {message}"),
            _ => {}
        }
    }
    assert!(saw_done, "stream must terminate with Done");
    assert!(!text.trim().is_empty(), "visible text must stream, got nothing");
    // Usage frames (#28) exist on the wire; if they ever stop parsing we
    // want the tripwire loud, not silent cost blindness. Real numbers, not
    // the zeroed sentinel — the wire sends two snapshots per completion.
    assert!(saw_usage, "usage stats must arrive with the completion");
    assert!(usage_seen.input > 0, "final usage snapshot must carry real input tokens");
}

/// Tool calling is the agentic path: a tool spec in, a complete tool call
/// out — id, name, and arguments that parse as JSON. Finish reason must be
/// tool_calls, or the runtime can't tell a call turn from a text turn.
#[tokio::test]
async fn tool_call_roundtrip_streams_complete_arguments() {
    if skip() {
        return;
    }
    let api_key = key().unwrap();
    let provider = opaline_providers::Windsurf::new(api_key.clone());
    let models = opaline_providers::windsurf::list_enabled_models(&api_key, "https://server.codeium.com")
        .await
        .unwrap();
    let model = models
        .iter()
        .find(|m| m.contains("swe-2") && m.contains("medium"))
        .or_else(|| models.iter().find(|m| m.contains("swe-2")))
        .cloned()
        .expect("an swe-2 uid");

    let tool = ToolSpec {
        name: "get_weather".into(),
        description: "Get the current weather in a city.".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": { "city": { "type": "string", "description": "The city name" } },
            "required": ["city"]
        }),
    };
    let req = CompletionRequest {
        model,
        system: Some("You must call the get_weather tool to answer. Never answer directly.".into()),
        messages: vec![Message::user("What is the weather in Lisbon?")],
        tools: vec![tool],
        effort: None,
        max_tokens: Some(256),
        temperature: None,
    };
    let mut stream = provider.stream_completion(req).await.expect("stream opens");
    let mut started = false;
    let mut args_json = String::new();
    let mut ended = false;
    let mut stop_reason = String::new();
    while let Some(event) = stream.next().await {
        match event {
            ProviderEvent::ToolCallStart { .. } => started = true,
            ProviderEvent::ToolCallArgsDelta { delta, .. } => args_json.push_str(&delta),
            ProviderEvent::ToolCallEnd { .. } => ended = true,
            ProviderEvent::Done { stop_reason: sr } => stop_reason = sr,
            ProviderEvent::Error { message, .. } => panic!("stream error: {message}"),
            _ => {}
        }
    }
    assert!(started, "model must start a tool call — check the tool-definition wire mapping");
    assert!(ended, "tool call must close cleanly");
    let parsed: serde_json::Value = serde_json::from_str(&args_json)
        .unwrap_or_else(|e| panic!("tool arguments must be valid JSON, got {args_json:?}: {e}"));
    assert!(parsed.get("city").is_some(), "arguments must carry the city field: {parsed}");
    assert_eq!(stop_reason, "tool_calls", "finish reason must map 10 → tool_calls");
}

/// The core agentic loop: turn 1 the model calls a tool, turn 2 it receives
/// the tool result in history and answers with text. If the history mapping
/// (source=4 tool results, tool_call_id correlation, assistant tool_calls
/// replay) is wrong anywhere, this test is where it shows.
#[tokio::test]
async fn two_turn_tool_loop_completes() {
    if skip() {
        return;
    }
    let api_key = key().unwrap();
    let provider = opaline_providers::Windsurf::new(api_key.clone());
    let models = opaline_providers::windsurf::list_enabled_models(&api_key, "https://server.codeium.com")
        .await
        .unwrap();
    let model = models
        .iter()
        .find(|m| m.contains("swe-2") && m.contains("medium"))
        .or_else(|| models.iter().find(|m| m.contains("swe-2")))
        .cloned()
        .expect("an swe-2 uid");

    let tool = ToolSpec {
        name: "get_weather".into(),
        description: "Get the current weather in a city.".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"]
        }),
    };

    // Turn 1: force the call.
    let req = CompletionRequest {
        model: model.clone(),
        system: Some("You must call the get_weather tool to answer. Never answer directly.".into()),
        messages: vec![Message::user("What is the weather in Lisbon?")],
        tools: vec![tool.clone()],
        effort: None,
        max_tokens: Some(256),
        temperature: None,
    };
    let mut stream = provider.stream_completion(req).await.expect("stream opens");
    let mut call_id = String::new();
    let mut call_name = String::new();
    let mut args_json = String::new();
    while let Some(event) = stream.next().await {
        match event {
            ProviderEvent::ToolCallStart { id, name, .. } => {
                call_id = id;
                call_name = name;
            }
            ProviderEvent::ToolCallArgsDelta { delta, .. } => args_json.push_str(&delta),
            ProviderEvent::Error { message, .. } => panic!("turn 1 stream error: {message}"),
            _ => {}
        }
    }
    assert!(!call_id.is_empty(), "turn 1 must produce a tool call");

    // Turn 2: replay history exactly as the runtime builds it — user, the
    // assistant's tool call, the tool result — and expect a text answer.
    let args: serde_json::Value = serde_json::from_str(&args_json).unwrap();
    let history = vec![
        Message::user("What is the weather in Lisbon?"),
        Message {
            role: opaline_providers::types::Role::Assistant,
            parts: vec![opaline_providers::types::Part::ToolCall {
                id: call_id.clone(),
                name: call_name,
                arguments: args,
            }],
        },
        Message::tool_result(&call_id, "{\"temp_c\": 22, \"conditions\": \"sunny\"}", false),
    ];
    let req2 = CompletionRequest {
        model,
        system: Some("You must call the get_weather tool to answer. Never answer directly.".into()),
        messages: history,
        tools: vec![tool],
        effort: None,
        max_tokens: Some(256),
        temperature: None,
    };
    let mut stream2 = provider.stream_completion(req2).await.expect("turn 2 stream opens");
    let mut text = String::new();
    let mut errored = None;
    while let Some(event) = stream2.next().await {
        match event {
            ProviderEvent::TextDelta(delta) => text.push_str(&delta),
            ProviderEvent::Error { message, .. } => errored = Some(message),
            _ => {}
        }
    }
    assert!(errored.is_none(), "turn 2 must not error — history rejected: {errored:?}");
    assert!(
        text.contains("22") || text.to_lowercase().contains("sunny"),
        "turn 2 answer must reflect the tool result, got: {text:?}"
    );
}

/// The exact link the runtime uses: config entry kind → wire_key →
/// registry::build → a working provider. Everything else tests the provider
/// directly; this pins the dispatch itself, including the base_url override
/// semantics (empty means default cloud).
#[tokio::test]
async fn registry_build_dispatch_produces_a_working_provider() {
    if skip() {
        return;
    }
    let provider = opaline_providers::registry::build("windsurf", "", Some(&key().unwrap()))
        .expect("registry must build windsurf from the wire key");
    assert_eq!(provider.name(), "windsurf");
    let req = CompletionRequest {
        model: "swe-2-1-medium".into(),
        system: None,
        messages: vec![Message::user("Reply with the single word: dispatch-ok")],
        tools: vec![],
        effort: None,
        max_tokens: Some(32),
        temperature: None,
    };
    let mut stream = provider.stream_completion(req).await.expect("stream opens");
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        match event {
            ProviderEvent::TextDelta(delta) => text.push_str(&delta),
            ProviderEvent::Error { message, .. } => panic!("dispatch stream error: {message}"),
            _ => {}
        }
    }
    assert!(!text.trim().is_empty(), "registry-built provider must stream text");
}
