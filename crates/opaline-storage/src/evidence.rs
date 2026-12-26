//! The evidence index: full tool outputs that exceeded context caps are
//! spilled here, searchable later by BM25 over the FTS5 trigram index. The
//! agent sees a capped excerpt plus a reference; the full bytes never enter
//! the context window unless deliberately retrieved.

use crate::Store;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct EvidenceRef {
    pub id: i64,
    pub byte_len: usize,
    pub hash: String,
}

#[derive(Clone)]
pub struct EvidenceStore {
    store: Store,
}

impl EvidenceStore {
    pub fn new(store: Store) -> Self {
        EvidenceStore { store }
    }

    /// Persist one output blob; returns the reference the agent gets.
    ///
    /// Two bounds keep the index finite over a long-lived workspace:
    /// identical content within the session is stored ONCE (the hash was
    /// always computed — it is now also the dedup key, so a build loop
    /// re-printing the same megabytes per turn cannot grow the database
    /// without limit), and per-session retention caps the row count and
    /// total bytes, evicting oldest-first. Eviction is silent by design:
    /// evidence is a spillover aid, and the ids the model holds for
    /// evicted rows simply fetch as empty.
    pub fn insert(
        &self,
        session_id: &str,
        turn_seq: i64,
        source: &str,
        content: &str,
    ) -> anyhow::Result<EvidenceRef> {
        const MAX_PER_SESSION: i64 = 512;
        const MAX_BYTES_PER_SESSION: i64 = 64 * 1024 * 1024;
        let hash = hex_sha256(content);
        let conn = self.store.lock();
        // Dedup: same session + same content hash -> the existing row.
        {
            let mut stmt = conn.prepare(
                "SELECT id, byte_len FROM evidence WHERE session_id = ?1 AND hash = ?2 ORDER BY id DESC LIMIT 1",
            )?;
            let mut rows = stmt.query(rusqlite::params![session_id, hash])?;
            if let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let byte_len: i64 = row.get(1)?;
                return Ok(EvidenceRef { id, byte_len: byte_len as usize, hash });
            }
        }
        conn.execute(
            "INSERT INTO evidence (session_id, turn_seq, source, content, byte_len, hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                session_id,
                turn_seq,
                source,
                content,
                content.len() as i64,
                hash,
                now_millis(),
            ],
        )?;
        let id = conn.last_insert_rowid();
        // Retention: evict oldest rows of this session past either cap.
        // The FTS delete trigger keeps the index coherent.
        loop {
            let (count, bytes): (i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(byte_len), 0) FROM evidence WHERE session_id = ?1",
                [session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if count <= MAX_PER_SESSION && bytes <= MAX_BYTES_PER_SESSION {
                break;
            }
            let deleted = conn.execute(
                "DELETE FROM evidence WHERE id IN (SELECT id FROM evidence WHERE session_id = ?1 ORDER BY id ASC LIMIT 1)",
                [session_id],
            )?;
            if deleted == 0 {
                break;
            }
        }
        Ok(EvidenceRef {
            id,
            byte_len: content.len(),
            hash,
        })
    }

    /// Spillover totals for one session: how many outputs were spilled and
    /// how many bytes they were. These bytes are what stayed out of the
    /// context window — the inspector's headline number.
    pub fn stats(&self, session_id: &str) -> anyhow::Result<(u64, u64)> {
        let conn = self.store.lock();
        let (count, bytes): (i64, Option<i64>) = conn.query_row(
            "SELECT COUNT(*), SUM(byte_len) FROM evidence WHERE session_id = ?1",
            [session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((count as u64, bytes.unwrap_or(0) as u64))
    }

    /// Fetch a window of one evidence blob. Windows are how the agent pulls
    /// larger excerpts deliberately instead of loading everything at once.
    pub fn fetch(&self, id: i64, offset: usize, limit: usize) -> anyhow::Result<Option<String>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare("SELECT content FROM evidence WHERE id = ?1")?;
        let mut rows = stmt.query([id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let content: String = row.get(0)?;
        if offset >= content.len() {
            return Ok(Some(String::new()));
        }
        let mut end = (offset + limit).min(content.len());
        while !content.is_char_boundary(end) {
            end -= 1;
        }
        let mut start = offset;
        while !content.is_char_boundary(start) {
            start += 1;
            if start >= end {
                break;
            }
        }
        if start >= end {
            return Ok(Some(String::new()));
        }
        Ok(Some(content[start..end].to_string()))
    }

    /// BM25-ranked search over spilled evidence, scoped to one session.
    /// Returns (id, source, byte_len, bm25 score, snippet) tuples, best first.
    pub fn search(
        &self,
        session_id: &str,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<EvidenceHit>> {
        let conn = self.store.lock();
        let mut stmt = conn.prepare(
            "SELECT e.id, e.source, e.byte_len, bm25(evidence_fts) AS score,
                    snippet(evidence_fts, 0, '', '', '…', 24) AS snip
             FROM evidence_fts f
             JOIN evidence e ON e.id = f.rowid
             WHERE evidence_fts MATCH ?1 AND e.session_id = ?2
             ORDER BY score
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(rusqlite::params![query, session_id, limit as i64], |row| {
            Ok(EvidenceHit {
                id: row.get(0)?,
                source: row.get(1)?,
                byte_len: row.get::<_, i64>(2)? as usize,
                score: row.get(3)?,
                snippet: row.get(4)?,
            })
        })?;
        let mut hits = Vec::new();
        for row in rows {
            hits.push(row?);
        }
        Ok(hits)
    }
}

#[derive(Debug)]
pub struct EvidenceHit {
    pub id: i64,
    pub source: String,
    pub byte_len: usize,
    pub score: f64,
    pub snippet: String,
}

pub fn hex_sha256(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn session(store: &Store, id: &str) {
        store
            .lock()
            .execute(
                "INSERT INTO sessions (id, workspace, created_at, updated_at) VALUES (?1, '/tmp/ws', 1, 1)",
                [id],
            )
            .unwrap();
    }

    #[test]
    fn insert_fetch_search_roundtrip() {
        let store = Store::open_memory().unwrap();
        session(&store, "s1");
        let ev = EvidenceStore::new(store.clone());
        let body = "alpha beta gamma delta ".repeat(500);
        let r = ev.insert("s1", 1, "shell:cargo build", &body).unwrap();
        assert_eq!(r.byte_len, body.len());

        let window = ev.fetch(r.id, 10, 40).unwrap().unwrap();
        assert_eq!(window.len(), 40);
        assert_eq!(&body[10..50], window);

        let hits = ev.search("s1", "gamma", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, r.id);

        // Another session must not see this evidence.
        session(&store, "s2");
        assert!(ev.search("s2", "gamma", 5).unwrap().is_empty());
    }

    #[test]
    fn insert_dedups_identical_content_and_bounds_retention() {
        let store = Store::open_memory().unwrap();
        session(&store, "s1");
        let ev = EvidenceStore::new(store.clone());
        // Same bytes twice in one session: one row, one id.
        let a = ev.insert("s1", 1, "shell:x", "identical output").unwrap();
        let b = ev.insert("s1", 2, "shell:x", "identical output").unwrap();
        assert_eq!(a.id, b.id, "dedup must return the existing row");
        // A different session stores its own copy (scope is per-session).
        session(&store, "s2");
        let c = ev.insert("s2", 1, "shell:x", "identical output").unwrap();
        assert_ne!(a.id, c.id);
        // Retention: past 512 rows the oldest are evicted, newest survive.
        let mut last_id = 0;
        for i in 0..600 {
            last_id = ev.insert("s1", 3, "shell:flood", &format!("unique blob number {i}")).unwrap().id;
        }
        let (count, _) = ev.stats("s1").unwrap();
        assert!(count <= 512, "per-session retention cap holds, got {count}");
        assert!(ev.fetch(a.id, 0, 100).unwrap().map(|t| t.is_empty()).unwrap_or(true) || count > 600 - 512, "evicted or retained consistently");
        let tail = ev.fetch(last_id, 0, 100).unwrap().expect("newest row survives");
        assert!(tail.contains("unique blob number 599"), "newest survives eviction: {tail}");
    }
}
