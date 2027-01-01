//! Session persistence: sessions, turns, messages in the workspace database.

use opaline_providers::{Message, Usage};
use opaline_storage::evidence::now_millis;
use opaline_storage::Store;

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub provider: String,
    pub model: String,
    pub permission_mode: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub first_user_preview: Option<String>,
}

pub struct SessionStore {
    store: Store,
}

impl SessionStore {
    pub fn new(store: Store) -> Self {
        SessionStore { store }
    }

    /// Escape hatch for queries the typed API does not shape — the duo
    /// freshness SQL joins messages against turns in one statement.
    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn create_session(&self, id: &str, workspace: &str, model: &str, mode: &str) -> anyhow::Result<()> {
        self.create_session_full(id, workspace, model, "", mode)
    }

    pub fn create_session_full(&self, id: &str, workspace: &str, model: &str, provider: &str, mode: &str) -> anyhow::Result<()> {
        let now = now_millis();
        self.store.lock().execute(
            "INSERT OR IGNORE INTO sessions (id, workspace, model, provider, permission_mode, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            rusqlite::params![id, workspace, model, provider, mode, now],
        )?;
        Ok(())
    }

    /// Model/provider changes mid-session: the row remembers so a resume
    /// continues with what the user last picked, not the app default.
    pub fn update_selection(&self, session_id: &str, provider: &str, model: &str) -> anyhow::Result<()> {
        self.store.lock().execute(
            "UPDATE sessions SET provider = ?2, model = ?3, updated_at = ?4 WHERE id = ?1",
            rusqlite::params![session_id, provider, model, now_millis()],
        )?;
        Ok(())
    }

    /// What a session runs on — needed to rebuild its driver on resume.
    /// The effort half of the selection: empty string means provider default.
    pub fn selection(&self, session_id: &str) -> anyhow::Result<Option<(String, String)>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare("SELECT provider, model FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query([session_id])?;
        match rows.next()? {
            Some(row) => Ok(Some((row.get(0)?, row.get(1)?))),
            None => Ok(None),
        }
    }

    /// Reasoning effort the session runs at — "" when never set, which the
    /// wire translates to "do not send the parameter" rather than a bogus
    /// value.
    pub fn effort(&self, session_id: &str) -> anyhow::Result<Option<String>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare("SELECT effort FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query([session_id])?;
        match rows.next()? {
            Some(row) => row.get(0).map(Some).map_err(Into::into),
            None => Ok(None),
        }
    }

    pub fn update_effort(&self, session_id: &str, effort: &str) -> anyhow::Result<()> {
        self.store.lock().execute(
            "UPDATE sessions SET effort = ?2, updated_at = ?3 WHERE id = ?1",
            rusqlite::params![session_id, effort, now_millis()],
        )?;
        Ok(())
    }

