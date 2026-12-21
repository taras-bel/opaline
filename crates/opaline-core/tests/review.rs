//! Review panel orchestration mechanics — the scripted half of the
//! verification. What must hold:
//!
//! 1. Every specialist in the roster receives the diff and its own
//!    checklist — proven by the scripted provider keying responses to the
//!    system prompt content.
//! 2. The evidence gate rejects hallucinated quotes in deterministic code
//!    — a finding quoting lines absent from the diff never reaches the
//!    report, no matter how confident the model sounded.
//! 3. Findings at the same root cause (same file, nearby lines) merge —
//!    one root cause, one finding.
//! 4. Unparseable specialist output is preserved in the appendix, never
//!    silently dropped — silent emptiness is the panel's worst outcome.
//! 5. Specialists run concurrently — wall time proves it, not just code
//!    reading: serialized execution of 5 specialists at 100ms each would
//!    take half a second; parallel takes one hundred milliseconds.
//!
//! Detection quality on real models is the live-verification half.

use opaline_core::{
    dedup, parse_findings, passes_evidence_gate, run_panel, AgentRuntime, DenyAll, Finding,
    PermissionEngine, PermissionMode, Severity,
};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const DIFF: &str = "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,3 +1,6 @@
 fn main() {
+    let v: Vec<i32> = Vec::new();
+    let x = v[0];
+    println!(\"{}\", x);
 }
";

/// Responses keyed on the system prompt: each specialist gets its own
/// scripted payload — correctness returns one REAL finding plus one
/// HALLUCINATED one, security returns a duplicate of the real finding,
/// others return empty or unstructured output. Concurrency is proven by
/// the inflight high-water mark, NOT wall time: a loaded CI runner owes
/// no 400ms to anyone, but strict serialization can never lift the gauge
/// past 1 no matter how fast the machine is.
struct PanelScriptedProvider {
    calls: AtomicUsize,
    inflight: AtomicUsize,
    max_inflight: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for PanelScriptedProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inflight.fetch_add(1, Ordering::SeqCst);
        let now = self.inflight.load(Ordering::SeqCst);
        self.max_inflight.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        self.inflight.fetch_sub(1, Ordering::SeqCst);
        let system = req.system.as_deref().unwrap_or("");
        // The retry is detectable by the correction marker in the user
        // messages — the scripted responses below key on it to test BOTH
        // branches: recovery on correction, and perpetual garbage.
        let is_retry = req.messages.iter().any(|m| {
            m.parts.iter().any(|p| matches!(p, opaline_providers::Part::Text { text } if text.contains("VALIDATION FAILURE")))
        });
        let payload = if system.contains("correctness specialist") {
            r#"[{"severity":"critical","path":"src/main.rs","line":3,"quote":"let x = v[0];","title":"out-of-bounds on empty vec","detail":"v is empty, index 0 panics at startup"},
{"severity":"critical","path":"src/hallucinated.rs","line":99,"quote":"unsafe_eval(user_input)","title":"invented file","detail":"this file does not exist in the diff"}]"#
        } else if system.contains("security specialist") {
            // Same root cause as the correctness finding, three lines
            // apart in the specialist's own counting — must merge.
            r#"[{"severity":"major","path":"src/main.rs","line":2,"quote":"let x = v[0];","title":"panic reachable from input","detail":"empty input reaches the index"}]"#
        } else if system.contains("simplification specialist") {
            if is_retry {
                // The correction taught it: valid contract, honest empty.
                "[]"
            } else {
                "I looked at the diff and honestly the code seems fine to me, no JSON here."
            }
        } else if system.contains("edge-case") {
            // Perpetual garbage — even corrected, this one cannot comply.
            // The appendix path stays tested through it.
            "no json, never json, not ever"
        } else {
            "[]"
        };
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::TextDelta(payload.to_string()),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }

    fn name(&self) -> &str {
        "panel-scripted"
    }
}

