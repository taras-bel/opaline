//! The end-to-end design pipeline, verified LIVE — the crown proof of
//! the studio architecture. No mocks anywhere: real inference on free
//! DMR gemma4, real filesystem, real browser, real vision judgment.
//!
//! The chain under test, every link real:
//!   1. compose the design prompt from the bundled alchemy system
//!   2. drive a real agent run with fs tools against a temp project
//!   3. the artifact must exist and carry the pasted token contract
//!   4. serve it through the preview server, screenshot through obscura
//!   5. the deterministic checks pass (tokens pasted, hook present)
//!   6. the vision judge confirms the eye sees what the system promises
//!
//! Skips silently when DMR is unreachable — the suite stays hermetic on
//! machines without the free-verification endpoint, at the documented
//! price of being meaningless there.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_design::compose::{compose_design_prompt, render};
use opaline_design::system::DesignSystem;
use opaline_studio::preview::PreviewServer;
use std::sync::Arc;

const DMR: &str = "http://127.0.0.1:12434/engines/v1";
const MODEL: &str = "docker.io/ai/gemma4:latest";

async fn dmr_reachable() -> bool {
    tokio::net::TcpStream::connect("127.0.0.1:12434").await.is_ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn brief_to_verified_artifact_end_to_end() {
    if !dmr_reachable().await {
        eprintln!("DMR unreachable — live pipeline test skipped (documented hermeticity price)");
        return;
    }

    // ── 1. the project and the composed prompt ────────────────────
    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("proj");
    std::fs::create_dir_all(&project_root).unwrap();

    let system_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studios/design-systems/alchemy");
    let system = DesignSystem::load(&system_dir).expect("alchemy loads");
    let layers = compose_design_prompt(Some(&system), &[], None);
    let prompt = render(&layers);

    // ── 2. the real agent run ─────────────────────────────────────
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(opaline_providers::OpenAiCompatible::new(DMR, None));
    let tools = opaline_tools::default_tools();
    let runtime = Arc::new(
        AgentRuntime::new(
            provider,
            tools,
            store,
            PermissionEngine::new(PermissionMode::FullAuto),
            Arc::new(opaline_core::ApproveAll),
            MODEL,
            project_root.clone(),
        )
        .with_max_tool_iterations(20),
    );

    let session = "design-e2e";
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = runtime.run(session.into(), prompt, events_tx).await;
    control.send(
        "Build a landing page for 'The Marginalia Review' — a small literary magazine publishing \
         annotated reprints of public-domain marginalia. Audience: serious readers, librarians, \
         typography people. The page needs a masthead, one featured article teaser with real copy \
         you write, a short subscription section, and a footer. Follow the design system exactly. \
         Write index.html in the project root.",
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    let mut finished = false;
    while std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(30), events_rx.recv()).await
        {
            finished = true;
            break;
        }
    }
    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), handle).await;
    assert!(finished, "the design run never finished — agent stalled");

    // ── 3. artifact existence and the mechanical contract ─────────
    let index = project_root.join("index.html");
    if !index.exists() {
        // Diagnose before dying — a failed live run that leaves no
        // evidence is a wasted failure. Dump the transcript tail and the
        // project dir state so the iteration loop sees what the agent
        // actually did instead of guessing.
        let files: Vec<String> = std::fs::read_dir(&project_root)
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
            .unwrap_or_default();
        eprintln!("[diagnose] project dir contents: {files:?}");
        let sessions = opaline_core::SessionStore::new(opaline_storage::Store::open(dir.path()).unwrap());
        if let Ok(messages) = sessions.load_messages(session) {
            for m in messages.iter().rev().take(4) {
                let text: String = m.parts.iter().filter_map(|p| match p {
                    opaline_providers::Part::Text { text } => Some(text.chars().take(600).collect::<String>()),
                    opaline_providers::Part::ToolCall { name, arguments, .. } => Some(format!("TOOL[{name}] {}", arguments.to_string().chars().take(300).collect::<String>())),
                    _ => None,
                }).collect::<Vec<_>>().join(" | ");
                eprintln!("[diagnose] {:?}: {}", m.role, text);
            }
        }
        panic!("the artifact must exist — a design run without index.html failed inertly");
    }
    let html = std::fs::read_to_string(&index).unwrap();
    assert!(
        html.contains("--accent: #c2410c"),
        "the vermilion must be pasted verbatim — raw invention means the system was ignored"
    );
    assert!(html.contains("__ostudio"), "the studio hook is contractual");
    assert!(
        !html.to_lowercase().contains("lorem"),
        "lorem ipsum is charter-forbidden — its presence means the charter was ignored"
    );

    // ── 4-5. serve + browser verification ─────────────────────────
    let server = PreviewServer::start().await.unwrap();
    server.mount("proj", project_root.clone()).unwrap();
    let url = server.project_url("proj");

    let browser = opaline_tools::browser::BrowserScreenshot;
    use opaline_tools::Tool;
    let shots_dir = project_root.join(".opaline");
    std::fs::create_dir_all(&shots_dir).unwrap();
    let store2 = opaline_storage::Store::open(dir.path()).unwrap();
    let mut ctx = opaline_tools::ToolContext {
        cwd: project_root.clone(),
        session_id: "verify".into(),
        turn_seq: 0,
        evidence: opaline_storage::EvidenceStore::new(store2),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    };
    let out = browser
        .execute(
            serde_json::json!({"url": url, "wait": 1.5, "return_image": true}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "screenshot failed: {}", out.content);
    assert!(!out.images.is_empty(), "the vision channel must carry the capture");

    // ── 6. the vision judge — a strict yes/no question the pixels answer
    let (mime, data) = &out.images[0];
    let verdict = vision_judge(
        data,
        "This is a landing page screenshot. Answer these strictly, one per line, yes or no:\n\
         1. Is the page background a warm cream or paper tone (NOT white, NOT dark)?\n\
         2. Is there visible serif typography in a large headline?\n\
         3. Is the page free of any purple or blue gradient?\n\
         Then one line: does the page look like a finished editorial magazine page? yes or no.",
    )
    .await;
    eprintln!("[vision-judge verdict]\n{verdict}");
    let lines: Vec<&str> = verdict.lines().filter(|l| !l.trim().is_empty()).collect();
    let yeses = verdict.to_lowercase().matches("yes").count();
    assert!(
        yeses >= 3,
        "the vision judge must confirm the system's promises in the pixels (yeses={yeses}):\n{}",
        lines.join("\n")
    );
    let _ = mime;
}

