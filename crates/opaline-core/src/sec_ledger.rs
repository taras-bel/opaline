//! The persistent hypothesis ledger (O5-09): SQLite-backed registry of
//! triage runs, findings, and per-vote rows. The state machine is
//! enforced HERE, not by caller discipline: `transition` reads the
//! current status and refuses illegal edges, so no code path can
//! shortcut candidate → retest_passed regardless of how confused the
//! driver gets. Everything resumable is keyed idempotently — interrupted
//! pipelines continue instead of repaying.

use crate::sec_triage::{can_transition, FindingStatus, Verdict};
use opaline_storage::Store;

/// One finding row as the ledger returns it.
#[derive(Debug, Clone)]
pub struct LedgerFinding {
    pub id: String,
    pub fingerprint: String,
    pub rule_id: String,
    pub path: String,
    pub line: u32,
    pub redacted_title: String,
    pub status: FindingStatus,
    pub payload_json: String,
}

pub struct SecLedger {
    store: Store,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl SecLedger {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub fn create_run(&self, workspace_hash: &str, scope_label: &str, threat_model_sha256: &str, mode: &str) -> anyhow::Result<String> {
        let id = format!("sec-{:x}", now_secs() * 1000 + (fastrand::u32(0..1000) as i64));
        let now = now_secs();
        self.store.lock().execute(
            "INSERT INTO sec_runs (id, workspace_hash, scope_label, threat_model_sha256, mode, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            rusqlite::params![id, workspace_hash, scope_label, threat_model_sha256, mode, now],
        )?;
        Ok(id)
    }

    /// Reuse the ledger run for mechanical side discoveries in the same
    /// workspace/scope/mode. Unlike a user-visible triage run, variant
    /// discovery is not a new measurement campaign each time: recreating
    /// the run would make UNIQUE(run,fingerprint) dedup structurally dead.
    pub fn find_or_create_run(&self, workspace_hash: &str, scope_label: &str, threat_model_sha256: &str, mode: &str) -> anyhow::Result<String> {
        let existing: Option<String> = self.store.lock().query_row(
            "SELECT id FROM sec_runs WHERE workspace_hash = ?1 AND scope_label = ?2 AND mode = ?3 ORDER BY created_at DESC LIMIT 1",
            rusqlite::params![workspace_hash, scope_label, mode],
            |r| r.get(0),
        ).ok();
        if let Some(id) = existing {
            return Ok(id);
        }
        self.create_run(workspace_hash, scope_label, threat_model_sha256, mode)
    }

    /// Insert a finding or return the existing row's id for a repeat
    /// fingerprint — the unique index makes the ledger idempotent across
    /// interrupted reprocessing.
    pub fn upsert_finding(
        &self,
        run_id: &str,
        fingerprint: &str,
        rule_id: &str,
        path: &str,
        line: u32,
        redacted_title: &str,
        payload_json: &str,
    ) -> anyhow::Result<String> {
        let now = now_secs();
        let conn = self.store.lock();
        let existing: Option<String> = conn
            .query_row(
                "SELECT id FROM sec_findings WHERE run_id = ?1 AND fingerprint = ?2",
                rusqlite::params![run_id, fingerprint],
                |r| r.get(0),
            )
            .ok();
        if let Some(id) = existing {
            return Ok(id);
        }
        let id = format!("f-{:x}-{}", now * 1000 + (fastrand::u32(0..1000) as i64), &fingerprint.chars().take(8).collect::<String>());
        conn.execute(
            "INSERT INTO sec_findings (id, run_id, fingerprint, rule_id, path, line, redacted_title, payload_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            rusqlite::params![id, run_id, fingerprint, rule_id, path, line, crate::sec_redact::redact_secrets(redacted_title), crate::sec_redact::redact_secrets(payload_json), now],
        )?;
        drop(conn);
        Ok(id)
    }

    /// Load one finding by id regardless of which run owns it. Patch
    /// orchestration consumes this boundary rather than re-implementing
    /// SQL or duplicating ledger state.
    pub fn get_finding(&self, finding_id: &str) -> anyhow::Result<LedgerFinding> {
        let row = self.store.lock().query_row(
            "SELECT id, fingerprint, rule_id, path, line, redacted_title, status, payload_json FROM sec_findings WHERE id = ?1",
            rusqlite::params![finding_id],
            |r| {
                let status_s: String = r.get(6)?;
                Ok(LedgerFinding {
                    id: r.get(0)?,
                    fingerprint: r.get(1)?,
                    rule_id: r.get(2)?,
                    path: r.get(3)?,
                    line: r.get::<_, i64>(4)? as u32,
                    redacted_title: r.get(5)?,
                    status: FindingStatus::parse(&status_s).unwrap_or(FindingStatus::Candidate),
                    payload_json: r.get(7)?,
                })
            },
        )?;
        Ok(row)
    }

    /// Owning triage run for one finding. Variant discovery uses this so
    /// class-copies enter the same ledger scope as their parent instead
    /// of becoming orphaned rows in an unrelated patch run.
    pub fn run_id_of(&self, finding_id: &str) -> anyhow::Result<String> {
        Ok(self.store.lock().query_row(
            "SELECT run_id FROM sec_findings WHERE id = ?1",
            rusqlite::params![finding_id],
            |r| r.get(0),
        )?)
    }

    pub fn status_of(&self, finding_id: &str) -> anyhow::Result<FindingStatus> {
        let s: String = self.store.lock().query_row(
            "SELECT status FROM sec_findings WHERE id = ?1",
            rusqlite::params![finding_id],
            |r| r.get(0),
        )?;
        FindingStatus::parse(&s).ok_or_else(|| anyhow::anyhow!("corrupt status '{s}' in the ledger"))
    }

    /// The only legal way a finding changes state. Illegal transitions
    /// are a hard error naming both ends — the caller hears exactly which
    /// shortcut it attempted.
    pub fn transition(&self, finding_id: &str, to: FindingStatus) -> anyhow::Result<()> {
        let from = self.status_of(finding_id)?;
        if !can_transition(from, to) {
            anyhow::bail!(
                "illegal finding transition {} → {} — the ledger refuses; the pipeline must walk the legal edges",
                from.as_str(),
                to.as_str()
            );
        }
        self.store.lock().execute(
            "UPDATE sec_findings SET status = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![to.as_str(), now_secs(), finding_id],
        )?;
        Ok(())
    }

    /// Record one verifier vote. UNIQUE(finding_id, vote_index) makes the
    /// write idempotent — an interrupted tally resuming mid-finding never
    /// repays a completed vote.
    pub fn record_vote(
        &self,
        finding_id: &str,
        vote_index: usize,
        verdict: Verdict,
        threat_model_conflict: bool,
        raw_json: &str,
        parse_error: bool,
    ) -> anyhow::Result<()> {
        let verdict_str = match verdict {
            Verdict::Exploitable => "exploitable",
            Verdict::FalsePositive => "false_positive",
            Verdict::Uncertain => "uncertain",
        };
        self.store.lock().execute(
            "INSERT OR IGNORE INTO sec_votes (finding_id, vote_index, verdict, threat_model_conflict, raw_json, parse_error, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![finding_id, vote_index as i64, verdict_str, threat_model_conflict as i64, raw_json, parse_error as i64, now_secs()],
        )?;
        Ok(())
    }

    /// Votes recorded so far, in index order — the resume path reads this
    /// to continue exactly where the tally stopped.
    /// Persist the severity questionnaire outcome: the structural inputs
    /// AND the machine-clamped result travel together, so a reader can
    /// always check the clamp against the answers it rode in on. Written
    /// once per finding — the resume path reads it back instead of
    /// re-paying the questionnaire call.
    pub fn store_severity(
        &self,
        finding_id: &str,
        inputs: &crate::sec_triage::SeverityInputs,
        clamped: crate::sec_triage::Severity,
    ) -> anyhow::Result<()> {
        let payload = serde_json::json!({
            "inputs": inputs,
            "severity": clamped.as_str(),
        });
        self.store.lock().execute(
            "UPDATE sec_findings SET severity_inputs_json = ?2, updated_at = ?3 WHERE id = ?1",
            rusqlite::params![finding_id, payload.to_string(), now_secs()],
        )?;
        Ok(())
    }

    /// The clamped severity stored by a previous attempt, if any.
    pub fn stored_severity(&self, finding_id: &str) -> anyhow::Result<Option<crate::sec_triage::Severity>> {
        let json: Option<String> = self
            .store
            .lock()
            .query_row(
                "SELECT severity_inputs_json FROM sec_findings WHERE id = ?1",
                rusqlite::params![finding_id],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        let Some(json) = json else { return Ok(None) };
        let parsed: serde_json::Value = match serde_json::from_str(&json) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
        Ok(parsed
            .get("severity")
            .and_then(|s| s.as_str())
            .and_then(crate::sec_triage::Severity::parse))
    }

    pub fn completed_votes(&self, finding_id: &str) -> anyhow::Result<Vec<(usize, Verdict, bool)>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare(
            "SELECT vote_index, verdict, threat_model_conflict FROM sec_votes WHERE finding_id = ?1 ORDER BY vote_index",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![finding_id], |r| {
                let idx: i64 = r.get(0)?;
                let v: String = r.get(1)?;
                let tmc: i64 = r.get(2)?;
                Ok((idx as usize, v, tmc != 0))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(i, v, tmc)| {
                (
                    i,
                    match v.as_str() {
                        "exploitable" => Verdict::Exploitable,
                        "false_positive" => Verdict::FalsePositive,
                        _ => Verdict::Uncertain,
                    },
                    tmc,
                )
            })
            .collect())
    }

    pub fn findings_of(&self, run_id: &str, status: Option<FindingStatus>) -> anyhow::Result<Vec<LedgerFinding>> {
        let conn = self.store.lock();
        let sql = match status {
            Some(_) => "SELECT id, fingerprint, rule_id, path, line, redacted_title, status, payload_json FROM sec_findings WHERE run_id = ?1 AND status = ?2 ORDER BY created_at",
            None => "SELECT id, fingerprint, rule_id, path, line, redacted_title, status, payload_json FROM sec_findings WHERE run_id = ?1 ORDER BY created_at",
        };
        let mut stmt = conn.prepare(sql)?;
        let map_row = |r: &rusqlite::Row| {
            let status_s: String = r.get(6)?;
            Ok(LedgerFinding {
                id: r.get(0)?,
                fingerprint: r.get(1)?,
                rule_id: r.get(2)?,
                path: r.get(3)?,
                line: r.get::<_, i64>(4)? as u32,
                redacted_title: r.get(5)?,
                status: FindingStatus::parse(&status_s).unwrap_or(FindingStatus::Candidate),
                payload_json: r.get(7)?,
            })
        };
        let rows: Vec<LedgerFinding> = match status {
            Some(s) => stmt.query_map(rusqlite::params![run_id, s.as_str()], map_row)?.collect::<Result<_, _>>()?,
            None => stmt.query_map(rusqlite::params![run_id], map_row)?.collect::<Result<_, _>>()?,
        };
        Ok(rows)
    }

    /// The run's progress checkpoint — which pipeline phases are done.
    pub fn set_phase(&self, run_id: &str, phase_done: u32) -> anyhow::Result<()> {
        self.store.lock().execute(
            "UPDATE sec_runs SET phase_done = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![phase_done as i64, now_secs(), run_id],
        )?;
        Ok(())
    }

    /// Resume support: the unfinished run of this workspace, if one
    /// exists — resuming continues IT rather than paying a fresh scan.
    pub fn unfinished_run(&self, workspace_hash: &str) -> anyhow::Result<Option<(String, u32)>> {
        let conn = self.store.lock();
        let row = conn
            .query_row(
                // This API is the TRIAGE resume channel, not a generic
                // sec_runs query. Mechanical side runs (variant discovery)
                // share the schema for findings dedup but must never be
                // mistaken for a resumable triage campaign.
                "SELECT id, phase_done FROM sec_runs WHERE workspace_hash = ?1 AND status = 'running' AND scope_label = 'static-triage' ORDER BY created_at DESC LIMIT 1",
                rusqlite::params![workspace_hash],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u32)),
            )
            .ok();
        Ok(row)
    }

    pub fn close_run(&self, run_id: &str, final_status: &str) -> anyhow::Result<()> {
        self.store.lock().execute(
            "UPDATE sec_runs SET status = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![final_status, now_secs(), run_id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod ledger_tests {
    use super::*;

    fn ledger() -> SecLedger {
        SecLedger::new(Store::open_memory().unwrap())
    }

    #[test]
    fn the_ledger_enforces_the_state_machine_in_storage() {
        let l = ledger();
        let run = l.create_run("ws1", "scope", "sha", "static").unwrap();
        let f = l.upsert_finding(&run, "fp1", "sqli", "src/a.rs", 10, "t", "{}").unwrap();
        // candidate → retest_passed refused IN STORAGE, not just in the pure fn
        assert!(l.transition(&f, FindingStatus::RetestPassed).is_err());
        l.transition(&f, FindingStatus::StaticTriaging).unwrap();
        l.transition(&f, FindingStatus::StaticConfirmed).unwrap();
        l.transition(&f, FindingStatus::Patching).unwrap();
        l.transition(&f, FindingStatus::PatchLadderRunning).unwrap();
        l.transition(&f, FindingStatus::RetestPassed).unwrap();
        assert_eq!(l.status_of(&f).unwrap(), FindingStatus::RetestPassed);

        // static-only is a first-class terminal too — and candidate still
        // cannot shortcut into it.
        let f2 = l.upsert_finding(&run, "fp2", "sqli", "src/b.rs", 20, "t2", "{}").unwrap();
        assert!(l.transition(&f2, FindingStatus::RetestPassedStaticOnly).is_err());
        l.transition(&f2, FindingStatus::StaticTriaging).unwrap();
        l.transition(&f2, FindingStatus::StaticConfirmed).unwrap();
        l.transition(&f2, FindingStatus::Patching).unwrap();
        l.transition(&f2, FindingStatus::PatchLadderRunning).unwrap();
        l.transition(&f2, FindingStatus::RetestPassedStaticOnly).unwrap();
        assert_eq!(l.status_of(&f2).unwrap(), FindingStatus::RetestPassedStaticOnly);
        assert_eq!(l.get_finding(&f2).unwrap().path, "src/b.rs");
        assert_eq!(l.run_id_of(&f2).unwrap(), run, "variant candidates inherit the parent's triage scope");
    }

    #[test]
    fn votes_are_idempotent_per_index_and_resume_reads_them() {
        let l = ledger();
        let run = l.create_run("ws1", "scope", "sha", "static").unwrap();
        let f = l.upsert_finding(&run, "fp1", "x", "a", 1, "t", "{}").unwrap();
        l.record_vote(&f, 0, Verdict::Exploitable, false, "{}", false).unwrap();
        l.record_vote(&f, 0, Verdict::FalsePositive, false, "{}", false).unwrap(); // repeat — must NOT overwrite
        l.record_vote(&f, 1, Verdict::Uncertain, false, "{}", true).unwrap();
        let votes = l.completed_votes(&f).unwrap();
        assert_eq!(votes.len(), 2, "the duplicate index never lands: {votes:?}");
        assert_eq!(votes[0].1, Verdict::Exploitable, "first write wins — resume never repays");
        assert_eq!(votes[1].1, Verdict::Uncertain);
    }

    #[test]
    fn find_or_create_run_preserves_variant_dedup_across_patch_invocations() {
        let l = ledger();
        let first = l.find_or_create_run("ws-stable", "patch-variant-discovery", "", "patch-variants").unwrap();
        let second = l.find_or_create_run("ws-stable", "patch-variant-discovery", "", "patch-variants").unwrap();
        assert_eq!(first, second, "mechanical variant discovery must share one ledger scope or fingerprint dedup is dead");
        let a = l.upsert_finding(&first, "variantfp", "sec-patch-variant", "src/copy.py", 9, "t", "{}").unwrap();
        let b = l.upsert_finding(&second, "variantfp", "sec-patch-variant", "src/copy.py", 9, "t", "{}").unwrap();
        assert_eq!(a, b);
        // The variant pseudo-run is ledger storage, not a resumable triage
        // campaign. Triage resume must look straight through it.
        assert!(l.unfinished_run("ws-stable").unwrap().is_none());
    }

    #[test]
    fn upsert_is_idempotent_per_fingerprint() {
        let l = ledger();
        let run = l.create_run("ws1", "scope", "sha", "static").unwrap();
        let a = l.upsert_finding(&run, "samefp", "x", "a", 1, "t", "{}").unwrap();
        let b = l.upsert_finding(&run, "samefp", "x", "a", 1, "t", "{}").unwrap();
        assert_eq!(a, b, "reprocessing an interrupted batch never duplicates");
        assert_eq!(l.findings_of(&run, None).unwrap().len(), 1);
    }

    #[test]
    fn secrets_never_reach_the_database_file_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = opaline_storage::Store::open(tmp.path()).unwrap();
        let ledger = SecLedger::new(store);
        let run = ledger.create_run("ws", "scope", "sha", "static").unwrap();
        let secret_key = "sk-live-zz9y8x7w6v5u4t3s2r1q";
        let secret_pw = "password=Sup3rSecretHunter2";
        let payload = format!("{{\"snippet\": \"key {secret_key} and {secret_pw} in cfg\"}}");
        ledger.upsert_finding(&run, "fp", "rule", "src/a.rs", 1, "title password=TopSecret99", &payload).unwrap();
        // flush and close so every page is on disk
        drop(ledger);
        // grep the raw bytes of every file in the store directory
        for entry in std::fs::read_dir(tmp.path()).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let bytes = std::fs::read(&path).unwrap();
                let haystack = String::from_utf8_lossy(&bytes);
                assert!(!haystack.contains(secret_key), "secret key reached {:?}", path);
                assert!(!haystack.contains("Sup3rSecretHunter2"), "secret password value reached {:?}", path);
                assert!(!haystack.contains("TopSecret99"), "secret in title reached {:?}", path);
            }
        }
    }
}
