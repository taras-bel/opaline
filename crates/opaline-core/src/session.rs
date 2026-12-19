//! Session persistence: sessions, turns, messages in the workspace database.

use opaline_providers::{Message, Usage};
use opaline_storage::evidence::now_millis;
use opaline_storage::Store;

pub struct SessionStore {
    store: Store,
}

impl SessionStore {
    pub fn new(store: Store) -> Self {
        SessionStore { store }
    }

    pub fn create_session(&self, id: &str, workspace: &str, model: &str, mode: &str) -> anyhow::Result<()> {
        let now = now_millis();
        self.store.lock().execute(
            "INSERT OR IGNORE INTO sessions (id, workspace, model, permission_mode, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            rusqlite::params![id, workspace, model, mode, now],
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

    pub fn close_turn(&self, session_id: &str, seq: i64, status: &str, usage: Usage) -> anyhow::Result<()> {
        self.store.lock().execute(
            "UPDATE turns SET status = ?3, finished_at = ?4, input_tokens = ?5, output_tokens = ?6
             WHERE session_id = ?1 AND seq = ?2",
            rusqlite::params![session_id, seq, status, now_millis(), usage.input as i64, usage.output as i64],
        )?;
        self.store.lock().execute(
            "UPDATE sessions SET
                input_tokens = input_tokens + ?2,
                output_tokens = output_tokens + ?3,
                updated_at = ?4
             WHERE id = ?1",
            rusqlite::params![session_id, usage.input as i64, usage.output as i64, now_millis()],
        )?;
        Ok(())
    }

    pub fn append_message(&self, session_id: &str, turn_seq: i64, message: &Message) -> anyhow::Result<()> {
        let role = serde_json::to_string(&message.role)?;
        let parts = serde_json::to_string(&message.parts)?;
        self.store.lock().execute(
            "INSERT INTO messages (session_id, turn_seq, role, parts, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![session_id, turn_seq, role.trim_matches('"'), parts, now_millis()],
        )?;
        Ok(())
    }

    /// Load the full message history of a session, ordered by insertion.
    pub fn load_messages(&self, session_id: &str) -> anyhow::Result<Vec<Message>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare(
            "SELECT role, parts FROM messages WHERE session_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([session_id], |row| {
            let role: String = row.get(0)?;
            let parts: String = row.get(1)?;
            Ok((role, parts))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (role, parts) = row?;
            let role = serde_json::from_str(&format!("\"{role}\""))?;
            let parts = serde_json::from_str(&parts)?;
            out.push(Message { role, parts });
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
}
