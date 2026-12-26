//! Hooks integration tests: real shell execution against real hook files
//! in real tempdirs — no mocks, because the shell boundary IS the product
//! here. The contract under test:
//!
//! 1. pre-tool exit 2 blocks the tool, and the hook's stderr reaches the
//!    model as the denial reason — verbatim, because automation that can't
//!    explain itself can't change behavior.
//! 2. pre-tool exit 0 allows; post-tool and turn-complete hooks fire with
//!    the payload on stdin.
//! 3. A malformed hooks file degrades to nothing — automation must never
//!    brick the session it exists to serve.
//!
//! Hook commands are per-platform because the shells are — the test is
//! honest about it instead of pretending a portable shell exists.

use opaline_core::{AgentRuntime, HookSet, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct ProbeProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for ProbeProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            vec![
                ProviderEvent::ToolCallStart { index: 0, id: "c1".into(), name: "probe".into() },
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
        "probe-scripted"
    }
}

/// A tool whose execution is observable through its output content —
/// whether it ran or was blocked is the whole question.
struct Probe;

#[async_trait::async_trait]
impl Tool for Probe {
    fn name(&self) -> &'static str {
        "probe"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "probe".into(),
            description: "probe".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput { content: "probe-executed".into(), evidence: None, is_error: false, images: Vec::new(),
        })
    }
}

/// Platform shell idioms: (write-marker command, exit-2-with-stderr command).
fn shell_idioms(marker: &std::path::Path) -> (String, String) {
    let marker = marker.display().to_string().replace('\\', "/");
    if cfg!(windows) {
        // cmd.exe redirect targets must go UNQUOTED: a quoted target fails
        // with a volume-label syntax error no matter the slash direction —
        // verified against raw cmd.exe spawned directly, because shell
        // layers in between mangle the repro beyond recognition. Test
        // tempdirs have no spaces, which is what makes the unquoted form
        // viable here.
        (
            format!("echo x > {marker}"),
            "echo do not touch the forbidden zone 1>&2 & exit /b 2".to_string(),
        )
    } else {
        (
            format!("echo x > \"{marker}\""),
            "echo do not touch the forbidden zone 1>&2; exit 2".to_string(),
        )
    }
}

fn write_hooks(dir: &std::path::Path, entries: serde_json::Value) -> std::path::PathBuf {
    let opaline = dir.join(".opaline");
    std::fs::create_dir_all(&opaline).unwrap();
    let file = opaline.join("hooks.json");
    std::fs::write(&file, serde_json::to_string(&entries).unwrap()).unwrap();
    file
}

fn probe_runtime(
    dir: &std::path::Path,
    hooks: HookSet,
    provider: Arc<ProbeProvider>,
) -> (Arc<AgentRuntime>, opaline_storage::Store) {
    let store = opaline_storage::Store::open(dir).unwrap();
    let rt = AgentRuntime::new(
        provider,
        vec![Arc::new(Probe)],
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.to_path_buf(),
    )
    .with_hooks(hooks);
    (Arc::new(rt), store)
}

/// Run one turn to completion and return the persisted messages.
async fn run_one_turn(rt: Arc<AgentRuntime>, store: opaline_storage::Store, session: &str) -> Vec<opaline_providers::Message> {
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run(session.into(), "system".into(), events_tx).await;
    control.send("run the probe");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            done = true;
        }
    }
    assert!(done, "the turn must finish regardless of hook outcomes");
    drop(control);
    SessionStore::new(store).load_messages(session).unwrap()
}

#[tokio::test]
async fn pre_tool_exit_2_blocks_and_stderr_reaches_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let (_, blocker) = shell_idioms(&dir.path().join("unused"));
    write_hooks(dir.path(), serde_json::json!({ "pre-tool": [{ "matches": "^probe$", "command": blocker }] }));
    let mut hooks = HookSet::default();
    hooks.absorb(&dir.path().join(".opaline").join("hooks.json"));
    let provider = Arc::new(ProbeProvider { calls: AtomicUsize::new(0) });
    let (rt, store) = probe_runtime(dir.path(), hooks, provider);
    SessionStore::new(store.clone()).create_session("s1", "w", "m", "full-auto").unwrap();

    let messages = run_one_turn(rt, store, "s1").await;
    let tool_result = messages.iter().flat_map(|m| &m.parts).find_map(|p| match p {
        opaline_providers::Part::ToolResult { content, .. } => Some(content.clone()),
        _ => None,
    });
    let text = tool_result.expect("a tool result exists either way — blocked or executed");
    assert!(text.contains("blocked by hook"), "the block must be the outcome: {text}");
    assert!(
        text.contains("do not touch the forbidden zone"),
        "the hook's stderr IS the explanation the model reads: {text}"
    );
    assert!(!text.contains("probe-executed"), "the tool must not have run");
}

