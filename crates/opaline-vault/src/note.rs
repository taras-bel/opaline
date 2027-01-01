//! The note format (§3.1): plain markdown with YAML frontmatter — the
//! exact shape Obsidian reads, because the same directory must open in
//! real Obsidian without translation. Markdown is the source of truth;
//! everything indexed elsewhere is a rebuildable cache of these bytes.

use serde::{Deserialize, Serialize};

/// Knowledge types (§3.2). The stringly enum: serialized lowercase in
/// frontmatter, parsed leniently — an unknown type is still a note worth
/// keeping, never a parse failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NoteType {
    /// A fix card: problem → diagnosis → solution → files → verification → outcome.
    Episode,
    /// A generalization with confidence and a supersession chain.
    Lesson,
    /// A repeatable procedure — the promotion candidate toward SKILL.md.
    Procedure,
    /// Architecture, ADRs, glossary — the project's standing memory.
    ProjectNote,
    /// Auto-cards of files/sessions/workspaces/models.
    Entity,
    /// The day's journal across the fleet.
    Daily,
    /// What the user prefers — never confused with a one-off instruction.
    Preference,
    /// A skill card.
    Skill,
    /// Anything else — forward-compatible with notes Obsidian users write
    /// by hand, which have no type at all.
    #[serde(other)]
    Note,
}

impl NoteType {
    pub fn name(self) -> &'static str {
        match self {
            NoteType::Episode => "episode",
            NoteType::Lesson => "lesson",
            NoteType::Procedure => "procedure",
            NoteType::ProjectNote => "project-note",
            NoteType::Entity => "entity",
            NoteType::Daily => "daily",
            NoteType::Preference => "preference",
            NoteType::Skill => "skill",
            NoteType::Note => "note",
        }
    }
}

/// Provenance (§3.2): mandatory for agent-written notes — a fact without
/// its origin is a rumor. Humans writing in Obsidian leave these empty
/// and the vault doesn't punish them for it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Provenance {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace: String,
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub turn: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// O7-06: the note's content descends from attacker-influenceable
    /// material (an untrusted read happened in the writing context, or
    /// compaction blurred attribution conservatively). Written ONLY by
    /// the machine layer — the model cannot declare itself clean, and
    /// the write path overrides anything that was there before. Missing
    /// means unknown, which read-side policy treats as not-tainted:
    /// pre-O7-06 notes are the project's own history, not a threat.
    #[serde(default, skip_serializing_if = "is_false")]
    pub derived_from_untrusted: bool,
    /// Who authored the content: "agent" for tool writes, "user" for
    /// human writes through CLI/GUI surfaces. Empty predates the field.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub origin_kind: String,
    /// sha256 of the exact body stored — machine-computed at write time,
    /// so later drift between what was written and what is read is
    /// detectable instead of silent.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body_sha256: String,
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn u64_is_zero(v: &u64) -> bool {
    *v == 0
}

/// The frontmatter projection the vault understands. YAML is the wire
/// format; this struct is the semantic half — unknown keys round-trip
/// through `extra` so a hand-edited note never loses data to our parse.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Frontmatter {
    #[serde(default, rename = "type")]
    pub note_type: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated: String,
    /// Lesson confidence: low/medium/high as text — numbers invite false
    /// precision, and the doc's learning loop argues in words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub confidence: String,
    /// The supersession chain (§3.3): this note replaces the named one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub supersedes: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub superseded_by: String,
    #[serde(default, skip_serializing_if = "Provenance::is_empty")]
    pub provenance: Provenance,
    /// Everything we don't model — preserved verbatim.
    #[serde(flatten)]
    pub extra: serde_yaml::Mapping,
}

impl Provenance {
    fn is_empty(&self) -> bool {
        self.session.is_empty()
            && self.workspace.is_empty()
            && self.model.is_empty()
            && self.turn == 0
            && !self.derived_from_untrusted
            && self.origin_kind.is_empty()
            && self.body_sha256.is_empty()
    }
}

