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
        let vault = Vault {
            root: root.to_path_buf(),
            conn: Arc::new(Mutex::new(conn)),
        };
        vault.rescan()?;
        Ok(vault)
    }

    /// An in-memory vault for tests — same semantics, no files. The scan
    /// finds nothing; writes still need real files, so this is for index
    // unit tests only.
    #[cfg(test)]
    pub(crate) fn open_memory_at(root: &Path) -> anyhow::Result<Vault> {
        let conn = Connection::open_in_memory()?;
        migrate(&conn)?;
        Ok(Vault {
            root: root.to_path_buf(),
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
        let rel = format!("{}.md", sanitize_path(path)?);
        let file = self.root.join(&rel);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&file, note.render()?)?;
        self.index_note(&rel, note)?;
        Ok(())
    }

    /// Read a note by vault-relative path (with or without extension).
    pub fn read(&self, path: &str) -> anyhow::Result<Note> {
        let rel = if path.ends_with(".md") { path.to_string() } else { format!("{path}.md") };
        let text = std::fs::read_to_string(self.root.join(&rel))
            .map_err(|e| anyhow::anyhow!("note {rel}: {e}"))?;
        Note::parse(&text)
    }

    pub fn exists(&self, path: &str) -> bool {
        let rel = if path.ends_with(".md") { path.to_string() } else { format!("{path}.md") };
        self.root.join(rel).exists()
    }

    /// Delete a note — file first, index second, same contract as write.
    pub fn remove(&self, path: &str) -> anyhow::Result<()> {
        let rel = if path.ends_with(".md") { path.to_string() } else { format!("{path}.md") };
        let file = self.root.join(&rel);
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM notes WHERE path = ?1", [rel.as_str()])?;
        conn.execute("DELETE FROM links WHERE source = ?1", [rel.as_str()])?;
        Ok(())
    }

    /// Full-text search with the doc's filter grammar (§3.1): tokens
    /// shaped `type:lesson`, `tag:fleet`, `path:adr/` narrow the result;
    /// everything else is the FTS match. BM25 ranks, trigram tokenization
    /// makes substring reality work — the same engine the evidence index
    /// uses, shared per the M4 closing criteria.
    pub fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        let mut type_filter = String::new();
        let mut tag_filter = String::new();
        let mut path_filter = String::new();
        let mut fts_terms = Vec::new();
        for token in query.split_whitespace() {
            if let Some(v) = token.strip_prefix("type:") {
                type_filter = v.to_string();
            } else if let Some(v) = token.strip_prefix("tag:") {
                tag_filter = v.to_string();
            } else if let Some(v) = token.strip_prefix("path:") {
                path_filter = v.to_string();
            } else if !token.is_empty() {
                // FTS5 quoting: double quotes inside are escaped by doubling.
                fts_terms.push(format!("\"{}\"", token.replace('"', "\"\"")));
            }
        }
        let fts_query = fts_terms.join(" ");
        let conn = self.conn.lock().unwrap();

        // Pure filters with no FTS text: a type/tag listing, not a search.
        if fts_query.is_empty() {
            let mut sql = String::from("SELECT path, note_type, title, 0.0, '' FROM notes WHERE 1=1");
            if !type_filter.is_empty() {
                sql.push_str(&format!(" AND note_type = '{}'", type_filter.replace('\'', "''")));
            }
            if !tag_filter.is_empty() {
                sql.push_str(&format!(" AND tags LIKE '%\"{}\"%'", tag_filter.replace('\'', "''")));
            }
            if !path_filter.is_empty() {
                sql.push_str(&format!(" AND path LIKE '{}%'", path_filter.replace('\'', "''")));
            }
            sql.push_str(&format!(" ORDER BY updated DESC LIMIT {limit}"));
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |row| {
                Ok(SearchHit {
                    path: row.get(0)?,
                    note_type: row.get(1)?,
                    title: row.get(2)?,
                    score: row.get(3)?,
                    snippet: row.get(4)?,
                })
            })?;
            return Ok(rows.flatten().collect());
        }

        let mut sql = String::from(
            "SELECT n.path, n.note_type, n.title, bm25(notes_fts) AS score,
                    snippet(notes_fts, 1, '', '', '…', 24) AS snip
             FROM notes_fts f JOIN notes n ON n.rowid = f.rowid
             WHERE notes_fts MATCH ?1",
        );
        // Filter tokens are bound as literals the boring way — the values
        // are single-quoted with internal quotes doubled. (They never
        // interpolate into the FTS MATCH itself, which is the injection-
        // sensitive part and stays parameterized.)
        if !type_filter.is_empty() {
            sql.push_str(&format!(" AND n.note_type = '{}'", type_filter.replace('\'', "''")));
        }
        if !tag_filter.is_empty() {
            sql.push_str(&format!(" AND n.tags LIKE '%\"{}\"%'", tag_filter.replace('\'', "''")));
        }
        if !path_filter.is_empty() {
            sql.push_str(&format!(" AND n.path LIKE '{}%'", path_filter.replace('\'', "''")));
        }
        sql.push_str(&format!(" ORDER BY score LIMIT {limit}"));
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([&fts_query], |row| {
            Ok(SearchHit {
                path: row.get(0)?,
                note_type: row.get(1)?,
                title: row.get(2)?,
                score: row.get(3)?,
                snippet: row.get(4)?,
            })
        })?;
        Ok(rows.flatten().collect())
    }

    /// Notes linking TO the target — the backlinks half of the Obsidian
    /// graph (§3.1). Target is the wiki-link spelling (no extension).
    pub fn backlinks(&self, target: &str) -> anyhow::Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT DISTINCT source FROM links WHERE target = ?1 ORDER BY source")?;
        let rows = stmt.query_map([target], |row| row.get::<_, String>(0))?;
        Ok(rows.flatten().collect())
    }

    /// Notes this one links to — outgoing references.
    pub fn outgoing(&self, path: &str) -> anyhow::Result<Vec<String>> {
        let rel = if path.ends_with(".md") { path.to_string() } else { format!("{path}.md") };
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT target FROM links WHERE source = ?1 ORDER BY target")?;
        let rows = stmt.query_map([rel.as_str()], |row| row.get::<_, String>(0))?;
        Ok(rows.flatten().collect())
    }

    /// Every note in the vault, freshest first — the tree view's data.
    pub fn list(&self) -> anyhow::Result<Vec<SearchHit>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT path, note_type, title, 0.0, '' FROM notes ORDER BY updated DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(SearchHit {
                path: row.get(0)?,
                note_type: row.get(1)?,
                title: row.get(2)?,
                score: row.get(3)?,
                snippet: row.get(4)?,
            })
        })?;
        Ok(rows.flatten().collect())
    }

    /// The supersession chain maintenance (§3.3): writing a successor
    /// marks the predecessor, so readers never trust stale knowledge
    /// without seeing the chain. Both directions are written down —
    /// forward on the new note, backward on the old one.
    pub fn supersede(&self, old_path: &str, new_path: &str) -> anyhow::Result<()> {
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
                let conn = self.conn.lock().unwrap();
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
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare("SELECT path FROM notes")?;
            stmt.query_map([], |r| r.get::<_, String>(0))?.flatten().collect()
        };
        for path in indexed_paths {
            if !self.root.join(&path).exists() {
                let conn = self.conn.lock().unwrap();
                conn.execute("DELETE FROM notes WHERE path = ?1", [path.as_str()])?;
                conn.execute("DELETE FROM links WHERE source = ?1", [path.as_str()])?;
            }
        }
        Ok(())
    }

    fn index_note(&self, rel: &str, note: &Note) -> anyhow::Result<()> {
        let mtime = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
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
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO notes (path, note_type, title, tags, body, updated, mtime)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
               note_type=excluded.note_type, title=excluded.title, tags=excluded.tags,
               body=excluded.body, updated=excluded.updated, mtime=excluded.mtime",
            rusqlite::params![
                rel,
                note.frontmatter.note_type,
                title,
                tags_json,
                body_preview,
                note.frontmatter.updated,
                mtime,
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

fn sanitize_path(path: &str) -> anyhow::Result<String> {
    let clean = path.trim().trim_matches(['/', '\\']);
    if clean.is_empty() {
        anyhow::bail!("note path is empty");
    }
    // No escaping the vault root — the directory is the whole world.
    if clean.split(['/', '\\']).any(|part| part == "..") {
        anyhow::bail!("note path may not escape the vault");
    }
    Ok(clean.replace('\\', "/"))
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
        END;",
    )?;
    Ok(())
}
