//! The vault itself (§3.5): a directory of markdown notes plus the
//! SQLite index. The index is a rebuildable cache — markdown is truth,
//! so every write goes to a file FIRST and the index follows; a corrupt
//! or stale index is one scan away from correct, never a data-loss event.

use crate::note::Note;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct Vault {
    root: PathBuf,
    canonical_root: PathBuf,
    conn: Arc<Mutex<Connection>>,
}

/// One search result: the note's vault-relative path, its type for
/// glanceable filtering, a BM25 score, and the snippet FTS5 extracts.
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: String,
    pub note_type: String,
    pub title: String,
    pub score: f64,
    pub snippet: String,
    /// Non-empty when a successor note replaced this one (O7-02) — such
    /// hits are excluded from default search entirely, and surface only
    /// under the explicit `with:superseded` token, marked, because a
    /// stale lesson applied unknowingly is worse than no lesson.
    pub superseded_by: String,
    /// True when the hit comes from the fuzzy fallback path (O7-02) —
    /// OR-ed terms and substring matching, not the ranked retrieval.
    /// Surfaced honestly because fallback precision is categorically
    /// weaker and the reader deserves to know.
    pub fuzzy: bool,
}

const INDEX_FILE: &str = ".vault-index.db";

impl Vault {
    /// Open or create a vault at `root`. Missing directories are created —
    /// a vault is just a folder, and making the user mkdir first is
    /// ceremony without content.
    pub fn open(root: &Path) -> anyhow::Result<Vault> {
        std::fs::create_dir_all(root)?;
        let conn = Connection::open(root.join(INDEX_FILE))?;
        migrate(&conn)?;
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let vault = Vault {
            root: root.to_path_buf(),
            canonical_root,
            conn: Arc::new(Mutex::new(conn)),
        };
        vault.rescan()?;
        Ok(vault)
    }

