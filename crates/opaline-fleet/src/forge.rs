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
    /// Empty means UNKNOWN, and unknown must never read as green: the
    /// ship lane treats it as wait — O8-30 exists because the first
    /// version merged red legacy CI as if it were success.
    async fn checks_rollup(&self, sha: &str) -> anyhow::Result<String> {
        // Check-runs paginate at 30 by default — a repo with more checks
        // than the first page carried used to evaluate a PARTIAL rollup
        // where the failure simply never appeared. 100 per page, walk to
        // the short page.
        let mut any = false;
        let mut any_pending = false;
        let mut any_failure = false;
        let mut page = 1u32;
        let mut runs_api_failed = false;
        loop {
            let resp = self
                .client
                .get(self.url(&format!("/commits/{sha}/check-runs?per_page=100&page={page}")))
                .bearer_auth(&self.token)
                .header("Accept", "application/vnd.github+json")
                .send()
                .await?;
            if !resp.status().is_success() {
                runs_api_failed = true;
                break;
            }
            let body: serde_json::Value = resp.json().await?;
            let empty_page = Vec::new();
            let runs = body["check_runs"].as_array().unwrap_or(&empty_page);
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
            if runs.len() < 100 {
                break;
            }
            page += 1;
            // Paranoia bound: 5000 checks on one commit is not a real
            // repository, it is a misbehaving server — and a rollup that
            // paginates forever never answers at all.
            if page > 50 {
                break;
            }
        }
        if !any && !runs_api_failed {
            // Legacy commit-status CI is invisible to the check-runs API —
            // falling back is not optional, or every legacy repo reads as
            // "no CI" and "no CI" must never merge as green either way.
            let resp = self
                .client
                .get(self.url(&format!("/commits/{sha}/status")))
                .bearer_auth(&self.token)
                .header("Accept", "application/vnd.github+json")
                .send()
                .await?;
            if resp.status().is_success() {
                let body: serde_json::Value = resp.json().await?;
                let total = body["total_count"].as_u64().unwrap_or(0);
                if total > 0 {
                    any = true;
                    match body["state"].as_str().unwrap_or("") {
                        "success" => {}
                        "pending" => any_pending = true,
                        // "error" | "failure" both dominate.
                        _ => any_failure = true,
                    }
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

    // ── O8-30 regression locks, against a mock HTTP server answering
    // GitHub-shaped JSON. Mocking OUR half of a spec-defined wire is the
    // sanctioned shape; the caprices live in production verification.

    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// Serve GitHub-flavored responses: the handler receives the request
    /// path+query and answers the canned JSON for it. One thread per
    /// connection; the listener dies with the test process.
    fn mock_github(respond: impl Fn(&str) -> (u16, String) + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                    continue;
                }
                // Drain headers; body length is irrelevant for GETs.
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, body) = respond(&path);
                let reason = if status == 200 { "OK" } else { "ERR" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://127.0.0.1:{port}/")
    }

    fn forge_at(base: &str) -> GitHubForge {
        GitHubForge::new(base, "octo/hello", "t")
    }

    #[tokio::test]
    async fn legacy_status_failure_surfaces_when_check_runs_are_empty() {
        let base = mock_github(|path| {
            if path.contains("/check-runs") {
                (200, r#"{"total_count":0,"check_runs":[]}"#.to_string())
            } else if path.contains("/status") {
                (200, r#"{"state":"failure","total_count":2,"statuses":[{},{}]}"#.to_string())
            } else {
                (404, "{}".into())
            }
        });
        let rollup = forge_at(&base).checks_rollup("deadbeef").await.unwrap();
        assert_eq!(rollup, "failure", "red legacy CI is failure — the pre-fallback code merged it as green");
    }

    #[tokio::test]
    async fn check_runs_paginate_past_the_first_page() {
        let base = mock_github(|path| {
            if path.contains("&page=1") {
                // Exactly 100 success runs — a full page, so the rollup
                // must ask for page 2, where the failure lives.
                let runs: Vec<String> = (0..100)
                    .map(|_| r#"{"status":"completed","conclusion":"success"}"#.to_string())
                    .collect();
                (200, r#"{"total_count":101,"check_runs":["#.to_string() + &runs.join(",") + "]}")
            } else if path.contains("&page=2") {
                (200, r#"{"total_count":101,"check_runs":[{"status":"completed","conclusion":"failure"}]}"#.to_string())
            } else {
                (404, "{}".into())
            }
        });
        let rollup = forge_at(&base).checks_rollup("deadbeef").await.unwrap();
        assert_eq!(rollup, "failure", "a failure on page 2 dominates — the unpaginated code never saw it");
    }

    #[tokio::test]
    async fn no_ci_anywhere_is_unknown_not_success() {
        let base = mock_github(|path| {
            if path.contains("/check-runs") {
                (200, r#"{"total_count":0,"check_runs":[]}"#.to_string())
            } else if path.contains("/status") {
                (200, r#"{"state":"pending","total_count":0,"statuses":[]}"#.to_string())
            } else {
                (404, "{}".into())
            }
        });
        let rollup = forge_at(&base).checks_rollup("deadbeef").await.unwrap();
        assert_eq!(rollup, "", "a sha with literally no CI is unknown — and ship treats unknown as wait");
    }

    #[tokio::test]
    async fn green_check_runs_still_rollup_success() {
        let base = mock_github(|path| {
            if path.contains("/check-runs") {
                (200, r#"{"total_count":1,"check_runs":[{"status":"completed","conclusion":"success"}]}"#.to_string())
            } else {
                (404, "{}".into())
            }
        });
        let rollup = forge_at(&base).checks_rollup("deadbeef").await.unwrap();
        assert_eq!(rollup, "success", "the honest green path did not regress");
    }
}
