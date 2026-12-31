//! Ship actions (§2.4): the inspector reads the workspace's publication
//! state and offers the ONE next sensible action. Two execution natures,
//! kept honest about which is which:
//!
//! - **direct** — git or forge API calls made by the app itself: pull
//!   latest, merge, open-in-browser. Mechanical, synchronous, no judgment.
//! - **agent-dispatched** — template prompts sent into the workspace's
//!   session: commit&push, create PR prose, fix CI, resolve conflicts.
//!   Visible and steerable like any other work, because they ARE work.
//!
//! The purity split the project rules demand: `next_action` and the
//! prompt templates are pure logic with unit tests; the git/API execution
//! is verified live in the Helmor scenario.

use crate::forge::PrInfo;
use crate::git;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Everything the inspector knows about a workspace's path to merged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShipState {
    pub dirty: bool,
    pub conflicts: Vec<String>,
    /// Ahead/behind vs the upstream-tracking comparison point.
    pub ahead: u32,
    pub behind: u32,
    /// The branch has never been pushed — ahead counts vs the local base
    /// are a floor, not the truth.
    pub never_pushed: bool,
    pub pr: Option<PrInfo>,
    /// Not a git workspace at all (chat kind) — shipping is meaningless.
    pub shippable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShipAction {
    CommitPush,
    CreatePr,
    PullLatest,
    Merge,
    FixCi,
    ResolveConflicts,
    OpenPr,
}

impl ShipAction {
    pub fn label(self) -> &'static str {
        match self {
            ShipAction::CommitPush => "Commit & Push",
            ShipAction::CreatePr => "Create PR",
            ShipAction::PullLatest => "Pull Latest",
            ShipAction::Merge => "Merge",
            ShipAction::FixCi => "Fix CI",
            ShipAction::ResolveConflicts => "Resolve Conflicts",
            ShipAction::OpenPr => "Open PR",
        }
    }

    /// The nature distinction is part of the type — the UI executes them
    /// through entirely different machinery.
    pub fn agent_dispatched(self) -> bool {
        matches!(
            self,
            ShipAction::CommitPush | ShipAction::CreatePr | ShipAction::FixCi | ShipAction::ResolveConflicts
        )
    }
}

/// The inspector's brain: ordered precedence of what makes sense next.
/// Pure function — this is the piece worth getting exactly right, because
/// every ship button in the product is this function's answer.
///
/// Precedence reasoning:
/// 1. Conflicts block everything — nothing else can even be evaluated
///    honestly while the merge is half-done.
/// 2. Uncommitted or unpushed work must land on the branch before any
///    publication step means anything.
/// 3. Being behind the base is hygiene: pulling first prevents the
///    surprise-conflict-at-merge-time failure mode.
/// 4. Commits the base doesn't have need a PR to become reviewable.
/// 5. A red CI on an open PR asks for fixing before merging is sensible.
/// 6. Green and mergeable: merge. The end of the road.
pub fn next_action(state: &ShipState) -> Option<ShipAction> {
    if !state.shippable {
        return None;
    }
    if !state.conflicts.is_empty() {
        return Some(ShipAction::ResolveConflicts);
    }
    if state.dirty || (state.never_pushed && state.ahead > 0) {
        return Some(ShipAction::CommitPush);
    }
    if state.behind > 0 && state.pr.is_none() {
        return Some(ShipAction::PullLatest);
    }
    match &state.pr {
        None => {
            if state.ahead > 0 {
                Some(ShipAction::CreatePr)
            } else {
                // Nothing the base lacks — nothing to publish.
                None
            }
        }
        Some(pr) => {
            if pr.state != "open" {
                return None;
            }
            match pr.checks.as_str() {
                "failure" => Some(ShipAction::FixCi),
                // Empty is UNKNOWN — no CI configured, an API that would
                // not answer, a legacy system the rollup could not see.
                // Unknown is not green: the honest answer is the same
                // "wait" pending already carries, and the merge lane is
                // reserved for proven success — O8-30 exists because red
                // legacy CI used to merge through this exact arm.
                "success" => {
                    if state.ahead > 0 || state.never_pushed {
                        // Newer commits than the PR knows — push first.
                        Some(ShipAction::CommitPush)
                    } else {
                        Some(ShipAction::Merge)
                    }
                }
                _ => None, // pending: the honest answer is "wait"
            }
        }
    }
}

