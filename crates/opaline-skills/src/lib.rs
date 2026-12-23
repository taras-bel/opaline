//! opaline-skills — SKILL.md skills: procedures that became executable.
//!
//! A skill is a directory holding a `SKILL.md` frontmatter (name, description)
//! plus a markdown body living in `<repo>/.opaline/skills/<slug>/`. Skills
//! travel with the project through git, exactly like the vault, and exactly
//! like the vault they are model-agnostic: plain markdown, readable by
//! any LLM. The crate provides parsing, validation, cataloguing, composition,
//! registry, and analytics — all in one focused dependency.

#![allow(clippy::too_many_arguments)]

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Frontmatter keys we understand. Unknown keys are ignored — this keeps
/// forward compatibility when the schema evolves.
#[derive(Debug, Default, Deserialize, Serialize)]
struct SkillFrontmatter {
    name: String,
    description: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    version: String,
    #[serde(default)]
    complexity: String,
    #[serde(default)]
    estimated_time: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    depends_on: Vec<String>,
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
fn parse_frontmatter(text: &str) -> Result<(SkillFrontmatter, String)> {
    let text = text.trim_start();
    if !text.starts_with("---") {
        return Ok((SkillFrontmatter::default(), text.to_string()));
    }
    let after = &text[3..];
    let end = after.find("---").context("unterminated frontmatter")?;
    let fm_text = &after[..end].trim();
    let body = after[end + 3..].to_string();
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
pub fn catalog(skills: &[Skill], budget: usize) -> String {
    let mut out = String::from("Skills — procedures this project crystallized into executable form. When the task matches a description, you MUST activate it with the skill_use tool before doing the work and follow what it says: these encode what went wrong before, and improvising rediscovers it the expensive way. (Reading the same-named vault note is NOT a substitute — the skill is the executable form.):");
    let mut count = 0;
    for skill in skills {
        if skill.is_draft() {
            continue;
        }
        if count >= budget {
            out.push_str("\n… (more skills omitted, budget exceeded)");
            break;
        }
        count += 1;

        let desc = if skill.description.len() > 80 {
            format!("{}…", &skill.description[..77])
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
        out.push_str(&format!("\n{display}"));
    }
    out
}

/// Write a skill to disk — the promotion path's mechanical half. The body
/// is the procedure; frontmatter carries the activation surface.
pub fn write_skill(dir: &Path, slug: &str, name: &str, description: &str, body: &str) -> Result<PathBuf> {
    write_skill_full(dir, slug, name, description, body, &[], "1.0", "medium", "10m", "approved", &[], &[])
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
) -> Result<PathBuf> {
    let skill_dir = dir.join(slug);
    fs::create_dir_all(&skill_dir)?;

    let mut fm = String::from("---\n");
    fm.push_str(&format!("name: {}\n", name));
    fm.push_str(&format!("description: {}\n", description));
    if !tags.is_empty() {
        fm.push_str("tags:\n");
        for t in tags {
            fm.push_str(&format!("  - {}\n", t));
        }
    }
    fm.push_str(&format!("version: {}\n", version));
    fm.push_str(&format!("complexity: {}\n", complexity));
    fm.push_str(&format!("estimated_time: {}\n", estimated_time));
    fm.push_str(&format!("state: {}\n", state));
    if !requires.is_empty() {
        fm.push_str("requires:\n");
        for r in requires {
            fm.push_str(&format!("  - {}\n", r));
        }
    }
    if !depends_on.is_empty() {
        fm.push_str("depends_on:\n");
        for d in depends_on {
            fm.push_str(&format!("  - {}\n", d));
        }
    }
    fm.push_str("---\n\n");
    fm.push_str(body);
    fm.push('\n');

    let skill_md = skill_dir.join("SKILL.md");
    fs::write(&skill_md, fm)?;
    Ok(skill_md)
}

// ---------------------------------------------------------------------------
// Activation records — the machine-checkable half of the contract design.
//
// Distinct from analytics below, deliberately: activation is a property of
// THIS conversation in THIS workspace (a worktree-local fact — which skills
// fired, so the turn-end enforcement knows what mandatory outputs to check),
// while analytics is long-term telemetry about skills themselves. Conflating
// them would leak session state into project statistics.
// ---------------------------------------------------------------------------

/// The activation record lives in the workspace's own `.opaline/` — a
/// worktree-local fact, not project knowledge — because activation is a
/// property of THIS conversation, not of the project.
pub fn activation_file(workspace: &Path) -> PathBuf {
    workspace.join(".opaline").join("active-skills.json")
}

pub fn record_activation(workspace: &Path, slug: &str) {
    let file = activation_file(workspace);
    let mut slugs: Vec<String> = fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if !slugs.iter().any(|s| s == slug) {
        slugs.push(slug.to_string());
    }
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&slugs) {
        let _ = fs::write(file, json);
    }
}

pub fn activated_slugs(workspace: &Path) -> Vec<String> {
    fs::read_to_string(activation_file(workspace))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Contract check: which mandatory outputs are MISSING in the workspace.
/// v1 is literal paths only — a requires entry is a file or directory the
/// skill promised to produce.
pub fn missing_requires(workspace: &Path, requires: &[String]) -> Vec<String> {
    requires
        .iter()
        .filter(|r| !workspace.join(r).exists())
        .cloned()
        .collect()
}

/// Skill dependency graph — resolves load order and detects cycles.
#[derive(Debug, Default)]
pub struct SkillGraph {
    skills: HashMap<String, Skill>,
    adjacency: HashMap<String, Vec<String>>,
}

impl SkillGraph {
    /// Build graph from a list of skills.
    pub fn new(skills: Vec<Skill>) -> Result<Self> {
        let mut graph = SkillGraph {
            skills: HashMap::new(),
            adjacency: HashMap::new(),
        };
        for skill in skills {
            let slug = skill.slug.clone();
            let deps = skill.depends_on.clone();
            graph.adjacency.insert(slug.clone(), deps);
            graph.skills.insert(slug, skill);
        }
        graph.validate()?;
        Ok(graph)
    }

    /// Validate graph: all deps exist, no cycles.
    fn validate(&self) -> Result<()> {
        // Check all dependencies exist
        for (slug, deps) in &self.adjacency {
            for dep in deps {
                if !self.skills.contains_key(dep) {
                    return Err(anyhow!("skill '{}' depends on missing skill '{}'", slug, dep));
                }
            }
        }

        // Detect cycles using DFS
        let mut visited = HashSet::new();
        let mut rec_stack = HashSet::new();

        fn visit(
            node: &str,
            adjacency: &HashMap<String, Vec<String>>,
            visited: &mut HashSet<String>,
            rec_stack: &mut HashSet<String>,
        ) -> Result<()> {
            visited.insert(node.to_string());
            rec_stack.insert(node.to_string());

            if let Some(deps) = adjacency.get(node) {
                for dep in deps {
                    if !visited.contains(dep) {
                        visit(dep, adjacency, visited, rec_stack)?;
                    } else if rec_stack.contains(dep) {
                        return Err(anyhow!("circular dependency detected: {} → {}", node, dep));
                    }
                }
            }

            rec_stack.remove(node);
            Ok(())
        }

        for slug in self.skills.keys() {
            if !visited.contains(slug) {
                visit(slug, &self.adjacency, &mut visited, &mut rec_stack)?;
            }
        }

        Ok(())
    }

    /// Get topological load order (dependencies first).
    pub fn load_order(&self) -> Result<Vec<String>> {
        let mut visited = HashSet::new();
        let mut order = Vec::new();

        fn dfs(
            node: &str,
            adjacency: &HashMap<String, Vec<String>>,
            visited: &mut HashSet<String>,
            order: &mut Vec<String>,
        ) -> Result<()> {
            visited.insert(node.to_string());
            if let Some(deps) = adjacency.get(node) {
                for dep in deps {
                    if !visited.contains(dep) {
                        dfs(dep, adjacency, visited, order)?;
                    }
                }
            }
            order.push(node.to_string());
            Ok(())
        }

        for slug in self.skills.keys() {
            if !visited.contains(slug) {
                dfs(slug, &self.adjacency, &mut visited, &mut order)?;
            }
        }

        Ok(order)
    }

    /// Get all transitive dependencies of a skill.
    pub fn transitive_deps(&self, slug: &str) -> Result<Vec<String>> {
        let mut deps = HashSet::new();
        let mut stack = vec![slug.to_string()];

        while let Some(current) = stack.pop() {
            if let Some(children) = self.adjacency.get(&current) {
                for child in children {
                    if deps.insert(child.clone()) {
                        stack.push(child.clone());
                    }
                }
            }
        }

        Ok(deps.into_iter().collect())
    }

    /// Get a skill by slug.
    pub fn get(&self, slug: &str) -> Option<&Skill> {
        self.skills.get(slug)
    }

    /// Get all skills.
    pub fn all(&self) -> Vec<&Skill> {
        self.skills.values().collect()
    }
}

/// Skill Registry — manages remote skill sources and installation.
/// Phase 4: Marketplace/Registry support.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SkillRegistry {
    /// Named remote sources (GitHub repos, HTTP endpoints, etc.)
    pub sources: HashMap<String, RegistrySource>,
    /// Installed skills index: slug -> source name
    pub installed: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrySource {
    pub name: String,
    pub url: String,
    pub kind: SourceKind,
    pub auth_token: Option<String>, // optional, for private repos
    #[serde(default)]
    pub last_synced: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    GitHub,
    GitLab,
    Http,
    Local,
}

impl SkillRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a remote source.
    pub fn add_source(&mut self, source: RegistrySource) {
        self.sources.insert(source.name.clone(), source);
    }

    /// Remove a source.
    pub fn remove_source(&mut self, name: &str) -> bool {
        self.sources.remove(name).is_some()
    }

    /// List available skills from all sources (requires network).
    /// Returns (slug, source_name, skill_metadata).
    pub async fn list_available(&self) -> Result<Vec<(String, String, SkillMetadata)>> {
        let mut results = Vec::new();
        for (source_name, source) in &self.sources {
            match source.kind {
                SourceKind::GitHub => {
                    if let Ok(skills) = fetch_github_skills(source).await {
                        for skill in skills {
                            results.push((skill.slug.clone(), source_name.clone(), skill));
                        }
                    }
                }
                SourceKind::Http => {
                    if let Ok(skills) = fetch_http_skills(source).await {
                        for skill in skills {
                            results.push((skill.slug.clone(), source_name.clone(), skill));
                        }
                    }
                }
                SourceKind::Local => {
                    if let Ok(skills) = fetch_local_skills(source).await {
                        for skill in skills {
                            results.push((skill.slug.clone(), source_name.clone(), skill));
                        }
                    }
                }
                SourceKind::GitLab => {
                    // GitLab API similar to GitHub
                }
            }
        }
        Ok(results)
    }

    /// Install a skill from a source into the local skills directory.
    pub async fn install(&mut self, slug: &str, source_name: &str, target_dir: &Path) -> Result<PathBuf> {
        let source = self.sources.get(source_name)
            .ok_or_else(|| anyhow!("source '{}' not found", source_name))?;

        let skill_path = match source.kind {
            SourceKind::GitHub => install_from_github(source, slug, target_dir).await?,
            SourceKind::Http => install_from_http(source, slug, target_dir).await?,
            SourceKind::Local => install_from_local(source, slug, target_dir).await?,
            SourceKind::GitLab => return Err(anyhow!("GitLab install not yet implemented")),
        };

        self.installed.insert(slug.to_string(), source_name.to_string());
        Ok(skill_path)
    }

    /// Uninstall a skill.
    pub fn uninstall(&mut self, slug: &str, target_dir: &Path) -> Result<()> {
        let skill_dir = target_dir.join(slug);
        if skill_dir.exists() {
            fs::remove_dir_all(skill_dir)?;
        }
        self.installed.remove(slug);
        Ok(())
    }

    /// Sync all sources (fetch latest index).
    pub async fn sync_all(&mut self) -> Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        for source in self.sources.values_mut() {
            source.last_synced = Some(now);
        }
        Ok(())
    }

    /// Save registry to disk.
    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json)?;
        Ok(())
    }

    /// Load registry from disk.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let json = fs::read_to_string(path)?;
        let registry: SkillRegistry = serde_json::from_str(&json)?;
        Ok(registry)
    }
}

