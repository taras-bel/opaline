//! Gemini generateContent wire protocol.
//!
//! Shape differences that matter: roles are `user`/`model`, every message is
//! a parts list, tool use is `functionCall`/`functionResponse` parts, system
//! is `systemInstruction`, and usage arrives as `usageMetadata` on the final
//! chunk of the SSE stream. Function calls do not stream incrementally —
//! they arrive complete in one part — so start and end events emit together.
//!
//! Verification status: serialization unit-tested; live behavior awaits an
//! API key.

use crate::types::{CompletionRequest, Message, Part, ProviderEvent, Role, Usage};
use async_stream::stream;
use futures::{Stream, StreamExt};
use reqwest::Client;
use serde_json::{json, Value};
use std::pin::Pin;

pub struct Gemini {
    client: Client,
    base_url: String,
    api_key: String,
}

impl Gemini {
    pub fn new(api_key: impl Into<String>) -> Self {
        Gemini {
            client: crate::client_builder().build().expect("reqwest client builds"),
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            api_key: api_key.into(),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    #[cfg(test)]
    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    fn body(req: &CompletionRequest) -> Value {
        let contents: Vec<Value> = req.messages.iter().filter_map(serialize_message).collect();
        let mut body = json!({ "contents": contents });
        if let Some(system) = &req.system {
            body["systemInstruction"] = json!({"parts": [{"text": system}]});
        }
        if !req.tools.is_empty() {
            let decls: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    })
                })
                .collect();
            body["tools"] = json!([{"functionDeclarations": decls}]);
        }
        if req.temperature.is_some() || req.max_tokens.is_some() {
            let mut config = json!({});
            if let Some(temp) = req.temperature {
                config["temperature"] = json!(temp);
            }
            if let Some(max) = req.max_tokens {
                // Gemini names the completion budget maxOutputTokens —
                // without it the request's max_tokens silently died here.
                config["maxOutputTokens"] = json!(max);
            }
            body["generationConfig"] = config;
        }
        body
    }

    pub async fn stream_completion(
        &self,
        req: CompletionRequest,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = ProviderEvent> + Send>>> {
        let body = Self::body(&req);
        let url = format!(
            "{}/models/{}:streamGenerateContent?alt=sse",
            self.base_url, req.model
        );
        let response = self
            .client
            .post(url)
            .header("x-goog-api-key", &self.api_key)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("gemini request failed: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let text = response.text().await.unwrap_or_default();
            return Err(crate::retry::http_status_error(status.as_u16(), &headers, crate::truncate_on_boundary(&text, 500)));
            }

        let mut byte_stream = response.bytes_stream();
        let stream = stream! {
            let mut buf: Vec<u8> = Vec::new();
            let mut call_index = 0usize;
            let mut saw_done = false;
            while let Some(chunk) = byte_stream.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        yield ProviderEvent::Error { message: format!("stream read error: {e}"), retryable: true };
                        return;
                    }
                };
                buf.extend_from_slice(&chunk);
                while let Some(end) = crate::openai::find_event_end(&buf) {
                    let event_bytes: Vec<u8> = buf.drain(..end).collect();
                    let event_text = String::from_utf8_lossy(&event_bytes);
                    for line in event_text.lines() {
                        let Some(data) = line.strip_prefix("data:") else { continue };
                        let data = data.trim();
                        let Ok(value) = serde_json::from_str::<Value>(data) else { continue };
                        if let Some(err) = value.get("error") {
                            let msg = err.get("message").and_then(Value::as_str).unwrap_or("gemini error");
                            let retryable = matches!(err.get("status").and_then(Value::as_str), Some("UNAVAILABLE") | Some("RESOURCE_EXHAUSTED"));
                            yield ProviderEvent::Error { message: msg.to_string(), retryable };
                            continue;
                        }
                        if let Some(usage) = value.get("usageMetadata") {
                            // promptTokenCount includes the cached portion
                            // on this wire too — subtract for the additive
                            // contract (types.rs).
                            let prompt = usage.get("promptTokenCount").and_then(Value::as_u64).unwrap_or(0);
                            let cached = usage.get("cachedContentTokenCount").and_then(Value::as_u64).unwrap_or(0);
                            yield ProviderEvent::Usage(Usage {
                                input: prompt.saturating_sub(cached),
                                output: usage.get("candidatesTokenCount").and_then(Value::as_u64).unwrap_or(0)
                                    + usage.get("thoughtsTokenCount").and_then(Value::as_u64).unwrap_or(0),
                                cache_read: cached,
                                cache_write: 0,
                            });
                        }
                        let Some(candidate) = value.get("candidates").and_then(Value::as_array).and_then(|c| c.first()) else { continue };
                        if let Some(parts) = candidate.pointer("/content/parts").and_then(Value::as_array) {
                            for part in parts {
                                if let Some(text) = part.get("text").and_then(Value::as_str) {
                                    if part.get("thought").and_then(Value::as_bool).unwrap_or(false) {
                                        yield ProviderEvent::ReasoningDelta(text.to_string());
                                    } else {
                                        yield ProviderEvent::TextDelta(text.to_string());
                                    }
                                }
                                if let Some(call) = part.get("functionCall") {
                                    let name = call.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                                    // Gemini ids are absent — synthesize a stable one.
                                    let id = format!("gemini-call-{call_index}");
                                    let args = call.get("args").cloned().unwrap_or(json!({}));
                                    let args_str = serde_json::to_string(&args).unwrap_or_default();
                                    yield ProviderEvent::ToolCallStart { index: call_index, id, name };
                                    if !args_str.is_empty() && args_str != "{}" {
                                        yield ProviderEvent::ToolCallArgsDelta { index: call_index, delta: args_str };
                                    }
                                    yield ProviderEvent::ToolCallEnd { index: call_index };
                                    call_index += 1;
                                }
                            }
                        }
                        if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
                            saw_done = true;
                            yield ProviderEvent::Done { stop_reason: reason.to_string() };
                        }
                    }
                }
            }
            // EOF without a finishReason is a TRUNCATED stream, not a
            // successful stop: the wire ended mid-answer and nothing here
            // can tell how much was lost. Persisting the partial text as
            // a completed turn is the O1-04 failure class — surface the
            // truncation as a retryable error instead, exactly like a
            // read error above.
            if !saw_done {
                yield ProviderEvent::Error {
                    message: "gemini stream ended without a finishReason — the response is truncated, not complete".into(),
                    retryable: true,
                };
            }
        };
        Ok(Box::pin(stream))
    }
}