/// Read the workspace's real state. Git parts are local and cheap; the PR
/// part is the caller's problem (network, async) — this function is the
/// synchronous half, `ShipState::with_pr` completes the picture.
pub fn inspect_local(workspace_path: &Path, base_branch: &str) -> ShipState {
    let dirty = git::is_dirty(workspace_path);
    let conflicts = git::conflicted_files(workspace_path).unwrap_or_default();
    let (ahead, behind) = git::ahead_behind(workspace_path, base_branch).unwrap_or((0, 0));
    // A branch is never-pushed when it has no upstream configured.
    let never_pushed = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace_path)
        .args(["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"])
        .output()
        .map(|o| !o.status.success())
        .unwrap_or(true);
    ShipState {
        dirty,
        conflicts,
        ahead,
        behind,
        never_pushed,
        pr: None,
        shippable: true,
    }
}

// ── Template prompts for agent-dispatched actions ────────────────────
// The templates are the product's voice: precise about the mechanical
// parts, explicit about what requires judgment, honest about verification.

pub fn commit_push_prompt(branch: &str) -> String {
    format!(
        "Ship step: commit and push the work in this workspace.\n\n\
         Instructions:\n\
         1. Run `git status` and `git diff` to review all uncommitted changes.\n\
         2. Stage the workspace's work product: every modified tracked file and every untracked file the sessions \
         here produced. The workspace is the unit of isolation — its files ARE the work by definition, and whether \
         the content seems important is not your call to make. The exclusions are exactly these, nothing more: \
         `.opaline/` (tool-internal state, already git-excluded), files matched by .gitignore, dependency and build \
         output directories, and anything that looks like credentials or secrets.\n\
         3. Write a commit message that follows the repository's existing style — read `git log --oneline -10` first. \
         The message must say WHY, not WHAT.\n\
         4. Commit, then push the branch `{branch}` to origin with `git push -u origin {branch}`.\n\
         5. Report the commit SHA and confirm the push succeeded.\n\n\
         If there is nothing to commit, say so and stop. Do not create empty commits."
    )
}

pub fn create_pr_prompt(base: &str, head: &str) -> String {
    format!(
        "Ship step: open a pull request for this workspace's branch.\n\n\
         Instructions:\n\
         1. Make sure the branch is fully pushed: `git push -u origin {head}` — idempotent when already pushed.\n\
         2. Run `git log {base}..HEAD --oneline` and `git diff {base}...HEAD --stat` to understand what this branch changes.\n\
         3. Distill the changes into a PR title (imperative, under 70 chars) and body containing:\n\
            ## Summary — bullets of what and why.\n\
            ## Test plan — how the change is verified.\n\
            ## Evidence receipt — MANDATORY machine-checkable block:\n\
            - head SHA of the branch (from `git rev-parse HEAD`)\n\
            - test counts before/after the change: run the project's test command on the base commit \
            count pass/fail if feasible, then on this branch — report both counts honestly; \
            if the project has no tests or running them is infeasible, say exactly that instead of inventing numbers\n\
            - what you reviewed of the diff yourself (files read, behaviors traced)\n\
         4. Create the PR with: gh pr create --base {base} --head {head} --title \"<title>\" --body \"<body>\"\n\
         5. Report the PR URL.\n\n\
         If a PR already exists for this branch (check with `gh pr list --head {head}`), report its URL instead of creating a duplicate."
    )
}

pub fn resolve_conflicts_prompt(base: &str) -> String {
    format!(
        "Ship step: resolve the merge conflicts in this workspace.\n\n\
         Instructions:\n\
         1. Run `git status` and `git diff --name-only --diff-filter=U` to list conflicted files.\n\
         2. For each conflicted file: read it, understand both sides of every conflict marker, and resolve \
         by keeping the intent of BOTH changes wherever possible — never just pick one side blindly.\n\
         3. After editing, run the project's build or tests to verify the resolution compiles and passes.\n\
         4. `git add` each resolved file and complete the merge with `git commit` (the default merge message is fine).\n\
         5. Push the branch: `git push` — the resolution is worthless while it only exists locally.\n\
         6. Report what the conflicts were about and how you resolved them.\n\n\
         The merge in progress is against {base}. If no merge is in progress but conflicts exist, still resolve them and report."
    )
}

pub fn fix_ci_prompt(pr_url: &str) -> String {
    format!(
        "Ship step: fix the failing CI checks on this workspace's pull request.\n\n\
         Instructions:\n\
         1. Inspect the failures: gh pr checks {pr_url} — and pull the failing logs with `gh run view` as needed.\n\
         2. Reproduce the failure locally if possible (run the same command the CI runs).\n\
         3. Fix the root cause — never silence the check or weaken the test to make it pass.\n\
         4. Commit and push the fix; the checks re-run automatically.\n\
         5. Report what was failing and what you changed."
    )
}

// ── Direct execution paths ───────────────────────────────────────────

