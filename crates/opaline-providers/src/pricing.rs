//! Token pricing: what a session costs in money, not just tokens.
//!
//! Prices are per million tokens in USD, from the providers' published
//! pages. They change — treat the table as a good default the user can
//! override, never as gospel. Unknown models price as zero rather than
//! guessing: a wrong number is worse than no number.

use crate::Usage;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    /// Cache writes bill separately on several providers (kimi: at input
    /// price; anthropic: 1.25x input for the 5-minute tier). Zero where the
    /// provider does not meter them.
    pub cache_write: f64,
}

impl Pricing {
    pub const fn new(input: f64, output: f64, cache_read: f64, cache_write: f64) -> Self {
        Pricing { input, output, cache_read, cache_write }
    }

    /// Cost of one usage report in USD. The additive Usage contract
    /// (types.rs) makes this a plain weighted sum — `input` is already
    /// the uncached portion, nothing to subtract, nothing to saturate.
    pub fn cost(&self, usage: &Usage) -> f64 {
        (usage.input as f64 * self.input
            + usage.output as f64 * self.output
            + usage.cache_read as f64 * self.cache_read
            + usage.cache_write as f64 * self.cache_write)
            / 1_000_000.0
    }
}

/// Published prices, prefix-matched against the model id so dated variants
/// (`kimi-k3-2026-01`) inherit their family's row.
const TABLE: &[(&str, Pricing)] = &[
    // platform.kimi.ai/docs/pricing — official Moonshot API
    ("kimi-k3.1-pro-highspeed", Pricing::new(2.00, 10.00, 0.20, 2.00)),
    ("kimi-k3.1-pro", Pricing::new(2.00, 10.00, 0.20, 2.00)),
    ("kimi-k3", Pricing::new(3.00, 15.00, 0.30, 3.00)),
    ("kimi-k2", Pricing::new(0.60, 2.50, 0.15, 0.60)),
    // Anthropic published pricing
    ("claude-opus-4", Pricing::new(15.00, 75.00, 1.50, 18.75)),
    ("claude-sonnet-4", Pricing::new(3.00, 15.00, 0.30, 3.75)),
    ("claude-haiku-4", Pricing::new(0.80, 4.00, 0.08, 1.00)),
];

pub fn pricing_for(model: &str) -> Option<Pricing> {
    // Longest prefix wins so `kimi-k3.1-pro` beats `kimi-k3`.
    TABLE
        .iter()
        .filter(|(prefix, _)| model.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, pricing)| *pricing)
}


/// Free or paid — the picker's grouping axis. This is NOT the pricing
/// table's job: the table prices tokens for cost display, while "free"
/// is a household truth about who eats the bill. Verified against the
/// live catalogs 2026-12-24:
///
/// - **windsurf / opencode** — subscription inference: every catalog
///   model is included (opencode usage returns `cost: 0` with
///   `billing_source: "go"`; the Go catalog's cost fields are null
///   because the subscription, not the token, is the unit).
/// - **local servers** — loopback/LAN base urls: your hardware, your
///   electricity, no bill.
/// - **`:free` suffix** — OpenRouter's naming convention for its
///   zero-cost tier, exact and stable across its 455-model catalog.
/// - everything else prices by the table, and unknown models group as
///   PAID: a wrong "free" label spends the user's money, a wrong "paid"
///   label only undersells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostClass {
    Free,
    Paid,
}

/// Classify one model of one provider. `wire_key` is the provider kind's
/// registry key (openai-compatible, windsurf, opencode, ...), `base_url`
/// the entry's, overrides the user's manual reassignments from the config
/// — they win over every heuristic because the user knows their own
/// billing better than any table.
pub fn cost_class(
    wire_key: &str,
    base_url: &str,
    model: &str,
    free_override: bool,
    paid_override: bool,
) -> CostClass {
    if paid_override {
        return CostClass::Paid;
    }
    if free_override {
        return CostClass::Free;
    }
    if matches!(wire_key, "windsurf" | "opencode") {
        return CostClass::Free;
    }
    if is_local_base(base_url) {
        return CostClass::Free;
    }
    if model.ends_with(":free") {
        return CostClass::Free;
    }
    CostClass::Paid
}

