//! Behavioral tests for edit_file's tolerant matching through the real Tool
//! impl: CRLF files, LF needles, byte-exact outcomes on disk. The unit
//! ladder lives in fs.rs; this file pins the end-to-end contract.

use opaline_tools::framework::Tool;
use serde_json::json;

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
async fn crlf_file_lf_needle_edits_and_preserves_crlf() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("code.rs"), "fn main() {\r\n    println!(\"hi\");\r\n}\r\n").unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::fs::EditFile;
    let out = tool
        .execute(
            json!({
                "path": "code.rs",
                "old_string": "    println!(\"hi\");\n",
                "new_string": "    println!(\"bye\");\n",
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "edit must succeed: {}", out.content);
    let after = std::fs::read_to_string(tmp.path().join("code.rs")).unwrap();
    assert_eq!(
        after, "fn main() {\r\n    println!(\"bye\");\r\n}\r\n",
        "the file stays CRLF and no orphan carriage returns survive"
    );
}

#[tokio::test]
async fn multibyte_content_edits_at_exact_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("notes.md"), "# Привет\r\nмир ждёт\r\nпока\r\n").unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::fs::EditFile;
    let out = tool
        .execute(
            json!({
                "path": "notes.md",
                "old_string": "мир ждёт\n",
                "new_string": "все ждут\n",
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "edit must succeed: {}", out.content);
    let after = std::fs::read_to_string(tmp.path().join("notes.md")).unwrap();
    assert_eq!(after, "# Привет\r\nвсе ждут\r\nпока\r\n");
}

#[tokio::test]
async fn ambiguous_match_is_an_error_with_count() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("x.rs"), "foo();\r\nbar();\r\nfoo();\r\n").unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::fs::EditFile;
    let out = tool
        .execute(json!({"path": "x.rs", "old_string": "foo();\n", "new_string": "baz();\n"}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "two occurrences without replace_all must fail");
    assert!(out.content.contains("2 times"), "the error names the count: {}", out.content);
}

#[tokio::test]
async fn non_utf8_file_is_refused_and_left_byte_exact() {
    // O4-18 regression lock: latin-1 byte 0xE9 outside the edit region must
    // survive — the lossy-read-then-rewrite version turned it into U+FFFD
    // across the whole file while reporting success.
    let tmp = tempfile::tempdir().unwrap();
    let original: Vec<u8> = vec![b'a', b'b', b'c', 0xE9, b'd', b'e', b'f'];
    std::fs::write(tmp.path().join("legacy.txt"), &original).unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::fs::EditFile;
    let out = tool
        .execute(
            json!({
                "path": "legacy.txt",
                "old_string": "abc",
                "new_string": "xyz",
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "non-UTF-8 edit must be refused honestly, got: {}", out.content);
    let after = std::fs::read(tmp.path().join("legacy.txt")).unwrap();
    assert_eq!(after, original, "the file must be byte-identical after the refusal");
}

#[tokio::test]
async fn valid_utf8_edit_still_works_after_refusal_path() {
    // O4-18 second half: the honest-refusal path must not regress plain edits.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("plain.txt"), "hello world\n").unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::fs::EditFile;
    let out = tool
        .execute(json!({"path": "plain.txt", "old_string": "world", "new_string": "there"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "valid UTF-8 edit must succeed: {}", out.content);
    assert_eq!(std::fs::read_to_string(tmp.path().join("plain.txt")).unwrap(), "hello there\n");
}

#[tokio::test]
async fn needle_ending_at_eol_without_newline_keeps_every_line_crlf() {
    // O4-19 CRLF regression lock: an LF needle that ends exactly at end of
    // line WITHOUT a trailing `\n` must not absorb the file's `\r` into the
    // replaced range — the edit replaces text, not line endings, and the
    // file keeps every line CRLF. The pre-fix end_byte extension swallowed
    // the \r of the closing line even when the needle never covered the
    // newline, producing one mixed LF line in an otherwise-CRLF file.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("code.rs"), "alpha\r\nbeta\r\ngamma\r\n").unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::fs::EditFile;
    let out = tool
        .execute(
            json!({
                "path": "code.rs",
                // needle ends AT the line end — no trailing newline
                "old_string": "beta",
                "new_string": "BETA",
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "edit must succeed: {}", out.content);
    let after = std::fs::read(tmp.path().join("code.rs")).unwrap();
    assert_eq!(
        after, b"alpha\r\nBETA\r\ngamma\r\n",
        "every line stays CRLF — no mixed endings after the edit"
    );
    // Multi-line variant: needle spanning lines but ending without \n.
    std::fs::write(tmp.path().join("code.rs"), "alpha\r\nbeta\r\ngamma\r\n").unwrap();
    let out2 = tool
        .execute(
            json!({
                "path": "code.rs",
                "old_string": "alpha\nbeta",
                "new_string": "one\ntwo",
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out2.is_error, "multi-line edit must succeed: {}", out2.content);
    let after2 = std::fs::read(tmp.path().join("code.rs")).unwrap();
    assert_eq!(after2, b"one\r\ntwo\r\ngamma\r\n", "multi-line CRLF preserved");
}

#[tokio::test]
async fn read_file_on_empty_file_returns_empty_not_error() {
    // O4-19 regression lock: offset 0 of a 0-byte file is not "beyond end".
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("empty.txt"), b"").unwrap();
    let (_store, mut ctx) = ctx(&tmp);
    let tool = opaline_tools::fs::ReadFile;
    let out = tool
        .execute(json!({"path": "empty.txt"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "empty file must read as empty, got: {}", out.content);
    assert!(out.content.contains("0 bytes"), "header reports emptiness: {}", out.content);
}
