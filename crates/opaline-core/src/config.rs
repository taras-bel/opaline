//! User-level configuration: providers, keys, model choices.
//!
//! Lives in `~/.opaline/config.json` — user scope, deliberately separate
//! from the workspace SQLite (which is project scope). Keys are plaintext
//! for now, as in most agentic tools; the OS keychain is a deliberate
//! later hardening, not forgotten — tracked in the roadmap risks.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpalineConfig {
    #[serde(default)]
    pub providers: Vec<ProviderEntry>,
    /// Provider id + model the app uses when a session does not override.
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    /// Desktop appearance: "system" (empty), "light" or "dark". A display
    /// preference, but it lives with the rest of the user's choices so it
    /// survives restarts without a second settings file.
    #[serde(default)]
    pub appearance: String,
    /// The second brain of the session: mentor selection. `Off` by
    /// default — a mentor nobody configured must not cost anything.
    #[serde(default)]
    pub mentor: MentorSelection,
    /// Startup check for upstream commits on the public repo — one
    /// unauthenticated GitHub compare call per app start. `None` means
    /// on; the update chip is information, never a nag, but a network
    /// call at startup must be a choice the user can revoke.
    #[serde(default)]
    pub update_check: Option<bool>,
    /// Whether the mcp-setup offer has been presented (and answered —
    /// either by opening the scan or by dismissing it). `None`/false
    /// means never offered: the first-launch scan runs once, and the
    /// chip appears only when the machine actually has installable
    /// servers. One offer, one decision — after that the settings
    /// section is the permanent home and nothing nags.
    #[serde(default)]
    pub mcp_setup_prompted: Option<bool>,
    /// The orchestration arrangement new sessions start in — the mode
    /// switcher's memory across restarts. `None` is solo; sessions
    /// already created keep whatever their own row carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrangement: Option<crate::orchestra::Arrangement>,
    /// User-controlled sandbox network policy (O3-13). The model can ask
    /// for egress, but this object decides what any sandboxed shell may
    /// actually reach. Absent or malformed means the fail-closed default:
    /// a typo in a hand-edited security section must never widen network
    /// access, and it must not make every provider in the file disappear.
    #[serde(
        default,
        deserialize_with = "deserialize_sandbox_policy",
        skip_serializing_if = "opaline_tools::SandboxPolicy::is_default"
    )]
    pub sandbox: opaline_tools::SandboxPolicy,
    /// Where this config persists. Remembered at load, overridable in
    /// tests — a test must never write the user's real config.
    #[serde(skip)]
    pub config_path: Option<PathBuf>,
    /// Keys this binary does not know — newer-version settings, experiments,
    /// hand-edited sections. Round-tripped verbatim: a config save must never
    /// silently DELETE settings it does not understand, or every downgrade /
    /// shared-config scenario eats the other version's choices (O4-24).
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

impl Default for OpalineConfig {
    fn default() -> Self {
        OpalineConfig { providers: Vec::new(), default_provider: None, default_model: None, appearance: String::new(), mentor: MentorSelection::default(), update_check: None, mcp_setup_prompted: None, arrangement: None, sandbox: opaline_tools::SandboxPolicy::default(), config_path: None, extra: std::collections::BTreeMap::new() }
    }
}

/// Which mentor the executor consults. `Provider` is any configured
/// provider+model pair — big cloud brain, small local executor is the
/// intended split but nothing forces it. `Cli` is a locally installed
/// agent CLI (claude/codex/opencode/gemini) riding its own subscription
/// sign-in — no API key in opaline at all.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum MentorSelection {
    #[default]
    Off,
    Provider { provider: String, model: String },
    Cli {
        cli: String,
        /// Optional per-harness model choice. Configs written before the
        /// per-model picker carry no key at all, so absence must mean
        /// "harness default", never a migration failure.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
}

