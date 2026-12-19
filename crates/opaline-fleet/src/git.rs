//! Git operations via the `git` CLI. No bindings library: the CLI is the
//! interface every git installation already honors (worktrees, hooks,
//! credential helpers), and shelling out is what the rest of the ecosystem
//! does. Every function takes explicit paths — no ambient cwd tricks.

use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| anyhow::anyhow!("git not runnable: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn is_repo(path: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--git-dir"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The repository's principal branch — the base workspaces fork from and
/// PRs target. Priority matters: the remote's HEAD is the forge's own
/// answer; main/master by existence is the convention; the currently
/// checked-out HEAD is ONLY the last fallback — reading it first meant a
/// repo registered while the user sat on a feature branch treated that
/// branch as the base forever, which silently zeroed every ahead/behind
/// comparison the ship inspector makes.
pub fn default_branch(repo: &Path) -> Option<String> {
    if let Ok(remote_head) = git(repo, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        let stripped = remote_head.trim_start_matches("origin/").to_string();
        if !stripped.is_empty() {
            return Some(stripped);
        }
    }
    for candidate in ["main", "master", "trunk", "develop"] {
        if git(repo, &["rev-parse", "--verify", candidate]).is_ok() {
            return Some(candidate.to_string());
        }
    }
    if let Ok(short) = git(repo, &["symbolic-ref", "--short", "HEAD"]) {
        if !short.is_empty() {
            return Some(short);
        }
    }
    None
}

/// Forge detection from the remote URL — the ship actions' whole sense of
/// what they're talking to. Returns (forge, api_base, owner/repo slug).
pub fn detect_forge(repo: &Path) -> Option<(String, String, String)> {
    let url = git(repo, &["config", "--get", "remote.origin.url"]).ok()?;
    parse_forge_url(&url)
}

/// Parse a git remote URL into (forge, api base, slug). Handles https and
/// ssh forms for github.com and gitlab.com; self-hosted instances are the
/// user's to configure — we detect only what we can know.
pub fn parse_forge_url(url: &str) -> Option<(String, String, String)> {
    let normalized = url.trim().trim_end_matches(".git");
    // ssh form: git@github.com:owner/repo
    let host_path = if let Some(rest) = normalized.strip_prefix("git@") {
        rest.replacen(':', "/", 1)
    } else if let Some(rest) = normalized.strip_prefix("https://") {
        rest.to_string()
    } else if let Some(rest) = normalized.strip_prefix("http://") {
        rest.to_string()
    } else if let Some(rest) = normalized.strip_prefix("ssh://git@") {
        rest.replacen(':', "/", 1)
    } else {
        return None;
    };
    let mut parts = host_path.splitn(2, '/');
    let host = parts.next()?.to_lowercase();
    let path = parts.next()?.trim_matches('/').to_string();
    if path.is_empty() {
        return None;
    }
    match host.as_str() {
        "github.com" | "www.github.com" => Some(("github".into(), "https://api.github.com".into(), path)),
        "gitlab.com" | "www.gitlab.com" => Some(("gitlab".into(), "https://gitlab.com/api/v4".into(), path)),
        _ => None,
    }
}

pub fn head_commit(dir: &Path) -> anyhow::Result<String> {
    git(dir, &["rev-parse", "HEAD"])
}

/// `git worktree add <path> -b <branch> <base>` — the creation primitive.
/// Shared object store makes this cheap; separate working files make it
/// safe, which is the fleet's founding bargain.
pub fn worktree_add(repo: &Path, path: &Path, branch: &str, base: &str) -> anyhow::Result<()> {
    git(
        repo,
        &[
            "worktree",
            "add",
            &path.display().to_string(),
            "-b",
            branch,
            base,
        ],
    )?;
    Ok(())
}

/// Attach a worktree at an existing commit with a NEW branch — restore's
/// path, since the original branch may have been deleted on archive.
pub fn worktree_add_at(repo: &Path, path: &Path, branch: &str, commit: &str) -> anyhow::Result<()> {
    worktree_add(repo, path, branch, commit)
}

pub fn worktree_remove(repo: &Path, path: &Path) -> anyhow::Result<()> {
    // --force: the workspace routinely holds agent-made uncommitted changes
    // at archive time; the safety is the recorded commit, not a clean tree.
    git(repo, &["worktree", "remove", "--force", &path.display().to_string()])?;
    Ok(())
}

pub fn branch_delete(repo: &Path, branch: &str) -> anyhow::Result<()> {
    // -D not -d: squash-merged or never-merged branches both count as done
    // work when the user archives them; git's merged-check would refuse.
    git(repo, &["branch", "-D", branch])?;
    Ok(())
}

/// Ahead/behind counts vs upstream or the default branch — the ship
/// state's raw material. Returns (ahead, behind); missing upstream counts
/// as all-ahead, which is the honest answer for a never-pushed branch.
pub fn ahead_behind(dir: &Path, base: &str) -> anyhow::Result<(u32, u32)> {
    let out = git(dir, &["rev-list", "--left-right", "--count", &format!("{base}...HEAD")])?;
    let mut parts = out.split_whitespace();
    let behind: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let ahead: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    Ok((ahead, behind))
}

/// True when the worktree has uncommitted changes — commit-and-push's
/// precondition check, and the control tower's dirty marker.
pub fn is_dirty(dir: &Path) -> bool {
    git(dir, &["status", "--porcelain"]).map(|s| !s.is_empty()).unwrap_or(false)
}

/// Files in merge-conflict right now — resolve-conflicts' input.
pub fn conflicted_files(dir: &Path) -> anyhow::Result<Vec<String>> {
    let out = git(dir, &["diff", "--name-only", "--diff-filter=U"])?;
    Ok(out.lines().map(|s| s.to_string()).filter(|s| !s.is_empty()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_urls() {
        let (forge, api, slug) = parse_forge_url("git@github.com:owner/repo.git").unwrap();
        assert_eq!(forge, "github");
        assert_eq!(api, "https://api.github.com");
        assert_eq!(slug, "owner/repo");

        let (_, _, slug2) = parse_forge_url("https://github.com/owner/repo").unwrap();
        assert_eq!(slug2, "owner/repo");

        let (forge3, _, _) = parse_forge_url("git@gitlab.com:group/sub/proj.git").unwrap();
        assert_eq!(forge3, "gitlab");
    }

    #[test]
    fn rejects_non_forge_urls() {
        assert!(parse_forge_url("git@bitbucket.org:x/y.git").is_none());
        assert!(parse_forge_url("not-a-url").is_none());
    }
}