    /// The orchestration arrangement cell — raw text, empty for solo.
    /// Parsing lives in `orchestra::Arrangement::from_column`; storage
    /// stays dumb about the shape so a future arrangement variant is a
    /// core change, not a schema change.
    pub fn arrangement_cell(&self, session_id: &str) -> anyhow::Result<Option<String>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare("SELECT arrangement FROM sessions WHERE id = ?1")?;
        let mut rows = stmt.query([session_id])?;
        match rows.next()? {
            Some(row) => row.get(0).map(Some).map_err(Into::into),
            None => Ok(None),
        }
    }

    pub fn update_arrangement(&self, session_id: &str, cell: &str) -> anyhow::Result<()> {
        self.store.lock().execute(
            "UPDATE sessions SET arrangement = ?2, updated_at = ?3 WHERE id = ?1",
            rusqlite::params![session_id, cell, now_millis()],
        )?;
        Ok(())
    }

    pub fn open_turn(&self, session_id: &str, seq: i64) -> anyhow::Result<()> {
        self.store.lock().execute(
            "INSERT INTO turns (session_id, seq, status, started_at) VALUES (?1, ?2, 'running', ?3)",
            rusqlite::params![session_id, seq, now_millis()],
        )?;
        Ok(())
    }

    /// Sweep zombie turns at driver (re)start: a 'running' row when no
    /// driver was alive is a corpse — the process died or the task panicked
    /// mid-turn, and the row would otherwise spin in the transcript
    /// forever. The driver starting NOW is the proof that nothing from
    /// before is running.
    pub fn interrupt_stale_turns(&self, session_id: &str) -> anyhow::Result<u64> {
        let n = self.store.lock().execute(
            "UPDATE turns SET status = 'interrupted', finished_at = ?2 WHERE session_id = ?1 AND status = 'running'",
            rusqlite::params![session_id, now_millis()],
        )?;
        Ok(n as u64)
    }

    pub fn close_turn(&self, session_id: &str, seq: i64, status: &str, usage: Usage) -> anyhow::Result<()> {
        // One transaction for both updates: a crash between them used to
        // leave the turn closed but the session totals never incremented —
        // usage accounting silently undercounted, which is exactly the
        // number the user watches for cost.
        let mut conn = self.store.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE turns SET status = ?3, finished_at = ?4, input_tokens = ?5, output_tokens = ?6
             WHERE session_id = ?1 AND seq = ?2",
            rusqlite::params![session_id, seq, status, now_millis(), usage.input as i64, usage.output as i64],
        )?;
        tx.execute(
            "UPDATE sessions SET
                input_tokens = input_tokens + ?2,
                output_tokens = output_tokens + ?3,
                updated_at = ?4
             WHERE id = ?1",
            rusqlite::params![session_id, usage.input as i64, usage.output as i64, now_millis()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn append_message(&self, session_id: &str, turn_seq: i64, message: &Message) -> anyhow::Result<()> {
        self.append_message_authored(session_id, turn_seq, message, "")
    }

    /// The general form: `author` names the actual speaker when it is not
    /// the natural one for the role — duo tags each assistant row with the
    /// model that produced it. Empty keeps the row indistinguishable from
    /// everything written before the column existed.
    pub fn append_message_authored(&self, session_id: &str, turn_seq: i64, message: &Message, author: &str) -> anyhow::Result<()> {
        let role = serde_json::to_string(&message.role)?;
        let parts = serde_json::to_string(&message.parts)?;
        self.store.lock().execute(
            "INSERT INTO messages (session_id, turn_seq, role, parts, author, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![session_id, turn_seq, role.trim_matches('"'), parts, author, now_millis()],
        )?;
        Ok(())
    }

    /// Load the full message history of a session, ordered by insertion.
    pub fn load_messages(&self, session_id: &str) -> anyhow::Result<Vec<Message>> {
        Ok(self.load_messages_authored(session_id)?.into_iter().map(|(m, _)| m).collect())
    }

    /// The authored form: each message paired with its author cell —
    /// empty for natural authorship. Duo rendering and the mirrored
    /// projection both key off this.
    pub fn load_messages_authored(&self, session_id: &str) -> anyhow::Result<Vec<(Message, String)>> {
        let (messages, problems) = self.load_messages_resilient(session_id)?;
        if let Some(first) = problems.into_iter().next() {
            return Err(anyhow::anyhow!(first));
        }
        Ok(messages)
    }

    /// The resilient form: rows whose stored JSON no longer deserializes
    /// (part-shape drift across versions, a torn write) are SKIPPED, not
    /// fatal. Partial memory serves the model better than the alternative
    /// the strict form actually produced at every call site — the error
    /// met `unwrap_or_default` and the session continued with TOTAL
    /// amnesia, silently. Corruption is still never invisible: the
    /// problems vector names each lost row so the runtime can say out
    /// loud what happened. SQL-level failures (a dead database) still
    /// error — there is no honest transcript without a readable store.
    pub fn load_messages_resilient(&self, session_id: &str) -> anyhow::Result<(Vec<(Message, String)>, Vec<String>)> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare(
            "SELECT id, role, parts, author FROM messages WHERE session_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([session_id], |row| {
            let id: i64 = row.get(0)?;
            let role: String = row.get(1)?;
            let parts: String = row.get(2)?;
            let author: String = row.get(3)?;
            Ok((id, role, parts, author))
        })?;
        let mut out = Vec::new();
        let mut problems = Vec::new();
        for row in rows {
            let (id, role, parts, author) = row?;
            let parsed = serde_json::from_str::<opaline_providers::Role>(&format!("\"{role}\""))
                .and_then(|role| serde_json::from_str::<Vec<opaline_providers::Part>>(&parts).map(|parts| (role, parts)));
            match parsed {
                Ok((role, parts)) => out.push((Message { role, parts }, author)),
                Err(e) => problems.push(format!(
                    "message row {id} of session {session_id} failed to deserialize and was dropped from the transcript: {e}"
                )),
            }
        }
        Ok((out, problems))
    }

    /// Sessions of this workspace, most recently active first, each with a
    /// preview of its first user message for pickers.
    pub fn list_sessions(&self) -> anyhow::Result<Vec<SessionSummary>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.model, s.permission_mode, s.created_at, s.updated_at,
                    s.input_tokens, s.output_tokens,
                    (SELECT parts FROM messages m WHERE m.session_id = s.id AND m.role = 'user'
                     ORDER BY m.id LIMIT 1),
                    s.provider
             FROM sessions s ORDER BY s.updated_at DESC, s.rowid DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, model, mode, created_at, updated_at, input_tokens, output_tokens, first_user, provider) = row?;
            let preview = first_user
                .and_then(|parts| serde_json::from_str::<Vec<opaline_providers::Part>>(&parts).ok())
                .and_then(|parts| {
                    parts.into_iter().find_map(|p| match p {
                        opaline_providers::Part::Text { text } => Some(text),
                        _ => None,
                    })
                })
                .map(|t| t.chars().take(80).collect());
            out.push(SessionSummary {
                id,
                provider,
                model,
                permission_mode: mode,
                created_at,
                updated_at,
                input_tokens: input_tokens as u64,
                output_tokens: output_tokens as u64,
                first_user_preview: preview,
            });
        }
        Ok(out)
    }

    pub fn next_turn_seq(&self, session_id: &str) -> anyhow::Result<i64> {
        let seq: i64 = self.store.lock().query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM turns WHERE session_id = ?1",
            [session_id],
            |r| r.get(0),
        )?;
        Ok(seq)
    }

    /// Open a turn and allocate its sequence atomically — one INSERT
    /// under the write lock, so concurrent drivers (the duo pair) can
    /// never read the same MAX+1 and collide on UNIQUE(session_id, seq).
    /// Returns the allocated seq. Solo paths keep next_turn_seq+open_turn
    /// because they never race; anything concurrent MUST use this.
    pub fn open_turn_atomic(&self, session_id: &str) -> anyhow::Result<i64> {
        let lock = self.store.lock();
        lock.execute(
            "INSERT INTO turns (session_id, seq, status, started_at)              SELECT ?1, COALESCE(MAX(seq), 0) + 1, 'running', ?2 FROM turns WHERE session_id = ?1",
            rusqlite::params![session_id, now_millis()],
        )?;
        let seq: i64 = lock.query_row(
            "SELECT seq FROM turns WHERE id = last_insert_rowid()",
            [],
            |r| r.get(0),
        )?;
        Ok(seq)
    }

    /// Record one shadow-git checkpoint outcome for a turn (O5-05). The
    /// primary key IS the dedup: INSERT OR IGNORE means the first attempt
    /// of a kind wins and a repeated pre-checkpoint in the same turn is a
    /// no-op — exactly the once-per-turn semantics the spec wants.
    /// Returns true when the row was actually written.
    pub fn record_checkpoint(
        &self,
        session_id: &str,
        turn_seq: i64,
        kind: &str,
        status: &str,
        commit_hash: Option<&str>,
        detail: Option<&str>,
    ) -> anyhow::Result<bool> {
        let n = self.store.lock().execute(
            "INSERT OR IGNORE INTO turn_checkpoints (session_id, turn_seq, kind, status, commit_hash, detail, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![session_id, turn_seq, kind, status, commit_hash, detail, now_millis()],
        )?;
        Ok(n > 0)
    }

    /// Whether a checkpoint of this kind already exists for the turn —
    /// the pre/post pairing predicate: a post-checkpoint is meaningful
    /// exactly when a pre-checkpoint was attempted.
    pub fn has_checkpoint(&self, session_id: &str, turn_seq: i64, kind: &str) -> anyhow::Result<bool> {
        let n: i64 = self.store.lock().query_row(
            "SELECT COUNT(*) FROM turn_checkpoints WHERE session_id = ?1 AND turn_seq = ?2 AND kind = ?3",
            rusqlite::params![session_id, turn_seq, kind],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// All checkpoint rows for a turn, pre first — rewind and the honest
    /// metadata display both read through this.
    pub fn checkpoints_for_turn(
        &self,
        session_id: &str,
        turn_seq: i64,
    ) -> anyhow::Result<Vec<(String, String, Option<String>, Option<String>)>> {
        let lock = self.store.lock();
        let mut stmt = lock.prepare(
            "SELECT kind, status, commit_hash, detail FROM turn_checkpoints
             WHERE session_id = ?1 AND turn_seq = ?2 ORDER BY kind DESC",
        )?;
        let rows = stmt.query_map(rusqlite::params![session_id, turn_seq], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// The newest committed shadow snapshot in the session, across both
    /// kinds — rewind's currency anchor. Any checkpoint row is a verified
    /// machine snapshot of a turn boundary; the latest one is the honest
    /// answer to "what did the agent's work leave behind", because post
    /// of the last mutation turn and pre of the turn after it are the
    /// same tree. Within one seq, post is later than pre — and 'post'
    /// sorts before 'pre' ascending, which is exactly the tiebreak.
    pub fn latest_checkpoint_hash(&self, session_id: &str) -> anyhow::Result<Option<String>> {
        let lock = self.store.lock();
        let mut stmt = lock.prepare(
            "SELECT commit_hash FROM turn_checkpoints
             WHERE session_id = ?1 AND status IN ('committed', 'unchanged') AND commit_hash IS NOT NULL
             ORDER BY turn_seq DESC, kind ASC LIMIT 1",
        )?;
        let mut rows = stmt.query(rusqlite::params![session_id])?;
        Ok(rows.next()?.map(|r| r.get(0)).transpose()?)
    }

    /// The latest turn that has any pre-checkpoint row — undo's default
    /// target when the user does not name one.
    pub fn latest_checkpointed_turn(&self, session_id: &str) -> anyhow::Result<Option<i64>> {
        let v: Option<i64> = self.store.lock().query_row(
            "SELECT MAX(turn_seq) FROM turn_checkpoints WHERE session_id = ?1 AND kind = 'pre'",
            rusqlite::params![session_id],
            |r| r.get(0),
        )?;
        Ok(v)
    }

    /// Consume checkpoint rows from a turn onward — rewind's bookkeeping
    /// mirror of the journal's row consumption. Rows describing states
    /// the rewind just erased must not survive to anchor a later
    /// currency check against a tree that no longer exists.
    pub fn delete_checkpoints_from(&self, session_id: &str, turn_seq: i64) -> anyhow::Result<u64> {
        let n = self.store.lock().execute(
            "DELETE FROM turn_checkpoints WHERE session_id = ?1 AND turn_seq >= ?2",
            rusqlite::params![session_id, turn_seq],
        )?;
        Ok(n as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_sessions_orders_by_recency_with_previews() {
        let store = opaline_storage::Store::open_memory().unwrap();
        let sessions = SessionStore::new(store);
        sessions.create_session("a", "/w", "m", "ask").unwrap();
        sessions.create_session("b", "/w", "m", "ask").unwrap();
        sessions.open_turn("a", 1).unwrap();
        sessions.append_message("a", 1, &Message::user("hello from a")).unwrap();
        sessions.close_turn("a", 1, "done", Usage::default()).unwrap();
        sessions.open_turn("b", 1).unwrap();
        sessions.append_message("b", 1, &Message::user("hello from b")).unwrap();
        sessions.close_turn("b", 1, "done", Usage::default()).unwrap();

        let list = sessions.list_sessions().unwrap();
        assert_eq!(list.len(), 2);
        // b was updated last, so it comes first.
        assert_eq!(list[0].id, "b");
        assert_eq!(list[0].first_user_preview.as_deref(), Some("hello from b"));
        assert_eq!(list[1].first_user_preview.as_deref(), Some("hello from a"));
    }

    #[test]
    fn arrangement_roundtrips_and_defaults_empty() {
        use crate::orchestra::{Arrangement, ModelRef};
        let store = opaline_storage::Store::open_memory().unwrap();
        let sessions = SessionStore::new(store);
        sessions.create_session("a", "/w", "m", "ask").unwrap();

        // A fresh row reads as solo — the migration default is the
        // behavior sessions always had.
        let cell = sessions.arrangement_cell("a").unwrap().unwrap();
        assert_eq!(Arrangement::from_column(&cell), Arrangement::Solo);

        let duo = Arrangement::Duo {
            a: ModelRef::new("windsurf", "swe-2-1"),
            b: ModelRef::new("opencode", "glm-5-free"),
        };
        sessions.update_arrangement("a", &duo.to_column()).unwrap();
        let cell = sessions.arrangement_cell("a").unwrap().unwrap();
        assert_eq!(Arrangement::from_column(&cell), duo);

        // Back to solo writes the empty cell, not a json null.
        sessions.update_arrangement("a", &Arrangement::Solo.to_column()).unwrap();
        let cell = sessions.arrangement_cell("a").unwrap().unwrap();
        assert_eq!(cell, "");
    }
}
