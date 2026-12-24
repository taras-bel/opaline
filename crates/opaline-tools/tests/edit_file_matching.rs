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