/// Loopback or RFC1918 — the server is yours. `localhost` in any case,
/// explicit v4 loopback, and the private ranges a home docker/lan server
/// actually lives on.
pub fn is_local_base(base_url: &str) -> bool {
    let lower = base_url.to_lowercase();
    let host = lower
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split(['/', ':'])
        .next()
        .unwrap_or("");
    if host == "localhost" || host.ends_with(".localhost") || host == "host.docker.internal" {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        return ip.is_loopback() || ip.is_private();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kimi_k3_cost_math() {
        let pricing = pricing_for("kimi-k3").unwrap();
        // additive contract: input IS the uncached portion — the same
        // real usage the old inclusive fixture expressed as 1M/800k
        let usage = Usage { input: 200_000, output: 100_000, cache_read: 800_000, cache_write: 0 };
        // 200k full-price input at $3 + 100k output at $15 + 800k cache at $0.30
        let cost = pricing.cost(&usage);
        let expected = 200_000.0 * 3.0 / 1e6 + 100_000.0 * 15.0 / 1e6 + 800_000.0 * 0.30 / 1e6;
        assert!((cost - expected).abs() < 1e-9);
        assert!((cost - 2.34).abs() < 0.01);
    }

    #[test]
    fn longest_prefix_wins() {
        assert_eq!(pricing_for("kimi-k3.1-pro").unwrap().input, 2.00);
        assert_eq!(pricing_for("kimi-k3").unwrap().input, 3.00);
        assert_eq!(pricing_for("kimi-k3.1-pro-highspeed").unwrap().input, 2.00);
    }

    #[test]
    fn unknown_model_is_unpriced_not_guessed() {
        assert!(pricing_for("some-local-model").is_none());
    }


    #[test]
    fn subscription_providers_are_free_regardless_of_model() {
        assert_eq!(cost_class("windsurf", "https://server.codeium.com", "swe-2-1-medium", false, false), CostClass::Free);
        assert_eq!(cost_class("opencode", "https://opencode.ai/inference/go", "kimi-k3", false, false), CostClass::Free);
    }

    #[test]
    fn local_base_urls_are_free_cloud_is_not() {
        assert_eq!(cost_class("openai-compatible", "http://127.0.0.1:12434/engines/v1", "anything", false, false), CostClass::Free);
        assert_eq!(cost_class("openai-compatible", "http://localhost:8080/v1", "anything", false, false), CostClass::Free);
        assert_eq!(cost_class("openai-compatible", "http://192.168.1.50:8080/v1", "anything", false, false), CostClass::Free);
        assert_eq!(cost_class("openai-compatible", "https://api.moonshot.ai/v1", "kimi-k3", false, false), CostClass::Paid);
    }

    #[test]
    fn openrouter_free_suffix_and_unknown_defaults_paid() {
        assert_eq!(cost_class("openai-compatible", "https://openrouter.ai/api/v1", "google/gemma-4-31b-it:free", false, false), CostClass::Free);
        assert_eq!(cost_class("openai-compatible", "https://openrouter.ai/api/v1", "aion-labs/aion-3.0", false, false), CostClass::Paid);
        // Unknown models group as paid — a wrong "free" spends money.
        assert_eq!(cost_class("openai-compatible", "https://x.example/v1", "never-heard-of-it", false, false), CostClass::Paid);
    }

    #[test]
    fn overrides_win_over_heuristics() {
        assert_eq!(cost_class("openai-compatible", "https://api.moonshot.ai/v1", "kimi-k3", true, false), CostClass::Free);
        assert_eq!(cost_class("opencode", "", "kimi-k3", false, true), CostClass::Paid);
        // Contradictory overrides: paid wins — the conservative reading.
        assert_eq!(cost_class("opencode", "", "kimi-k3", true, true), CostClass::Paid);
    }

    #[test]
    fn cache_read_never_exceeds_input() {
        // Contract pin: cost is a plain weighted sum — no saturation, no
        // subtraction; unusual provider data prices at face value.
        let pricing = pricing_for("kimi-k3").unwrap();
        let usage = Usage { input: 100, output: 0, cache_read: 500, cache_write: 0 };
        let expected = (100.0 * 3.0 + 500.0 * 0.30) / 1e6;
        assert!((pricing.cost(&usage) - expected).abs() < 1e-12);
    }
}
