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
    // mtime granularity is milliseconds — the rewrite must land in a
    // DIFFERENT millisecond than the original write or the rescan
    // short-circuit structurally cannot tell them apart. The sleep
    // therefore separates the original write from the rewrite; on fast
    // CI machines the whole drop+rewrite sequence otherwise completes
    // inside one millisecond and the test flakes.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(
        tmp.path().join("notes/first.md"),
        "---\ntype: lesson\n---\n\nrewritten externally with an zebras inside",
    )
    .unwrap();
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

/// The semantic proof, same discipline as the cqs tests: the query's
/// vocabulary deliberately shares NO tokens with the target note, so a
/// correct ranking can only come from embeddings. The model is real —
/// fastembed downloads it once into the opaline cache dir, which is
/// exactly what the product does on first use.
#[test]
fn semantic_search_finds_by_concept_with_zero_lexical_overlap() {
    opaline_vault::embeddings::warm();
    if !opaline_vault::embeddings::is_ready() {
        eprintln!("embedding model unavailable (offline?) — skipping semantic proof");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    // Two notes with disjoint topics, Russian-language like the real
    // vault. Neither contains anything about "движок" or "двоеточие".
    vault
        .write(
            "lessons/embeddings-offline",
            &lesson_note(&["memory"], "fastembed гоняет onnx локально, multilingual e5-small, без сети и ключей. Модель греется в фоне, поиск не блокируется."),
        )
        .unwrap();
    vault
        .write(
            "lessons/verbatim-paths",
            &lesson_note(&["windows"], "verbatim префикс канонизированных путей ломает маунты внешних инструментов. strip перед передачей в docker или kern."),
        )
        .unwrap();
    // Embed synchronously — the test cannot use the background-warmup
    // contract, it IS the warmup path.
    let embedded = vault.embed_pending(32).unwrap();
    assert!(embedded >= 2, "both notes must embed: {embedded}");

    // The query shares ZERO tokens with the target note's text — FTS
    // finds nothing here at all; only the vector half can rank it.
    let hits = vault.search("движок контейнеров не понимает двоеточие в спецификации", 4).unwrap();
    assert!(!hits.is_empty(), "semantic half must surface something");
    assert_eq!(
        hits[0].path, "lessons/verbatim-paths.md",
        "the path/mount lesson must rank first for a mount-spec query: {:?}",
        hits.iter().map(|h| &h.path).collect::<Vec<_>>()
    );
}

#[test]
fn fts_still_carries_exact_terms_through_fusion() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault
        .write(
            "lessons/verbatim-paths",
            &lesson_note(&["windows"], "verbatim префикс ломает маунты. strip перед передачей."),
        )
        .unwrap();
    // Exact-term query: FTS precision must survive the fusion regardless
    // of whether the semantic half is warm in this process.
    let hits = vault.search("verbatim", 4).unwrap();
    assert!(!hits.is_empty(), "exact term must hit through any retrieval shape");
    assert_eq!(hits[0].path, "lessons/verbatim-paths.md");
}

#[test]
fn missing_embeddings_degrade_to_fts_not_errors() {
    // No warm() call in this test — searches must answer with whatever
    // exists, never error. This is the resilience contract locked.
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.write("lessons/anything", &lesson_note(&[], "some lesson content about retries")).unwrap();
    let hits = vault.search("retries", 4).unwrap();
    assert!(!hits.is_empty(), "FTS alone still answers");
    // embed_pending without a warm model is a no-op, not a failure.
    assert_eq!(vault.embed_pending(8).unwrap(), 0);
}

