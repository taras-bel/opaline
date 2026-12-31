//! Detection of installed agent CLI harnesses and the subscription
//! surfaces they unlock — the honest name for what this module is. What
//! detection actually means, stated once and never exaggerated downstream:
//!
//! - PRESENCE means the executable was found on PATH (or a fixed install
//!   location) by the mentor scan. Nothing more.
//! - AUTHENTICATED means a credential file the harness is documented to
//!   write at sign-in exists at its well-known path. Presence is a
//!   heuristic — expiry and validity are NOT verified, and some harnesses
//!   store credentials in the OS keychain instead of any file, which a
//!   file probe can never see. `Unknown` therefore means exactly what it
//!   says: sign-in status unknown, never "not signed in".
//! - No harness is ever probed by INVOKING it: half of them treat a bare
//!   launch as an interactive login prompt, and a hanging child is worse
//!   than an honest unknown.
//!
//! Data-only pure functions — no runtime machinery lives here.

use crate::config::{ProviderEntry, ProviderKind};
use crate::mentor::CliMentor;

/// A built-in provider preset: the configuration sugar that turns "the
/// user pays for z.ai" into a configured provider in one command. Catalog
/// data is advisory — vendor docs are the authority when they drift.
#[derive(Debug)]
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
    ProviderPreset {
        id: "windsurf",
        label: "Devin SWE models (windsurf cloud, free tier)",
        kind: "windsurf",
        // Explicit for transparency — the user should see where prompts go.
        // The registry treats this as a host override identical to the
        // built-in default, so the value is documentation, not configuration.
        base_url: "https://server.codeium.com",
        // No stable deep link verified — the path inside the app is the
        // honest instruction. The token is the SAME cog_ key the Devin MCP
        // server consumes, so a user who mounted devin already owns one.
        api_key_hint: "Devin → Settings → Devin API → personal access token (cog_...)",
    },
    ProviderPreset {
        id: "opencode",
        label: "OpenCode Go subscription (multi-upstream proxy)",
        kind: "opencode",
        // Explicit for transparency, same as windsurf: identical to the
        // provider's built-in default, so the value is documentation.
        base_url: "https://opencode.ai/inference/go",
        api_key_hint: "opencode.ai console → Go → api key (oc_sk_...)",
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
        "windsurf" => Some(ProviderKind::Windsurf),
        "opencode" => Some(ProviderKind::OpenCode),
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
        key_source: None,
        models: Vec::new(),
        free_models: Vec::new(),
        paid_models: Vec::new(),
        enabled: true,
        text_tools: false, context_window_tokens: None,
        // Preset entries are single-provider conveniences — failover is
        // the user's explicit configuration, never a silent default.
        fallbacks: Vec::new(),
    })
}

/// Sign-in evidence for one harness, as honestly graded as a file probe
/// allows. There is deliberately no `NotAuthenticated` variant: absence
/// of a file proves nothing (keychain-backed harnesses, env-var keys),
/// so the probe's negative is Unknown, never an accusation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStatus {
    /// The credential file the harness writes at sign-in exists. Expiry
    /// unverified — this is "signed in at some point", not "works now".
    Authenticated,
    /// No credential evidence at the paths we know, or no probe exists
    /// for this harness at all. The user may still be fully signed in.
    Unknown,
}

impl AuthStatus {
    pub fn label(self) -> &'static str {
        match self {
            AuthStatus::Authenticated => "sign-in: credential file present",
            AuthStatus::Unknown => "sign-in: unknown",
        }
    }
}

/// Well-known credential files per harness, relative to the user's home.
/// Every entry is a path the vendor's own documentation or install layout
/// evidences — qwen's is verified live on the development machine. Gaps
/// are deliberate: inventing probe paths would manufacture false Unknowns.
fn credential_probe_paths(cli_id: &str) -> &'static [&'static str] {
    match cli_id {
        // qwen-code is a gemini-cli fork sharing the oauth layout;
        // verified present on a machine with a working qwen sign-in.
        "qwen" => &[".qwen/oauth_creds.json"],
        "gemini" => &[".gemini/oauth_creds.json"],
        // codex writes auth.json on `codex login` with ChatGPT sign-in.
        // API-key users have no file — correctly Unknown, not a false negative accusation.
        "codex" => &[".codex/auth.json"],
        // claude code writes .credentials.json on Linux/macOS sign-in;
        // Windows sign-ins live in Credential Manager — file absent there
        // means Unknown either way, which is the honest answer.
        "claude" => &[".claude/.credentials.json"],
        // opencode documents its auth store under the XDG data home layout.
        "opencode" => &[".local/share/opencode/auth.json"],
        _ => &[],
    }
}

