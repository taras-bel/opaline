//! Upstream update checking: this build's commit against the public repo's
//! main branch. One unauthenticated GitHub compare call per app start
//! (60/hour unauthenticated ceiling — a startup check is nowhere near it),
//! silence on every failure mode: offline, rate-limited or sha-less builds
//! simply show nothing. The chip is information, never a nag — no popups,
//! no badges, no repeat reminders.

/// The public upstream this project is developed against.
const REPO: &str = "taras-bel/opaline";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateState {
    /// Never checked / nothing known — renders nothing.
    Unknown,
    /// A check is in flight — renders nothing (one frame of a spinner is
    /// not worth the layout shift).
    Checking,
    /// Upstream has nothing this build lacks.
    UpToDate,
    /// Upstream main is `count` commits ahead of this build.
    Behind { count: u32, url: String },
}

/// The build commit, if compiled inside a git checkout.
pub fn build_sha() -> Option<&'static str> {
    let sha = env!("OPALINE_BUILD_SHA");
    if sha.is_empty() { None } else { Some(sha) }
}

/// Parse the GitHub compare response (`base...head` where base = this
/// build, head = upstream main). The rule is deliberately simple and holds
/// for every `status` string: `ahead_by` counts commits on upstream main
/// that this build lacks — diverged local builds (a developer's machine
/// carries unpushed commits all the time) still learn what upstream added.
pub fn parse_compare(body: &serde_json::Value) -> UpdateState {
    let ahead = body.get("ahead_by").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if ahead == 0 {
        return UpdateState::UpToDate;
    }
    let url = body
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    UpdateState::Behind {
        count: ahead,
        url: if url.is_empty() { format!("https://github.com/{REPO}") } else { url },
    }
}

/// One blocking GET — run on a dedicated thread, never the UI or wiring
/// runtime. `None` means any failure at all; the UI distinction between
/// "offline" and "up to date" is not worth a chip.
pub fn check_upstream(build_sha: &str) -> Option<UpdateState> {
    let url = format!("https://api.github.com/repos/{REPO}/compare/{build_sha}...main");
    let resp = ureq::get(&url)
        .header("User-Agent", concat!("opaline-desktop/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .call()
        .ok()?;
    let body: serde_json::Value = resp.into_body().read_json().ok()?;
    Some(parse_compare(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_ahead_means_update_available() {
        let body = serde_json::json!({
            "status": "behind",
            "ahead_by": 7,
            "behind_by": 0,
            "html_url": "https://github.com/taras-bel/opaline/compare/abc...main"
        });
        assert_eq!(
            parse_compare(&body),
            UpdateState::Behind { count: 7, url: "https://github.com/taras-bel/opaline/compare/abc...main".into() }
        );
    }

    #[test]
    fn diverged_with_upstream_commits_still_counts() {
        // A developer's build carries unpushed commits: status diverged,
        // behind_by > 0 — but upstream ALSO added two. Those two are news.
        let body = serde_json::json!({ "status": "diverged", "ahead_by": 2, "behind_by": 5 });
        assert!(matches!(parse_compare(&body), UpdateState::Behind { count: 2, .. }));
    }

    #[test]
    fn identical_and_local_ahead_mean_nothing_new() {
        for body in [
            serde_json::json!({ "status": "identical", "ahead_by": 0, "behind_by": 0 }),
            serde_json::json!({ "status": "ahead", "ahead_by": 0, "behind_by": 3 }),
        ] {
            assert_eq!(parse_compare(&body), UpdateState::UpToDate);
        }
    }

    #[test]
    fn malformed_json_degrades_to_up_to_date_not_panic() {
        assert_eq!(parse_compare(&serde_json::json!({})), UpdateState::UpToDate);
        assert_eq!(parse_compare(&serde_json::json!("rate limited")), UpdateState::UpToDate);
    }
}
