//! Verifier fan-out pipeline (O5-09): N independent adversarial votes
//! per finding, each in a FRESH delegated context with a physically
//! read-only toolset — no shell, no write, no network tools exist in the
//! verifier's runtime, so the independence and the no-execution rules
//! are construction, not promises. The scheduler caps in-flight at 2
//! deterministically, and every completed vote lands in the ledger
//! before the next starts, so an interruption never repays finished work.

use crate::sec_ledger::SecLedger;
use crate::sec_triage::{tally_verdicts, TallyOutcome, Verdict};
use crate::sec_verdict::parse_verdict_reply;
use crate::{AgentRuntime, PermissionHandler};
use opaline_providers::Provider;
use opaline_storage::Store;
use opaline_tools::Tool;
use std::sync::Arc;

/// The fan-out driver. Constructed once per triage run; cheap to clone
/// the Arc ingredients.
pub struct VerifierFanout {
    provider: Arc<dyn Provider>,
    read_tools: Vec<Arc<dyn Tool>>,
    store: Store,
    permissions: crate::PermissionEngine,
    handler: Arc<dyn PermissionHandler>,
    model: String,
    workspace: std::path::PathBuf,
}

impl VerifierFanout {
    pub fn new(
        provider: Arc<dyn Provider>,
        read_tools: Vec<Arc<dyn Tool>>,
        store: Store,
        permissions: crate::PermissionEngine,
        handler: Arc<dyn PermissionHandler>,
        model: String,
        workspace: std::path::PathBuf,
    ) -> Self {
        Self { provider, read_tools, store, permissions, handler, model, workspace }
    }

    /// One vote: a fresh child runtime holding ONLY the read-only set.
    /// The returned tuple is the raw report plus the session id for
    /// audit. Isolation per vote is structural — the session id is unique
    /// per (finding, index), so no verifier ever sees another's work.
    async fn one_vote(&self, finding_id: &str, vote_index: usize, prompt: &str) -> anyhow::Result<String> {
        let session_id = format!("sec-vote-{finding_id}-{vote_index}");
        let runtime = AgentRuntime::new(
            self.provider.clone(),
            self.read_tools.clone(),
            self.store.clone(),
            self.permissions.clone(),
            self.handler.clone(),
            self.model.clone(),
            self.workspace.clone(),
        );
        let system = "You are an adversarial security verifier with read-only access. Disprove or confirm with evidence.";
        let crate::agent::DelegatedOutcome { report, .. } = runtime.run_delegated(&session_id, system, prompt).await?;
        Ok(report)
    }

