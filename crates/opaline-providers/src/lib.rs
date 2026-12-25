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
pub mod opencode;
pub mod types;

pub use anthropic::Anthropic;
pub use windsurf::Windsurf;
pub use gemini::Gemini;
pub use failover::{Failover, Link};
pub use openai::OpenAiCompatible;
pub use opencode::OpenCode;
pub use types::{CompletionRequest, Message, Part, ProviderEvent, Role, ToolSpec, Usage};

use futures::Stream;
use std::pin::Pin;

pub type EventStream = Pin<Box<dyn Stream<Item = ProviderEvent> + Send>>;

/// One provider family behind a uniform streaming interface. Cancellation is
/// dropping the returned stream; providers must not spawn work that outlives
/// it.
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream>;
    fn name(&self) -> &str;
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
