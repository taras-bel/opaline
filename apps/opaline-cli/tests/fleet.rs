//! CLI fleet commands against real git repositories — the scripted half
//! of the Helmor scenario's foundation. No network anywhere here: local
//! clones are complete git reality for registry and lifecycle operations.

use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
}

fn make_repo(dir: &Path, name: &str) -> std::path::PathBuf {
    let repo = dir.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@opaline"]);
    git(&repo, &["config", "user.name", "Test"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    repo
}

fn opaline(fleet_dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(args)
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .output()
        .expect("opaline binary runs")
}

#[test]
fn repo_workspace_lifecycle_over_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let repo = make_repo(tmp.path(), "myapp");

    // repo add — real git detection, named after the directory.
    let out = opaline(&fleet_dir, &["repo", "add", &repo.display().to_string(), "--json"]);
    assert!(out.status.success(), "repo add: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"name\": \"myapp\""), "json carries repo name: {stdout}");

    // repo list shows it.
    let out = opaline(&fleet_dir, &["repo", "list"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("myapp"));

    // workspace new — synchronously provisioned: the command does not
    // exit before the worktree is real.
    let out = opaline(&fleet_dir, &["workspace", "new", "--repo", "myapp", "--name", "fix-auth", "--json"]);
    assert!(out.status.success(), "workspace new: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"status\": \"ready\""), "provisioned synchronously: {stdout}");
    let ws_path = fleet_dir.join("workspaces").join("myapp").join("fix-auth");
    assert!(ws_path.join("README.md").exists(), "worktree files at {}", ws_path.display());

    // workspace list shows the branch.
    let out = opaline(&fleet_dir, &["workspace", "list"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("fix-auth") && stdout.contains("opaline/fix-auth"), "list: {stdout}");

    // status — clean workspace, ahead of nothing yet.
    let out = opaline(&fleet_dir, &["workspace", "status", "myapp/fix-auth", "--json"]);
    assert!(out.status.success(), "status: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"workspace\": \"fix-auth\""), "status json: {stdout}");

    // Work in the workspace — status must report dirty.
    std::fs::write(ws_path.join("feature.rs"), "fn feature() {}\n").unwrap();
    let out = opaline(&fleet_dir, &["workspace", "status", "myapp/fix-auth"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("dirty=true"), "dirty detected: {stdout}");
    // And the inspector's answer is Commit & Push.
    assert!(stdout.contains("Commit & Push"), "next action: {stdout}");

    // archive then restore — the shelving roundtrip over CLI.
    git(&ws_path, &["add", "."]);
    git(&ws_path, &["commit", "-m", "feature"]);
    let out = opaline(&fleet_dir, &["workspace", "archive", "myapp/fix-auth"]);
    assert!(out.status.success(), "archive: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!ws_path.exists(), "worktree removed on archive");

    let out = opaline(&fleet_dir, &["workspace", "restore", "myapp/fix-auth"]);
    assert!(out.status.success(), "restore: {}", String::from_utf8_lossy(&out.stderr));
    assert!(ws_path.join("feature.rs").exists(), "committed work survived the roundtrip");
}

#[test]
fn addressing_requires_repo_slash_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let out = opaline(&fleet_dir, &["workspace", "status", "no-slash-here"]);
    assert!(!out.status.success(), "malformed address must fail");
    assert!(String::from_utf8_lossy(&out.stderr).contains("repo-name/workspace-name"));
}