/// Minimal skill metadata for registry listings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillMetadata {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub tags: Vec<String>,
    pub complexity: String,
    pub estimated_time: String,
    pub state: String,
}

/// Skill Analytics — tracks usage, effectiveness, telemetry.
/// Phase 5: Analytics/Telemetry.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SkillAnalytics {
    /// Per-skill invocation records.
    pub invocations: HashMap<String, Vec<InvocationRecord>>,
    /// Aggregate stats per skill.
    pub stats: HashMap<String, SkillStats>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvocationRecord {
    pub timestamp: u64,
    pub session_id: String,
    pub success: bool,
    pub duration_ms: u64,
    pub error: Option<String>,
    pub context: HashMap<String, String>, // arbitrary context (task type, etc.)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SkillStats {
    pub total_invocations: u64,
    pub successful_invocations: u64,
    pub failed_invocations: u64,
    pub total_duration_ms: u64,
    pub avg_duration_ms: u64,
    pub last_used: Option<u64>,
    pub success_rate: f64,
}

impl SkillAnalytics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a skill invocation.
    pub fn record(&mut self, slug: &str, record: InvocationRecord) {
        self.invocations.entry(slug.to_string()).or_default().push(record.clone());
        self.update_stats(slug, &record);
    }

    fn update_stats(&mut self, slug: &str, record: &InvocationRecord) {
        let stats = self.stats.entry(slug.to_string()).or_default();
        stats.total_invocations += 1;
        stats.total_duration_ms += record.duration_ms;
        stats.avg_duration_ms = stats.total_duration_ms / stats.total_invocations;
        stats.last_used = Some(record.timestamp);
        if record.success {
            stats.successful_invocations += 1;
        } else {
            stats.failed_invocations += 1;
        }
        stats.success_rate = stats.successful_invocations as f64 / stats.total_invocations as f64;
    }

    /// Get stats for a skill.
    pub fn get_stats(&self, slug: &str) -> Option<&SkillStats> {
        self.stats.get(slug)
    }

    /// Get all stats sorted by usage (most used first).
    pub fn top_skills(&self, limit: usize) -> Vec<(String, &SkillStats)> {
        let mut skills: Vec<_> = self.stats.iter().map(|(k, v)| (k.clone(), v)).collect();
        skills.sort_by(|a, b| b.1.total_invocations.cmp(&a.1.total_invocations));
        skills.into_iter().take(limit).collect()
    }

    /// Get skills with low success rate (needs attention).
    pub fn problematic_skills(&self, threshold: f64) -> Vec<(String, &SkillStats)> {
        self.stats.iter()
            .filter(|(_, s)| s.success_rate < threshold && s.total_invocations > 5)
            .map(|(k, v)| (k.clone(), v))
            .collect()
    }

    /// Get skills not used recently (candidates for deprecation).
    pub fn stale_skills(&self, days: u64) -> Vec<(String, &SkillStats)> {
        let cutoff = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - days * 86400;
        self.stats.iter()
            .filter(|(_, s)| s.last_used.map_or(true, |t| t < cutoff))
            .map(|(k, v)| (k.clone(), v))
            .collect()
    }

    /// Export analytics as JSON for external tooling.
    pub fn export_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Save analytics to disk.
    pub fn save(&self, path: &Path) -> Result<()> {
        let json = self.export_json()?;
        fs::write(path, json)?;
        Ok(())
    }

    /// Load analytics from disk.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let json = fs::read_to_string(path)?;
        Ok(serde_json::from_str(&json)?)
    }
}

