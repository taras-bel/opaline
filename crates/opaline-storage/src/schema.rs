//! Versioned forward-only migrations. `user_version` tracks how far the
//! database has been brought; each migration is idempotent SQL applied in
//! one transaction.

use rusqlite::Connection;

const MIGRATIONS: &[&str] = &[
    // v1 — sessions, turns, messages, edit journal, evidence blobs.
    r#"
    CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        title TEXT NOT NULL DEFAULT '',
        workspace TEXT NOT NULL,
        model TEXT NOT NULL DEFAULT '',
        permission_mode TEXT NOT NULL DEFAULT 'ask',
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        cost_musd INTEGER NOT NULL DEFAULT 0,
        compacted_up_to INTEGER NOT NULL DEFAULT 0
    );

    CREATE TABLE turns (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL,
        status TEXT NOT NULL DEFAULT 'running',
        started_at INTEGER NOT NULL,
        finished_at INTEGER,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        UNIQUE(session_id, seq)
    );
    CREATE INDEX idx_turns_session ON turns(session_id, seq);

    CREATE TABLE messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_seq INTEGER NOT NULL,
        role TEXT NOT NULL,
        parts TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX idx_messages_session ON messages(session_id, turn_seq);

    CREATE TABLE edits (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_seq INTEGER NOT NULL,
        path TEXT NOT NULL,
        tool TEXT NOT NULL,
        before_hash TEXT,
        after_hash TEXT,
        before_content BLOB,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX idx_edits_session ON edits(session_id, id);

    CREATE TABLE evidence (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_seq INTEGER NOT NULL,
        source TEXT NOT NULL,
        content TEXT NOT NULL,
        byte_len INTEGER NOT NULL,
        hash TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX idx_evidence_session ON evidence(session_id, id);

    CREATE VIRTUAL TABLE evidence_fts USING fts5(
        content,
        content='evidence',
        content_rowid='id',
        tokenize='trigram'
    );

    CREATE TRIGGER evidence_ai AFTER INSERT ON evidence BEGIN
        INSERT INTO evidence_fts(rowid, content) VALUES (new.id, new.content);
    END;
    CREATE TRIGGER evidence_ad AFTER DELETE ON evidence BEGIN
        INSERT INTO evidence_fts(evidence_fts, rowid, content) VALUES('delete', old.id, old.content);
    END;
    "#,
    // v2 — every session remembers its provider, not just the model: the
    // same model id on two providers is two different things, and the arena
    // ("one task, two models") depends on telling them apart.
    r#"
    ALTER TABLE sessions ADD COLUMN provider TEXT NOT NULL DEFAULT '';
    "#,
    // v3 — reasoning effort per session, empty = provider default. Same
    // argument as provider: the arena compares efforts as much as models,
    // and a resume must not silently change how the session thinks.
    r#"
    ALTER TABLE sessions ADD COLUMN effort TEXT NOT NULL DEFAULT '';
    "#,
    // v4 — the agent's working task list, one JSON payload per session.
    // Full-replacement semantics: partial updates corrupt, atomic rewrite
    // is idempotent — the list IS the state, not a log of edits.
    r#"
    CREATE TABLE todos (
        session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
        payload TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );
    "#,
    // v5 — the orchestration arrangement of the session: empty is solo,
    // anything else is the serde-json of the Arrangement enum. Text, not
    // normalized columns, because the arrangement is one atomic fact —
    // nobody ever queries "all sessions whose ward is X" in sql.
    r#"
    ALTER TABLE sessions ADD COLUMN arrangement TEXT NOT NULL DEFAULT '';
    "#,
    // v6 — per-message authorship for multi-agent transcripts: empty is
    // the natural author of the role (the session's model for assistant,
    // the user for user), anything else names the actual speaker — duo
    // renders "windsurf/swe-2-1" over its half of the rows. Default-empty
    // means every pre-existing row is already correct without backfill.
    r#"
    ALTER TABLE messages ADD COLUMN author TEXT NOT NULL DEFAULT '';
    "#,
    // v7 — compaction snapshots: the compacted working transcript as it
    // stood at compaction time, keyed one-per-session and replaced on
    // every later compaction. The raw messages table stays the append-only
    // audit — the snapshot is the RESTART view, so a resumed session keeps
    // its compressed context instead of resurrecting the full history and
    // immediately overflowing again. up_to_message_id is the raw-store
    // boundary the snapshot covers; anything newer loads raw behind it.
    r#"
    CREATE TABLE compaction_snapshots (
        session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
        up_to_message_id INTEGER NOT NULL,
        messages_json TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    "#,
    // v8 — evidence isolation and honest retention. Pins protect the ids
    // compaction tombstones actively reference: a row the model is about
    // to be pointed at must not evaporate under FIFO pressure mid-turn.
    // The evictions journal is what lets a fetch distinguish "never
    // existed" from "evicted by retention" — emptiness used to answer
    // both, and a silent lie at retrieval time is worse than a loud miss.
    r#"
    CREATE TABLE evidence_pins (
        evidence_id INTEGER NOT NULL,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (evidence_id, session_id)
    );
    CREATE TABLE evidence_evictions (
        evidence_id INTEGER NOT NULL,
        session_id TEXT NOT NULL,
        byte_len INTEGER NOT NULL,
        evicted_at INTEGER NOT NULL
    );
    "#,
    // vN — security triage ledger (O5-09): runs, findings, per-vote rows.
    // payload_json is redacted upstream before insert — secrets never
    // reach these columns. votes carry the individual (finding, index)
    // key so an interrupted tally never repays completed votes.
    r#"
    CREATE TABLE sec_runs (
        id TEXT PRIMARY KEY,
        workspace_hash TEXT NOT NULL,
        scope_label TEXT NOT NULL DEFAULT '',
        threat_model_sha256 TEXT NOT NULL DEFAULT '',
        mode TEXT NOT NULL DEFAULT 'static',
        phase_done INTEGER NOT NULL DEFAULT 0,
        status TEXT NOT NULL DEFAULT 'running',
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );

    CREATE TABLE sec_findings (
        id TEXT PRIMARY KEY,
        run_id TEXT NOT NULL REFERENCES sec_runs(id) ON DELETE CASCADE,
        fingerprint TEXT NOT NULL,
        rule_id TEXT NOT NULL DEFAULT '',
        path TEXT NOT NULL,
        line INTEGER NOT NULL DEFAULT 0,
        redacted_title TEXT NOT NULL DEFAULT '',
        payload_json TEXT NOT NULL DEFAULT '{}',
        status TEXT NOT NULL DEFAULT 'candidate',
        severity_inputs_json TEXT,
        severity_final TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE INDEX idx_sec_findings_run ON sec_findings(run_id, status);
    CREATE UNIQUE INDEX idx_sec_findings_fp ON sec_findings(run_id, fingerprint);

    CREATE TABLE sec_votes (
        finding_id TEXT NOT NULL REFERENCES sec_findings(id) ON DELETE CASCADE,
        vote_index INTEGER NOT NULL,
        verdict TEXT NOT NULL,
        threat_model_conflict INTEGER NOT NULL DEFAULT 0,
        raw_json TEXT NOT NULL DEFAULT '',
        parse_error INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        UNIQUE(finding_id, vote_index)
    );
    "#,
];

pub fn migrate(conn: &Connection) -> anyhow::Result<()> {
    let current: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = (i + 1) as u32;
        if current >= version {
            continue;
        }
        conn.execute_batch("BEGIN")?;
        let result = conn.execute_batch(sql);
        match result {
            Ok(()) => {
                conn.pragma_update(None, "user_version", version)?;
                conn.execute_batch("COMMIT")?;
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(anyhow::anyhow!("migration v{version} failed: {e}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let version: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(version, MIGRATIONS.len() as u32);
    }
}
