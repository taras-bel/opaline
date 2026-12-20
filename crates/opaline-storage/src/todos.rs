//! The agent's working task list: one JSON payload per session, replaced
//! atomically. Why replacement rather than item edits: partial updates
//! corrupt under retry and compaction, the list IS the state — not a log
//! of edits — and atomic rewrite is idempotent by construction.

use crate::Store;

pub struct TodoStore {
    store: Store,
}

impl TodoStore {
    pub fn new(store: Store) -> Self {
        TodoStore { store }
    }

    /// Replace the session's whole list. `payload` is the validated JSON
    /// array — validation is the tool layer's job, this is the truth store.
    pub fn set(&self, session_id: &str, payload: &str) -> anyhow::Result<()> {
        self.store.lock().execute(
            "INSERT INTO todos (session_id, payload, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id) DO UPDATE SET payload = ?2, updated_at = ?3",
            rusqlite::params![session_id, payload, crate::evidence::now_millis()],
        )?;
        Ok(())
    }

    /// The current payload, None when the session never wrote one.
    pub fn get(&self, session_id: &str) -> anyhow::Result<Option<String>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare("SELECT payload FROM todos WHERE session_id = ?1")?;
        let mut rows = stmt.query_map([session_id], |row| row.get::<_, String>(0))?;
        Ok(rows.next().transpose()?)
    }
}
