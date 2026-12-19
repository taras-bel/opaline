//! The edit journal: every mutation of a workspace file records the prior
//! bytes, so any turn is rewindable. Rewind restores file contents in
//! reverse order — the inverse of the gnhf lesson that the workspace is the
//! unit of truth, applied at file granularity inside one workspace.

use opaline_storage::evidence::now_millis;
use opaline_storage::Store;
use sha2::{Digest, Sha256};
use std::path::Path;

pub struct Journal {
    store: Store,
}

#[derive(Debug)]
pub struct JournalEntry {
    pub id: i64,
    pub turn_seq: i64,
    pub path: String,
    pub tool: String,
}

impl Journal {
    pub fn new(store: Store) -> Self {
        Journal { store }
    }

    /// Record the state of `path` before a mutation. Call before write_file
    /// and edit_file apply their change. `before` is `None` when the file is
    /// being created — rewinding then means deleting it.
    pub fn record(
        &self,
        session_id: &str,
        turn_seq: i64,
        path: &str,
        tool: &str,
        before: Option<&[u8]>,
    ) -> anyhow::Result<()> {
        let before_hash = before.map(|b| hex(b));
        self.store.lock().execute(
            "INSERT INTO edits (session_id, turn_seq, path, tool, before_hash, before_content, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                session_id,
                turn_seq,
                path,
                tool,
                before_hash,
                before,
                now_millis()
            ],
        )?;
        Ok(())
    }

    /// Everything one session mutated, newest first.
    pub fn entries(&self, session_id: &str) -> anyhow::Result<Vec<JournalEntry>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare(
            "SELECT id, turn_seq, path, tool FROM edits WHERE session_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([session_id], |row| {
            Ok(JournalEntry {
                id: row.get(0)?,
                turn_seq: row.get(1)?,
                path: row.get(2)?,
                tool: row.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Restore the workspace files to their state before the turn `turn_seq`
    /// started — undo that turn and everything after it. For each file the
    /// before-state of its OLDEST mutation in the range is the correct
    /// restoration target. Returns the paths restored.
    pub fn rewind_to_before_turn(&self, session_id: &str, turn_seq: i64, workspace: &Path) -> anyhow::Result<Vec<String>> {
        // Oldest first: the first record per path is its pre-mutation state.
        let rows: Vec<(String, Option<Vec<u8>>)> = {
            let conn = self.store.lock();
            let mut stmt = conn.prepare(
                "SELECT path, before_content FROM edits
                 WHERE session_id = ?1 AND turn_seq >= ?2 ORDER BY id ASC",
            )?;
            let collected: Result<Vec<_>, _> = stmt
                .query_map(rusqlite::params![session_id, turn_seq], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<Vec<u8>>>(1)?))
                })?
                .collect();
            collected?
        };

        let mut seen = std::collections::HashSet::new();
        let mut restored = Vec::new();
        for (rel_path, before) in &rows {
            if !seen.insert(rel_path.clone()) {
                continue;
            }
            let full = workspace.join(rel_path);
            match before {
                Some(bytes) => std::fs::write(&full, bytes)?,
                None => {
                    if full.exists() {
                        std::fs::remove_file(&full)?;
                    }
                }
            }
            restored.push(rel_path.clone());
        }

        if !rows.is_empty() {
            self.store.lock().execute(
                "DELETE FROM edits WHERE session_id = ?1 AND turn_seq >= ?2",
                rusqlite::params![session_id, turn_seq],
            )?;
        }
        Ok(restored)
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewind_restores_pre_turn_state() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        std::fs::write(ws.join("a.txt"), b"original").unwrap();

        let store = Store::open_memory().unwrap();
        store.lock().execute(
            "INSERT INTO sessions (id, workspace, created_at, updated_at) VALUES ('s1', '', 1, 1)", [],
        ).unwrap();
        let journal = Journal::new(store.clone());

        // Turn 1 edits a.txt and creates b.txt.
        let before_a = std::fs::read(ws.join("a.txt")).unwrap();
        journal.record("s1", 1, "a.txt", "edit_file", Some(&before_a)).unwrap();
        std::fs::write(ws.join("a.txt"), b"modified").unwrap();
        journal.record("s1", 1, "b.txt", "write_file", None).unwrap();
        std::fs::write(ws.join("b.txt"), b"new file").unwrap();

        assert_eq!(std::fs::read(ws.join("a.txt")).unwrap(), b"modified");
        assert!(ws.join("b.txt").exists());

        let restored = journal.rewind_to_before_turn("s1", 1, ws).unwrap();
        assert!(restored.contains(&"a.txt".to_string()));
        assert!(restored.contains(&"b.txt".to_string()));
        assert_eq!(std::fs::read(ws.join("a.txt")).unwrap(), b"original");
        assert!(!ws.join("b.txt").exists(), "created file must be removed by rewind");

        // Journal rows for the rewound range are gone.
        assert!(journal.entries("s1").unwrap().is_empty());
    }

    #[test]
    fn rewind_only_affects_target_range() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        std::fs::write(ws.join("a.txt"), b"v0").unwrap();

        let store = Store::open_memory().unwrap();
        store.lock().execute(
            "INSERT INTO sessions (id, workspace, created_at, updated_at) VALUES ('s1', '', 1, 1)", [],
        ).unwrap();
        let journal = Journal::new(store.clone());

        // Turn 1: v0 -> v1. Turn 2: v1 -> v2.
        journal.record("s1", 1, "a.txt", "edit_file", Some(b"v0")).unwrap();
        std::fs::write(ws.join("a.txt"), b"v1").unwrap();
        journal.record("s1", 2, "a.txt", "edit_file", Some(b"v1")).unwrap();
        std::fs::write(ws.join("a.txt"), b"v2").unwrap();

        // Rewind only turn 2: file returns to v1, turn 1 survives in journal.
        journal.rewind_to_before_turn("s1", 2, ws).unwrap();
        assert_eq!(std::fs::read(ws.join("a.txt")).unwrap(), b"v1");
        assert_eq!(journal.entries("s1").unwrap().len(), 1);
    }
}
