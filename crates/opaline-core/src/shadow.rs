//! Shadow-git checkpoints (O5-05): snapshots of the whole working tree —
//! including mutations made through `shell`, which the edit journal can
//! never see — inside an isolated GIT_DIR that never touches the user's
//! own `.git`. The user repository's HEAD, index, refs, hooks and config
//! are not read for behavior and never written at all: the shadow runs
//! with system/global config neutralized, an empty hooks path, and its
//! own clean repo config, so nothing user-side executes or leaks into a
//! checkpoint.
//!
//! The design constraints that shape everything below:
//! - byte-exact restore is the entire point — autocrlf is pinned off and
//!   roundtrips are pinned by test, because a checkpoint that cannot
//!   reproduce bytes is not a checkpoint but a rumor of one;
//! - size hygiene is honest, never silent: a tree too broad or too fat
//!   to snapshot yields `skipped-too-large` in the turn metadata, not a
//!   dead turn and not a lie;
//! - the user's pre-existing dirty tree is part of the snapshot's initial
//!   state by design — rewind must never reset work the agent did not do.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Internal exclusions on top of the workspace's own .gitignore: build
/// output, dependency vendors, and opaline's own state — the shadow dir
/// lives under `.opaline`, so without this the snapshot would try to eat
/// itself.
const INTERNAL_EXCLUDE: &str = ".opaline/\ntarget/\nnode_modules/\n";

/// Hygiene thresholds — spec defaults. Tunable through
/// `checkpoints.max_untracked` / `checkpoints.max_total_mb` /
/// `checkpoints.max_single_mb` in `~/.opaline/config.json`, because a
/// monorepo and a tiny script project honestly differ in what "too
/// broad" means; zero or absent means the default.
const DEFAULT_MAX_UNTRACKED_COUNT: usize = 5000;
const DEFAULT_MAX_UNTRACKED_TOTAL_BYTES: u64 = 50 * 1024 * 1024;
const DEFAULT_MAX_SINGLE_UNTRACKED_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct HygieneLimits {
    pub max_untracked: usize,
    pub max_total_bytes: u64,
    pub max_single_bytes: u64,
}

impl Default for HygieneLimits {
    fn default() -> Self {
        HygieneLimits {
            max_untracked: DEFAULT_MAX_UNTRACKED_COUNT,
            max_total_bytes: DEFAULT_MAX_UNTRACKED_TOTAL_BYTES,
            max_single_bytes: DEFAULT_MAX_SINGLE_UNTRACKED_BYTES,
        }
    }
}

/// User-configured limits, defaults wherever the config is absent,
/// malformed or zero — a broken config must never silently disable the
/// hygiene that keeps gigabytes out of the object store.
pub fn hygiene_limits_from_user_config() -> HygieneLimits {
    let mut limits = HygieneLimits::default();
    let Some(text) = std::fs::read_to_string(crate::config::config_dir().join("config.json")).ok() else {
        return limits;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return limits;
    };
    let Some(ck) = json.get("checkpoints") else {
        return limits;
    };
    if let Some(n) = ck.get("max_untracked").and_then(serde_json::Value::as_u64) {
        if n > 0 {
            limits.max_untracked = n as usize;
        }
    }
    if let Some(n) = ck.get("max_total_mb").and_then(serde_json::Value::as_u64) {
        if n > 0 {
            limits.max_total_bytes = n * 1024 * 1024;
        }
    }
    if let Some(n) = ck.get("max_single_mb").and_then(serde_json::Value::as_u64) {
        if n > 0 {
            limits.max_single_bytes = n * 1024 * 1024;
        }
    }
    limits
}

pub struct ShadowGit {
    git_dir: PathBuf,
    work_tree: PathBuf,
    limits: HygieneLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointOutcome {
    /// A new commit exists in the shadow graph.
    Committed { hash: String },
    /// The tree is byte-identical to the previous checkpoint — the hash
    /// of that earlier commit is reused, no noise nodes are written.
    Unchanged { hash: String },
    /// Hygiene limit exceeded — the honest status that lands in turn
    /// metadata. Never an error: the agent's work continues, it simply
    /// is not rewindable this turn.
    SkippedTooLarge { reason: String },
    /// git itself failed (missing binary, corrupt objects). Also honest,
    /// also never fatal to the turn.
    Failed { error: String },
}

impl ShadowGit {
    pub fn for_workspace(workspace: &Path) -> Self {
        ShadowGit {
            git_dir: workspace.join(".opaline").join("checkpoints.git"),
            work_tree: workspace.to_path_buf(),
            limits: hygiene_limits_from_user_config(),
        }
    }

