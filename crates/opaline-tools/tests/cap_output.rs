//! Middle-truncation of tool output — the Freehand refinement. The
//! thesis under test: beginnings carry structure, ENDINGS carry
//! conclusions (test summaries, final error lines), and head-only
//! truncation throws the conclusion away precisely when output is large
//! enough to matter. Plus the hard-won Unicode lesson: byte caps never
//! split a multi-byte character.

use opaline_tools::framework::cap_output;

fn ctx() -> (opaline_storage::Store, opaline_tools::ToolContext) {
    let store = opaline_storage::Store::open_memory().unwrap();
    store.lock().execute(
        "INSERT INTO sessions (id, workspace, model, permission_mode, created_at, updated_at) VALUES ('s', 'w', 'm', 'ask', 0, 0)",
        [],
    ).unwrap();
    let ctx = opaline_tools::ToolContext {
        cwd: std::path::PathBuf::from("."),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(store.clone()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    };
    (store, ctx)
}

#[test]
fn small_output_passes_through_untouched() {
    let (_store, mut ctx) = ctx();
    let out = cap_output("tiny".to_string(), 1000, "test", &mut ctx, false);
    assert_eq!(out.content, "tiny");
    assert!(out.evidence.is_none(), "no spillover for small output");
}

#[test]
fn large_output_keeps_head_AND_tail() {
    let (_store, mut ctx) = ctx();
    // Structure at the top, bulk in the middle, conclusion at the end —
    // the canonical shape of build/test output.
    let head = "COMPILING crate-one\nCOMPILING crate-two\n".repeat(2);
    let bulk = "x".repeat(4000);
    let tail = "\nfailures:\n    integration::api_timeout\ntest result: FAILED. 1 passed; 1 failed";
    let full = format!("{head}{bulk}{tail}");
    let total = full.len();

    let out = cap_output(full, 1000, "test", &mut ctx, false);

    assert!(out.content.contains("COMPILING crate-one"), "the head survives:\n{}", &out.content[..200.min(out.content.len())]);
    assert!(
        out.content.contains("test result: FAILED"),
        "the CONCLUSION survives — the whole point of middle truncation:\n{}",
        &out.content[out.content.len().saturating_sub(300)..]
    );
    assert!(out.content.contains("bytes omitted"), "the omission is announced");
    assert!(out.content.contains(&total.to_string()), "the total size is reported");
    // The middle bulk is what's actually missing.
    let x_run = out.content.matches('x').count();
    assert!(x_run < 1000, "the bulk middle is what gets cut, found {x_run} x's");
}

#[test]
fn the_omission_note_points_at_evidence_with_byte_offsets() {
    let (store, mut ctx) = ctx();
    let full = "a".repeat(5000);
    let out = cap_output(full, 1000, "test", &mut ctx, false);
    assert!(out.evidence.is_some(), "spillover stores the full bytes");
    assert!(out.content.contains("evidence_fetch"), "retrieval pointer present");
    assert!(out.content.contains("evidence_search"), "search pointer present");

    // The stored evidence is byte-complete — the index is the truth.
    let meta = out.evidence.unwrap();
    assert_eq!(meta.byte_len, 5000);
    let stored = opaline_storage::EvidenceStore::new(store)
        .fetch(meta.id, 0, 6000)
        .unwrap()
        .expect("the evidence row exists");
    assert_eq!(stored.len(), 5000);
}

#[test]
fn cyrillic_never_splits_mid_character() {
    let (_store, mut ctx) = ctx();
    // Cyrillic is two bytes per char in UTF-8 — a byte-cap landing on an
    // odd boundary panics a naive slice. Build output where head-cap and
    // tail-start both land mid-character if the boundary math is wrong.
    let unit = "привет-мир-"; // 21 bytes, all multibyte chars
    let full = unit.repeat(300);
    // Caps chosen hostile: odd numbers misalign any even-width encoding.
    for cap in [999usize, 1001, 777, 333] {
        let out = cap_output(full.clone(), cap, "test", &mut ctx, false);
        // Reaching here at all is half the test — the panic is the bug.
        // The other half: output remains valid UTF-8 by construction
        // (Rust strings enforce it), and content is present.
        assert!(!out.content.is_empty());
        assert!(out.content.contains('п'), "cyrillic head survives at cap {cap}");
    }
}

#[test]
fn error_outputs_get_the_same_treatment() {
    let (_store, mut ctx) = ctx();
    // Compiler errors: the FIRST error orients, the LAST error is usually
    // the actionable one — both must survive.
    let first = "error[E0308]: first type mismatch\n".to_string();
    let bulk = "note: expanded macro noise\n".repeat(200);
    let last = "error[E0599]: THE ACTUAL FAILURE — no method named `render`\n";
    let full = format!("{first}{bulk}{last}");
    let out = cap_output(full, 800, "test", &mut ctx, true);
    assert!(out.is_error, "error flag passes through");
    assert!(out.content.contains("first type mismatch"));
    assert!(out.content.contains("THE ACTUAL FAILURE"), "the actionable error survives truncation");
}
