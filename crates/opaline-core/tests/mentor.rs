//! Mentor machinery — the second brain of the session. Contracts under
//! test, none of which need live inference:
//!
//! 1. CLI detection finds agent CLIs on PATH, per-binary invocation
//!    templates intact.
//! 2. A provider-backed mentor receives exactly the brief (question +
//!    context), no tools, mentor system prompt — and its answer returns
//!    verbatim.
//! 3. CLI consults spawn the process with the right shape (trailing-arg,
//!    stdin, and {prompt} placeholder) and capture stdout.
//! 4. End-to-end through the real runtime: the executor calls
//!    consult_mentor, the mentor answers, the transcript carries both.
//! 5. The error-streak nudge appears in the meter only when a mentor
//!    rides the toolset — and only after three consecutive errors.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ---------- shared scripted pieces ----------

/// Records every request it sees; answers by script. `script` is a
/// sequence of event batches, one per completion call, recycled last.
struct Scripted {
    calls: AtomicUsize,
    seen: Mutex<Vec<CompletionRequest>>,
    script: Vec<Vec<ProviderEvent>>,
}

impl Scripted {
    fn new(script: Vec<Vec<ProviderEvent>>) -> Self {
        Scripted { calls: AtomicUsize::new(0), seen: Mutex::new(Vec::new()), script }
    }
    fn text(text: &str) -> Vec<ProviderEvent> {
        vec![
            ProviderEvent::TextDelta(text.into()),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ]
    }
    fn tool_call(id: &str, name: &str, args: &str) -> Vec<ProviderEvent> {
        vec![
            ProviderEvent::ToolCallStart { index: 0, id: id.into(), name: name.into() },
            ProviderEvent::ToolCallArgsDelta { index: 0, delta: args.into() },
            ProviderEvent::ToolCallEnd { index: 0 },
            ProviderEvent::Done { stop_reason: "tool_use".into() },
        ]
    }
}

#[async_trait::async_trait]
impl opaline_providers::Provider for Scripted {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(req);
        let batch = self
            .script
            .get(call)
            .or_else(|| self.script.last())
            .cloned()
            .unwrap_or_else(|| Scripted::text("done"));
        Ok(Box::pin(futures::stream::iter(batch)))
    }
    fn name(&self) -> &str {
        "scripted"
    }
}

/// A tool that always errors — the stuck-executor signal.
struct FailTool;

#[async_trait::async_trait]
impl Tool for FailTool {
    fn name(&self) -> &'static str {
        "probe_fail"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "probe_fail".into(),
            description: "always fails".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput { content: "probe exploded".into(), evidence: None, is_error: true, images: Vec::new() })
    }
}

fn harness(
    provider: Arc<Scripted>,
    tools: Vec<Arc<dyn Tool>>,
    dir: &tempfile::TempDir,
) -> (Arc<AgentRuntime>, opaline_storage::Store) {
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let rt = AgentRuntime::new(
        provider,
        tools,
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.path().to_path_buf(),
    );
    (Arc::new(rt), store)
}

async fn run_one_turn(
    rt: &Arc<AgentRuntime>,
    store: &opaline_storage::Store,
    session: &str,
) -> Vec<opaline_providers::Message> {
    opaline_core::SessionStore::new(store.clone())
        .create_session(session, "w", "m", "full-auto")
        .unwrap();
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.clone().run(session.to_string(), "system".into(), events_tx).await;
    control.send("go");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        assert!(std::time::Instant::now() < deadline, "turn never finished");
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            break;
        }
    }
    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
    opaline_core::SessionStore::new(store.clone()).load_messages(session).unwrap()
}

// ---------- 1. detection ----------

#[test]
fn detection_finds_clis_on_path() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ext = if cfg!(windows) { ".cmd" } else { "" };
    for name in ["qwen", "opencode", "claude"] {
        std::fs::write(bin.join(format!("{name}{ext}")), b"@rem fake").unwrap();
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    let filler = if cfg!(windows) { "C:\\nope" } else { "/nope" };
    let path_var = format!("{}{sep}{filler}", bin.display());
    let found = opaline_core::detect_cli_mentors_in(&path_var);
    let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
    assert!(ids.contains(&"qwen"), "qwen detected: {ids:?}");
    assert!(ids.contains(&"opencode"), "opencode detected: {ids:?}");
    assert!(!ids.contains(&"aider"), "absent binaries stay absent: {ids:?}");
    let qwen = found.iter().find(|c| c.id == "qwen").unwrap();
    assert!(!qwen.stdin_prompt, "qwen takes a positional prompt");

    // detection propagates the table's model-selection surface into the
    // mentor — the picker and the injection both read it from here
    let claude = found.iter().find(|c| c.id == "claude").unwrap();
    assert_eq!(claude.model_mech, opaline_core::ModelMech::Flag("--model"));
    assert!(claude.models.contains(&"sonnet"), "the curated catalog rides detection: {:?}", claude.models);
    assert!(claude.models.contains(&"opus"), "the curated catalog rides detection: {:?}", claude.models);
}