    /// An in-memory vault for tests — same semantics, no files. The scan
    /// finds nothing; writes still need real files, so this is for index
    // unit tests only.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn open_memory_at(root: &Path) -> anyhow::Result<Vault> {
        let conn = Connection::open_in_memory()?;
        migrate(&conn)?;
        // create_dir_all first: canonicalize of a not-yet-existing root
        // falls back to the lexical path, which still bounds the symlink
        // check correctly because the root itself can never be a symlink
        // escape — only vault-INTERNAL links can.
        std::fs::create_dir_all(root).ok();
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        Ok(Vault {
            root: root.to_path_buf(),
            canonical_root,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Write a note: markdown file first, index second — the ordering is
    /// the durability contract. `path` is vault-relative without the .md
    /// extension; nested paths create their folders.
    pub fn write(&self, path: &str, note: &Note) -> anyhow::Result<()> {
        let rel = format!("{}.md", validate_note_path(path)?);
        let file = self.root.join(&rel);
        ensure_within_root(&self.canonical_root, &file)?;
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&file, note.render()?)?;
        self.index_note(&rel, note)?;
        Ok(())
    }


    /// Vault-relative `.md` path for any caller-facing note path — the
    /// extension tolerance lives here exactly once, validation ahead of
    /// EVERYTHING, because read/exists/remove used to join raw input
    /// straight onto the root (O7-01: `../../secret.md` read and deleted
    /// outside the vault).
    fn resolved_file(&self, path: &str) -> anyhow::Result<(String, std::path::PathBuf)> {
        let validated = validate_note_path(path)?;
        let rel = if validated.ends_with(".md") { validated } else { format!("{validated}.md") };
        let file = self.root.join(&rel);
        ensure_within_root(&self.canonical_root, &file)?;
        Ok((rel, file))
    }

    /// Read a note by vault-relative path (with or without extension).
    pub fn read(&self, path: &str) -> anyhow::Result<Note> {
        let (rel, file) = self.resolved_file(path)?;
        let text = std::fs::read_to_string(&file)
            .map_err(|e| anyhow::anyhow!("note {rel}: {e}"))?;
        Note::parse(&text)
    }

    pub fn exists(&self, path: &str) -> bool {
        // A hostile path is not "false" — it is nothing at all. The bool
        // signature cannot carry the error, so invalid input collapses
        // to false here while every fallible sibling rejects it loudly.
        self.resolved_file(path).map(|(_, file)| file.exists()).unwrap_or(false)
    }

    /// Delete a note — file first, index second, same contract as write.
    pub fn remove(&self, path: &str) -> anyhow::Result<()> {
        let (rel, file) = self.resolved_file(path)?;
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        conn.execute("DELETE FROM notes WHERE path = ?1", [rel.as_str()])?;
        conn.execute("DELETE FROM links WHERE source = ?1", [rel.as_str()])?;
        Ok(())
    }

    /// Hybrid retrieval: BM25 over the trigram FTS index fused with
    /// cosine over the embeddings by reciprocal rank fusion — the
    /// parameter-free merge that keeps exact-term precision AND gains
    /// conceptual recall. Either half may be absent: no vectors yet
    /// (warmup pending, offline machine) degrades to pure FTS, and a
    /// query matching nothing literal still surfaces conceptually-near
    /// notes — which is the entire point of the semantic half.
    pub fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        let mut type_filter = String::new();
        let mut tag_filter = String::new();
        let mut path_filter = String::new();
        let mut fts_terms = Vec::new();
        let mut free_text = Vec::new();
        let mut include_superseded = false;
        for token in query.split_whitespace() {
            if token == "with:superseded" {
                include_superseded = true;
            } else if let Some(v) = token.strip_prefix("type:") {
                type_filter = v.to_string();
            } else if let Some(v) = token.strip_prefix("tag:") {
                tag_filter = v.to_string();
            } else if let Some(v) = token.strip_prefix("path:") {
                path_filter = v.to_string();
            } else if !token.is_empty() {
                free_text.push(token.to_string());
                // FTS5 quoting: double quotes inside are escaped by doubling.
                fts_terms.push(format!("\"{}\"", token.replace('"', "\"\"")));
            }
        }
        // Superseded notes drop out of default retrieval (O7-02): the
        // chain exists so readers never trust stale knowledge, and a
        // search that keeps surfacing it anyway is the chain betrayed.
        let superseded_sql = |alias: &str| {
            if include_superseded {
                String::new()
            } else if alias.is_empty() {
                " AND superseded_by = ''".to_string()
            } else {
                format!(" AND {alias}.superseded_by = ''")
            }
        };
        let fts_query = fts_terms.join(" ");
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        // Pure filters with no FTS text: a type/tag listing, not a search.
        if fts_query.is_empty() {
            let mut sql = String::from("SELECT path, note_type, title, 0.0, '', superseded_by FROM notes WHERE 1=1");
            if !type_filter.is_empty() {
                sql.push_str(&format!(" AND note_type = '{}'", type_filter.replace('\'', "''")));
            }
            if !tag_filter.is_empty() {
                sql.push_str(&format!(" AND tags LIKE '%\"{}\"%'", tag_filter.replace('\'', "''")));
            }
            if !path_filter.is_empty() {
                sql.push_str(&format!(" AND path LIKE '{}%'", path_filter.replace('\'', "''")));
            }
            sql.push_str(&superseded_sql(""));
            sql.push_str(&format!(" ORDER BY updated DESC LIMIT {limit}"));
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |row| {
                Ok(SearchHit {
                    path: row.get(0)?,
                    note_type: row.get(1)?,
                    title: row.get(2)?,
                    score: row.get(3)?,
                    snippet: row.get(4)?,
                    superseded_by: row.get(5)?,
                    fuzzy: false,
                })
            })?;
            return Ok(rows.flatten().collect());
        }

        let filter_sql = |alias: &str| {
            let mut s = String::new();
            if !type_filter.is_empty() {
                s.push_str(&format!(" AND {alias}.note_type = '{}'", type_filter.replace('\'', "''")));
            }
            if !tag_filter.is_empty() {
                s.push_str(&format!(" AND {alias}.tags LIKE '%\"{}\"%'", tag_filter.replace('\'', "''")));
            }
            if !path_filter.is_empty() {
                s.push_str(&format!(" AND {alias}.path LIKE '{}%'", path_filter.replace('\'', "''")));
            }
            s
        };

