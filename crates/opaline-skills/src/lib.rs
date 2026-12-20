//! opaline-skills — SKILL.md skills: procedures that became executable.
//!
//! A skill is a directory holding a `SKILL.md` — frontmatter (name,
//! description) plus a markdown body — living in `<repo>/.opaline/skills/
//! <slug>/`. Skills travel with the project through git, exactly like the
//! vault, and exactly like the vault they are model-agnostic: plain
//! markdown, readable by whatever provider the next session runs on.
//!
//! The context economy is the load-bearing constraint (§7.7 of the design
//! doc): a catalog of names+descriptions rides the system prompt at tens
//! of tokens per skill, while the full body enters context ONLY when the
//! agent activates the skill — point injection by need, never the whole
//! catalog hanging in every session. The description is therefore the
//! activation surface: it is what the model matches the task against,
//! and a vague description is a skill that never fires.

use std::path::{Path, PathBuf};

/// One parsed SKILL.md. The slug — the directory name — is the stable
/// address the agent uses to activate it; the frontmatter `name` is for
/// humans and may differ cosmetically.
#[derive(Debug, Clone)]
pub struct Skill {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub body: String,
    pub path: PathBuf,
    /// Machine-enforced mandatory outputs: workspace-relative paths or
    /// glob patterns that must exist at turn end. Empty means the skill
    /// is advisory — most are, and that is fine.
    pub requires: Vec<String>,
}

#[derive(Debug, serde::Deserialize, Default)]
struct SkillFrontmatter {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    /// Mandatory outputs: workspace-relative paths or globs that MUST
    /// exist when the turn ends. The machine checks these, not the
    /// model's conscience — a contract that is not enforced is a wish.
    #[serde(default)]
    requires: Vec<String>,
}

impl Skill {
    /// Parse the SKILL.md text under a slug. No frontmatter is legal — a
    /// hand-written markdown procedure is a valid skill (nameless,
    /// descriptionless, still activatable) — because that is what makes
    /// dropped-in files first-class instead of errors.
    pub fn parse(slug: &str, text: &str, path: PathBuf) -> anyhow::Result<Skill> {
        let trimmed = text.trim_start_matches('\u{feff}');
        let (fm, body) = if trimmed.starts_with("---\n") || trimmed.starts_with("---\r\n") {
            let after_open = &trimmed[4..];
            let Some(close) = after_open.find("\n---") else {
                anyhow::bail!("skill {slug}: frontmatter opens but never closes");
            };
            let fm: SkillFrontmatter = serde_yaml::from_str(&after_open[..close])?;
            // The body starts after the closing fence's own line ending.
            // Stripping by character SET would eat leading dashes of a
            // markdown list — the body is sliced, never trimmed by charset.
            let rest = &after_open[close + 4..]; // past "\n---"
            let body = rest
                .strip_prefix("\r\n")
                .or_else(|| rest.strip_prefix('\n'))
                .unwrap_or(rest)
                .to_string();
            (fm, body)
        } else {
            (SkillFrontmatter::default(), text.to_string())
        };
        Ok(Skill {
            slug: slug.to_string(),
            name: if fm.name.is_empty() { slug.to_string() } else { fm.name },
            description: fm.description,
            body: body.trim().to_string(),
            path,
            requires: fm.requires,
        })
    }
}

/// Scan a skills directory: every `<dir>/<slug>/SKILL.md` becomes a skill.
/// Unparseable skills are skipped rather than fatal — one broken file a
/// user dropped in must not blind the agent to every other procedure.
pub fn scan(dir: &Path) -> Vec<Skill> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for entry in entries.flatten() {
        let skill_file = entry.path().join("SKILL.md");
        let Ok(text) = std::fs::read_to_string(&skill_file) else { continue };
        let slug = entry.file_name().to_string_lossy().to_string();
        if let Ok(skill) = Skill::parse(&slug, &text, skill_file) {
            out.push(skill);
        }
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    out
}

/// Render the catalog for the system prompt: activation cues only, never
/// bodies. The byte budget is a hard invariant of the context discipline —
/// beyond it the catalog truncates with a pointer, because a catalog that
/// eats the context window defeats the entire point of point injection.
pub fn catalog(skills: &[Skill], byte_budget: usize) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\nSkills — procedures this project crystallized into executable form. When the task \
         matches a description, you MUST activate it with the skill_use tool before doing the work \
         and follow what it says: these encode what went wrong before, and improvising rediscovers \
         it the expensive way. (Reading the same-named vault note is NOT a substitute — the skill \
         is the executable form.):",
    );
    for skill in skills {
        if out.len() > byte_budget {
            out.push_str("\n… (further skills truncated — the skill_use tool names what exists)");
            break;
        }
        let desc: String = skill.description.chars().take(180).collect();
        out.push_str(&format!("\n- {} — {}", skill.slug, desc));
    }
    out
}

/// Write a skill to disk — the promotion path's mechanical half. The body
/// is the procedure; frontmatter carries the activation surface.
pub fn write_skill(dir: &Path, slug: &str, name: &str, description: &str, body: &str) -> anyhow::Result<PathBuf> {
    write_skill_full(dir, slug, name, description, body, &[])
}

