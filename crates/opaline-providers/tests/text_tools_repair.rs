//! Repair-retry automaton of the text_tools fallback wrapper (O4-01 part 2).
//! Scripted inner providers are legitimate here: the unit under test is OUR
//! retry/suppress/give-up machine, not any vendor wire.

use futures::StreamExt;
use opaline_providers::text_tools::TextToolsFallback;
use opaline_providers::{CompletionRequest, EventStream, Message, Provider, ProviderEvent, ToolSpec};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Answers each completion with the scripted text output for that attempt
/// (by call count), recording whether the repair instruction reached it.
struct ScriptedInner {
    outputs: Vec<&'static str>,
    calls: AtomicUsize,
    saw_repair_instruction: Mutex<Vec<bool>>,
}

#[async_trait::async_trait]
impl Provider for ScriptedInner {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let n = self.calls.fetch_add(1, Ordering::Relaxed);
        let repaired = req.messages.iter().any(|m| {
            m.parts.iter().any(|p| matches!(p, opaline_providers::types::Part::Text { text: t } if t.contains("not valid JSON")))
        });
        self.saw_repair_instruction.lock().unwrap().push(repaired);
        let text = self.outputs.get(n).copied().unwrap_or(self.outputs[0]);
        let stream = async_stream::stream! {
            yield ProviderEvent::TextDelta(text.to_string());
            yield ProviderEvent::Done { stop_reason: "stop".into() };
        };
        Ok(Box::pin(stream))
    }
    fn name(&self) -> &str {
        "scripted"
    }
}

fn req() -> CompletionRequest {
    CompletionRequest {
        model: "m".into(),
        system: None,
        messages: vec![Message::user("read the file")],
        tools: vec![ToolSpec {
            name: "read_file".into(),
            description: "reads".into(),
            parameters: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }],
        effort: None,
        max_tokens: None,
        temperature: None,
    }
}

async fn collect(stream: &mut EventStream) -> Vec<ProviderEvent> {
    let mut out = Vec::new();
    while let Some(ev) = stream.next().await {
        out.push(ev);
    }
    out
}

fn call_count(events: &[ProviderEvent]) -> usize {
    events.iter().filter(|e| matches!(e, ProviderEvent::ToolCallStart { .. })).count()
}

fn text_of(events: &[ProviderEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            ProviderEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

fn done_count(events: &[ProviderEvent]) -> usize {
    events.iter().filter(|e| matches!(e, ProviderEvent::Done { .. })).count()
}

#[tokio::test]
async fn botched_json_repairs_into_a_real_tool_call() {
    let inner = Arc::new(ScriptedInner {
        outputs: vec![
            "<tool_call>{\"name\": \"read_file\", \"arguments\": {\"path\": </tool_call>", // botched: truncated json
            "<tool_call>{\"name\": \"read_file\", \"arguments\": {\"path\": \"/tmp/x\"}}</tool_call>",
        ],
        calls: AtomicUsize::new(0),
        saw_repair_instruction: Mutex::new(Vec::new()),
    });
    let wrapped = TextToolsFallback::wrap(inner.clone());
    let mut stream = Provider::stream_completion(&*wrapped, req()).await.unwrap();
    let events = collect(&mut stream).await;

    assert_eq!(inner.calls.load(Ordering::Relaxed), 2, "one botched attempt plus one repair");
    assert_eq!(call_count(&events), 1, "the repaired call reaches the consumer exactly once");
    assert!(
        !text_of(&events).contains("tool_call"),
        "botched markup is never inflicted on the consumer when repair succeeds: {}",
        text_of(&events)
    );
    assert_eq!(done_count(&events), 1, "exactly one Done for the whole exchange");
    let flags = inner.saw_repair_instruction.lock().unwrap();
    assert_eq!(flags.as_slice(), &[false, true], "the retry carries the repair instruction, the first attempt does not");
}

#[tokio::test]
async fn repairs_exhaust_and_the_raw_markup_surfaces_honestly() {
    let inner = Arc::new(ScriptedInner {
        outputs: vec!["<tool_call>{still not json</tool_call>"],
        calls: AtomicUsize::new(0),
        saw_repair_instruction: Mutex::new(Vec::new()),
    });
    let wrapped = TextToolsFallback::wrap(inner.clone());
    let mut stream = Provider::stream_completion(&*wrapped, req()).await.unwrap();
    let events = collect(&mut stream).await;

    assert_eq!(inner.calls.load(Ordering::Relaxed), 3, "initial attempt plus exactly two bounded repairs — never an infinite loop");
    assert_eq!(call_count(&events), 0);
    assert!(
        text_of(&events).contains("still not json"),
        "exhaustion hands the raw block to the consumer — silent amputation is how injection holes are born"
    );
}

#[tokio::test]
async fn no_repair_when_a_call_already_succeeded() {
    // one good call followed by a botched block in the SAME stream:
    // retrying would re-generate the good call and double-execute it.
    let inner = Arc::new(ScriptedInner {
        outputs: vec![
            "<tool_call>{\"name\": \"read_file\", \"arguments\": {\"path\": \"/tmp/x\"}}</tool_call> and then <tool_call>{broken</tool_call>",
        ],
        calls: AtomicUsize::new(0),
        saw_repair_instruction: Mutex::new(Vec::new()),
    });
    let wrapped = TextToolsFallback::wrap(inner.clone());
    let mut stream = Provider::stream_completion(&*wrapped, req()).await.unwrap();
    let events = collect(&mut stream).await;

    assert_eq!(inner.calls.load(Ordering::Relaxed), 1, "no retry — the emitted call must never double-execute");
    assert_eq!(call_count(&events), 1, "the good call survived");
    assert!(text_of(&events).contains("broken"), "the botched tail surfaces as honest text");
}

#[tokio::test]
async fn clean_streams_pass_through_untouched() {
    let inner = Arc::new(ScriptedInner {
        outputs: vec!["just a plain answer, no markup at all"],
        calls: AtomicUsize::new(0),
        saw_repair_instruction: Mutex::new(Vec::new()),
    });
    let wrapped = TextToolsFallback::wrap(inner.clone());
    let mut stream = Provider::stream_completion(&*wrapped, req()).await.unwrap();
    let events = collect(&mut stream).await;

    assert_eq!(inner.calls.load(Ordering::Relaxed), 1, "no markup — no repair machinery at all");
    assert!(text_of(&events).contains("plain answer"));
    assert_eq!(done_count(&events), 1);
}
