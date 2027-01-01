//! The skill itself: frontmatter parsing, scanning, the prompt catalog,
//! and the writers that put new skills on disk.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct SkillFrontmatter {
    pub(crate) name: String,
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) tags: Vec<String>,
    #[serde(default)]
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) complexity: String,
    #[serde(default)]
    pub(crate) estimated_time: String,
    #[serde(default)]
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) requires: Vec<String>,
    #[serde(default)]
    pub(crate) depends_on: Vec<String>,
    /// Machine-stamped at promote time when the source note was derived
    /// from untrusted material (O7-06). This is the ONLY externality
    /// channel machinery can actually know: a hand-copied skill is
    /// indistinguishable from a hand-written one, but a promoted one
    /// passes through the gated write path that can carry the stain.
    #[serde(default)]
    pub(crate) derived_from_untrusted: bool,
}

/// A skill — the parsed, validated, executable unit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    /// Directory slug (kebab-case). Stable identifier.
    pub slug: String,
    /// Human-readable name from frontmatter (or slug if missing).
    pub name: String,
    /// Optional tags for categorisation.
    pub tags: Vec<String>,
    /// One-line description.
    pub description: String,
    /// Full markdown body — the procedure itself.
    pub body: String,
    /// Semantic version, default "1.0".
    pub version: String,
    /// Complexity: low | medium | high, default "medium".
    pub complexity: String,
    /// Estimated time like "5m", "15m", "30m", default "10m".
    pub estimated_time: String,
    /// State: draft | experimental | approved | deprecated, default "approved".
    pub state: String,
    /// Machine-enforced mandatory outputs: workspace-relative paths or
    /// glob patterns that must exist at turn end. Empty means the skill
    /// is advisory — most are, and that is fine.
    pub requires: Vec<String>,
    /// Skill dependencies: other skill slugs that must be available.
    /// Enables composition — a skill can require other skills to be loaded first.
    pub depends_on: Vec<String>,
    /// Machine provenance (O7-06): the promoting note was tainted.
    /// Catalog policy uses it together with lint hits and approval state;
    /// it is data, never a verdict by itself.
    pub derived_from_untrusted: bool,
    /// Absolute path to the skill directory.
    pub path: PathBuf,
}

impl Skill {
    /// Parse the SKILL.md text under a slug. No frontmatter is legal — a
    /// hand-written markdown procedure is a valid skill (nameless,
    /// tagless, versionless). Frontmatter adds the activation surface.
    pub fn parse(slug: &str, text: &str, path: PathBuf) -> Result<Self> {
        let (fm, body) = parse_frontmatter(text)?;

        let skill = Skill {
            slug: slug.to_string(),
            name: if fm.name.is_empty() { slug.to_string() } else { fm.name },
            tags: fm.tags,
            description: fm.description,
            body: body.trim().to_string(),
            version: if fm.version.is_empty() { "1.0".to_string() } else { fm.version },
            complexity: if fm.complexity.is_empty() { "medium".to_string() } else { fm.complexity },
            estimated_time: if fm.estimated_time.is_empty() { "10m".to_string() } else { fm.estimated_time },
            state: if fm.state.is_empty() { "approved".to_string() } else { fm.state },
            requires: fm.requires,
            depends_on: fm.depends_on,
            derived_from_untrusted: fm.derived_from_untrusted,
            path,
        };

        skill.validate()?;
        Ok(skill)
    }

    /// Validate the skill against the schema. Returns errors if invalid.
    pub fn validate(&self) -> Result<()> {
        let mut errors = Vec::new();

        if self.slug.is_empty() {
            errors.push("skill slug is empty".to_string());
        }
        if self.name.is_empty() {
            errors.push(format!("skill {}: name is empty", self.slug));
        }
        // Description is optional for backward compatibility with frontmatterless skills
        // but recommended for discoverability

        // version: semver-ish (digits and dots only, at least one digit)
        if !self.version.is_empty() && !regex::Regex::new(r"^\d+(\.\d+)*$").unwrap().is_match(&self.version) {
            errors.push(format!("skill {}: version '{}' must be semver-ish (e.g. 1.0, 2.3.1)", self.slug, self.version));
        }

        // complexity enum
        if !self.complexity.is_empty() {
            match self.complexity.as_str() {
                "low" | "medium" | "high" => {}
                _ => errors.push(format!("skill {}: complexity '{}' must be low|medium|high", self.slug, self.complexity)),
            }
        }

        // estimated_time: \d+m
        if !self.estimated_time.is_empty() {
            if !regex::Regex::new(r"^\d+m$").unwrap().is_match(&self.estimated_time) {
                errors.push(format!("skill {}: estimated_time '{}' must be like '5m', '15m', '30m'", self.slug, self.estimated_time));
            }
        }

        // state enum
        if !self.state.is_empty() {
            match self.state.as_str() {
                "draft" | "experimental" | "approved" | "deprecated" => {}
                _ => errors.push(format!("skill {}: state '{}' must be draft|experimental|approved|deprecated", self.slug, self.state)),
            }
        }

        // depends_on: each must be non-empty and not self-referential
        for dep in &self.depends_on {
            if dep.is_empty() {
                errors.push(format!("skill {}: depends_on contains empty slug", self.slug));
            }
            if dep == &self.slug {
                errors.push(format!("skill {}: cannot depend on itself", self.slug));
            }
        }

        if !errors.is_empty() {
            return Err(anyhow!("validation failed:\n{}", errors.join("\n")));
        }
        Ok(())
    }