fn panel_runtime(provider: Arc<PanelScriptedProvider>, dir: &std::path::Path) -> Arc<AgentRuntime> {
    let store = opaline_storage::Store::open(dir).unwrap();
    Arc::new(AgentRuntime::new(
        provider,
        Vec::new(),
        store,
        PermissionEngine::new(PermissionMode::Auto),
        Arc::new(DenyAll),
        "panel-test",
        dir.to_path_buf(),
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn panel_fans_out_gates_dedups_and_preserves_unstructured() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(PanelScriptedProvider { calls: AtomicUsize::new(0), inflight: AtomicUsize::new(0), max_inflight: AtomicUsize::new(0) });
    let runtime = panel_runtime(provider.clone(), dir.path());

    let outcome = run_panel(runtime, None, DIFF, false).await;

    // Parallelism: strict serialization can never lift the inflight
    // high-water mark past 1 — machine speed is irrelevant to the proof.
    // (The 400ms wall-clock bound this replaces flaked on a loaded windows
    // CI runner: correct concurrency, slow machine.)
    let max_inflight = provider.max_inflight.load(Ordering::SeqCst);
    assert!(
        max_inflight >= 2,
        "specialists never overlapped (max inflight {max_inflight}) — the panel is serialized"
    );

    // The evidence gate: the hallucinated.rs finding must be gone.
    assert_eq!(outcome.report.gate_rejected, 1, "hallucinated quote survived the gate");
    assert!(
        outcome.report.findings.iter().all(|f| f.path != "src/hallucinated.rs"),
        "hallucinated path present in findings"
    );

    // Dedup: correctness critical + security major at the same root cause
    // merge into ONE finding — critical severity wins, both specialists
    // credited.
    assert_eq!(outcome.report.findings.len(), 1, "findings: {:?}", outcome.report.findings);
    let merged = &outcome.report.findings[0];
    assert_eq!(merged.severity, Severity::Critical);
    assert!(merged.specialist.contains("correctness"));
    assert!(merged.specialist.contains("security"));

    // The retry discipline, both branches: simplification's first output
    // was prose — the correction run recovered it to a valid (empty)
    // contract response, so it never reaches the appendix. Edge-cases is
    // perpetual garbage — corrected once, still noncompliant, and the
    // appendix preserves its output verbatim.
    assert_eq!(outcome.report.unstructured.len(), 1);
    assert_eq!(outcome.report.unstructured[0].0, "edge-cases");
    assert!(outcome.report.unstructured[0].1.contains("never json"));
    assert!(
        outcome.report.retried.iter().any(|n| n == "simplification"),
        "the recovery is reported as a retry: {:?}",
        outcome.report.retried
    );
    assert!(
        outcome.report.retried.iter().any(|n| n.contains("edge-cases")),
        "the exhausted retry is reported too: {:?}",
        outcome.report.retried
    );

    // The markdown report surfaces all of it.
    assert!(outcome.markdown.contains("out-of-bounds"));
    assert!(outcome.markdown.contains("unstructured"));
    assert!(outcome.markdown.contains("1 rejected"));
    assert!(outcome.markdown.contains("validation retries"), "retries ride the report");
}

#[test]
fn evidence_gate_accepts_whitespace_drift_but_not_invention() {
    let real = Finding {
        severity: Severity::Major,
        specialist: "t".into(),
        path: "src/main.rs".into(),
        line: 3,
        quote: "let x = v[0];".into(),
        title: "t".into(),
        detail: "d".into(),
    };
    assert!(passes_evidence_gate(&real, DIFF));

    // Whitespace-drifted copy still passes — specialists copy loosely
    // around indentation, and a nitpicking gate trains users to ignore
    // the panel.
    let drifted = Finding { quote: "  let   x  =  v[0]; ".into(), ..real.clone() };
    assert!(passes_evidence_gate(&drifted, DIFF));

    let invented_quote = Finding { quote: "eval(user_input)".into(), ..real.clone() };
    assert!(!passes_evidence_gate(&invented_quote, DIFF));

    let wrong_file = Finding { path: "src/other.rs".into(), ..real.clone() };
    assert!(!passes_evidence_gate(&wrong_file, DIFF));

    let empty_quote = Finding { quote: "   ".into(), ..real.clone() };
    assert!(!passes_evidence_gate(&empty_quote, DIFF));
}

#[test]
fn lenient_parse_survives_prose_wrapping() {
    let wrapped = "Here are my findings:\n```json\n[{\"severity\":\"minor\",\"path\":\"a.rs\",\"line\":1,\"quote\":\"x\",\"title\":\"t\",\"detail\":\"d\"}]\n```\nHope this helps.";
    let parsed = parse_findings("test", wrapped).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].specialist, "test");

    assert!(parse_findings("test", "no array at all").is_none());
    assert!(parse_findings("test", "[{broken json]").is_none());
    assert_eq!(parse_findings("test", "[]").unwrap().len(), 0);
}

#[test]
fn dedup_merges_by_quote_overlap_losslessly() {
    let base = Finding {
        severity: Severity::Minor,
        specialist: "a".into(),
        path: "f.rs".into(),
        line: 10,
        quote: "let x = v[0];".into(),
        title: "low".into(),
        detail: "first detail".into(),
    };
    // Same offending code quoted as a wider window, line numbers drifted —
    // the merge key is the shared code, not the counting.
    let wider = Finding {
        severity: Severity::Critical,
        specialist: "b".into(),
        line: 17,
        quote: "let v = vec![]; let x = v[0];".into(),
        title: "high".into(),
        detail: "second detail".into(),
        ..base.clone()
    };
    let unrelated = Finding {
        line: 11,
        specialist: "c".into(),
        quote: "db.execute(sql)".into(),
        ..base.clone()
    };
    let merged = dedup(vec![base, wider, unrelated]);
    assert_eq!(merged.len(), 2, "quote-identical merge, unrelated survives: {merged:?}");
    assert_eq!(merged[0].severity, Severity::Critical);
    assert!(merged[0].specialist.contains('a') && merged[0].specialist.contains('b'));
    // Lossless: BOTH titles and BOTH details survive inside the merged
    // entry — a wrong merge must cost nothing.
    assert!(merged[0].title.contains("low") && merged[0].title.contains("high"));
    assert!(merged[0].detail.contains("first detail") && merged[0].detail.contains("second detail"));
}

#[test]
fn dedup_preserves_distinct_defects_at_nearby_lines() {
    // The seeded-bug measurement caught this: an SQL injection at line 9
    // was devoured by an inverted-validation finding at line 12 — proximity
    // alone was merge evidence, and in small files distinct defects live
    // numerically close. The quote is the root-cause evidence.
    let sqli = Finding {
        severity: Severity::Critical,
        specialist: "security".into(),
        path: "orders.py".into(),
        line: 9,
        quote: "query = f\"SELECT * FROM users WHERE name = '{username}'\"".into(),
        title: "SQL Injection".into(),
        detail: "d".into(),
    };
    let validation = Finding {
        severity: Severity::Critical,
        specialist: "correctness".into(),
        path: "orders.py".into(),
        line: 12,
        quote: "if percent >= 0 and percent <= 100:".into(),
        title: "inverted validation".into(),
        detail: "d".into(),
    };
    let merged = dedup(vec![sqli, validation]);
    assert_eq!(merged.len(), 2, "distinct defects at nearby lines must both survive");
}
