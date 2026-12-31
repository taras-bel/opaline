//! # opaline-vault
//!
//! The knowledge subsystem (§3 of the product doc): an Obsidian-compatible
//! vault per repository — plain markdown notes with YAML frontmatter,
//! wiki-links, tags, and an FTS5 index that is a rebuildable cache of the
//! markdown truth. Model-agnostic by design: every provider reads and
//! writes the same files, so knowledge survives provider switches. The
//! same directory opens in real Obsidian; sync is git or any folder sync,
//! never a service we run.

pub mod embeddings;
pub mod note;
pub mod vault;

pub use note::{Frontmatter, Note, NoteType, Provenance};
pub use vault::{SearchHit, Vault, chunk_note_text};

/// Where opaline keeps its large managed artifacts (embedding models,
/// tool binaries): `%APPDATA%\opaline` on Windows, `~/.opaline` elsewhere
/// — one place, same discipline as the cqs/browser binaries. None when
/// even the home directory is undeterminable.
pub fn opaline_data_dir() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        std::env::var("APPDATA").ok().map(|a| std::path::PathBuf::from(a).join("opaline"))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME").ok().map(|h| std::path::PathBuf::from(h).join(".opaline"))
    }
}
