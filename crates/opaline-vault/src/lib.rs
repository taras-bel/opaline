//! # opaline-vault
//!
//! The knowledge subsystem (§3 of the product doc): an Obsidian-compatible
//! vault per repository — plain markdown notes with YAML frontmatter,
//! wiki-links, tags, and an FTS5 index that is a rebuildable cache of the
//! markdown truth. Model-agnostic by design: every provider reads and
//! writes the same files, so knowledge survives provider switches. The
//! same directory opens in real Obsidian; sync is git or any folder sync,
//! never a service we run.

pub mod note;
pub mod vault;

pub use note::{Frontmatter, Note, NoteType, Provenance};
pub use vault::{SearchHit, Vault};
