//! O5-05 slice-4 end-to-end pins: `opaline undo` against real shadow
//! checkpoint state. No inference anywhere — the checkpoint rows and the
//! shadow graph are fixtures built through the same machinery the runtime
//! uses, and the binary under test is the real one. The spec's bullets:
//! the revert is never silent (plan + confirmation), noninteractive use
//! without --yes refuses BEFORE touching anything, shell-channel mutation
//! of all three shapes reverts byte-exactly, and post-turn user edits are
//! conflicts — never silent overwrites, overridable only by --force.

use opaline_core::shadow::ShadowGit;
use std::path::Path;
use std::process::Command;

fn opaline(fleet_dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(args)
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("opaline binary runs")
}

/// A fleet with one repo and one workspace; returns the workspace path.
fn fixture_workspace(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let fleet_dir = tmp.join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let repo = tmp.join("proj");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
    // the fleet only registers genuine git repos — and the spec's
    // isolation claims are meaningless against anything less anyway
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(&repo).args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "undo@test"]);
    git(&["config", "user.name", "Undo Test"]);
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
    let out = opaline(&fleet_dir, &["repo", "add", &repo.display().to_string(), "--json"]);
    assert!(out.status.success(), "repo add: {}", String::from_utf8_lossy(&out.stderr));
    let out = opaline(&fleet_dir, &["workspace", "new", "--repo", "proj", "--name", "main", "--json"]);
    assert!(out.status.success(), "workspace new: {}", String::from_utf8_lossy(&out.stderr));
    let ws = fleet_dir.join("workspaces").join("proj").join("main");
    (fleet_dir, ws)
}

/// Checkpointed-turn fixture: pre snapshot, then the turn's mutations —
/// modify / create / delete, all through raw fs exactly as the shell
/// channel would — then the post snapshot, then rows in the real sqlite.
fn checkpointed_turn(ws: &Path) {
    std::fs::write(ws.join("base.txt"), "original bytes\n").unwrap();
    std::fs::write(ws.join("doomed.txt"), "will be deleted by the turn\n").unwrap();
    let shadow = ShadowGit::for_workspace(ws);
    let pre = match shadow.checkpoint("opaline turn 1 pre") {
        opaline_core::shadow::CheckpointOutcome::Committed { hash } => hash,
        other => panic!("pre fixture: {other:?}"),
    };
    // the turn, shell-style
    std::fs::write(ws.join("base.txt"), "agent rewrote\n").unwrap();
    std::fs::write(ws.join("shell-born.txt"), "born outside the journal's sight\n").unwrap();
    std::fs::remove_file(ws.join("doomed.txt")).unwrap();
    let post = match shadow.checkpoint("opaline turn 1 post") {
        opaline_core::shadow::CheckpointOutcome::Committed { hash } => hash,
        other => panic!("post fixture: {other:?}"),
    };

    // rows in the real database — the schema comes from the real Store,
    // then session, turn and both checkpoint rows
    {
        let _store = opaline_storage::Store::open(ws).unwrap();
    }
    let db = ws.join(".opaline").join("opaline.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    let now = 1700000000000i64;
    conn.execute(
        "INSERT OR IGNORE INTO sessions (id, workspace, model, created_at, updated_at) VALUES ('s1', ?1, 'm', ?2, ?2)",
        rusqlite::params![ws.display().to_string(), now],
    )
    .unwrap();
    conn.execute(
        "INSERT OR IGNORE INTO turns (session_id, seq, status, started_at, finished_at) VALUES ('s1', 1, 'done', ?1, ?1)",
        rusqlite::params![now],
    )
    .unwrap();
    for (kind, hash) in [("pre", pre), ("post", post)] {
        conn.execute(
            "INSERT INTO turn_checkpoints (session_id, turn_seq, kind, status, commit_hash, created_at) VALUES ('s1', 1, ?1, 'committed', ?2, ?3)",
            rusqlite::params![kind, hash, now],
        )
        .unwrap();
    }
}

#[test]
fn noninteractive_undo_without_yes_refuses_before_touching_anything() {
    let tmp = tempfile::tempdir().unwrap();
    let (fleet_dir, ws) = fixture_workspace(tmp.path());
    checkpointed_turn(&ws);

    let out = opaline(&fleet_dir, &["undo", "--workspace", "proj/main"]);
    assert!(!out.status.success(), "no --yes in a piped stdin world must refuse");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--yes"), "the refusal names the escape hatch: {err}");
    // nothing moved — the plan printed, the tree untouched
    assert_eq!(std::fs::read(ws.join("base.txt")).unwrap(), b"agent rewrote\n", "refusal happens BEFORE any mutation");
    assert!(ws.join("shell-born.txt").exists());
    assert!(!ws.join("doomed.txt").exists());
    // and the plan WAS shown — the honest disclosure even in refusal
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("overwrite: base.txt"), "the overwrite list printed: {stdout}");
    assert!(stdout.contains("delete:    shell-born.txt") || stdout.contains("delete: shell-born.txt"), "the delete list printed: {stdout}");
}

