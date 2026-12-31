//! Anthropic Messages wire protocol.
//!
//! Differences from the OpenAI shape that matter here: system is a top-level
//! string, `max_tokens` is required, tool results travel as `tool_result`
//! blocks inside user messages, and streaming arrives as typed SSE events
//! (`content_block_delta` carrying text or partial JSON). Usage is split
//! across `message_start` (input) and `message_delta` (output).
//!
//! Verification status: serialization logic is unit-tested; live behavior
//! awaits an API key — see docs/AGENTIC-APP.md M1 acceptance.

use crate::types::{CompletionRequest, Message, Part, ProviderEvent, Role, Usage};
use async_stream::stream;
use futures::{Stream, StreamExt};
use reqwest::Client;
use serde_json::{json, Value};
use std::pin::Pin;

pub struct Anthropic {
    client: Client,
    base_url: String,
    api_key: String,
    version: String,
    extra_headers: Vec<(String, String)>,
}

impl Anthropic {
    pub fn new(api_key: impl Into<String>) -> Self {
        Anthropic {
            client: crate::client_builder().build().expect("reqwest client builds"),
            base_url: "https://api.anthropic.com/v1".into(),
            api_key: api_key.into(),
            version: "2023-06-01".into(),
            extra_headers: Vec::new(),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Gateways fronting the messages wire sometimes need their own headers
    /// on top of the anthropic ones — opencode's session affinity is one.
    pub fn with_header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((key.into(), value.into()));
        self
    }

    #[cfg(test)]
    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    fn body(req: &CompletionRequest) -> Value {
        // Anthropic requires alternating roles AND every tool_result of a
        // batch packed into the FIRST user message after the tool_use —
        // one canonical Role::Tool message per result would emit one user
        // wire message PER RESULT, which is neither alternating nor packed.
        // Normalization (normalize_for_wire) guarantees the results sit
        // contiguously with any trailing user note right behind them, so
        // merging consecutive same-role wire messages yields exactly the
        // shape the API demands: tool_result blocks first, text after.
        let serialized: Vec<Value> = req.messages.iter().filter_map(serialize_message).collect();
        let mut messages: Vec<Value> = Vec::with_capacity(serialized.len());
        for msg in serialized {
            let role = msg["role"].as_str().unwrap_or("").to_string();
            if let Some(last) = messages.last_mut() {
                if last["role"].as_str() == Some(role.as_str()) {
                    let mut incoming = msg["content"].as_array().cloned().unwrap_or_default();
                    if let Some(existing) = last["content"].as_array_mut() {
                        existing.append(&mut incoming);
                        continue;
                    }
                }
            }
            messages.push(msg);
        }
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "max_tokens": req.max_tokens.unwrap_or(8192),
            "stream": true,
        });
        if let Some(system) = &req.system {
            body["system"] = system.clone().into();
        }
        if !tools.is_empty() {
            body["tools"] = tools.into();
        }
        // Effort → extended-thinking budget (O4-02). The mapping numbers
        // are judgment calls pinned in one place: Anthropic's floor is
        // 1024 budget tokens, and max_tokens must EXCEED the budget or
        // the API rejects the request outright — so the floor moves with
        // the budget, never silently below it.
        let thinking_budget = req.effort.as_deref().map(|e| match e {
            "low" => 2048u32,
            "high" => 32_000,
            // medium and every unknown spelling land here — an effort the
            // user set must do something, never silently nothing.
            _ => 10_000,
        });
        if let Some(budget) = thinking_budget {
            body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
            let floor = budget + 1024;
            let current = body["max_tokens"].as_u64().unwrap_or(0) as u32;
            if current < floor {
                body["max_tokens"] = json!(floor);
            }
            // Extended thinking is incompatible with temperature on this
            // wire — the API hard-errors when both ride, and thinking is
            // the setting the user explicitly asked for.
            body.as_object_mut().map(|o| o.remove("temperature"));
        } else if let Some(temp) = req.temperature {
            body["temperature"] = temp.into();
        }
        body
    }

    pub async fn stream_completion(
        &self,
        req: CompletionRequest,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = ProviderEvent> + Send>>> {
        let body = Self::body(&req);
        let mut http = self
            .client
            .post(format!("{}/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", &self.version)
            .header("content-type", "application/json");
        for (k, v) in &self.extra_headers {
            http = http.header(k, v);
        }
        let response = http
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("anthropic request failed: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let text = response.text().await.unwrap_or_default();
            return Err(crate::retry::http_status_error(status.as_u16(), &headers, crate::truncate_on_boundary(&text, 500)));
            }

        let mut byte_stream = response.bytes_stream();
        let stream = stream! {
            // Strict Anthropic SSE codec (O4-07). Frame parsing is
            // line-oriented: lines end at \n with an optional \r stripped,
            // a blank line terminates the frame, multiple `data:` lines
            // concatenate with \n per the SSE spec, and `:`-prefixed
            // comment lines (keep-alive pings) are ignored. The previous
            // windows(2) `\n\n` splitter silently died on CRLF servers
            // and overwrote multi-line data.
            let mut buf: Vec<u8> = Vec::new();
            let mut frame_lines: Vec<String> = Vec::new();
            // Block bookkeeping: which indexes are tool_use — ToolCallEnd
            // fires only for them (text/thinking blocks get none).
            let mut tool_blocks: std::collections::HashSet<usize> = std::collections::HashSet::new();
            let mut input_usage = 0u64;
            let mut cache_read = 0u64;
            let mut cache_write = 0u64;
            let mut output_usage = 0u64;
            let mut usage_emitted = false;
            let mut saw_message_stop = false;
            // The stop_reason arrives on message_delta, the completion end
            // on message_stop — keep the reason for the Done that the spec
            // pairs with it.
            let mut stop_reason: Option<String> = None;

            macro_rules! handle_frame {
                ($lines:expr) => {{
                    let mut event_type = "";
                    let mut data_parts: Vec<&str> = Vec::new();
                    for line in $lines.iter() {
                        if line.starts_with(':') {
                            continue; // comment / keep-alive ping
                        }
                        if let Some(t) = line.strip_prefix("event:") {
                            event_type = t.trim();
                        } else if let Some(d) = line.strip_prefix("data:") {
                            // strip exactly one leading space per SSE spec,
                            // not arbitrary whitespace
                            data_parts.push(d.strip_prefix(' ').unwrap_or(d));
                        }
                    }
                    if data_parts.is_empty() {
                        continue;
                    }
                    let data = data_parts.join("\n");
                    let Ok(value) = serde_json::from_str::<Value>(&data) else { continue };
                    match event_type {
                        "message_start" => {
                            if let Some(u) = value.pointer("/message/usage") {
                                input_usage = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                                cache_read = u.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0);
                                cache_write = u.get("cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0);
                            }
                        }
                        "content_block_start" => {
                            if let Some(block) = value.get("content_block") {
                                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                                    tool_blocks.insert(index);
                                    let id = block.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                                    let name = block.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                                    yield ProviderEvent::ToolCallStart { index, id, name };
                                }
                            }
                        }
                        "content_block_delta" => {
                            if let Some(delta) = value.get("delta") {
                                match delta.get("type").and_then(Value::as_str) {
                                    Some("text_delta") => {
                                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                            yield ProviderEvent::TextDelta(text.to_string());
                                        }
                                    }
                                    Some("input_json_delta") => {
                                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                                            yield ProviderEvent::ToolCallArgsDelta {
                                                index: value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize,
                                                delta: partial.to_string(),
                                            };
                                        }
                                    }
                                    Some("thinking_delta") => {
                                        if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                                            yield ProviderEvent::ReasoningDelta(text.to_string());
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "content_block_stop" => {
                            let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                            // Only tool blocks produce ToolCallEnd — text and
                            // thinking blocks have no tool lifecycle to close,
                            // and emitting one plants a phantom call in the
                            // assembler downstream.
                            if tool_blocks.remove(&index) {
                                yield ProviderEvent::ToolCallEnd { index };
                            }
                        }
                        "message_delta" => {
                            // output_tokens accumulate across deltas — the
                            // last value is the total, never a sum of parts.
                            if let Some(o) = value.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                                output_usage = o;
                            }
                            if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                                stop_reason = Some(reason.to_string());
                            }
                        }
                        "message_stop" => {
                            saw_message_stop = true;
                            if !usage_emitted {
                                usage_emitted = true;
                                // Anthropic's input_tokens EXCLUDES cache
                                // reads/writes — already the additive
                                // contract, pass through unchanged.
                                yield ProviderEvent::Usage(Usage {
                                    input: input_usage,
                                    output: output_usage,
                                    cache_read,
                                    cache_write,
                                });
                            }
                            yield ProviderEvent::Done {
                                stop_reason: stop_reason.clone().unwrap_or_else(|| "end_turn".into()),
                            };
                        }
                        "error" => {
                            let msg = value.pointer("/error/message").and_then(Value::as_str).unwrap_or("anthropic stream error");
                            let etype = value.pointer("/error/type").and_then(Value::as_str).unwrap_or("");
                            let retryable = matches!(etype, "overloaded_error" | "api_error");
                            yield ProviderEvent::Error { message: msg.to_string(), retryable };
                        }
                        _ => {}
                    }
                }};
            }

            let mut stream_broken = false;
            'pump: while let Some(chunk) = byte_stream.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        yield ProviderEvent::Error { message: format!("stream read error: {e}"), retryable: true };
                        stream_broken = true;
                        break 'pump;
                    }
                };
                buf.extend_from_slice(&chunk);
                // Drain complete lines; a line is complete at \n. UTF-8
                // safety: multi-byte characters never contain a \n byte,
                // so splitting on raw bytes and validating per line is
                // correct even when a chunk cuts a character in half.
                while let Some(nl) = buf.iter().position(|b| *b == b'\n') {
                    let line_bytes: Vec<u8> = buf.drain(..=nl).collect();
                    let line = String::from_utf8_lossy(&line_bytes);
                    let line = line.trim_end_matches('\n').trim_end_matches('\r').to_string();
                    if line.is_empty() {
                        // frame boundary
                        if !frame_lines.is_empty() {
                            let lines = std::mem::take(&mut frame_lines);
                            handle_frame!(lines);
                        }
                    } else {
                        frame_lines.push(line);
                    }
                }
            }

            // Stream end honesty (O4-07): message_stop is the only valid
            // finish. EOF after it is clean; EOF WITHOUT it — tcp cut,
            // proxy timeout, server crash — is an error, never a silent
            // success. A mid-frame corpse in the buffer is the same cut.
            if !stream_broken && !saw_message_stop {
                yield ProviderEvent::Error {
                    message: "stream ended before message_stop".into(),
                    retryable: true,
                };
            }
        };
        Ok(Box::pin(stream))
    }
}

