//! The static triage run (O5-09): the orchestration that makes the
//! deterministic core, the ledger, the verifier fan-out and the trust
//! artifacts cohere. Phases checkpoint into the ledger as they complete
//! — an interrupted run resumes at the phase boundary, and within the
//! voting phase at the individual-vote granularity the ledger keys
//! already guarantee. No scanner reruns live here: input is the finding
//! set, output is the ledger state plus the report rows.

use crate::sec_ledger::SecLedger;
use crate::sec_pipeline::VerifierFanout;
use crate::sec_triage::{
    clamp_severity, group_candidates, FindingInput, FindingStatus, Severity, SeverityInputs, TallyOutcome,
};
use crate::sec_threat_model::{load_fp_rules, load_threat_model, trust_section, ThreatModelArtifact};
use crate::sec_verdict::build_verifier_prompt;
use std::path::Path;

/// What one triaged candidate looks like in the final report.
#[derive(Debug, Clone)]
pub struct TriageReportRow {
    pub finding_id: String,
    pub path: String,
    pub line: u32,
    pub outcome: TallyOutcome,
    pub severity: Option<Severity>,
    pub votes_detail: String,
}

pub struct TriageReport {
    pub run_id: String,
    pub threat_model_sha256: String,
    pub threat_model_owner_reviewed: bool,
    pub rows: Vec<TriageReportRow>,
    pub warnings: Vec<String>,
}

/// Run the static phases over a validated input set. `workspace` scopes
/// path confinement and artifact discovery; `read_file_excerpt` is the
/// host's way of quoting problem lines for verifier prompts — injected
/// so the pipeline never touches the filesystem outside confinement
/// itself. Returns the report; the ledger holds the durable state.
pub async fn run_static_triage(
    ledger: &SecLedger,
    fanout: &VerifierFanout,
    workspace: &Path,
    findings: Vec<FindingInput>,
    votes: usize,
    workspace_hash: &str,
    read_excerpt: &dyn Fn(&str, u32) -> Option<String>,
) -> anyhow::Result<TriageReport> {
    let mut warnings = Vec::new();

    // Phase 0 — artifact loading and run creation. The threat model pin
    // is the reproducibility anchor: verdicts without it are unverifiable.
    let threat_model = load_threat_model(workspace);
    let tm_sha = threat_model.as_ref().map(|t| t.sha256.clone()).unwrap_or_default();
    let tm_reviewed = threat_model.as_ref().map(|t| t.owner_reviewed).unwrap_or(false);
    if threat_model.is_none() {
        warnings.push("no THREAT_MODEL.md found — every input is treated as attacker-controlled; consider running sec-threat-model first".into());
    } else if !tm_reviewed {
        warnings.push("threat model is a DRAFT — trust boundaries are not owner-confirmed".into());
    }
    let fp_rules = load_fp_rules(workspace, None);

    let run_id = ledger.create_run(workspace_hash, "static-triage", &tm_sha, "static")?;
    ledger.set_phase(&run_id, 0)?;

    // Phase 1 — deterministic prefilter. Merging only, never dropping.
    let groups = group_candidates(findings, 10);
    ledger.set_phase(&run_id, 1)?;

    // Phase 2 — adversarial verification per candidate group.
    let trust = threat_model.as_ref().map(|t: &ThreatModelArtifact| trust_section(&t.text, 3000));
    for group in &groups {
        let rep = &group.representative;
        let fingerprint = format!(
            "{}:{}:{}",
            rep.path.replace('\\', "/"),
            rep.rule_id,
            group.merged_from.iter().map(|(_, _, l)| l.to_string()).collect::<Vec<_>>().join("+")
        );
        let finding_id = ledger.upsert_finding(&run_id, &fingerprint, &rep.rule_id, &rep.path, rep.line, &rep.title_redacted, "{}")?;
        // candidate → static_triaging only if not already past it (resume)
        if ledger.status_of(&finding_id)? == FindingStatus::Candidate {
            ledger.transition(&finding_id, FindingStatus::StaticTriaging)?;
        }
        let excerpt = read_excerpt(&rep.path, rep.line).unwrap_or_else(|| "(file excerpt unavailable — verify the file directly)".into());
        let prompt = build_verifier_prompt(
            &rep.title_redacted,
            &rep.path,
            rep.line,
            &excerpt,
            trust.as_deref(),
            fp_rules.as_deref(),
        );
        let outcome = fanout.tally_finding(ledger, &finding_id, &prompt, votes).await?;
        let target = match outcome {
            TallyOutcome::Exploitable => FindingStatus::StaticConfirmed,
            TallyOutcome::LikelyFp => FindingStatus::LikelyFp,
            TallyOutcome::Inconclusive => FindingStatus::Inconclusive,
            TallyOutcome::RejectedThreatModel => FindingStatus::RejectedThreatModel,
        };
        if ledger.status_of(&finding_id)? == FindingStatus::StaticTriaging {
            ledger.transition(&finding_id, target)?;
        }
    }
    ledger.set_phase(&run_id, 2)?;

    // Phase 3+4 — severity and report rows. Severity requires the
    // questionnaire inputs; the model-driven questionnaire is a later
    // pipeline step, so rows carry None severity until then — reported
    // honestly rather than invented.
    let mut rows = Vec::new();
    for group in &groups {
        let rep = &group.representative;
        let fingerprint = format!(
            "{}:{}:{}",
            rep.path.replace('\\', "/"),
            rep.rule_id,
            group.merged_from.iter().map(|(_, _, l)| l.to_string()).collect::<Vec<_>>().join("+")
        );
        let finding_id = ledger.upsert_finding(&run_id, &fingerprint, &rep.rule_id, &rep.path, rep.line, &rep.title_redacted, "{}")?;
        let status = ledger.status_of(&finding_id)?;
        let outcome = match status {
            FindingStatus::StaticConfirmed => TallyOutcome::Exploitable,
            FindingStatus::LikelyFp => TallyOutcome::LikelyFp,
            FindingStatus::RejectedThreatModel => TallyOutcome::RejectedThreatModel,
            _ => TallyOutcome::Inconclusive,
        };
        let vote_count = ledger.completed_votes(&finding_id)?.len();
        rows.push(TriageReportRow {
            finding_id,
            path: rep.path.clone(),
            line: rep.line,
            outcome,
            severity: None,
            votes_detail: format!("{vote_count}/{votes} votes recorded"),
        });
    }
    ledger.set_phase(&run_id, 4)?;

    Ok(TriageReport {
        run_id,
        threat_model_sha256: tm_sha,
        threat_model_owner_reviewed: tm_reviewed,
        rows,
        warnings,
    })
}

