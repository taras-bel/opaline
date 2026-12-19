//! Workspace lifecycle orchestration (§2.2):
//! create → setup → ready → archived → (restored | deleted).
//!
//! The lifecycle is the one place store rows and git reality change
//! together; keeping both in a single module is what makes the state
//! machine honest. Everything here is synchronous-and-cheap or
//! spawned-and-reported: creation must feel instant (the doc says so), so
//! the expensive parts run on tokio tasks and the row transitions tell the
//! truth about progress.

use crate::git;
use crate::model::{Lane, Workspace, WorkspaceKind, WorkspaceStatus, now_millis};
use crate::store::FleetStore;
use std::path::{Path, PathBuf};

fn slugify(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let collapsed = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if collapsed.is_empty() { "ws".into() } else { collapsed }
}

fn new_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:x}{:x}", nanos, std::process::id())
}

/// Where a new worktree lands: `<root>/<repo-name>/<workspace-slug>` —
/// visible, predictable, cleanable, per §2.10.
pub fn worktree_path(root: &Path, repo_name: &str, workspace_name: &str) -> PathBuf {
    root.join(slugify(repo_name)).join(slugify(workspace_name))
}

/// Outcome of a create: the row exists (status `creating`) and the caller
/// gets the join handle for the provisioning task — tests await it, the
/// GUI watches the row transition to `ready`.
pub struct Created {
    pub workspace: Workspace,
}

/// Create a worktree workspace. Synchronous part: row insertion, port
/// allocation, path computation. The git work then runs inline when called
/// from sync contexts (CLI, tests) via `provision_blocking` or on a tokio
/// task from the GUI — the function split exists precisely because the doc
/// demands instant creation with background catch-up.
pub fn create_worktree_workspace(
    store: &FleetStore,
    repo_id: &str,
    name: &str,
    workspaces_root: &Path,
) -> anyhow::Result<Created> {
    let repo = store
        .repo(repo_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown repo {repo_id}"))?;
    if store.workspace_by_name(repo_id, name)?.is_some() {
        anyhow::bail!("workspace {name} already exists in {}", repo.name);
    }
    let slug = slugify(name);
    let branch = format!("opaline/{slug}");
    let ws = Workspace {
        id: new_id(),
        repo_id: repo_id.to_string(),
        name: name.to_string(),
        kind: WorkspaceKind::Worktree,
        status: WorkspaceStatus::Creating,
        path: worktree_path(workspaces_root, &repo.name, name).display().to_string(),
        branch: branch.clone(),
        auto_branch: true,
        archived_commit: String::new(),
        lane: Lane::InProgress,
        pinned: false,
        unread: false,
        parent_id: String::new(),
        port: store.allocate_port()?,
        created_at: now_millis(),
        archived_at: 0,
    };
    store.insert_workspace(&ws)?;
    Ok(Created { workspace: ws })
}

/// The provisioning half of creation: worktree on disk, then ready. Base
/// is the repo's default branch — isolation means nothing if we fork from
/// the user's dirty checkout.
pub fn provision_blocking(store: &FleetStore, workspace_id: &str) -> anyhow::Result<()> {
    let ws = store
        .workspace(workspace_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown workspace"))?;
    let repo = store
        .repo(&ws.repo_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown repo"))?;
    let repo_path = PathBuf::from(&repo.path);
    let ws_path = PathBuf::from(&ws.path);
    if let Some(parent) = ws_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git::worktree_add(&repo_path, &ws_path, &ws.branch, &repo.default_branch)?;
    store.set_status(workspace_id, WorkspaceStatus::Ready)?;
    Ok(())
}

/// Archive (§2.2): record HEAD, remove the worktree, delete the branch
/// only if we generated it. The recorded commit is what makes this a
/// shelving and not a destruction — restore rebuilds from it.
pub fn archive_blocking(store: &FleetStore, workspace_id: &str) -> anyhow::Result<()> {
    let ws = store
        .workspace(workspace_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown workspace"))?;
    if ws.status == WorkspaceStatus::Archived {
        return Ok(()); // idempotent — archive-on-merge fires alongside manual archives
    }
    let repo = store
        .repo(&ws.repo_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown repo"))?;
    let repo_path = PathBuf::from(&repo.path);
    let ws_path = PathBuf::from(&ws.path);

    let commit = if ws.kind == WorkspaceKind::Chat || !ws_path.exists() {
        String::new()
    } else {
        git::head_commit(&ws_path).unwrap_or_default()
    };

    if ws.kind == WorkspaceKind::Worktree && ws_path.exists() {
        git::worktree_remove(&repo_path, &ws_path)?;
    }
    if ws.auto_branch && !ws.branch.is_empty() {
        // Best-effort: the branch may already be gone after a merge-and-
        // cleanup, and that must not fail the archive.
        let _ = git::branch_delete(&repo_path, &ws.branch);
    }
    store.mark_archived(workspace_id, &commit)?;
    Ok(())
}

/// Restore: recreate the worktree at the recorded commit on a fresh branch
/// (the original may be legitimately gone — merged and deleted). The row
/// keeps its identity, sessions, and lane: the user experiences this as
/// unshelving, not recreating.
pub fn restore_blocking(
    store: &FleetStore,
    workspace_id: &str,
    workspaces_root: &Path,
) -> anyhow::Result<()> {
    let ws = store
        .workspace(workspace_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown workspace"))?;
    if ws.status != WorkspaceStatus::Archived {
        anyhow::bail!("workspace is not archived");
    }
    let repo = store
        .repo(&ws.repo_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown repo"))?;
    let repo_path = PathBuf::from(&repo.path);

    if ws.kind == WorkspaceKind::Chat {
        // Chat workspaces have no git reality to recreate — the scratch
        // directory is simply re-created empty.
        std::fs::create_dir_all(&ws.path)?;
        store.mark_restored(workspace_id, &ws.path, "")?;
        return Ok(());
    }

    let ws_path = worktree_path(workspaces_root, &repo.name, &ws.name);
    if let Some(parent) = ws_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let slug = slugify(&ws.name);
    let branch = format!("opaline/{slug}-r{}", now_millis() % 100000);
    let base = if ws.archived_commit.is_empty() {
        repo.default_branch.clone()
    } else {
        ws.archived_commit.clone()
    };
    git::worktree_add_at(&repo_path, &ws_path, &branch, &base)?;
    store.mark_restored(workspace_id, &ws_path.display().to_string(), &branch)?;
    Ok(())
}

/// Delete is permanent (§2.2 is explicit): the worktree goes, the branch
/// goes if we own it, the row goes. Sessions in the per-workspace store
/// die with the directory — which is exactly why archive exists as the
/// safe default and delete requires confirmation in the UI.
pub fn delete_blocking(store: &FleetStore, workspace_id: &str) -> anyhow::Result<()> {
    let ws = store
        .workspace(workspace_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown workspace"))?;
    let repo = store.repo(&ws.repo_id)?;
    if let Some(repo) = repo {
        let repo_path = PathBuf::from(&repo.path);
        let ws_path = PathBuf::from(&ws.path);
        if ws.kind == WorkspaceKind::Worktree && ws_path.exists() {
            let _ = git::worktree_remove(&repo_path, &ws_path);
        }
        if ws.auto_branch && !ws.branch.is_empty() {
            let _ = git::branch_delete(&repo_path, &ws.branch);
        }
    }
    if ws.kind == WorkspaceKind::Chat {
        let _ = std::fs::remove_dir_all(&ws.path);
    }
    store.delete_workspace(workspace_id)?;
    Ok(())
}
