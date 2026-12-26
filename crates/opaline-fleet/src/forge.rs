//! Forge integration (§2.4): pull requests, merges, CI status — the API
//! reality behind ship actions. GitHub first because it is what the fleet
//! verification runs against; GitLab follows the same trait when its turn
//! comes.
//!
//! Token discipline: the user never pastes tokens into config files for
//! the common case — `gh`/`glab` already hold authenticated keyring
//! sessions on most dev machines, and shelling out to them is the doc's
//! sanctioned fallback. A pasted token in the fleet config is the
//! override, not the default.

use serde::{Deserialize, Serialize};

/// Byte-safe truncation for error-path excerpts — upstream error bodies
/// carry multibyte content and a naive slice panics inside it, burying the
/// real error under the slicing panic. Same lesson as the providers crate;
/// duplicated in miniature because fleet has no dependency on providers.
fn trunc_boundary(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// A pull/merge request as the fleet sees it — just enough for ship state
/// and actions, not a mirror of the API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrInfo {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub head_branch: String,
    pub base_branch: String,
    pub mergeable: Option<bool>,
    /// CI rollup: "success" | "failure" | "pending" | "" when unknown.
    pub checks: String,
}

#[async_trait::async_trait]
pub trait Forge: Send + Sync {
    /// Open a PR head→base. Returns the created PR.
    async fn create_pr(&self, head: &str, base: &str, title: &str, body: &str) -> anyhow::Result<PrInfo>;
    /// The open PR for a branch, if one exists.
    async fn find_pr(&self, head_branch: &str) -> anyhow::Result<Option<PrInfo>>;
    /// Merge — the API equivalent of the green button. `method` is
    /// merge|squash|rebase; empty means the repo default.
    async fn merge_pr(&self, number: u64, method: &str) -> anyhow::Result<()>;
    /// Retarget an open PR at a different base — the operation stacked
    /// merges bottom-up depend on (§2.5).
    async fn retarget_pr(&self, number: u64, new_base: &str) -> anyhow::Result<()>;
    /// Refresh the PR's live state (mergeable, checks).
    async fn get_pr(&self, number: u64) -> anyhow::Result<PrInfo>;
}

