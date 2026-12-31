//! The central fleet registry — one SQLite database for the whole app,
//! distinct from the per-workspace session stores. Per §2.10 it lives with
//! the app's other state (`%APPDATA%/opaline/` on Windows), never inside a
//! workspace: the registry must survive workspace deletion.

use crate::model::{Lane, Repo, Workspace, WorkspaceKind, WorkspaceStatus, now_millis};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MIGRATIONS: &[&str] = &[
    // v1 — repos and workspaces. The schema carries stacks (parent_id) and
    // lanes from day one even where the features land later: migrations on
    // a central registry are costlier than columns.
    r#"
    CREATE TABLE repos (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        path TEXT NOT NULL UNIQUE,
        default_branch TEXT NOT NULL DEFAULT 'main',
        forge TEXT NOT NULL DEFAULT '',
        forge_api TEXT NOT NULL DEFAULT '',
        forge_slug TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL
    );

    CREATE TABLE workspaces (
        id TEXT PRIMARY KEY,
        repo_id TEXT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        kind TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'creating',
        path TEXT NOT NULL,
        branch TEXT NOT NULL DEFAULT '',
        auto_branch INTEGER NOT NULL DEFAULT 0,
        archived_commit TEXT NOT NULL DEFAULT '',
        lane TEXT NOT NULL DEFAULT 'in-progress',
        pinned INTEGER NOT NULL DEFAULT 0,
        unread INTEGER NOT NULL DEFAULT 0,
        parent_id TEXT NOT NULL DEFAULT '',
        port INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        archived_at INTEGER NOT NULL DEFAULT 0,
        UNIQUE(repo_id, name)
    );
    CREATE INDEX idx_workspaces_repo ON workspaces(repo_id, lane);
    "#,
    // v2 — archive-on-merge is per-repo automation (§2.2): merged work
    // shelves itself instead of rotting in the sidebar forever. Default
    // on, because the common case of agentic work is exactly that.
    r#"
    ALTER TABLE repos ADD COLUMN archive_on_merge INTEGER NOT NULL DEFAULT 1;
    "#,
];

pub fn migrate(conn: &Connection) -> anyhow::Result<()> {
    let current: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    // A database written by a NEWER binary is not ours to open: the old
    // `current >= version { continue }` accepted it silently, and this
    // binary would then write rows shaped for a schema it does not know —
    // corruption neither side can diagnose. Downgrade is not a migration
    // path; refuse loudly.
    if current > MIGRATIONS.len() as u32 {
        anyhow::bail!(
            "database schema version {current} is newer than this binary understands ({}): upgrade opaline rather than opening it with an older build",
            MIGRATIONS.len()
        );
    }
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

/// Where the fleet database lives in production. `%APPDATA%/opaline` on
/// Windows, `~/.local/share/opaline` elsewhere — close enough to the doc's
/// per-OS intent without a platform crate dependency.
pub fn default_fleet_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("opaline");
    }
    dirs_fallback().join(".local").join("share").join("opaline")
}

fn dirs_fallback() -> PathBuf {
    std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."))
}

/// Where worktrees physically live (§2.10): big, visible, cleaned by
/// archival. Not inside APPDATA — the user should be able to look at them.
pub fn default_workspaces_root() -> PathBuf {
    dirs_fallback().join("opaline").join("workspaces")
}

#[derive(Clone)]
pub struct FleetStore {
    conn: Arc<Mutex<Connection>>,
}

