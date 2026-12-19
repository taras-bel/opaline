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

    /// Cost of one usage report in USD. `cache_read` tokens are billed at
    /// the cache rate and subtracted from full-price input — providers
    /// report them as a subset of input.
    pub fn cost(&self, usage: &Usage) -> f64 {
        let full_price_input = usage.input.saturating_sub(usage.cache_read) as f64;
        (full_price_input * self.input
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kimi_k3_cost_math() {
        let pricing = pricing_for("kimi-k3").unwrap();
        let usage = Usage { input: 1_000_000, output: 100_000, cache_read: 800_000, cache_write: 0 };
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
    fn cache_read_never_exceeds_input() {
        // Defensive: a provider reporting more cache than input must not
        // produce negative cost.
        let pricing = pricing_for("kimi-k3").unwrap();
        let usage = Usage { input: 100, output: 0, cache_read: 500, cache_write: 0 };
        assert!(pricing.cost(&usage) >= 0.0);
    }
}