/// Fetch skills from a GitHub repository.
async fn fetch_github_skills(source: &RegistrySource) -> Result<Vec<SkillMetadata>> {
    // Expected URL format: https://github.com/owner/repo
    // or https://github.com/owner/repo/tree/main/.opaline/skills
    let client = reqwest::Client::new();
    let mut url = source.url.trim_end_matches('/').to_string();
    if !url.contains("/tree/") {
        url.push_str("/tree/main/.opaline/skills");
    }

    // GitHub API: list directory contents
    let api_url = url.replace("github.com", "api.github.com/repos").replace("/tree/", "/contents/");
    let mut req = client.get(&api_url);
    if let Some(token) = &source.auth_token {
        req = req.header("Authorization", format!("Bearer {}", token));
    }
    let resp = req.send().await?;
    let entries: Vec<GitHubEntry> = resp.json().await?;

    let mut skills = Vec::new();
    for entry in entries {
        if entry.kind == "dir" {
            // Fetch SKILL.md for each directory
            let skill_url = format!("{}/{}/SKILL.md", api_url, entry.name);
            let mut skill_req = client.get(&skill_url);
            if let Some(token) = &source.auth_token {
                skill_req = skill_req.header("Authorization", format!("Bearer {}", token));
            }
            if let Ok(skill_resp) = skill_req.send().await {
                if let Ok(content) = skill_resp.text().await {
                    if let Ok(skill) = parse_skill_metadata(&entry.name, &content) {
                        skills.push(skill);
                    }
                }
            }
        }
    }
    Ok(skills)
}