    /// Check if skill is a draft (excluded from catalog by default).
    pub fn is_draft(&self) -> bool {
        self.state == "draft"
    }

    /// Check if skill is deprecated.
    pub fn is_deprecated(&self) -> bool {
        self.state == "deprecated"
    }

    /// Check if skill is experimental.
    pub fn is_experimental(&self) -> bool {
        self.state == "experimental"
    }

    /// Get estimated duration in minutes.
    pub fn estimated_minutes(&self) -> u32 {
        self.estimated_time.trim_end_matches('m').parse().unwrap_or(10)
    }
}

/// Parse YAML frontmatter (--- delimited) from markdown text.
/// Returns (frontmatter, body). Missing frontmatter returns empty frontmatter.
pub(crate) fn parse_frontmatter(text: &str) -> Result<(SkillFrontmatter, String)> {
    let text = text.trim_start();
    if !text.starts_with("---") {
        return Ok((SkillFrontmatter::default(), text.to_string()));
    }
    let after = &text[3..];
    let end = after.find("---").context("unterminated frontmatter")?;
    let fm_text = &after[..end].trim();
    let body = after[end + 3..].to_string();
    // Tool-filtering keys are REJECTED, never ignored (O7-06): no
    // tool-filter enforcement contract exists in this runtime, so a skill
    // declaring `allowed-tools` would be making a promise nothing keeps —
    // and the ecosystem spelling invites authors to believe it works.
    // Loud refusal beats silent disregard: the skill fails validation,
    // scan surfaces the reason, and the author either removes the key or
    // the skill stays inert. If a filter is ever implemented it must be
    // monotone (narrow-only) — that is a design task, not a key.
    if let Ok(serde_yaml::Value::Mapping(map)) = serde_yaml::from_str::<serde_yaml::Value>(fm_text) {
        for key in ["allowed-tools", "allowed_tools", "disallowed-tools", "disallowed_tools"] {
            if map.contains_key(serde_yaml::Value::String((*key).into())) {
                anyhow::bail!(
                    "frontmatter key '{key}' declares tool filtering, which this runtime does not implement — \
                     the key is rejected rather than silently ignored. Remove it: skills activate with the \
                     session's own toolset, and permission verdicts never read skill text."
                );
            }
        }
    }
    let fm: SkillFrontmatter = serde_yaml::from_str(fm_text).context("invalid YAML frontmatter")?;
    Ok((fm, body))
}

/// Scan a skills directory and return all valid skills, sorted by slug.
pub fn scan(dir: &Path) -> Result<Vec<Skill>> {
    let mut skills = Vec::new();
    if !dir.exists() {
        return Ok(skills);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let slug = entry.file_name().to_string_lossy().to_string();
        let skill_md = path.join("SKILL.md");
        if !skill_md.exists() {
            continue;
        }
        let text = fs::read_to_string(&skill_md)?;
        match Skill::parse(&slug, &text, path) {
            Ok(skill) => skills.push(skill),
            Err(e) => {
                eprintln!("warning: failed to parse skill '{}': {}", slug, e);
            }
        }
    }
    skills.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(skills)
}

