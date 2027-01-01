//! O5-05 slice-1 pins: the shadow-git core in a real TempDir repository.
//! The spec's invariants are behavioral, not textual: the user's `.git`
//! must be bitwise untouched, hooks must stay dead, CRLF bytes must
//! roundtrip exactly, and too-large must be an honest status rather than
//! a dead turn or a silent pass.

use opaline_core::shadow::{CheckpointOutcome, ShadowGit};
use std::path::Path;
use std::process::Command;

fn user_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A workspace that is ALSO a real user git repository — the isolation
/// claims are meaningless against anything less.
fn fixture() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    user_git(tmp.path(), &["init", "-b", "main"]);
    user_git(tmp.path(), &["config", "user.email", "u@example.com"]);
    user_git(tmp.path(), &["config", "user.name", "User"]);
    std::fs::write(tmp.path().join("committed.txt"), "committed content\n").unwrap();
    user_git(tmp.path(), &["add", "."]);
    user_git(tmp.path(), &["commit", "-m", "init"]);
    tmp
}

fn hash_file(path: &Path) -> String {
    use sha2::Digest as _;
    let mut h = sha2::Sha256::new();
    match std::fs::read(path) {
        Ok(bytes) => {
            h.update(&bytes);
            format!("{:x}", h.finalize())
        }
        Err(_) => "absent".to_string(),
    }
}

fn shadow_hash(outcome: &CheckpointOutcome) -> String {
    match outcome {
        CheckpointOutcome::Committed { hash } | CheckpointOutcome::Unchanged { hash } => hash.clone(),
        other => panic!("expected a commit outcome, got {other:?}"),
    }
}

#[test]
fn user_git_is_bitwise_untouched_and_hooks_stay_dead() {
    let tmp = fixture();
    // A marker hook in the USER repo: if any shadow operation executed
    // it, the proof file appears. The hook executable bit is irrelevant
    // on Windows — git decides by file presence and hooksPath, and the
    // pin is about the shadow never consulting this path at all.
    let hooks = tmp.path().join(".git").join("hooks");
    std::fs::write(
        hooks.join("pre-commit"),
        "#!/bin/sh\necho hooked > \"$(git rev-parse --show-toplevel)/hook-fired-proof\"\n",
    )
    .unwrap();
    // The user's own git state, fingerprinted before.
    let head_before = hash_file(&tmp.path().join(".git").join("HEAD"));
    let index_before = hash_file(&tmp.path().join(".git").join("index"));
    let refs_before = {
        let mut names: Vec<_> = Vec::new();
        for branch in ["main", "master"] {
            names.push(hash_file(&tmp.path().join(".git").join("refs").join("heads").join(branch)));
        }
        names.join(",")
    };

    let shadow = ShadowGit::for_workspace(tmp.path());
    let out1 = shadow.checkpoint("pre turn 1");
    assert!(matches!(out1, CheckpointOutcome::Committed { .. }), "first checkpoint: {out1:?}");
    // mutate through a channel the journal cannot see — raw fs, standing
    // in for shell-driven mutation
    std::fs::write(tmp.path().join("shell-made.txt"), "born in shell\n").unwrap();
    let out2 = shadow.checkpoint("post turn 1");
    assert!(matches!(out2, CheckpointOutcome::Committed { .. }), "second checkpoint: {out2:?}");

    assert_eq!(hash_file(&tmp.path().join(".git").join("HEAD")), head_before, "user HEAD bitwise identical");
    assert_eq!(hash_file(&tmp.path().join(".git").join("index")), index_before, "user index bitwise identical");
    let refs_after = {
        let mut names: Vec<_> = Vec::new();
        for branch in ["main", "master"] {
            names.push(hash_file(&tmp.path().join(".git").join("refs").join("heads").join(branch)));
        }
        names.join(",")
    };
    assert_eq!(refs_after, refs_before, "user refs untouched");
    assert!(!tmp.path().join("hook-fired-proof").exists(), "the marker hook never fired");

    // git status in the user repo sees NO shadow machinery. The spec's
    // pin is exact: status/diff before vs after a checkpointed turn must
    // be indistinguishable when nothing but checkpointing happens.
    // .opaline exists in any real opaline workspace regardless of
    // checkpoints, so seed it first to compare like with like.
    std::fs::create_dir_all(tmp.path().join(".opaline")).unwrap();
    std::fs::remove_file(tmp.path().join("shell-made.txt")).unwrap();
    let status_before = Command::new("git").arg("-C").arg(tmp.path()).args(["status", "--porcelain"]).output().unwrap();
    let diff_before = Command::new("git").arg("-C").arg(tmp.path()).args(["diff"]).output().unwrap();
    let shadow2 = ShadowGit::for_workspace(tmp.path());
    shadow2.checkpoint("pre turn 2");
    shadow2.checkpoint("post turn 2 — nothing mutates inside this pin: the checkpoint operations themselves are what's on trial");
    let status_after = Command::new("git").arg("-C").arg(tmp.path()).args(["status", "--porcelain"]).output().unwrap();
    let diff_after = Command::new("git").arg("-C").arg(tmp.path()).args(["diff"]).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&status_before.stdout),
        String::from_utf8_lossy(&status_after.stdout),
        "git status bitwise indistinguishable across checkpointed turns"
    );
    assert_eq!(
        String::from_utf8_lossy(&diff_before.stdout),
        String::from_utf8_lossy(&diff_after.stdout),
        "git diff bitwise indistinguishable"
    );
}