/// Pull Latest, the direct-git action: stash uncommitted work, merge the
/// base branch, restore the stash. Conflicts are not a failure of this
/// function — they are a state the inspector will read next, turning the
/// button into Resolve Conflicts, exactly as the doc describes.
pub fn pull_latest(workspace_path: &Path, base_branch: &str) -> anyhow::Result<()> {
    // Fetch first — without it `origin/main` is wherever it was at clone
    // time, and "pull latest" would merge a stale hallucination.
    let _ = run_git(workspace_path, &["fetch", "origin"]);
    let dirty = git::is_dirty(workspace_path);
    if dirty {
        run_git(workspace_path, &["stash", "push", "-m", "opaline-pull-latest"])?;
    }
    let merge = run_git(workspace_path, &["merge", base_branch]);
    if dirty {
        // Restore regardless of merge outcome — the user's uncommitted
        // work must never be hostage to a merge conflict.
        let _ = run_git(workspace_path, &["stash", "pop"]);
    }
    merge?;
    Ok(())
}

fn run_git(dir: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| anyhow::anyhow!("git: {e}"))?;
    if !output.status.success() {
        anyhow::bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(f: impl Fn(&mut ShipState)) -> ShipState {
        let mut s = ShipState { shippable: true, ..Default::default() };
        f(&mut s);
        s
    }

    fn pr(checks: &str) -> Option<PrInfo> {
        Some(PrInfo {
            number: 1,
            title: "t".into(),
            url: "u".into(),
            state: "open".into(),
            head_branch: "h".into(),
            base_branch: "main".into(),
            mergeable: Some(true),
            checks: checks.into(),
        })
    }

    #[test]
    fn conflicts_dominate_everything() {
        let s = state(|s| {
            s.conflicts = vec!["a.rs".into()];
            s.dirty = true;
            s.ahead = 3;
        });
        assert_eq!(next_action(&s), Some(ShipAction::ResolveConflicts));
    }

    #[test]
    fn dirty_means_commit_push() {
        let s = state(|s| s.dirty = true);
        assert_eq!(next_action(&s), Some(ShipAction::CommitPush));
    }

    #[test]
    fn unpushed_commits_mean_commit_push() {
        let s = state(|s| {
            s.ahead = 2;
            s.never_pushed = true;
        });
        assert_eq!(next_action(&s), Some(ShipAction::CommitPush));
    }

    #[test]
    fn pushed_ahead_without_pr_means_create() {
        let s = state(|s| {
            s.ahead = 2;
            s.never_pushed = false;
        });
        assert_eq!(next_action(&s), Some(ShipAction::CreatePr));
    }

    #[test]
    fn behind_without_pr_pulls_first() {
        let s = state(|s| {
            s.behind = 5;
        });
        assert_eq!(next_action(&s), Some(ShipAction::PullLatest));
    }

    #[test]
    fn failing_ci_means_fix() {
        let s = state(|s| s.pr = pr("failure"));
        assert_eq!(next_action(&s), Some(ShipAction::FixCi));
    }

    #[test]
    fn green_open_pr_means_merge() {
        let s = state(|s| s.pr = pr("success"));
        assert_eq!(next_action(&s), Some(ShipAction::Merge));
    }

    #[test]
    fn pending_ci_offers_nothing() {
        let s = state(|s| s.pr = pr("pending"));
        assert_eq!(next_action(&s), None, "the honest answer is wait");
    }

    #[test]
    fn unknown_ci_offers_nothing_either() {
        // O8-30 regression lock: empty checks mean UNKNOWN — no CI
        // configured, or a legacy system the rollup cannot see — and
        // unknown merged as green through this exact arm before the fix.
        let s = state(|s| s.pr = pr(""));
        assert_eq!(next_action(&s), None, "unknown is never green — it is the same wait pending carries");
    }

    #[test]
    fn clean_nothing_ahead_is_silence() {
        let s = state(|_| {});
        assert_eq!(next_action(&s), None);
    }

    #[test]
    fn unshippable_is_silence() {
        let mut s = state(|_| {});
        s.shippable = false;
        s.dirty = true;
        assert_eq!(next_action(&s), None);
    }

    #[test]
    fn prompts_carry_the_facts() {
        let p = commit_push_prompt("opaline/fix-auth");
        assert!(p.contains("opaline/fix-auth"));
        assert!(p.contains("WHY"));
        let pr = create_pr_prompt("main", "opaline/fix-auth");
        assert!(pr.contains("--base main"));
        assert!(pr.contains("distill") || pr.contains("Distill"));
        let rc = resolve_conflicts_prompt("main");
        assert!(rc.contains("both sides"));
    }
}
