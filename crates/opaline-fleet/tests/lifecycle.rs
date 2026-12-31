//! Integration tests of the workspace lifecycle against REAL git
//! repositories — no mocks, per the project rule. A tempdir repo with two
//! commits is a complete git reality for everything the lifecycle does;
//! the worktree machinery doesn't know or care whether a remote exists.

use opaline_fleet::lifecycle;
use opaline_fleet::store::FleetStore;
use opaline_fleet::{WorkspaceKind, WorkspaceStatus};
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(status.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&status.stderr));
}

/// A real repository: initialised, user-configured, one commit on main.
fn make_repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@opaline"]);
    git(&repo, &["config", "user.name", "Test"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    repo
}

fn head(dir: &Path) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn create_provisions_real_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");

    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    let created = lifecycle::create_worktree_workspace(&store, "r1", "Fix Auth", &root, None).unwrap();
    assert_eq!(created.workspace.status, WorkspaceStatus::Creating);
    // The doc says creation is instant — the row exists before the worktree.
    assert!(!PathBuf::from(&created.workspace.path).exists());

    lifecycle::provision_blocking(&store, &created.workspace.id).unwrap();

    let ws = store.workspace(&created.workspace.id).unwrap().unwrap();
    assert_eq!(ws.status, WorkspaceStatus::Ready);
    assert_eq!(ws.branch, "opaline/fix-auth");
    // Files physically exist in isolation — the founding bargain.
    assert!(PathBuf::from(&ws.path).join("README.md").exists());
    // And the branch is real in the repo's object store.
    git(&repo_path, &["rev-parse", "--verify", "opaline/fix-auth"]);
    // Central port allocation happened.
    assert!(ws.port >= 4100);
}

#[test]
fn sibling_worktrees_are_isolated() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    let a = lifecycle::create_worktree_workspace(&store, "r1", "task-a", &root, None).unwrap();
    lifecycle::provision_blocking(&store, &a.workspace.id).unwrap();
    let b = lifecycle::create_worktree_workspace(&store, "r1", "task-b", &root, None).unwrap();
    lifecycle::provision_blocking(&store, &b.workspace.id).unwrap();

    // Write divergent content in both — neither sees the other's file.
    std::fs::write(PathBuf::from(&a.workspace.path).join("a.txt"), "aaa").unwrap();
    std::fs::write(PathBuf::from(&b.workspace.path).join("b.txt"), "bbb").unwrap();
    assert!(!PathBuf::from(&a.workspace.path).join("b.txt").exists());
    assert!(!PathBuf::from(&b.workspace.path).join("a.txt").exists());
    // The user's original clone sees neither.
    assert!(!repo_path.join("a.txt").exists());
}

#[test]
fn archive_shelves_and_restore_rebuilds() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    let created = lifecycle::create_worktree_workspace(&store, "r1", "shelvable", &root, None).unwrap();
    lifecycle::provision_blocking(&store, &created.workspace.id).unwrap();
    let ws_path = PathBuf::from(&created.workspace.path);

    // Do work in the workspace and commit it — the archived commit must
    // capture where the work stood.
    std::fs::write(ws_path.join("work.txt"), "progress\n").unwrap();
    git(&ws_path, &["add", "."]);
    git(&ws_path, &["commit", "-m", "progress"]);
    let work_commit = head(&ws_path);

    lifecycle::archive_blocking(&store, &created.workspace.id).unwrap();

    let archived = store.workspace(&created.workspace.id).unwrap().unwrap();
    assert_eq!(archived.status, WorkspaceStatus::Archived);
    assert_eq!(archived.archived_commit, work_commit);
    assert!(!ws_path.exists(), "worktree directory removed");
    // Auto-generated branch is gone — the doc's exact rule.
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&repo_path)
            .args(["rev-parse", "--verify", "opaline/shelvable"])
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(false)
    );

    // Restore rebuilds the worktree at the recorded commit.
    lifecycle::restore_blocking(&store, &created.workspace.id, &root).unwrap();
    let restored = store.workspace(&created.workspace.id).unwrap().unwrap();
    assert_eq!(restored.status, WorkspaceStatus::Ready);
    let restored_path = PathBuf::from(&restored.path);
    assert!(restored_path.join("work.txt").exists(), "committed work survives shelving");
    assert_eq!(head(&restored_path), work_commit, "restore lands on the archived commit");
}

#[test]
fn delete_is_permanent() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    let created = lifecycle::create_worktree_workspace(&store, "r1", "doomed", &root, None).unwrap();
    lifecycle::provision_blocking(&store, &created.workspace.id).unwrap();
    assert!(store.workspace(&created.workspace.id).unwrap().is_some());

    lifecycle::delete_blocking(&store, &created.workspace.id).unwrap();
    assert!(store.workspace(&created.workspace.id).unwrap().is_none());
    assert!(!PathBuf::from(&created.workspace.path).exists());
}