        // Half one: BM25 over trigram FTS — exact-term precision.
        let deep = limit * 3;
        let mut sql = String::from(
            "SELECT n.path, n.note_type, n.title, bm25(notes_fts) AS score,
                    snippet(notes_fts, 1, '', '', '…', 24) AS snip, n.superseded_by
             FROM notes_fts f JOIN notes n ON n.rowid = f.rowid
             WHERE notes_fts MATCH ?1",
        );
        // Filter literals are single-quoted with internal quotes doubled;
        // they never interpolate into the FTS MATCH itself, which is the
        // injection-sensitive part and stays parameterized.
        sql.push_str(&filter_sql("n"));
        sql.push_str(&superseded_sql("n"));
        sql.push_str(&format!(" ORDER BY score LIMIT {deep}"));
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([&fts_query], |row| {
            Ok(SearchHit {
                path: row.get(0)?,
                note_type: row.get(1)?,
                title: row.get(2)?,
                score: row.get(3)?,
                snippet: row.get(4)?,
                superseded_by: row.get(5)?,
                fuzzy: false,
            })
        })?;
        let fts_hits: Vec<SearchHit> = rows.flatten().collect();

        // Half two: cosine over stored vectors — conceptual recall.
        // Absent model means absent half, never an error.
        let vec_hits: Vec<SearchHit> = match crate::embeddings::embed_query(&free_text.join(" ")) {
            Some(qv) => {
                let mut vsql = String::from(
                    "SELECT n.path, n.note_type, n.title, e.vector, substr(n.body, 1, 160), n.superseded_by
                     FROM note_embeddings e JOIN notes n ON n.path = e.path WHERE 1=1",
                );
                vsql.push_str(&filter_sql("n"));
                vsql.push_str(&superseded_sql("n"));
                let mut vstmt = conn.prepare(&vsql)?;
                let rows = vstmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })?;
                // Max-pool over chunks (O7-02): a note may carry several
                // rows — one per chunk — and its score is the best
                // chunk's similarity. Argmax-pooling is what "a lesson
                // anywhere in the note is findable" means mechanically.
                let mut best_by_path: std::collections::HashMap<String, (f32, String, String, String, String)> = std::collections::HashMap::new();
                for (path, note_type, title, blob, preview, superseded_by) in rows.flatten() {
                    let sim = crate::embeddings::cosine(&qv, &crate::embeddings::blob_to_vector(&blob));
                    best_by_path
                        .entry(path.clone())
                        .and_modify(|(best, _, _, _, _)| {
                            if sim > *best {
                                *best = sim;
                            }
                        })
                        .or_insert((sim, note_type, title, preview, superseded_by));
                }
                let mut scored: Vec<(f32, SearchHit)> = best_by_path
                    .into_iter()
                    .map(|(path, (sim, note_type, title, preview, superseded_by))| {
                        (
                            sim,
                            SearchHit {
                                path,
                                note_type,
                                title,
                                score: f64::from(sim),
                                snippet: preview,
                                superseded_by,
                                fuzzy: false,
                            },
                        )
                    })
                    .collect();
                scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                scored.truncate(deep);
                scored.into_iter().map(|(_, h)| h).collect()
            }
            None => Vec::new(),
        };

        // Reciprocal rank fusion: 1/(k+rank) summed across the lists a
        // note appears in. k=60 is the literature standard; the fusion
        // needs no weight tuning, which is exactly why it is here.
        const RRF_K: f64 = 60.0;
        let mut fused: std::collections::HashMap<String, (f64, SearchHit)> = std::collections::HashMap::new();
        for (rank, hit) in fts_hits.iter().enumerate() {
            let entry = fused.entry(hit.path.clone()).or_insert((0.0, hit.clone()));
            entry.0 += 1.0 / (RRF_K + rank as f64 + 1.0);
        }
        for (rank, hit) in vec_hits.iter().enumerate() {
            let entry = fused.entry(hit.path.clone()).or_insert((0.0, hit.clone()));
            entry.0 += 1.0 / (RRF_K + rank as f64 + 1.0);
            // The semantic hit's preview snippet is better than nothing
            // when the FTS half never matched.
            if entry.1.snippet.is_empty() {
                entry.1.snippet = hit.snippet.clone();
            }
        }
        let mut merged: Vec<(f64, SearchHit)> = fused.into_values().collect();
        merged.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        merged.truncate(limit);
        let ranked: Vec<SearchHit> = merged
            .into_iter()
            .map(|(score, mut hit)| {
                hit.score = score;
                hit
            })
            .collect();
        // The lock must go BEFORE the fallback: fuzzy_fallback opens its
        // own critical section, and std's mutex is not reentrant — a
        // zero-result search would otherwise deadlock instead of rescue.
        // The prepared statement borrows the guard; drop it first.
        drop(stmt);
        drop(conn);
        if ranked.is_empty() && !free_text.is_empty() {
            return self.fuzzy_fallback(&free_text, &type_filter, &tag_filter, &path_filter, include_superseded, limit);
        }
        Ok(ranked)
    }

    /// Zero-result rescue (O7-02): trigram FTS ANDs its terms and cannot
    /// see words shorter than three characters at all — one missing or
    /// short term used to sink the whole search into a silent empty.
    /// The fallback ORs the FTS terms (a note matching ANY term beats
    /// nothing) and substring-matches short terms over title and body
    /// with LIKE. Every hit is marked fuzzy: the precision contract is
    /// categorically weaker and the reader must know.
    fn fuzzy_fallback(
        &self,
        free_text: &[String],
        type_filter: &str,
        tag_filter: &str,
        path_filter: &str,
        include_superseded: bool,
        limit: usize,
    ) -> anyhow::Result<Vec<SearchHit>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut sql = String::from(
            "SELECT path, note_type, title, 0.0, substr(body, 1, 160), superseded_by FROM notes WHERE 1=1",
        );
        if !type_filter.is_empty() {
            sql.push_str(&format!(" AND note_type = '{}'", type_filter.replace('\'', "''")));
        }
        if !tag_filter.is_empty() {
            sql.push_str(&format!(" AND tags LIKE '%\"{}\"%'", tag_filter.replace('\'', "''")));
        }
        if !path_filter.is_empty() {
            sql.push_str(&format!(" AND path LIKE '{}%'", path_filter.replace('\'', "''")));
        }
        if !include_superseded {
            sql.push_str(" AND superseded_by = ''");
        }
        // Row-level prefilter: any term appearing in title or body. Short
        // terms go straight to LIKE (the trigram index cannot see them);
        // long terms ride LIKE too here — this is the fallback, scanning
        // hundreds of notes costs microseconds and exactness of the
        // substring test matters more than index use.
        let mut term_clauses = Vec::new();
        for term in free_text {
            let escaped = term.replace('\'', "''").replace('%', "").replace('_', "");
            if escaped.is_empty() {
                continue;
            }
            term_clauses.push(format!("(title LIKE '%{escaped}%' OR body LIKE '%{escaped}%')"));
        }
        if term_clauses.is_empty() {
            return Ok(Vec::new());
        }
        sql.push_str(&format!(" AND ({})", term_clauses.join(" OR ")));
        sql.push_str(" ORDER BY updated DESC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        // Rank by how many DISTINCT terms each note matches — the
        // rescuable signal the AND-semantics threw away.
        let mut scored: Vec<(usize, SearchHit)> = rows
            .flatten()
            .map(|(path, note_type, title, preview, superseded_by)| {
                let hay = {
                    // The body column stores only the 8000-char preview —
                    // enough for a fallback scan, and honest because the
                    // scan runs on exactly what the index knows.
                    format!("{} {}", title.to_lowercase(), preview.to_lowercase())
                };
                let matched = free_text
                    .iter()
                    .filter(|t| hay.contains(&t.to_lowercase()))
                    .count();
                (
                    matched,
                    SearchHit {
                        path,
                        note_type,
                        title,
                        score: matched as f64,
                        snippet: preview,
                        superseded_by,
                        fuzzy: true,
                    },
                )
            })
            .filter(|(matched, _)| *matched > 0)
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        scored.truncate(limit);
        Ok(scored.into_iter().map(|(_, h)| h).collect())
    }

    /// Notes linking TO the target — the backlinks half of the Obsidian
    /// graph (§3.1). Target is the wiki-link spelling (no extension).
    pub fn backlinks(&self, target: &str) -> anyhow::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare("SELECT DISTINCT source FROM links WHERE target = ?1 ORDER BY source")?;
        let rows = stmt.query_map([target], |row| row.get::<_, String>(0))?;
        Ok(rows.flatten().collect())
    }

    /// Notes this one links to — outgoing references.
    pub fn outgoing(&self, path: &str) -> anyhow::Result<Vec<String>> {
        let validated = validate_note_path(path)?;
        let rel = if validated.ends_with(".md") { validated } else { format!("{validated}.md") };
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare("SELECT target FROM links WHERE source = ?1 ORDER BY target")?;
        let rows = stmt.query_map([rel.as_str()], |row| row.get::<_, String>(0))?;
        Ok(rows.flatten().collect())
    }

    /// Every note in the vault, freshest first — the tree view's data.
    pub fn list(&self) -> anyhow::Result<Vec<SearchHit>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare(
            "SELECT path, note_type, title, 0.0, '', superseded_by FROM notes ORDER BY updated DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(SearchHit {
                path: row.get(0)?,
                note_type: row.get(1)?,
                title: row.get(2)?,
                score: row.get(3)?,
                snippet: row.get(4)?,
                superseded_by: row.get(5)?,
                fuzzy: false,
            })
        })?;
        Ok(rows.flatten().collect())
    }

    /// The supersession chain maintenance (§3.3): writing a successor
    /// marks the predecessor, so readers never trust stale knowledge
    /// without seeing the chain. Both directions are written down —
    /// forward on the new note, backward on the old one.
    pub fn supersede(&self, old_path: &str, new_path: &str) -> anyhow::Result<()> {
        // The successor must exist before the predecessor can point at
        // it (O7-02): superseded notes drop out of default search, so a
        // dangling marker is not a broken link — it is knowledge made
        // invisible with nothing replacing it.
        if !self.exists(new_path) {
            anyhow::bail!("supersede target {new_path} does not exist — write the successor first");
        }
        let mut old = self.read(old_path)?;
        let new_rel = if new_path.ends_with(".md") { new_path[..new_path.len() - 3].to_string() } else { new_path.to_string() };
        old.frontmatter.superseded_by = new_rel;
        // Rewrite the old note's file directly — NOT through write(),
        // because write() takes the note object we already mutated; this
        // is the same thing, said plainly.
        self.write(old_path, &old)?;
        Ok(())
    }

    /// Rebuild the cache from the markdown truth. Cheap because mtimes
    /// short-circuit unchanged files; correct because anything changed
    /// reindexes completely.
    pub fn rescan(&self) -> anyhow::Result<()> {
        let mut files = Vec::new();
        collect_markdown(&self.root, &self.root, &mut files);
        for rel in files {
            let file = self.root.join(&rel);
            let mtime = file
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let indexed: Option<i64> = {
                let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                conn.query_row("SELECT mtime FROM notes WHERE path = ?1", [rel.as_str()], |r| r.get(0))
                    .ok()
            };
            if indexed == Some(mtime) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&file) {
                if let Ok(note) = Note::parse(&text) {
                    self.index_note_with_mtime(&rel, &note, mtime)?;
                }
            }
        }
        // Vanished files leave the index — the cache must not remember
        // what the truth forgot.
        let indexed_paths: Vec<String> = {
            let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut stmt = conn.prepare("SELECT path FROM notes")?;
            stmt.query_map([], |r| r.get::<_, String>(0))?.flatten().collect()
        };
        for path in indexed_paths {
            if !self.root.join(&path).exists() {
                let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                conn.execute("DELETE FROM notes WHERE path = ?1", [path.as_str()])?;
                conn.execute("DELETE FROM links WHERE source = ?1", [path.as_str()])?;
                conn.execute("DELETE FROM note_embeddings WHERE path = ?1", [path.as_str()])?;
            }
        }
        Ok(())
    }

    /// The embedding catch-up pass: compute vectors for notes whose
    /// content changed since their stored vector (or never had one).
    /// Batched because the caller is a background warmup, not a user-
    /// facing action — writes never embed inline, so this pass is the
    /// ONLY way vectors appear, and it must be cheap enough to run
    /// until clean. Returns how many vectors were (re)computed; zero
    /// means the index is semantically current. Model-unavailable is
    /// not an error — it is the FTS-only degradation doing its job.
    pub fn embed_pending(&self, batch_limit: usize) -> anyhow::Result<usize> {
        if !crate::embeddings::is_ready() {
            return Ok(0);
        }
        // Notes needing (re)embedding: hash mismatch or no vector row.
        let pending: Vec<(String, String, i64)> = {
            let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut stmt = conn.prepare(
                "SELECT n.path, n.title, n.body,
                        (SELECT e.content_hash FROM note_embeddings e WHERE e.path = n.path)
                 FROM notes n ORDER BY n.updated DESC LIMIT 200",
            )?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)? + "\n" + &row.get::<_, String>(2)?,
                        row.get::<_, Option<i64>>(3)?.unwrap_or(-1),
                    ))
                })?
                .flatten()
                .collect();
            rows
        };
        let needs: Vec<(String, String)> = pending
            .into_iter()
            .filter(|(_, text, stored)| {
                *stored != crate::embeddings::content_hash(text) as i64
            })
            .take(batch_limit)
            .map(|(path, text, _)| (path, text))
            .collect();
        if needs.is_empty() {
            return Ok(0);
        }
        // Chunking (O7-02): one vector per note used to mean the first
        // 1500 chars — a lesson crystallized at the END of a long note
        // was semantically invisible while its hash claimed currency.
        // Paragraph-boundary chunks of ~2000 chars with overlap; short
        // notes stay single-chunk, unchanged.
        let mut jobs: Vec<(String, usize, String, u64)> = Vec::new(); // (path, chunk_idx, chunk_text, whole_hash)
        for (path, text) in &needs {
            let whole_hash = crate::embeddings::content_hash(text) as i64 as u64;
            for (idx, chunk) in chunk_note_text(text).into_iter().enumerate() {
                jobs.push((path.clone(), idx, chunk, whole_hash));
            }
        }
        let texts: Vec<String> = jobs.iter().map(|(_, _, c, _)| c.clone()).collect();
        let Some(vectors) = crate::embeddings::embed_passages(&texts) else {
            return Ok(0);
        };
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Stale chunks beyond the new count must die: a note that got
        // SHORTER would otherwise keep vectors of content it no longer
        // has. Delete-then-insert per note inside one pass.
        let mut done: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for ((path, idx, _chunk, whole_hash), vector) in jobs.iter().zip(vectors.iter()) {
            if done.insert(path.as_str()) {
                conn.execute("DELETE FROM note_embeddings WHERE path = ?1", [path.as_str()])?;
            }
            conn.execute(
                "INSERT INTO note_embeddings (path, chunk_idx, content_hash, vector) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    path,
                    *idx as i64,
                    *whole_hash as i64,
                    crate::embeddings::vector_to_blob(vector),
                ],
            )?;
        }
                Ok(vectors.len())
    }

    fn index_note(&self, rel: &str, note: &Note) -> anyhow::Result<()> {
        // The index must stamp the file's REAL mtime, not now(): the rescan
        // short-circuit compares indexed mtime against filesystem mtime, and
        // a now-stamp is neither equal for unchanged files (rescan reindexes
        // everything, always) nor reliably different for fast rewrites (an
        // external edit landing in the same millisecond as the index stamp
        // compares EQUAL and the change goes invisible — the CI flake).
        let mtime = self
            .root
            .join(rel)
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        self.index_note_with_mtime(rel, note, mtime)
    }

    fn index_note_with_mtime(&self, rel: &str, note: &Note, mtime: i64) -> anyhow::Result<()> {
        let stem = rel.strip_suffix(".md").unwrap_or(rel);
        let title = stem.rsplit('/').next().unwrap_or(stem).to_string();
        // Links and inline tags are RE-DERIVED from the body here, never
        // trusted from the parse-time cache: a note mutated since its
        // parse (memory_link appends exactly that way) would otherwise
        // index the stale set. The body is the truth — this is what that
        // means mechanically.
        let fresh_links = crate::note::extract_wiki_links(&note.body, false);
        let fresh_inline_tags = crate::note::extract_inline_tags(&note.body);
        let mut all_tags = note.frontmatter.tags.clone();
        for t in &fresh_inline_tags {
            if !all_tags.contains(t) {
                all_tags.push(t.clone());
            }
        }
        let tags_json = serde_json::to_string(&all_tags)?;
        let body_preview: String = note.body.chars().take(8000).collect();
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        conn.execute(
            "INSERT INTO notes (path, note_type, title, tags, body, updated, mtime, superseded_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET
               note_type=excluded.note_type, title=excluded.title, tags=excluded.tags,
               body=excluded.body, updated=excluded.updated, mtime=excluded.mtime,
               superseded_by=excluded.superseded_by",
            rusqlite::params![
                rel,
                note.frontmatter.note_type,
                title,
                tags_json,
                body_preview,
                note.frontmatter.updated,
                mtime,
                note.frontmatter.superseded_by,
            ],
        )?;
        conn.execute("DELETE FROM links WHERE source = ?1", [rel])?;
        for target in &fresh_links {
            conn.execute(
                "INSERT INTO links (source, target) VALUES (?1, ?2)",
                rusqlite::params![rel, target],
            )?;
        }
        Ok(())
    }
}

