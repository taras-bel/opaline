//! Fleet commands of the CLI (§2.9): repo/workspace registry management,
//! ship-state inspection, and headless dispatch — the exact surface the
//! Helmor verification scenario repeats through. Every command honors
//! `--json` because the fleet is meant to be scripted, by humans and by
//! other agents alike.

use anyhow::Context;
use opaline_fleet::lifecycle;
use opaline_fleet::ship::{self, ShipAction};
use opaline_fleet::store::{default_fleet_dir, default_workspaces_root, FleetStore};
use opaline_fleet::WorkspaceKind;
use std::path::PathBuf;

pub fn open_fleet() -> anyhow::Result<(FleetStore, PathBuf)> {
    let dir = std::env::var("OPALINE_FLEET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_fleet_dir());
    let root = std::env::var("OPALINE_FLEET_DIR")
        .map(|d| PathBuf::from(d).join("workspaces"))
        .unwrap_or_else(|_| default_workspaces_root());
    Ok((FleetStore::open(&dir)?, root))
}

/// Parse the `repo/workspace` addressing the doc specifies. Repo names and
/// workspace names are unique within their scope by construction.
pub fn resolve(fleet: &FleetStore, address: &str) -> anyhow::Result<opaline_fleet::Workspace> {
    let (repo_name, ws_name) = address
        .split_once('/')
        .context("addressing is repo-name/workspace-name")?;
    let repos = fleet.repos()?;
    let repo = repos
        .iter()
        .find(|r| r.name == repo_name || r.id == repo_name)
        .ok_or_else(|| anyhow::anyhow!("unknown repo {repo_name}"))?;
    fleet
        .workspace_by_name(&repo.id, ws_name)?
        .ok_or_else(|| anyhow::anyhow!("unknown workspace {address}"))
}

pub fn repo_add(path: &PathBuf, json: bool) -> anyhow::Result<()> {
    let (fleet, _) = open_fleet()?;
    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
    if !opaline_fleet::git::is_repo(&canonical) {
        anyhow::bail!("{} is not a git repository", canonical.display());
    }
    let name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_string();
    let id = format!("repo-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos());
    let repo = fleet.add_repo(&id, &name, &canonical)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&repo)?);
    } else {
        println!("repo '{}' registered (forge: {})", repo.name, if repo.forge.is_empty() { "none" } else { &repo.forge });
    }
    Ok(())
}

pub fn repo_list(json: bool) -> anyhow::Result<()> {
    let (fleet, _) = open_fleet()?;
    let repos = fleet.repos()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&repos)?);
    } else {
        for r in repos {
            println!("{:<20} {} ({})", r.name, r.path, if r.forge.is_empty() { "no forge" } else { &r.forge_slug });
        }
    }
    Ok(())
}

pub fn workspace_new(repo_name: &str, name: &str, kind_str: &str, parent_name: Option<&str>, json: bool) -> anyhow::Result<()> {
    let (fleet, root) = open_fleet()?;
    let repos = fleet.repos()?;
    let repo = repos
        .iter()
        .find(|r| r.name == repo_name || r.id == repo_name)
        .ok_or_else(|| anyhow::anyhow!("unknown repo {repo_name}"))?;
    let kind = WorkspaceKind::parse(kind_str).unwrap_or(WorkspaceKind::Worktree);
    // Stacked creation: the parent is addressed by name within the same
    // repo — cross-repo stacks are rejected at the lifecycle boundary.
    let parent = match parent_name {
        Some(pname) => Some(
            fleet
                .workspace_by_name(&repo.id, pname)?
                .ok_or_else(|| anyhow::anyhow!("unknown parent workspace {repo_name}/{pname}"))?,
        ),
        None => None,
    };
    if parent.is_some() && kind != WorkspaceKind::Worktree {
        anyhow::bail!("only worktree workspaces can join a stack");
    }
    match kind {
        WorkspaceKind::Worktree => {
            // CLI is a synchronous context — create and provision inline,
            // so the command exits when the workspace is actually usable.
            let created = lifecycle::create_worktree_workspace(&fleet, &repo.id, name, &root, parent.as_ref())?;
            lifecycle::provision_blocking(&fleet, &created.workspace.id)?;
            let ws = fleet.workspace(&created.workspace.id)?.context("workspace vanished")?;
            if json {
                println!("{}", serde_json::to_string_pretty(&ws)?);
            } else {
                let stacked = parent.map(|p| format!(" stacked on {}", p.branch)).unwrap_or_default();
                println!("workspace {}/{} ready at {} (branch {}, port {}){}", repo.name, name, ws.path, ws.branch, ws.port, stacked);
            }
        }
        _ => anyhow::bail!("only worktree creation is wired in the CLI so far"),
    }
    Ok(())
}

