//! Serve-layer snapshot assembly against a fixture fleet: the JSON shape
//! the editor extension consumes is the contract under test — field names,
//! addressing format, git-state derivation. A regression here breaks the
//! panel silently, because JavaScript consumes leniently and undefined
//! fields simply render empty.

use opaline_fleet::model::{Lane, WorkspaceKind, WorkspaceStatus};
use opaline_fleet::{FleetStore, Workspace};
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir)
        .output()
        .expect("git runs");
    assert!(status.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&status.stderr));
}

#[test]
fn snapshot_carries_the_extension_contract() {
    let dir = tempfile::tempdir().unwrap();
    // A real git repo as the workspace path — dirty/ahead/behind are
    // derived, not stored, and the derivation is half the contract.
    let ws_path = dir.path().join("ws");
    std::fs::create_dir_all(&ws_path).unwrap();
    git(&ws_path, &["init", "-q", "-b", "main"]);
    std::fs::write(ws_path.join("f.txt"), "base").unwrap();
    git(&ws_path, &["add", "-A"]);
    git(&ws_path, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "base"]);
    git(&ws_path, &["checkout", "-qb", "feature"]);
    std::fs::write(ws_path.join("f.txt"), "changed").unwrap();
    git(&ws_path, &["add", "-A"]);
    git(&ws_path, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "work"]);
    std::fs::write(ws_path.join("dirty.txt"), "uncommitted").unwrap();

    let store_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&store_dir).unwrap();
    let store = FleetStore::open(&store_dir).unwrap();
    let repo = store.add_repo("r1", "myrepo", &ws_path).unwrap();
    store
        .insert_workspace(&Workspace {
            id: "w1".into(),
            repo_id: repo.id.clone(),
            name: "featurework".into(),
            kind: WorkspaceKind::Worktree,
            status: WorkspaceStatus::Ready,
            path: ws_path.display().to_string(),
            branch: "feature".into(),
            auto_branch: true,
            archived_commit: String::new(),
            lane: Lane::InProgress,
            pinned: false,
            unread: false,
            parent_id: String::new(),
            port: 4001,
            created_at: 0,
            archived_at: 0,
        })
        .unwrap();

    // The REAL assembly — the same function the HTTP layer serializes.
    let snap = opaline_fleet::snapshot::assemble(&store).unwrap();
    let json = serde_json::to_value(&snap).unwrap();
    let ws = &json["workspaces"][0];
    assert_eq!(ws["address"], "myrepo/featurework");
    assert_eq!(ws["lane"], "in-progress");
    assert_eq!(ws["kind"], "worktree");
    assert_eq!(ws["dirty"], true, "uncommitted file must surface");
    assert!(ws["ahead"].as_u64().unwrap() >= 1, "feature is ahead of main");
    assert_eq!(ws["archived"], false);
    assert_eq!(json["repos"][0]["name"], "myrepo");
    assert!(json["generated_at"].as_i64().unwrap() > 0);
}