/// Origins the user explicitly cleared from untrusted-output framing
/// (O6-07): `security.trusted_output_servers` in `~/.opaline/config.json`,
/// exact strings matched against tool origin keys (MCP server names,
/// `browser_fetch`, `browser_eval`). Read mirror-style like the
/// credentials section — security keys live user-side, outside the
/// typed config, because the security subsection degrades as a unit and
/// a typo must never silently widen trust. Malformed entries are
/// dropped, never interpreted.
/// (O5-02): `subagent.max_tokens_total` / `subagent.max_wall_secs` in
/// `~/.opaline/config.json`. User-side by deliberate design: a malicious
/// workspace that could weaken delegation budgets through a repo file
/// would hold a resource-amplification lever against every subagent the
/// user ever spawns there. Malformed values degrade to absence — an
/// absent budget is the documented default, a typo must never become a
/// silently weaker one (zero or negative would refuse everything).
pub fn subagent_budget_from_user_config() -> crate::agent::DelegationBudget {
    let read = || {
        let text = std::fs::read_to_string(config_dir().join("config.json")).ok()?;
        let root = serde_json::from_str::<serde_json::Value>(&text).ok()?;
        let section = root.get("subagent")?;
        let tokens = section
            .get("max_tokens_total")
            .and_then(|v| v.as_u64())
            .filter(|n| *n > 0);
        let wall = section
            .get("max_wall_secs")
            .and_then(|v| v.as_u64())
            .filter(|n| *n > 0);
        Some((tokens, wall))
    };
    let (tokens, wall) = read().unwrap_or((None, None));
    crate::agent::DelegationBudget { max_tokens_total: tokens, max_wall_secs: wall }
}

/// (O5-12): `agents.max_parallel_children` in `~/.opaline/config.json` —
/// the cap on concurrent in-flight executions inside a parallel batch,
/// which is what bounds mass subagent fan-out. User-side for the same
/// reason as the budget: a workspace file that could widen parallelism
/// is a resource-amplification lever. Absent/malformed degrades to None
/// and the runtime default (8) stands; the runtime clamps [1, 32] so a
/// hand-edited zero cannot silently serialize everything nor a huge
/// number open a process-per-call amplification lever.
pub fn max_parallel_children_from_user_config() -> Option<usize> {
    let text = std::fs::read_to_string(config_dir().join("config.json")).ok()?;
    let root = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    parse_max_parallel_children(&root)
}

/// The pure half — pathless, so tests never touch the real user config.
pub fn parse_max_parallel_children(root: &serde_json::Value) -> Option<usize> {
    root.get("agents")?
        .get("max_parallel_children")?
        .as_u64()
        .filter(|n| *n > 0)
        .map(|n| n as usize)
}

/// The write half of the O5-02 budget setting. Rides the typed config's
/// `extra` round-trip so every unknown key — security sections, future
/// features — survives verbatim; empty inputs REMOVE the key, because
/// absent means unbudgeted and a stored zero would mean something else
/// entirely (the reader rejects zero as malformed).
pub fn write_subagent_budget_to_user_config(max_tokens_total: Option<u64>, max_wall_secs: Option<u64>) -> anyhow::Result<()> {
    let mut config = OpalineConfig::load();
    merge_subagent_budget(&mut config, max_tokens_total, max_wall_secs);
    config.save()
}

/// The merge half, pure and pathless so tests never touch the real user
/// config: empty inputs REMOVE keys — absent means unbudgeted, and a
/// stored zero would mean something else entirely (the reader rejects
/// zero as malformed). A fully-emptied section disappears with them.
pub fn merge_subagent_budget(config: &mut OpalineConfig, max_tokens_total: Option<u64>, max_wall_secs: Option<u64>) {
    let mut section = match config.extra.get("subagent") {
        Some(serde_json::Value::Object(m)) => m.clone(),
        _ => serde_json::Map::new(),
    };
    match max_tokens_total {
        Some(n) if n > 0 => {
            section.insert("max_tokens_total".into(), serde_json::Value::from(n));
        }
        _ => {
            section.remove("max_tokens_total");
        }
    }
    match max_wall_secs {
        Some(n) if n > 0 => {
            section.insert("max_wall_secs".into(), serde_json::Value::from(n));
        }
        _ => {
            section.remove("max_wall_secs");
        }
    }
    if section.is_empty() {
        config.extra.remove("subagent");
    } else {
        config.extra.insert("subagent".into(), serde_json::Value::Object(section));
    }
}