#[test]
fn duplicate_names_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    lifecycle::create_worktree_workspace(&store, "r1", "same", &root, None).unwrap();
    let err = lifecycle::create_worktree_workspace(&store, "r1", "same", &root, None);
    assert!(err.is_err(), "duplicate workspace name must fail");
}

#[test]
fn forge_detection_flows_into_repo_row() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    // A github-flavoured remote URL — no network involved in detection.
    git(&repo_path, &["remote", "add", "origin", "git@github.com:octo/hello.git"]);
    let store = FleetStore::open_memory().unwrap();
    let repo = store.add_repo("r1", "hello", &repo_path).unwrap();
    assert_eq!(repo.forge, "github");
    assert_eq!(repo.forge_slug, "octo/hello");
    assert_eq!(repo.default_branch, "main");
    assert_eq!(repo.path.is_empty(), false);
    let kinds = [WorkspaceKind::Worktree, WorkspaceKind::Local, WorkspaceKind::Chat];
    assert_eq!(kinds.len(), 3);
}

/// Setup scripts run at provisioning with the contract environment, output
/// lands in .opaline/setup.log — the doc's "create → setup → ready" as a
/// real sequence of processes, not just a parser exercise.
#[test]
fn setup_script_runs_at_provisioning_and_logs() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");

    // The project ships its setup in opaline.json — copying an env file
    // from the root clone is the doc's own example.
    std::fs::write(repo_path.join(".env.local"), "secret=1
").unwrap();
    let setup_cmd = if cfg!(windows) {
        "echo %OPALINE_WORKSPACE_NAME% > wsname.txt
echo setup-done > setup-marker.txt"
    } else {
        "echo $OPALINE_WORKSPACE_NAME > wsname.txt
echo setup-done > setup-marker.txt"
    };
    // cmd.exe uses %VAR%, sh uses $VAR — the env contract is the same,
    // only the shell spelling differs.
    let json = format!(
        r#"{{"scripts": {{"setup": {:?}}}}}"#,
        setup_cmd
    );
    std::fs::write(repo_path.join("opaline.json"), &json).unwrap();
    git(&repo_path, &["add", "opaline.json"]);
    git(&repo_path, &["commit", "-m", "opaline json"]);

    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();
    let created = lifecycle::create_worktree_workspace(&store, "r1", "setupws", &root, None).unwrap();
    lifecycle::provision_blocking(&store, &created.workspace.id).unwrap();

    let ws_path = PathBuf::from(&created.workspace.path);
    let log = std::fs::read_to_string(ws_path.join(".opaline").join("setup.log")).expect("setup.log written");
    // The contract environment reached the process — the variable's
    // VALUE is in the file the first line wrote.
    let name_file = std::fs::read_to_string(ws_path.join("wsname.txt")).expect("first setup line ran");
    assert!(
        name_file.trim() == "setupws",
        "OPALINE_WORKSPACE_NAME wrong or missing: {name_file:?} — log: {log}"
    );
    assert!(ws_path.join("setup-marker.txt").exists(), "second setup line never ran, log: {log}");
    assert!(log.contains("result: ok"), "log should record success: {log}");
}

/// Archive cleanup scripts run inside the worktree before removal, and
/// their failure must not block archiving — the doc is explicit.
#[test]
fn archive_script_runs_and_failure_does_not_block() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");

    let archive_cmd = if cfg!(windows) {
        // first line fails, second never matters — archiving must proceed
        "exit /b 1"
    } else {
        "false"
    };
    std::fs::write(
        repo_path.join("opaline.json"),
        format!(r#"{{"scripts": {{"archive": {:?}}}}}"#, archive_cmd),
    )
    .unwrap();
    git(&repo_path, &["add", "."]);
    git(&repo_path, &["commit", "-m", "archive script"]);

    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();
    let created = lifecycle::create_worktree_workspace(&store, "r1", "arch", &root, None).unwrap();
    lifecycle::provision_blocking(&store, &created.workspace.id).unwrap();

    lifecycle::archive_blocking(&store, &created.workspace.id).unwrap();
    assert!(!PathBuf::from(&created.workspace.path).exists(), "worktree survived archive");
    assert_eq!(
        store.workspace(&created.workspace.id).unwrap().unwrap().status,
        WorkspaceStatus::Archived
    );
}

// ── Stacked layers (§2.5) ────────────────────────────────────────────

