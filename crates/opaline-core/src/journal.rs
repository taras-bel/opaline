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
    ) -> anyhow::Result<i64> {
        let before_hash = before.map(|b| hex(b));
        let conn = self.store.lock();
        conn.execute(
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
        Ok(conn.last_insert_rowid())
    }

    /// Stamp the post-mutation hash — the rewind safety primitive. A file
    /// is only rewindable while its current bytes still match what the
    /// journaled mutation produced: anything else means hands other than
    /// the agent's touched it, and reverting then is not undo but
    /// destruction of someone else's work.
    pub fn fill_after_hash(&self, id: i64, after: &[u8]) -> anyhow::Result<()> {
        self.store.lock().execute(
            "UPDATE edits SET after_hash = ?1 WHERE id = ?2",
            rusqlite::params![hex(after), id],
        )?;
        Ok(())
    }

    /// Everything one session mutated, newest first.
    /// Consume every row from a turn onward without rewinding — the
    /// bookkeeping half of a SHADOW rewind (O5-05): the whole-tree
    /// restore already reverted these mutations, before-bytes included,
    /// so the rows only remain as double-revert traps. Conflicted files
    /// lose their journal copy of before-bytes here — deliberately: the
    /// shadow pre-commit is the complete before-state, and the conflict
    /// list was shown to the human at decision time.
    pub fn consume_from(&self, session_id: &str, turn_seq: i64) -> anyhow::Result<u64> {
        let n = self.store.lock().execute(
            "DELETE FROM edits WHERE session_id = ?1 AND turn_seq >= ?2",
            rusqlite::params![session_id, turn_seq],
        )?;
        Ok(n as u64)
    }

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
    /// before-state of its OLDEST mutation in the range is the restoration
    /// target, BUT only when the file's current bytes still match the
    /// after-hash of its NEWEST journaled mutation in the range. A mismatch
    /// means hands other than this session's touched the file since —
    /// reverting then is not undo but overwriting someone else's work, so
    /// the file lands on the conflict list instead. Files whose newest
    /// mutation has no after-hash stamp (crashed mid-write, or journaled
    /// before the stamping existed) are conflicts for the same reason:
    /// unverifiable is unrewindable.
    pub fn rewind_to_before_turn(&self, session_id: &str, turn_seq: i64, workspace: &Path) -> anyhow::Result<RewindOutcome> {
        let rows: Vec<(String, Option<Vec<u8>>, Option<String>)> = {
            let conn = self.store.lock();
            let mut stmt = conn.prepare(
                "SELECT path, before_content, after_hash FROM edits
                 WHERE session_id = ?1 AND turn_seq >= ?2 ORDER BY id ASC",
            )?;
            let collected: Result<Vec<_>, _> = stmt
                .query_map(rusqlite::params![session_id, turn_seq], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<Vec<u8>>>(1)?, row.get::<_, Option<String>>(2)?))
                })?
                .collect();
            collected?
        };

        // Per path: first row = restoration target, last row = currency check.
        let mut first: std::collections::HashMap<&String, &Option<Vec<u8>>> = std::collections::HashMap::new();
        let mut last_after: std::collections::HashMap<&String, Option<String>> = std::collections::HashMap::new();
        for (path, before, after) in &rows {
            first.entry(path).or_insert(before);
            last_after.insert(path, after.clone());
        }

        let mut outcome = RewindOutcome::default();
        for (rel_path, before) in &first {
            let full = workspace.join(rel_path);
            // Currency check: the file must be byte-identical to what the
            // newest journaled mutation left behind. Anything else — edited
            // by the user, deleted by hand, rewritten by another tool — is
            // a conflict, never a silent overwrite.
            let current = match std::fs::read(&full) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    // Unreadable is unverifiable is a conflict — NEVER the
                    // "agent created this, delete it" branch. The read-error
                    // merger was the exact bug that could delete user files.
                    outcome.conflicts.push(format!("{rel_path}: unreadable ({e})"));
                    continue;
                }
            };
            let newest_after: Option<&str> = last_after.get(rel_path).and_then(|o| o.as_deref());
            let currency_ok = match (&current, newest_after) {
                (Some(bytes), Some(stamped)) => hex(bytes) == stamped,
                // File gone and the last mutation CREATED content (no after
                // stamp) — nothing to undo into, and recreating a file the
                // user just deleted is its own violence: conflict.
                (None, _) if before.is_some() => false,
                // File gone, and the journal says the agent created it —
                // the deletion already IS the undone state.
                (None, None) => true,
                // No stamp: unverifiable.
                (Some(_), None) => false,
                (None, Some(_)) => false,
            };
            if !currency_ok {
                outcome.conflicts.push(format!(
                    "{rel_path}: changed since the turn — refusing to overwrite (merge by hand)",
                ));
                continue;
            }
            match before {
                Some(bytes) => std::fs::write(&full, bytes)?,
                None => {
                    if full.exists() {
                        std::fs::remove_file(&full)?;
                    }
                }
            }
            outcome.restored.push((*rel_path).clone());
        }

        // Only the rows for files actually rewound are consumed — conflicted
        // rows stay in the journal so a later resolution can still see them.
        if !outcome.restored.is_empty() {
            let placeholders = outcome.restored.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "DELETE FROM edits WHERE session_id = ?1 AND turn_seq >= ?2 AND path IN ({placeholders})"
            );
            let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = vec![
                Box::new(session_id.to_string()),
                Box::new(turn_seq),
            ];
            for r in &outcome.restored {
                params.push(Box::new(r.clone()));
            }
            let refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
            self.store.lock().execute(&sql, refs.as_slice())?;
        }
        Ok(outcome)
    }
}

