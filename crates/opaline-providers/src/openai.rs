//! OpenAI-compatible chat-completions wire protocol.
//!
//! Covers OpenAI itself plus OpenRouter, Ollama, LM Studio, vLLM and
//! llama.cpp's `llama-server` — one protocol, many endpoints. Streaming is
//! server-sent events terminated by `data: [DONE]`; tool calls stream as
//! index-keyed fragments that the receiver stitches back together.

use crate::types::{CompletionRequest, Message, Part, ProviderEvent, Role, Usage};
use async_stream::stream;
use futures::{Stream, StreamExt};
use reqwest::Client;
use serde_json::{json, Value};
use std::pin::Pin;

pub struct OpenAiCompatible {
    client: Client,
    /// e.g. `http://127.0.0.1:8080/v1` or `https://api.openai.com/v1`
    base_url: String,
    api_key: Option<String>,
    /// Extra headers some gateways need (OpenRouter attribution etc).
    extra_headers: Vec<(String, String)>,
}

impl OpenAiCompatible {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        let client = crate::client_builder().build().expect("reqwest client builds");
        OpenAiCompatible {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            extra_headers: Vec::new(),
        }
    }

    pub fn with_header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((key.into(), value.into()));
        self
    }

    /// Serialize the canonical request into chat-completions shape.
    fn body(req: &CompletionRequest) -> Value {
        let mut messages = Vec::new();
        if let Some(system) = &req.system {
            messages.push(json!({"role": "system", "content": system}));
        }
        for m in &req.messages {
            serialize_message(m, &mut messages);
        }
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if !tools.is_empty() {
            body["tools"] = tools.into();
        }
        if let Some(max) = req.max_tokens {
            body["max_tokens"] = max.into();
        }
        if let Some(temp) = req.temperature {
            body["temperature"] = temp.into();
        }
        if let Some(effort) = &req.effort {
            body["reasoning_effort"] = effort.clone().into();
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
            .post(format!("{}/chat/completions", self.base_url))
            .header("content-type", "application/json");
        if let Some(key) = &self.api_key {
            http = http.bearer_auth(key);
        }
        for (k, v) in &self.extra_headers {
            http = http.header(k, v);
        }
        let response = http
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("completion request failed to reach {}: {e}", self.base_url))?;
        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let text = response.text().await.unwrap_or_default();
            return Err(crate::retry::http_status_error(status.as_u16(), &headers, crate::truncate_on_boundary(&text, 500)));
            }

        let mut byte_stream = response.bytes_stream();
        let stream = stream! {
            let mut buf: Vec<u8> = Vec::new();
            let mut open_tools: std::collections::BTreeSet<usize> = Default::default();
            let mut pending_finish: Option<String> = None;
            while let Some(chunk) = byte_stream.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        yield ProviderEvent::Error { message: format!("stream read error: {e}"), retryable: true };
                        return;
                    }
                };
                buf.extend_from_slice(&chunk);
                // SSE events are separated by blank lines — but the spec
                // allows CRLF line endings, and a strict \n\n scan never
                // fires on a \r\n\r\n stream: the buffer grows forever, no
                // event ever parses, the turn hangs until the socket dies.
                // find_event_end accepts both shapes (and mixed streams).
                while let Some(end) = find_event_end(&buf) {
                    let event_bytes: Vec<u8> = buf.drain(..end).collect();
                    // Decoding happens per-EVENT, never per TCP chunk: a
                    // multibyte character split across packets is whole
                    // again by the time its event boundary arrives.
                    let event = String::from_utf8_lossy(&event_bytes);
                    // The spec concatenates multiple data: lines of one
                    // event with \n. OpenAI-family servers send exactly one
                    // data line per event, so the concatenated form IS the
                    // payload in practice; the per-line fallback covers a
                    // server that frames several independent payloads into
                    // one event block.
                    let data_lines: Vec<String> = event
                        .lines()
                        .filter_map(|l| l.strip_prefix("data:").map(|d| d.trim().to_string()))
                        .filter(|d| !d.is_empty())
                        .collect();
                    if data_lines.is_empty() {
                        continue;
                    }
                    let concatenated = data_lines.join("\n");
                    let payloads: Vec<&str> = if concatenated == "[DONE]" || serde_json::from_str::<Value>(&concatenated).is_ok() {
                        vec![concatenated.as_str()]
                    } else {
                        data_lines.iter().map(String::as_str).collect()
                    };
                    for data in payloads {
                        if data == "[DONE]" {
                            // Wire order is: deltas → finish chunk → usage chunk → [DONE].
                            // Emit Done here, once, with the remembered reason — never at
                            // the finish chunk itself, or the usage trailing it is lost.
                            for index in &open_tools {
                                yield ProviderEvent::ToolCallEnd { index: *index };
                            }
                            let reason = pending_finish.clone().unwrap_or_else(|| "stop".into());
                            yield ProviderEvent::Done { stop_reason: reason };
                            return;
                        }
                        let Ok(value) = serde_json::from_str::<Value>(data) else { continue };
                        if let Some(err) = value.get("error") {
                            let msg = err.get("message").and_then(Value::as_str).unwrap_or("unknown provider error");
                            yield ProviderEvent::Error { message: msg.to_string(), retryable: false };
                            continue;
                        }
                        if let Some(usage) = value.get("usage") {
                            yield ProviderEvent::Usage(parse_usage(usage));
                        }
                        let Some(choice) = value
                            .get("choices")
                            .and_then(Value::as_array)
                            .and_then(|c| c.first())
                        else {
                            continue;
                        };
                        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                            pending_finish = Some(reason.to_string());
                            continue;
                        }
                        let Some(delta) = choice.get("delta") else { continue };
                        if let Some(text) = delta.get("content").and_then(Value::as_str) {
                            if !text.is_empty() {
                                yield ProviderEvent::TextDelta(text.to_string());
                            }
                        }
                        // llama.cpp / deepseek style reasoning channel.
                        if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str) {
                            if !reasoning.is_empty() {
                                yield ProviderEvent::ReasoningDelta(reasoning.to_string());
                            }
                        }
                        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                            for call in calls {
                                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                if let Some(function) = call.get("function") {
                                    if let Some(name) = function.get("name").and_then(Value::as_str) {
                                        let id = call.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                                        open_tools.insert(index);
                                        yield ProviderEvent::ToolCallStart { index, id, name: name.to_string() };
                                    }
                                    if let Some(args) = function.get("arguments").and_then(Value::as_str) {
                                        if !args.is_empty() {
                                            yield ProviderEvent::ToolCallArgsDelta { index, delta: args.to_string() };
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // EOF without [DONE]: the socket closed but the completion
            // never terminated cleanly. Partial tool-call arguments used
            // to flow downstream as if complete — the runtime then
            // "recovered" them into an executable shape, which is how a
            // truncated stream became an unintended tool invocation.
            // Finish-without-done is the one tolerant case: the server
            // was sloppy about the sentinel but the generation itself is
            // complete by definition, so nothing can have been lost.
            match pending_finish {
                // finish_reason means the generation itself is complete —
                // tool calls included — so a sloppy server that merely
                // forgot the sentinel loses nothing by closing early.
                Some(reason) => {
                    for index in &open_tools {
                        yield ProviderEvent::ToolCallEnd { index: *index };
                    }
                    yield ProviderEvent::Done { stop_reason: reason };
                }
                // No finish, no sentinel: truncation is unknowable and
                // partial arguments may be mid-token. Error honestly —
                // the runtime discards the partial response and retries
                // instead of executing a truncated call.
                None => {
                    yield ProviderEvent::Error {
                        message: "stream ended without [DONE] or finish_reason — truncated completion, partial output discarded".into(),
                        retryable: true,
                    };
                }
            }
        };
        Ok(Box::pin(stream))
    }
}

/// Find the end of the next complete SSE event in the buffer — the byte
/// position just past the blank-line separator. SSE blank lines come as
/// `\n\n` on LF streams and `\r\n\r\n` on CRLF ones; a `\n` sitting at the
/// very end of the buffer is undecidable (it could start either shape or
/// be ordinary content), so the scan waits for more bytes instead of
/// guessing.
fn find_event_end(buf: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < buf.len() {
        if buf[i] == b'\n' {
            if i + 1 < buf.len() && buf[i + 1] == b'\n' {
                return Some(i + 2);
            }
            if i + 2 < buf.len() && buf[i + 1] == b'\r' && buf[i + 2] == b'\n' {
                return Some(i + 3);
            }
            let undecidable_at_end = i + 1 == buf.len()
                || (buf[i + 1] == b'\r' && i + 2 == buf.len());
            if undecidable_at_end {
                return None;
            }
        }
        i += 1;
    }
    None
}

fn serialize_message(m: &Message, out: &mut Vec<Value>) {
    // Tool results become individual role:"tool" messages.
    for part in &m.parts {
        if let Part::ToolResult { call_id, content, .. } = part {
            out.push(json!({"role": "tool", "tool_call_id": call_id, "content": content}));
        }
    }

    let mut text = String::new();
    let mut tool_calls = Vec::new();
    let mut images = Vec::new();
    for part in &m.parts {
        match part {
            Part::Text { text: t } => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
            Part::ToolCall { id, name, arguments } => {
                tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": serde_json::to_string(arguments).unwrap_or_default(),
                    }
                }));
            }
            Part::Image { mime, data } => {
                images.push(json!({
                    "type": "image_url",
                    "image_url": {"url": format!("data:{mime};base64,{data}")},
                }));
            }
            _ => {}
        }
    }

    match m.role {
        Role::Tool => {}
        Role::System => out.push(json!({"role": "system", "content": text})),
        Role::User => {
            // Vision wire shape: a content array when images ride along,
            // the plain string otherwise — some text-only endpoints reject
            // array content, so the upgrade is strictly need-based.
            if images.is_empty() {
                out.push(json!({"role": "user", "content": text}));
            } else {
                let mut parts = vec![json!({"type": "text", "text": text})];
                parts.extend(images);
                out.push(json!({"role": "user", "content": parts}));
            }
        }
        Role::Assistant => {
            let mut msg = json!({"role": "assistant", "content": text});
            if !tool_calls.is_empty() {
                msg["tool_calls"] = tool_calls.into();
            }
            out.push(msg);
        }
    }
}

