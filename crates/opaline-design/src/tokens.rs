//! The token schema — our compact, strict take on the idea open-design
//! proved: artifacts paste the brand's `:root` block verbatim and there
//! is no cascade behind it, so every token a shared component might
//! reference must exist in EVERY brand. The schema is therefore not a
//! style guide, it is a memory-safety contract for pasted CSS: a missing
//! token is a use-after-free in stylesheet form.
//!
//! Layers:
//! - identity: the brand's irreducible decisions — required, no fallback
//! - structure: type/space/rhythm — required, the grid of every layout
//! - slots: richer tiers — required but MAY alias `var(--sibling)`
//! - semantic: feedback colors — required, artifacts use them for state
//! - extensions: free, prefixed with the brand slug, never required

/// One schema entry: the token name and which layer binds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    Identity,
    Structure,
    Slot,
    Semantic,
}

#[derive(Debug, Clone, Copy)]
pub struct SchemaEntry {
    pub name: &'static str,
    pub layer: Layer,
    /// What the token is FOR — the validator's error messages quote this,
    /// because a token without a purpose is a token nobody fills honestly.
    pub purpose: &'static str,
}

/// The required schema. Compact on purpose: every entry must earn its
/// mandatory-ness by being referenced in shared component patterns.
pub const SCHEMA: &[SchemaEntry] = &[
    // ── identity ─────────────────────────────────────────────
    SchemaEntry { name: "--bg", layer: Layer::Identity, purpose: "page background" },
    SchemaEntry { name: "--fg", layer: Layer::Identity, purpose: "primary text on --bg" },
    SchemaEntry { name: "--accent", layer: Layer::Identity, purpose: "the brand's one decisive action color" },
    SchemaEntry { name: "--accent-on", layer: Layer::Identity, purpose: "text/icons ON the accent" },
    SchemaEntry { name: "--font-display", layer: Layer::Identity, purpose: "headlines, hero type" },
    SchemaEntry { name: "--font-body", layer: Layer::Identity, purpose: "body text, UI labels" },
    // ── structure ────────────────────────────────────────────
    SchemaEntry { name: "--text-sm", layer: Layer::Structure, purpose: "small print, captions" },
    SchemaEntry { name: "--text-base", layer: Layer::Structure, purpose: "body copy size" },
    SchemaEntry { name: "--text-lg", layer: Layer::Structure, purpose: "section headings" },
    SchemaEntry { name: "--text-xl", layer: Layer::Structure, purpose: "page titles" },
    SchemaEntry { name: "--space-1", layer: Layer::Structure, purpose: "tightest rhythm step" },
    SchemaEntry { name: "--space-2", layer: Layer::Structure, purpose: "inner padding of compact components" },
    SchemaEntry { name: "--space-4", layer: Layer::Structure, purpose: "default component padding" },
    SchemaEntry { name: "--space-8", layer: Layer::Structure, purpose: "section separation" },
    SchemaEntry { name: "--radius-md", layer: Layer::Structure, purpose: "default corner rounding" },
    SchemaEntry { name: "--container-max", layer: Layer::Structure, purpose: "maximum content width" },
    // ── slots ────────────────────────────────────────────────
    SchemaEntry { name: "--surface", layer: Layer::Slot, purpose: "cards, panels — may alias var(--bg)" },
    SchemaEntry { name: "--fg-2", layer: Layer::Slot, purpose: "secondary text — may alias var(--fg)" },
    SchemaEntry { name: "--muted", layer: Layer::Slot, purpose: "de-emphasized text, hints" },
    SchemaEntry { name: "--border", layer: Layer::Slot, purpose: "hairlines, dividers, input outlines" },
    // ── semantic ─────────────────────────────────────────────
    SchemaEntry { name: "--success", layer: Layer::Semantic, purpose: "positive feedback, valid states" },
    SchemaEntry { name: "--danger", layer: Layer::Semantic, purpose: "errors, destructive actions" },
];

/// Parse a `:root` block's custom property declarations. Forgiving of
/// everything CSS is forgiving of — comments, whitespace — because the
/// validator's job is checking substance, not enforcing formatting.
/// Returns (name, raw value) pairs in declaration order.
pub fn parse_root_tokens(css: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    // Strip block comments — line comments are not CSS and stay illegal.
    let mut cleaned = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        cleaned.push_str(&rest[..start]);
        match rest[start..].find("*/") {
            Some(end) => rest = &rest[start + end + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    cleaned.push_str(rest);

    let Some(root_start) = cleaned.find(":root") else {
        return out;
    };
    let Some(open) = cleaned[root_start..].find('{') else {
        return out;
    };
    let body = &cleaned[root_start + open + 1..];
    let end = body.find('}').unwrap_or(body.len());
    for decl in body[..end].split(';') {
        let decl = decl.trim();
        if let Some((name, value)) = decl.split_once(':') {
            let name = name.trim();
            if name.starts_with("--") {
                out.push((name.to_string(), value.trim().to_string()));
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum Violation {
    Missing { token: &'static str, purpose: &'static str },
    Empty { token: &'static str },
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Violation::Missing { token, purpose } => {
                write!(f, "{token} is missing — required as {purpose}")
            }
            Violation::Empty { token } => write!(f, "{token} is declared but empty"),
        }
    }
}

/// Validate a tokens.css against the schema. Every required token must
/// be declared and non-empty. Aliases (`var(--other)`) are legal values —
/// the slot layer exists for exactly that.
pub fn validate_tokens(css: &str) -> Vec<Violation> {
    let declared = parse_root_tokens(css);
    let mut violations = Vec::new();
    for entry in SCHEMA {
        match declared.iter().find(|(n, _)| n == entry.name) {
            None => violations.push(Violation::Missing {
                token: entry.name,
                purpose: entry.purpose,
            }),
            Some((_, value)) if value.is_empty() => {
                violations.push(Violation::Empty { token: entry.name });
            }
            _ => {}
        }
    }
    violations
}

/// The component-contract check: every `var(--x)` referenced in
/// components.html must be declared in tokens.css or be a schema-level
/// extension (brand-prefixed). A reference to nothing is a silent break
/// in every artifact that pastes the root — exactly what the schema
/// exists to prevent.
pub fn validate_component_references(components_html: &str, tokens_css: &str, brand_slug: &str) -> Vec<String> {
    let declared: std::collections::HashSet<String> =
        parse_root_tokens(tokens_css).into_iter().map(|(n, _)| n).collect();
    let mut undeclared = Vec::new();
    let mut rest = components_html;
    while let Some(pos) = rest.find("var(") {
        rest = &rest[pos + 4..];
        let Some(end) = rest.find([',', ')']) else {
            break; // unterminated var( — malformed input, stop scanning
        };
        if end == 0 {
            rest = &rest[1..];
            continue;
        }
        let name = rest[..end].trim().trim_start_matches("--").to_string();
        let full = format!("--{name}");
        rest = &rest[end..];
        if name.is_empty() {
            continue;
        }
        // Brand extensions are legal when prefixed — the brand owns them.
        if declared.contains(&full) || name.starts_with(&format!("{brand_slug}-")) {
            continue;
        }
        if !undeclared.contains(&full) {
            undeclared.push(full);
        }
    }
    undeclared
}