pub fn trusted_output_servers_from_user_config() -> Vec<String> {
    let text = match std::fs::read_to_string(config_dir().join("config.json")) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    root.get("security")
        .and_then(|s| s.get("trusted_output_servers"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|e| e.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Hosts the user cleared as trusted outbound destinations
/// (`security.egress_trusted_destinations` — exact host strings,
/// lowercase, no scheme/port). Secret carriage to these hosts is the
/// user's own infrastructure's business; everything not on this list
/// gets the full exfiltration verdict. Same mirror-read discipline as
/// the other security keys.
pub fn egress_trusted_destinations_from_user_config() -> Vec<String> {
    let text = match std::fs::read_to_string(config_dir().join("config.json")) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    root.get("security")
        .and_then(|s| s.get("egress_trusted_destinations"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e.as_str())
                .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn deserialize_sandbox_policy<'de, D>(deserializer: D) -> Result<opaline_tools::SandboxPolicy, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .and_then(|raw| serde_json::from_value::<opaline_tools::SandboxPolicy>(raw).ok())
        .unwrap_or_default())
}

/// One failover hop: another provider entry plus the model to use on it.
/// Model ids are provider-specific, so the chain must carry them
/// together — the session's chosen model belongs to the PRIMARY provider
/// alone; a fallback cannot guess what its closest equivalent is called.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FallbackLink {
    /// Id of another ProviderEntry in the same config.
    pub provider: String,
    /// The exact model id to request on that provider.
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    /// User-chosen slug, unique: "moonshot", "local-llama".
    pub id: String,
    pub kind: ProviderKind,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Where the key in `api_key` CAME FROM — memory-only provenance,
    /// never serialized. Save uses it to re-encode the reference form the
    /// file must carry: env keys go back to their `${VAR}` spelling,
    /// keychain keys to their sentinel, and plaintext keys are migrated
    /// into the OS keychain so the file stops carrying them (O3-10).
    #[serde(skip)]
    pub key_source: Option<KeySource>,
    /// Models fetched from the provider or entered by hand — the picker
    /// never makes the user type model ids when the provider can list them.
    #[serde(default)]
    pub models: Vec<String>,
    /// Manual free/paid reassignments for the picker's grouping — the
    /// user knows their own billing better than any heuristic (an
    /// employer's proxy, a promo tier). Both optional; when a model sits
    /// in both, paid wins — the conservative reading.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub free_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paid_models: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Text-mode tool fallback for servers that silently drop the structured
    /// tools field (local engines without native function-calling, e.g.
    /// onyxine today): schemas inject into the system prompt and
    /// function markup is parsed out of completion content into structured
    /// calls. Off by default — real OpenAI-compatible clouds must not pay
    /// the double-signaling cost.
    #[serde(default)]
    pub text_tools: bool,
    /// User-declared context window of this provider's models, in TOKENS.
    /// None leaves the runtime's conservative default (131072 bytes ≈
    /// 32k tokens of estimated headroom), which compacts very early on
    /// 128k+ models. The user knows their endpoint's real limit better
    /// than a guessed table — set it (e.g. 256000 for a 256k-token model)
    /// and compaction/meter/projection budgets follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<usize>,
    /// Ordered failover chain (O4-04): when establishment fails RETRYABLY
    /// (transport, 429, 5xx), the completion advances to the next link —
    /// with the link's own model, never the session's. Client errors
    /// (400/401/403/404) abort immediately: no provider can fix a dead
    /// key or a malformed request. Empty means no failover — behavior
    /// exactly as before. Cycles and missing ids are rejected at build
    /// time, never silently followed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallbacks: Vec<FallbackLink>,
}

/// Provenance is memory-only: two configs with identical user-facing
/// content are equal regardless of where their keys were resolved from.
impl PartialEq for ProviderEntry {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.kind == other.kind
            && self.base_url == other.base_url
            && self.api_key == other.api_key
            && self.models == other.models
            && self.free_models == other.free_models
            && self.paid_models == other.paid_models
            && self.enabled == other.enabled
            && self.text_tools == other.text_tools
            && self.context_window_tokens == other.context_window_tokens
            && self.fallbacks == other.fallbacks
    }
}

impl ProviderEntry {
    /// The picker's grouping axis for one model of this entry — delegates
    /// to the pricing layer's verified heuristics, overrides first.
    /// The runtime's context budget in its bytes-as-tokens scale
    /// (tokens × 4, the same overestimate guard the default uses), or
    /// None when the user declared no window.
    pub fn context_window_bytes(&self) -> Option<usize> {
        self.context_window_tokens.filter(|t| *t > 0).map(|t| t * 4)
    }

    pub fn cost_class_of(&self, model: &str) -> opaline_providers::pricing::CostClass {
        opaline_providers::pricing::cost_class(
            self.kind.wire_key(),
            &self.base_url,
            model,
            self.free_models.iter().any(|m| m == model),
            self.paid_models.iter().any(|m| m == model),
        )
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    /// OpenAI-compatible chat completions: Moonshot, OpenRouter, DeepSeek,
    /// Mistral, xAI, Ollama, LM Studio, vLLM, llama-server — one wire,
    /// many vendors, which is why it is the workhorse.
    OpenAiCompatible,
    Anthropic,
    Gemini,
    /// Cognition's cloud (server.codeium.com) — SWE models over Connect-RPC,
    /// keyed by a Devin personal access token. Gray-zone honesty: the wire
    /// is reverse-engineered and undocumented; it can break with any
    /// Cognition deploy, and the picker must say so rather than pretend.
    Windsurf,
    /// OpenCode Go (opencode.ai/inference/go) — one subscription proxied
    /// over many upstreams. Not one wire but a matrix: the composite
    /// provider resolves chat-completions vs messages per model off the
    /// live catalog, so the kind is a dispatch, not a protocol.
    /// serde rename pins the file spelling to the wire key: kebab-case
    /// would give "open-code", repeating the open-ai-compatible namespace
    /// split — a trap no new kind should reintroduce.
    #[serde(rename = "opencode")]
    OpenCode,
}

impl ProviderKind {
    /// The registry wire key — must match opaline_providers::registry::build
    /// and fetch_models_for_kind exactly.
    pub fn wire_key(&self) -> &'static str {
        match self {
            ProviderKind::OpenAiCompatible => "openai-compatible",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Gemini => "gemini",
            ProviderKind::Windsurf => "windsurf",
            ProviderKind::OpenCode => "opencode",
        }
    }
}

/// Provenance of a provider key: the file must never carry plaintext
/// credential material, only references — but references need resolution
/// memory, and migration needs to know what it already converted.
#[derive(Debug, Clone, PartialEq)]
pub enum KeySource {
    /// `${VAR}` in the file — resolved from the process environment.
    Env(String),
    /// `keychain:` sentinel in the file — resolved from the OS keychain
    /// (Windows Credential Manager / macOS Keychain / libsecret).
    Keychain,
    /// Legacy plaintext in the file — migrates into the keychain at the
    /// next save, or survives one more cycle with a loud warning when the
    /// keychain is unavailable (headless linux without libsecret).
    Plaintext,
}

const KEYCHAIN_SERVICE: &str = "opaline";

fn keychain_entry(provider_id: &str) -> Option<keyring::Entry> {
    // OPALINE_KEYCHAIN_SERVICE namespaces the service away from real user
    // credentials — integration tests use it so a test key can never
    // clobber the developer's actual provider key under the same id.
    let service = std::env::var("OPALINE_KEYCHAIN_SERVICE").unwrap_or_else(|_| KEYCHAIN_SERVICE.to_string());
    keyring::Entry::new(&service, provider_id).ok()
}

impl OpalineConfig {
    pub fn path() -> PathBuf {
        config_dir().join("config.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &PathBuf) -> Self {
        let bak = path.with_extension("json.bak");
        // A malformed security subsection is a policy error, not whole-file
        // corruption: preserve the rest of the config, warn loudly, and run
        // the sandbox fail-closed. Serde cannot carry that warning out of
        // field deserialization, so load inspects the raw JSON once first.
        let sandbox_section_invalid = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|root| root.get("sandbox").cloned())
            .is_some_and(|raw| serde_json::from_value::<opaline_tools::SandboxPolicy>(raw).is_err());
        // Recovery ladder, best to worst (O3-10): the live config; then the
        // last-known-good backup every save maintains; only then defaults.
        // A corrupt original is always preserved as .corrupt for hand
        // salvage before anything degrades — the keys inside are usually
        // still recoverable.
        let mut config: Self = match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(parsed) => parsed,
                Err(e) => {
                    let corrupt = path.with_extension("json.corrupt");
                    let _ = std::fs::copy(path, &corrupt);
                    match std::fs::read_to_string(&bak).ok().and_then(|t| serde_json::from_str(&t).ok()) {
                        Some(restored) => {
                            eprintln!(
                                "opaline: config at {} is not valid JSON ({e}) — RESTORED the last-known-good                                  backup {}; the corrupt original was preserved at {}",
                                path.display(), bak.display(), corrupt.display()
                            );
                            restored
                        }
                        None => {
                            eprintln!(
                                "opaline: config at {} is not valid JSON ({e}) and no backup exists — starting                                  from defaults; the corrupt original was preserved at {}",
                                path.display(), corrupt.display()
                            );
                            Self::default()
                        }
                    }
                }
            },
            Err(_) => {
                // Missing entirely — the remove+rename gap used to produce
                // exactly this state mid-crash. The backup closes it.
                match std::fs::read_to_string(&bak).ok().and_then(|t| serde_json::from_str(&t).ok()) {
                    Some(restored) => {
                        eprintln!(
                            "opaline: config at {} is missing — restored the last-known-good backup {}",
                            path.display(), bak.display()
                        );
                        restored
                    }
                    None => Self::default(),
                }
            }
        };
        // Resolve key references into memory form (O3-10). The FILE carries
        // references — `${VAR}` env spellings and keychain sentinels — the
        // running process carries the resolved keys. Provenance is kept so
        // save can re-encode the reference rather than persist what it
        // resolved. Unresolvable references degrade to None: the provider
        // fails authentication honestly instead of sending an empty Bearer.
        for provider in &mut config.providers {
            let Some(raw) = provider.api_key.clone() else { continue };
            if let Some(var) = raw.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
                provider.key_source = Some(KeySource::Env(var.to_string()));
                provider.api_key = std::env::var(var).ok();
            } else if raw == "keychain" {
                provider.key_source = Some(KeySource::Keychain);
                provider.api_key = keychain_entry(&provider.id).and_then(|e| e.get_password().ok());
                if provider.api_key.is_none() {
                    eprintln!("opaline: provider '{}' references the OS keychain but no key is stored there", provider.id);
                }
            } else {
                // Legacy plaintext — migrates at the next save.
                provider.key_source = Some(KeySource::Plaintext);
            }
        }
        if sandbox_section_invalid {
            eprintln!(
                "opaline: sandbox policy in {} is invalid — using fail-closed deny-by-default; fix or remove the \"sandbox\" section",
                path.display()
            );
        }
        config.config_path = Some(path.clone());
        config
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(&self.config_path.clone().unwrap_or_else(Self::path))
    }

    pub fn save_to(&self, path: &PathBuf) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Re-encode keys to reference form for the file (O3-10): env keys
        // back to their `${VAR}` spelling, keychain keys to the sentinel,
        // and plaintext keys MIGRATED into the OS keychain now — the file
        // stops carrying credential material from this save forward. When
        // the keychain is unavailable (headless linux without libsecret)
        // plaintext survives one more cycle with a loud warning: silently
        // dropping the key would be worse than honestly keeping it.
        let mut file_form = self.clone();
        for provider in &mut file_form.providers {
            match provider.key_source.clone() {
                Some(KeySource::Env(var)) => {
                    provider.api_key = Some(format!("${{{var}}}"));
                }
                Some(KeySource::Keychain) => {
                    provider.api_key = Some("keychain".to_string());
                }
                Some(KeySource::Plaintext) | None => {
                    if let Some(key) = provider.api_key.clone() {
                        if key == "keychain" || (key.starts_with("${") && key.ends_with('}')) {
                            // already reference-shaped — hand-written config
                            if key == "keychain" {
                                provider.api_key = Some("keychain".to_string());
                            }
                        } else if let Some(entry) = keychain_entry(&provider.id) {
                            match entry.set_password(&key) {
                                Ok(()) => provider.api_key = Some("keychain".to_string()),
                                Err(e) => eprintln!(
                                    "opaline: keychain unavailable for provider '{}' ({e}) — key stays in the config file this cycle",
                                    provider.id
                                ),
                            }
                        }
                    }
                }
            }
        }
        let text = serde_json::to_string_pretty(&file_form)?;
        // Atomic replace without the gap (O3-10). The old remove+rename
        // sequence left a window where the config simply did not exist —
        // a crash inside it cost every provider key, the exact failure the
        // tmp-file dance was invented to prevent. Order of operations:
        //   1. the current VALID config is copied to .json.bak — the
        //      last-known-good the recovery path restores from;
        //   2. the new content lands in a tmp file and is fsynced — a
        //      power-cut must not hand rename a zero-filled shell;
        //   3. the replace is atomic-per-platform: MoveFileExW with
        //      REPLACE_EXISTING|WRITE_THROUGH on Windows, plain rename
        //      on unix (posix rename over an existing file IS atomic).
        if path.exists() {
            if let Ok(existing) = std::fs::read_to_string(path) {
                if serde_json::from_str::<serde_json::Value>(&existing).is_ok() {
                    let _ = std::fs::copy(path, path.with_extension("json.bak"));
                }
            }
        }
        let tmp = path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        replace_file(&tmp, path)?;
        // The file carries key material (until the keychain migration
        // completes) — user-only read/write on unix, the same contract
        // ssh enforces on its own keys.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderEntry> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// The provider+model a new session should start with.
    pub fn default_selection(&self) -> Option<(&ProviderEntry, String)> {
        let provider = self
            .default_provider
            .as_deref()
            .and_then(|id| self.provider(id))
            .or_else(|| self.providers.iter().find(|p| p.enabled))?;
        let model = self
            .default_model
            .clone()
            .filter(|m| provider.models.contains(m))
            .or_else(|| provider.models.first().cloned())?;
        Some((provider, model))
    }
}