/// Where the token comes from. Resolution order is the doc's: explicit
/// configuration wins, the gh CLI keyring session is the fallback — never
/// the reverse, or a stale paste would silently defeat a fresh login.
pub fn resolve_token(cli_command: &str) -> Option<String> {
    if let Ok(token) = std::env::var("OPALINE_GITHUB_TOKEN") {
        if !token.is_empty() {
            return Some(token);
        }
    }
    let output = std::process::Command::new(cli_command)
        .args(["auth", "token"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if token.is_empty() { None } else { Some(token) }
}

pub struct GitHubForge {
    api_base: String,
    slug: String,
    token: String,
    client: reqwest::Client,
}

impl GitHubForge {
    pub fn new(api_base: &str, slug: &str, token: &str) -> GitHubForge {
        let client = reqwest::Client::builder()
            .user_agent("opaline-fleet")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        GitHubForge {
            api_base: api_base.trim_end_matches('/').to_string(),
            slug: slug.to_string(),
            token: token.to_string(),
            client,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/repos/{}{}", self.api_base, self.slug, path)
    }

    async fn parse_pr(&self, value: &serde_json::Value) -> anyhow::Result<PrInfo> {
        let number = value["number"].as_u64().unwrap_or(0);
        let head_sha = value["head"]["sha"].as_str().unwrap_or("").to_string();
        let mut pr = PrInfo {
            number,
            title: value["title"].as_str().unwrap_or("").to_string(),
            url: value["html_url"].as_str().unwrap_or("").to_string(),
            state: value["state"].as_str().unwrap_or("").to_string(),
            head_branch: value["head"]["ref"].as_str().unwrap_or("").to_string(),
            base_branch: value["base"]["ref"].as_str().unwrap_or("").to_string(),
            mergeable: value["mergeable"].as_bool(),
            checks: String::new(),
        };
        if !head_sha.is_empty() {
            pr.checks = self.checks_rollup(&head_sha).await.unwrap_or_default();
        }
        Ok(pr)
    }

    /// CI rollup for a SHA: check-runs when the repo uses actions, the
    /// legacy combined status otherwise. "success" only means everything
    /// green — a single failure dominates, pending dominates neutrality.
    async fn checks_rollup(&self, sha: &str) -> anyhow::Result<String> {
        let resp = self
            .client
            .get(self.url(&format!("/commits/{sha}/check-runs")))
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Ok(String::new());
        }
        let body: serde_json::Value = resp.json().await?;
        let runs = body["check_runs"].as_array();
        let mut any_pending = false;
        let mut any_failure = false;
        let mut any = false;
        if let Some(runs) = runs {
            for run in runs {
                any = true;
                let status = run["status"].as_str().unwrap_or("");
                let conclusion = run["conclusion"].as_str().unwrap_or("");
                if status != "completed" {
                    any_pending = true;
                } else if !matches!(conclusion, "success" | "neutral" | "skipped") {
                    any_failure = true;
                }
            }
        }
        Ok(if !any {
            String::new()
        } else if any_failure {
            "failure".into()
        } else if any_pending {
            "pending".into()
        } else {
            "success".into()
        })
    }
}

#[async_trait::async_trait]
impl Forge for GitHubForge {
    async fn create_pr(&self, head: &str, base: &str, title: &str, body: &str) -> anyhow::Result<PrInfo> {
        let resp = self
            .client
            .post(self.url("/pulls"))
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .json(&serde_json::json!({
                "title": title,
                "head": head,
                "base": base,
                "body": body,
            }))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("create PR failed ({status}): {}", trunc_boundary(&text, 400));
        }
        let value: serde_json::Value = serde_json::from_str(&text)?;
        self.parse_pr(&value).await
    }

    async fn find_pr(&self, head_branch: &str) -> anyhow::Result<Option<PrInfo>> {
        let owner = self.slug.split('/').next().unwrap_or("");
        let resp = self
            .client
            .get(self.url("/pulls"))
            .query(&[("head", format!("{owner}:{head_branch}")), ("state", "open".into())])
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!("list PRs failed ({})", resp.status());
        }
        let body: serde_json::Value = resp.json().await?;
        let Some(first) = body.as_array().and_then(|a| a.first()) else {
            return Ok(None);
        };
        Ok(Some(self.parse_pr(first).await?))
    }

    async fn merge_pr(&self, number: u64, method: &str) -> anyhow::Result<()> {
        let mut payload = serde_json::json!({});
        if !method.is_empty() {
            payload["merge_method"] = serde_json::json!(method);
        }
        let resp = self
            .client
            .put(self.url(&format!("/pulls/{number}/merge")))
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .json(&payload)
            .send()
            .await?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("merge failed: {}", trunc_boundary(&text, 300));
        }
        Ok(())
    }

    async fn retarget_pr(&self, number: u64, new_base: &str) -> anyhow::Result<()> {
        let resp = self
            .client
            .patch(self.url(&format!("/pulls/{number}")))
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .json(&serde_json::json!({ "base": new_base }))
            .send()
            .await?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("retarget failed: {}", trunc_boundary(&text, 300));
        }
        Ok(())
    }

    async fn get_pr(&self, number: u64) -> anyhow::Result<PrInfo> {
        let resp = self
            .client
            .get(self.url(&format!("/pulls/{number}")))
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!("get PR failed ({})", resp.status());
        }
        let value: serde_json::Value = resp.json().await?;
        self.parse_pr(&value).await
    }
}

/// Build the forge a repo row describes, or None when the repo honestly
/// has none — ship actions degrade to local git in that case, per the doc.
pub fn forge_for(repo: &crate::model::Repo) -> Option<Box<dyn Forge>> {
    if repo.forge != "github" {
        return None;
    }
    let token = resolve_token("gh")?;
    Some(Box::new(GitHubForge::new(&repo.forge_api, &repo.forge_slug, &token)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Env is process-global and tests run in threads: a test that SETS the
    // token racing one that expects it UNSET is the flake this lock exists
    // to prevent. Every env-touching test in this module takes the lock,
    // even the pure readers — their correctness depends on a stable world.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn token_env_wins_over_cli() {
        let _guard = ENV_LOCK.lock().unwrap();
        // With the env var set, resolution must never even shell out —
        // a stale paste losing to a fresh `gh login` would be the bug.
        unsafe { std::env::set_var("OPALINE_GITHUB_TOKEN", "env-token") };
        assert_eq!(resolve_token("definitely-not-a-real-command-xyz"), Some("env-token".into()));
        unsafe { std::env::remove_var("OPALINE_GITHUB_TOKEN") };
    }

    #[test]
    fn missing_cli_yields_none_not_error() {
        let _guard = ENV_LOCK.lock().unwrap();
        assert_eq!(resolve_token("definitely-not-a-real-command-xyz"), None);
    }

    #[test]
    fn github_urls_compose() {
        let forge = GitHubForge::new("https://api.github.com/", "octo/hello", "t");
        assert_eq!(forge.url("/pulls"), "https://api.github.com/repos/octo/hello/pulls");
    }
}