/// Apply the severity questionnaire answers once they exist — separate
/// so the machine-clamping is visible as its own step: the model's
/// proposed severity enters only through clamp_severity.
pub fn finalize_severity(proposed: Severity, inputs: &SeverityInputs) -> Severity {
    clamp_severity(proposed, inputs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec_pipeline::VerifierFanout;
    use crate::{PermissionEngine, PermissionHandler, PermissionMode};
    use opaline_providers::{CompletionRequest, EventStream, ProviderEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct VoteScript {
        answers: Vec<&'static str>,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl opaline_providers::Provider for VoteScript {
        async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let answer = self.answers[n % self.answers.len()];
            Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::TextDelta(answer.into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ])))
        }
        fn name(&self) -> &str {
            "vote-script"
        }
    }

    fn finding(path: &str, line: u32, rule: &str) -> FindingInput {
        FindingInput {
            path: path.into(),
            line,
            rule_id: rule.into(),
            scanner: "test".into(),
            title_redacted: format!("{rule} at {path}"),
        }
    }

    fn setup(dir: &std::path::Path, answers: Vec<&'static str>) -> (SecLedger, VerifierFanout, Arc<VoteScript>) {
        let store = opaline_storage::Store::open(dir).unwrap();
        let provider = Arc::new(VoteScript { answers, calls: AtomicUsize::new(0) });
        let fanout = VerifierFanout::new(
            provider.clone(),
            vec![],
            store.clone(),
            PermissionEngine::new(PermissionMode::FullAuto),
            Arc::new(crate::ApproveAll) as Arc<dyn PermissionHandler>,
            "m".into(),
            dir.to_path_buf(),
        );
        (SecLedger::new(store), fanout, provider)
    }

    #[tokio::test]
    async fn end_to_end_static_run_lands_in_the_ledger() {
        let tmp = tempfile::tempdir().unwrap();
        // a threat model so the pin path is exercised
        std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
        std::fs::write(tmp.path().join("docs/THREAT_MODEL.md"), "## Explicitly trusted inputs\n\nadmin config\n").unwrap();

        let (ledger, fanout, provider) = setup(tmp.path(), vec!["{\"verdict\": \"false_positive\"}"]);
        let findings = vec![
            finding("src/a.rs", 10, "sqli"),
            finding("src/a.rs", 14, "sqli"), // merges with the first
            finding("src/b.rs", 20, "xss"),
        ];
        let report = run_static_triage(&ledger, &fanout, tmp.path(), findings, 3, "ws-hash", &|_, _| Some("code excerpt".into()))
            .await
            .unwrap();

        // two candidate groups, not three — the merge worked
        assert_eq!(report.rows.len(), 2, "the ±10 merge collapsed the pair: {:?}", report.rows.len());
        assert!(!report.threat_model_sha256.is_empty(), "the pin rides the report");
        assert!(report.threat_model_owner_reviewed);
        // every row likely_fp (all votes false_positive)
        for row in &report.rows {
            assert_eq!(row.outcome, TallyOutcome::LikelyFp, "{row:?}");
            assert_eq!(row.votes_detail, "3/3 votes recorded");
        }
        // 2 groups × 3 votes = 6 provider calls exactly
        assert_eq!(provider.calls.load(Ordering::SeqCst), 6, "deterministic vote cost");
        // the ledger statuses match the outcomes
        let confirmed = ledger.findings_of(&report.run_id, Some(FindingStatus::LikelyFp)).unwrap();
        assert_eq!(confirmed.len(), 2);
    }

    #[tokio::test]
    async fn missing_threat_model_is_a_warning_not_a_silent_assumption() {
        let tmp = tempfile::tempdir().unwrap();
        let (ledger, fanout, _) = setup(tmp.path(), vec!["{\"verdict\": \"uncertain\"}"]);
        let report = run_static_triage(&ledger, &fanout, tmp.path(), vec![finding("a.rs", 1, "r")], 1, "ws", &|_, _| None)
            .await
            .unwrap();
        assert!(report.warnings.iter().any(|w| w.contains("no THREAT_MODEL")), "the absence is loud: {:?}", report.warnings);
        assert!(report.threat_model_sha256.is_empty());
    }
}