/// Ask the vision-capable model a strict question about an image. The
/// judge is deliberately separate from the building agent — one mind
/// builds, another inspects, because self-review is where artifacts lie.
async fn vision_judge(image_b64: &str, question: &str) -> String {
    let provider = opaline_providers::OpenAiCompatible::new(DMR, None);
    use opaline_providers::Message;
    let request = opaline_providers::CompletionRequest {
        model: MODEL.into(),
        system: Some("You are a strict visual inspector. Answer exactly what is asked, nothing more.".into()),
        messages: vec![Message::user_with_images(question.to_string(), vec![("image/png".into(), image_b64.to_string())])],
        tools: vec![],
        max_tokens: Some(1500),
        temperature: Some(0.0),
        effort: None,
    };
    let mut stream = provider.stream_completion(request).await.unwrap();
    use futures::StreamExt;
    let mut text = String::new();
    let mut errors = Vec::new();
    while let Some(event) = stream.next().await {
        match event {
            opaline_providers::ProviderEvent::TextDelta(d) => text.push_str(&d),
            opaline_providers::ProviderEvent::Error { message, .. } => errors.push(message),
            _ => {}
        }
    }
    if text.is_empty() && !errors.is_empty() {
        return format!("JUDGE-STREAM-ERROR: {}", errors.join("; "));
    }
    text
}