#[test]
fn stacked_child_forks_from_the_parent_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    // Parent layer with its own committed work.
    let parent = lifecycle::create_worktree_workspace(&store, "r1", "layer-one", &root, None).unwrap();
    lifecycle::provision_blocking(&store, &parent.workspace.id).unwrap();
    let parent = store.workspace(&parent.workspace.id).unwrap().unwrap();
    std::fs::write(PathBuf::from(&parent.path).join("layer1.txt"), "first layer\n").unwrap();
    git(Path::new(&parent.path), &["add", "."]);
    git(Path::new(&parent.path), &["commit", "-m", "layer one work"]);

    // The child must contain the parent's commit — that is the entire
    // point of stacking: the PR diff then shows only the child's changes.
    let child = lifecycle::create_worktree_workspace(&store, "r1", "layer-two", &root, Some(&parent)).unwrap();
    lifecycle::provision_blocking(&store, &child.workspace.id).unwrap();
    let child = store.workspace(&child.workspace.id).unwrap().unwrap();

    assert_eq!(child.parent_id, parent.id);
    assert!(
        PathBuf::from(&child.path).join("layer1.txt").exists(),
        "the child worktree is materialized from the parent's branch tip — the parent's file must be there"
    );
    // And the child's branch fork point IS the parent's tip exactly.
    let parent_head = head(Path::new(&parent.path));
    let out = Command::new("git")
        .arg("-C")
        .arg(&child.path)
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .output()
        .unwrap();
    let _ = out; // root-commit probe unnecessary — direct merge-base check:
    let merge_base = Command::new("git")
        .arg("-C")
        .arg(&child.path)
        .args(["merge-base", "HEAD", &parent.branch])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&merge_base.stdout).trim(),
        parent_head,
        "child forked exactly at the parent's tip"
    );
}

#[test]
fn stacked_creation_rejects_cross_repo_parents() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let other_path = make_repo(&tmp.path().join("other-dir"));
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();
    store.add_repo("r2", "other", &other_path).unwrap();

    let parent = lifecycle::create_worktree_workspace(&store, "r2", "elsewhere", &root, None).unwrap();
    let parent = store.workspace(&parent.workspace.id).unwrap().unwrap();
    let err = lifecycle::create_worktree_workspace(&store, "r1", "bad-child", &root, Some(&parent));
    assert!(err.is_err(), "cross-repo stacks are nonsense by construction");
}
// ── O8-35 regression locks ───────────────────────────────────────────

/// Slug collisions are rejected at creation, not discovered by git later:
/// "Feature A" and "feature-a" share a slug, so they share a branch and
/// an on-disk path. Pre-fix the second creation passed the exact-name
/// check, and worktree_add failed deep inside provisioning — the row
/// stuck in `creating` forever.
#[test]
fn slug_collision_is_rejected_at_creation() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    let first = lifecycle::create_worktree_workspace(&store, "r1", "Feature A", &root, None).unwrap();
    lifecycle::provision_blocking(&store, &first.workspace.id).unwrap();

    let second = lifecycle::create_worktree_workspace(&store, "r1", "feature-a", &root, None);
    assert!(second.is_err(), "a slug twin must be rejected");
    let msg = format!("{:#}", second.err().unwrap());
    assert!(msg.contains("collides"), "the error must name the collision honestly: {msg}");
}

/// A provisioning failure marks the row Failed — visible evidence — and
/// never leaves it stuck in Creating, the state the UI would render as
/// "still working" forever.
#[test]
fn provision_failure_marks_failed_never_stuck_creating() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    let created = lifecycle::create_worktree_workspace(&store, "r1", "doomed", &root, None).unwrap();
    // Destroy the precondition: no repo, no worktree_add.
    std::fs::remove_dir_all(&repo_path).unwrap();

    let outcome = lifecycle::provision_blocking(&store, &created.workspace.id);
    assert!(outcome.is_err(), "provisioning without a repo must fail");
    let ws = store.workspace(&created.workspace.id).unwrap().unwrap();
    assert_eq!(
        ws.status,
        WorkspaceStatus::Failed,
        "the row must be marked failed — never the perpetual-creating lie"
    );
}

/// Port allocation is atomic with insertion: concurrent creations can
/// never observe the same MAX(port). Hammered threads either all get
/// distinct ports or the race is back.
#[test]
fn concurrent_creations_get_unique_ports() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = make_repo(tmp.path());
    let root = tmp.path().join("workspaces");
    let store = FleetStore::open_memory().unwrap();
    store.add_repo("r1", "myrepo", &repo_path).unwrap();

    let store = std::sync::Arc::new(store);
    let root = std::sync::Arc::new(root);
    let mut handles = Vec::new();
    for i in 0..8 {
        let store = store.clone();
        let root = root.clone();
        handles.push(std::thread::spawn(move || {
            lifecycle::create_worktree_workspace(&store, "r1", &format!("race-{i}"), &root, None)
                .unwrap()
                .workspace
                .port
        }));
    }
    let mut ports: Vec<i64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    ports.sort();
    let unique = ports.clone();
    ports.dedup();
    assert_eq!(ports.len(), unique.len(), "duplicate ports across concurrent creations: {unique:?}");
    assert_eq!(ports.len(), 8);
}