/// `opaline workspace stack`: the chain containing the addressed layer,
/// root→tip with indentation — the CLI mirror of the sidebar's nesting.
pub fn workspace_stack(address: &str, json: bool) -> anyhow::Result<()> {
    let (fleet, _) = open_fleet()?;
    let ws = resolve(&fleet, address)?;
    let tree = opaline_fleet::stack::stack_tree(&fleet, &ws)?;
    if json {
        let rows: Vec<serde_json::Value> = tree
            .iter()
            .map(|(w, depth)| {
                serde_json::json!({
                    "name": w.name,
                    "branch": w.branch,
                    "depth": depth,
                    "status": w.status.name(),
                    "here": w.id == ws.id,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        for (w, depth) in &tree {
            let marker = if w.id == ws.id { " ←" } else { "" };
            println!("{:indent$}{}{}", "", w.name, marker, indent = depth * 2);
        }
    }
    Ok(())
}

/// `opaline workspace restack`: pull-latest cascading down from the
/// addressed layer. Conflicts are reported per layer, not thrown — a
/// conflicted layer is inspector state, and the rest of the stack still
/// deserves its merge attempt.
pub fn workspace_restack(address: &str, json: bool) -> anyhow::Result<()> {
    let (fleet, _) = open_fleet()?;
    let ws = resolve(&fleet, address)?;
    let results = opaline_fleet::stack::restack_cascade(&fleet, &ws);
    let rows: Vec<serde_json::Value> = results
        .iter()
        .map(|(name, outcome)| {
            serde_json::json!({
                "workspace": name,
                "ok": outcome.is_ok(),
                "detail": outcome.as_ref().err().map(|e| format!("{e:#}")).unwrap_or_default(),
            })
        })
        .collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        for row in &rows {
            let mark = if row["ok"].as_bool().unwrap() { "ok" } else { "CONFLICT/failed" };
            println!("{mark:>16} {}", row["workspace"].as_str().unwrap());
        }
    }
    // Conflicts are not command failures: pull-latest treats them as
    // inspector state by design, so the cascade reporting them is a
    // truthful success. Hard git errors ride inside the per-layer detail.
    Ok(())
}

pub fn workspace_list(json: bool) -> anyhow::Result<()> {
    let (fleet, _) = open_fleet()?;
    let workspaces = fleet.workspaces()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&workspaces)?);
    } else {
        for w in workspaces {
            println!(
                "{:<20} {:<10} {:<10} {} {}",
                w.name,
                w.kind.name(),
                w.status.name(),
                w.branch,
                if w.archived_at > 0 { "(archived)" } else { "" }
            );
        }
    }
    Ok(())
}

pub async fn workspace_status(address: &str, json: bool) -> anyhow::Result<()> {
    let (fleet, _) = open_fleet()?;
    let ws = resolve(&fleet, address)?;
    let repo = fleet.repo(&ws.repo_id)?.context("repo row missing")?;
    let path = PathBuf::from(&ws.path);
    let base = opaline_fleet::stack::comparison_ref(&fleet, &ws)?;
    let state = ship::inspect_local(&path, &base);
    let mut state = state;
    state.shippable = ws.kind != WorkspaceKind::Chat && path.exists();
    // PR half — the network part, best-effort as everywhere in the fleet.
    if let Some(forge) = opaline_fleet::forge::forge_for(&repo) {
        if let Ok(Some(pr)) = forge.find_pr(&ws.branch).await {
            state.pr = Some(pr);
        }
    }
    let action = ship::next_action(&state);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "workspace": ws.name,
                "branch": ws.branch,
                "state": state,
                "next_action": action.map(|a| a.label()),
            }))?
        );
    } else {
        println!("{} ({}):", ws.name, ws.branch);
        println!("  dirty={} ahead={} behind={} conflicts={}", state.dirty, state.ahead, state.behind, state.conflicts.len());
        if let Some(pr) = &state.pr {
            println!("  PR #{} {} — checks: {}", pr.number, pr.url, if pr.checks.is_empty() { "unknown" } else { &pr.checks });
        }
        match action {
            Some(a) => println!("  next: {}", a.label()),
            None => println!("  next: —"),
        }
    }
    Ok(())
}

pub fn workspace_archive(address: &str, json: bool) -> anyhow::Result<()> {
    let (fleet, _) = open_fleet()?;
    let ws = resolve(&fleet, address)?;
    lifecycle::archive_blocking(&fleet, &ws.id)?;
    let after = fleet.workspace(&ws.id)?.context("workspace vanished")?;
    if json {
        println!("{}", serde_json::to_string_pretty(&after)?);
    } else {
        println!("archived {} at commit {}", ws.name, &after.archived_commit[..after.archived_commit.len().min(8)]);
    }
    Ok(())
}