/// The probe itself, testable: home in, status out. Any one present
/// candidate suffices — the layouts are alternatives, not a checklist.
pub fn probe_auth_in(cli_id: &str, home: &std::path::Path) -> AuthStatus {
    for rel in credential_probe_paths(cli_id) {
        if home.join(rel).is_file() {
            return AuthStatus::Authenticated;
        }
    }
    AuthStatus::Unknown
}

fn probe_auth(cli_id: &str) -> AuthStatus {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else {
        return AuthStatus::Unknown;
    };
    probe_auth_in(cli_id, std::path::Path::new(&home))
}

/// One detected harness and every subscription surface it unlocks. The
/// detection itself is the mentor scan — presence is the configuration —
/// and this struct is the report-shaped view over it: the same data the
/// CLI report, the settings UI, and the installer summary all consume.
#[derive(Debug)]
pub struct HarnessSurfaces {
    /// Stable harness slug: "zcode", "claude", "qwen".
    pub cli_id: String,
    /// Human label carried over from detection: "qwen (cli)", "zcode/z.ai".
    pub label: String,
    /// Always true for detected harnesses today — they were found BY the
    /// mentor detection machinery, so the mentor surface is a tautology
    /// the report still prints: it is the surface that works right now.
    pub mentor: bool,
    /// The phase-3 contractor surface — reported false until delegation
    /// exists. Hardcoding the honest absence beats inventing a probe for
    /// a capability nothing implements yet.
    pub contractor: bool,
    /// The provider preset this harness's subscription implies, where one
    /// is known. zcode → zai is the only mapping today — see the match.
    pub provider_preset: Option<&'static ProviderPreset>,
    /// The harness's model catalog from detection, owned — advisory data,
    /// empty where selection is fixed or free-form.
    pub models: Vec<String>,
    /// Sign-in evidence — see the enum for exactly what each grade means.
    pub auth: AuthStatus,
}

/// Scan the real machine: PATH harnesses plus the fixed-install-location
/// probes (zcode) that never land on PATH.
pub fn detect_subscriptions() -> Vec<HarnessSurfaces> {
    surfaces_from_mentors(&crate::mentor::detect_cli_mentors())
}

/// Testable core: PATH string in, surfaces out. Covers the PATH-probed
/// harnesses exactly; zcode's fixed-location probe is not a function of
/// PATH, so the zcode mapping is pinned at the seam instead — see the
/// module tests.
pub fn detect_subscriptions_in(path_var: &str) -> Vec<HarnessSurfaces> {
    surfaces_from_mentors(&crate::mentor::detect_cli_mentors_in(path_var))
}

/// The pure seam both entry points feed: detected mentors in, surfaces
/// out. Kept slice-shaped so tests construct harness inputs directly —
/// zcode-shaped input included, which no fixture PATH can produce.
fn surfaces_from_mentors(mentors: &[CliMentor]) -> Vec<HarnessSurfaces> {
    mentors
        .iter()
        .map(|m| HarnessSurfaces {
            cli_id: m.id.clone(),
            label: m.label.clone(),
            mentor: true,
            contractor: false,
            provider_preset: preset_for_harness(&m.id),
            models: m.models.iter().map(|s| s.to_string()).collect(),
            auth: probe_auth(&m.id),
        })
        .collect()
}

