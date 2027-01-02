//! The static triage run (O5-09): the orchestration that makes the
//! deterministic core, the ledger, the verifier fan-out and the trust
//! artifacts cohere. Phases checkpoint into the ledger as they complete
//! — an interrupted run resumes at the vote granularity the ledger keys
//! guarantee, across process restarts, because the inputs themselves
//! are persisted (redacted) in the finding rows. No scanner reruns live
//! here: input is the finding set, output is the ledger state plus the
//! exported report pair.

use crate::sec_ledger::SecLedger;
use crate::sec_pipeline::VerifierFanout;
use crate::sec_triage::{
    clamp_severity, group_candidates, AuthLevel, BlastRadius, FindingInput, FindingStatus, ImpactKind,
    Severity, SeverityInputs, TallyOutcome,
};
use crate::sec_threat_model::{load_fp_rules, load_threat_model, trust_section, ThreatModelArtifact};
use crate::sec_verdict::build_verifier_prompt;
use opaline_providers::{CompletionRequest, Message, Provider};
use std::path::Path;
use std::sync::Arc;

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

#[derive(Debug)]
pub struct TriageReport {
    pub run_id: String,
    pub threat_model_sha256: String,
    pub threat_model_owner_reviewed: bool,
    pub rows: Vec<TriageReportRow>,
    pub warnings: Vec<String>,
}

/// Run configuration — the CLI surface mirrors these fields one to one.
pub struct TriageConfig {
    pub votes: usize,
    pub fp_rules_path: Option<std::path::PathBuf>,
    pub fresh: bool,
}

/// One finding as decoded from the input JSON. The input contract is
/// deliberately the shape O5-06's sec_scan will emit — a flat list of
/// located, ruled, redacted-title findings — so the two halves meet
/// without adaptation when the scanner side lands.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FindingRecord {
    pub path: String,
    pub line: u32,
    pub rule_id: String,
    #[serde(default)]
    pub scanner: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, serde::Deserialize)]
struct FindingsFile {
    findings: Vec<FindingRecord>,
}

/// Load and validate the findings file. Every path passes the workspace
/// confinement resolver — a scanner report quoting `../outside` is not
/// a finding, it is an attempt to make the verifier read files it must
/// never see. Rejected paths drop out with a warning in the return, not
/// a silent skip: the report must be able to say coverage was partial.
pub fn load_findings_json(
    path: &Path,
    workspace: &Path,
    store: &opaline_storage::Store,
) -> anyhow::Result<(Vec<FindingInput>, Vec<String>)> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("cannot read findings file {}: {e}", path.display()))?;
    let parsed: FindingsFile = serde_json::from_str(&raw)
        .map_err(|e| anyhow::anyhow!("findings file {} is not valid findings JSON: {e}", path.display()))?;
    let ctx = opaline_tools::ToolContext {
        cwd: workspace.to_path_buf(),
        session_id: "sec-triage-input-validation".into(),
        turn_seq: 0,
        evidence: opaline_storage::EvidenceStore::new(store.clone()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    };
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for rec in parsed.findings {
        match ctx.resolve_confined(&rec.path) {
            Ok(_) => out.push(FindingInput {
                path: rec.path.clone(),
                line: rec.line,
                rule_id: rec.rule_id.clone(),
                scanner: rec.scanner.clone(),
                title_redacted: crate::sec_redact::redact_secrets(&rec.title),
            }),
            Err(reason) => warnings.push(format!(
                "rejected finding outside confinement: {} ({reason})",
                rec.path
            )),
        }
    }
    Ok((out, warnings))
}

/// The severity questionnaire: one fresh-context completion per
/// static_confirmed finding, answering the six machine-clamp fields plus
/// a proposed severity. The model proposes; `clamp_severity` disposes —
/// the ceiling math in sec_triage is the only severity authority.
#[derive(serde::Deserialize)]
struct QuestionnaireAnswer {
    reachable_from_external: bool,
    attacker_controlled: bool,
    preconditions: u32,
    auth: AuthLevel,
    impact_kind: ImpactKind,
    blast_radius: BlastRadius,
    proposed_severity: ProposedSeverity,
}

#[derive(serde::Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum ProposedSeverity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}