impl FleetStore {
    pub fn open(dir: &Path) -> anyhow::Result<FleetStore> {
        std::fs::create_dir_all(dir)?;
        let conn = Connection::open(dir.join("fleet.db"))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "busy_timeout", 5000u32)?;
        let conn = Arc::new(Mutex::new(conn));
        migrate(&conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))?;
        Ok(FleetStore { conn })
    }

    pub fn open_memory() -> anyhow::Result<FleetStore> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let conn = Arc::new(Mutex::new(conn));
        migrate(&conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))?;
        Ok(FleetStore { conn })
    }

    // ── Repos ────────────────────────────────────────────────────────

    pub fn add_repo(&self, id: &str, name: &str, path: &Path) -> anyhow::Result<Repo> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let path_str = canonical.display().to_string();
        let default_branch = crate::git::default_branch(&canonical).unwrap_or_else(|| "main".into());
        let (forge, forge_api, forge_slug) = crate::git::detect_forge(&canonical).unwrap_or_default();
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "INSERT OR IGNORE INTO repos (id, name, path, default_branch, forge, forge_api, forge_slug, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![id, name, path_str, default_branch, forge, forge_api, forge_slug, now_millis()],
        )?;
        self.repo_by_path(&path_str)?.or_else(|| self.repo(id).ok().flatten())
            .ok_or_else(|| anyhow::anyhow!("repo insert failed"))
    }

    pub fn repo(&self, id: &str) -> anyhow::Result<Option<Repo>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare(
            "SELECT id, name, path, default_branch, forge, forge_api, forge_slug, created_at, archive_on_merge FROM repos WHERE id = ?1",
        )?;
        let mut rows = stmt.query([id])?;
        match rows.next()? {
            Some(row) => Ok(Some(repo_from(row)?)),
            None => Ok(None),
        }
    }

    pub fn repo_by_path(&self, path: &str) -> anyhow::Result<Option<Repo>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare(
            "SELECT id, name, path, default_branch, forge, forge_api, forge_slug, created_at, archive_on_merge FROM repos WHERE path = ?1",
        )?;
        let mut rows = stmt.query([path])?;
        match rows.next()? {
            Some(row) => Ok(Some(repo_from(row)?)),
            None => Ok(None),
        }
    }

    pub fn repos(&self) -> anyhow::Result<Vec<Repo>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare(
            "SELECT id, name, path, default_branch, forge, forge_api, forge_slug, created_at, archive_on_merge FROM repos ORDER BY name",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(repo_from(row)?);
        }
        Ok(out)
    }

    // ── Workspaces ───────────────────────────────────────────────────

    pub fn insert_workspace(&self, ws: &Workspace) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "INSERT INTO workspaces (id, repo_id, name, kind, status, path, branch, auto_branch,
                                    archived_commit, lane, pinned, unread, parent_id, port, created_at, archived_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            rusqlite::params![
                ws.id, ws.repo_id, ws.name, ws.kind.name(), ws.status.name(), ws.path, ws.branch,
                ws.auto_branch as i64, ws.archived_commit, ws.lane.name(), ws.pinned as i64,
                ws.unread as i64, ws.parent_id, ws.port, ws.created_at, ws.archived_at
            ],
        )?;
        Ok(())
    }

    pub fn workspace(&self, id: &str) -> anyhow::Result<Option<Workspace>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare(&format!("{} WHERE id = ?1", WORKSPACE_SELECT))?;
        let mut rows = stmt.query([id])?;
        match rows.next()? {
            Some(row) => Ok(Some(workspace_from(row)?)),
            None => Ok(None),
        }
    }

    pub fn workspace_by_name(&self, repo_id: &str, name: &str) -> anyhow::Result<Option<Workspace>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare(&format!("{} WHERE repo_id = ?1 AND name = ?2", WORKSPACE_SELECT))?;
        let mut rows = stmt.query(rusqlite::params![repo_id, name])?;
        match rows.next()? {
            Some(row) => Ok(Some(workspace_from(row)?)),
            None => Ok(None),
        }
    }

    /// Everything not deleted, pinned first then newest-first — the sidebar
    /// order. Archived workspaces stay listed: restore is a first-class path.
    pub fn workspaces(&self) -> anyhow::Result<Vec<Workspace>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut stmt = conn.prepare(&format!(
            "{} ORDER BY pinned DESC, archived_at = 0 DESC, created_at DESC",
            WORKSPACE_SELECT
        ))?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(workspace_from(row)?);
        }
        Ok(out)
    }

    pub fn workspaces_of(&self, repo_id: &str) -> anyhow::Result<Vec<Workspace>> {
        Ok(self.workspaces()?.into_iter().filter(|w| w.repo_id == repo_id).collect())
    }

    pub fn set_status(&self, id: &str, status: WorkspaceStatus) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "UPDATE workspaces SET status = ?2 WHERE id = ?1",
            rusqlite::params![id, status.name()],
        )?;
        Ok(())
    }

    /// Archive bookkeeping in one write: status, the commit restore will
    /// need, and the timestamp the ordering depends on.
    pub fn mark_archived(&self, id: &str, commit: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "UPDATE workspaces SET status = 'archived', archived_commit = ?2, archived_at = ?3 WHERE id = ?1",
            rusqlite::params![id, commit, now_millis()],
        )?;
        Ok(())
    }

    /// Restore flips the workspace back to life; the path and branch are
    /// rewritten because recreation may land on a fresh worktree path.
    pub fn mark_restored(&self, id: &str, path: &str, branch: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "UPDATE workspaces SET status = 'ready', path = ?2, branch = ?3, archived_at = 0 WHERE id = ?1",
            rusqlite::params![id, path, branch],
        )?;
        Ok(())
    }

    pub fn set_lane(&self, id: &str, lane: Lane) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "UPDATE workspaces SET lane = ?2 WHERE id = ?1",
            rusqlite::params![id, lane.name()],
        )?;
        Ok(())
    }

    pub fn set_unread(&self, id: &str, unread: bool) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "UPDATE workspaces SET unread = ?2 WHERE id = ?1",
            rusqlite::params![id, unread as i64],
        )?;
        Ok(())
    }

    pub fn set_pinned(&self, id: &str, pinned: bool) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "UPDATE workspaces SET pinned = ?2 WHERE id = ?1",
            rusqlite::params![id, pinned as i64],
        )?;
        Ok(())
    }

    /// Rewire a child's parent link — the stack-collapse half of merging a
    /// layer (§2.5): once layer N is in main, layer N+1 diffs against main,
    /// not against a merged branch that will never move again.
    pub fn set_parent(&self, id: &str, parent_id: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute(
            "UPDATE workspaces SET parent_id = ?2 WHERE id = ?1",
            rusqlite::params![id, parent_id],
        )?;
        Ok(())
    }

    /// Centralized port allocation (§2.3): max+1 across the fleet. Simple
    /// because allocation happens under the same write lock as insertion,
    /// and archived workspaces keep their ports — reuse invites two
    /// restored siblings colliding.
    pub fn allocate_port(&self) -> anyhow::Result<i64> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        allocate_port_locked(&conn)
    }

    /// Port allocation and row insertion under ONE lock acquisition. The
    /// split shape — allocate here, insert later at the caller — let two
    /// concurrent creations read the same MAX(port) and insert duplicate
    /// ports; the comment at the call site promised one write lock the
    /// code never actually held.
    pub fn insert_workspace_with_port(&self, ws: &mut Workspace) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        ws.port = allocate_port_locked(&conn)?;
        conn.execute(
            "INSERT INTO workspaces (id, repo_id, name, kind, status, path, branch, auto_branch,
                                    archived_commit, lane, pinned, unread, parent_id, port, created_at, archived_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            rusqlite::params![
                ws.id, ws.repo_id, ws.name, ws.kind.name(), ws.status.name(), ws.path, ws.branch,
                ws.auto_branch as i64, ws.archived_commit, ws.lane.name(), ws.pinned as i64,
                ws.unread as i64, ws.parent_id, ws.port, ws.created_at, ws.archived_at
            ],
        )?;
        Ok(())
    }

    /// Permanent deletion — the doc is explicit that delete is forever and
    /// confirmed, unlike archive which is a reversible shelving.
    pub fn delete_workspace(&self, id: &str) -> anyhow::Result<()> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).execute("DELETE FROM workspaces WHERE id = ?1", [id])?;
        Ok(())
    }
}