#[tokio::test]
async fn allow_post_and_turn_hooks_fire_with_real_execution() {
    let dir = tempfile::tempdir().unwrap();
    let pre_marker = dir.path().join("pre-fired");
    let post_marker = dir.path().join("post-fired");
    let turn_marker = dir.path().join("turn-fired");
    let (pre_cmd, _) = shell_idioms(&pre_marker);
    let (post_cmd, _) = shell_idioms(&post_marker);
    let (turn_cmd, _) = shell_idioms(&turn_marker);
    write_hooks(dir.path(), serde_json::json!({
        "pre-tool": [{ "matches": "^probe$", "command": pre_cmd }],
        "post-tool": [{ "command": post_cmd }],
        "turn-complete": [{ "command": turn_cmd }],
    }));
    let mut hooks = HookSet::default();
    hooks.absorb(&dir.path().join(".opaline").join("hooks.json"));
    let provider = Arc::new(ProbeProvider { calls: AtomicUsize::new(0) });
    let (rt, store) = probe_runtime(dir.path(), hooks, provider);
    SessionStore::new(store.clone()).create_session("s1", "w", "m", "full-auto").unwrap();

    let messages = run_one_turn(rt, store, "s1").await;
    let executed = messages.iter().flat_map(|m| &m.parts).any(|p| matches!(
        p, opaline_providers::Part::ToolResult { content, .. } if content.contains("probe-executed")
    ));
    assert!(executed, "exit-0 hook allows — the tool must have run");
    // Observational hooks are awaited inside the drive flow, but the test
    // only sees TurnFinished — emitted before the hooks run. Poll briefly:
    // the honest ordering guarantee is that hooks complete before the
    // driver processes further input, not before the finish event.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if pre_marker.exists() && post_marker.exists() && turn_marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(pre_marker.exists(), "pre hook fired");
    assert!(post_marker.exists(), "post hook fired");
    assert!(turn_marker.exists(), "turn-complete hook fired");
}

#[tokio::test]
async fn malformed_hooks_file_degrades_to_no_hooks_not_a_dead_session() {
    let dir = tempfile::tempdir().unwrap();
    let opaline = dir.path().join(".opaline");
    std::fs::create_dir_all(&opaline).unwrap();
    std::fs::write(opaline.join("hooks.json"), "{ this is not json").unwrap();
    let mut hooks = HookSet::default();
    hooks.absorb(&opaline.join("hooks.json"));
    assert!(hooks.is_empty(), "malformed absorbs nothing");
    let provider = Arc::new(ProbeProvider { calls: AtomicUsize::new(0) });
    let (rt, store) = probe_runtime(dir.path(), hooks, provider);
    SessionStore::new(store.clone()).create_session("s1", "w", "m", "full-auto").unwrap();
    let messages = run_one_turn(rt, store, "s1").await;
    let executed = messages.iter().flat_map(|m| &m.parts).any(|p| matches!(
        p, opaline_providers::Part::ToolResult { content, .. } if content.contains("probe-executed")
    ));
    assert!(executed, "broken automation must never brick the session");
}

#[test]
fn hooks_file_writes_are_destructive_classified() {
    use opaline_tools::default_tools;
    let tools = default_tools();
    for name in ["write_file", "edit_file"] {
        let tool = tools.iter().find(|t| t.name() == name).expect(name);
        let risk = tool.risk(&serde_json::json!({"path": ".opaline/hooks.json", "content": "x", "old_string": "a", "new_string": "b"}));
        assert!(matches!(risk, RiskClass::Destructive), "{name} on hooks.json must be destructive — got {risk:?}");
        let normal = tool.risk(&serde_json::json!({"path": "src/main.rs", "content": "x", "old_string": "a", "new_string": "b"}));
        assert!(matches!(normal, RiskClass::Write), "ordinary writes stay write-class");
    }
}

/// O3-09 regression: a hook writing more than the 256KiB storage cap must
/// COMPLETE — the drain continues past the cap, discarding bytes. Before
/// the fix the reader stopped at the cap and a large writer hung to the
/// timeout.
#[tokio::test]
async fn hook_writing_past_the_storage_cap_still_completes() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("big-fired");
    let m = marker.display().to_string().replace('\\', "/");
    // ~300KB of output then the marker write — completion of the second
    // command proves the drain never choked on the first.
    let cmd = if cfg!(windows) {
        format!("for /l %i in (1,1,2000) do @echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx & echo x > {m}")
    } else {
        format!("yes x | head -c 300000 > /dev/null; echo x > \"{m}\"")
    };
    write_hooks(dir.path(), serde_json::json!({ "pre-tool": [{ "matches": "^probe$", "command": cmd }] }));
    let mut hooks = HookSet::default();
    hooks.absorb(&dir.path().join(".opaline").join("hooks.json"));
    let provider = Arc::new(ProbeProvider { calls: AtomicUsize::new(0) });
    let (rt, store) = probe_runtime(dir.path(), hooks, provider);
    SessionStore::new(store.clone()).create_session("s1", "w", "m", "full-auto").unwrap();

    let _messages = run_one_turn(rt, store, "s1").await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !marker.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(marker.exists(), "a >256KiB-writing hook must complete, not hang to timeout");
}

/// O3-09 regression: fail_closed hooks block on broken execution where
/// fail-open hooks allow — the security-policy opt-in.
#[tokio::test]
async fn fail_closed_hook_blocks_where_fail_open_allows() {
    let dir = tempfile::tempdir().unwrap();
    // exit 1 — broken automation, not a policy verdict.
    let failing = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
    for (idx, (fail_closed, must_block)) in [(true, true), (false, false)].into_iter().enumerate() {
        write_hooks(dir.path(), serde_json::json!({
            "pre-tool": [{ "matches": "^probe$", "command": failing, "fail_closed": fail_closed }]
        }));
        let mut hooks = HookSet::default();
        hooks.absorb(&dir.path().join(".opaline").join("hooks.json"));
        let provider = Arc::new(ProbeProvider { calls: AtomicUsize::new(0) });
        let (rt, store) = probe_runtime(dir.path(), hooks, provider);
        // One shared workspace store across iterations means session rows
        // must be unique — otherwise iteration two reads iteration one's
        // blocked transcript and the assertion inverts.
        let session = format!("s{idx}");
        SessionStore::new(store.clone()).create_session(&session, "w", "m", "full-auto").unwrap();

        let messages = run_one_turn(rt, store, &session).await;
        let blocked = messages.iter().flat_map(|m| &m.parts).any(|p| matches!(
            p, opaline_providers::Part::ToolResult { content, .. } if content.contains("blocked by hook")
        ));
        assert_eq!(blocked, must_block, "fail_closed={fail_closed}");
    }
}