impl ProposedSeverity {
    fn severity(self) -> Severity {
        match self {
            ProposedSeverity::Info => Severity::Info,
            ProposedSeverity::Low => Severity::Low,
            ProposedSeverity::Medium => Severity::Medium,
            ProposedSeverity::High => Severity::High,
            ProposedSeverity::Critical => Severity::Critical,
        }
    }
}

fn questionnaire_prompt(hypothesis: &str, path: &str, line: u32, excerpt: &str) -> String {
    format!(
        "You are answering a security severity questionnaire. Answer ONLY with a JSON object, no prose.\n\
         Finding: {hypothesis}\nLocation: {path}:{line}\nCode excerpt:\n```\n{excerpt}\n```\n\n\
         Answer these fields honestly:\n\
         - reachable_from_external: can an outside attacker reach this code path? (bool)\n\
         - attacker_controlled: does the attacker control the input that reaches it? (bool)\n\
         - preconditions: how many independent conditions must hold first (deployment flags, specific config, race timing, roles)? (integer >= 0)\n\
         - auth: \"unauthenticated\" | \"authenticated\" | \"admin\"\n\
         - impact_kind: \"read\" | \"write\" | \"rce\" | \"availability\" | \"sql\" | \"xss\" | \"other\"\n\
         - blast_radius: \"one_user\" | \"tenant\" | \"platform\" | \"local_only\"\n\
         - proposed_severity: \"info\" | \"low\" | \"medium\" | \"high\" | \"critical\"\n\
         Respond with the bare JSON object only."
    )
}

/// One direct completion: collect all text deltas. Used ONLY for the
/// questionnaire — verification itself goes through the fan-out, which
/// is the adversarially isolated path. Errors in parsing are honest
/// `None` — a severity that cannot be justified is not reported.
async fn complete_text(provider: &Arc<dyn Provider>, model: &str, prompt: &str) -> anyhow::Result<String> {
    use futures::StreamExt;
    let req = CompletionRequest {
        model: model.to_string(),
        messages: vec![Message::user(prompt)],
        tools: vec![],
        system: Some("You answer security questionnaires as bare JSON.".into()),
        max_tokens: Some(800),
        temperature: None,
        effort: None,
    };
    let mut stream = provider.stream_completion(req).await?;
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        match ev {
            opaline_providers::ProviderEvent::TextDelta(delta) => text.push_str(&delta),
            // Done is the termination signal — NOT the stream's end. SSE
            // connections stay open for reuse after [DONE], so a loop that
            // waits for None hangs forever on a finished completion. The
            // runtime drive loop has always broken on Done; this collector
            // must too.
            opaline_providers::ProviderEvent::Done { .. } => break,
            _ => {}
        }
    }
    Ok(text)
}

pub async fn answer_questionnaire(
    provider: &Arc<dyn Provider>,
    model: &str,
    hypothesis: &str,
    path: &str,
    line: u32,
    excerpt: &str,
) -> Option<(SeverityInputs, Severity)> {
    let raw = complete_text(provider, model, &questionnaire_prompt(hypothesis, path, line, excerpt)).await.ok()?;
    let json_str = crate::sec_verdict::extract_json_object(&raw)?;
    let answer: QuestionnaireAnswer = serde_json::from_str(&json_str).ok()?;
    let inputs = SeverityInputs {
        reachable_from_external: answer.reachable_from_external,
        attacker_controlled: answer.attacker_controlled,
        preconditions: answer.preconditions,
        auth: answer.auth,
        impact_kind: answer.impact_kind,
        blast_radius: answer.blast_radius,
    };
    let clamped = clamp_severity(answer.proposed_severity.severity(), &inputs);
    Some((inputs, clamped))
}

fn fingerprint_of(rep: &FindingInput, merged_lines: &[u32]) -> String {
    format!(
        "{}:{}:{}",
        rep.path.replace('\\', "/"),
        rep.rule_id,
        merged_lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("+")
    )
}

fn payload_of(input: &FindingInput) -> String {
    serde_json::to_string(&FindingRecord {
        path: input.path.clone(),
        line: input.line,
        rule_id: input.rule_id.clone(),
        scanner: input.scanner.clone(),
        title: input.title_redacted.clone(),
    })
    .unwrap_or_else(|_| "{}".to_string())
}