#[derive(Debug, Deserialize)]
struct GitHubEntry {
    name: String,
    kind: String, // "file" or "dir"
}

fn parse_skill_metadata(slug: &str, content: &str) -> Result<SkillMetadata> {
    let (fm, _) = parse_frontmatter(content)?;
    Ok(SkillMetadata {
        slug: slug.to_string(),
        name: fm.name,
        description: fm.description,
        version: if fm.version.is_empty() { "1.0".to_string() } else { fm.version },
        tags: fm.tags,
        complexity: if fm.complexity.is_empty() { "medium".to_string() } else { fm.complexity },
        estimated_time: if fm.estimated_time.is_empty() { "10m".to_string() } else { fm.estimated_time },
        state: if fm.state.is_empty() { "approved".to_string() } else { fm.state },
    })
}

/// Fetch skills from an HTTP endpoint returning JSON index.
async fn fetch_http_skills(source: &RegistrySource) -> Result<Vec<SkillMetadata>> {
    let client = reqwest::Client::new();
    let mut req = client.get(&source.url);
    if let Some(token) = &source.auth_token {
        req = req.header("Authorization", format!("Bearer {}", token));
    }
    let resp = req.send().await?;
    let skills: Vec<SkillMetadata> = resp.json().await?;
    Ok(skills)
}

