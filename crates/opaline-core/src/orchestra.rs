//! Orchestration arrangements: who drives a session and how many agents
//! share its transcript. The types are persistence-first — they serialize
//! into the sessions row and the user config — so the serde shape is a
//! compatibility contract, not an implementation detail.

use serde::{Deserialize, Serialize};

/// One model of one provider — the atom every arrangement is built from.
/// Provider first: the same model id on two providers is two different
/// things (the arena taught that lesson before arrangements existed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

impl ModelRef {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        ModelRef { provider: provider.into(), model: model.into() }
    }
}

/// How a session's agents are arranged. `Solo` is the transparent case —
/// the session's existing provider/model selection drives as before, so
/// the variant carries nothing. `Mentor` inverts the old consult-mentor:
/// the strong model DRIVES and delegates to the ward. `Duo` is two peers
/// alternating in one shared transcript.
///
/// Serde: internally tagged so the column reads as
/// `{"mode":"mentor","driver":{...},"ward":{...}}` — inspectable in
/// sqlite without a decoder ring. Renaming a variant is a migration,
/// not a refactor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Arrangement {
    Solo,
    Mentor { driver: ModelRef, ward: ModelRef },
    Duo { a: ModelRef, b: ModelRef },
}

impl Default for Arrangement {
    fn default() -> Self {
        Arrangement::Solo
    }
}

impl Arrangement {
    /// The column encoding: empty string is solo — rows written before
    /// the arrangement column existed must read as the behavior they
    /// always had, never as a parse failure.
    pub fn to_column(&self) -> String {
        match self {
            Arrangement::Solo => String::new(),
            other => serde_json::to_string(other).unwrap_or_default(),
        }
    }

    /// Lenient on purpose: an empty or unreadable cell is solo. The column
    /// is written only by this app, so a corrupt cell means either manual
    /// sqlite surgery or a future arrangement read by an older binary —
    /// both are served better by a working solo session than by a session
    /// that refuses to open.
    pub fn from_column(cell: &str) -> Self {
        let trimmed = cell.trim();
        if trimmed.is_empty() {
            return Arrangement::Solo;
        }
        serde_json::from_str(trimmed).unwrap_or(Arrangement::Solo)
    }

    /// Short Russian label for the mode switcher and the transcript header.
    pub fn label(&self) -> &'static str {
        match self {
            Arrangement::Solo => "Соло",
            Arrangement::Mentor { .. } => "Ментор",
            Arrangement::Duo { .. } => "Дуо",
        }
    }

    /// Every model the arrangement needs wired — the wiring layer builds
    /// one runtime per distinct ref. Solo is empty because its model comes
    /// from the session selection, not the arrangement.
    pub fn model_refs(&self) -> Vec<&ModelRef> {
        match self {
            Arrangement::Solo => Vec::new(),
            Arrangement::Mentor { driver, ward } => vec![driver, ward],
            Arrangement::Duo { a, b } => vec![a, b],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_is_empty_and_empty_is_solo() {
        assert_eq!(Arrangement::Solo.to_column(), "");
        assert_eq!(Arrangement::from_column(""), Arrangement::Solo);
        assert_eq!(Arrangement::from_column("   "), Arrangement::Solo);
    }

    #[test]
    fn mentor_roundtrips_through_the_column() {
        let arrangement = Arrangement::Mentor {
            driver: ModelRef::new("windsurf", "swe-2-1-max"),
            ward: ModelRef::new("opencode", "kimi-k2.5-free"),
        };
        let cell = arrangement.to_column();
        assert!(cell.contains("\"mode\":\"mentor\""), "inspectable in sqlite: {cell}");
        assert_eq!(Arrangement::from_column(&cell), arrangement);
    }

    #[test]
    fn duo_roundtrips_and_labels() {
        let arrangement = Arrangement::Duo {
            a: ModelRef::new("windsurf", "swe-2-1"),
            b: ModelRef::new("opencode", "glm-5-free"),
        };
        assert_eq!(Arrangement::from_column(&arrangement.to_column()), arrangement);
        assert_eq!(arrangement.label(), "Дуо");
        assert_eq!(Arrangement::Solo.label(), "Соло");
    }

    #[test]
    fn corrupt_cells_degrade_to_solo_not_to_death() {
        assert_eq!(Arrangement::from_column("{not json"), Arrangement::Solo);
        assert_eq!(Arrangement::from_column("{\"mode\":\"council\"}"), Arrangement::Solo);
    }
}
