//! Stacked PRs (§2.5): the brain of parent-child workspace chains.
//!
//! One rule generates everything: a workspace with an empty `parent_id`
//! compares against the repo's default branch; a child compares against
//! its parent's branch. PR targets, ahead/behind math, pull-latest
//! cascades and merge retargeting are all that rule applied at different
//! moments. Merge-driven, no automatic rebases — the doc trades history
//! beauty for predictability, and this module is where that trade lives.

use crate::model::Workspace;
use crate::store::FleetStore;

/// THE comparison-base rule. Every ship inspection, PR creation prompt
/// and pull-latest in the product must go through here — a caller
/// hardcoding `repo.default_branch` is a stacked child silently diffing
/// against the wrong base, which is exactly the bug class this type
/// exists to prevent.
pub fn base_branch_for(store: &FleetStore, ws: &Workspace) -> anyhow::Result<String> {
    if ws.parent_id.is_empty() {
        let repo = store
            .repo(&ws.repo_id)?
            .ok_or_else(|| anyhow::anyhow!("repo row missing"))?;
        return Ok(repo.default_branch);
    }
    let parent = store
        .workspace(&ws.parent_id)?
        .ok_or_else(|| anyhow::anyhow!("parent workspace {} missing", ws.parent_id))?;
    Ok(parent.branch)
}

/// The git ref ahead/behind math runs against — subtly different from
/// `base_branch_for`, and the difference is the point:
///
/// - A stacked child compares against the **local** parent branch. The
///   parent's newest commits land there first (its worktree commits
///   locally), and `origin/` would lag a push behind the truth.
/// - A root compares against `origin/<default>` when that ref exists,
///   because main moves on the server (other merges) while the local
///   clone's main is frozen at checkout time. Falls back to the bare
///   branch name for remote-less repos.
pub fn comparison_ref(store: &FleetStore, ws: &Workspace) -> anyhow::Result<String> {
    let base = base_branch_for(store, ws)?;
    if !ws.parent_id.is_empty() {
        return Ok(base);
    }
    let path = std::path::Path::new(&ws.path);
    let remote_ref = format!("origin/{base}");
    let exists = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--verify", "--quiet", &remote_ref])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    Ok(if exists { remote_ref } else { base })
}

/// Direct children of a workspace, in creation order — the layers
/// retargeting and cascades walk.
pub fn children_of(store: &FleetStore, workspace_id: &str) -> anyhow::Result<Vec<Workspace>> {
    let mut all: Vec<Workspace> = store
        .workspaces()?
        .into_iter()
        .filter(|w| w.parent_id == workspace_id)
        .collect();
    all.sort_by_key(|w| w.created_at);
    Ok(all)
}

/// The ancestor path from the root down to and including this workspace —
/// what "show me the chain" means for one layer. Branching children are
/// not part of it: the chain is the line of descent this layer sits on.
pub fn chain_to_root(store: &FleetStore, ws: &Workspace) -> anyhow::Result<Vec<Workspace>> {
    let mut chain = vec![ws.clone()];
    let mut current = ws.clone();
    // Cycle guard: parent links come from user-level operations, and a
    // corrupted row must not hang the UI. 64 layers deep is past any
    // honest stack.
    for _ in 0..64 {
        if current.parent_id.is_empty() {
            break;
        }
        let parent = store
            .workspace(&current.parent_id)?
            .ok_or_else(|| anyhow::anyhow!("parent {} missing — chain broken", current.parent_id))?;
        chain.push(parent.clone());
        current = parent;
    }
    chain.reverse();
    Ok(chain)
}

/// The full stack tree containing this workspace, as an ordered
/// root→tip walk with depth for indentation — the sidebar's nesting
/// order and the CLI chain print share this one shape.
pub fn stack_tree(store: &FleetStore, ws: &Workspace) -> anyhow::Result<Vec<(Workspace, usize)>> {
    let chain = chain_to_root(store, ws)?;
    let root = chain.first().expect("chain is never empty").clone();
    let mut out = Vec::new();
    walk_tree(store, &root, 0, &mut out)?;
    Ok(out)
}

fn walk_tree(
    store: &FleetStore,
    ws: &Workspace,
    depth: usize,
    out: &mut Vec<(Workspace, usize)>,
) -> anyhow::Result<()> {
    out.push((ws.clone(), depth));
    if depth < 64 {
        for child in children_of(store, &ws.id)? {
            walk_tree(store, &child, depth + 1, out)?;
        }
    }
    Ok(())
}

