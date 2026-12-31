//! Delegated-resume integration test — the mentor-ward memory contract:
//!
//! Two delegations to the SAME session id must share one transcript: the
//! second request carries the first delegation's prompt AND report in
//! its history. Goldfish delegation would make the ward topology
//! pointless — the ward must remember its own work and its own mistakes.
//!
//! Scripted provider: ordering/mechanism here, production inference in
//! the live verification, per the harness discipline.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_providers::{CompletionRequest, EventStream, Message, ProviderEvent};
use std::sync::Arc;

/// Records what the wire would carry: the user texts of every request,
/// so the test can prove what the second delegation remembered.
struct RecordingProvider {
    requests: std::sync::Mutex<Vec<Vec<String>>>,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for RecordingProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let user_texts: Vec<String> = req
            .messages
            .iter()
            .filter(|m| matches!(m.role, opaline_providers::Role::User))
            .filter_map(|m| {
                m.parts.iter().find_map(|p| match p {
                    opaline_providers::Part::Text { text } => Some(text.clone()),
                    _ => None,
                })
            })
            .collect();
        self.requests.lock().unwrap().push(user_texts);
        // The report echoes a marker the test can find in the NEXT
        // request's assistant history if resume works.
        let call = self.requests.lock().unwrap().len();
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::TextDelta(format!("REPORT-{call}: work done")),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }

    fn name(&self) -> &str {
        "recording-scripted"
    }
}

#[tokio::test]
async fn second_delegation_remembers_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(RecordingProvider { requests: std::sync::Mutex::new(Vec::new()) });
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let rt = AgentRuntime::new(
        provider.clone(),
        Vec::new(),
        store.clone(),
        engine,
        handler,
        "test-model",
        dir.path().to_path_buf(),
    );

    let report1 = rt
        .run_delegated("ward-session", "sys", "first instruction: build the frame")
        .await
        .expect("first delegation completes")
        .report;
    assert!(report1.contains("REPORT-1"), "the first report is the echo: {report1}");

    let _outcome2 = rt
        .run_delegated("ward-session", "sys", "second instruction: paint it")
        .await
        .expect("second delegation completes");

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "exactly two completions happened");
    // The first request carries only its own instruction.
    assert_eq!(requests[0].len(), 1, "first delegation starts empty: {:?}", requests[0]);
    // The second carries BOTH instructions — the resumed transcript. The
    // assistant report in between is the memory of the work itself.
    assert!(
        requests[1].iter().any(|t| t.contains("first instruction")),
        "the second delegation remembers the first instruction: {:?}", requests[1]
    );
    assert!(
        requests[1].iter().any(|t| t.contains("second instruction")),
        "and its own: {:?}", requests[1]
    );

    // The persisted transcript is one continuous session: user, assistant,
    // user, assistant — the inspectable record the mentor points at.
    let messages = opaline_core::SessionStore::new(store).load_messages("ward-session").unwrap();
    let roles: Vec<&str> = messages
        .iter()
        .map(|m: &Message| match m.role {
            opaline_providers::Role::User => "user",
            opaline_providers::Role::Assistant => "assistant",
            _ => "other",
        })
        .collect();
    assert_eq!(roles, vec!["user", "assistant", "user", "assistant"], "one continuous transcript: {roles:?}");
}

#[tokio::test]
async fn authored_rows_roundtrip_through_the_store() {
    // The duo attribution substrate: assistant rows tagged by the model
    // that produced them, empty authors reading as natural authorship.
    let store = opaline_storage::Store::open_memory().unwrap();
    let sessions = opaline_core::SessionStore::new(store);
    sessions.create_session("duo-1", "/w", "m", "full-auto").unwrap();
    sessions.open_turn("duo-1", 1).unwrap();
    sessions.append_message("duo-1", 1, &Message::user("hello")).unwrap();
    sessions
        .append_message_authored("duo-1", 1, &Message::assistant_text("answer from A"), "windsurf/swe-2-1")
        .unwrap();
    sessions
        .append_message_authored("duo-1", 1, &Message::assistant_text("answer from B"), "opencode/glm-5-free")
        .unwrap();

    let authored = sessions.load_messages_authored("duo-1").unwrap();
    assert_eq!(authored.len(), 3);
    assert_eq!(authored[0].1, "", "the user's row needs no tag");
    assert_eq!(authored[1].1, "windsurf/swe-2-1");
    assert_eq!(authored[2].1, "opencode/glm-5-free");
    // The unauthored loader drops attribution cleanly for consumers that
    // do not care — every pre-existing reader is such a consumer.
    let plain = sessions.load_messages("duo-1").unwrap();
    assert_eq!(plain.len(), 3);
}