/// Quality verification against the REAL opaline vault — gated behind the
/// env var because a test must never depend on host paths. Copies the
/// vault into a tempdir (real data is read-only for us), embeds all of
/// it, and checks that conceptual Russian queries surface the lessons
/// they are ABOUT. Run: OPALINE_REAL_VAULT=D:/rust_projects/opaline/.opaline/vault cargo test -p opaline-vault real_vault -- --nocapture
#[test]
fn real_vault_semantic_quality() {
    let Some(real) = std::env::var_os("OPALINE_REAL_VAULT") else { return };
    if !opaline_vault::embeddings::is_ready() {
        opaline_vault::embeddings::warm();
        for _ in 0..300 {
            if opaline_vault::embeddings::is_ready() { break }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    if !opaline_vault::embeddings::is_ready() {
        eprintln!("model not ready — skipping real-vault quality check");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    copy_dir(std::path::Path::new(&real), tmp.path());
    let vault = Vault::open(tmp.path()).unwrap();
    let embedded = vault.embed_pending(256).unwrap();
    eprintln!("embedded {embedded} real notes");

    // (query, expected path fragment) — queries deliberately paraphrase
    // rather than quote the lessons.
    let cases: &[(&str, &str)] = &[
        ("не утверждай что задача выполнена пока сам не увидел результат", "verification-before-completion"),
        ("сначала падающий тест и только потом реализация", "tdd-iron-law"),
        ("воспроизведи и сузь причину вместо случайных исправлений вслепую", "systematic-debugging"),
    ];
    let mut passes = 0;
    for (query, expect) in cases {
        let hits = vault.search(query, 5).unwrap();
        let top: Vec<String> = hits.iter().map(|h| h.path.clone()).collect();
        let found = top.iter().any(|p| p.contains(expect));
        eprintln!("query `{query}` → {top:?} [{}]", if found { "HIT" } else { "miss" });
        if found { passes += 1 }
    }
    assert!(passes >= 2, "semantic quality on real data: {passes}/{} queries hit", cases.len());
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) {
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

// ── O7-01: path traversal is closed at every public operation ──
// The vault root is the whole world. These pins use REAL sentinels on
// a REAL filesystem because the filesystem is the product here — a
// validator that passes strings but leaks bytes is worse than none.

fn escape_vault(tmp: &tempfile::TempDir) -> opaline_vault::Vault {
    let root = tmp.path().join("vault");
    opaline_vault::Vault::open(&root).unwrap()
}

#[test]
fn dotdot_read_write_remove_never_touch_the_outside_sentinel() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = escape_vault(&tmp);
    // The sentinel lives one level above the vault root — exactly where
    // a "../" escape lands.
    let sentinel = tmp.path().join("outside.md");
    std::fs::write(&sentinel, "outside secret").unwrap();

    // read must error, never return the sentinel's content.
    let err = vault.read("../outside").expect_err("dotdot read must be rejected");
    assert!(err.to_string().contains("escape") || err.to_string().contains("relative"),
        "the error names the policy: {err}");

    // write must error and create nothing outside.
    vault.write("../outside_evil", &lesson_note(&[], "injected")).expect_err("dotdot write rejected");
    assert!(!tmp.path().join("outside_evil.md").exists(), "nothing written outside the vault");

    // remove must error and the sentinel survives untouched.
    vault.remove("../outside").expect_err("dotdot remove rejected");
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "outside secret", "sentinel intact");

    // Deep traversal chains collapse to the same rejection.
    for hostile in ["../../outside", "../../../etc/passwd", "a/../../b", "..\\..\\outside"] {
        assert!(vault.read(hostile).is_err(), "read rejects {hostile}");
        assert!(vault.remove(hostile).is_err(), "remove rejects {hostile}");
        assert!(!vault.exists(hostile), "exists is false for {hostile}");
    }
}

#[test]
fn absolute_paths_of_every_dialect_are_rejected_on_every_os() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = escape_vault(&tmp);
    // Validation is lexical and OS-independent — a vault written on
    // Windows is read on Linux, so BOTH dialects die on BOTH.
    for hostile in [
        "/etc/passwd",
        "/\\server\\share\\secret",
        "C:\\Windows\\win.ini",
        "c:/windows/win.ini",
        "D:\\x",
        "\\\\server\\share",
    ] {
        assert!(vault.read(hostile).is_err(), "read rejects {hostile}");
        assert!(vault.write(hostile, &lesson_note(&[], "x")).is_err(), "write rejects {hostile}");
        assert!(vault.remove(hostile).is_err(), "remove rejects {hostile}");
        assert!(!vault.exists(hostile), "exists false for {hostile}");
        assert!(vault.outgoing(hostile).is_err(), "outgoing rejects {hostile}");
    }
}

#[test]
fn malformed_empty_segments_are_rejected_not_healed() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = escape_vault(&tmp);
    for hostile in ["a//b", "/leading", "trailing/", " "] {
        assert!(vault.read(hostile).is_err(), "read rejects malformed {hostile:?}");
    }
    // Dot segments are the one harmless noise — dropped, not rejected.
    vault.write("lessons/./dotted", &lesson_note(&[], "body")).unwrap();
    assert!(vault.exists("lessons/dotted"));
}