    /// Explicit limits for tests and callers that must not depend on the
    /// user config universe.
    pub fn with_limits(mut self, limits: HygieneLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// A git invocation fully isolated from the user's configuration
    /// universe: no system config, an empty file standing in for the
    /// global one, an empty hooks directory (a plain `/dev/null` path is
    /// a unixism — the empty dir is portable), autocrlf pinned off,
    /// identity supplied inline so user trust config is never needed.
    /// Plumbing only — porcelain behavior differences across git
    /// versions stop mattering.
    fn git(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.empty_config_path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", &self.work_tree)
            .arg("-c")
            .arg(format!("core.hooksPath={}", self.git_dir.join("empty-hooks").display()))
            .arg("-c")
            .arg("core.autocrlf=false")
            .arg("-c")
            .arg("user.name=opaline-shadow")
            .arg("-c")
            .arg("user.email=opaline-shadow@localhost")
            .current_dir(&self.work_tree);
        cmd
    }

    fn empty_config_path(&self) -> PathBuf {
        self.git_dir.join("empty-global-config")
    }

    /// The init-time invocation: `git init` rejects a work-tree env outright
    /// (the pairing is meaningless while creating the object store), so the
    /// init path runs without it. Everything post-init uses `git()`.
    fn git_init_cmd(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.empty_config_path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_DIR", &self.git_dir)
            .env_remove("GIT_WORK_TREE")
            .arg("-c")
            .arg("user.name=opaline-shadow")
            .arg("-c")
            .arg("user.email=opaline-shadow@localhost");
        cmd
    }

    /// Idempotent init: bare object store, internal excludes, HEAD on a
    /// private branch. Bare because the work tree is always external —
    /// the shadow never pretends to own a checkout.
    pub fn init(&self) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.git_dir)?;
        std::fs::write(self.empty_config_path(), "")?;
        std::fs::create_dir_all(self.git_dir.join("empty-hooks"))?;
        if self.git_dir.join("HEAD").exists() {
            return Ok(());
        }
        let out = self.git_init_cmd().args(["init", "--bare", "--initial-branch=shadow"]).output()?;
        if !out.status.success() {
            // older gits lack --initial-branch; fall back and fix HEAD up
            let out = self.git_init_cmd().args(["init", "--bare"]).output()?;
            if !out.status.success() {
                anyhow::bail!("git init failed: {}", String::from_utf8_lossy(&out.stderr));
            }
            let sym = self.git_init_cmd().args(["symbolic-ref", "HEAD", "refs/heads/shadow"]).output()?;
            if !sym.status.success() {
                anyhow::bail!("symbolic-ref failed: {}", String::from_utf8_lossy(&sym.stderr));
            }
        }
        std::fs::create_dir_all(self.git_dir.join("info"))?;
        std::fs::write(self.git_dir.join("info").join("exclude"), INTERNAL_EXCLUDE)?;
        Ok(())
    }

    fn run(&self, args: &[&str]) -> anyhow::Result<std::process::Output> {
        Ok(self.git().args(args).output()?)
    }

    pub fn head(&self) -> Option<String> {
        let out = self.run(&["rev-parse", "refs/heads/shadow"]).ok()?;
        if out.status.success() {
            let h = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if h.is_empty() { None } else { Some(h) }
        } else {
            None
        }
    }