// ---------- 2. provider mentor shape ----------

#[tokio::test(flavor = "multi_thread")]
async fn provider_mentor_receives_exact_brief() {
    let inner = Arc::new(Scripted::new(vec![Scripted::text("use ripgrep, not grep")]));
    let mentor = opaline_core::Mentor {
        backend: opaline_core::MentorBackend::Provider { provider: inner.clone(), model: "big-brain".into() },
        label: "test/big-brain".into(),
    };
    let out = mentor.consult("how do I search?", "the file is huge").await.unwrap();
    assert_eq!(out, "use ripgrep, not grep");
    let seen = inner.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let req = &seen[0];
    assert_eq!(req.model, "big-brain");
    assert!(req.tools.is_empty(), "the mentor is advisory — no tools");
    let system = req.system.as_deref().unwrap_or_default();
    assert!(system.contains("MENTOR"), "mentor system prompt rides");
    let brief = format!("{:?}", req.messages);
    assert!(brief.contains("how do I search?"), "question in brief");
    assert!(brief.contains("the file is huge"), "context in brief");
}

// ---------- 3. cli consult shapes ----------

#[cfg(windows)]
fn write_fake_cli(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let p = dir.join(format!("{name}.cmd"));
    std::fs::write(&p, body).unwrap();
    p
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn cli_consult_trailing_arg_and_placeholder() {
    let dir = tempfile::tempdir().unwrap();
    // trailing-arg shape: echo the args back
    // The fixture both echoes argv AND dumps brief.md — the two halves of
    // the new contract in one output: what the command line carries (the
    // constant pointer only) and what the brief file carries (verbatim).
    let echo_args = write_fake_cli(dir.path(), "echoargs", "@echo off\r\necho ARGS:%*\r\ntype brief.md\r\n");
    let cli = opaline_core::CliMentor {
        id: "t".into(),
        label: "t".into(),
        program: echo_args,
        args: vec!["run".into()],
        env: vec![],
        stdin_prompt: false,
        model_mech: opaline_core::ModelMech::Fixed,
        models: vec![],
        risk_note: None,
    };
    let mentor = opaline_core::Mentor { backend: opaline_core::MentorBackend::Cli(cli), label: "t".into() };
    // a MULTILINE question on purpose: cmd.exe treats raw newlines as
    // command separators even inside quotes — the argument shape must
    // flatten them or the brief truncates and the tail executes as shell
    let out = mentor.consult("qqq\nsecond line", "").await.unwrap();
    assert!(out.contains("ARGS:run"), "trailing append keeps the leading args: {out}");
    let args_line = out.lines().find(|l| l.starts_with("ARGS:")).unwrap_or("");
    assert!(args_line.contains("brief.md"), "argv carries the constant pointer: {args_line}");
    assert!(!args_line.contains("qqq"), "brief content NEVER touches argv anymore: {args_line}");
    assert!(
        out.contains("qqq\nsecond line") || out.contains("qqq\r\nsecond line"),
        "multiline markdown survives VERBATIM through brief.md — the flattening contract is deliberately dead: {out}"
    );
    assert!(out.contains("MENTOR"), "the advisory preamble rides the brief file — print-mode CLIs have no system prompt: {out}");

    // placeholder shape: the brief lands exactly where the template says
    let echo_ph = write_fake_cli(dir.path(), "echoph", "@echo off\r\necho GOT:%2\r\n");
    let cli2 = opaline_core::CliMentor {
        id: "t2".into(),
        label: "t2".into(),
        program: echo_ph,
        args: vec!["-p".into(), "{prompt}".into()],
        env: vec![],
        stdin_prompt: false,
        model_mech: opaline_core::ModelMech::Fixed,
        models: vec![],
        risk_note: None,
    };
    let mentor2 = opaline_core::Mentor { backend: opaline_core::MentorBackend::Cli(cli2), label: "t2".into() };
    let out2 = mentor2.consult("placeholder-question", "").await.unwrap();
    assert!(out2.contains("brief.md"), "placeholder substitution now lands the constant pointer: {out2}");
    assert!(!out2.contains("placeholder-question"), "brief content never enters argv even at a placeholder: {out2}");
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn cli_consult_stdin_shape() {
    let dir = tempfile::tempdir().unwrap();
    // findstr "^" passes every stdin line through — a stdin echo in pure cmd
    let echo_stdin = write_fake_cli(dir.path(), "echostdin", "@echo off\r\nfindstr \"^\"\r\n");
    let cli = opaline_core::CliMentor {
        id: "t3".into(),
        label: "t3".into(),
        program: echo_stdin,
        args: vec![],
        env: vec![],
        stdin_prompt: true,
        model_mech: opaline_core::ModelMech::Fixed,
        models: vec![],
        risk_note: None,
    };
    let mentor = opaline_core::Mentor { backend: opaline_core::MentorBackend::Cli(cli), label: "t3".into() };
    let out = mentor.consult("stdin-question", "").await.unwrap();
    assert!(out.contains("stdin-question"), "stdin plumbing: {out}");
}

// ---------- 4. end-to-end through the runtime ----------

#[tokio::test(flavor = "multi_thread")]
async fn executor_consults_mentor_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    // executor: call consult_mentor once, then finish
    let executor = Arc::new(Scripted::new(vec![
        Scripted::tool_call("c1", "consult_mentor", r#"{"question":"which crate?","context":"rust project"}"#),
        Scripted::text("the mentor says serde — done"),
    ]));
    let mentor_inner = Arc::new(Scripted::new(vec![Scripted::text("use serde, obviously")]));
    let mentor = Arc::new(opaline_core::Mentor {
        backend: opaline_core::MentorBackend::Provider { provider: mentor_inner.clone(), model: "m".into() },
        label: "test-mentor".into(),
    });
    let consult = Arc::new(opaline_core::ConsultMentorTool::new(mentor));
    let (rt, store) = harness(executor, vec![consult], &dir);
    let messages = run_one_turn(&rt, &store, "mentor-e2e").await;

    // the mentor was consulted with the executor's brief
    let seen = mentor_inner.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "exactly one consult");
    let brief = format!("{:?}", seen[0].messages);
    assert!(brief.contains("which crate?"), "question reached the mentor");
    assert!(brief.contains("rust project"), "context reached the mentor");
    drop(seen);

    // the transcript carries the tool result with the mentor's answer
    let results: Vec<String> = messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            opaline_providers::Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert!(
        results.iter().any(|c| c.contains("use serde, obviously")),
        "mentor answer in transcript: {results:?}"
    );
    assert!(
        results.iter().any(|c| c.contains("test-mentor")),
        "the answer is attributed to the mentor: {results:?}"
    );
}

// ---------- 5. error-streak nudge ----------

fn streak_script() -> Vec<Vec<ProviderEvent>> {
    vec![
        Scripted::tool_call("f1", "probe_fail", "{}"),
        Scripted::tool_call("f2", "probe_fail", "{}"),
        Scripted::tool_call("f3", "probe_fail", "{}"),
        Scripted::tool_call("f4", "probe_fail", "{}"),
        Scripted::text("giving up"),
    ]
}

fn saw_nudge(seen: &std::sync::MutexGuard<Vec<CompletionRequest>>) -> bool {
    seen.iter().any(|req| {
        req.messages.iter().any(|m| {
            m.parts
                .iter()
                .any(|p| matches!(p, opaline_providers::Part::Text { text: t } if t.contains("consecutive tool errors")))
        })
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn error_streak_nudges_only_with_mentor() {
    // executor calls the failing tool four times, then finishes; the nudge
    // must appear in some meter message after the third consecutive error
    let dir = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted::new(streak_script()));
    let mentor_inner = Arc::new(Scripted::new(vec![Scripted::text("guidance")]));
    let mentor = Arc::new(opaline_core::Mentor {
        backend: opaline_core::MentorBackend::Provider { provider: mentor_inner, model: "m".into() },
        label: "t".into(),
    });
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(FailTool),
        Arc::new(opaline_core::ConsultMentorTool::new(mentor)),
    ];
    let (rt, store) = harness(executor.clone(), tools, &dir);
    run_one_turn(&rt, &store, "streak-with").await;

    assert!(
        saw_nudge(&executor.seen.lock().unwrap()),
        "the meter nudges toward the mentor after 3 errors"
    );

    // control: same script, no mentor — no nudge anywhere
    let dir2 = tempfile::tempdir().unwrap();
    let executor2 = Arc::new(Scripted::new(streak_script()));
    let tools2: Vec<Arc<dyn Tool>> = vec![Arc::new(FailTool)];
    let (rt2, store2) = harness(executor2.clone(), tools2, &dir2);
    run_one_turn(&rt2, &store2, "streak-without").await;
    assert!(
        !saw_nudge(&executor2.seen.lock().unwrap()),
        "no mentor, no nudge — the meter does not advertise vapor"
    );
}