/// The full writer: requires clauses ride the frontmatter as a yaml list.
pub fn write_skill_full(dir: &Path, slug: &str, name: &str, description: &str, body: &str, requires: &[String]) -> anyhow::Result<PathBuf> {
    if slug.is_empty() || slug.contains(['/', '\\', '.']) {
        anyhow::bail!("skill slug '{slug}' must be a single path segment");
    }
    let skill_dir = dir.join(slug);
    std::fs::create_dir_all(&skill_dir)?;
    let file = skill_dir.join("SKILL.md");
    let yaml_description = description.replace('\n', " ");
    let mut text = format!("---\nname: {name}\ndescription: {yaml_description}\n");
    if !requires.is_empty() {
        text.push_str("requires:\n");
        for r in requires {
            text.push_str(&format!("  - {r}\n"));
        }
    }
    text.push_str(&format!("---\n\n{}\n", body.trim()));
    std::fs::write(&file, text)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_body() {
        let text = "---\nname: Ship It\ndescription: use when shipping a PR\n---\n\n1. run tests\n2. push\n";
        let skill = Skill::parse("ship-it", text, PathBuf::from("x")).unwrap();
        assert_eq!(skill.name, "Ship It");
        assert_eq!(skill.description, "use when shipping a PR");
        assert!(skill.body.starts_with("1. run tests"));
    }

    #[test]
    fn frontmatterless_markdown_is_a_valid_skill() {
        let skill = Skill::parse("plain", "just do the thing\n", PathBuf::from("x")).unwrap();
        assert_eq!(skill.name, "plain", "the slug stands in for a missing name");
        assert!(skill.description.is_empty());
    }

    #[test]
    fn scan_collects_and_sorts_skills() {
        let tmp = tempfile::tempdir().unwrap();
        for slug in ["zebra", "alpha"] {
            write_skill(tmp.path(), slug, slug, "desc", "body").unwrap();
        }
        let skills = scan(tmp.path());
        assert_eq!(skills.len(), 2);
        assert_eq!(skills[0].slug, "alpha", "sorted for a stable prompt");
    }

    #[test]
    fn catalog_stays_within_budget() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..30 {
            write_skill(tmp.path(), &format!("skill-{i:02}"), "n", &"x".repeat(100), "body").unwrap();
        }
        let skills = scan(tmp.path());
        let cat = catalog(&skills, 600);
        assert!(cat.len() < 900, "budget roughly respected: {}", cat.len());
        assert!(cat.contains("truncated"), "overflow is signposted, not silent");
    }


    #[test]
    fn markdown_list_body_keeps_its_dashes() {
        let text = "---
name: x
---

- step one
- step two
";
        let skill = Skill::parse("s", text, PathBuf::from("x")).unwrap();
        assert!(skill.body.starts_with("- step one"), "list dashes survive: {:?}", skill.body);
    }

    #[test]
    fn write_then_scan_roundtrips() {
        let tmp = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "proc", "Proc", "when procedures matter", "step one\nstep two").unwrap();
        let skills = scan(tmp.path());
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "when procedures matter");
        assert!(skills[0].body.contains("step two"));
    }
}

/// The activation record: which skills a session has activated. Lives in
/// the workspace's own `.opaline/` — a worktree-local fact, not project
/// knowledge — because activation is a property of THIS conversation,
/// not of the project.
pub fn activation_file(workspace: &Path) -> PathBuf {
    workspace.join(".opaline").join("active-skills.json")
}

pub fn record_activation(workspace: &Path, slug: &str) {
    let file = activation_file(workspace);
    let mut slugs: Vec<String> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if !slugs.iter().any(|s| s == slug) {
        slugs.push(slug.to_string());
    }
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&slugs) {
        let _ = std::fs::write(file, json);
    }
}

pub fn activated_slugs(workspace: &Path) -> Vec<String> {
    std::fs::read_to_string(activation_file(workspace))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Contract check: which mandatory outputs are MISSING in the workspace.
/// v1 is literal paths only — a requires entry is a file or directory the
/// procedure promised to produce; glob support lands when a real skill
/// needs it, not before.
pub fn missing_requires(workspace: &Path, requires: &[String]) -> Vec<String> {
    requires
        .iter()
        .filter(|r| !workspace.join(r).exists())
        .cloned()
        .collect()
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn activation_records_and_dedupes() {
        let tmp = tempfile::tempdir().unwrap();
        record_activation(tmp.path(), "qa");
        record_activation(tmp.path(), "qa");
        record_activation(tmp.path(), "ship");
        assert_eq!(activated_slugs(tmp.path()), vec!["qa", "ship"]);
    }

    #[test]
    fn missing_requires_reports_only_absent() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("report.md"), "done").unwrap();
        let missing = missing_requires(tmp.path(), &["report.md".into(), "coverage/".into()]);
        assert_eq!(missing, vec!["coverage/"]);
    }
}
