//! The fleet snapshot — control-tower state assembled for external
//! consumers (the HTTP serve layer first, editor extensions behind it).
//! This is fleet-domain logic living in the fleet crate because the HTTP
//! shell must stay thin and because tests must exercise the REAL assembly
//! — a copied implementation in a test harness drifts into false
//! confidence.
//!
//! Assembly is fresh per call by design: the store is sqlite on disk
//! shared with the desktop app and CLI writers, and a cached snapshot is
//! a stale snapshot. Reads at this scale are milliseconds; git probes are
//! the cost and they parallelize trivially if a fleet ever grows big
//! enough to care.

use crate::git;
use crate::store::FleetStore;
use serde::Serialize;

#[derive(Serialize)]
pub struct FleetSnapshot {
    pub repos: Vec<serde_json::Value>,
    pub workspaces: Vec<WorkspaceEntry>,
    pub generated_at: i64,
}

#[derive(Serialize)]
pub struct WorkspaceEntry {
    pub id: String,
    pub repo: String,
    pub name: String,
    pub address: String,
    pub kind: String,
    pub lane: String,
    pub status: String,
    pub branch: String,
    pub path: String,
    pub port: u16,
    pub pinned: bool,
    pub unread: bool,
    pub archived: bool,
    pub dirty: bool,
    pub ahead: u32,
    pub behind: u32,
}

pub fn assemble(fleet: &FleetStore) -> anyhow::Result<FleetSnapshot> {
    let repos = fleet.repos()?;
    let workspaces = fleet.workspaces()?;
    let entries = workspaces
        .into_iter()
        .map(|w| {
            let path = std::path::PathBuf::from(&w.path);
            let exists = path.exists();
            let dirty = exists && git::is_dirty(&path);
            // ahead_behind returns (AHEAD, BEHIND) — reordered from the
            // raw rev-list output; misreading the tuple inverts the
            // panel's arrows, which is exactly the kind of lie a control
            // tower must never tell.
            let (ahead, behind) = if exists {
                // ahead/behind is meaningful against the comparison ref —
                // default branch of the repo, mirroring the control tower.
                match repos.iter().find(|r| r.id == w.repo_id) {
                    Some(r) => git::ahead_behind(&path, &r.default_branch).unwrap_or((0, 0)),
                    None => (0, 0),
                }
            } else {
                (0, 0)
            };
            let rname = repos
                .iter()
                .find(|r| r.id == w.repo_id)
                .map(|r| r.name.clone())
                .unwrap_or_else(|| "?".into());
            WorkspaceEntry {
                address: format!("{}/{}", rname, w.name),
                repo: rname,
                id: w.id,
                name: w.name,
                kind: w.kind.name().to_string(),
                lane: w.lane.name().to_string(),
                status: w.status.name().to_string(),
                branch: w.branch,
                path: w.path,
                port: w.port as u16,
                pinned: w.pinned,
                unread: w.unread,
                archived: w.archived_at > 0,
                dirty,
                ahead,
                behind,
            }
        })
        .collect();
    Ok(FleetSnapshot {
        repos: repos
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.id,
                    "name": r.name,
                    "path": r.path,
                    "default_branch": r.default_branch,
                    "forge_slug": r.forge_slug,
                })
            })
            .collect(),
        workspaces: entries,
        generated_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    })
}