/// Serialize one canonical message into Anthropic shape — or None when the
/// message carries nothing representable. Tool results are grouped into
/// user messages as tool_result blocks.
fn serialize_message(m: &Message) -> Option<Value> {
    let role = match m.role {
        Role::System => return None, // system is a top-level param in this wire
        Role::User | Role::Tool => "user",
        Role::Assistant => "assistant",
    };
    let mut blocks: Vec<Value> = Vec::new();
    for part in &m.parts {
        match part {
            Part::Text { text } => blocks.push(json!({"type": "text", "text": text})),
            Part::ToolCall { id, name, arguments } => {
                blocks.push(json!({"type": "tool_use", "id": id, "name": name, "input": arguments}));
            }
            Part::ToolResult { call_id, content, is_error } => {
                blocks.push(json!({
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": content,
                    "is_error": is_error,
                }));
            }
            Part::Image { mime, data } => {
                blocks.push(json!({
                    "type": "image",
                    "source": {"type": "base64", "media_type": mime, "data": data},
                }));
            }
            // Reasoning never re-enters the wire: extended-thinking blocks
            // are signature-bearing, and opaline's canonical history does
            // not preserve signatures — re-sending stripped or modified
            // thinking is exactly what Anthropic rejects. Dropping them is
            // the documented honest degradation (O4-02): thinking still
            // happens server-side per turn, it simply does not round-trip,
            // which is legal outside strict tool-loop verification.
            Part::Reasoning { .. } => {}
        }
    }
    if blocks.is_empty() {
        return None;
    }
    Some(json!({"role": role, "content": blocks}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_tool_calls_become_tool_use_blocks() {
        let m = Message {
            role: Role::Assistant,
            parts: vec![
                Part::text("checking"),
                Part::ToolCall { id: "t1".into(), name: "read_file".into(), arguments: json!({"path": "x"}) },
            ],
        };
        let wire = serialize_message(&m).unwrap();
        assert_eq!(wire["role"], "assistant");
        assert_eq!(wire["content"][0]["type"], "text");
        assert_eq!(wire["content"][1]["type"], "tool_use");
        assert_eq!(wire["content"][1]["input"]["path"], "x");
    }

    #[test]
    fn tool_results_become_user_tool_result_blocks() {
        let m = Message::tool_result("t1", "file body", false);
        let wire = serialize_message(&m).unwrap();
        assert_eq!(wire["role"], "user");
        assert_eq!(wire["content"][0]["type"], "tool_result");
        assert_eq!(wire["content"][0]["tool_use_id"], "t1");
    }

    #[test]
    fn system_messages_are_dropped_from_the_message_list() {
        let m = Message { role: Role::System, parts: vec![Part::text("sys")] };
        assert!(serialize_message(&m).is_none());
    }

    #[test]
    fn with_base_url_overrides_default_and_trims_trailing_slash() {
        let provider = Anthropic::new("k").with_base_url("https://api.z.ai/api/anthropic/");
        assert_eq!(provider.base_url, "https://api.z.ai/api/anthropic");
    }

    #[test]
    fn body_requires_max_tokens_and_lifts_system() {
        let req = CompletionRequest {
            model: "claude-test".into(),
            system: Some("be brief".into()),
            messages: vec![Message::user("hi")],
            ..Default::default()
        };
        let body = Anthropic::body(&req);
        assert_eq!(body["system"], "be brief");
        assert!(body["max_tokens"].as_u64().unwrap() > 0);
        assert_eq!(body["stream"], true);
    }

    fn body_req() -> CompletionRequest {
        CompletionRequest {
            model: "claude-test".into(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            effort: None,
            max_tokens: None,
            temperature: None,
        }
    }

    #[test]
    fn effort_becomes_thinking_budget_with_max_tokens_floor() {
        let low = Anthropic::body(&CompletionRequest { effort: Some("low".into()), ..body_req() });
        assert_eq!(low["thinking"]["type"], "enabled");
        assert_eq!(low["thinking"]["budget_tokens"], 2048);
        assert!(low["max_tokens"].as_u64().unwrap() >= 2048 + 1024, "floor clears the budget");

        let high = Anthropic::body(&CompletionRequest { effort: Some("high".into()), ..body_req() });
        assert_eq!(high["thinking"]["budget_tokens"], 32_000);
        assert!(high["max_tokens"].as_u64().unwrap() >= 33_024, "the default 8192 widened past the budget");

        // unrecognized effort still does something — never silent nothing
        let odd = Anthropic::body(&CompletionRequest { effort: Some("xmedium".into()), ..body_req() });
        assert_eq!(odd["thinking"]["budget_tokens"], 10_000);

        // explicit max_tokens wins when it already clears the budget
        let explicit = Anthropic::body(&CompletionRequest {
            effort: Some("low".into()),
            max_tokens: Some(20_000),
            ..body_req()
        });
        assert_eq!(explicit["max_tokens"], 20_000);
    }

    #[test]
    fn temperature_drops_when_thinking_enabled() {
        let body = Anthropic::body(&CompletionRequest {
            effort: Some("low".into()),
            temperature: Some(0.7),
            ..body_req()
        });
        assert!(body.get("temperature").is_none(), "thinking+temperature 400s on this wire");

        // without effort temperature rides normally
        let plain = Anthropic::body(&CompletionRequest { temperature: Some(0.7), ..body_req() });
        assert!((plain["temperature"].as_f64().unwrap() - 0.7).abs() < 0.001);
        assert!(plain.get("thinking").is_none(), "no bogus thinking default");
    }


    /// O4-02 regression lock: consecutive user-role canonical messages —
    /// a tool_result followed by harness text notes — must glue into ONE
    /// wire user message with tool_result blocks first. Anthropic demands
    /// alternating roles; unglued consecutive user messages are a 400.
    #[test]
    fn consecutive_user_messages_merge_with_results_first() {
        let req = CompletionRequest {
            model: "claude-test".into(),
            system: None,
            messages: vec![
                Message::user("do it"),
                Message {
                    role: Role::Assistant,
                    parts: vec![Part::ToolCall { id: "t1".into(), name: "read_file".into(), arguments: json!({}) }],
                },
                Message::tool_result("t1", "file body", false),
                Message::user("[produced by read_file] image follows"),
            ],
            ..Default::default()
        };
        let body = Anthropic::body(&req);
        let wire = body["messages"].as_array().unwrap();
        // user, assistant, ONE merged user — never two consecutive users.
        assert_eq!(wire.len(), 3, "consecutive user messages must merge: {wire:?}");
        for pair in wire.windows(2) {
            assert_ne!(pair[0]["role"], pair[1]["role"], "strict alternation: {wire:?}");
        }
        let merged = &wire[2]["content"].as_array().unwrap();
        assert_eq!(merged[0]["type"], "tool_result", "tool results lead the merged block");
        assert_eq!(merged[1]["type"], "text", "the trailing note follows the results");
    }

}
