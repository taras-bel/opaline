//! Failover chain policy, integration level (O4-04): scripted providers
//! are legitimate here — the unit under test is OUR advance/abort
//! automaton, not any vendor wire.

use opaline_providers::failover::{Failover, Link};
use opaline_providers::{CompletionRequest, EventStream, Message, Provider, ProviderEvent};

/// A provider that always fails establishment with the scripted error,
/// counting how often it was tried.
struct FailingProvider {
    error_message: String,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl Provider for FailingProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        anyhow::bail!("{}", self.error_message)
    }
    fn name(&self) -> &str {
        "failing"
    }
}

/// A provider that answers one tiny stream.
struct OkProvider;

#[async_trait::async_trait]
impl Provider for OkProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let stream = async_stream::stream! {
            yield ProviderEvent::TextDelta("backup answer".into());
            yield ProviderEvent::Done { stop_reason: "stop".into() };
        };
        Ok(Box::pin(stream))
    }
    fn name(&self) -> &str {
        "ok"
    }
}

fn req() -> CompletionRequest {
    CompletionRequest {
        model: "ignored".into(),
        system: None,
        messages: vec![Message::user("hi")],
        tools: vec![],
        effort: None,
        max_tokens: None,
        temperature: None,
    }
}

fn link(provider: impl Provider + 'static, model: &str) -> Link {
    Link { provider: Box::new(provider), model: model.into() }
}

#[tokio::test]
async fn retryable_head_failure_advances_to_backup() {
    let head_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let chain = Failover::new(vec![
        link(
            FailingProvider { error_message: "completion failed with 503: overloaded".into(), calls: head_calls.clone() },
            "m1",
        ),
        link(OkProvider, "m2"),
    ])
    .unwrap();
    let mut stream = Provider::stream_completion(&chain, req()).await.unwrap();
    use futures::StreamExt;
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let ProviderEvent::TextDelta(t) = ev {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "backup answer", "the backup answered after the 503");
    assert_eq!(head_calls.load(std::sync::atomic::Ordering::Relaxed), 1, "head tried exactly once");
}

#[tokio::test]
async fn auth_failure_aborts_without_touching_backup() {
    let backup_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // backup that also fails — if it is never tried, its counter stays 0
    let chain = Failover::new(vec![
        link(
            FailingProvider {
                error_message: "completion failed with 401: invalid api key".into(),
                calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            },
            "m1",
        ),
        link(
            FailingProvider { error_message: "backup must never run".into(), calls: backup_calls.clone() },
            "m2",
        ),
    ])
    .unwrap();
    let err = match Provider::stream_completion(&chain, req()).await {
        Err(e) => e,
        Ok(_) => panic!("a 401 chain must error, not stream"),
    };
    assert!(err.to_string().contains("401"), "the original error surfaces, not a chain artifact: {err}");
    assert_eq!(
        backup_calls.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the backup was never burned proving the same dead key"
    );
}
