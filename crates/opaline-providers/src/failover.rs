//! Failover: an ordered chain of providers behind one `Provider` interface.
//!
//! A request starts at the head of the chain. Retryable establishment
//! failures — transport errors, 5xx, 429 rate limiting — advance to the
//! next provider. Client errors (400/401/403/404) abort immediately:
//! falling over to another provider cannot fix a malformed request or a
//! dead key, and trying anyway burns the backup's quota on the same
//! guaranteed failure. The chain is tried fresh on every completion, so
//! a recovered head provider resumes preference.
//!
//! Deliberately absent: mid-stream failover. Once a provider has emitted
//! content bytes the completion is inherently non-idempotent — retrying
//! it elsewhere would duplicate tool executions and spend double. The
//! agent loop's own retry machinery owns mid-stream recovery.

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

/// Establishment-failure classification driving the advance decision.
/// Providers bail with anyhow errors whose messages carry the HTTP status
/// in one consistent shape ("failed with 401"/"status 503"); transport
/// failures carry none. Parsing our own consistent format is honest when
/// pinned by tests — the structured-error rewrite is the documented larger
/// sweep, and this seam is exactly where it lands later.
#[derive(Debug, PartialEq)]
enum Failure {
    /// 429/5xx/transport — the next provider might genuinely answer.
    Retryable,
    /// 400/401/403/404 and other 4xx — no provider can fix this request.
    Fatal,
}

fn classify(err: &anyhow::Error) -> Failure {
    // Structured first: opaline's own providers carry HttpStatusError with
    // the real status, so classification never depends on message wording.
    // The message-parse fallback remains for foreign errors (transport
    // failures from deep in reqwest/hyper carry no status at all).
    if let Some((status, _)) = crate::retry::status_details(err) {
        return match status {
            429 => Failure::Retryable,
            s if (500..=599).contains(&s) => Failure::Retryable,
            s if (400..=499).contains(&s) => Failure::Fatal,
            _ => Failure::Fatal,
        };
    }
    let msg = err.to_string();
    // extract the first 3-digit status-looking number in the message
    let status = msg
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| s.len() == 3)
        .filter_map(|s| s.parse::<u16>().ok())
        .find(|c| (100..=599).contains(c));
    match status {
        Some(429) => Failure::Retryable,
        Some(s) if (500..=599).contains(&s) => Failure::Retryable,
        Some(s) if (400..=499).contains(&s) => Failure::Fatal,
        // no status at all: connect refused, dns, tls, timeout — transport
        None => Failure::Retryable,
        // 1xx/2xx/3xx in an error message are not errors we understand —
        // treat as fatal rather than cascade the confusion downstream
        Some(_) => Failure::Fatal,
    }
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
            // An empty link model inherits the request's — the primary
            // link's semantics, since the session's chosen model belongs
            // to the primary provider. Fallback links carry their own
            // explicit models: ids are provider-specific and guessing a
            // translation would be a lie.
            let model = if link.model.is_empty() { req.model.clone() } else { link.model.clone() };
            let link_req = CompletionRequest {
                model,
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
                    return Ok(stream);
                }
                Err(e) => {
                    if classify(&e) == Failure::Fatal {
                        // Auth and malformed-request failures cannot be
                        // fixed by a different upstream — surface as-is,
                        // do not burn the backup's quota proving it.
                        return Err(e);
                    }
                    eprintln!("[failover] provider #{} ({}) failed retryably: {e}", i + 1, link.provider.name());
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

/// The inherit semantic, pinned: an empty link model passes the
/// request's model through untouched.
#[cfg(test)]
mod inherit_tests {
    use super::*;
    use crate::types::Message;
    use std::sync::{Arc, Mutex};

    struct ModelProbe {
        seen: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl Provider for ModelProbe {
        async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
            self.seen.lock().unwrap().push(req.model.clone());
            // Fail retryably so the chain advances — both links get probed.
            anyhow::bail!("completion failed with 503: overloaded")
        }
        fn name(&self) -> &str {
            "probe"
        }
    }

    #[tokio::test]
    async fn empty_link_model_inherits_the_request_model() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let probe = || Box::new(ModelProbe { seen: seen.clone() }) as Box<dyn Provider>;
        let failover = Failover::new(vec![
            Link { provider: probe(), model: String::new() },
            Link { provider: probe(), model: "backup-model".into() },
        ])
        .unwrap();
        let req = CompletionRequest {
            model: "session-model".into(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: vec![],
            effort: None,
            max_tokens: None,
            temperature: None,
        };
        let _ = failover.stream_completion(req).await;
        let models = seen.lock().unwrap().clone();
        assert_eq!(models, vec!["session-model".to_string(), "backup-model".to_string()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_policy() {
        assert_eq!(classify(&anyhow::anyhow!("completion failed with 503: overloaded")), Failure::Retryable);
        assert_eq!(classify(&anyhow::anyhow!("completion failed with 429: slow down")), Failure::Retryable);
        assert_eq!(classify(&anyhow::anyhow!("error sending request: connect refused")), Failure::Retryable);
        assert_eq!(classify(&anyhow::anyhow!("completion failed with 401: invalid key")), Failure::Fatal);
        assert_eq!(classify(&anyhow::anyhow!("completion failed with 400: malformed")), Failure::Fatal);
        assert_eq!(classify(&anyhow::anyhow!("completion failed with 404: no model")), Failure::Fatal);
    }
}
