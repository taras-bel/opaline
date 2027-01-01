//! opaline-skills — SKILL.md skills: procedures that became executable.
//!
//! A skill is a directory holding a `SKILL.md` frontmatter (name, description)
//! plus a markdown body living in `<repo>/.opaline/skills/<slug>/`. Skills
//! travel with the project through git, exactly like the vault, and exactly
//! like the vault they are model-agnostic: plain markdown, readable by
//! any LLM. The crate provides parsing, validation, cataloguing, composition,
//! registry, and analytics — split into focused modules:
//!
//! - `skill` — the skill itself: parsing, scanning, catalog, writers
//! - `activation` — per-workspace activation records (contract enforcement)
//! - `graph` — dependency composition: load order, cycle detection
//! - `registry` — remote sources and installation
//! - `analytics` — invocation telemetry and success rates
//!
//! The public surface is re-exported flat — consumers see `opaline_skills::scan`
//! regardless of which module owns the implementation.

#![allow(clippy::too_many_arguments)]

mod activation;
mod analytics;
mod graph;
mod registry;
mod resolve;
mod skill;

pub use activation::{activated_slugs, activation_file, missing_requires, record_activation};
pub use analytics::{InvocationRecord, SkillAnalytics, SkillStats};
pub use graph::SkillGraph;
pub use registry::{RegistrySource, SkillMetadata, SkillRegistry, SourceKind};
pub use resolve::{resolve_activation, ResolveError, MAX_ACTIVATION_SKILLS};
pub use skill::{catalog, scan, write_skill, write_skill_full, Skill};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn test_parse_valid_skill() {
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("test-skill");
        fs::create_dir(&skill_dir).unwrap();
        let skill_md = skill_dir.join("SKILL.md");
        let content = r#"---
name: Test Skill
description: A test skill
version: "2.0"
complexity: high
estimated_time: "30m"
state: experimental
tags:
  - test
  - demo
requires:
  - "src/**/*.rs"
depends_on:
  - debug-skill
  - git-skill
---
# Test Skill

Do the thing.
"#;
        fs::write(&skill_md, content).unwrap();

        let skill = Skill::parse("test-skill", content, skill_dir.clone()).unwrap();
        assert_eq!(skill.slug, "test-skill");
        assert_eq!(skill.name, "Test Skill");
        assert_eq!(skill.version, "2.0");
        assert_eq!(skill.complexity, "high");
        assert_eq!(skill.estimated_time, "30m");
        assert_eq!(skill.state, "experimental");
        assert_eq!(skill.tags, vec!["test", "demo"]);
        assert_eq!(skill.requires, vec!["src/**/*.rs"]);
        assert_eq!(skill.depends_on, vec!["debug-skill", "git-skill"]);
        assert_eq!(skill.path, skill_dir);
    }

    #[test]
    fn test_frontmatterless_markdown_is_a_valid_skill() {
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("bare");
        fs::create_dir(&skill_dir).unwrap();
        let content = "# Bare Skill\n\nJust markdown, no frontmatter.";
        let skill = Skill::parse("bare", content, skill_dir).unwrap();
        assert_eq!(skill.slug, "bare");
        assert_eq!(skill.name, "bare");
        assert_eq!(skill.version, "1.0");
        assert_eq!(skill.complexity, "medium");
        assert_eq!(skill.estimated_time, "10m");
        assert_eq!(skill.state, "approved");
        assert!(skill.tags.is_empty());
        assert!(skill.depends_on.is_empty());
    }

    #[test]
    fn test_new_fields_override_defaults() {
        let content = r#"---
name: Custom
description: custom
version: "3.1.4"
complexity: low
estimated_time: "5m"
state: draft
tags: [a, b]
depends_on: [other]
---
body
"#;
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("custom");
        fs::create_dir(&skill_dir).unwrap();
        let skill = Skill::parse("custom", content, skill_dir).unwrap();
        assert_eq!(skill.version, "3.1.4");
        assert_eq!(skill.complexity, "low");
        assert_eq!(skill.estimated_time, "5m");
        assert_eq!(skill.state, "draft");
        assert_eq!(skill.tags, vec!["a", "b"]);
        assert_eq!(skill.depends_on, vec!["other"]);
    }

    #[test]
    fn test_validates_invalid_complexity() {
        let content = r#"---
name: Bad
description: test
complexity: extreme
---
body
"#;
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("bad");
        fs::create_dir(&skill_dir).unwrap();
        let err = Skill::parse("bad", content, skill_dir).unwrap_err();
        assert!(err.to_string().contains("complexity"));
    }

    #[test]
    fn test_validates_invalid_estimated_time() {
        let content = r#"---
name: Bad
description: test
estimated_time: "30 minutes"
---
body
"#;
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("bad");
        fs::create_dir(&skill_dir).unwrap();
        let err = Skill::parse("bad", content, skill_dir).unwrap_err();
        assert!(err.to_string().contains("estimated_time"));
    }

    #[test]
    fn test_validates_invalid_state() {
        let content = r#"---
name: Bad
description: test
state: invalid-state
---
body
"#;
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("bad");
        fs::create_dir(&skill_dir).unwrap();
        let err = Skill::parse("bad", content, skill_dir).unwrap_err();
        assert!(err.to_string().contains("state"));
    }

    #[test]
    fn test_validates_self_dependency() {
        let content = r#"---
name: Self Dep
description: test
depends_on: [self-dep]
---
body
"#;
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("self-dep");
        fs::create_dir(&skill_dir).unwrap();
        let err = Skill::parse("self-dep", content, skill_dir).unwrap_err();
        assert!(err.to_string().contains("cannot depend on itself"));
    }

    #[test]
    fn test_catalog_format() {
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("demo");
        fs::create_dir(&skill_dir).unwrap();
        let content = r#"---
name: Demo
description: A demo skill for catalog testing
---
body
"#;
        fs::write(skill_dir.join("SKILL.md"), content).unwrap();
        let skills = scan(dir.path()).unwrap();
        let cat = catalog(&skills, 16_000);
        eprintln!("Catalog output: {}", cat);
        assert!(cat.contains("demo"));
        assert!(cat.contains("A demo skill"));
    }

    #[test]
    fn test_catalog_shows_new_fields_when_present() {
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("debug-skill");
        fs::create_dir(&skill_dir).unwrap();
        let content = r#"---
name: Debug Skill
description: Debug when things go wrong
version: "2.0"
complexity: high
estimated_time: "30m"
state: experimental
---
step 1
"#;
        fs::write(skill_dir.join("SKILL.md"), content).unwrap();
        let skills = scan(dir.path()).unwrap();
        let cat = catalog(&skills, 16_000);
        assert!(cat.contains("[v2.0]"));
        assert!(cat.contains("[high]"));
        assert!(cat.contains("(30m)"));
        assert!(cat.contains("[experimental]"));
    }

    #[test]
    fn test_catalog_shows_depends_on() {
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("composite");
        fs::create_dir(&skill_dir).unwrap();
        let content = r#"---
name: Composite
description: Uses other skills
depends_on: [debug-skill, git-skill]
---
body
"#;
        fs::write(skill_dir.join("SKILL.md"), content).unwrap();
        let skills = scan(dir.path()).unwrap();
        let cat = catalog(&skills, 16_000);
        assert!(cat.contains("→ debug-skill, git-skill"));
    }

    #[test]
    fn test_draft_excluded_from_catalog() {
        let dir = tempdir().unwrap();
        let draft_dir = dir.path().join("draft-skill");
        fs::create_dir(&draft_dir).unwrap();
        fs::write(draft_dir.join("SKILL.md"), "---\nname: Draft\ndescription: draft\nstate: draft\n---\nbody").unwrap();

        let approved_dir = dir.path().join("approved-skill");
        fs::create_dir(&approved_dir).unwrap();
        fs::write(approved_dir.join("SKILL.md"), "---\nname: Approved\ndescription: approved\nstate: approved\n---\nbody").unwrap();

        let skills = scan(dir.path()).unwrap();
        let cat = catalog(&skills, 16_000);
        assert!(!cat.contains("draft-skill"));
        assert!(cat.contains("approved-skill"));
    }

    #[test]
    fn test_write_skill_full() {
        let dir = tempdir().unwrap();
        let path = write_skill_full(
            dir.path(),
            "new-skill",
            "New Skill",
            "Brand new skill",
            "# New Skill\n\nDo this.\n",
            &["tag1".to_string(), "tag2".to_string()],
            "1.5",
            "low",
            "5m",
            "experimental",
            &["output.txt".to_string()],
            &["other-skill".to_string()],
        ).unwrap();

        // Round-trip, not textual shape (O7-03): serde_yaml escapes
        // honestly — version "1.5" is quoted because bare 1.5 is a float
        // in yaml — and the parser is the only consumer whose opinion
        // matters.
        let back = scan(dir.path()).unwrap();
        let skill = back.iter().find(|s| s.slug == "new-skill").expect("written skill parses back");
        assert_eq!(skill.name, "New Skill");
        assert_eq!(skill.version, "1.5", "the string survived as a string, not a float");
        assert_eq!(skill.complexity, "low");
        assert_eq!(skill.estimated_time, "5m");
        assert_eq!(skill.state, "experimental");
        assert_eq!(skill.tags, vec!["tag1".to_string(), "tag2".to_string()]);
        assert_eq!(skill.requires, vec!["output.txt".to_string()]);
        assert_eq!(skill.depends_on, vec!["other-skill".to_string()]);
    }

    #[test]
    fn test_write_skill_survives_colons_and_quotes_in_description() {
        // The manual frontmatter formatting used to corrupt on exactly
        // this input — the yaml serializer must not (O7-03).
        let dir = tempdir().unwrap();
        let hostile = "run: the \"deploy\" dance — then check it's green: yes";
        write_skill(dir.path(), "hostile", "Hostile", hostile, "body").unwrap();
        let back = scan(dir.path()).unwrap();
        let skill = back.iter().find(|s| s.slug == "hostile").expect("hostile description parses back");
        assert_eq!(skill.description, hostile, "byte-exact through the yaml round-trip");
    }

    #[test]
    fn test_skill_graph_load_order() {
        let dir = tempdir().unwrap();
        // skill-a depends on skill-b
        let a_dir = dir.path().join("skill-a");
        fs::create_dir(&a_dir).unwrap();
        fs::write(a_dir.join("SKILL.md"), "---\nname: A\ndescription: a\ndepends_on: [skill-b]\n---\nbody").unwrap();

        let b_dir = dir.path().join("skill-b");
        fs::create_dir(&b_dir).unwrap();
        fs::write(b_dir.join("SKILL.md"), "---\nname: B\ndescription: b\n---\nbody").unwrap();

        let skills = scan(dir.path()).unwrap();
        let graph = SkillGraph::new(skills).unwrap();
        let order = graph.load_order().unwrap();
        // skill-b should come before skill-a
        let b_idx = order.iter().position(|s| s == "skill-b").unwrap();
        let a_idx = order.iter().position(|s| s == "skill-a").unwrap();
        assert!(b_idx < a_idx);
    }

    #[test]
    fn test_skill_graph_detects_cycle() {
        let dir = tempdir().unwrap();
        let a_dir = dir.path().join("skill-a");
        fs::create_dir(&a_dir).unwrap();
        fs::write(a_dir.join("SKILL.md"), "---\nname: A\ndescription: a\ndepends_on: [skill-b]\n---\nbody").unwrap();

        let b_dir = dir.path().join("skill-b");
        fs::create_dir(&b_dir).unwrap();
        fs::write(b_dir.join("SKILL.md"), "---\nname: B\ndescription: b\ndepends_on: [skill-a]\n---\nbody").unwrap();

        let skills = scan(dir.path()).unwrap();
        let err = SkillGraph::new(skills).unwrap_err();
        assert!(err.to_string().contains("circular dependency"));
    }

    #[test]
    fn test_skill_graph_transitive_deps() {
        let dir = tempdir().unwrap();
        // a -> b -> c
        let a_dir = dir.path().join("skill-a");
        fs::create_dir(&a_dir).unwrap();
        fs::write(a_dir.join("SKILL.md"), "---\nname: A\ndescription: a\ndepends_on: [skill-b]\n---\nbody").unwrap();

        let b_dir = dir.path().join("skill-b");
        fs::create_dir(&b_dir).unwrap();
        fs::write(b_dir.join("SKILL.md"), "---\nname: B\ndescription: b\ndepends_on: [skill-c]\n---\nbody").unwrap();

        let c_dir = dir.path().join("skill-c");
        fs::create_dir(&c_dir).unwrap();
        fs::write(c_dir.join("SKILL.md"), "---\nname: C\ndescription: c\n---\nbody").unwrap();

        let skills = scan(dir.path()).unwrap();
        let graph = SkillGraph::new(skills).unwrap();
        let deps = graph.transitive_deps("skill-a").unwrap();
        assert!(deps.contains(&"skill-b".to_string()));
        assert!(deps.contains(&"skill-c".to_string()));
    }

    #[test]
    fn test_skill_registry_add_remove() {
        let mut registry = SkillRegistry::new();
        let source = RegistrySource {
            name: "test-source".to_string(),
            url: "https://github.com/test/skills".to_string(),
            kind: SourceKind::GitHub,
            auth_token: None,
            last_synced: None,
        };
        registry.add_source(source.clone());
        assert!(registry.sources.contains_key("test-source"));
        assert!(registry.remove_source("test-source"));
        assert!(!registry.sources.contains_key("test-source"));
    }

    #[test]
    fn test_analytics_record_and_stats() {
        let mut analytics = SkillAnalytics::new();
        let record = InvocationRecord {
            timestamp: 1000,
            session_id: "sess-1".to_string(),
            success: true,
            duration_ms: 5000,
            error: None,
            context: HashMap::new(),
        };
        analytics.record("test-skill", record);
        let stats = analytics.get_stats("test-skill").unwrap();
        assert_eq!(stats.total_invocations, 1);
        assert_eq!(stats.successful_invocations, 1);
        assert_eq!(stats.success_rate, 1.0);
        assert_eq!(stats.avg_duration_ms, 5000);
    }

    #[test]
    fn test_analytics_problematic_skills() {
        let mut analytics = SkillAnalytics::new();
        // Skill with low success rate
        for i in 0..10 {
            let success = i < 3; // 30% success
            analytics.record("bad-skill", InvocationRecord {
                timestamp: 1000 + i,
                session_id: format!("sess-{}", i),
                success,
                duration_ms: 1000,
                error: if success { None } else { Some("failed".to_string()) },
                context: HashMap::new(),
            });
        }
        // Good skill
        for i in 0..10 {
            analytics.record("good-skill", InvocationRecord {
                timestamp: 2000 + i,
                session_id: format!("sess-{}", i),
                success: true,
                duration_ms: 1000,
                error: None,
                context: HashMap::new(),
            });
        }
        let problematic = analytics.problematic_skills(0.5);
        assert_eq!(problematic.len(), 1);
        assert_eq!(problematic[0].0, "bad-skill");
    }

    #[test]
    fn test_analytics_top_skills() {
        let mut analytics = SkillAnalytics::new();
        for _ in 0..5 {
            analytics.record("skill-a", InvocationRecord { timestamp: 1, session_id: "s".into(), success: true, duration_ms: 100, error: None, context: HashMap::new() });
        }
        for _ in 0..3 {
            analytics.record("skill-b", InvocationRecord { timestamp: 1, session_id: "s".into(), success: true, duration_ms: 100, error: None, context: HashMap::new() });
        }
        for _ in 0..10 {
            analytics.record("skill-c", InvocationRecord { timestamp: 1, session_id: "s".into(), success: true, duration_ms: 100, error: None, context: HashMap::new() });
        }
        let top = analytics.top_skills(2);
        assert_eq!(top[0].0, "skill-c");
        assert_eq!(top[1].0, "skill-a");
    }

    #[test]
    fn test_scan_collects_and_sorts_skills() {
        let dir = tempdir().unwrap();
        for slug in ["zeta", "alpha", "beta"] {
            let d = dir.path().join(slug);
            fs::create_dir(&d).unwrap();
            fs::write(d.join("SKILL.md"), format!("---\nname: {}\ndescription: {}\n---\nbody", slug, slug)).unwrap();
        }
        let skills = scan(dir.path()).unwrap();
        assert_eq!(skills.len(), 3);
        assert_eq!(skills[0].slug, "alpha");
        assert_eq!(skills[1].slug, "beta");
        assert_eq!(skills[2].slug, "zeta");
    }

    #[test]
    fn test_write_then_scan_roundtrips() {
        let dir = tempdir().unwrap();
        write_skill(dir.path(), "roundtrip", "Roundtrip", "Test roundtrip", "# Roundtrip\n\nStep 1").unwrap();
        let skills = scan(dir.path()).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].slug, "roundtrip");
        assert_eq!(skills[0].name, "Roundtrip");
    }

    #[test]
    fn test_catalog_stays_within_byte_budget() {
        // O7-04: the budget is BYTES of prompt, not a count of skills —
        // 1500 descriptions at count-semantics would have burned the
        // whole window. The tail line names exactly what was omitted
        // because silent truncation is indistinguishable from an empty
        // catalog, and injection bugs are invisible from outside.
        let dir = tempdir().unwrap();
        for i in 0..50 {
            let d = dir.path().join(format!("skill-{}", i));
            fs::create_dir(&d).unwrap();
            fs::write(d.join("SKILL.md"), format!("---\nname: Skill {i}\ndescription: Skill number {i} does things\n---\nbody")).unwrap();
        }
        let skills = scan(dir.path()).unwrap();
        let cat = catalog(&skills, 1600);
        // The skill lines fit; the header plus tail may overshoot by the
        // tail's own length — the bound is on the skill lines.
        assert!(cat.len() < 1800, "bounded: {} bytes", cat.len());
        assert!(cat.contains("of 50 skills shown"), "tail names the total: {}", &cat[cat.len().saturating_sub(120)..]);
        let shown: Vec<&str> = cat.lines().filter(|l| l.starts_with("- skill-")).collect();
        assert!(shown.len() < 50, "truncated: {} of 50", shown.len());
        assert!(shown.len() > 2, "but not vacuously: {}", shown.len());
        // Deterministic across runs of the same input.
        assert_eq!(cat, catalog(&skills, 1600));
    }

    #[test]
    fn test_catalog_cyrillic_and_emoji_descriptions_do_not_panic() {
        // The pre-O7-04 byte slice panicked mid-character at 77 bytes —
        // 39+ cyrillic chars or any emoji straddling the boundary.
        let dir = tempdir().unwrap();
        let d = dir.path().join("cyrillic");
        fs::create_dir(&d).unwrap();
        let desc = "проверка кириллического описания которое точно длиннее семидесяти семи символов чтобы срез сработал по-настоящему 🔥🔥🔥";
        assert!(desc.len() > 80, "the fixture itself exercises the truncation path: {} bytes", desc.len());
        fs::write(d.join("SKILL.md"), format!("---\nname: Cyrillic\ndescription: {desc}\n---\nbody")).unwrap();
        let skills = scan(dir.path()).unwrap();
        let cat = catalog(&skills, 16_000);
        assert!(cat.contains('…'), "truncation marker present");
        // 77 chars of content survive — multibyte whole, no panic, no
        // replacement characters.
        assert!(cat.contains("проверка"), "content survived: {cat}");
        assert!(!cat.contains('\u{FFFD}'), "no replacement characters");
    }

    #[test]
    fn test_catalog_zero_room_still_names_the_omission() {
        let dir = tempdir().unwrap();
        let d = dir.path().join("only");
        fs::create_dir(&d).unwrap();
        fs::write(d.join("SKILL.md"), "---\nname: Only\ndescription: x\n---\nbody").unwrap();
        let skills = scan(dir.path()).unwrap();
        // A budget smaller than the header: zero skill lines, but the
        // tail still says so — never a silent empty catalog.
        let cat = catalog(&skills, 10);
        assert!(!cat.lines().any(|l| l.starts_with("- only")), "no skill line fits");
        assert!(cat.contains("0 of 1 skills shown"), "honest tail: {cat}");
    }
}