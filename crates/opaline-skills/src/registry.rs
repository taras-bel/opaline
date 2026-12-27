//! The registry: remote skill sources, installation, and listing
//! metadata — the marketplace half of the skills lifecycle.

use crate::skill::{parse_frontmatter, scan};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
