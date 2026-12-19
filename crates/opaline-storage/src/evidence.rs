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
    pub fn insert(
        &self,
        session_id: &str,
        turn_seq: i64,
        source: &str,
        content: &str,
    ) -> anyhow::Result<EvidenceRef> {
        let hash = hex_sha256(content);
        let conn = self.store.lock();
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
        Ok(EvidenceRef {
            id: conn.last_insert_rowid(),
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
}
