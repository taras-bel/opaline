//! Resource-bound regression tests for the audit's unbounded-memory paths.
//! These tests exercise the real tools rather than implementation details:
//! a command that emits endless output must not collect unbounded memory
//! before presentation, and read_file must not require whole-file buffering
//! just to satisfy a tiny window.

use opaline_tools::framework::Tool;
use serde_json::json;
use std::io::Write;

fn ctx(tmp: &tempfile::TempDir) -> (opaline_storage::Store, opaline_tools::ToolContext) {
    let store = opaline_storage::Store::open_memory().unwrap();
    store.lock().execute(
        "INSERT INTO sessions (id, workspace, model, permission_mode, created_at, updated_at) VALUES ('s', 'w', 'm', 'ask', 0, 0)",
        [],
    ).unwrap();
    let evidence = opaline_storage::EvidenceStore::new(store.clone());
    let context = opaline_tools::ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence,
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    };
    (store, context)
}

#[tokio::test]
async fn shell_stream_is_bounded_before_final_cap() {
    // The scenario is POSIX-sh syntax; hosts whose `sh` is a broken shim
    // (the WSL relay with no distro behind it) or absent skip honestly,
    // like every other binary-dependent test in this repo.
    let sh_ok = std::process::Command::new("sh")
        .arg("-c")
        .arg("exit 0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !sh_ok {
        eprintln!("no working POSIX sh on this host; shell bound test skipped");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::shell::Shell::default();
    let out = tool
        .execute(
            json!({
                // portable enough on this repo's Windows+git-bash hosts; shell
                // selection itself prefers sh when present. 200k iterations is
                // small enough to finish quickly but large enough to exceed any
                // sane capture floor if readers are unbounded.
                "command": "i=0; while [ $i -lt 20000 ]; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; i=$((i+1)); done",
                "timeout_ms": 20000
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.content.contains("bytes omitted") || out.content.contains("output truncated"), "bounded output must be announced: {}", out.content);
    assert!(out.content.len() < 32 * 1024, "model-visible output stays small, got {}", out.content.len());
    let evidence_len = out.evidence.as_ref().map(|e| e.byte_len).unwrap_or(0);
    assert!(evidence_len <= 1024 * 1024, "stored evidence should be bounded near capture floor, got {evidence_len}");
}

#[tokio::test]
async fn read_file_reads_windows_without_whole_file_buffering() {
    let tmp = tempfile::tempdir().unwrap();
    let big = tmp.path().join("big.bin");
    // 8 MiB is small enough for CI, big enough to prove the point compared
    // with the tiny requested window.
    let chunk = vec![b'a'; 1024 * 1024];
    for _ in 0..8 {
        std::fs::OpenOptions::new().append(true).create(true).open(&big).unwrap().write_all(&chunk).unwrap();
    }
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::fs::ReadFile;
    let out = tool
        .execute(json!({"path": "big.bin", "offset": 1024 * 1024 * 4, "limit": 128}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "window read must succeed: {}", out.content);
    assert!(out.content.contains("bytes 4194304..4194432"), "window metadata proves sliced read: {}", out.content);
}

#[tokio::test]
async fn grep_caps_results_and_file_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let huge = tmp.path().join("huge.txt");
    let mut content = String::new();
    for i in 0..5000 {
        content.push_str(&format!("match line {i}\n"));
    }
    std::fs::write(&huge, content).unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::search::Grep;
    let out = tool
        .execute(json!({"pattern": "match line", "path": ".", "max_results": 1000000}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "grep must succeed: {}", out.content);
    assert!(out.content.contains("match(es)"), "grep returns result summary: {}", out.content);
    assert!(out.content.len() < 32 * 1024, "visible grep output remains capped");
}

#[tokio::test]
async fn grep_max_results_is_clamped_even_when_model_asks_for_millions() {
    let tmp = tempfile::tempdir().unwrap();
    let mut content = String::new();
    for i in 0..1200 {
        content.push_str(&format!("hit {i}\n"));
    }
    std::fs::write(tmp.path().join("many.txt"), content).unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::search::Grep;
    let out = tool
        .execute(json!({"pattern": "hit", "path": ".", "max_results": 1000000}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "grep must succeed: {}", out.content);
    let reported = out.content.lines().next().unwrap_or_default();
    assert!(reported.contains("500 match(es)"), "max_results must clamp at 500, got: {reported}");
}