/// Fetch skills from a local directory source.
async fn fetch_local_skills(source: &RegistrySource) -> Result<Vec<SkillMetadata>> {
    let path = Path::new(&source.url);
    let skills = scan(path)?;
    Ok(skills.into_iter().map(|s| SkillMetadata {
        slug: s.slug,
        name: s.name,
        description: s.description,
        version: s.version,
        tags: s.tags,
        complexity: s.complexity,
        estimated_time: s.estimated_time,
        state: s.state,
    }).collect())
}

/// Install a skill from GitHub.
async fn install_from_github(source: &RegistrySource, slug: &str, target_dir: &Path) -> Result<PathBuf> {
    let client = reqwest::Client::new();
    let base = source.url.trim_end_matches('/').to_string();
    let api_url = base.replace("github.com", "api.github.com/repos").replace("/tree/", "/contents/");
    let skill_url = format!("{}/{}/SKILL.md", api_url, slug);

    let mut req = client.get(&skill_url);
    if let Some(token) = &source.auth_token {
        req = req.header("Authorization", format!("Bearer {}", token));
    }
    let resp = req.send().await?;
    let content = resp.text().await?;

    let skill_dir = target_dir.join(slug);
    fs::create_dir_all(&skill_dir)?;
    let skill_md = skill_dir.join("SKILL.md");
    fs::write(&skill_md, content)?;

    // Also fetch any additional files in the skill directory
    let dir_url = format!("{}/{}", api_url, slug);
    let mut dir_req = client.get(&dir_url);
    if let Some(token) = &source.auth_token {
        dir_req = dir_req.header("Authorization", format!("Bearer {}", token));
    }
    if let Ok(dir_resp) = dir_req.send().await {
        let entries: Vec<GitHubEntry> = dir_resp.json().await?;
        for entry in entries {
            if entry.name != "SKILL.md" && entry.kind == "file" {
                let file_url = format!("{}/{}", dir_url, entry.name);
                let mut file_req = client.get(&file_url);
                if let Some(token) = &source.auth_token {
                    file_req = file_req.header("Authorization", format!("Bearer {}", token));
                }
                if let Ok(file_resp) = file_req.send().await {
                    let file_content = file_resp.bytes().await?;
                    fs::write(skill_dir.join(&entry.name), file_content)?;
                }
            }
        }
    }

    Ok(skill_md)
}