fn parse_usage(value: &Value) -> Usage {
    let get = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
    let details = value.get("prompt_tokens_details");
    let cached = details
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // The wire's prompt_tokens INCLUDES cached_tokens; the canonical
    // contract is additive — subtract at the boundary (types.rs).
    Usage {
        input: get("prompt_tokens").saturating_sub(cached),
        output: get("completion_tokens"),
        cache_read: cached,
        cache_write: 0,
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Message;

    #[test]
    fn serializes_tool_turns_into_wire_shape() {
        let mut out = Vec::new();
        serialize_message(
            &Message {
                role: Role::Assistant,
                parts: vec![
                    Part::text("checking"),
                    Part::ToolCall {
                        id: "c1".into(),
                        name: "read_file".into(),
                        arguments: json!({"path": "a.rs"}),
                    },
                ],
            },
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["role"], "assistant");
        assert_eq!(out[0]["tool_calls"][0]["function"]["name"], "read_file");
        assert_eq!(
            out[0]["tool_calls"][0]["function"]["arguments"],
            serde_json::to_string(&json!({"path": "a.rs"})).unwrap()
        );

        let mut out = Vec::new();
        serialize_message(&Message::tool_result("c1", "file body", false), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["role"], "tool");
        assert_eq!(out[0]["tool_call_id"], "c1");
    }

    #[test]
    fn serializes_images_as_content_arrays() {
        let mut out = Vec::new();
        serialize_message(
            &Message::user_with_images("what color", vec![("image/jpeg".into(), "aGVsbG8".into())]),
            &mut out,
        );
        assert_eq!(out.len(), 1);
        let content = &out[0]["content"];
        assert!(content.is_array(), "image messages ride as content arrays: {content}");
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "what color");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(content[1]["image_url"]["url"], "data:image/jpeg;base64,aGVsbG8");
    }

    #[test]
    fn effort_reaches_the_wire_only_when_set() {
        let base = CompletionRequest {
            model: "m".into(),
            system: None,
            messages: vec![],
            tools: vec![],
            effort: None,
            max_tokens: None,
            temperature: None,
        };
        let without = OpenAiCompatible::body(&base);
        assert!(without.get("reasoning_effort").is_none(), "absent means absent — no bogus default");

        let with = OpenAiCompatible::body(&CompletionRequest { effort: Some("low".into()), ..base });
        assert_eq!(with["reasoning_effort"], "low");
    }

    #[test]
    fn parses_usage_with_cache_details() {
        let usage = parse_usage(&json!({
            "prompt_tokens": 100,
            "completion_tokens": 20,
            "prompt_tokens_details": {"cached_tokens": 40}
        }));
        // additive contract: the wire's inclusive 100 becomes 60 uncached
        // input + 40 cache_read — the pair sums back to the wire number
        assert_eq!(usage.input, 60);
        assert_eq!(usage.output, 20);
        assert_eq!(usage.cache_read, 40);
        assert_eq!(usage.input + usage.cache_read, 100, "the wire total is preserved additively");
    }
}