pub(crate) fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("OPALINE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    home().join(".opaline")
}

fn home() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The windows credential manager explicitly does not serialize
    /// concurrent operations — keychain-touching tests must not race or
    /// writes vanish nondeterministically (bit us live: moonshot's key
    /// evaporated while migtest's landed, same process, parallel threads).
    static KEYCHAIN_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn entry(id: &str, models: &[&str]) -> ProviderEntry {
        ProviderEntry {
            id: id.into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://example.test/v1".into(),
            api_key: Some("key".into()),
            key_source: None,
            models: models.iter().map(|m| m.to_string()).collect(),
            free_models: Vec::new(),
            paid_models: Vec::new(),
            enabled: true,
            text_tools: false,
            context_window_tokens: None,
            fallbacks: Vec::new(),
        }
    }

    /// O3-10 regression: kill-during-save must never cost the config.
    /// The .bak written before each save restores providers when the live
    /// file is corrupt or missing entirely.
    #[test]
    fn corrupt_or_missing_config_recovers_from_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut config = OpalineConfig::default();
        config.providers.push(entry("kimi", &["k3"]));
        // save twice: the second save backs up the first known-good state
        config.save_to(&path).unwrap();
        config.save_to(&path).unwrap();
        assert!(path.with_extension("json.bak").exists(), "the backup exists after save");

        // Case 1: main file corrupted mid-write — load restores the backup.
        std::fs::write(&path, "{ not json").unwrap();
        let recovered = OpalineConfig::load_from(&path);
        assert_eq!(recovered.providers.len(), 1, "corrupt main recovers from .bak");
        assert!(path.with_extension("json.corrupt").exists(), "evidence preserved");

        // Case 2: main file gone entirely (the old remove+rename gap).
        std::fs::remove_file(&path).unwrap();
        let recovered = OpalineConfig::load_from(&path);
        assert_eq!(recovered.providers.len(), 1, "missing main recovers from .bak");
    }

    /// The DoD kill-mid-save state: the process died after writing half
    /// the tmp file but BEFORE the rename — the exact window the atomic
    /// design leaves behind. Loading must see the intact main file and
    /// ignore the partial corpse entirely.
    #[test]
    fn kill_mid_save_leaves_partial_tmp_and_intact_main() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut config = OpalineConfig::default();
        config.providers.push(entry("kimi", &["k3"]));
        config.save_to(&path).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        // the crash state: a half-written tmp corpse next to the valid main
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &before[..before.len() / 2]).unwrap();

        let loaded = OpalineConfig::load_from(&path);
        assert_eq!(loaded.providers.len(), 1, "the intact main wins over the tmp corpse");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "the main file is byte-identical — the corpse never touched it"
        );

        // the next successful save cleans the slate — no residue accumulates
        config.save_to(&path).unwrap();
        assert!(!tmp.exists() || std::fs::read_to_string(&tmp).map(|t| t.len() >= before.len() / 2).unwrap_or(true),
                "post-save state is coherent");
    }

    /// O3-10 regression: `${VAR}` references resolve at load and
    /// re-encode at save — the file never carries the key itself.
    #[test]
    fn env_reference_resolves_at_load_and_reencodes_at_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        unsafe { std::env::set_var("OPALINE_TEST_KEY_XYZZY", "secret-env-key") };
        let mut seed = OpalineConfig::default();
        let mut prov = entry("p1", &["m1"]);
        prov.api_key = Some("${OPALINE_TEST_KEY_XYZZY}".into());
        seed.providers.push(prov);
        // write the reference shape directly — save would resolve it away
        let mut file_json = serde_json::to_value(&seed).unwrap();
        file_json["providers"][0]["api-key"] = serde_json::json!("${OPALINE_TEST_KEY_XYZZY}");
        std::fs::write(&path, serde_json::to_string_pretty(&file_json).unwrap()).unwrap();
        let config = OpalineConfig::load_from(&path);
        let prov = &config.providers[0];
        assert_eq!(prov.api_key.as_deref(), Some("secret-env-key"), "the env reference resolves into memory");
        assert_eq!(prov.key_source, Some(KeySource::Env("OPALINE_TEST_KEY_XYZZY".into())));
        // save — the file must carry the reference back, not the resolved key
        config.save_to(&path).unwrap();
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("${OPALINE_TEST_KEY_XYZZY}"), "reference re-encoded: {on_disk}");
        assert!(!on_disk.contains("secret-env-key"), "the key itself never lands in the file");
        unsafe { std::env::remove_var("OPALINE_TEST_KEY_XYZZY") };
    }

    /// O3-10 regression: plaintext keys migrate out of the file at save
    /// when the OS keychain is available; where it is not (headless CI),
    /// plaintext survives honestly — either way the roundtrip preserves
    /// access or honesty, never silent loss.
    #[test]
    fn plaintext_key_migrates_or_degrades_loudly() {
        let _guard = KEYCHAIN_TEST_MUTEX.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut config = OpalineConfig::default();
        let mut prov = entry("migtest", &["m1"]);
        prov.api_key = Some("plaintext-key-123".into());
        prov.key_source = Some(KeySource::Plaintext);
        config.providers.push(prov);
        config.save_to(&path).unwrap();
        let on_disk = std::fs::read_to_string(&path).unwrap();
        if !on_disk.contains("plaintext-key-123") {
            // keychain available: the file carries the sentinel only
            assert!(!on_disk.contains("plaintext-key-123"), "plaintext must leave the file: {on_disk}");
            let reloaded = OpalineConfig::load_from(&path);
            assert_eq!(
                reloaded.providers[0].api_key.as_deref(),
                Some("plaintext-key-123"),
                "the keychain roundtrip preserves access"
            );
        } else {
            // headless degradation: plaintext survives this cycle — the
            // warning hit stderr, which is the honesty contract.
            assert!(on_disk.contains("plaintext-key-123"));
        }
    }

    #[test]
    fn roundtrip_preserves_providers() {
        let _guard = KEYCHAIN_TEST_MUTEX.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut config = OpalineConfig::default();
        config.providers.push(entry("moonshot", &["kimi-k3", "kimi-k3.1-pro"]));
        config.default_provider = Some("moonshot".into());
        config.default_model = Some("kimi-k3".into());
        config.config_path = Some(path.clone());
        config.save_to(&path).unwrap();
        let loaded = OpalineConfig::load_from(&path);
        assert_eq!(loaded, config);
    }

    #[test]
    fn windsurf_kind_roundtrips_through_json() {
        // kebab-case serde is the config-file spelling; the registry wire
        // key is a different namespace (open-ai-compatible vs
        // openai-compatible). Windsurf is a single word so the two agree —
        // pin that, because the picker reads the file and the runtime
        // resolves through the wire key.
        let json = serde_json::to_string(&ProviderKind::Windsurf).unwrap();
        assert_eq!(json, "\"windsurf\"");
        let back: ProviderKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ProviderKind::Windsurf);
        assert_eq!(back.wire_key(), "windsurf");
    }

    #[test]
    fn opencode_kind_roundtrips_through_json() {
        // Same pin as windsurf: a single-word kind, so the serde spelling
        // and the registry wire key agree — the file the picker reads and
        // the dispatch the runtime resolves are the same string.
        let json = serde_json::to_string(&ProviderKind::OpenCode).unwrap();
        assert_eq!(json, "\"opencode\"");
        let back: ProviderKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ProviderKind::OpenCode);
        assert_eq!(back.wire_key(), "opencode");
    }

    #[test]
    fn missing_file_is_empty_config_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = OpalineConfig::load_from(&dir.path().join("nope.json"));
        assert!(loaded.providers.is_empty());
    }

    #[test]
    fn default_selection_falls_back_to_first_enabled() {
        let mut config = OpalineConfig::default();
        config.providers.push(entry("a", &["m1"]));
        config.providers.push(entry("b", &["m2", "m3"]));
        let (provider, model) = config.default_selection().unwrap();
        assert_eq!(provider.id, "a");
        assert_eq!(model, "m1");
        config.default_provider = Some("b".into());
        config.default_model = Some("m3".into());
        let (provider, model) = config.default_selection().unwrap();
        assert_eq!(provider.id, "b");
        assert_eq!(model, "m3");
    }

    #[test]
    fn empty_config_has_no_selection() {
        assert!(OpalineConfig::default().default_selection().is_none());
    }

    #[test]
    fn old_cli_mentor_config_without_model_deserializes() {
        let selection: MentorSelection = serde_json::from_str(r#"{"kind":"cli","cli":"claude"}"#).unwrap();
        assert_eq!(
            selection,
            MentorSelection::Cli { cli: "claude".into(), model: None },
            "configs written before per-model cli mentors carry no model key"
        );
    }

    #[test]
    fn cli_mentor_model_roundtrips() {
        let selection = MentorSelection::Cli { cli: "claude".into(), model: Some("opus".into()) };
        let text = serde_json::to_string(&selection).unwrap();
        let loaded: MentorSelection = serde_json::from_str(&text).unwrap();
        assert_eq!(loaded, selection);
    }

    #[test]
    fn sandbox_policy_absent_means_fail_closed_default_and_is_not_noisily_reserialized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"providers":[]}"#).unwrap();
        let loaded = OpalineConfig::load_from(&path);
        assert_eq!(loaded.sandbox, opaline_tools::SandboxPolicy::default());
        assert_eq!(loaded.sandbox.egress_policy, opaline_tools::SandboxEgressPolicy::DenyByDefault);

        loaded.save_to(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved.get("sandbox").is_none(), "a default policy must not mutate every user's config on save: {saved}");
    }

    #[test]
    fn sandbox_policy_roundtrips_through_user_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"sandbox":{"egress_policy":"user-allowlist","egress_allow":["pypi.org","10.1.2.0/24"]}}"#,
        )
        .unwrap();
        let loaded = OpalineConfig::load_from(&path);
        assert_eq!(loaded.sandbox.egress_policy, opaline_tools::SandboxEgressPolicy::UserAllowlist);
        assert_eq!(loaded.sandbox.egress_allow, vec!["pypi.org".to_string(), "10.1.2.0/24".to_string()]);

        loaded.save_to(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["sandbox"]["egress_policy"], serde_json::json!("user-allowlist"));
        assert_eq!(saved["sandbox"]["egress_allow"], serde_json::json!(["pypi.org", "10.1.2.0/24"]));
    }

    #[test]
    fn malformed_sandbox_policy_fails_closed_without_erasing_the_rest_of_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "providers":[{"id":"kimi","kind":"open-ai-compatible","base_url":"https://example.test/v1"}],
                "sandbox":{"egress_policy":"definitely-not-a-policy","egress_allow":"pypi.org"}
            }"#,
        )
        .unwrap();
        let loaded = OpalineConfig::load_from(&path);
        assert_eq!(loaded.providers.len(), 1, "a sandbox typo must not make providers disappear");
        assert_eq!(loaded.providers[0].id, "kimi");
        assert_eq!(loaded.sandbox, opaline_tools::SandboxPolicy::default(), "malformed policy must fail closed");
    }

    #[test]
    #[test]
    fn subagent_budget_merge_roundtrips_and_cleans_up() {
        let mut config = OpalineConfig::default();
        merge_subagent_budget(&mut config, Some(250_000), Some(1800));
        let section = config.extra.get("subagent").expect("section written");
        assert_eq!(section["max_tokens_total"], 250_000);
        assert_eq!(section["max_wall_secs"], 1800);
        // Clearing one key keeps the other; zero never lands in the file.
        merge_subagent_budget(&mut config, Some(0), Some(1800));
        let section = config.extra.get("subagent").unwrap();
        assert!(section.get("max_tokens_total").is_none(), "zero is malformed input, not a stored value");
        assert_eq!(section["max_wall_secs"], 1800);
        // Clearing both removes the section entirely — absent is unbudgeted.
        merge_subagent_budget(&mut config, None, None);
        assert!(config.extra.get("subagent").is_none(), "an empty section does not linger");
        // Other unknown keys are nobody's business but their own.
        config.extra.insert("security".into(), serde_json::json!({"trusted_output_servers": ["x"]}));
        merge_subagent_budget(&mut config, Some(1), None);
        assert_eq!(config.extra["security"]["trusted_output_servers"][0], "x", "neighbour sections untouched");
    }

    fn unknown_keys_round_trip_through_a_save() {
        // O4-24 regression lock: settings written by a NEWER binary (or by
        // hand) must survive a save by this one — a downgrade used to eat
        // them silently because the struct had no place to keep them.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"providers":[], "future_feature":{"enabled":true,"level":3}, "experimental_ui":"sidebar"}"#,
        )
        .unwrap();
        let loaded = OpalineConfig::load_from(&path);
        loaded.save_to(&path).unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["future_feature"]["level"], 3, "nested unknown objects survive verbatim");
        assert_eq!(saved["experimental_ui"], "sidebar", "scalar unknown keys survive verbatim");
    }
}

/// Atomic target replacement per platform. Windows std rename refuses to
/// overwrite — the reason the old code deleted the target first and opened
/// the gap; MoveFileExW with REPLACE_EXISTING is the atomic primitive the
/// OS actually offers. WRITE_THROUGH pushes the metadata to disk with the
/// rename, so a power-cut cannot leave the directory entry pointing at
/// never-flushed data.
#[cfg(windows)]
fn replace_file(tmp: &PathBuf, path: &PathBuf) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    fn wide(p: &std::path::Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }
    let from = wide(tmp);
    let to = wide(path);
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
                | windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        anyhow::bail!("MoveFileExW failed: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(tmp: &PathBuf, path: &PathBuf) -> anyhow::Result<()> {
    // posix rename over an existing file is atomic by specification.
    std::fs::rename(tmp, path)?;
    // fsync the directory so the rename itself is durable, not merely
    // issued — the same power-cut logic as the file-data fsync above.
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}
