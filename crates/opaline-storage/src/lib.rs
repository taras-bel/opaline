//! SQLite persistence for the opaline runtime.
//!
//! One database per workspace directory (`.opaline/opaline.db`): sessions,
//! turns, messages, the edit journal and the evidence index live together so
//! a workspace is self-contained and inspectable. Migrations are versioned
//! and applied forward-only.

pub mod evidence;
pub mod schema;

use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use evidence::{EvidenceRef, EvidenceStore};

/// Handle to one workspace database, cheaply cloneable. The runtime
/// serializes storage access, so the mutex never contends in practice - it
/// exists to satisfy the type system across `.await` boundaries.
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    path: PathBuf,
}

impl Store {
    /// Open (or create) the database of one workspace directory.
    pub fn open(workspace: &Path) -> anyhow::Result<Store> {
        let dir = workspace.join(".opaline");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("opaline.db");
        let conn = Connection::open(&path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "busy_timeout", 5000u32)?;
        let conn = Arc::new(Mutex::new(conn));
        schema::migrate(&conn.lock().unwrap())?;
        Ok(Store { conn, path })
    }

    /// Open an in-memory database (tests).
    pub fn open_memory() -> anyhow::Result<Store> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let conn = Arc::new(Mutex::new(conn));
        schema::migrate(&conn.lock().unwrap())?;
        Ok(Store { conn, path: PathBuf::from(":memory:") })
    }

    /// Lock the underlying connection. Locking is scoped and never held
    /// across `.await` in the runtime.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