/// A note: frontmatter semantics plus the markdown body. `links` and
/// `embeds` are derived from the body, never serialized — the body is
/// their only representation, Obsidian-compatible by construction.
#[derive(Debug, Clone)]
pub struct Note {
    pub frontmatter: Frontmatter,
    pub body: String,
    /// `[[wiki-link]]` targets in order of appearance, display text stripped.
    pub links: Vec<String>,
    /// `![[embed]]` targets.
    pub embeds: Vec<String>,
    /// `#tags` found in the body — Obsidian counts these alongside the
    /// frontmatter ones, and so does the index.
    pub inline_tags: Vec<String>,
}

impl Note {
    pub fn parse(text: &str) -> anyhow::Result<Note> {
        let (frontmatter, body) = split_frontmatter(text)?;
        Ok(Note {
            frontmatter,
            links: extract_wiki_links(&body, false),
            embeds: extract_wiki_links(&body, true),
            inline_tags: extract_inline_tags(&body),
            body,
        })
    }

    /// Serialize back to the exact Obsidian shape: frontmatter fence,
    /// blank line, body. The round-trip is a round-trip — a parse-print
    /// cycle loses nothing semantic.
    pub fn render(&self) -> anyhow::Result<String> {
        let yaml = serde_yaml::to_string(&self.frontmatter)?;
        Ok(format!("---\n{yaml}---\n\n{}", self.body))
    }
}

/// Split the leading `---\n…\n---` fence. No fence means no frontmatter —
/// plain markdown is a valid note (typeless, tagless, still indexable),
/// which is what makes hand-written Obsidian content first-class.
fn split_frontmatter(text: &str) -> anyhow::Result<(Frontmatter, String)> {
    let trimmed = text.trim_start_matches('\u{feff}');
    if !trimmed.starts_with("---\n") && !trimmed.starts_with("---\r\n") {
        return Ok((Frontmatter::default(), text.to_string()));
    }
    let after_open = &trimmed[4..];
    let Some(close) = after_open.find("\n---") else {
        anyhow::bail!("frontmatter opens but never closes");
    };
    let yaml = &after_open[..close];
    // The body starts after the closing fence's line ending — one scan,
    // no trimming games: what follows the fence newline is the body,
    // byte for byte.
    let fence_line_start = close + 1; // at the '-' of the closing fence
    let after_fence = &after_open[fence_line_start..];
    let body = match after_fence.find('\n') {
        Some(i) => after_fence[i + 1..].to_string(),
        None => String::new(),
    };
    let frontmatter: Frontmatter = if yaml.trim().is_empty() {
        Frontmatter::default()
    } else {
        serde_yaml::from_str(yaml).map_err(|e| anyhow::anyhow!("frontmatter yaml: {e}"))?
    };
    Ok((frontmatter, body))
}

/// Wiki-link extraction, the actual Obsidian grammar: `[[target]]`,
/// `[[target|display]]`, heading refs `[[target#heading]]` keep only the
/// note part for linking purposes. Embeds are the same grammar with a
/// leading bang and mean inclusion, not reference.
pub(crate) fn extract_wiki_links(body: &str, embeds: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let (needle, skip) = if embeds { ("![[", 3) } else { ("[[", 2) };
        let Some(start) = rest.find(needle) else { break };
        // A plain [[ inside an embed ![[ must not double-count: when
        // scanning plain links, skip occurrences preceded by '!'.
        if !embeds && start > 0 && rest.as_bytes()[start - 1] == b'!' {
            rest = &rest[start + skip..];
            continue;
        }
        let content_start = start + skip;
        let Some(end) = rest[content_start..].find("]]") else { break };
        let raw = &rest[content_start..content_start + end];
        let target = raw.split('|').next().unwrap_or(raw).split('#').next().unwrap_or(raw).trim();
        if !target.is_empty() && !out.iter().any(|t| t == target) {
            out.push(target.to_string());
        }
        rest = &rest[content_start + end + 2..];
    }
    out
}