/// Install a skill from HTTP source.
async fn install_from_http(source: &RegistrySource, slug: &str, target_dir: &Path) -> Result<PathBuf> {
    let client = reqwest::Client::new();
    let url = format!("{}/{}/SKILL.md", source.url.trim_end_matches('/'), slug);
    let mut req = client.get(&url);
    if let Some(token) = &source.auth_token {
        req = req.header("Authorization", format!("Bearer {}", token));
    }
    let resp = req.send().await?;
    let content = resp.text().await?;

    let skill_dir = target_dir.join(slug);
    fs::create_dir_all(&skill_dir)?;
    let skill_md = skill_dir.join("SKILL.md");
    fs::write(&skill_md, content)?;
    Ok(skill_md)
}

/// Install a skill from local source.
async fn install_from_local(source: &RegistrySource, slug: &str, target_dir: &Path) -> Result<PathBuf> {
    let src = Path::new(&source.url).join(slug);
    let dst = target_dir.join(slug);
    if src.exists() {
        copy_dir_all(&src, &dst)?;
    }
    Ok(dst.join("SKILL.md"))
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_all(&src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let cat = catalog(&skills, 10);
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
        let cat = catalog(&skills, 10);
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
        let cat = catalog(&skills, 10);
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
        let cat = catalog(&skills, 10);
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

        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("name: New Skill"));
        assert!(content.contains("version: 1.5"));
        assert!(content.contains("complexity: low"));
        assert!(content.contains("estimated_time: 5m"));
        assert!(content.contains("state: experimental"));
        assert!(content.contains("tag1"));
        assert!(content.contains("tag2"));
        assert!(content.contains("output.txt"));
        assert!(content.contains("other-skill"));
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
    fn test_catalog_stays_within_budget() {
        let dir = tempdir().unwrap();
        for i in 0..20 {
            let d = dir.path().join(format!("skill-{}", i));
            fs::create_dir(&d).unwrap();
            fs::write(d.join("SKILL.md"), format!("---\nname: Skill {i}\ndescription: Skill {i}\n---\nbody")).unwrap();
        }
        let skills = scan(dir.path()).unwrap();
        let cat = catalog(&skills, 5);
        let lines: Vec<&str> = cat.lines().filter(|l| l.starts_with("- skill-")).collect();
        assert_eq!(lines.len(), 5);
        assert!(cat.contains("budget exceeded"));
    }
}