fn serialize_message(m: &Message) -> Option<Value> {
    let role = match m.role {
        Role::System => return None,
        Role::User | Role::Tool => "user",
        Role::Assistant => "model",
    };
    let mut parts: Vec<Value> = Vec::new();
    for part in &m.parts {
        match part {
            Part::Text { text } => parts.push(json!({"text": text})),
            Part::ToolCall { name, arguments, .. } => {
                parts.push(json!({"functionCall": {"name": name, "args": arguments}}));
            }
            Part::ToolResult { call_id, content, .. } => {
                // functionResponse keys by the call's function name, but the
                // canonical model only carries the id — the runtime records
                // ids of the form the adapter can correlate when needed.
                // Gemini tolerates any stable name here as long as pairing
                // is consistent within the conversation.
                parts.push(json!({
                    "functionResponse": {
                        "name": call_id,
                        "response": {"result": content},
                    }
                }));
            }
            Part::Image { mime, data } => {
                parts.push(json!({"inlineData": {"mimeType": mime, "data": data}}));
            }
            Part::Reasoning { .. } => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(json!({"role": role, "parts": parts}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_maps_to_model_role() {
        let m = Message::assistant_text("hi");
        let wire = serialize_message(&m).unwrap();
        assert_eq!(wire["role"], "model");
        assert_eq!(wire["parts"][0]["text"], "hi");
    }

    #[test]
    fn tool_calls_become_function_call_parts() {
        let m = Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { id: "x".into(), name: "read_file".into(), arguments: json!({"path": "a"}) }],
        };
        let wire = serialize_message(&m).unwrap();
        assert_eq!(wire["parts"][0]["functionCall"]["name"], "read_file");
        assert_eq!(wire["parts"][0]["functionCall"]["args"]["path"], "a");
    }

    #[test]
    fn with_base_url_overrides_default_and_trims_trailing_slash() {
        let provider = Gemini::new("k").with_base_url("https://gemini.example/v1beta/");
        assert_eq!(provider.base_url, "https://gemini.example/v1beta");
    }

    #[test]
    fn body_lifts_system_instruction() {
        let req = CompletionRequest {
            model: "gemini-test".into(),
            system: Some("be brief".into()),
            messages: vec![Message::user("hi")],
            ..Default::default()
        };
        let body = Gemini::body(&req);
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be brief");
    }
}