/// Inline `#tag` extraction — word-boundary hashtags outside code spans,
/// keeping it simple and honest: the Obsidian grammar is subtler, but a
/// hashtag after whitespace/start is the 95% shape.
pub(crate) fn extract_inline_tags(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in body.split_whitespace() {
        if let Some(tag) = word.strip_prefix('#') {
            let clean: String = tag.chars().take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '/').collect();
            if !clean.is_empty() && !out.iter().any(|t| t == &clean) {
                out.push(clean);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_body() {
        let text = "---\ntype: lesson\ntags:\n  - git\n  - fleet\nconfidence: high\n---\n\nThe lesson body.\n";
        let note = Note::parse(text).unwrap();
        assert_eq!(note.frontmatter.note_type, "lesson");
        assert_eq!(note.frontmatter.tags, vec!["git", "fleet"]);
        assert_eq!(note.frontmatter.confidence, "high");
        assert_eq!(note.body.trim(), "The lesson body.");
    }

    #[test]
    fn plain_markdown_is_a_valid_note() {
        let note = Note::parse("# Just a heading\n\nNo frontmatter here.\n").unwrap();
        assert_eq!(note.frontmatter.note_type, "");
        assert!(note.body.contains("Just a heading"));
    }

    #[test]
    fn wiki_links_extract_targets_not_display() {
        let note = Note::parse("See [[auth-fix|the auth fix]] and [[architecture#layers]]. Embedded: ![[diagram.canvas]].")
            .unwrap();
        assert_eq!(note.links, vec!["auth-fix", "architecture"]);
        assert_eq!(note.embeds, vec!["diagram.canvas"]);
    }

    #[test]
    fn round_trip_preserves_semantics() {
        let text = "---\ntype: episode\ntags:\n  - x\ncustom-key: custom-value\n---\n\nBody with [[link]].\n";
        let note = Note::parse(text).unwrap();
        let rendered = note.render().unwrap();
        let reparsed = Note::parse(&rendered).unwrap();
        assert_eq!(reparsed.frontmatter.note_type, "episode");
        assert_eq!(reparsed.frontmatter.tags, vec!["x"]);
        assert!(reparsed.body.contains("Body with [[link]]."));
        // Unknown keys survive the round trip — hand-edited notes never
        // lose data to our parse.
        let extra = &reparsed.frontmatter.extra;
        assert_eq!(
            extra.get(serde_yaml::Value::String("custom-key".into())),
            Some(&serde_yaml::Value::String("custom-value".into()))
        );
    }

    #[test]
    fn inline_tags_found_in_body() {
        let note = Note::parse("Fixed the thing. #bugfix #fleet/storage done.").unwrap();
        assert!(note.inline_tags.contains(&"bugfix".into()));
        assert!(note.inline_tags.contains(&"fleet/storage".into()));
    }

    #[test]
    fn taint_only_provenance_survives_the_render_parse_round_trip() {
        // Regression pin (O7-06): a provenance carrying ONLY the taint bit
        // — no session, no model — used to count as "empty" and vanish at
        // serialization, silently laundering tainted notes clean.
        let mut note = Note::parse("content").unwrap();
        note.frontmatter.provenance.derived_from_untrusted = true;
        let rendered = note.render().unwrap();
        assert!(rendered.contains("derived_from_untrusted"), "the bit serializes: {rendered}");
        let back = Note::parse(&rendered).unwrap();
        assert!(back.frontmatter.provenance.derived_from_untrusted, "and survives the round trip");
        // and the clean default serializes away — no noise in honest notes
        let clean = Note::parse("content").unwrap();
        assert!(!clean.render().unwrap().contains("derived_from_untrusted"));
    }
}