#[test]
fn shadow_undo_reverts_all_three_shapes_and_conflicts_user_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let (fleet_dir, ws) = fixture_workspace(tmp.path());
    checkpointed_turn(&ws);
    // the user edits the agent-touched file AFTER the turn — currency violation
    std::fs::write(ws.join("base.txt"), "agent rewrote\nplus user's careful addition\n").unwrap();

    let out = opaline(&fleet_dir, &["undo", "--workspace", "proj/main", "--yes"]);
    assert!(out.status.success(), "undo runs: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);

    // shell-born deletion — the journal-blind niche, end to end
    assert!(!ws.join("shell-born.txt").exists(), "the shell-created file is gone: {stdout}");
    // the turn-deleted file is back
    assert_eq!(std::fs::read(ws.join("doomed.txt")).unwrap(), b"will be deleted by the turn\n", "deletion reverted byte-exactly");
    // the conflicted file is untouched, and the output says so
    assert!(stdout.contains("conflict:") && stdout.contains("base.txt"), "the conflict is confessed: {stdout}");
    let content = std::fs::read_to_string(ws.join("base.txt")).unwrap();
    assert!(content.contains("user's careful addition"), "user work survives the unforced rewind");

    // the designed resolution loop: skipped conflicts KEEP the checkpoint
    // rows precisely so this second pass — now with force — can finish
    // what the first one honestly refused to do silently
    let out = opaline(&fleet_dir, &["undo", "--workspace", "proj/main", "--yes", "--force"]);
    assert!(out.status.success(), "the force re-run is the designed path: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        std::fs::read(ws.join("base.txt")).unwrap(),
        b"original bytes\n",
        "force after reading the conflict list completes the rewind"
    );
    // and a third pass: fully resolved means rows consumed — the honest
    // empty state, and NOT a stale double-fire
    let out = opaline(&fleet_dir, &["undo", "--workspace", "proj/main", "--yes"]);
    let combined = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(
        combined.contains("nothing to undo") || combined.contains("nothing differs"),
        "fully-consumed rows report the honest empty state: {combined}"
    );
    assert_eq!(std::fs::read(ws.join("base.txt")).unwrap(), b"original bytes\n", "no double-fire");
}

#[test]
fn force_overwrites_conflicts_on_explicit_demand() {
    let tmp = tempfile::tempdir().unwrap();
    let (fleet_dir, ws) = fixture_workspace(tmp.path());
    checkpointed_turn(&ws);
    std::fs::write(ws.join("base.txt"), "user completely rewrote this afterwards\n").unwrap();

    let out = opaline(&fleet_dir, &["undo", "--workspace", "proj/main", "--yes", "--force"]);
    assert!(out.status.success(), "forced undo runs: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        std::fs::read(ws.join("base.txt")).unwrap(),
        b"original bytes\n",
        "force means overwrite — explicitly demanded, byte-exact"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("forced:"), "the forced overwrite is confessed in output: {stdout}");
}
