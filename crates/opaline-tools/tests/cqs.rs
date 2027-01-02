//! Code-intelligence tools against the REAL cqs binary and a controlled
//! fixture workspace — no mocks. The semantic proof is the point: the
//! query vocabulary deliberately never appears in the fixture code, so a
//! correct ranking can only come from embeddings, not text matching.

use opaline_tools::cqs::*;
use opaline_tools::framework::{Tool, ToolContext};
use std::process::Command;

/// A small Rust fixture with semantically distinct modules. The git init
/// is not decoration: cqs anchors its project root at `.git`, and without
/// it the index falls back to a slot at $HOME — the incident that shaped
/// the tools' own guard.
fn fixture_workspace() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("main.rs"),
        "mod auth;\nmod cache;\nmod retry;\n\nfn main() {\n    let token = auth::login_with_oauth(\"u\", \"p\");\n    let client = retry::RetryingClient::new(3);\n    let data = client.fetch_with_backoff(\"https://api.example.com\");\n    cache::store_in_redis(&token, &data);\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("auth.rs"),
        "/// Authenticates a user against the OAuth provider and returns a session token.\npub fn login_with_oauth(user: &str, pass: &str) -> String {\n    format!(\"token-for-{user}-{}\", pass.len())\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("retry.rs"),
        "/// HTTP client that retries failed requests with exponential backoff.\npub struct RetryingClient {\n    pub max_attempts: u32,\n}\n\nimpl RetryingClient {\n    pub fn new(max_attempts: u32) -> Self {\n        Self { max_attempts }\n    }\n\n    /// Fetches a URL, retrying with exponential backoff on failure.\n    pub fn fetch_with_backoff(&self, url: &str) -> String {\n        format!(\"body-of-{url}-{}\", self.max_attempts)\n    }\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("cache.rs"),
        "/// Stores a value in the Redis cache under the given key with TTL.\npub fn store_in_redis(key: &str, value: &str) {\n    let _ = (key, value);\n}\n",
    )
    .unwrap();
    for args in [vec!["init"], vec!["add", "-A"]] {
        let status = Command::new("git")
            .args(&args)
            .current_dir(tmp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git must be available for the fixture — it is a hard dependency of opaline itself");
        assert!(status.status.success(), "git {:?} failed", args);
    }
    let status = Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "fixture"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(status.status.success(), "git commit failed");
    tmp
}

fn ctx(tmp: &tempfile::TempDir) -> ToolContext {
    ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    }
}

fn cqs_available() -> bool {
    if resolve_cqs().is_some() {
        return true;
    }
    eprintln!("cqs binary not installed — skipping (set OPALINE_CQS or install to %APPDATA%/opaline/bin)");
    false
}

#[tokio::test]
async fn search_finds_code_by_concept_not_keywords() {
    if !cqs_available() {
        return;
    }
    let tmp = fixture_workspace();
    let mut ctx = ctx(&tmp);
    // The query's distinctive vocabulary appears NOWHERE in the fixture
    // code: grep for "resilient" or "remote" and you get nothing — yet the
    // retry client must rank top. That is what semantic retrieval means;
    // the query was calibrated against the real binary, not wished into
    // being (over-abstracted queries honestly score below threshold).
    let out = CodeSearch
        .execute(serde_json::json!({"query": "resilient fetching when remote calls fail"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "search errored: {}", out.content);
    assert!(
        out.content.contains("retry.rs"),
        "semantic search must rank the retry module top for a resilience query: {}",
        out.content.chars().take(500).collect::<String>()
    );
}

#[tokio::test]
async fn impact_traces_real_callers() {
    if !cqs_available() {
        return;
    }
    let tmp = fixture_workspace();
    let mut ctx = ctx(&tmp);
    let out = CodeImpact
        .execute(serde_json::json!({"symbol": "fetch_with_backoff"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "impact errored: {}", out.content);
    assert!(
        out.content.contains("main"),
        "impact must find main as the caller of fetch_with_backoff: {}",
        out.content.chars().take(500).collect::<String>()
    );
}

#[tokio::test]
async fn gather_assembles_task_context() {
    if !cqs_available() {
        return;
    }
    let tmp = fixture_workspace();
    let mut ctx = ctx(&tmp);
    let out = CodeGather
        .execute(serde_json::json!({"task": "add jitter to the retry delay"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "gather errored: {}", out.content);
    assert!(
        out.content.contains("retry.rs"),
        "gather for a retry-change task must include the retry module: {}",
        out.content.chars().take(500).collect::<String>()
    );
}

#[tokio::test]
async fn missing_git_anchor_is_a_clean_error_not_a_home_index() {
    if !cqs_available() {
        return;
    }
    // No git init — the guard must fire before cqs ever runs, because the
    // fallback would index the user's entire profile. This test is the
    // regression lock on the incident that shaped prepare().
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("lonely.rs"), "fn main() {}\n").unwrap();
    let mut ctx = ctx(&tmp);
    let out = CodeSearch
        .execute(serde_json::json!({"query": "anything"}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "a git-less workspace must be a clean error, not a silent home-profile index");
    assert!(out.content.contains(".git"), "the error names the anchor requirement: {}", out.content);
}

#[tokio::test]
async fn stale_lockfiles_are_cleared_and_indexing_recovers() {
    if !cqs_available() {
        return;
    }
    let tmp = fixture_workspace();
    let mut ctx = ctx(&tmp);
    // First search builds the index honestly.
    let first = CodeSearch
        .execute(serde_json::json!({"query": "oauth token authentication"}), &mut ctx)
        .await
        .unwrap();
    assert!(!first.is_error, "baseline search errored: {}", first.content);

    // Plant the exact corpse a killed cqs process leaves behind: both
    // lockfiles, no live owner. The next search must clear them and
    // recover — before the fix this bricked the workspace permanently.
    let cqs_dir = tmp.path().join(".cqs");
    std::fs::write(cqs_dir.join("slots.lock"), b"12345").unwrap();
    std::fs::write(cqs_dir.join("slots").join("default").join("index.hnsw.lock"), b"12345").unwrap();

    let second = CodeSearch
        .execute(serde_json::json!({"query": "redis cache storage"}), &mut ctx)
        .await
        .unwrap();
    assert!(!second.is_error, "search behind a stale lock must recover: {}", second.content);
    assert!(
        second.content.contains("cache.rs"),
        "recovered search still returns real results: {}",
        second.content.chars().take(400).collect::<String>()
    );
}
