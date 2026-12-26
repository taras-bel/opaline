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
        if let Some(temp) = req.temperature {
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
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("anthropic completion failed with {status}: {}", crate::truncate_on_boundary(&text, 500));
        }

        let mut byte_stream = response.bytes_stream();
        let stream = stream! {
            let mut buf: Vec<u8> = Vec::new();
            // Anthropic streaming state: blocks indexed, input usage arrives
            // first, output usage at the end.
            let mut block_index = 0usize;
            let mut input_usage = 0u64;
            let mut cache_read = 0u64;
            let mut cache_write = 0u64;
            while let Some(chunk) = byte_stream.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        yield ProviderEvent::Error { message: format!("stream read error: {e}"), retryable: true };
                        return;
                    }
                };
                buf.extend_from_slice(&chunk);
                while let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
                    let event_bytes: Vec<u8> = buf.drain(..pos + 2).collect();
                    let event_text = String::from_utf8_lossy(&event_bytes);
                    let mut event_type = "";
                    let mut data = "";
                    for line in event_text.lines() {
                        if let Some(t) = line.strip_prefix("event:") {
                            event_type = t.trim();
                        } else if let Some(d) = line.strip_prefix("data:") {
                            data = d.trim();
                        }
                    }
                    if data.is_empty() {
                        continue;
                    }
                    let Ok(value) = serde_json::from_str::<Value>(data) else { continue };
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
                                block_index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                                    let id = block.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                                    let name = block.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                                    yield ProviderEvent::ToolCallStart { index: block_index, id, name };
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
                            yield ProviderEvent::ToolCallEnd { index };
                        }
                        "message_delta" => {
                            let output = value.pointer("/usage/output_tokens").and_then(Value::as_u64).unwrap_or(0);
                            yield ProviderEvent::Usage(Usage {
                                input: input_usage,
                                output,
                                cache_read,
                                cache_write,
                            });
                            if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                                yield ProviderEvent::Done { stop_reason: reason.to_string() };
                            }
                        }
                        "error" => {
                            let msg = value.pointer("/error/message").and_then(Value::as_str).unwrap_or("anthropic stream error");
                            // 529/overloaded and 5xx are retryable; the wire
                            // carries the type in error.type.
                            let etype = value.pointer("/error/type").and_then(Value::as_str).unwrap_or("");
                            let retryable = matches!(etype, "overloaded_error" | "api_error");
                            yield ProviderEvent::Error { message: msg.to_string(), retryable };
                        }
                        _ => {}
                    }
                }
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
}