struct ArtifactSet {
    threat_model: Option<ThreatModelArtifact>,
    trust_section: Option<String>,
    fp_rules: Option<String>,
    warnings: Vec<String>,
}

fn load_artifacts(workspace: &Path, fp_rules_path: Option<&Path>) -> ArtifactSet {
    let mut warnings = Vec::new();
    let threat_model = load_threat_model(workspace);
    if threat_model.is_none() {
        warnings.push("no THREAT_MODEL.md found — every input is treated as attacker-controlled; consider running sec-threat-model first".into());
    } else if !threat_model.as_ref().map(|t| t.owner_reviewed).unwrap_or(false) {
        warnings.push("threat model is a DRAFT — trust boundaries are not owner-confirmed".into());
    }
    let trust = threat_model.as_ref().map(|t: &ThreatModelArtifact| trust_section(&t.text, 3000));
    let fp_rules = load_fp_rules(workspace, fp_rules_path);
    ArtifactSet { threat_model, trust_section: trust, fp_rules, warnings }
}

/// Shared tail: given the run's findings in the ledger, finish any
/// incomplete verification tallies, then severity, then the report.
/// Both the fresh path and the resume path converge here — resume is
/// not a parallel implementation, it is the same machine entered at a
/// later phase.
async fn finish_voting_and_report(
    ledger: &SecLedger,
    fanout: &VerifierFanout,
    provider: &Arc<dyn Provider>,
    model: &str,
    run_id: &str,
    rows_spec: &[(String, FindingInput)], // (finding_id, representative input)
    artifacts: &ArtifactSet,
    votes: usize,
    read_excerpt: &dyn Fn(&str, u32) -> Option<String>,
) -> anyhow::Result<Vec<TriageReportRow>> {
    // Phase 2 — adversarial verification, vote-index resumable inside
    // tally_finding; findings already past static_triaging skip cheaply.
    for (finding_id, rep) in rows_spec {
        let status = ledger.status_of(finding_id)?;
        if status == FindingStatus::Candidate {
            ledger.transition(finding_id, FindingStatus::StaticTriaging)?;
        }
        let status = ledger.status_of(finding_id)?;
        if status != FindingStatus::StaticTriaging {
            continue; // already verdicted in a previous attempt
        }
        let excerpt = read_excerpt(&rep.path, rep.line)
            .unwrap_or_else(|| "(file excerpt unavailable — verify the file directly)".into());
        let prompt = build_verifier_prompt(
            &rep.title_redacted,
            &rep.path,
            rep.line,
            &excerpt,
            artifacts.trust_section.as_deref(),
            artifacts.fp_rules.as_deref(),
        );
        let outcome = fanout.tally_finding(ledger, finding_id, &prompt, votes).await?;
        let target = match outcome {
            TallyOutcome::Exploitable => FindingStatus::StaticConfirmed,
            TallyOutcome::LikelyFp => FindingStatus::LikelyFp,
            TallyOutcome::Inconclusive => FindingStatus::Inconclusive,
            TallyOutcome::RejectedThreatModel => FindingStatus::RejectedThreatModel,
        };
        ledger.transition(finding_id, target)?;
    }
    ledger.set_phase(run_id, 2)?;

    // Phase 3 — severity questionnaire for the confirmed findings only:
    // asking the questionnaire about a false positive is burned tokens.
    let mut severities: std::collections::HashMap<String, Severity> = std::collections::HashMap::new();
    for (finding_id, rep) in rows_spec {
        if ledger.status_of(finding_id)? != FindingStatus::StaticConfirmed {
            continue;
        }
        if let Some(sev) = ledger.stored_severity(finding_id)? {
            // already answered in a previous attempt — reuse, never re-pay
            severities.insert(finding_id.clone(), sev);
            continue;
        }
        let excerpt = read_excerpt(&rep.path, rep.line).unwrap_or_default();
        if let Some((inputs, clamped)) =
            answer_questionnaire(provider, model, &rep.title_redacted, &rep.path, rep.line, &excerpt).await
        {
            ledger.store_severity(finding_id, &inputs, clamped)?;
            severities.insert(finding_id.clone(), clamped);
        }
    }
    ledger.set_phase(run_id, 3)?;

    // Phase 4 — report rows from the ledger state, never from memory.
    let mut rows = Vec::new();
    for (finding_id, rep) in rows_spec {
        let status = ledger.status_of(finding_id)?;
        let outcome = match status {
            FindingStatus::StaticConfirmed => TallyOutcome::Exploitable,
            FindingStatus::LikelyFp => TallyOutcome::LikelyFp,
            FindingStatus::RejectedThreatModel => TallyOutcome::RejectedThreatModel,
            _ => TallyOutcome::Inconclusive,
        };
        let vote_count = ledger.completed_votes(finding_id)?.len();
        rows.push(TriageReportRow {
            finding_id: finding_id.clone(),
            path: rep.path.clone(),
            line: rep.line,
            outcome,
            severity: severities.get(finding_id).copied(),
            votes_detail: format!("{vote_count}/{votes} votes recorded"),
        });
    }
    ledger.set_phase(run_id, 4)?;
    // A finished run closes: without this, every later invocation would
    // adopt-and-resume a completed triage forever.
    ledger.close_run(run_id, "done")?;
    Ok(rows)
}