pub fn workspace_restore(address: &str, json: bool) -> anyhow::Result<()> {
    let (fleet, root) = open_fleet()?;
    let ws = resolve(&fleet, address)?;
    lifecycle::restore_blocking(&fleet, &ws.id, &root)?;
    if json {
        let after = fleet.workspace(&ws.id)?.context("workspace vanished")?;
        println!("{}", serde_json::to_string_pretty(&after)?);
    } else {
        println!("restored {}", ws.name);
    }
    Ok(())
}

/// The direct ship actions a script can fire without any GUI. Agent-
/// dispatched ones need a live session — `opaline send` is their vehicle,
/// so this command covers only the mechanical direct half honestly.
pub async fn workspace_run_action(address: &str, action_str: &str, json: bool) -> anyhow::Result<()> {
    let (fleet, _) = open_fleet()?;
    let ws = resolve(&fleet, address)?;
    let repo = fleet.repo(&ws.repo_id)?.context("repo row missing")?;
    let path = PathBuf::from(&ws.path);
    match action_str {
        "pull-latest" => {
            let base = opaline_fleet::stack::comparison_ref(&fleet, &ws)?;
            ship::pull_latest(&path, &base)?;
            report(json, "pulled", &ws)
        }
        "merge" => {
            {
                let forge = opaline_fleet::forge::forge_for(&repo)
                    .ok_or_else(|| anyhow::anyhow!("no forge/token for this repo"))?;
                let pr = forge
                    .find_pr(&ws.branch)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("no open PR for {}", ws.branch))?;
                // GitHub computes mergeability asynchronously after pushes —
                // a fresh resolution push makes the first merge attempt hit
                // a stale "not mergeable". Retry briefly: the state is real,
                // the lag is not a verdict.
                let mut last_err = anyhow::anyhow!("unreachable");
                let mut merged = false;
                for attempt in 0..5 {
                    match forge.merge_pr(pr.number, "").await {
                        Ok(()) => {
                            merged = true;
                            break;
                        }
                        Err(e) => {
                            last_err = e;
                            if attempt < 4 {
                                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                            }
                        }
                    }
                }
                if !merged {
                    return Err(last_err);
                }
                // Stack collapse (§2.5): children of the merged layer move
                // their PRs onto the merged PR's base and their parent
                // pointers with them — merge bottom-up keeps every open
                // layer honest without a single rebase.
                let retargeted = opaline_fleet::stack::retarget_children_after_merge(
                    &fleet, &ws, &pr.base_branch, forge.as_ref(),
                )
                .await?;
                if !retargeted.is_empty() {
                    eprintln!("stack retargeted onto {}: {}", pr.base_branch, retargeted.join(", "));
                }
            }
            // Reflection BEFORE archive (§3.3): the archive is the
            // workspace's death — whatever its sessions learned must cross
            // into the repo vault now or never. Best-effort by design: a
            // reflection failure warns but never blocks the archive,
            // because memory is an enhancement, not a gate. One turn per
            // workspace lifetime is the honest token cost of a fleet that
            // learns.
            if repo.archive_on_merge {
                let addr = format!("{}/{}", repo.name, ws.name);
                match crate::reflect(&addr, None, &opaline_core::permission::PermissionMode::Auto, true).await {
                    Ok(()) => eprintln!("[reflect] session distilled into the vault before archiving"),
                    Err(e) => eprintln!("[reflect] archive-time reflection skipped: {e:#}"),
                }
            }
            // Archive-on-merge: the workspace's work is published — it
            // shelves itself per the repo's automation setting.
            let archived = lifecycle::archive_after_merge_if_enabled(&fleet, &ws.id)?;
            report(json, if archived { "merged+archived" } else { "merged" }, &ws)
        }
        other => anyhow::bail!(
            "unknown or agent-dispatched action '{other}' — direct actions: pull-latest, merge; \
             agent-dispatched actions run through `opaline send` with the ship prompt templates"
        ),
    }
}

fn report(json: bool, what: &str, ws: &opaline_fleet::Workspace) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "done": what, "workspace": ws.name }))?);
    } else {
        println!("{}: {}", what, ws.name);
    }
    Ok(())
}

/// Parse a ship action name the way run-action and the scenario need it.
pub fn parse_action(s: &str) -> Option<ShipAction> {
    match s {
        "commit-push" => Some(ShipAction::CommitPush),
        "create-pr" => Some(ShipAction::CreatePr),
        "pull-latest" => Some(ShipAction::PullLatest),
        "merge" => Some(ShipAction::Merge),
        "fix-ci" => Some(ShipAction::FixCi),
        "resolve-conflicts" => Some(ShipAction::ResolveConflicts),
        "open-pr" => Some(ShipAction::OpenPr),
        _ => None,
    }
}
