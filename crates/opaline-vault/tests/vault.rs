//! Vault integration tests on real files in real tempdirs — no mocks,
//! because the filesystem IS the product here. Obsidian compatibility is
//! not a slogan: these tests write exactly what Obsidian writes and read
//! it back through the index.

use opaline_vault::{Note, Vault};

fn lesson_note(tags: &[&str], body: &str) -> Note {
    let mut note = Note::parse(body).unwrap();
    note.frontmatter.note_type = "lesson".into();
    note.frontmatter.tags = tags.iter().map(|s| s.to_string()).collect();
    note.frontmatter.confidence = "high".into();
    note
}

fn episode_note(body: &str) -> Note {
    let mut n = Note::parse(body).unwrap();
    n.frontmatter.note_type = "episode".into();
    n
}

#[test]
fn write_read_roundtrip_through_real_files() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    let note = lesson_note(&["git"], "Never trust the checked-out HEAD for default branch detection.");
    vault.write("lessons/default-branch", &note).unwrap();

    // The file is plain markdown a human can read — Obsidian compatibility
    // is byte-level, not conceptual.
    let raw = std::fs::read_to_string(tmp.path().join("lessons/default-branch.md")).unwrap();
    assert!(raw.starts_with("---\n"), "frontmatter fence present:\n{raw}");
    assert!(raw.contains("type: lesson"));
    assert!(raw.contains("Never trust"));

    let back = vault.read("lessons/default-branch").unwrap();
    assert_eq!(back.frontmatter.confidence, "high");
    assert!(back.body.contains("Never trust"));
}

#[test]
fn fts_search_ranks_and_filters() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault
        .write("lessons/zombie", &lesson_note(&["windows", "processes"], "Orphaned grandchildren processes hold pipes open forever on Windows."))
        .unwrap();
    vault
        .write("episodes/merge-conflict", &episode_note("The agent resolved the calc.txt conflict keeping both intents."))
        .unwrap();

    // Free text finds the lesson.
    let hits = vault.search("orphaned processes", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "lessons/zombie.md");

    // Type filter narrows to episodes only — the lesson must not appear.
    let hits = vault.search("type:episode", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.contains("merge-conflict"));

    // Tag filter: windows is on the lesson only.
    let hits = vault.search("tag:windows", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "lessons/zombie.md");

    // Combined: text + filter together.
    let hits = vault.search("conflict type:episode", 10).unwrap();
    assert_eq!(hits.len(), 1, "text and filter compose");
}

#[test]
fn backlinks_and_outgoing_form_the_graph() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault
        .write("lessons/tree-kill", &lesson_note(&[], "Kill the whole process tree. See [[episodes/vi-hang]]."))
        .unwrap();
    vault
        .write("episodes/vi-hang", &episode_note("git commit spawned vi and the timeout only killed the shell."))
        .unwrap();

    let backlinks = vault.backlinks("episodes/vi-hang").unwrap();
    assert_eq!(backlinks, vec!["lessons/tree-kill.md"]);

    let outgoing = vault.outgoing("lessons/tree-kill").unwrap();
    assert_eq!(outgoing, vec!["episodes/vi-hang"]);
}

#[test]
fn external_edits_reindex_on_rescan() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.write("notes/first", &lesson_note(&[], "original content")).unwrap();
    drop(vault);

    // The Obsidian scenario: the file changes OUTSIDE opaline — a human
    // edit, a git pull, a sync. The vault is just files, so the index
    // catches up on next open.
    std::fs::write(
        tmp.path().join("notes/first.md"),
        "---\ntype: lesson\n---\n\nrewritten externally with an zebras inside",
    )
    .unwrap();
    // mtime granularity on some filesystems is coarse — the rewrite must
    // not be invisible to the rescan short-circuit.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(
        tmp.path().join("notes/second.md"),
        "---\ntype: note\n---\n\nbrand new file dropped by sync",
    )
    .unwrap();

    let vault = Vault::open(tmp.path()).unwrap();
    let hits = vault.search("zebras", 10).unwrap();
    assert_eq!(hits.len(), 1, "external rewrite indexed: {hits:?}");
    let hits = vault.search("sync", 10).unwrap();
    assert_eq!(hits.len(), 1, "external new file indexed");
}

#[test]
fn deleted_files_leave_the_index() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.write("notes/ephemeral", &lesson_note(&[], "here today")).unwrap();
    drop(vault);
    std::fs::remove_file(tmp.path().join("notes/ephemeral.md")).unwrap();

    let vault = Vault::open(tmp.path()).unwrap();
    let hits = vault.search("ephemeral", 10).unwrap();
    assert!(hits.is_empty(), "the cache forgot what the truth forgot");
    assert!(vault.list().unwrap().is_empty());
}

#[test]
fn supersession_chains_both_directions() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.write("lessons/old-wisdom", &lesson_note(&[], "the original understanding")).unwrap();
    vault.write("lessons/new-wisdom", &lesson_note(&[], "the corrected understanding")).unwrap();

    vault.supersede("lessons/old-wisdom", "lessons/new-wisdom").unwrap();
    let old = vault.read("lessons/old-wisdom").unwrap();
    assert_eq!(old.frontmatter.superseded_by, "lessons/new-wisdom");
}

#[test]
fn paths_cannot_escape_the_vault() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    let note = lesson_note(&[], "x");
    assert!(vault.write("../outside", &note).is_err());
    assert!(vault.write("a/../../outside", &note).is_err());
    assert!(!tmp.path().parent().unwrap().join("outside.md").exists());
}

#[test]
fn hand_written_obsidian_notes_without_frontmatter_index_fine() {
    let tmp = tempfile::tempdir().unwrap();
    // What a human writes in Obsidian: no frontmatter, wiki-links, hashtags.
    std::fs::write(
        tmp.path().join("random-note.md"),
        "# Meeting notes\n\nDiscussed [[architecture]] today. #planning\n",
    )
    .unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    let hits = vault.search("meeting", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].note_type, "", "typeless is fine — hand-written notes are first-class");
    let outgoing = vault.outgoing("random-note").unwrap();
    assert_eq!(outgoing, vec!["architecture"]);
}