/// A full static triage run over validated inputs.
pub async fn run_static_triage(
    ledger: &SecLedger,
    fanout: &VerifierFanout,
    provider: &Arc<dyn Provider>,
    model: &str,
    workspace: &Path,
    findings: Vec<FindingInput>,
    input_warnings: Vec<String>,
    config: &TriageConfig,
    workspace_hash: &str,
    read_excerpt: &dyn Fn(&str, u32) -> Option<String>,
) -> anyhow::Result<TriageReport> {
    let artifacts = load_artifacts(workspace, config.fp_rules_path.as_deref());
    let tm_sha = artifacts.threat_model.as_ref().map(|t| t.sha256.clone()).unwrap_or_default();
    let tm_reviewed = artifacts.threat_model.as_ref().map(|t| t.owner_reviewed).unwrap_or(false);

    // Adopt an unfinished run for this workspace unless --fresh was
    // asked: the second half of an interrupted triage must not re-pay
    // the first half. A fresh run never deletes the old one — the
    // diff between runs is user-visible history.
    if !config.fresh {
        if let Some((existing_id, _phase)) = ledger.unfinished_run(workspace_hash)? {
            return resume_static_triage(
                ledger, fanout, provider, model, workspace, &existing_id, config, read_excerpt,
            )
            .await;
        }
    }

    let run_id = ledger.create_run(workspace_hash, "static-triage", &tm_sha, "static")?;
    ledger.set_phase(&run_id, 0)?;

    // Phase 1 — deterministic prefilter. Merging only, never dropping;
    // every input index rides exactly one group by construction.
    let groups = group_candidates(findings, 10);
    let mut rows_spec: Vec<(String, FindingInput)> = Vec::new();
    for group in &groups {
        let rep = &group.representative;
        let merged_lines: Vec<u32> = group.merged_from.iter().map(|(_, _, l)| *l).collect();
        let fingerprint = fingerprint_of(rep, &merged_lines);
        let finding_id = ledger.upsert_finding(
            &run_id, &fingerprint, &rep.rule_id, &rep.path, rep.line, &rep.title_redacted, &payload_of(rep),
        )?;
        rows_spec.push((finding_id, rep.clone()));
    }
    ledger.set_phase(&run_id, 1)?;

    let rows = finish_voting_and_report(
        ledger, fanout, provider, model, &run_id, &rows_spec, &artifacts, config.votes, read_excerpt,
    )
    .await?;

    let mut warnings = artifacts.warnings.clone();
    warnings.extend(input_warnings);
    Ok(TriageReport { run_id, threat_model_sha256: tm_sha, threat_model_owner_reviewed: tm_reviewed, rows, warnings })
}

