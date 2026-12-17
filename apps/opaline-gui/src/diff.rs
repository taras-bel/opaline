//! Unified-diff parsing and per-hunk review.
//!
//! A review starts from the file as it is now (patch applied) and a set of
//! per-hunk decisions. To stay exact with context shifts, every hunk is first
//! reverse-applied to recover the pre-patch text, then the accepted hunks are
//! applied forward again. Hunk matching is line-exact and searches around the
//! expected position, so unrelated edits elsewhere in the file do not break
//! the review.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    /// ' ' context, '+' added, '-' removed.
    pub kind: char,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: usize,
    pub new_start: usize,
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Default)]
pub struct FilePatch {
    pub file: String,
    pub hunks: Vec<Hunk>,
}

impl FilePatch {
    pub fn added(&self) -> usize {
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == '+')
            .count()
    }
    pub fn removed(&self) -> usize {
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == '-')
            .count()
    }
}

/// Parse one file's unified patch (as returned by `vcs.diff` or
/// `session.diff`). Tolerant: unknown header lines are ignored.
pub fn parse_patch(file: &str, patch: &str) -> FilePatch {
    let mut out = FilePatch {
        file: file.to_string(),
        hunks: Vec::new(),
    };
    let mut cur: Option<Hunk> = None;
    for line in patch.lines() {
        if line.starts_with("@@") {
            if let Some(h) = cur.take() {
                out.hunks.push(h);
            }
            let (old_start, new_start) = parse_header(line);
            cur = Some(Hunk {
                old_start,
                new_start,
                header: line.to_string(),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(h) = cur.as_mut() else { continue };
        if line.starts_with("\\ No newline") {
            continue;
        }
        let (kind, text) = match line.chars().next() {
            Some(c @ (' ' | '+' | '-')) => (c, line[1..].to_string()),
            // Some producers strip the leading space of empty context lines.
            None => (' ', String::new()),
            _ => continue,
        };
        h.lines.push(DiffLine { kind, text });
    }
    if let Some(h) = cur.take() {
        out.hunks.push(h);
    }
    out
}

fn parse_header(line: &str) -> (usize, usize) {
    // @@ -old[,count] +new[,count] @@ ...
    let mut old = 0;
    let mut new = 0;
    for part in line.split_whitespace() {
        if let Some(v) = part.strip_prefix('-') {
            old = v.split(',').next().and_then(|n| n.parse().ok()).unwrap_or(0);
        } else if let Some(v) = part.strip_prefix('+') {
            new = v.split(',').next().and_then(|n| n.parse().ok()).unwrap_or(0);
        }
    }
    (old, new)
}

/// Expected old lines of a hunk (context + removed), or new lines when
/// reversing (context + added).
fn expected(h: &Hunk, reverse: bool) -> Vec<&str> {
    h.lines
        .iter()
        .filter(|l| {
            if reverse {
                l.kind == ' ' || l.kind == '+'
            } else {
                l.kind == ' ' || l.kind == '-'
            }
        })
        .map(|l| l.text.as_str())
        .collect()
}

/// Replacement lines for the matched block.
fn replacement(h: &Hunk, reverse: bool) -> Vec<String> {
    h.lines
        .iter()
        .filter(|l| {
            if reverse {
                l.kind == ' ' || l.kind == '-'
            } else {
                l.kind == ' ' || l.kind == '+'
            }
        })
        .map(|l| l.text.clone())
        .collect()
}

/// Find `needle` in `lines` near `around` (0-based), scanning forward from it
/// and then backward, and replace it with `repl`.
fn apply_one(lines: &mut Vec<String>, h: &Hunk, reverse: bool) -> Result<(), String> {
    let needle = expected(h, reverse);
    let repl = replacement(h, reverse);
    let around = if reverse {
        h.new_start
    } else {
        h.old_start
    }
    .saturating_sub(1)
    .min(lines.len());
    if needle.is_empty() {
        // New-file or pure-insertion hunk: there is nothing to match, the
        // replacement goes in at the hunk position.
        let at = around.min(lines.len());
        lines.splice(at..at, repl);
        return Ok(());
    }
    let matches_at = |lines: &[String], at: usize| -> bool {
        at + needle.len() <= lines.len()
            && lines[at..at + needle.len()]
                .iter()
                .zip(&needle)
                .all(|(a, b)| a == b)
    };
    let mut found = None;
    for at in around..=lines.len().saturating_sub(needle.len()) {
        if matches_at(lines, at) {
            found = Some(at);
            break;
        }
    }
    if found.is_none() {
        for at in (0..around.min(lines.len().saturating_sub(needle.len()) + 1)).rev() {
            if matches_at(lines, at) {
                found = Some(at);
                break;
            }
        }
    }
    let Some(at) = found else {
        return Err(format!(
            "hunk {} does not match the file content",
            h.header.trim()
        ));
    };
    lines.splice(at..at + needle.len(), repl);
    Ok(())
}

fn split(text: &str) -> (Vec<String>, bool) {
    let nl = text.ends_with('\n');
    let mut lines: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();
    if nl {
        lines.pop();
    }
    (lines, nl)
}

fn join(lines: &[String], nl: bool) -> String {
    let mut s = lines.join("\n");
    // An empty file stays empty even if its patched form ended with a newline.
    if nl && !lines.is_empty() {
        s.push('\n');
    }
    s
}

/// Apply a review: `current` is the file with the patch applied, `accepted`
/// has one decision per hunk (missing entries count as accepted). Returns the
/// reviewed text, where rejected hunks are undone.
pub fn apply_review(current: &str, patch: &FilePatch, accepted: &[bool]) -> Result<String, String> {
    let (mut lines, nl) = split(current);
    // 1. Recover the pre-patch text by reversing every hunk.
    for h in &patch.hunks {
        apply_one(&mut lines, h, true)?;
    }
    // 2. Re-apply only the accepted hunks.
    for (i, h) in patch.hunks.iter().enumerate() {
        if accepted.get(i).copied().unwrap_or(true) {
            apply_one(&mut lines, h, false)?;
        }
    }
    Ok(join(&lines, nl))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/sub/a.txt b/sub/a.txt
new file mode 100644
index 0000000..16c45ee
--- /dev/null
+++ b/sub/a.txt
@@ -0,0 +1 @@
+hello sub
";

    const MOD: &str = "diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,5 +1,6 @@
 fn main() {
-    let a = 1;
+    let a = 2;
+    let b = 3;
     println!(\"{a}\");
 }
@@ -10,3 +11,3 @@ fn tail() {
 keep
-old
+new
 end
";

    #[test]
    fn parses_hunks_and_counts() {
        let p = parse_patch("src/lib.rs", MOD);
        assert_eq!(p.hunks.len(), 2);
        assert_eq!(p.hunks[0].old_start, 1);
        assert_eq!(p.hunks[0].new_start, 1);
        assert_eq!(p.hunks[1].old_start, 10);
        assert_eq!(p.hunks[1].new_start, 11);
        assert_eq!(p.added(), 3);
        assert_eq!(p.removed(), 2);
        let n = parse_patch("sub/a.txt", PATCH);
        assert_eq!(n.hunks.len(), 1);
        assert_eq!(n.added(), 1);
        assert_eq!(n.removed(), 0);
    }

    fn current_after_patch() -> String {
        // The file with MOD applied.
        "fn main() {\n    let a = 2;\n    let b = 3;\n    println!(\"{a}\");\n}\nkeep\nnew\nend\n".to_string()
    }

    #[test]
    fn accept_all_keeps_the_file() {
        let p = parse_patch("src/lib.rs", MOD);
        let cur = current_after_patch();
        assert_eq!(apply_review(&cur, &p, &[true, true]).unwrap(), cur);
    }

    #[test]
    fn reject_all_restores_the_old_file() {
        let p = parse_patch("src/lib.rs", MOD);
        let cur = current_after_patch();
        let old = "fn main() {\n    let a = 1;\n    println!(\"{a}\");\n}\nkeep\nold\nend\n";
        assert_eq!(apply_review(&cur, &p, &[false, false]).unwrap(), old);
    }

    #[test]
    fn mixed_decisions_apply_per_hunk() {
        let p = parse_patch("src/lib.rs", MOD);
        let cur = current_after_patch();
        let one = apply_review(&cur, &p, &[true, false]).unwrap();
        assert!(one.contains("let a = 2;"));
        assert!(one.contains("let b = 3;"));
        assert!(one.contains("\nold\n"), "second hunk not reverted: {one}");
        let two = apply_review(&cur, &p, &[false, true]).unwrap();
        assert!(two.contains("let a = 1;"));
        assert!(two.contains("\nnew\n"));
    }

    #[test]
    fn new_file_can_be_rejected() {
        let p = parse_patch("sub/a.txt", PATCH);
        // Current content of a newly added file is the added line.
        assert_eq!(apply_review("hello sub\n", &p, &[false]).unwrap(), "");
        assert_eq!(apply_review("hello sub\n", &p, &[true]).unwrap(), "hello sub\n");
    }

    #[test]
    fn mismatch_is_an_error_not_corruption() {
        let p = parse_patch("src/lib.rs", MOD);
        let err = apply_review("completely different\n", &p, &[true, true]).unwrap_err();
        assert!(err.contains("does not match"));
    }

    #[test]
    fn missing_decisions_default_to_accept() {
        let p = parse_patch("src/lib.rs", MOD);
        let cur = current_after_patch();
        assert_eq!(apply_review(&cur, &p, &[]).unwrap(), cur);
    }

    #[test]
    fn hunk_matches_when_earlier_lines_changed() {
        let p = parse_patch("src/lib.rs", MOD);
        // Prepend an unrelated line: hunk positions shift by one.
        let mut cur = String::from("// new top comment\n");
        cur.push_str(&current_after_patch());
        let reviewed = apply_review(&cur, &p, &[true, false]).unwrap();
        assert!(reviewed.starts_with("// new top comment\n"));
        assert!(reviewed.contains("let a = 2;"));
        assert!(reviewed.contains("\nold\n"));
    }

    #[test]
    fn empty_patch_is_identity() {
        let p = parse_patch("x", "");
        assert_eq!(apply_review("abc\ndef\n", &p, &[]).unwrap(), "abc\ndef\n");
        assert_eq!(apply_review("no trailing newline", &p, &[]).unwrap(), "no trailing newline");
    }
}