#[test]
fn net_diff_sees_create_modify_delete_through_shell_channels() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let pre = shadow_hash(&shadow.checkpoint("pre"));
    // the three mutation shapes, all through raw fs — the journal is
    // blind to exactly these
    std::fs::write(tmp.path().join("committed.txt"), "modified content\n").unwrap();
    std::fs::write(tmp.path().join("born.txt"), "new\n").unwrap();
    std::fs::create_dir_all(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub").join("nested.txt"), "nested\n").unwrap();
    let doomed = tmp.path().join("doomed.txt");
    std::fs::write(&doomed, "about to die\n").unwrap();
    let mid = shadow_hash(&shadow.checkpoint("mid — doomed exists"));
    std::fs::remove_file(&doomed).unwrap();
    let post = shadow_hash(&shadow.checkpoint("post"));

    let diff = shadow.diff_status(&pre, &post).unwrap();
    let has = |letter: char, path: &str| diff.iter().any(|(l, p)| *l == letter && p.replace('\\', "/") == path);
    assert!(has('M', "committed.txt"), "modification seen: {diff:?}");
    assert!(has('A', "born.txt"), "creation seen: {diff:?}");
    assert!(has('A', "sub/nested.txt"), "nested creation seen: {diff:?}");
    // born-and-died within the span: nets to invisible — correct net semantics
    assert!(!diff.iter().any(|(_, p)| p.contains("doomed")), "net-diff, not event log: {diff:?}");
    // and the mid checkpoint DOES carry it — rewind granularity proof
    let mid_tree = shadow.ls_tree(&mid).unwrap();
    assert!(mid_tree.iter().any(|p| p == "doomed.txt"), "mid tree holds the since-deleted file");
}

#[test]
fn crlf_and_binary_bytes_roundtrip_exactly() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let crlf = b"line one\r\nline two\r\n";
    std::fs::write(tmp.path().join("crlf.txt"), crlf).unwrap();
    let binary: Vec<u8> = (0..=255u8).collect();
    std::fs::write(tmp.path().join("bin.dat"), &binary).unwrap();
    let hash = shadow_hash(&shadow.checkpoint("bytes"));
    let back_crlf = shadow.show_file(&hash, "crlf.txt").unwrap();
    assert_eq!(back_crlf, crlf, "CRLF bytes exact — no normalization anywhere in the chain");
    let back_bin = shadow.show_file(&hash, "bin.dat").unwrap();
    assert_eq!(back_bin, binary, "binary bytes exact");
}

#[test]
fn user_dirty_tree_is_part_of_the_initial_snapshot() {
    let tmp = fixture();
    // the user's own uncommitted work BEFORE the agent ever ran
    std::fs::write(tmp.path().join("committed.txt"), "user's dirty edit\n").unwrap();
    std::fs::write(tmp.path().join("user-untracked.txt"), "user's own new file\n").unwrap();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let hash = shadow_hash(&shadow.checkpoint("pre turn 1"));
    let content = shadow.show_file(&hash, "committed.txt").unwrap();
    assert_eq!(content, b"user's dirty edit\n", "the dirty state IS the baseline — rewind must return here, not to the user's last commit");
    let content = shadow.show_file(&hash, "user-untracked.txt").unwrap();
    assert_eq!(content, b"user's own new file\n");
}

