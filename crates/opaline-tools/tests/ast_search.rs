//! ast_search integration against the real ast-grep binary — skipped
//! honestly when the binary is absent (OPALINE_AST_GREP or PATH), never
//! green-by-skip on a machine that has it.

use opaline_tools::framework::Tool;
use serde_json::json;

fn ctx(tmp: &tempfile::TempDir) -> opaline_tools::ToolContext {
    let store = opaline_storage::Store::open_memory().unwrap();
    store.lock().execute(
        "INSERT INTO sessions (id, workspace, model, permission_mode, created_at, updated_at) VALUES ('s', 'w', 'm', 'ask', 0, 0)",
        [],
    ).unwrap();
    opaline_tools::ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(store),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    }
}

fn binary_available() -> bool {
    opaline_tools::ast_grep::resolve_ast_grep().is_some()
}

#[tokio::test]
async fn structural_search_matches_syntax_not_text() {
    if !binary_available() {
        eprintln!("ast-grep absent — skipping (install or set OPALINE_AST_GREP)");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("sample.rs"),
        "fn main() {\n    let x = compute(1, 2);\n    let y = compute(3, compute(4, 5));\n}\nfn compute(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("unrelated.py"), "compute(1, 2)\n").unwrap();

    let mut ctx = ctx(&tmp);
    let tool = opaline_tools::ast_grep::AstSearch;
    let out = tool
        .execute(json!({"pattern": "compute($$$)", "lang": "rust"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "search runs: {}", out.content);
    // the rust file matches; the python file does NOT — language filtering
    // is by extension, and textually identical content in another language
    // is correctly invisible
    assert!(out.content.contains("sample.rs"), "the rust file matches: {}", out.content);
    assert!(!out.content.contains("unrelated.py"), "other languages never leak in: {}", out.content);
    // byte offsets are real: 3 call sites in the sample
    assert!(out.content.contains("3 match(es)"), "all three call sites found: {}", out.content);
}

#[tokio::test]
async fn invalid_inputs_fail_closed() {
    if !binary_available() {
        eprintln!("ast-grep absent — skipping");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let tool = opaline_tools::ast_grep::AstSearch;

    // flag-shaped pattern rejected before the binary ever sees it
    let out = tool.execute(json!({"pattern": "--json", "lang": "rust"}), &mut ctx).await.unwrap();
    assert!(out.is_error, "flag-shaped pattern refused");
    // unknown language
    let out = tool.execute(json!({"pattern": "x()", "lang": "cobol"}), &mut ctx).await.unwrap();
    assert!(out.is_error, "unsupported language refused");
    // escaping path
    let out = tool.execute(json!({"pattern": "x()", "lang": "rust", "paths": ["../../"]}), &mut ctx).await.unwrap();
    assert!(out.is_error, "traversal refused: {}", out.content);
}

#[tokio::test]
async fn replace_two_phase_expands_metavars_and_hash_pins_toctou() {
    if !binary_available() {
        eprintln!("ast-grep absent — skipping");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("calls.rs"),
        "fn main() {\n    let x = compute(1, 2);\n    let y = compute(9, 8);\n}\nfn compute(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    let mut ctx = ctx(&tmp);
    let tool = opaline_tools::ast_grep::AstReplace;

    // preview: nothing written, hashes offered
    let out = tool
        .execute(json!({"pattern": "compute($A, $B)", "rewrite": "sum($A, $B)", "lang": "rust"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "preview runs: {}", out.content);
    assert!(out.content.contains("PREVIEW"), "default is preview: {}", out.content);
    assert!(
        !std::fs::read_to_string(tmp.path().join("calls.rs")).unwrap().contains("sum("),
        "preview never writes"
    );
    // extract the offered hashes json
    let marker = "expected_hashes=";
    let json_start = out.content.find(marker).expect("hashes offered") + marker.len();
    let hashes: serde_json::Value = serde_json::from_str(out.content[json_start..].trim()).unwrap();
    let hash_map = hashes.as_object().unwrap().clone();

    // drift: an outside writer touches the file — apply must REFUSE wholesale
    let drifted = std::fs::read_to_string(tmp.path().join("calls.rs")).unwrap() + "
// touched by someone else
";
    std::fs::write(tmp.path().join("calls.rs"), drifted).unwrap();
    let out = tool
        .execute(
            json!({"pattern": "compute($A, $B)", "rewrite": "sum($A, $B)", "lang": "rust", "apply": true, "expected_hashes": hash_map}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "drift refuses the apply: {}", out.content);
    assert!(out.content.contains("changed since the preview"), "the refusal names why: {}", out.content);

    // missing hashes are refused even with a clean tree
    let out = tool
        .execute(json!({"pattern": "compute($A, $B)", "rewrite": "sum($A, $B)", "lang": "rust", "apply": true}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "apply without hashes refused");

    // clean flow: restore, fresh preview, apply — metavariables expanded
    std::fs::write(
        tmp.path().join("calls.rs"),
        "fn main() {\n    let x = compute(1, 2);\n    let y = compute(9, 8);\n}\nfn compute(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    let preview = tool
        .execute(json!({"pattern": "compute($A, $B)", "rewrite": "sum($A, $B)", "lang": "rust"}), &mut ctx)
        .await
        .unwrap();
    let start = preview.content.find(marker).unwrap() + marker.len();
    let hashes2: serde_json::Value = serde_json::from_str(preview.content[start..].trim()).unwrap();
    let out = tool
        .execute(
            json!({"pattern": "compute($A, $B)", "rewrite": "sum($A, $B)", "lang": "rust", "apply": true, "expected_hashes": hashes2.as_object().unwrap()}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "clean apply succeeds: {}", out.content);
    let result = std::fs::read_to_string(tmp.path().join("calls.rs")).unwrap();
    assert!(result.contains("sum(1, 2)"), "metavars expanded in place: {result}");
    assert!(result.contains("sum(9, 8)"), "second match rewritten: {result}");
    assert!(
        result.contains("fn compute(a: i32, b: i32)"),
        "the definition survives — only call sites matched: {result}"
    );
}
