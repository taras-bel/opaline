//! O8-08 slice 3 pins — the shell `background` flag and the terminal
//! tools through the real Tool interface, end to end: execute returns
//! immediately, output lands in the ring, exit codes arrive, the handle
//! lifecycle is honest. Commands are deliberately trivial (`echo` works
//! in both sh and cmd) because the heavy process-lifecycle pins live in
//! proc_session_pipe.rs — this file proves the WIRING, not the OS.

use std::time::{Duration, Instant};

use opaline_tools::framework::{Tool, ToolContext};
use opaline_tools::proc_session::manager::{ProcessSessionManager, SessionState};
use serde_json::json;

fn ctx_with_manager(
    workspace: &std::path::Path,
    manager: std::sync::Arc<ProcessSessionManager>,
) -> ToolContext {
    ToolContext {
        cwd: workspace.to_path_buf(),
        session_id: "sess-bg".into(),
        turn_seq: 0,
        evidence: opaline_storage::EvidenceStore::new(
            opaline_storage::Store::open_memory().unwrap(),
        ),
        derived_from_untrusted: false,
        process_sessions: manager,
    }
}

async fn wait_for_state(
    manager: &ProcessSessionManager,
    handle: &str,
    deadline: Duration,
) -> Option<SessionState> {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if let Some(e) = manager.list("sess-bg").into_iter().find(|e| e.handle == handle) {
            if e.state_now() != SessionState::Running {
                return Some(e.state_now());
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

fn handle_from_output(content: &str) -> String {
    content
        .split_whitespace()
        .find(|w| w.starts_with("proc_"))
        .unwrap_or_else(|| panic!("output carries a session handle: {content}"))
        .to_string()
}

#[tokio::test]
async fn shell_background_returns_immediately_and_output_is_readable() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx_with_manager(dir.path(), manager.clone());
    let shell = opaline_tools::shell::Shell::default();

    let started = Instant::now();
    let out = shell
        .execute(json!({"command": "echo managed-bg-pin", "background": true}), &mut ctx)
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "background returns without waiting for the process"
    );
    assert!(!out.is_error, "spawn succeeds: {}", out.content);
    assert!(out.content.contains("started background session"), "shape: {}", out.content);
    let handle = handle_from_output(&out.content);

    // The process exits quickly; the state machine notices.
    let state = wait_for_state(&manager, &handle, Duration::from_secs(10)).await;
    assert!(
        matches!(state, Some(SessionState::Exited(0))),
        "echo exits zero: {state:?}"
    );

    // terminal_read through the real Tool interface serves the output.
    let reader = opaline_tools::proc_session::tools::TerminalRead;
    let read_out = reader
        .execute(json!({"handle": handle}), &mut ctx)
        .await
        .unwrap();
    assert!(read_out.content.contains("managed-bg-pin"), "payload arrived: {}", read_out.content);
    assert!(read_out.content.contains("exited(code=0)"), "header honest: {}", read_out.content);
}

#[tokio::test]
async fn shell_background_plus_sandbox_is_an_honest_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx_with_manager(dir.path(), manager.clone());
    let shell = opaline_tools::shell::Shell::default();

    let out = shell
        .execute(
            json!({"command": "echo never-runs", "background": true, "sandbox": true}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "the combination is refused");
    assert!(out.content.contains("not supported"), "honest reason: {}", out.content);
    assert!(
        manager.list("sess-bg").is_empty(),
        "a refused combination starts NO process — no pretend-sandbox on the host"
    );
}

#[test]
fn background_flag_does_not_change_risk_classification() {
    let shell = opaline_tools::shell::Shell::default();
    for command in ["echo hi", "echo hi > out.txt", "cargo build", "rm -rf target"] {
        let fg = shell.risk(&json!({"command": command}));
        let bg = shell.risk(&json!({"command": command, "background": true}));
        assert_eq!(fg, bg, "risk identical with and without background for: {command}");
    }
}

#[tokio::test]
async fn terminal_read_unknown_handle_is_one_honest_error() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx_with_manager(dir.path(), manager);
    let reader = opaline_tools::proc_session::tools::TerminalRead;
    let out = reader
        .execute(json!({"handle": "proc_00000000"}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.content.contains("unknown terminal handle"), "{}", out.content);
}

#[tokio::test]
async fn terminal_close_on_exited_session_is_valid_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx_with_manager(dir.path(), manager.clone());
    let shell = opaline_tools::shell::Shell::default();
    let out = shell
        .execute(json!({"command": "echo quick", "background": true}), &mut ctx)
        .await
        .unwrap();
    let handle = handle_from_output(&out.content);
    wait_for_state(&manager, &handle, Duration::from_secs(10)).await;

    let closer = opaline_tools::proc_session::tools::TerminalClose;
    let close_out = closer.execute(json!({"handle": handle}), &mut ctx).await.unwrap();
    assert!(!close_out.is_error, "closing the exited is cleanup: {}", close_out.content);
    assert!(close_out.content.contains("closed"));
}

#[test]
fn terminal_tools_risk_classes_are_the_spec() {
    use opaline_tools::framework::RiskClass;
    use opaline_tools::proc_session::tools::{TerminalClose, TerminalList, TerminalRead};
    assert_eq!(TerminalRead.risk(&json!({})), RiskClass::Read);
    assert_eq!(TerminalList.risk(&json!({})), RiskClass::Read);
    assert_eq!(TerminalClose.risk(&json!({})), RiskClass::Write);
    // Parallel safety: reads may ride a batch, close may not.
    assert!(TerminalRead.parallel_safe(&json!({})));
    assert!(!TerminalClose.parallel_safe(&json!({})));
}

#[tokio::test]
async fn terminal_close_all_closes_only_what_the_caller_owns() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx_with_manager(dir.path(), manager.clone());
    let shell = opaline_tools::shell::Shell::default();

    // Two sessions owned by the caller, one owned by somebody else.
    for _ in 0..2 {
        let out = shell
            .execute(json!({"command": "echo owned", "background": true}), &mut ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
    }
    ctx.session_id = "sess-foreign".into();
    let foreign_out = shell
        .execute(json!({"command": "echo foreign", "background": true}), &mut ctx)
        .await
        .unwrap();
    let foreign_handle = handle_from_output(&foreign_out.content);
    ctx.session_id = "sess-bg".into();

    let closer = opaline_tools::proc_session::tools::TerminalClose;
    let out = closer.execute(json!({"handle": "all"}), &mut ctx).await.unwrap();
    assert!(!out.is_error, "all-close succeeds: {}", out.content);
    assert!(out.content.contains("closed 2 sessions"), "count honest: {}", out.content);

    // The caller's registry is empty; the foreign session is untouched.
    assert!(manager.list("sess-bg").iter().all(|e| e.state_now() != opaline_tools::proc_session::manager::SessionState::Running));
    assert!(
        manager.list("sess-foreign").iter().any(|e| e.handle == foreign_handle),
        "the foreign session survives a close-all it does not own"
    );
}
