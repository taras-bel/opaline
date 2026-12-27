//! LLM provider layer: canonical message model plus one wire-protocol
//! adapter per provider family. The layer owns streaming, tool-call framing
//! and usage accounting; it deliberately knows nothing about sessions,
//! permissions or tools beyond their JSON-schema descriptions.

pub mod anthropic;
pub mod windsurf;
pub mod wire;
pub mod failover;
pub mod gemini;
pub mod openai;
pub mod text_tools;
pub mod normalize;
pub mod opencode;
pub mod retry;
pub mod types;

pub use anthropic::Anthropic;
pub use windsurf::Windsurf;
pub use gemini::Gemini;
pub use failover::{Failover, Link};
pub use openai::OpenAiCompatible;
pub use opencode::OpenCode;
pub use normalize::{normalize_for_wire, validate_wire_grammar, WireStrict};
pub use types::{CompletionRequest, Message, Part, ProviderEvent, Role, ToolSpec, Usage};

use futures::Stream;
use std::pin::Pin;

pub type EventStream = Pin<Box<dyn Stream<Item = ProviderEvent> + Send>>;

/// Build a reqwest client with the timeouts this layer considers
/// non-negotiable. Streaming completions must not carry a total timeout —
/// a long generation is legitimate traffic, and reqwest's `timeout()` caps
/// the whole body-read — but CONNECT time is different: a dead or
/// unreachable endpoint must fail in seconds, not when the OS gives up, or
/// a hung connect hangs the agent turn with it. Catalog/ping-style callers
/// should layer their own total timeout on top per request.
pub(crate) fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .pool_idle_timeout(std::time::Duration::from_secs(90))
}

/// Byte-safe truncation for error-path excerpts. The naive `&text[..n]`
/// panics when n lands inside a multibyte character — exactly the kind of
/// content an upstream error body carries (localized messages, utf8 json),
/// and exactly the wrong moment to panic: the original error is lost under
/// the slicing panic. Walk back to a char boundary instead. Single shared
/// copy so no provider re-introduces the naive slice as a "temporary".
pub(crate) fn truncate_on_boundary(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// One provider family behind a uniform streaming interface. Cancellation is
/// dropping the returned stream; providers must not spawn work that outlives
/// it.
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream>;
    fn name(&self) -> &str;
}

/// Blanket forwarding for shared providers: wrappers (WireStrict,
/// Failover) compose over the Arc-owned construction every runtime and
/// test harness actually uses, without forcing an unwrap of the Arc.
#[async_trait::async_trait]
impl<P: Provider + ?Sized> Provider for std::sync::Arc<P> {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        (**self).stream_completion(req).await
    }

    fn name(&self) -> &str {
        (**self).name()
    }
}

#[async_trait::async_trait]
impl Provider for Anthropic {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        Anthropic::stream_completion(self, req).await
    }

    fn name(&self) -> &str {
        "anthropic"
    }
}

#[async_trait::async_trait]
impl Provider for Gemini {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        Gemini::stream_completion(self, req).await
    }

    fn name(&self) -> &str {
        "gemini"
    }
}

#[async_trait::async_trait]
impl Provider for Windsurf {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        Windsurf::stream_completion(self, req).await
    }

    fn name(&self) -> &str {
        "windsurf"
    }
}

#[async_trait::async_trait]
impl Provider for OpenAiCompatible {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        OpenAiCompatible::stream_completion(self, req).await
    }

    fn name(&self) -> &str {
        "openai-compatible"
    }
}
pub mod pricing;

pub mod registry;