#[test]
fn hygiene_limits_produce_honest_status_not_death() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    // one file over the single-file threshold
    let big = vec![b'x'; 3 * 1024 * 1024];
    std::fs::write(tmp.path().join("huge.bin"), &big).unwrap();
    let outcome = shadow.checkpoint("pre");
    match outcome {
        CheckpointOutcome::SkippedTooLarge { reason } => {
            assert!(reason.contains("huge.bin"), "the reason names the offender: {reason}");
        }
        other => panic!("3MB untracked must skip, got {other:?}"),
    }
    // and nothing was committed — the workspace is simply unrewindable,
    // not corrupted or half-snapshotted
    assert!(shadow.head().is_none(), "no partial commit exists after a skip");
    // remove the offender and the very next checkpoint works — the skip
    // is a status, not a sticky failure mode
    std::fs::remove_file(tmp.path().join("huge.bin")).unwrap();
    let outcome = shadow.checkpoint("pre retry");
    assert!(matches!(outcome, CheckpointOutcome::Committed { .. }), "recovery is immediate: {outcome:?}");
}

#[test]
fn internal_excludes_and_gitignore_are_respected() {
    let tmp = fixture();
    std::fs::write(tmp.path().join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::create_dir_all(tmp.path().join("target")).unwrap();
    std::fs::write(tmp.path().join("target").join("build-out.bin"), "build\n").unwrap();
    std::fs::write(tmp.path().join("ignored.txt"), "ignored\n").unwrap();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let hash = shadow_hash(&shadow.checkpoint("pre"));
    let tree = shadow.ls_tree(&hash).unwrap();
    assert!(!tree.iter().any(|p| p.starts_with("target")), "build output never enters: {tree:?}");
    assert!(!tree.iter().any(|p| p == "ignored.txt"), "gitignore respected: {tree:?}");
    assert!(!tree.iter().any(|p| p.starts_with(".opaline")), "the shadow never eats itself: {tree:?}");
    assert!(tree.iter().any(|p| p == "committed.txt"), "real content present: {tree:?}");
}

#[test]
fn unchanged_turns_reuse_the_commit_without_noise() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let first = shadow_hash(&shadow.checkpoint("pre"));
    let second = shadow.checkpoint("post — nothing happened");
    match &second {
        CheckpointOutcome::Unchanged { hash } => {
            assert_eq!(*hash, first, "the identical tree IS the earlier commit");
        }
        other => panic!("a no-op turn must not write noise nodes: {other:?}"),
    }
    // but the moment anything changes, a real commit appears again
    std::fs::write(tmp.path().join("delta.txt"), "change\n").unwrap();
    let third = shadow.checkpoint("post — delta");
    assert!(matches!(third, CheckpointOutcome::Committed { .. }), "{third:?}");
}

// ── rewind machinery (slice 4 core) ────────────────────────────────────

fn committed_hash(outcome: &CheckpointOutcome) -> String {
    match outcome {
        CheckpointOutcome::Committed { hash } | CheckpointOutcome::Unchanged { hash } => hash.clone(),
        other => panic!("expected commit outcome, got {other:?}"),
    }
}