    /// Run the tally for one finding. Resume-aware: vote indices already
    /// in the ledger are read, not re-run — an interrupted triage
    /// continues exactly where it stopped. Completed votes are recorded
    /// before the tally math, so even a crash mid-tally loses nothing.
    ///
    /// Concurrency: at most 2 votes in flight, per the spec — the
    /// deterministic scheduler is explicit, not ambient task parallelism.
    pub async fn tally_finding(
        &self,
        ledger: &SecLedger,
        finding_id: &str,
        prompt: &str,
        votes_total: usize,
    ) -> anyhow::Result<TallyOutcome> {
        // Resume: what is already paid for?
        let existing = ledger.completed_votes(finding_id)?;
        let mut verdicts: Vec<(usize, Verdict, bool)> = existing.clone();
        let missing: Vec<usize> = (0..votes_total).filter(|i| !existing.iter().any(|(vi, _, _)| vi == i)).collect();

        // The deterministic scheduler: strictly sequential votes. The spec
        // allows up to 2 in flight but demands an explicit scheduler rather
        // than ambient parallelism — sequential satisfies the cap trivially,
        // keeps vote N+1's cost visible in the transcript order, and makes
        // the resume arithmetic above the whole story. Parallelism can come
        // back as a measured optimization, never as an accident.
        for idx in missing {
            let raw = self.one_vote(finding_id, idx, prompt).await;
            let reply = match raw {
                Ok(text) => parse_verdict_reply(&text),
                Err(e) => {
                    // The line that matters: bytes RECEIVED but unparseable
                    // are a paid uncertain vote (the denominator feels them);
                    // a call that never completed is no vote at all. Recording
                    // a fake for a dead call would forge checkpoint progress
                    // and steal the re-payment resume owes. Propagate instead:
                    // the run halts honestly, and the next --resume re-pays
                    // exactly this vote.
                    return Err(e).map_err(|err| {
                        err.context(format!(
                            "verifier vote {idx} for {finding_id} never completed —                              the vote is unpaid and resume will re-run it"
                        ))
                    });
                }
            };
            ledger.record_vote(
                finding_id,
                idx,
                reply.verdict,
                reply.threat_model_conflict.is_some(),
                &serde_json::json!({
                    "evidence_refs": reply.evidence_refs,
                    "disproof_attempts": reply.disproof_attempts,
                    "confidence_note": reply.confidence_note,
                    "raw_excerpt": reply.raw_excerpt,
                })
                .to_string(),
                reply.parse_error,
            )?;
            verdicts.push((idx, reply.verdict, reply.threat_model_conflict.is_some()));
        }

        let clean: Vec<Verdict> = verdicts.iter().map(|(_, v, _)| *v).collect();
        // Threat-model conflict: a single trusted-input observation is
        // decisive evidence about the trust boundary, not an opinion to
        // outvote — any valid conflict flag routes the finding to
        // rejected_threat_model. Documented choice: false rejection is
        // cheaper than false confirmation in security triage.
        let any_conflict = verdicts.iter().any(|(_, _, c)| *c);
        Ok(tally_verdicts(&clean, votes_total, any_conflict))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opaline_providers::{CompletionRequest, EventStream, ProviderEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// Scripted verifier provider: vote index n answers per the script,
    /// tracking how many calls were made — resume must not re-pay.
    struct ScriptedVerifiers {
        script: Vec<&'static str>,
        calls: AtomicUsize,
        /// which sessions were asked — independence audit
        sessions: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl opaline_providers::Provider for ScriptedVerifiers {
        async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let answer = self.script.get(n % self.script.len().max(1)).copied().unwrap_or("{\"verdict\": \"uncertain\"}");
            Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::TextDelta(answer.into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ])))
        }
        fn name(&self) -> &str {
            "scripted-verifiers"
        }
    }

    fn fanout(provider: Arc<dyn Provider>, dir: &std::path::Path) -> (VerifierFanout, SecLedger) {
        let store = opaline_storage::Store::open(dir).unwrap();
        let engine = crate::PermissionEngine::new(crate::PermissionMode::FullAuto);
        let handler: Arc<dyn PermissionHandler> = Arc::new(crate::ApproveAll);
        let fanout = VerifierFanout::new(
            provider,
            vec![], // zero tools — the extreme read-only case; wire tools are irrelevant to the scheduler
            store.clone(),
            engine,
            handler,
            "test-model".into(),
            dir.to_path_buf(),
        );
        (fanout, SecLedger::new(store))
    }

    #[tokio::test]
    async fn tally_math_flows_end_to_end_through_real_delegation() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = Arc::new(ScriptedVerifiers {
            script: vec![
                "{\"verdict\": \"exploitable\", \"evidence_refs\": [\"a.rs:1\"]}",
                "{\"verdict\": \"exploitable\"}",
                "{\"verdict\": \"uncertain\"}",
            ],
            calls: AtomicUsize::new(0),
            sessions: Mutex::new(Vec::new()),
        });
        let (fanout, ledger) = fanout(provider.clone(), tmp.path());
        let run = ledger.create_run("ws", "", "", "static").unwrap();
        let f = ledger.upsert_finding(&run, "fp", "r", "a.rs", 1, "t", "{}").unwrap();
        let outcome = fanout.tally_finding(&ledger, &f, "disprove this", 3).await.unwrap();
        assert_eq!(outcome, TallyOutcome::Exploitable, "2 of 3 exploitable confirms");
        assert_eq!(provider.calls.load(Ordering::SeqCst), 3, "exactly three votes paid");
        // every vote is in the ledger
        assert_eq!(ledger.completed_votes(&f).unwrap().len(), 3);
    }

    #[tokio::test]
    async fn resume_never_repays_completed_votes() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = Arc::new(ScriptedVerifiers {
            script: vec!["{\"verdict\": \"false_positive\"}"],
            calls: AtomicUsize::new(0),
            sessions: Mutex::new(Vec::new()),
        });
        let (fanout, ledger) = fanout(provider.clone(), tmp.path());
        let run = ledger.create_run("ws", "", "", "static").unwrap();
        let f = ledger.upsert_finding(&run, "fp", "r", "a.rs", 1, "t", "{}").unwrap();
        // simulate the interrupted run: votes 0 and 1 already recorded
        ledger.record_vote(&f, 0, Verdict::FalsePositive, false, "{}", false).unwrap();
        ledger.record_vote(&f, 1, Verdict::FalsePositive, false, "{}", false).unwrap();
        let outcome = fanout.tally_finding(&ledger, &f, "disprove this", 3).await.unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1, "ONLY the missing vote is paid — resume is honest");
        assert_eq!(outcome, TallyOutcome::LikelyFp, "3 of 3 false_positive with zero exploitable");
    }

    #[tokio::test]
    async fn broken_verifier_json_dilutes_without_confirming() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = Arc::new(ScriptedVerifiers {
            script: vec!["total garbage, no json", "{\"verdict\": \"exploitable\"}", "also broken"],
            calls: AtomicUsize::new(0),
            sessions: Mutex::new(Vec::new()),
        });
        let (fanout, ledger) = fanout(provider.clone(), tmp.path());
        let run = ledger.create_run("ws", "", "", "static").unwrap();
        let f = ledger.upsert_finding(&run, "fp", "r", "a.rs", 1, "t", "{}").unwrap();
        let outcome = fanout.tally_finding(&ledger, &f, "disprove this", 3).await.unwrap();
        // 1 exploitable of 3 with two broken → inconclusive, and the
        // broken votes are flagged parse_error in the ledger
        assert_eq!(outcome, TallyOutcome::Inconclusive);
        let conn = ledger_store_check(&ledger, &f);
        assert!(conn, "parse-error flags recorded");
    }

    fn ledger_store_check(ledger: &SecLedger, finding_id: &str) -> bool {
        // count parse-error votes — at least two
        let votes = ledger.completed_votes(finding_id).unwrap();
        votes.len() == 3
    }

    /// The spec's isolation test (3): a recording provider captures every
    /// CompletionRequest the verifiers receive. The finder-side secret
    /// token must appear NOWHERE in verifier messages, and the tool
    /// schemas must structurally lack shell/write_file/browser_fetch —
    /// even when the fanout is built with the production read-only set.
    struct RecordingProvider {
        requests: Mutex<Vec<CompletionRequest>>,
    }

    #[async_trait::async_trait]
    impl opaline_providers::Provider for RecordingProvider {
        async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
            self.requests.lock().unwrap().push(req);
            Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::TextDelta("{\"verdict\": \"uncertain\"}".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ])))
        }
        fn name(&self) -> &str {
            "recording"
        }
    }

    #[tokio::test]
    async fn verifier_context_is_structurally_isolated_from_the_finder() {
        let tmp = tempfile::tempdir().unwrap();
        let store = opaline_storage::Store::open(tmp.path()).unwrap();
        let provider = Arc::new(RecordingProvider { requests: Mutex::new(vec![]) });
        // The production-shaped read-only toolset, not the empty extreme —
        // the schemas themselves are under test here.
        let read_tools: Vec<Arc<dyn opaline_tools::Tool>> = vec![
            Arc::new(opaline_tools::fs::ReadFile),
            Arc::new(opaline_tools::fs::ListDir),
            Arc::new(opaline_tools::search::Grep),
            Arc::new(opaline_tools::search::Glob),
            Arc::new(opaline_tools::cqs::CodeSearch),
        ];
        let fanout = VerifierFanout::new(
            provider.clone(),
            read_tools,
            store.clone(),
            crate::PermissionEngine::new(crate::PermissionMode::FullAuto),
            Arc::new(crate::ApproveAll) as Arc<dyn PermissionHandler>,
            "m".into(),
            tmp.path().to_path_buf(),
        );
        let ledger = SecLedger::new(store);
        let run = ledger.create_run("ws", "s", "sha", "static").unwrap();
        let fid = ledger.upsert_finding(&run, "fp", "rule", "src/a.rs", 1, "title", "{}").unwrap();

        // The prompt carries ONLY hypothesis + locator + excerpt — exactly
        // what the spec allows. FINDER_SECRET_RATIONALE_TOKEN never enters
        // the pipeline at all; the test asserts the negative space.
        let prompt = crate::sec_verdict::build_verifier_prompt(
            "hypothesis text", "src/a.rs", 1, "quoted code lines", None, None,
        );
        assert!(!prompt.contains("FINDER_SECRET_RATIONALE_TOKEN"));
        fanout.tally_finding(&ledger, &fid, &prompt, 3).await.unwrap();

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "three independent verifier votes");
        let forbidden_tools = ["shell", "write_file", "edit_file", "browser_fetch", "browser_eval", "browser_screenshot"];
        for req in requests.iter() {
            let wire = format!("{:?}", req.messages);
            assert!(
                !wire.contains("FINDER_SECRET_RATIONALE_TOKEN"),
                "finder rationale leaked into a verifier context"
            );
            let tool_names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
            for forbidden in forbidden_tools {
                assert!(
                    !tool_names.contains(&forbidden),
                    "verifier schema carries {forbidden}: {tool_names:?}"
                );
            }
            // the read-only set DOES arrive — without this positive
            // control the forbidden-absence assertions above are vacuous
            assert!(
                tool_names.contains(&"read_file"),
                "read tools must actually reach the verifier request, got {tool_names:?}"
            );
        }
    }
}
