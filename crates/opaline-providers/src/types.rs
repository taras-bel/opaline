//! Canonical message model shared by all wire protocols.
//!
//! Each protocol adapter serializes this model into its own shape (OpenAI
//! chat completions, Anthropic messages, Gemini contents). Parsing is
//! deliberately lenient: unknown fields are ignored because providers add
//! fields without breaking clients.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    /// Tool results travel as their own role in the canonical model; adapters
    /// map them to whatever the wire shape needs (role:"tool" messages in
    /// OpenAI, tool_result blocks in Anthropic).
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    Reasoning { text: String },
    ToolCall { id: String, name: String, arguments: serde_json::Value },
    ToolResult { call_id: String, content: String, #[serde(default)] is_error: bool },
    Image {
        mime: String,
        /// Base64 payload without a data-url prefix.
        data: String,
    },
}

impl Part {
    pub fn text(text: impl Into<String>) -> Self {
        Part::Text { text: text.into() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Message { role: Role::User, parts: vec![Part::text(text)] }
    }

    /// A user message with images attached — vision models read them,
    /// text-only endpoints never see the array shape (wire adapters decide).
    pub fn user_with_images(text: impl Into<String>, images: Vec<(String, String)>) -> Self {
        let mut parts: Vec<Part> = images
            .into_iter()
            .map(|(mime, data)| Part::Image { mime, data })
            .collect();
        parts.push(Part::text(text));
        Message { role: Role::User, parts }
    }

    pub fn assistant_text(text: impl Into<String>) -> Self {
        Message { role: Role::Assistant, parts: vec![Part::text(text)] }
    }

    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>, is_error: bool) -> Self {
        Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult {
                call_id: call_id.into(),
                content: content.into(),
                is_error,
            }],
        }
    }
}

/// One tool the model may call, described with a JSON Schema for its
/// arguments object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, Default)]
pub struct CompletionRequest {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    /// Reasoning effort hint where the wire supports it.
    pub effort: Option<String>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
}

/// Token usage of one completion, in the provider's own counting.
///
/// CANONICAL CONTRACT (O4-07): `input` is ONLY the uncached input — the
/// three fields `input` + `cache_read` + `cache_write` are additive and
/// never overlap. Providers whose wire reports input inclusive of cache
/// (OpenAI `prompt_tokens` includes `cached_tokens`; Gemini likewise)
/// subtract at the codec boundary: `input = prompt - cached`,
/// `cache_read = cached`. Providers reporting them apart (Anthropic)
/// pass through unchanged. Anything serializing usage back onto an
/// external wire must re-ADD the cache fields — the external convention
/// is inclusive, ours is additive, and confusing the two either
/// double-counts the cache or zeroes real cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Uncached input tokens ONLY — never includes cache_read/cache_write.
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// Streaming events of one completion. `TextDelta`/`ReasoningDelta` are
/// incremental; tool calls arrive as start/delta/end triples because the
/// arguments stream as JSON fragments.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallStart { index: usize, id: String, name: String },
    ToolCallArgsDelta { index: usize, delta: String },
    ToolCallEnd { index: usize },
    Usage(Usage),
    Done { stop_reason: String },
    Error { message: String, retryable: bool },
}