/// Resume an interrupted run. The finding set is reconstructed from the
/// ledger's redacted payloads — the input file is NOT re-read, because
/// the triage must finish what it started, not silently absorb edits
/// the scanner never made. Vote-level resume inside tally_finding does
/// the exact remainder; findings already verdicted cost nothing.
pub async fn resume_static_triage(
    ledger: &SecLedger,
    fanout: &VerifierFanout,
    provider: &Arc<dyn Provider>,
    model: &str,
    workspace: &Path,
    run_id: &str,
    config: &TriageConfig,
    read_excerpt: &dyn Fn(&str, u32) -> Option<String>,
) -> anyhow::Result<TriageReport> {
    let artifacts = load_artifacts(workspace, config.fp_rules_path.as_deref());
    let tm_sha = artifacts.threat_model.as_ref().map(|t| t.sha256.clone()).unwrap_or_default();
    let tm_reviewed = artifacts.threat_model.as_ref().map(|t| t.owner_reviewed).unwrap_or(false);

    let mut rows_spec: Vec<(String, FindingInput)> = Vec::new();
    for lf in ledger.findings_of(run_id, None)? {
        let input = serde_json::from_str::<FindingRecord>(&lf.payload_json)
            .map(|rec| FindingInput {
                path: rec.path,
                line: rec.line,
                rule_id: rec.rule_id,
                scanner: rec.scanner,
                title_redacted: rec.title,
            })
            .unwrap_or(FindingInput {
                path: lf.path.clone(),
                line: lf.line,
                rule_id: lf.rule_id.clone(),
                scanner: String::new(),
                title_redacted: lf.redacted_title.clone(),
            });
        rows_spec.push((lf.id.clone(), input));
    }
    if rows_spec.is_empty() {
        anyhow::bail!("run {run_id} has no findings in the ledger — nothing to resume");
    }

    let rows = finish_voting_and_report(
        ledger, fanout, provider, model, run_id, &rows_spec, &artifacts, config.votes, read_excerpt,
    )
    .await?;

    Ok(TriageReport {
        run_id: run_id.to_string(),
        threat_model_sha256: tm_sha,
        threat_model_owner_reviewed: tm_reviewed,
        rows,
        warnings: artifacts.warnings.clone(),
    })
}

/// The proof badge a row may carry. Static triage NEVER claims exploit
/// proof — the confident tone of a model is not evidence. The only
/// honest static badge is the count of independent verifications.
fn proof_badge(row: &TriageReportRow) -> String {
    match row.outcome {
        TallyOutcome::Exploitable => format!("статически подтверждено ({})", row.votes_detail),
        TallyOutcome::LikelyFp => format!("вероятный false positive ({})", row.votes_detail),
        TallyOutcome::RejectedThreatModel => "отклонено threat model".to_string(),
        TallyOutcome::Inconclusive => format!("неопределённо ({})", row.votes_detail),
    }
}

fn render_markdown(report: &TriageReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Security Triage — run {}\n\n", report.run_id));
    out.push_str(&format!(
        "threat-model sha256: `{}`{}\n\n",
        report.threat_model_sha256,
        if report.threat_model_owner_reviewed { "" } else { " (DRAFT — не подтверждён владельцем)" }
    ));
    for warning in &report.warnings {
        out.push_str(&format!("> WARNING: {warning}\n"));
    }
    if !report.warnings.is_empty() {
        out.push('\n');
    }
    for row in &report.rows {
        out.push_str(&format!("## {}:{} — {}\n\n", row.path, row.line, row.finding_id));
        out.push_str(&format!("- статус: `{:?}`\n", row.outcome));
        out.push_str(&format!("- доказанность: {}\n", proof_badge(row)));
        match row.severity {
            Some(sev) => out.push_str(&format!("- severity: `{sev:?}` (machine-clamped)\n")),
            None => out.push_str("- severity: не оценена (анкета не проводилась)\n"),
        }
        out.push('\n');
    }
    out
}

fn render_json(report: &TriageReport) -> String {
    let rows: Vec<String> = report
        .rows
        .iter()
        .map(|row| {
            format!(
                "{{\"finding_id\":\"{}\",\"path\":\"{}\",\"line\":{},\"outcome\":\"{:?}\",\"proof_badge\":\"{}\",\"severity\":{}}}",
                json_escape(&row.finding_id),
                json_escape(&row.path),
                row.line,
                row.outcome,
                json_escape(&proof_badge(row)),
                match row.severity {
                    Some(sev) => format!("\"{sev:?}\""),
                    None => "null".to_string(),
                }
            )
        })
        .collect();
    format!(
        "{{\"run_id\":\"{}\",\"threat_model_sha256\":\"{}\",\"threat_model_owner_reviewed\":{},\"warnings\":[{}],\"rows\":[{}]}}",
        json_escape(&report.run_id),
        json_escape(&report.threat_model_sha256),
        report.threat_model_owner_reviewed,
        report.warnings.iter().map(|w| format!("\"{}\"", json_escape(w))).collect::<Vec<_>>().join(","),
        rows.join(",")
    )
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "")
}

