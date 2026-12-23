//! Subscription intelligence: built-in provider presets and (in later
//! phases) detection of installed harnesses riding their own subscription
//! sign-ins. Data-only pure functions — no runtime machinery lives here.

use crate::config::{ProviderEntry, ProviderKind};

/// A built-in provider preset: the configuration sugar that turns "the
/// user pays for z.ai" into a configured provider in one command. Catalog
/// data is advisory — vendor docs are the authority when they drift.
pub struct ProviderPreset {
    /// The provider slug written to config: "zai".
    pub id: &'static str,
    /// Human label for reports and prompts.
    pub label: &'static str,
    /// Registry kind string: "anthropic" / "openai-compatible".
    pub kind: &'static str,
    pub base_url: &'static str,
    /// Where the user gets the key, e.g. "https://z.ai/manage-apikey".
    pub api_key_hint: &'static str,
}

/// The two z.ai wires. `zai` is the default: z.ai's anthropic-messages
/// endpoint is the better-documented wire. `zai-openai` is the documented
/// fallback — same key, one command away — for the day the anthropic-wire
/// reality disagrees with the docs.
///
/// The zai base_url carries `/v1` where z.ai's docs do not: they publish
/// `https://api.z.ai/api/anthropic` in the anthropic-SDK convention, where
/// the SDK itself appends `/v1/messages`. Opaline's client appends
/// `/messages` directly (its default base is `https://api.anthropic.com/v1`),
/// so the version prefix must live in the configured URL. Probed live
/// (2026-12-23): POST /api/anthropic/messages is a routing-level 404 while
/// /api/anthropic/v1/messages answers an anthropic-shaped 401 — the wire
/// root provably includes the v1.
static PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "zai",
        label: "z.ai GLM Coding Plan",
        kind: "anthropic",
        base_url: "https://api.z.ai/api/anthropic/v1",
        api_key_hint: "https://z.ai/manage-apikey",
    },
    ProviderPreset {
        id: "zai-openai",
        label: "z.ai GLM Coding Plan (OpenAI-compatible wire)",
        kind: "openai-compatible",
        base_url: "https://api.z.ai/api/coding/paas/v4",
        api_key_hint: "https://z.ai/manage-apikey",
    },
];

pub fn provider_presets() -> &'static [ProviderPreset] {
    PRESETS
}

/// Look a preset up by id or alias. Aliases are normalization, not a
/// table: case and punctuation are insignificant, so "z.ai", "ZAI" and
/// "z-ai" all land on the canonical "zai".
pub fn find_preset(id_or_alias: &str) -> Option<&'static ProviderPreset> {
    let needle = normalize(id_or_alias);
    if needle.is_empty() {
        return None;
    }
    PRESETS.iter().find(|p| normalize(p.id) == needle)
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Registry kind string → config enum. Lives next to the presets because
/// the preset table is its only consumer today; `None` is a data bug the
/// integrity test pins against, never user error.
pub fn parse_provider_kind(kind: &str) -> Option<ProviderKind> {
    match kind {
        "openai-compatible" => Some(ProviderKind::OpenAiCompatible),
        "anthropic" => Some(ProviderKind::Anthropic),
        "gemini" => Some(ProviderKind::Gemini),
        _ => None,
    }
}

/// Preset + key → config entry, the pure mapping at the heart of
/// `opaline providers add`. Models start empty — fetching them is a
/// network operation the caller performs (and degrades honestly about).
pub fn preset_entry(preset: &ProviderPreset, api_key: Option<String>) -> Option<ProviderEntry> {
    Some(ProviderEntry {
        id: preset.id.to_string(),
        kind: parse_provider_kind(preset.kind)?,
        base_url: preset.base_url.to_string(),
        api_key,
        models: Vec::new(),
        enabled: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_complete_and_findable() {
        let all = provider_presets();
        assert!(all.len() >= 2);
        let zai = find_preset("zai").unwrap();
        assert_eq!(zai.kind, "anthropic");
        // NOT the docs' bare /api/anthropic — opaline's client appends
        // /messages directly, so the version prefix lives in the base.
        assert_eq!(zai.base_url, "https://api.z.ai/api/anthropic/v1");
        let alt = find_preset("zai-openai").unwrap();
        assert_eq!(alt.kind, "openai-compatible");
        assert!(find_preset("nonexistent").is_none());
    }

    #[test]
    fn aliases_resolve_to_canonical_presets() {
        assert_eq!(find_preset("z.ai").unwrap().id, "zai");
        assert_eq!(find_preset("ZAI").unwrap().id, "zai");
    }

    #[test]
    fn every_preset_kind_is_a_known_provider_kind() {
        for preset in provider_presets() {
            assert!(
                parse_provider_kind(preset.kind).is_some(),
                "preset '{}' carries unknown kind '{}'",
                preset.id,
                preset.kind
            );
        }
    }

    #[test]
    fn preset_entry_maps_fields_and_kind() {
        let zai = find_preset("zai").unwrap();
        let entry = preset_entry(zai, Some("sk-test".into())).unwrap();
        assert_eq!(entry.id, "zai");
        assert_eq!(entry.kind, ProviderKind::Anthropic);
        assert_eq!(entry.base_url, zai.base_url);
        assert_eq!(entry.api_key.as_deref(), Some("sk-test"));
        assert!(entry.models.is_empty());
        assert!(entry.enabled);

        let alt = find_preset("zai-openai").unwrap();
        let entry = preset_entry(alt, None).unwrap();
        assert_eq!(entry.kind, ProviderKind::OpenAiCompatible);
        assert_eq!(entry.api_key, None);
    }
}