/// Build a catalog string for the agent prompt. Includes all non-draft skills.
/// Render the prompt catalog within a hard BYTE budget (O7-04 — the
/// parameter used to be miscounted as a NUMBER OF SKILLS: 1500
/// descriptions would burn the whole window). When the budget runs out
/// the tail line names exactly what was omitted — "K of N skills shown"
/// — because a silent truncation is indistinguishable from an empty
/// catalog, and injection bugs are invisible from outside (AGENTS).
/// The tail may overshoot the budget by its own length; the bound is on
/// the skill lines, deterministic across runs of the same input.
pub fn catalog(skills: &[Skill], byte_budget: usize) -> String {
    let mut out = String::from("Skills — procedures this project crystallized into executable form. When the task matches a description, you MUST activate it with the skill_use tool before doing the work and follow what it says: these encode what went wrong before, and improvising rediscovers it the expensive way. (Reading the same-named vault note is NOT a substitute — the skill is the executable form.):");
    let eligible: Vec<&Skill> = skills.iter().filter(|s| !s.is_draft()).collect();
    let total = eligible.len();
    let mut shown = 0usize;
    let mut truncated = false;
    for skill in &eligible {
        // Budget check happens per-line below — this loop body builds
        // the line first, then decides. Drafts never reach here.
        if truncated {
            break;
        }

        let desc = if skill.description.len() > 80 {
            // chars(), never byte indices — a cyrillic description over
            // 39 chars used to panic the whole prompt assembly mid-byte
            // (O7-04). Byte len for the threshold is fine: it can only
            // over-truncate ASCII-ish text, never panic.
            format!("{}…", skill.description.chars().take(77).collect::<String>())
        } else {
            skill.description.clone()
        };

        let tags_str = if !skill.tags.is_empty() {
            format!(" [tags: {}]", skill.tags.join(", "))
        } else {
            String::new()
        };

        let version_str = if skill.version != "1.0" {
            format!(" [v{}]", skill.version)
        } else {
            String::new()
        };

        let complexity_str = if skill.complexity != "medium" {
            format!(" [{}]", skill.complexity)
        } else {
            String::new()
        };

        let time_str = if skill.estimated_time != "10m" {
            format!(" ({})", skill.estimated_time)
        } else {
            String::new()
        };

        let state_str = if skill.state != "approved" {
            format!(" [{}]", skill.state)
        } else {
            String::new()
        };

        let depends_str = if !skill.depends_on.is_empty() {
            format!(" → {}", skill.depends_on.join(", "))
        } else {
            String::new()
        };

        let display = if !skill.tags.is_empty() || skill.version != "1.0" || skill.complexity != "medium" || skill.estimated_time != "10m" || skill.state != "approved" || !skill.depends_on.is_empty() {
            format!("- {} — {}{}{}{}{}{}{}", skill.slug, desc, tags_str, version_str, complexity_str, time_str, state_str, depends_str)
        } else {
            format!("- {} — {}", skill.slug, desc)
        };
        let line = format!("\n{display}");
        if out.len() + line.len() > byte_budget {
            truncated = true;
            break;
        }
        shown += 1;
        out.push_str(&line);
    }
    if truncated || shown < total {
        out.push_str(&format!(
            "\n… ({shown} of {total} skills shown — the rest are available by slug via skill_use)"
        ));
    }
    out
}

/// Write a skill to disk — the promotion path's mechanical half. The body
/// is the procedure; frontmatter carries the activation surface.
pub fn write_skill(dir: &Path, slug: &str, name: &str, description: &str, body: &str) -> Result<PathBuf> {
    write_skill_full(dir, slug, name, description, body, &[], "1.0", "medium", "10m", "approved", &[], &[], false)
}

/// Write a skill with full frontmatter including new fields.
pub fn write_skill_full(
    dir: &Path,
    slug: &str,
    name: &str,
    description: &str,
    body: &str,
    tags: &[String],
    version: &str,
    complexity: &str,
    estimated_time: &str,
    state: &str,
    requires: &[String],
    depends_on: &[String],
    derived_from_untrusted: bool,
) -> Result<PathBuf> {
    let skill_dir = dir.join(slug);
    fs::create_dir_all(&skill_dir)?;

    // serde_yaml, never manual string formatting (O7-03): a colon or a
    // quote inside the description used to corrupt the frontmatter the
    // parser then choked on. The serializer escapes honestly every time.
    fn empty_slice(s: &&[String]) -> bool {
        s.is_empty()
    }
    #[derive(serde::Serialize)]
    struct Fm<'a> {
        name: &'a str,
        description: &'a str,
        #[serde(skip_serializing_if = "empty_slice")]
        tags: &'a [String],
        version: &'a str,
        complexity: &'a str,
        estimated_time: &'a str,
        state: &'a str,
        #[serde(skip_serializing_if = "empty_slice")]
        requires: &'a [String],
        #[serde(skip_serializing_if = "empty_slice")]
        depends_on: &'a [String],
        #[serde(skip_serializing_if = "is_false")]
        derived_from_untrusted: bool,
    }
    fn is_false(v: &bool) -> bool {
        !*v
    }
    let mut fm = format!(
        "---\n{}---\n\n",
        serde_yaml::to_string(&Fm {
            name,
            description,
            tags,
            version,
            complexity,
            estimated_time,
            state,
            requires,
            depends_on,
            derived_from_untrusted,
        })?
    );
    fm.push_str(body);
    fm.push('\n');

    let skill_md = skill_dir.join("SKILL.md");
    fs::write(&skill_md, fm)?;
    Ok(skill_md)
}
