//! The stack a design project compiles against. The USER chooses the
//! frontend and the backend at project creation (SolidJS is the
//! recommended default; the picker carries React, Vue, vanilla Vite and
//! Next.js; backends are none/Hono/Express). The stack is stored in the
//! studio manifest's opaque `domain` — this module gives it a typed
//! surface for the scaffold, the prompt contract and the inspector.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Frontend {
    Solid,
    React,
    Vue,
    Vanilla,
    Next,
}

impl Frontend {
    pub fn label(self) -> &'static str {
        match self {
            Frontend::Solid => "SolidJS",
            Frontend::React => "React",
            Frontend::Vue => "Vue",
            Frontend::Vanilla => "Vanilla Vite",
            Frontend::Next => "Next.js",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Frontend::Solid => "solid",
            Frontend::React => "react",
            Frontend::Vue => "vue",
            Frontend::Vanilla => "vanilla",
            Frontend::Next => "next",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "solid" => Some(Frontend::Solid),
            "react" => Some(Frontend::React),
            "vue" => Some(Frontend::Vue),
            "vanilla" => Some(Frontend::Vanilla),
            "next" => Some(Frontend::Next),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    None,
    Hono,
    Express,
}

impl Backend {
    pub fn label(self) -> &'static str {
        match self {
            Backend::None => "без бэкенда",
            Backend::Hono => "Hono",
            Backend::Express => "Express",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Backend::None => "none",
            Backend::Hono => "hono",
            Backend::Express => "express",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Backend::None),
            "hono" => Some(Backend::Hono),
            "express" => Some(Backend::Express),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSpec {
    pub frontend: Frontend,
    pub backend: Backend,
}

impl StackSpec {
    /// Every option the creation picker offers, in display order.
    pub const FRONTENDS: [Frontend; 5] = [
        Frontend::Solid,
        Frontend::React,
        Frontend::Vue,
        Frontend::Vanilla,
        Frontend::Next,
    ];
    pub const BACKENDS: [Backend; 3] = [Backend::None, Backend::Hono, Backend::Express];

    /// The default a new project carries: SolidJS, no backend.
    pub fn recommended() -> Self {
        StackSpec { frontend: Frontend::Solid, backend: Backend::None }
    }

    /// Read the stack out of the studio manifest's opaque `domain` value.
    /// None = the project predates stacks (a legacy single-file prototype).
    pub fn from_domain(domain: &serde_json::Value) -> Option<Self> {
        let stack = domain.get("stack")?;
        Some(StackSpec {
            frontend: Frontend::parse(stack.get("frontend")?.as_str()?)?,
            backend: Backend::parse(stack.get("backend")?.as_str()?)
                .unwrap_or(Backend::None),
        })
    }

    /// Write the stack into the same `domain` shape — lossless to the rest
    /// of the domain payload (the design brief lives beside it).
    pub fn into_domain(self, domain: &mut serde_json::Value) {
        if !domain.is_object() {
            *domain = serde_json::json!({});
        }
        domain["stack"] = serde_json::json!({
            "frontend": self.frontend.slug(),
            "backend": self.backend.slug(),
        });
    }

    /// Whether `npm run dev` serves through Vite (everything but Next,
    /// which runs its own dev server).
    pub fn uses_vite(self) -> bool {
        self.frontend != Frontend::Next
    }
}

/// The one port the API server listens on when a backend rides along.
/// Vite proxies `/api` here; Next rewrites here. One constant, both sides.
pub const API_PORT: u16 = 8787;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_roundtrip_preserves_other_payload() {
        let mut domain = serde_json::json!({ "brief": "лендинг для мастерской" });
        let spec = StackSpec { frontend: Frontend::Vue, backend: Backend::Hono };
        spec.into_domain(&mut domain);
        assert_eq!(domain["brief"], "лендинг для мастерской", "the brief survives");
        assert_eq!(StackSpec::from_domain(&domain).unwrap(), spec);
    }

    #[test]
    fn legacy_domain_reads_as_no_stack() {
        assert!(StackSpec::from_domain(&serde_json::json!({ "brief": "x" })).is_none());
        assert!(StackSpec::from_domain(&serde_json::json!({})).is_none());
    }

    #[test]
    fn unknown_slugs_are_not_stacks() {
        let bad = serde_json::json!({ "stack": { "frontend": "angular", "backend": "rails" } });
        assert!(StackSpec::from_domain(&bad).is_none(), "an unknown stack must not parse");
    }
}
