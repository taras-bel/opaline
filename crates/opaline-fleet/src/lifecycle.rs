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
    parent: Option<&Workspace>,
) -> anyhow::Result<Created> {
    let repo = store
        .repo(repo_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown repo {repo_id}"))?;
    if store.workspace_by_name(repo_id, name)?.is_some() {
        anyhow::bail!("workspace {name} already exists in {}", repo.name);
    }
    // The branch and the on-disk path key off the SLUG, not the exact
    // name — "Feature A" and "feature-a" slugify identically, pass the
    // exact-name check against each other, and collide in git at
    // worktree_add. The failure used to surface one step later as a
    // permanently stuck `creating` row. Reject at the boundary.
    let new_slug = slugify(name);
    for existing in store.workspaces_of(repo_id)? {
        if slugify(&existing.name) == new_slug {
            anyhow::bail!(
                "workspace {name} collides with existing '{}' — both slugify to '{new_slug}' (branch and path are slug-keyed)",
                existing.name
            );
        }
    }
    // Stacked creation (§2.5): the child belongs to the same repo as its
    // parent — cross-repo stacks are nonsense by construction, since a
    // branch can only fork inside one object database.
    if let Some(p) = parent {
        if p.repo_id != repo_id {
            anyhow::bail!("a stacked child's repo must be its parent's repo");
        }
        if p.kind != WorkspaceKind::Worktree {
            anyhow::bail!("only worktree workspaces can parent a stack layer");
        }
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
        parent_id: parent.map(|p| p.id.clone()).unwrap_or_default(),
        // Placeholder — the real port is allocated inside the insertion
        // lock (insert_workspace_with_port), so concurrent creations can
        // never read the same MAX(port) into duplicate rows.
        port: 0,
        created_at: now_millis(),
        archived_at: 0,
    };
    let mut ws = ws;
    store.insert_workspace_with_port(&mut ws)?;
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
    // The fork point is the one-rule-applied: stacked children branch off
    // their parent's branch (§2.5 — the PR then shows only the child's own
    // changes), roots off the repo default. Branches are repo-global in
    // git, so the parent's committed state is visible here even though the
    // parent's worktree has it checked out — uncommitted parent work is
    // the parent's problem, never silently inherited.
    let base = crate::stack::base_branch_for(store, &ws)?;
    let outcome = (|| {
        git::worktree_add(&repo_path, &ws_path, &ws.branch, &base)?;
        exclude_tool_state(&repo_path);
        run_setup_script(&ws, &repo);
        store.set_status(workspace_id, WorkspaceStatus::Ready)?;
        Ok(())
    })();
    if let Err(e) = outcome {
        // A stuck `creating` row is a lie the UI shows forever — the user
        // waits for a transition that already happened, in the failure
        // direction. Mark the row failed as visible evidence and drop the
        // partial worktree directory if one was left behind; the error
        // still propagates so the caller reports it.
        let _ = store.set_status(workspace_id, WorkspaceStatus::Failed);
        if ws_path.exists() {
            let _ = std::fs::remove_dir_all(&ws_path);
        }
        return Err(e);
    }
    Ok(())
}

/// The workspace's setup script (§2.3), run with the contract environment,
/// output captured into `.opaline/setup.log` inside the workspace. The
/// doc's lifecycle runs setup in the background of creation — failures do
/// not unmake the worktree, but they are written down where the user and
/// the agent can both read them, never swallowed.
fn run_setup_script(ws: &crate::model::Workspace, repo: &crate::model::Repo) {
    let ws_path = PathBuf::from(&ws.path);
    let config = crate::scripts::load(&ws_path, &PathBuf::from(&repo.path));
    if config.scripts.setup.trim().is_empty() {
        return;
    }
    let env = crate::scripts::script_env(
        &ws_path,
        &ws.name,
        &PathBuf::from(&repo.path),
        &repo.default_branch,
        ws.port,
    );
    let (success, output) = crate::scripts::run_script_lines(&config.scripts.setup, &ws_path, env);
    let log_dir = ws_path.join(".opaline");
    let _ = std::fs::create_dir_all(&log_dir);
    let header = format!(
        "# setup log — {}
# result: {}

",
        ws.name,
        if success { "ok" } else { "FAILED — workspace usable, setup incomplete" }
    );
    let _ = std::fs::write(log_dir.join("setup.log"), format!("{header}{output}"));
}

/// `.opaline/` is tool-internal state — session databases live there, in
/// every workspace. Without exclusion every agent burns context rediscover-
/// ing it as "untracked debris", and one day an agent commits a database.
/// `.git/info/exclude` is the designed place: local to the clone, invisible
/// upstream, shared by all worktrees of the repo. Idempotent.
fn exclude_tool_state(repo_path: &Path) {
    let exclude = repo_path.join(".git").join("info").join("exclude");
    // A worktree's .git is a file, not a directory — registered repos are
    // full clones, but defend cheaply rather than fail provisioning.
    if !exclude.parent().map(|p| p.exists()).unwrap_or(false) {
        return;
    }
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == ".opaline/") {
        return;
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".opaline/\n");
    let _ = std::fs::write(&exclude, updated);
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

    // Archive cleanup script (§2.3): runs inside the worktree before it
    // goes, errors explicitly non-blocking — the doc says so, and a cleanup
    // script must never be able to hold a workspace hostage.
    if ws.kind == WorkspaceKind::Worktree && ws_path.exists() {
        let config = crate::scripts::load(&ws_path, &repo_path);
        if !config.scripts.archive.trim().is_empty() {
            let env = crate::scripts::script_env(&ws_path, &ws.name, &repo_path, &repo.default_branch, ws.port);
            let _ = crate::scripts::run_script_lines(&config.scripts.archive, &ws_path, env);
        }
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
    // A restored worktree is a fresh checkout — dependencies and env files
    // the setup script provides are gone with the old directory.
    let mut restored = ws.clone();
    restored.path = ws_path.display().to_string();
    run_setup_script(&restored, &repo);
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

/// §2.2 automation: after a successful merge, the workspace shelves itself
/// when the repo opts in (default). Returns true when archival happened —
/// callers report it because a shelving is never a silent event.
pub fn archive_after_merge_if_enabled(store: &FleetStore, workspace_id: &str) -> anyhow::Result<bool> {
    let ws = store
        .workspace(workspace_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown workspace"))?;
    let repo = store
        .repo(&ws.repo_id)?
        .ok_or_else(|| anyhow::anyhow!("unknown repo"))?;
    if !repo.archive_on_merge {
        return Ok(false);
    }
    archive_blocking(store, workspace_id)?;
    Ok(true)
}
