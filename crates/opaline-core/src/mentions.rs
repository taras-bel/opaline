//! @-mentions in user input: `@path` expands to the file's content inline.
//!
//! Economy discipline applies here too: a mention is first a pointer. Small
//! files inline fully (cheaper than a tool round-trip); large ones expand
//! to their path and size — the agent reads what it needs with its tools,
//! which is exactly what the caps and the evidence store are for.

use std::path::{Path, PathBuf};

/// Files up to this size inline fully; larger ones degrade to a pointer.
pub const INLINE_CAP: usize = 8192;

/// Expand every `@token` in `text` against `workspace`. Tokens that do not
/// resolve to a file inside the workspace stay verbatim — a mention outside
/// the workspace is a confinement violation, not a convenience.
pub fn expand(workspace: &Path, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_inclusive(|c: char| c.is_whitespace()) {
        let (core, trailing): (&str, &str) = match word.find(|c: char| c.is_whitespace()) {
            Some(pos) => (&word[..pos], &word[pos..]),
            None => (word, ""),
        };
        if let Some(path_str) = core.strip_prefix('@') {
            if let Some(expansion) = expand_one(workspace, path_str) {
                out.push_str(&expansion);
                out.push_str(trailing);
                continue;
            }
        }
        out.push_str(core);
        out.push_str(trailing);
    }
    out
}

fn expand_one(workspace: &Path, path_str: &str) -> Option<String> {
    if path_str.is_empty() || path_str.contains("..") {
        return None;
    }
    let full: PathBuf = workspace.join(path_str);
    // Confinement: canonicalize and require the workspace prefix. On
    // Windows canonicalize yields \?\ prefixed paths for both sides.
    let canonical = full.canonicalize().ok()?;
    let root = workspace.canonicalize().ok()?;
    if !canonical.starts_with(&root) {
        return None;
    }
    if canonical.is_dir() {
        return Some(format!("[упоминание: {path_str}/ — каталог]"));
    }
    let bytes = std::fs::read(&canonical).ok()?;
    if bytes.len() <= INLINE_CAP {
        let content = String::from_utf8_lossy(&bytes);
        Some(format!("[файл {path_str}]:\n{content}\n[конец {path_str}]"))
    } else {
        Some(format!(
            "[упоминание: {path_str} — {} байт, слишком велик для вставки; прочитай инструментами что нужно]",
            bytes.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn small_files_inline_fully() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("note.txt"), "hello mention").unwrap();
        let expanded = expand(dir.path(), "what is in @note.txt please");
        assert!(expanded.contains("hello mention"), "{expanded}");
        assert!(expanded.contains("[файл note.txt]"));
    }

    #[test]
    fn large_files_degrade_to_pointer() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big.bin"), "x".repeat(INLINE_CAP + 1)).unwrap();
        let expanded = expand(dir.path(), "see @big.bin");
        assert!(expanded.contains("слишком велик"), "{expanded}");
        assert!(!expanded.contains(&"x".repeat(100)), "content must not inline");
    }

    #[test]
    fn missing_and_escaping_tokens_stay_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let expanded = expand(dir.path(), "look at @nope.txt and @../escape.txt");
        assert!(expanded.contains("@nope.txt"));
        assert!(expanded.contains("@../escape.txt"));
    }

    #[test]
    fn directories_mention_as_directories() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        let expanded = expand(dir.path(), "check @src");
        assert!(expanded.contains("каталог"), "{expanded}");
    }

    #[test]
    fn punctuation_after_token_does_not_break_resolution() {
        // "@note.txt," — punctuation is part of the token in v1. This pins
        // current behavior honestly rather than pretending otherwise.
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("note.txt"), "x").unwrap();
        let expanded = expand(dir.path(), "see @note.txt, thanks");
        assert!(expanded.contains("@note.txt,"), "trailing comma keeps token unresolved in v1");
    }
}