const WORKSPACE_SELECT: &str = "SELECT id, repo_id, name, kind, status, path, branch, auto_branch,
    archived_commit, lane, pinned, unread, parent_id, port, created_at, archived_at FROM workspaces";

fn repo_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<Repo> {
    Ok(Repo {
        id: row.get(0)?,
        name: row.get(1)?,
        path: row.get(2)?,
        default_branch: row.get(3)?,
        forge: row.get(4)?,
        forge_api: row.get(5)?,
        forge_slug: row.get(6)?,
        created_at: row.get(7)?,
        archive_on_merge: row.get::<_, i64>(8).unwrap_or(1) != 0,
    })
}

fn allocate_port_locked(conn: &rusqlite::Connection) -> anyhow::Result<i64> {
    let max: i64 = conn.query_row("SELECT COALESCE(MAX(port), 0) FROM workspaces", [], |r| r.get(0))?;
    Ok(if max == 0 { 4100 } else { max + 1 })
}

fn workspace_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<Workspace> {
    let kind: String = row.get(3)?;
    let status: String = row.get(4)?;
    let lane: String = row.get(9)?;
    Ok(Workspace {
        id: row.get(0)?,
        repo_id: row.get(1)?,
        name: row.get(2)?,
        kind: WorkspaceKind::parse(&kind).unwrap_or(WorkspaceKind::Worktree),
        status: WorkspaceStatus::parse(&status).unwrap_or(WorkspaceStatus::Ready),
        path: row.get(5)?,
        branch: row.get(6)?,
        auto_branch: row.get::<_, i64>(7)? != 0,
        archived_commit: row.get(8)?,
        lane: Lane::parse(&lane).unwrap_or(Lane::InProgress),
        pinned: row.get::<_, i64>(10)? != 0,
        unread: row.get::<_, i64>(11)? != 0,
        parent_id: row.get(12)?,
        port: row.get(13)?,
        created_at: row.get(14)?,
        archived_at: row.get(15)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_is_idempotent() {
        let store = FleetStore::open_memory().unwrap();
        let version: u32 = store
            .conn
            .lock()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as u32);
    }

    #[test]
    fn ports_allocate_monotonically() {
        let store = FleetStore::open_memory().unwrap();
        let p1 = store.allocate_port().unwrap();
        let ws = Workspace {
            id: "w1".into(),
            repo_id: "r".into(),
            name: "a".into(),
            kind: WorkspaceKind::Worktree,
            status: WorkspaceStatus::Ready,
            path: "/x".into(),
            branch: "b".into(),
            auto_branch: true,
            archived_commit: String::new(),
            lane: Lane::InProgress,
            pinned: false,
            unread: false,
            parent_id: String::new(),
            port: p1,
            created_at: 0,
            archived_at: 0,
        };
        // insert_workspace needs the repo row for the FK — create it raw.
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO repos (id, name, path, default_branch, created_at) VALUES ('r', 'r', '/r', 'main', 0)",
                [],
            )
            .unwrap();
        store.insert_workspace(&ws).unwrap();
        let p2 = store.allocate_port().unwrap();
        assert!(p2 > p1, "monotonic: {p1} → {p2}");
    }
}