/// The full rewind circle: shell-channel mutations of all three shapes
/// (modified / created / deleted) revert to byte-exact pre-turn state,
/// while the user's own dirty work — the baseline itself — is never
/// reset to anything but itself.
#[test]
fn rewind_restores_all_three_mutation_shapes_byte_exactly() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    // user's own dirty edit before the agent ever ran
    std::fs::write(tmp.path().join("user-dirty.txt"), "user's uncommitted work\r\n").unwrap();
    let pre = committed_hash(&shadow.checkpoint("pre"));
    // the turn: modify committed, create new — all shell-style raw fs
    std::fs::write(tmp.path().join("committed.txt"), "agent rewrote this\n").unwrap();
    std::fs::write(tmp.path().join("agent-born.txt"), "agent made me\n").unwrap();
    let post = committed_hash(&shadow.checkpoint("post"));

    let plan = shadow.plan_rewind(&pre, Some(&post)).unwrap();
    assert!(plan.overwrite.iter().any(|p| p == "committed.txt"), "modified file in overwrite list: {plan:?}");
    assert!(plan.delete.iter().any(|p| p == "agent-born.txt"), "created file in delete list: {plan:?}");
    assert!(!plan.overwrite.iter().any(|p| p == "user-dirty.txt"), "untouched user work is a noop, not a target: {plan:?}");
    assert!(plan.conflicts.is_empty(), "nothing outside the turn happened: {plan:?}");

    let outcome = shadow.apply_rewind(&pre, Some(&post), false).unwrap();
    assert_eq!(tmp.path().join("committed.txt").exists(), true);
    assert_eq!(std::fs::read(tmp.path().join("committed.txt")).unwrap(), b"committed content\n", "bytes exactly back");
    assert!(!tmp.path().join("agent-born.txt").exists(), "the created file is gone");
    assert_eq!(std::fs::read(tmp.path().join("user-dirty.txt")).unwrap(), b"user's uncommitted work\r\n", "user dirty work byte-exact — never reset, never lost");
    assert_eq!(outcome.restored.len(), 1);
    assert_eq!(outcome.deleted.len(), 1);
    assert!(outcome.conflicts.is_empty());
}

/// Deletion during the turn: the file absent in post, restored by rewind —
/// the shape the journal could never represent at all.
#[test]
fn rewind_restores_files_the_turn_deleted() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let pre = committed_hash(&shadow.checkpoint("pre"));
    std::fs::remove_file(tmp.path().join("committed.txt")).unwrap();
    let post = committed_hash(&shadow.checkpoint("post"));
    let plan = shadow.plan_rewind(&pre, Some(&post)).unwrap();
    assert!(plan.overwrite.iter().any(|p| p == "committed.txt"), "restoring a deletion IS an overwrite: {plan:?}");
    shadow.apply_rewind(&pre, Some(&post), false).unwrap();
    assert_eq!(std::fs::read(tmp.path().join("committed.txt")).unwrap(), b"committed content\n", "deleted bytes are back");
}

/// Currency protection: user edits AFTER the turn make the file a
/// conflict — never silently overwritten — and force is the explicit
/// confirmation that overrides.
#[test]
fn post_turn_user_edits_conflict_and_only_force_overwrites() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let pre = committed_hash(&shadow.checkpoint("pre"));
    std::fs::write(tmp.path().join("committed.txt"), "agent version\n").unwrap();
    let post = committed_hash(&shadow.checkpoint("post"));
    // the user reviews and edits the same file by hand
    std::fs::write(tmp.path().join("committed.txt"), "agent version\n+ user's careful addition\n").unwrap();

    let plan = shadow.plan_rewind(&pre, Some(&post)).unwrap();
    assert!(plan.conflicts.iter().any(|p| p == "committed.txt"), "the user-touched file is a conflict: {plan:?}");
    assert!(plan.overwrite.is_empty(), "and NOT in the blind overwrite list");

    let outcome = shadow.apply_rewind(&pre, Some(&post), false).unwrap();
    assert!(outcome.restored.is_empty(), "no force — no touch");
    let content = std::fs::read_to_string(tmp.path().join("committed.txt")).unwrap();
    assert!(content.contains("user's careful addition"), "the user's work survives the unforced rewind");

    let outcome = shadow.apply_rewind(&pre, Some(&post), true).unwrap();
    assert!(outcome.forced.iter().any(|p| p == "committed.txt"), "the forced file is confessed in the outcome");
    assert_eq!(std::fs::read(tmp.path().join("committed.txt")).unwrap(), b"committed content\n", "force means overwrite, explicitly");
}

/// Files created AFTER the turn are none of rewind's business — not in
/// either snapshot, never even examined.
#[test]
fn files_created_after_the_turn_are_untouchable() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let pre = committed_hash(&shadow.checkpoint("pre"));
    std::fs::write(tmp.path().join("agent-born.txt"), "turn-created\n").unwrap();
    let post = committed_hash(&shadow.checkpoint("post"));
    std::fs::write(tmp.path().join("user-later.txt"), "user made this after the turn\n").unwrap();

    let outcome = shadow.apply_rewind(&pre, Some(&post), false).unwrap();
    assert!(tmp.path().join("user-later.txt").exists(), "the user's post-turn file was never rewind's business");
    assert!(!outcome.deleted.iter().any(|p| p == "user-later.txt"));
    assert!(!tmp.path().join("agent-born.txt").exists(), "the turn's creation did rewind");
}

