//! Vision channel integration test: a tool that returns images must get
//! them to the model through the one wire shape every provider honors —
//! image parts in a user-role message — injected directly after the tool
//! result so the pairing of image to producing call is unambiguous.
//!
//! The contract under test:
//! 1. ToolOutput.images surfaces as a synthetic user message with image
//!    parts, positioned AFTER the tool result.
//! 2. The annotation names the producing tool — provenance is machinery-
//!    injected, never model-recalled.
//! 3. Tools without images produce no such message — the common case
//!    stays cheap.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_providers::{CompletionRequest, EventStream, Message, ProviderEvent, Role, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct ScriptedProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for ScriptedProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            vec![
                ProviderEvent::ToolCallStart { index: 0, id: "c1".into(), name: "camera".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ]
        } else {
            vec![
                ProviderEvent::TextDelta("I see it".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "vision-scripted"
    }
}

struct Camera;

#[async_trait::async_trait]
impl Tool for Camera {
    fn name(&self) -> &'static str {
        "camera"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "camera".into(),
            description: "captures an image".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput {
            content: "capture saved".into(),
            evidence: None,
            is_error: false,
            images: vec![("image/png".into(), "aGVsbG8tdmlzdW9u".into())],
        })
    }
}

struct NoImage;

#[async_trait::async_trait]
impl Tool for NoImage {
    fn name(&self) -> &'static str {
        "noimage"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "noimage".into(),
            description: "no image output".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput {
            content: "plain".into(),
            evidence: None,
            is_error: false,
            images: Vec::new(),
        })
    }
}

async fn run_turn(rt: Arc<AgentRuntime>, store: opaline_storage::Store, session: &str) -> Vec<Message> {
    // The session row must exist before the driver appends — the FK
    // constraint lesson from run_delegated applies to every caller.
    opaline_core::SessionStore::new(store.clone()).create_session(session, "w", "m", "full-auto").unwrap();
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run(session.into(), "system".into(), events_tx).await;
    control.send("go");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        if std::time::Instant::now() > deadline {
            panic!("turn never finished");
        }
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            break;
        }
    }
    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
    let sessions = opaline_core::SessionStore::new(store);
    sessions.load_messages(session).unwrap()
}

fn runtime_with(tool: Arc<dyn Tool>, dir: &std::path::Path) -> (Arc<AgentRuntime>, opaline_storage::Store) {
    let store = opaline_storage::Store::open(dir).unwrap();
    let rt = AgentRuntime::new(
        Arc::new(ScriptedProvider { calls: AtomicUsize::new(0) }),
        vec![tool],
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.to_path_buf(),
    );
    (Arc::new(rt), store)
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_images_arrive_as_user_message_with_image_parts() {
    let dir = tempfile::tempdir().unwrap();
    let (rt, store) = runtime_with(Arc::new(Camera), dir.path());
    let messages = run_turn(rt, store, "vision").await;

    // Find the tool result, then assert the NEXT message is the image
    // injection: user role, provenance note naming the tool, image part.
    let result_pos = messages
        .iter()
        .position(|m| {
            m.parts.iter().any(|p| matches!(p, opaline_providers::Part::ToolResult { .. }))
        })
        .expect("tool result must be in the transcript");
    let next = messages.get(result_pos + 1).expect("a message must follow the tool result");
    assert_eq!(next.role, Role::User, "image injection must ride the user role — the wire shape providers honor");

    let note = next.parts.iter().find_map(|p| match p {
        opaline_providers::Part::Text { text } => Some(text.clone()),
        _ => None,
    });
    let note = note.expect("injection carries a provenance note");
    assert!(note.contains("camera"), "provenance names the producing tool, got: {note}");

    let image = next.parts.iter().find_map(|p| match p {
        opaline_providers::Part::Image { mime, data } => Some((mime.clone(), data.clone())),
        _ => None,
    });
    let (mime, data) = image.expect("injection carries the image part");
    assert_eq!(mime, "image/png");
    assert_eq!(data, "aGVsbG8tdmlzdW9u");
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_without_images_stay_cheap() {
    let dir = tempfile::tempdir().unwrap();

    // Repoint the scripted provider at the no-image tool by name.
    struct NoImageProvider {
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl opaline_providers::Provider for NoImageProvider {
        async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let events = if call == 0 {
                vec![
                    ProviderEvent::ToolCallStart { index: 0, id: "c1".into(), name: "noimage".into() },
                    ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                    ProviderEvent::ToolCallEnd { index: 0 },
                    ProviderEvent::Done { stop_reason: "tool_use".into() },
                ]
            } else {
                vec![
                    ProviderEvent::TextDelta("done".into()),
                    ProviderEvent::Done { stop_reason: "end_turn".into() },
                ]
            };
            Ok(Box::pin(futures::stream::iter(events)))
        }
        fn name(&self) -> &str {
            "noimage-scripted"
        }
    }

    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let rt = AgentRuntime::new(
        Arc::new(NoImageProvider { calls: AtomicUsize::new(0) }),
        vec![Arc::new(NoImage)],
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.path().to_path_buf(),
    );
    let messages = run_turn(Arc::new(rt), store, "plain").await;

    let has_image_part = messages.iter().any(|m| {
        m.parts.iter().any(|p| matches!(p, opaline_providers::Part::Image { .. }))
    });
    assert!(!has_image_part, "no image parts anywhere when the tool produced none");
}