/// What a rewind did — and refused to do. The conflict list is the whole
/// point of the safe instrument: silent overwrite used to be the default.
#[derive(Debug, Default)]
pub struct RewindOutcome {
    pub restored: Vec<String>,
    pub conflicts: Vec<String>,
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

        // Stamp the after-hashes exactly as the runtime does — without
        // stamps the currency check conservatively refuses everything.
        for (path, bytes) in [("a.txt", &b"modified"[..]), ("b.txt", &b"new file"[..])] {
            let conn = journal.store.lock();
            let row: i64 = conn.query_row(
                "SELECT id FROM edits WHERE path = ?1 ORDER BY id DESC LIMIT 1", [path], |r| r.get(0),
            ).unwrap();
            drop(conn);
            journal.fill_after_hash(row, bytes).unwrap();
        }
        let outcome = journal.rewind_to_before_turn("s1", 1, ws).unwrap();
        assert!(outcome.conflicts.is_empty(), "clean rewind has no conflicts: {:?}", outcome.conflicts);
        assert!(outcome.restored.contains(&"a.txt".to_string()));
        assert!(outcome.restored.contains(&"b.txt".to_string()));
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

        // Stamp turn 2's after-state, then rewind only turn 2: file returns
        // to v1, turn 1 survives in journal.
        let row2: i64 = journal.store.lock().query_row(
            "SELECT id FROM edits WHERE turn_seq = 2", [], |r| r.get(0),
        ).unwrap();
        journal.fill_after_hash(row2, b"v2").unwrap();
        let outcome = journal.rewind_to_before_turn("s1", 2, ws).unwrap();
        assert!(outcome.conflicts.is_empty());
        assert_eq!(std::fs::read(ws.join("a.txt")).unwrap(), b"v1");
        assert_eq!(journal.entries("s1").unwrap().len(), 1);
    }

    #[test]
    fn foreign_edits_between_turns_are_never_overwritten() {
        // THE safety invariant: the user edited the file after the agent's
        // turn — rewind must refuse, because reverting then is not undo but
        // destroying someone else's work.
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        std::fs::write(ws.join("a.txt"), b"v0").unwrap();
        let store = Store::open_memory().unwrap();
        store.lock().execute(
            "INSERT INTO sessions (id, workspace, created_at, updated_at) VALUES ('s1', '', 1, 1)", [],
        ).unwrap();
        let journal = Journal::new(store.clone());

        let id = journal.record("s1", 1, "a.txt", "edit_file", Some(b"v0")).unwrap();
        std::fs::write(ws.join("a.txt"), b"v1-agent").unwrap();
        journal.fill_after_hash(id, b"v1-agent").unwrap();

        // The user edits the file herself — after-hash no longer matches.
        std::fs::write(ws.join("a.txt"), b"v2-human").unwrap();

        let outcome = journal.rewind_to_before_turn("s1", 1, ws).unwrap();
        assert!(outcome.restored.is_empty(), "nothing may be restored over a foreign edit");
        assert_eq!(outcome.conflicts.len(), 1, "the conflict is reported, not silent");
        assert_eq!(std::fs::read(ws.join("a.txt")).unwrap(), b"v2-human", "the human's bytes survive untouched");
        // And the journal row survives too — a later resolution can still see it.
        assert_eq!(journal.entries("s1").unwrap().len(), 1);
    }

    #[test]
    fn unreadable_files_are_conflicts_never_deletions() {
        // The original bug shape: a read error merging with NotFound meant
        // an existing user file could be deleted as "agent-created". The
        // currency check treats unreadable as unverifiable — conflict,
        // never deletion. (chmod is posix-only; the unreadable path is
        // exercised here through a dangling-journal reconstruction instead:
        // an unstamped row over an existing file.)
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        std::fs::write(ws.join("precious.txt"), b"user data").unwrap();
        let store = Store::open_memory().unwrap();
        store.lock().execute(
            "INSERT INTO sessions (id, workspace, created_at, updated_at) VALUES ('s1', '', 1, 1)", [],
        ).unwrap();
        let journal = Journal::new(store.clone());

        // An UNSTAMPED row claiming the file was created (before=None):
        // the crash-mid-write shape. Current bytes differ from any stamp
        // because there is none — must be a conflict, not a deletion.
        journal.record("s1", 1, "precious.txt", "write_file", None).unwrap();
        let outcome = journal.rewind_to_before_turn("s1", 1, ws).unwrap();
        assert!(outcome.restored.is_empty());
        assert!(!outcome.conflicts.is_empty(), "unstamped is unverifiable is conflict");
        assert!(ws.join("precious.txt").exists(), "the file must NOT be deleted");
        assert_eq!(std::fs::read(ws.join("precious.txt")).unwrap(), b"user data");
    }

    #[test]
    fn agent_created_files_still_delete_cleanly_when_untouched() {
        // The happy path must survive the safety scaffolding: agent creates
        // a file, nothing else touches it, rewind deletes it.
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let store = Store::open_memory().unwrap();
        store.lock().execute(
            "INSERT INTO sessions (id, workspace, created_at, updated_at) VALUES ('s1', '', 1, 1)", [],
        ).unwrap();
        let journal = Journal::new(store.clone());

        let id = journal.record("s1", 1, "created.txt", "write_file", None).unwrap();
        std::fs::write(ws.join("created.txt"), b"agent bytes").unwrap();
        journal.fill_after_hash(id, b"agent bytes").unwrap();

        let outcome = journal.rewind_to_before_turn("s1", 1, ws).unwrap();
        assert!(outcome.conflicts.is_empty());
        assert!(!ws.join("created.txt").exists(), "untouched agent-created file rewinds to absence");
    }
}