/// Write both export artifacts atomically: tmp file in the same
/// directory, then rename — a crash mid-write never leaves half a
/// report masquerading as the final one. Every byte passes the redactor
/// one more time at the export boundary: belt and suspenders on top of
/// the ledger-time redaction, because exports travel further than the
/// database does.
pub fn export_report(report: &TriageReport, out_dir: &Path) -> anyhow::Result<(std::path::PathBuf, std::path::PathBuf)> {
    std::fs::create_dir_all(out_dir)?;
    let md_path = out_dir.join("TRIAGE.md");
    let json_path = out_dir.join("TRIAGE.json");
    write_atomic(&md_path, &crate::sec_redact::redact_secrets(&render_markdown(report)))?;
    write_atomic(&json_path, &crate::sec_redact::redact_secrets(&render_json(report)))?;
    Ok((md_path, json_path))
}

fn write_atomic(path: &Path, contents: &str) -> anyhow::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec_pipeline::VerifierFanout;
    use crate::{PermissionEngine, PermissionHandler, PermissionMode};
    use opaline_providers::{CompletionRequest, EventStream, ProviderEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A scripted provider whose answers rotate. `die_at` simulates the
    /// interrupt: the call at that ordinal fails, and every later call
    /// in the same process would too — the exact shape of a crashed run.
    struct VoteScript {
        answers: Vec<&'static str>,
        calls: AtomicUsize,
        vote_calls: AtomicUsize,
        die_at: Option<usize>,
        questionnaire_answer: Option<&'static str>,
    }

    #[async_trait::async_trait]
    impl opaline_providers::Provider for VoteScript {
        async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(die) = self.die_at {
                if n >= die {
                    anyhow::bail!("simulated interruption at call {n}");
                }
            }
            // The questionnaire prompt is distinguishable: it asks for the
            // severity fields rather than a verdict. Answer it if scripted.
            let is_questionnaire = req.messages.iter().any(|m| {
                m.parts.iter().any(|part| match part {
                    opaline_providers::Part::Text { text } => text.contains("severity questionnaire"),
                    _ => false,
                })
            });
            let answer = if is_questionnaire {
                self.questionnaire_answer.unwrap_or("not json at all")
            } else {
                self.vote_calls.fetch_add(1, Ordering::SeqCst);
                self.answers[n % self.answers.len()]
            };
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

    fn setup(
        dir: &std::path::Path,
        answers: Vec<&'static str>,
    ) -> (SecLedger, VerifierFanout, Arc<VoteScript>) {
        let store = opaline_storage::Store::open(dir).unwrap();
        let provider = Arc::new(VoteScript { answers, calls: AtomicUsize::new(0), vote_calls: AtomicUsize::new(0), die_at: None, questionnaire_answer: None });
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

    fn config(votes: usize) -> TriageConfig {
        TriageConfig { votes, fp_rules_path: None, fresh: false }
    }

    #[tokio::test]
    async fn end_to_end_static_run_lands_in_the_ledger() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
        std::fs::write(tmp.path().join("docs/THREAT_MODEL.md"), "## Explicitly trusted inputs\n\nadmin config\n").unwrap();

        let (ledger, fanout, provider) = setup(tmp.path(), vec!["{\"verdict\": \"false_positive\"}"]);
        let findings = vec![
            finding("src/a.rs", 10, "sqli"),
            finding("src/a.rs", 14, "sqli"),
            finding("src/b.rs", 20, "xss"),
        ];
        let report = run_static_triage(
            &ledger, &fanout, &(provider.clone() as Arc<dyn Provider>), "m", tmp.path(), findings, vec![],
            &config(3), "ws-hash", &|_, _| Some("code excerpt".into()),
        )
        .await
        .unwrap();

        assert_eq!(report.rows.len(), 2, "the ±10 merge collapsed the pair");
        assert!(!report.threat_model_sha256.is_empty(), "the pin rides the report");
        assert!(report.threat_model_owner_reviewed);
        for row in &report.rows {
            assert_eq!(row.outcome, TallyOutcome::LikelyFp, "{row:?}");
            assert_eq!(row.votes_detail, "3/3 votes recorded");
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 6, "deterministic vote cost");
        let confirmed = ledger.findings_of(&report.run_id, Some(FindingStatus::LikelyFp)).unwrap();
        assert_eq!(confirmed.len(), 2);
    }

    #[tokio::test]
    async fn missing_threat_model_is_a_warning_not_a_silent_assumption() {
        let tmp = tempfile::tempdir().unwrap();
        let (ledger, fanout, provider) = setup(tmp.path(), vec!["{\"verdict\": \"uncertain\"}"]);
        let report = run_static_triage(
            &ledger, &fanout, &(provider.clone() as Arc<dyn Provider>), "m", tmp.path(),
            vec![finding("a.rs", 1, "r")], vec![], &config(1), "ws", &|_, _| None,
        )
        .await
        .unwrap();
        assert!(report.warnings.iter().any(|w| w.contains("no THREAT_MODEL")), "the absence is loud: {:?}", report.warnings);
        assert!(report.threat_model_sha256.is_empty());
    }

    #[tokio::test]
    async fn interruption_pays_exactly_the_remaining_votes_on_resume() {
        // The spec's checkpoint test shape: 6 findings x 3 votes = 18
        // verifier calls total. Interrupt exactly after vote 11 — the
        // 12th call dies. Resume must make exactly 18 - 11 = 7 calls,
        // and final statuses must match the uninterrupted run.
        let tmp = tempfile::tempdir().unwrap();
        let store = opaline_storage::Store::open(tmp.path()).unwrap();

        let answers: Vec<&'static str> = vec!["{\"verdict\": \"exploitable\"}"];
        // First attempt: dies at call index 11 (the 12th call, 0-based).
        let provider1 = Arc::new(VoteScript {
            answers: answers.clone(),
            calls: AtomicUsize::new(0),
            vote_calls: AtomicUsize::new(0),
            die_at: Some(11),
            questionnaire_answer: None,
        });
        let fanout1 = VerifierFanout::new(
            provider1.clone(), vec![], store.clone(),
            PermissionEngine::new(PermissionMode::FullAuto),
            Arc::new(crate::ApproveAll) as Arc<dyn PermissionHandler>,
            "m".into(), tmp.path().to_path_buf(),
        );
        let ledger = SecLedger::new(store.clone());
        let findings: Vec<_> = (0..6).map(|i| finding(&format!("src/f{i}.rs"), 10, "sqli")).collect();
        let first = run_static_triage(
            &ledger, &fanout1, &(provider1.clone() as Arc<dyn Provider>), "m", tmp.path(), findings.clone(),
            vec![], &config(3), "ws-hash", &|_, _| Some("excerpt".into()),
        )
        .await;
        assert!(first.is_err(), "the interruption must surface, not be swallowed: {first:?}");
        assert_eq!(provider1.calls.load(Ordering::SeqCst), 12, "11 votes paid, the 12th died");

        // Resume in a fresh provider/fanout — the process-restart shape.
        let provider2 = Arc::new(VoteScript {
            answers,
            calls: AtomicUsize::new(0),
            vote_calls: AtomicUsize::new(0),
            die_at: None,
            questionnaire_answer: None,
        });
        let fanout2 = VerifierFanout::new(
            provider2.clone(), vec![], store.clone(),
            PermissionEngine::new(PermissionMode::FullAuto),
            Arc::new(crate::ApproveAll) as Arc<dyn PermissionHandler>,
            "m".into(), tmp.path().to_path_buf(),
        );
        let run_id = ledger.unfinished_run("ws-hash").unwrap().expect("an unfinished run must exist").0;
        let report = resume_static_triage(
            &ledger, &fanout2, &(provider2.clone() as Arc<dyn Provider>), "m", tmp.path(), &run_id,
            &config(3), &|_, _| Some("excerpt".into()),
        )
        .await
        .unwrap();

        assert_eq!(
            provider2.vote_calls.load(Ordering::SeqCst),
            7,
            "exactly the remaining VERIFIER votes are paid — the checkpoint invariant              (questionnaire calls are separate and legitimate)"
        );
        assert_eq!(report.rows.len(), 6);
        for row in &report.rows {
            assert_eq!(row.outcome, TallyOutcome::Exploitable, "{row:?}");
            assert_eq!(row.votes_detail, "3/3 votes recorded");
        }
    }

    #[tokio::test]
    async fn severity_questionnaire_feeds_only_through_the_machine_clamp() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = Arc::new(VoteScript {
            answers: vec!["{\"verdict\": \"exploitable\"}"],
            calls: AtomicUsize::new(0),
            vote_calls: AtomicUsize::new(0),
            die_at: None,
            questionnaire_answer: Some(
                "{\"reachable_from_external\": false, \"attacker_controlled\": true, \"preconditions\": 3, \
                 \"auth\": \"admin\", \"impact_kind\": \"sql\", \"blast_radius\": \"one_user\", \"proposed_severity\": \"critical\"}",
            ),
        });
        let store = opaline_storage::Store::open(tmp.path()).unwrap();
        let fanout = VerifierFanout::new(
            provider.clone(), vec![], store.clone(),
            PermissionEngine::new(PermissionMode::FullAuto),
            Arc::new(crate::ApproveAll) as Arc<dyn PermissionHandler>,
            "m".into(), tmp.path().to_path_buf(),
        );
        let ledger = SecLedger::new(store);
        let report = run_static_triage(
            &ledger, &fanout, &(provider.clone() as Arc<dyn Provider>), "m", tmp.path(),
            vec![finding("src/a.rs", 5, "sqli")], vec![], &config(1), "ws", &|_, _| Some("excerpt".into()),
        )
        .await
        .unwrap();
        // The model proposed Critical — but 3 preconditions + admin + local
        // caps hard at Low/Medium per the deterministic ceiling. The clamp
        // is the authority, not the proposal.
        let sev = report.rows[0].severity.expect("a confirmed finding gets a severity");
        assert!(
            sev <= Severity::Medium,
            "the machine clamp must override the confident proposal, got {sev:?}"
        );
    }

    #[test]
    fn export_writes_both_files_and_the_badge_never_claims_exploit_proof() {
        let tmp = tempfile::tempdir().unwrap();
        let report = TriageReport {
            run_id: "run-1".into(),
            threat_model_sha256: "abc123".into(),
            threat_model_owner_reviewed: true,
            rows: vec![TriageReportRow {
                finding_id: "f-1".into(),
                path: "src/a.rs".into(),
                line: 10,
                outcome: TallyOutcome::Exploitable,
                severity: Some(Severity::High),
                votes_detail: "3/3 votes recorded".into(),
            }],
            warnings: vec![],
        };
        let (md, json) = export_report(&report, tmp.path()).unwrap();
        let md_text = std::fs::read_to_string(&md).unwrap();
        assert!(md_text.contains("статически подтверждено"), "{md_text}");
        assert!(!md_text.to_lowercase().contains("эксплойт доказан"), "static output must never claim exploit proof: {md_text}");
        let json_text = std::fs::read_to_string(&json).unwrap();
        assert!(json_text.contains("\"run-1\""), "{json_text}");
        let litter: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("tmp-"))
            .collect();
        assert!(litter.is_empty(), "atomic write left tmp files: {litter:?}");
    }

    #[test]
    fn findings_outside_confinement_are_rejected_loudly() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("findings.json");
        std::fs::write(
            &file,
            r#"{"findings": [
                {"path": "src/ok.rs", "line": 1, "rule_id": "r1", "scanner": "s", "title": "t"},
                {"path": "../outside.rs", "line": 2, "rule_id": "r2", "scanner": "s", "title": "t"}
            ]}"#,
        )
        .unwrap();
        let store = opaline_storage::Store::open(tmp.path()).unwrap();
        let (inputs, warnings) = load_findings_json(&file, tmp.path(), &store).unwrap();
        assert_eq!(inputs.len(), 1, "only the confined finding survives");
        assert!(warnings.iter().any(|w| w.contains("../outside.rs")), "rejection is loud: {warnings:?}");
    }
}
