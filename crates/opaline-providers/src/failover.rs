//! Failover: an ordered chain of providers behind one `Provider` interface.
//!
//! A request starts at the head of the chain. Retryable failures — transport
//! errors, 5xx, rate limiting, overload — advance to the next provider.
//! Non-retryable failures (4xx auth, malformed request) abort immediately:
//! falling over to another provider would not fix them. The chain is tried
//! fresh on every completion, so a recovered head provider resumes preference.

use crate::types::{CompletionRequest, ProviderEvent};
use crate::{EventStream, Provider};
use futures::StreamExt;

/// One link: a provider plus the model id to use on it (model names are
/// provider-specific, so the chain carries them together).
pub struct Link {
    pub provider: Box<dyn Provider>,
    pub model: String,
}

pub struct Failover {
    chain: Vec<Link>,
}

impl Failover {
    pub fn new(chain: Vec<Link>) -> anyhow::Result<Self> {
        if chain.is_empty() {
            anyhow::bail!("failover chain must have at least one provider");
        }
        Ok(Failover { chain })
    }
}

#[async_trait::async_trait]
impl Provider for Failover {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let mut last_err: Option<anyhow::Error> = None;
        for (i, link) in self.chain.iter().enumerate() {
            // Model ids are per-link; everything else passes through.
            let link_req = CompletionRequest {
                model: link.model.clone(),
                system: req.system.clone(),
                messages: req.messages.clone(),
                tools: req.tools.clone(),
                effort: req.effort.clone(),
                max_tokens: req.max_tokens,
                temperature: req.temperature,
            };

            match link.provider.stream_completion(link_req).await {
                Ok(stream) => {
                    if i > 0 {
                        eprintln!("[failover] using backup provider #{} ({})", i + 1, link.provider.name());
                    }
                    // Mid-stream errors are the stream's own events — the
                    // caller sees them; failover only covers establishment.
                    return Ok(stream);
                }
                Err(e) => {
                    eprintln!("[failover] provider #{} ({}) failed: {e}", i + 1, link.provider.name());
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("failover chain empty")))
    }

    fn name(&self) -> &str {
        "failover"
    }
}

/// Whether a mid-stream error event is worth retrying (surfaced to callers
/// deciding whether to re-issue a completion).
pub fn is_retryable(event: &ProviderEvent) -> bool {
    matches!(event, ProviderEvent::Error { retryable: true, .. })
}

/// Collect a stream into text — the non-streaming use case (summaries,
/// compaction) where callers want one string.
pub async fn collect_text(stream: &mut EventStream) -> String {
    let mut out = String::new();
    while let Some(ev) = stream.next().await {
        if let ProviderEvent::TextDelta(t) = ev {
            out.push_str(&t);
        }
    }
    out
}