/// Harness → implied subscription preset. One explicit arm on purpose:
/// zcode IS z.ai's harness — an installed zcode strongly implies a GLM
/// Coding Plan sign-in behind it, and the preset turns that sign-in's
/// vendor-sanctioned API surface into a configured provider in one
/// command. No other harness has such a mapping yet: claude/codex-class
/// subscriptions are locked inside their own harnesses with no sanctioned
/// third-party API surface, which is exactly what the phase-4 OAuth
/// integrations exist to widen. Absence here is honest data, not a gap
/// to paper over with guesses.
fn preset_for_harness(cli_id: &str) -> Option<&'static ProviderPreset> {
    match cli_id {
        "zcode" => find_preset("zai"),
        // An installed opencode implies the account behind it, and the Go
        // subscription's api keys are a sanctioned surface — the inference
        // proxy documents OPENCODE_API_KEY for exactly this use.
        "opencode" => find_preset("opencode"),
        _ => None,
    }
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

    #[test]
    fn credential_probe_grades_exactly_what_the_files_evidence() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        // nothing on disk — never an accusation, just unknown
        assert_eq!(probe_auth_in("qwen", home), AuthStatus::Unknown);
        // the documented file flips exactly the probed harness
        let qwen_dir = home.join(".qwen");
        std::fs::create_dir_all(&qwen_dir).unwrap();
        std::fs::write(qwen_dir.join("oauth_creds.json"), "{}").unwrap();
        assert_eq!(probe_auth_in("qwen", home), AuthStatus::Authenticated);
        // another harness's file does not leak across ids
        assert_eq!(probe_auth_in("gemini", home), AuthStatus::Unknown);
        // probe-less harnesses are unknown even with a full home —
        // inventing probe paths would manufacture false assurance
        assert_eq!(probe_auth_in("aider", home), AuthStatus::Unknown);
    }

    #[test]
    fn unknown_is_never_spelled_not_authenticated() {
        // the enum's honesty contract: no negative variant exists at all,
        // so no consumer can accuse a keychain-signed-in user of being logged out
        assert_eq!(AuthStatus::Unknown.label(), "sign-in: unknown");
    }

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

    fn mentor_fixture(id: &str, models: &[&'static str]) -> crate::mentor::CliMentor {
        crate::mentor::CliMentor {
            id: id.into(),
            label: format!("{id} (cli)"),
            program: std::path::PathBuf::from(format!("{id}.cmd")),
            args: Vec::new(),
            env: Vec::new(),
            stdin_prompt: false,
            model_mech: crate::mentor::ModelMech::Fixed,
            models: models.to_vec(),
            risk_note: None,
        }
    }

    #[test]
    fn zcode_detection_yields_zai_preset_hint() {
        // zcode never lands on PATH — its detection is a fixed-install-
        // location probe — so the mapping is pinned at the seam with a
        // zcode-shaped input rather than through a fixture PATH.
        let zcode = mentor_fixture("zcode", &[]);
        let surfaces = surfaces_from_mentors(&[zcode]);
        assert_eq!(surfaces.len(), 1);
        let z = &surfaces[0];
        assert_eq!(z.cli_id, "zcode");
        assert_eq!(
            z.provider_preset.map(|p| p.id),
            Some("zai"),
            "zcode IS z.ai's harness — an installed zcode implies a GLM plan"
        );
        assert!(z.mentor, "detection IS the mentor scan — everything detected is a mentor");
        assert!(!z.contractor, "contractor is a phase-3 surface — false until then");
    }

    #[test]
    fn empty_scan_is_empty_not_panicky() {
        assert!(detect_subscriptions_in("").is_empty());
    }

    #[test]
    fn path_fixture_detection_carries_owned_catalog_and_no_preset() {
        // The bare name probes on every platform: the empty extension is
        // in the probe list both on windows (after .exe/.cmd/.bat) and
        // elsewhere. The file never executes — detection is presence only.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("qwen"), b"").unwrap();
        let path_var = tmp.path().to_string_lossy().to_string();

        let surfaces = detect_subscriptions_in(&path_var);
        assert_eq!(surfaces.len(), 1, "exactly the fixture harness, nothing else: {surfaces:?}");
        let qwen = &surfaces[0];
        assert_eq!(qwen.cli_id, "qwen");
        assert_eq!(qwen.label, "qwen (cli)");
        assert!(qwen.provider_preset.is_none(), "only zcode carries a preset mapping today");
        // The catalog crosses the seam as owned Strings — detection hands
        // out &'static str, the report struct owns its data.
        assert_eq!(
            qwen.models,
            vec![
                "qwen3-coder-plus".to_string(),
                "qwen3-coder-flash".to_string(),
                "qwen3-coder-next".to_string(),
            ]
        );
    }

    #[test]
    fn garbage_path_entries_detect_nothing() {
        // Directories that do not exist and entries with no harness binary
        // must not panic or hallucinate — detection is presence-checked.
        let tmp = tempfile::tempdir().unwrap();
        let sep = if cfg!(windows) { ";" } else { ":" };
        let path_var = format!(
            "{}{sep}{}{sep}",
            tmp.path().join("nonexistent").display(),
            tmp.path().display(),
        );
        assert!(detect_subscriptions_in(&path_var).is_empty());
    }
}