/// Split note text into embedding chunks (O7-02): paragraph boundaries
/// preferred, ~2000 chars target with a 200-char overlap so a lesson
/// straddling a split survives in at least one chunk whole. Short notes
/// yield exactly one chunk — the single-vector shape they always had.
pub fn chunk_note_text(text: &str) -> Vec<String> {
    const TARGET: usize = 2000;
    const OVERLAP: usize = 200;
    if text.chars().count() <= TARGET {
        return vec![text.to_string()];
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for para in text.split("\n\n") {
        let piece = if current.is_empty() { para.to_string() } else { format!("\n\n{para}") };
        if current.chars().count() + piece.chars().count() > TARGET && !current.is_empty() {
            chunks.push(current.clone());
            // Overlap tail: the seam's context rides into the next chunk.
            let tail: String = current.chars().rev().take(OVERLAP).collect::<String>().chars().rev().collect();
            current = format!("{tail}\n\n{para}");
        } else {
            current.push_str(&piece);
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current);
    }
    if chunks.is_empty() {
        chunks.push(text.to_string());
    }
    chunks
}

/// The single strict validator every public path operation funnels
/// through (O7-01). The vault root is the whole world: absolute paths
/// of EVERY dialect are rejected lexically — Unix leading `/`, Windows
/// drive letters (`C:` in either case), UNC prefixes — on every OS,
/// because a vault written on one OS is read on another and validation
/// must not depend on the dialect of the machine doing the reading.
/// `..` segments are rejected outright — no legitimate note path needs
/// them; empty segments are malformed, never silently healed; `.` is
/// dropped as harmless noise. Backslash is a separator here on every
/// OS: same vault, same rules.
fn validate_note_path(path: &str) -> anyhow::Result<String> {
    let raw = path.trim();
    if raw.is_empty() {
        anyhow::bail!("note path is empty");
    }
    // Absolute-path rejection comes FIRST and lexically — before any
    // normalization can launder a hostile shape into a benign-looking
    // relative one. The leading-slash test covers `//` UNC-style too.
    if raw.starts_with('/') || raw.starts_with('\\') {
        anyhow::bail!("note path must be vault-relative, not absolute");
    }
    {
        let bytes = raw.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            anyhow::bail!("note path must be vault-relative, not a drive path");
        }
    }
    let mut segments: Vec<&str> = Vec::new();
    for part in raw.split(['/', '\\']) {
        match part {
            ".." => anyhow::bail!("note path may not escape the vault"),
            "" => anyhow::bail!("note path contains an empty segment"),
            "." => {}
            _ => segments.push(part),
        }
    }
    if segments.is_empty() {
        anyhow::bail!("note path is empty");
    }
    Ok(segments.join("/"))
}