    /// The hygiene gate: count and weigh the untracked set git would add.
    /// `--exclude-standard` here reads only the workspace .gitignore chain
    /// plus the shadow's own info/exclude — user-level excludesFiles are
    /// unreachable behind the neutralized configs, by design.
    fn hygiene_check(&self) -> Result<(), String> {
        let out = self
            .run(&["ls-files", "--others", "--exclude-standard", "-z"])
            .map_err(|e| format!("untracked scan failed to launch: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "untracked scan failed: {}",
                String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>()
            ));
        }
        let mut count = 0usize;
        let mut total = 0u64;
        for raw in out.stdout.split(|b| *b == 0) {
            if raw.is_empty() {
                continue;
            }
            count += 1;
            if count > self.limits.max_untracked {
                return Err(format!("too broad: more than {} untracked files", self.limits.max_untracked));
            }
            let path = self.work_tree.join(String::from_utf8_lossy(raw).as_ref());
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if size > self.limits.max_single_bytes {
                return Err(format!(
                    "single untracked file exceeds {} bytes: {} ({} bytes)",
                    self.limits.max_single_bytes,
                    String::from_utf8_lossy(raw),
                    size
                ));
            }
            total += size;
            if total > self.limits.max_total_bytes {
                return Err(format!("untracked total exceeds {} bytes", self.limits.max_total_bytes));
            }
        }
        Ok(())
    }

    /// Snapshot the work tree. Never fails the caller's workflow — every
    /// outcome is data.
    pub fn checkpoint(&self, label: &str) -> CheckpointOutcome {
        if let Err(e) = self.init() {
            return CheckpointOutcome::Failed { error: format!("init: {e:#}") };
        }
        if let Err(reason) = self.hygiene_check() {
            return CheckpointOutcome::SkippedTooLarge { reason };
        }
        match self.run(&["add", "-A"]) {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                return CheckpointOutcome::Failed {
                    error: format!("add: {}", String::from_utf8_lossy(&o.stderr).chars().take(300).collect::<String>()),
                }
            }
            Err(e) => return CheckpointOutcome::Failed { error: format!("add launch: {e}") },
        }
        let tree = match self.run(&["write-tree"]) {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            Ok(o) => return CheckpointOutcome::Failed { error: format!("write-tree: {}", String::from_utf8_lossy(&o.stderr)) },
            Err(e) => return CheckpointOutcome::Failed { error: format!("write-tree launch: {e}") },
        };
        let head = self.head();
        if let Some(h) = &head {
            if let Ok(o) = self.run(&["rev-parse", "refs/heads/shadow^{tree}"]) {
                if o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == tree {
                    return CheckpointOutcome::Unchanged { hash: h.clone() };
                }
            }
        }
        let mut commit_args: Vec<&str> = vec!["commit-tree", tree.as_str()];
        let parent;
        if let Some(h) = &head {
            parent = h.clone();
            commit_args.push("-p");
            commit_args.push(&parent);
        }
        commit_args.push("-m");
        commit_args.push(label);
        let commit = match self.run(&commit_args) {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            Ok(o) => return CheckpointOutcome::Failed { error: format!("commit-tree: {}", String::from_utf8_lossy(&o.stderr)) },
            Err(e) => return CheckpointOutcome::Failed { error: format!("commit-tree launch: {e}") },
        };
        match self.run(&["update-ref", "refs/heads/shadow", &commit]) {
            Ok(o) if o.status.success() => CheckpointOutcome::Committed { hash: commit },
            Ok(o) => CheckpointOutcome::Failed { error: format!("update-ref: {}", String::from_utf8_lossy(&o.stderr)) },
            Err(e) => CheckpointOutcome::Failed { error: format!("update-ref launch: {e}") },
        }
    }

    /// The net-diff between two checkpoints — the honest answer to "what
    /// did this turn actually change", including shell mutations, new
    /// files and deletions. Paths and statuses only — blob contents never
    /// load into memory unbounded here.
    pub fn diff_status(&self, from: &str, to: &str) -> anyhow::Result<Vec<(char, String)>> {
        let out = self.run(&["diff", "--name-status", "-z", from, to])?;
        if !out.status.success() {
            anyhow::bail!("diff failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        let mut parts = out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty());
        let mut rows = Vec::new();
        while let Some(status) = parts.next() {
            let letter = status.first().copied().unwrap_or(b'?') as char;
            let path = parts.next().map(|p| String::from_utf8_lossy(p).to_string()).unwrap_or_default();
            rows.push((letter, path));
        }
        Ok(rows)
    }

    /// Bytes of one file at a checkpoint — restore reads through the
    /// object store, never through a checkout, so no filter or attribute
    /// machinery gets a vote twice.
    pub fn show_file(&self, commit: &str, path: &str) -> anyhow::Result<Vec<u8>> {
        let spec = format!("{commit}:{path}");
        let out = self.run(&["show", &spec])?;
        if !out.status.success() {
            anyhow::bail!(
                "no such blob: {}",
                String::from_utf8_lossy(&out.stderr).chars().take(160).collect::<String>()
            );
        }
        Ok(out.stdout)
    }

    /// Full path listing of a checkpoint tree — rewind's universe of what
    /// should exist.
    pub fn ls_tree(&self, commit: &str) -> anyhow::Result<Vec<String>> {
        let out = self.run(&["ls-tree", "-r", "--name-only", "-z", commit])?;
        if !out.status.success() {
            anyhow::bail!("ls-tree failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).to_string())
            .collect())
    }
}

/// What a rewind WOULD do — the explicit overwrite/delete list the spec
/// demands a human confirm before anything destructive happens. Computed
/// purely; nothing is written by planning.
#[derive(Debug, Default)]
pub struct RewindPlan {
    /// Files whose current bytes will be replaced by the pre-turn state
    /// (modified during the turn, or deleted during the turn and now
    /// restored).
    pub overwrite: Vec<String>,
    /// Files the turn created that rewind will remove.
    pub delete: Vec<String>,
    /// Currency violations: current bytes match neither the pre-state nor
    /// the post-turn state — hands other than the turn's touched them.
    /// Never overwritten silently; the surface either skips them or
    /// demands explicit force.
    pub conflicts: Vec<String>,
}

impl RewindPlan {
    pub fn is_noop(&self) -> bool {
        self.overwrite.is_empty() && self.delete.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct RewindOutcome {
    pub restored: Vec<String>,
    pub deleted: Vec<String>,
    pub conflicts: Vec<String>,
    pub forced: Vec<String>,
}

impl ShadowGit {
    /// Three-way currency analysis. `post` is the currency anchor: a file
    /// is safely rewindable exactly when its current bytes equal what the
    /// turn left behind — anything else means outside hands. Without a
    /// post checkpoint (turn died mid-flight, or predates the wiring)
    /// NO mutation is verifiable, and everything differing from the
    /// pre-state is a conflict: honest ignorance beats confident damage.
    /// Files in neither snapshot are not the turn's business at all and
    /// are never even examined.
    pub fn plan_rewind(&self, pre: &str, post: Option<&str>) -> anyhow::Result<RewindPlan> {
        let pre_tree = self.ls_tree(pre)?;
        let post_tree = match post {
            Some(p) => self.ls_tree(p)?,
            None => Vec::new(),
        };
        let mut universe: Vec<String> = pre_tree.clone();
        for p in &post_tree {
            if !universe.contains(p) {
                universe.push(p.clone());
            }
        }
        let mut plan = RewindPlan::default();
        for rel in universe {
            let full = self.work_tree.join(&rel);
            let current = match std::fs::read(&full) {
                Ok(bytes) => Some(bytes),
                Err(_) => None,
            };
            let in_pre = pre_tree.contains(&rel);
            let in_post = post_tree.contains(&rel);
            let pre_bytes = if in_pre { Some(self.show_file(pre, &rel)?) } else { None };
            let post_bytes = if in_post { Some(self.show_file(post.unwrap(), &rel)?) } else { None };

            // Already in the target state — nothing to do, whatever the provenance.
            if current == pre_bytes {
                continue;
            }
            match (in_pre, post) {
                // Existed before the turn: the target is restoration of those bytes.
                (true, Some(_)) => {
                    // Currency: current must equal what the turn left. For a
                    // file the turn DELETED, the consistent current state is
                    // absence — restoring is safe exactly then.
                    let currency_ok = match (&current, &post_bytes) {
                        (Some(cur), Some(posted)) => cur == posted,
                        (None, None) => true,
                        _ => false,
                    };
                    if currency_ok {
                        plan.overwrite.push(rel);
                    } else {
                        plan.conflicts.push(rel);
                    }
                }
                (true, None) => {
                    plan.conflicts.push(rel);
                }
                // Created during the turn: the target is deletion.
                (false, Some(_)) => {
                    match (&current, &post_bytes) {
                        // Already gone — the target state reached itself.
                        (None, _) => {}
                        (Some(cur), Some(posted)) if cur == posted => plan.delete.push(rel),
                        (Some(_), _) => plan.conflicts.push(rel),
                    }
                }
                (false, None) => {
                    // Not in pre and no post anchor — cannot be a verifiable
                    // turn mutation; never touched.
                    if current.is_some() {
                        plan.conflicts.push(rel);
                    }
                }
            }
        }
        Ok(plan)
    }

    /// Apply a confirmed plan. `force_conflicts` is the explicit human
    /// overwrite confirmation — without it, conflicted files keep both
    /// their bytes and their honesty. Restoration writes bytes straight
    /// from the object store: no checkout, no filter machine, byte-exact.
    pub fn apply_rewind(&self, pre: &str, post: Option<&str>, force_conflicts: bool) -> anyhow::Result<RewindOutcome> {
        let plan = self.plan_rewind(pre, post)?;
        let mut outcome = RewindOutcome::default();
        let mut restore_list: Vec<&String> = plan.overwrite.iter().collect();
        let mut delete_list: Vec<&String> = plan.delete.iter().collect();
        if force_conflicts {
            for rel in &plan.conflicts {
                // Forcing means overwriting with the pre-state: restoration
                // when the file predates the turn, deletion when the turn
                // created it. The distinction is in the pre-tree membership.
                if self.ls_tree(pre)?.contains(rel) {
                    restore_list.push(rel);
                } else {
                    delete_list.push(rel);
                }
                outcome.forced.push(rel.clone());
            }
        } else {
            outcome.conflicts = plan.conflicts.clone();
        }
        for rel in &restore_list {
            let bytes = self.show_file(pre, rel)?;
            let full = self.work_tree.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&full, &bytes)?;
            outcome.restored.push((*rel).clone());
        }
        for rel in &delete_list {
            let full = self.work_tree.join(rel);
            if full.exists() {
                std::fs::remove_file(&full)?;
            }
            outcome.deleted.push((*rel).clone());
        }
        Ok(outcome)
    }
}