#[test]
fn vault_internal_symlink_escape_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = escape_vault(&tmp);
    // Outside target with a secret; inside the vault a symlinked
    // directory pointing at it. Lexical validation is blind to this —
    // only the canonicalization half can see it.
    let outside = tmp.path().join("outside_dir");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.md"), "symlinked secret").unwrap();
    let link = tmp.path().join("vault").join("linked");
    std::fs::create_dir_all(tmp.path().join("vault")).unwrap();

    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&outside, &link).is_ok();
    #[cfg(windows)]
    let linked = {
        // Directory symlinks need privilege on Windows; junctions do
        // not. Try the symlink first, fall back to mklink /J — if both
        // fail the test skips honestly rather than proving nothing.
        if std::os::windows::fs::symlink_dir(&outside, &link).is_ok() {
            true
        } else {
            let status = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&link)
                .arg(&outside)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            matches!(status, Ok(s) if s.success()) && link.exists()
        }
    };
    if !linked {
        eprintln!("OPALINE-SKIP: cannot create symlinks/junctions on this host");
        return;
    }

    let err = vault.read("linked/secret").expect_err("symlink escape must be rejected");
    assert!(err.to_string().contains("symlink") || err.to_string().contains("escape"),
        "the error names the mechanism: {err}");
    vault.write("linked/evil", &lesson_note(&[], "x")).expect_err("write through symlink rejected");
    assert!(!outside.join("evil.md").exists(), "nothing written through the symlink");
}

#[test]
fn legitimate_nested_paths_still_work_after_hardening() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = escape_vault(&tmp);
    // The compat half of the pin: hardening must not eat the product.
    vault.write("procedures/deploy/checklist", &lesson_note(&["ops"], "Ship it.")).unwrap();
    assert!(vault.exists("procedures/deploy/checklist"));
    assert!(vault.exists("procedures/deploy/checklist.md"));
    let note = vault.read("procedures/deploy/checklist").unwrap();
    assert!(note.body.contains("Ship it"));
    vault.remove("procedures/deploy/checklist").unwrap();
    assert!(!vault.exists("procedures/deploy/checklist"));
}

// ── O7-02: supersede integrity + FTS fallback ──

#[test]
fn supersede_refuses_a_dangling_target() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.write("lessons/old-way", &lesson_note(&[], "The old way.")).unwrap();
    // No successor written — the chain must refuse to point at nothing,
    // because superseded notes drop out of search: a dangling marker is
    // knowledge made invisible with no replacement.
    let err = vault.supersede("lessons/old-way", "lessons/better-way").expect_err("dangling supersede refused");
    assert!(err.to_string().contains("does not exist"), "the refusal names the reason: {err}");
    // And the old note is unmarked — no half-applied chain.
    assert!(vault.read("lessons/old-way").unwrap().frontmatter.superseded_by.is_empty());
}

#[test]
fn superseded_notes_drop_out_of_default_search_and_surface_marked_on_demand() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.write("lessons/old-way", &lesson_note(&["deploy"], "Deploy the frobnicate manually every time.")).unwrap();
    vault.write("lessons/better-way", &lesson_note(&["deploy"], "Deploy the frobnicate with the script now.")).unwrap();
    vault.supersede("lessons/old-way", "lessons/better-way").unwrap();

    // Default retrieval: the stale lesson does not surface.
    let hits = vault.search("frobnicate", 10).unwrap();
    assert!(hits.iter().all(|h| !h.path.contains("old-way")), "superseded excluded by default: {:?}", hits.iter().map(|h| &h.path).collect::<Vec<_>>());
    assert!(hits.iter().any(|h| h.path.contains("better-way")), "the successor does surface");

    // Opted-in retrieval: the chain member surfaces, MARKED.
    let hits = vault.search("frobnicate with:superseded", 10).unwrap();
    let old = hits.iter().find(|h| h.path.contains("old-way")).expect("superseded visible when asked");
    assert!(!old.superseded_by.is_empty(), "carries the chain marker: {old:?}");
}