/// Retarget the children after a merge (§2.5 "merge bottom-up with
/// retargeting of remaining layers"). When layer N merges into its base,
/// layer N+1's PR still points at N's branch — which is now merged and
/// possibly deleted. Each child PR moves to the merged PR's base, and
/// the stack collapses one layer without a single rebase.
///
/// Returns the retargeted child workspace names — callers report them,
/// because a silent base change under an agent's feet is how ships lose
/// their footing.
pub async fn retarget_children_after_merge(
    store: &FleetStore,
    merged_ws: &Workspace,
    merged_base: &str,
    forge: &dyn crate::forge::Forge,
) -> anyhow::Result<Vec<String>> {
    let mut retargeted = Vec::new();
    for child in children_of(store, &merged_ws.id)? {
        if child.status == crate::model::WorkspaceStatus::Archived {
            continue;
        }
        if let Some(pr) = forge.find_pr(&child.branch).await? {
            if pr.state == "open" && pr.base_branch == merged_ws.branch {
                forge.retarget_pr(pr.number, merged_base).await?;
                retargeted.push(child.name.clone());
            }
        }
        // The local half of the collapse: the child's parent pointer moves
        // to the merged layer's parent (usually the root — empty means
        // "compare against the default branch"). Without this the one-rule
        // keeps diffing the child against a branch time froze at merge.
        store.set_parent(&child.id, &merged_ws.parent_id)?;
    }
    Ok(retargeted)
}

/// Pull-latest down the stack (§2.5: "pull-latest in children when the
/// parent updates"). The parent's new commits are the child's base
/// reality — each layer merges its own base, conflicts surfacing as
/// inspector state exactly like a root pull. Recursive depth-first so a
/// conflicted layer doesn't leave its children merging stale bases.
///
/// Failures are collected, not thrown: a conflict in layer 2 is a state
/// the inspector reads, and layer 3 still deserves its attempt.
pub fn restack_cascade(store: &FleetStore, ws: &Workspace) -> Vec<(String, anyhow::Result<()>)> {
    let mut results = Vec::new();
    restack_recursive(store, ws, &mut results);
    results
}

fn restack_recursive(
    store: &FleetStore,
    ws: &Workspace,
    results: &mut Vec<(String, anyhow::Result<()>)>,
) {
    let outcome = (|| -> anyhow::Result<()> {
        let base = base_branch_for(store, ws)?;
        crate::ship::pull_latest(std::path::Path::new(&ws.path), &base)
    })();
    results.push((ws.name.clone(), outcome));
    if let Ok(children) = children_of(store, &ws.id) {
        for child in children {
            if child.status != crate::model::WorkspaceStatus::Archived {
                restack_recursive(store, &child, results);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Lane, WorkspaceKind, WorkspaceStatus};
    use crate::store::FleetStore;

    fn fixture() -> (FleetStore, crate::model::Repo) {
        let store = FleetStore::open_memory().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "opaline-stack-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&dir)
            .output()
            .unwrap();
        let repo = store.add_repo("r1", "testbed", &dir).unwrap();
        (store, repo)
    }

    fn ws(store: &FleetStore, repo_id: &str, name: &str, parent_id: &str) -> Workspace {
        let row = Workspace {
            id: format!("id-{name}"),
            repo_id: repo_id.into(),
            name: name.into(),
            kind: WorkspaceKind::Worktree,
            status: WorkspaceStatus::Ready,
            path: format!("/tmp/{name}"),
            branch: format!("opaline/{name}"),
            auto_branch: true,
            archived_commit: String::new(),
            lane: Lane::InProgress,
            pinned: false,
            unread: false,
            parent_id: parent_id.into(),
            port: 4100,
            created_at: 1,
            archived_at: 0,
        };
        store.insert_workspace(&row).unwrap();
        row
    }

    #[test]
    fn root_base_is_the_default_branch() {
        let (store, repo) = fixture();
        let root = ws(&store, &repo.id, "root", "");
        assert_eq!(base_branch_for(&store, &root).unwrap(), "main");
    }

    #[test]
    fn child_base_is_the_parent_branch() {
        let (store, repo) = fixture();
        let root = ws(&store, &repo.id, "root", "");
        let child = ws(&store, &repo.id, "child", &root.id);
        assert_eq!(base_branch_for(&store, &child).unwrap(), "opaline/root");
    }

    #[test]
    fn chain_walks_root_to_tip() {
        let (store, repo) = fixture();
        let root = ws(&store, &repo.id, "root", "");
        let mid = ws(&store, &repo.id, "mid", &root.id);
        let tip = ws(&store, &repo.id, "tip", &mid.id);
        let chain = chain_to_root(&store, &tip).unwrap();
        let names: Vec<&str> = chain.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, vec!["root", "mid", "tip"]);
    }

    #[test]
    fn tree_nests_children_in_creation_order() {
        let (store, repo) = fixture();
        let root = ws(&store, &repo.id, "root", "");
        let _a = ws(&store, &repo.id, "aaa-first", &root.id);
        let _b = ws(&store, &repo.id, "bbb-second", &root.id);
        let tree = stack_tree(&store, &root).unwrap();
        let shape: Vec<(&str, usize)> = tree.iter().map(|(w, d)| (w.name.as_str(), *d)).collect();
        assert_eq!(
            shape,
            vec![("root", 0), ("aaa-first", 1), ("bbb-second", 1)],
            "depth-first root→tip with indentation depth"
        );
    }

    #[test]
    fn missing_parent_is_an_error_not_a_hang() {
        let (store, repo) = fixture();
        let orphan = ws(&store, &repo.id, "orphan", "id-nonexistent");
        assert!(chain_to_root(&store, &orphan).is_err());
    }
}