/// The symlink half of the boundary: lexical validation cannot see a
/// vault-internal symlink whose TARGET lives outside. Canonicalize the
/// deepest existing ancestor of the would-be file and require it inside
/// the canonical root. Best-effort by necessity — a file deep under
/// not-yet-existing directories carries no symlink — but the check
/// bites exactly where symlinks can already exist.
fn ensure_within_root(canonical_root: &Path, file: &Path) -> anyhow::Result<()> {
    let mut probe = file;
    loop {
        if probe.exists() {
            let canonical = probe.canonicalize()?;
            if !canonical.starts_with(canonical_root) {
                anyhow::bail!("note path escapes the vault through a symlink");
            }
            return Ok(());
        }
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent,
            _ => return Ok(()),
        }
    }
}

fn collect_markdown(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue; // .vault-index.db and friends are not notes
        }
        if path.is_dir() {
            collect_markdown(root, &path, out);
        } else if name.ends_with(".md") {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

fn migrate(conn: &Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS notes (
            path TEXT PRIMARY KEY,
            note_type TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL DEFAULT '',
            tags TEXT NOT NULL DEFAULT '[]',
            body TEXT NOT NULL DEFAULT '',
            updated TEXT NOT NULL DEFAULT '',
            mtime INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS links (
            source TEXT NOT NULL,
            target TEXT NOT NULL,
            PRIMARY KEY (source, target)
        );
        CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
            title, body, content='notes', content_rowid='rowid',
            tokenize='trigram'
        );
        CREATE TRIGGER IF NOT EXISTS notes_ai AFTER INSERT ON notes BEGIN
            INSERT INTO notes_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
        END;
        CREATE TRIGGER IF NOT EXISTS notes_ad AFTER DELETE ON notes BEGIN
            INSERT INTO notes_fts(notes_fts, rowid, title, body) VALUES('delete', old.rowid, old.title, old.body);
        END;
        CREATE TRIGGER IF NOT EXISTS notes_au AFTER UPDATE ON notes BEGIN
            INSERT INTO notes_fts(notes_fts, rowid, title, body) VALUES('delete', old.rowid, old.title, old.body);
            INSERT INTO notes_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
        END;
        -- Semantic half of retrieval: one vector per note, keyed to the
        -- content hash so staleness is detectable without re-reading
        -- files. A cache like everything in this file — markdown is
        -- truth, the vectors are recomputed from it whenever missing.
        CREATE TABLE IF NOT EXISTS note_embeddings (
            path TEXT NOT NULL,
            chunk_idx INTEGER NOT NULL,
            content_hash INTEGER NOT NULL,
            vector BLOB NOT NULL,
            PRIMARY KEY (path, chunk_idx)
        );",
    )?;
    // O7-02 chunking migration: a single-vector-per-note table cannot
    // hold chunks. Detect the legacy shape by its missing chunk_idx
    // column and rebuild — the cache recomputes in the background, the
    // markdown truth never needed migrating.
    let has_chunk_idx: bool = conn
        .prepare("SELECT 1 FROM pragma_table_info('note_embeddings') WHERE name = 'chunk_idx'")?
        .exists([])?;
    if !has_chunk_idx {
        conn.execute_batch(
            "DROP TABLE note_embeddings;
             CREATE TABLE note_embeddings (
                path TEXT NOT NULL,
                chunk_idx INTEGER NOT NULL,
                content_hash INTEGER NOT NULL,
                vector BLOB NOT NULL,
                PRIMARY KEY (path, chunk_idx)
             );",
        )?;
    }
    // Column migrations for databases created before the column existed
    // — CREATE TABLE IF NOT EXISTS never alters. Cheap pragma probe,
    // idempotent by construction.
    let has_superseded: bool = conn
        .prepare("SELECT 1 FROM pragma_table_info('notes') WHERE name = 'superseded_by'")?
        .exists([])?;
    if !has_superseded {
        conn.execute_batch("ALTER TABLE notes ADD COLUMN superseded_by TEXT NOT NULL DEFAULT ''")?;
    }
    Ok(())
}