#[test]
fn fuzzy_fallback_rescues_and_sunk_searches_and_short_terms() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.write("lessons/unfrozen", &lesson_note(&[], "The pipeline stays unfrozen when the id column indexes early.")).unwrap();

    // AND-semantics sink: one absent term used to zero the whole search.
    // The fallback ORs — the note matching ANY term beats silence.
    let hits = vault.search("unfrozen nonexistenttermzzz", 10).unwrap();
    let hit = hits.iter().find(|h| h.path.contains("unfrozen")).expect("OR rescue finds the partially-matching note");
    assert!(hit.fuzzy, "honestly marked as fallback precision");

    // Short terms: "id" is two characters — no trigram token exists for
    // it, the ranked path is blind by construction. LIKE is not.
    let hits = vault.search("id", 10).unwrap();
    assert!(hits.iter().any(|h| h.path.contains("unfrozen") && h.fuzzy), "short-term rescue: {:?}", hits.iter().map(|h| &h.path).collect::<Vec<_>>());
}

#[test]
fn ranked_retrieval_still_beats_the_fallback_when_anything_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    vault.write("lessons/exact", &lesson_note(&[], "Exactness matters for retrieval quality.")).unwrap();
    // A clean single-term match takes the ranked path — no fuzzy marks.
    let hits = vault.search("exactness", 10).unwrap();
    assert!(!hits.is_empty(), "ranked hit present");
    assert!(hits.iter().all(|h| !h.fuzzy), "no fallback marks on the ranked path");
}

// ── O7-02: chunking — a lesson at the END of a long note is semantically alive ──

#[test]
fn chunker_keeps_short_notes_whole_and_splits_long_at_paragraphs_with_overlap() {
    // Short: exactly one chunk, byte-identical — the shape notes always had.
    let short = "a small note";
    assert_eq!(opaline_vault::chunk_note_text(short), vec![short.to_string()]);

    // Long: paragraphs of ~600 chars each, five of them — past the 2000 target.
    let para = |n: usize, fill: usize| format!("Paragraph {n}: {}", "x".repeat(fill));
    let paras: Vec<String> = (0..5).map(|i| para(i, 600)).collect();
    let long = paras.join("\n\n");
    let chunks = opaline_vault::chunk_note_text(&long);
    assert!(chunks.len() >= 2, "split happened: {} chunks", chunks.len());
    // Every paragraph survives whole in at least one chunk.
    for p in &paras {
        assert!(
            chunks.iter().any(|c| c.contains(p.as_str())),
            "paragraph survives whole somewhere: {} chars", p.len()
        );
    }
    // Overlap exists: consecutive chunks share seam content.
    for pair in chunks.windows(2) {
        let tail: String = pair[0].chars().rev().take(100).collect::<String>().chars().rev().collect();
        assert!(pair[1].contains(&tail[..50]), "seam overlap present");
    }
}

#[test]
fn long_note_end_lesson_is_semantically_findable() {
    if !opaline_vault::embeddings::is_ready() {
        // Try warming once — the model may already be downloaded.
        opaline_vault::embeddings::warm();
    }
    if !opaline_vault::embeddings::is_ready() {
        eprintln!("OPALINE-SKIP: embedding model unavailable — semantic chunk pin");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let vault = Vault::open(tmp.path()).unwrap();
    // The lesson lives at the END, past the old 1500-char cutoff —
    // pre-chunking this note's vector never saw it.
    let filler = " procedural filler text about deployments and releases.".repeat(80);
    let body = format!("{filler}\n\nThe zebra-cache must be purged before the equinox migration or lookups silently duplicate.");
    let mut note = lesson_note(&[], &body);
    note.frontmatter.note_type = "lesson".into();
    vault.write("lessons/long-note", &note).unwrap();
    // Embed synchronously — the warmer is a session-wiring concern, the
    // pass itself is the vault's.
    loop {
        match vault.embed_pending(32) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(e) => panic!("embed pass: {e}"),
        }
    }
    let hits = vault.search("zebra-cache purge equinox", 5).unwrap();
    assert!(
        hits.iter().any(|h| h.path.contains("long-note")),
        "the end-of-note lesson is semantically findable — pre-chunking it was invisible past 1500 chars: {:?}",
        hits.iter().map(|h| &h.path).collect::<Vec<_>>()
    );
}