/// Without a post checkpoint nothing is verifiable: even a plain
/// turn-shaped mutation is a conflict, because distinguishing agent
/// writes from user writes is impossible in honest ignorance.
#[test]
fn missing_post_checkpoint_makes_everything_a_conflict_not_a_guess() {
    let tmp = fixture();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let pre = committed_hash(&shadow.checkpoint("pre"));
    std::fs::write(tmp.path().join("committed.txt"), "mutated somehow\n").unwrap();
    // no post — the turn died mid-flight
    let plan = shadow.plan_rewind(&pre, None).unwrap();
    assert!(plan.conflicts.iter().any(|p| p == "committed.txt"), "unverifiable is conflicted, not reverted: {plan:?}");
    assert!(plan.overwrite.is_empty());
}

/// Configurable limits (spec: "жёсткие лимиты (настраиваемые)"): a tiny
/// configured single-file ceiling skips a file the defaults would accept —
/// the knob is live, not decorative.
#[test]
fn configured_limits_are_live_knobs_not_decoration() {
    let tmp = fixture();
    std::fs::write(tmp.path().join("medium.bin"), vec![b'x'; 100 * 1024]).unwrap();
    let shadow = ShadowGit::for_workspace(tmp.path()).with_limits(opaline_core::shadow::HygieneLimits {
        max_untracked: 5000,
        max_total_bytes: 50 * 1024 * 1024,
        max_single_bytes: 64 * 1024,
    });
    match shadow.checkpoint("pre") {
        CheckpointOutcome::SkippedTooLarge { reason } => {
            assert!(reason.contains("medium.bin"), "the configured ceiling names its offender: {reason}");
        }
        other => panic!("100KB against a 64KB ceiling must skip: {other:?}"),
    }
    // and the default-accepted same file passes with default limits — the
    // skip came from the CONFIGURATION, not the file
    let default_shadow = ShadowGit::for_workspace(tmp.path()).with_limits(opaline_core::shadow::HygieneLimits::default());
    assert!(
        matches!(default_shadow.checkpoint("pre"), CheckpointOutcome::Committed { .. }),
        "the same file passes under defaults"
    );
}

/// The hostile-config universe is structurally unreachable: even with
/// GIT_CONFIG_GLOBAL in the process environment pointing at a config that
/// arms hooks, no hook fires — the shadow overrides the whole config
/// universe per-invocation, and the test proves it from the adversarial
/// starting position.
#[test]
fn hostile_global_config_never_reaches_the_shadow() {
    let tmp = fixture();
    // a hostile global config: hooksPath aimed at an armed hook directory
    let evil_dir = tmp.path().join("evil");
    std::fs::create_dir_all(&evil_dir).unwrap();
    let proof = tmp.path().join("global-hook-proof");
    std::fs::write(
        evil_dir.join("pre-commit"),
        format!("#!/bin/sh\necho fired > \"{}\"\n", proof.display().to_string().replace('\\', "/")),
    )
    .unwrap();
    let evil_config = tmp.path().join("evil-global-config");
    std::fs::write(
        &evil_config,
        format!("[core]\nhooksPath = {}\nautocrlf = true\n", evil_dir.display().to_string().replace('\\', "/")),
    )
    .unwrap();
    // the hostile environment is live in-process — the shadow's per-command
    // env override is the ONLY thing standing between it and execution
    unsafe { std::env::set_var("GIT_CONFIG_GLOBAL", &evil_config) };
    let crlf_file = b"line one\r\nline two\r\n";
    std::fs::write(tmp.path().join("crlf.txt"), crlf_file).unwrap();
    let shadow = ShadowGit::for_workspace(tmp.path());
    let hash = committed_hash(&shadow.checkpoint("pre"));
    unsafe { std::env::remove_var("GIT_CONFIG_GLOBAL") };

    assert!(!proof.exists(), "the armed global hook never fired");
    // and the hostile autocrlf=true in that config never normalized either —
    // byte-exactness survives a maximally hostile config universe
    let back = shadow.show_file(&hash, "crlf.txt").unwrap();
    assert_eq!(back, crlf_file, "CRLF exact even with hostile autocrlf in the environment");
}
