//! The review panel — multi-perspective diff review as a runtime-orchestrated
//! procedure.
//!
//! Why orchestration instead of a model-driven skill: the gstack lesson is
//! that a full review sequence was completed in 0 of 20 pilot runs when the
//! model was merely ASKED to follow it. Here the model cannot skip steps
//! because the model is not driving — the runtime fans out the specialist
//! subagents, applies the evidence gate in deterministic code, dedups, and
//! assembles the report. Enforcement by construction, not by hope.
//!
//! The evidence gate is the piece no prompt-only system can have: every
//! finding must quote code verbatim, and the quote is checked against the
//! actual diff bytes. A finding whose quote is absent from the diff is a
//! hallucination or drifted context — rejected by string comparison, not by
//! another model's judgment.

use crate::agent::AgentRuntime;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

/// Specialist roster. Diversity comes from the checklist, not the vendor —
/// the outside voice (a second provider) covers vendor-correlated blind
/// spots. Keep each checklist narrow: a universal reviewer is the
/// single-pass baseline this panel exists to beat.
pub const SPECIALISTS: &[(&str, &str)] = &[
    ("correctness", "Logic errors: wrong conditions, off-by-one, inverted checks, incorrect arithmetic, wrong variable use, missing error handling that changes behavior, incorrect state transitions."),
    ("security", "Exploitable defects: injection of any kind, secrets in code, unsafe deserialization, path traversal, missing authentication/authorization checks, unsafe use of untrusted input, privilege escalation paths."),
    ("reliability", "Failure under stress: panics on edge input, deadlocks, race conditions, resource leaks (unclosed handles, unbounded growth), missing timeouts, error paths that abandon invariants."),
    ("edge-cases", "Boundary behavior: empty inputs, unicode and multi-byte text, huge inputs, zero/negative numbers, concurrent access, partial failure mid-operation, platform-specific hazards."),
    ("simplification", "Needless complexity that obscures defects: dead code, duplication, convoluted control flow a simpler form would make obviously correct, abstractions with a single use that hide behavior."),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Minor,
    Major,
    Critical,
}

/// Vocabulary drift across vendors is certain — one model's "high" is
/// another's "critical". Mapping absorbs the drift into the panel's three
/// tiers; an unrecognized word fails the parse honestly rather than
/// silently downgrading to noise.
impl<'de> Deserialize<'de> for Severity {
    fn deserialize<D>(d: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(d)?.to_lowercase();
        match raw.as_str() {
            "critical" | "blocker" | "severe" => Ok(Severity::Critical),
            "major" | "high" | "medium" | "moderate" | "important" => Ok(Severity::Major),
            "minor" | "low" | "trivial" | "info" | "informational" | "nit" => Ok(Severity::Minor),
            other => Err(serde::de::Error::custom(format!("unknown severity '{other}'"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    pub specialist: String,
    pub path: String,
    pub line: u32,
    pub quote: String,
    pub title: String,
    pub detail: String,
}

/// What one specialist returned before the gate — kept separate so the
/// report can distinguish "specialist found nothing" from "specialist
/// failed", because silent emptiness is the worst outcome a panel can
/// report.
#[derive(Debug)]
pub enum SpecialistOutcome {
    Findings(Vec<Finding>),
    /// The report text did not parse as the findings contract. The raw
    /// text is preserved in the report appendix — never silently dropped.
    Unstructured(String),
    Failed(String),
}

#[derive(Debug, Serialize)]
pub struct ReviewReport {
    pub findings: Vec<Finding>,
    /// Count of findings the evidence gate rejected — the number itself is
    /// a calibration signal about the reviewing model.
    pub gate_rejected: usize,
    /// Specialists that produced unparseable output: (name, raw text).
    /// Surfaced, not hidden — a panel that silently loses a specialist
    /// reports false confidence.
    pub unstructured: Vec<(String, String)>,
    pub failed_specialists: Vec<String>,
    pub diff_bytes: usize,
    pub diff_truncated: bool,
    pub files_changed: usize,
    pub outside_voice: bool,
    /// Specialists whose first output failed validation and needed the
    /// correction retry — names surfaced because retries are cost and
    /// cost is a calibration signal about the model.
    pub retried: Vec<String>,
    /// O5-06: deterministic sec_scan findings that fall OUTSIDE the
    /// reviewed diff. They are never fake-quoted through the evidence
    /// gate and never silently dropped — exact workspace positions ride
    /// here, honestly labeled as not diff-evidence.
    pub out_of_diff_findings: Vec<opaline_tools::sec_static::SecFinding>,
}

impl ReviewReport {
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Review panel report\n\n");
        out.push_str(&format!(
            "- diff: {} bytes across {} files{}\n- findings: {} ({} rejected by the evidence gate)\n- outside voice: {}\n\n",
            self.diff_bytes,
            self.files_changed,
            if self.diff_truncated { " (TRUNCATED — review incomplete by construction)" } else { "" },
            self.findings.len(),
            self.gate_rejected,
            if self.outside_voice { "ran" } else { "not configured" },
        ));
        if self.diff_truncated {
            out.push_str("**WARNING: the diff exceeded the review cap — findings cover a prefix only.**\n\n");
        }
        if !self.retried.is_empty() {
            out.push_str(&format!(
                "- validation retries: {} (first output failed the findings contract)\n\n",
                self.retried.join(", ")
            ));
        }
        let mut sorted = self.findings.clone();
        sorted.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.path.cmp(&b.path)).then(a.line.cmp(&b.line)));
        for f in &sorted {
            out.push_str(&format!(
                "## [{:?}] {} — {}:{}\n\n**{}**\n\n> {}\n\n{}\n\n",
                f.severity, f.title, f.path, f.line, f.specialist, f.quote.trim(), f.detail,
            ));
        }
        if !self.out_of_diff_findings.is_empty() {
            out.push_str("\n---\n\n# Out-of-diff security findings\n\n");
            out.push_str("Deterministic scanner findings OUTSIDE the reviewed diff, at exact workspace positions. These never passed through the evidence gate — the diff is not their evidence — and they were never fake-quoted to pretend otherwise. Secret values are redacted by design.\n\n");
            let mut sorted_out = self.out_of_diff_findings.clone();
            sorted_out.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.path.cmp(&b.path)).then(a.line.cmp(&b.line)));
            for f in sorted_out.iter().take(50) {
                out.push_str(&format!(
                    "- **[{}]** `{}:{}` — {} (`{}:{}`){}\n",
                    f.severity.as_str(),
                    f.path,
                    f.line,
                    f.title,
                    f.scanner,
                    f.rule_id,
                    if f.is_secret { " — secret value redacted" } else { "" },
                ));
            }
            if sorted_out.len() > 50 {
                out.push_str(&format!("- … and {} more (truncated in markdown)\n", sorted_out.len() - 50));
            }
        }
        if !self.unstructured.is_empty() {
            out.push_str("\n---\n\n# Appendix: unstructured specialist output\n\n");
            out.push_str("These specialists produced text the findings contract could not parse. Preserved verbatim — a human may still mine it.\n\n");
            for (name, text) in &self.unstructured {
                out.push_str(&format!("## {} (unstructured)\n\n{}\n\n", name, text));
            }
        }
        if !self.failed_specialists.is_empty() {
            out.push_str(&format!(
                "\n---\n\n**Specialists that failed to run: {}** — the panel is incomplete.\n",
                self.failed_specialists.join(", ")
            ));
        }
        out
    }
}

fn now_id() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The findings contract the specialists are held to. JSON inside a fenced
/// block or bare — parsed leniently, enforced by the gate.
fn specialist_prompt(name: &str, checklist: &str) -> String {
    format!(
        "You are the {name} specialist on a code review panel. Your checklist:\n\n\
        {checklist}\n\n\
        Review the diff in the user message. Report ONLY findings in your specialty — \
        other specialists cover other angles. For each finding you MUST provide:\n\
        - severity: \"critical\" (definitely wrong / exploitable), \"major\" (wrong under realistic conditions), \"minor\"\n\
        - path: the file path exactly as it appears in the diff header\n\
        - line: the line number in the NEW version of the file\n\
        - quote: a verbatim copy of the offending line(s) from the diff — copied byte-for-byte, never paraphrased\n\
        - title: one-line summary\n\
        - detail: the trigger trace — what input or sequence reaches this defect and what breaks. \
        A finding without a concrete trigger is speculation; do not report speculation.\n\n\
        Output ONLY a JSON array of findings, no prose around it. Empty array [] if your \
        specialty finds nothing — reporting nothing is a correct outcome, not a failure.\n\n\
        Example: [{{\"severity\":\"critical\",\"path\":\"src/main.rs\",\"line\":42,\"quote\":\"let x = v[i];\",\"title\":\"out-of-bounds index\",\"detail\":\"when the input file is empty, v is empty and i=0 panics\"}}]"
    , name = name, checklist = checklist)
}

/// Parse specialist output leniently: first `[` to last `]`. Models wrap
/// JSON in fences and prose; the contract is the array, not the wrapping.
pub fn parse_findings(specialist: &str, text: &str) -> Option<Vec<Finding>> {
    parse_findings_with_reason(specialist, text).ok()
}

/// The reasoned variant — the correction string IS the retry mechanism
/// (NOCA's ModelRetry lesson: validation feedback must say WHAT was wrong,
/// a bare "try again" teaches nothing). Reasons are written to be shown
/// to the model verbatim.
pub fn parse_findings_with_reason(specialist: &str, text: &str) -> Result<Vec<Finding>, String> {
    let start = text.find('[');
    let end = text.rfind(']');
    let (start, end) = match (start, end) {
        (Some(s), Some(e)) if e > s => (s, e),
        _ => {
            return Err(format!(
                "no JSON array found in your output — respond with ONLY the array, no prose before or after (your output began: {})",
                text.chars().take(160).collect::<String>()
            ));
        }
    };
    #[derive(Deserialize)]
    struct RawFinding {
        severity: Severity,
        path: String,
        line: u32,
        quote: String,
        title: String,
        detail: String,
    }
    let raw: Vec<RawFinding> = serde_json::from_str(&text[start..=end]).map_err(|e| {
        // serde's error names the exact deficiency — missing field, wrong
        // type, unknown severity word — which is precisely what the model
        // needs to correct course.
        format!("the JSON array did not match the findings contract ({e}) — every element needs severity/path/line/quote/title/detail, severity one of critical/major/minor")
    })?;
    Ok(raw
        .into_iter()
        .map(|r| Finding {
            severity: r.severity,
            specialist: specialist.to_string(),
            path: r.path,
            line: r.line,
            quote: r.quote,
            title: r.title,
            detail: r.detail,
        })
        .collect())
}

/// The evidence gate, in deterministic code: the quote must appear in the
/// diff bytes and the path must appear in a diff header. Whitespace-normalized
/// comparison — specialists copy loosely around indentation, and a gate that
/// rejects correct findings trains the panel to be ignored.
/// Strip the diff-marker prefixes reviewers and models both carry
/// inconsistently: `a/src/x` and `src/x` are the same file.
fn strip_diff_prefix(p: &str) -> &str {
    p.strip_prefix("a/").or_else(|| p.strip_prefix("b/")).unwrap_or(p)
}

/// The b-side path of one `diff --git a/x b/y` header line — exact
/// extraction, never a substring test. Paths with spaces ride git's
/// quoting and are honestly out of scope for this parser: the gate
/// failing closed on them costs one finding, not one vulnerability.
fn diff_git_b_path(line: &str) -> Option<&str> {
    line.strip_prefix("diff --git ")?.split(" b/").nth(1)
}

/// Walk the diff file-by-file and call `f` with (b_path, hunk_content)
/// for each file section — hunk content being the concatenated `+`/`-`/
/// context lines WITHOUT their one-char prefixes and WITHOUT the `+++`/
/// `---` headers. One parse for the gate and the line derivation, so the
/// two can never disagree about what "this file's evidence" means.
fn for_each_diff_file<'a>(diff: &'a str, mut f: impl FnMut(&'a str, String)) {
    let mut current: Option<&str> = None;
    let mut content = String::new();
    let mut flush = |current: &mut Option<&'a str>, content: &mut String, f: &mut dyn FnMut(&'a str, String)| {
        if let Some(path) = current.take() {
            f(path, std::mem::take(content));
        }
    };
    for line in diff.lines() {
        if line.starts_with("diff --git") {
            flush(&mut current, &mut content, &mut f);
            current = diff_git_b_path(line).map(|s| s as &'a str);
            continue;
        }
        if current.is_none() {
            continue;
        }
        if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
            continue;
        }
        match line.as_bytes().first() {
            Some(b'+') | Some(b'-') | Some(b' ') => {
                content.push_str(&line[1..]);
                content.push('\n');
            }
            _ => {}
        }
    }
    flush(&mut current, &mut content, &mut f);
}

pub fn passes_evidence_gate(finding: &Finding, diff: &str) -> bool {
    fn normalize(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    let norm_quote = normalize(&finding.quote);
    if norm_quote.is_empty() {
        return false;
    }
    let target = strip_diff_prefix(finding.path.trim());
    let mut file_found = false;
    let mut quote_in_file = false;
    for_each_diff_file(diff, |path, content| {
        // Exact equality after prefix-stripping — the substring test used
        // to let `foo.rs` borrow the evidence of `my_foo.rs`, and a quote
        // from file A pass against file B's identical boilerplate.
        if strip_diff_prefix(path) == target {
            file_found = true;
            if normalize(&content).contains(&norm_quote) {
                quote_in_file = true;
            }
        }
    });
    file_found && quote_in_file
}


/// Derive the TRUE new-file line number of a finding from the position of
/// its quote inside the diff — because the gate already proved the quote
/// is verbatim-present, its location is a deterministic fact, unlike the
/// model's counting. Small models drift on line numbers by ±10 in a 40-line
/// file (measured); the diff parse does not. Returns None only when the
/// hunk header math can't place it — the caller falls back to the model's
/// claim rather than dropping the finding.
pub fn derive_true_line(diff: &str, path: &str, quote: &str) -> Option<u32> {
    let needle = quote.lines().next()?.split_whitespace().collect::<Vec<_>>().join(" ");
    if needle.is_empty() {
        return None;
    }
    let target = strip_diff_prefix(path.trim());
    let mut in_file = false;
    let mut new_line: u32 = 0;
    let mut old_line: u32 = 0;
    for line in diff.lines() {
        if line.starts_with("diff --git") {
            // Exact b-path equality — the substring test let a quote be
            // placed inside the wrong file whenever one path was a
            // prefix of another (`foo.rs` inside `my_foo.rs`).
            in_file = diff_git_b_path(line).map(strip_diff_prefix) == Some(target);
            continue;
        }
        if !in_file {
            continue;
        }
        if line.starts_with("@@") {
            // @@ -a,b +c,d @@ — the first hunk line is old-file a, new-file c.
            let mut old_n = 0u32;
            let mut new_n = 0u32;
            for part in line.split_whitespace() {
                if let Some(rest) = part.strip_prefix('-') {
                    old_n = rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
                } else if let Some(rest) = part.strip_prefix('+') {
                    new_n = rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
                }
            }
            old_line = old_n;
            new_line = new_n;
            continue;
        }
        if new_line == 0 && old_line == 0 {
            continue;
        }
        let byte = line.as_bytes().first().copied();
        // A finding about REMOVED code is real evidence — deleted lines
        // are exactly where smells get cut. `-` lines are candidates too,
        // anchored on the LEFT side: the deleted code has no new-file
        // line, and pretending otherwise is how findings about removals
        // used to fall back to the model's drifted counting.
        let (is_candidate, advances_new, advances_old, anchor_new) = match byte {
            Some(b'+') => (true, true, false, true),
            Some(b' ') => (true, true, true, true),
            Some(b'-') => (true, false, true, false),
            _ => (false, false, false, true),
        };
        if is_candidate {
            let content = line[1..].split_whitespace().collect::<Vec<_>>().join(" ");
            // Containment either direction: specialists quote fragments and
            // windows loosely; the gate already guaranteed presence, so a
            // hit here is placement, not invention.
            if !content.is_empty() && (needle.contains(&content) || content.contains(&needle)) {
                return Some(if anchor_new { new_line } else { old_line });
            }
        }
        if advances_new {
            new_line += 1;
        }
        if advances_old {
            old_line += 1;
        }
    }
    None
}

/// O5-06 — the new-side line coverage of a diff: for every file, the set
/// of new-file line numbers that appear inside its hunks (`+` lines and
/// context lines both count — both are diff evidence; `-` lines have no
/// new-file existence). This is the deterministic answer to "is the
/// scanner's line actually inside the reviewed change" — the question the
/// evidence gate asks of machine findings exactly as of model ones.
pub fn diff_new_side_lines(diff: &str) -> std::collections::HashMap<String, std::collections::HashSet<u32>> {
    let mut out: std::collections::HashMap<String, std::collections::HashSet<u32>> = std::collections::HashMap::new();
    let mut current: Option<String> = None;
    let mut new_line: u32 = 0;
    for line in diff.lines() {
        if line.starts_with("diff --git") {
            current = diff_git_b_path(line).map(|p| strip_diff_prefix(p).to_string());
            continue;
        }
        let Some(path) = current.clone() else { continue };
        if line.starts_with("@@") {
            let mut new_n = 0u32;
            for part in line.split_whitespace() {
                if let Some(rest) = part.strip_prefix('+') {
                    new_n = rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
                }
            }
            new_line = new_n;
            continue;
        }
        if new_line == 0 {
            continue;
        }
        match line.as_bytes().first() {
            Some(b'+') => {
                out.entry(path).or_default().insert(new_line);
                new_line += 1;
            }
            Some(b' ') => {
                out.entry(path).or_default().insert(new_line);
                new_line += 1;
            }
            _ => {}
        }
    }
    out
}

/// O5-06 — integrate deterministic sec_scan findings into the review
/// WITHOUT weakening the evidence gate. The discipline exactly as specced:
///
/// - a finding whose line is inside the diff's new-side coverage gets its
///   quote as the EXACT workspace line — read from the file, never
///   model-shaped — and is admitted ONLY if the unmodified evidence gate
///   passes on it, with derive_true_line correcting the position;
/// - everything else — outside the diff, unverifiable, unreadable — goes
///   to the out-of-diff section. Demotion is honest, never silent, and
///   nothing is ever fake-quoted to force admission.
///
/// Returns (admitted findings, out-of-diff findings).
pub fn integrate_sec_findings(
    workspace: &std::path::Path,
    diff: &str,
    sec: Vec<opaline_tools::sec_static::SecFinding>,
) -> (Vec<Finding>, Vec<opaline_tools::sec_static::SecFinding>) {
    let coverage = diff_new_side_lines(diff);
    let mut admitted = Vec::new();
    let mut out_of_diff = Vec::new();
    for f in sec {
        let in_diff = coverage.get(&f.path).map(|lines| lines.contains(&f.line)).unwrap_or(false);
        if !in_diff {
            out_of_diff.push(f);
            continue;
        }
        // The quote is a fact read from the workspace, not a recollection.
        let line_text = std::fs::read_to_string(workspace.join(&f.path))
            .ok()
            .and_then(|content| content.lines().nth(f.line.saturating_sub(1) as usize).map(|l| l.to_string()));
        let Some(quote) = line_text.filter(|q| !q.trim().is_empty()) else {
            out_of_diff.push(f);
            continue;
        };
        let severity = match f.severity {
            opaline_tools::sec_static::SecSeverity::Minor => Severity::Minor,
            opaline_tools::sec_static::SecSeverity::Major => Severity::Major,
            opaline_tools::sec_static::SecSeverity::Critical => Severity::Critical,
        };
        let mut finding = Finding {
            severity,
            specialist: format!("sec:{}", f.scanner),
            path: f.path.clone(),
            line: f.line,
            quote,
            title: f.title.clone(),
            detail: f.detail.clone(),
        };
        // The SAME gate, unmodified: machine findings get zero leniency.
        if passes_evidence_gate(&finding, diff) {
            if let Some(true_line) = derive_true_line(diff, &finding.path, &finding.quote) {
                finding.line = true_line;
            }
            admitted.push(finding);
        } else {
            // Gate rejection of a machine finding means the quote is not
            // diff evidence after all (whitespace drift, truncation at the
            // diff cap) — the honest bucket is out-of-diff, not force-feeding.
            out_of_diff.push(f);
        }
    }
    (admitted, out_of_diff)
}

/// Same root cause = one finding. Line numbers drift between specialists'
/// counting — but proximity ALONE is not merge evidence: the seeded-bug
/// measurement caught an SQL injection devoured by an inverted-validation
/// finding three lines away, because in small files distinct defects live
/// numerically close. The load-bearing evidence is the QUOTE: two findings
/// about the same root cause quote the same offending code; distinct
/// defects at nearby lines quote different code. Merge requires proximity
/// AND quote overlap — containment or majority token overlap.
pub fn dedup(findings: Vec<Finding>) -> Vec<Finding> {
    fn quotes_overlap(a: &str, b: &str) -> bool {
        let na = a.split_whitespace().collect::<Vec<_>>().join(" ");
        let nb = b.split_whitespace().collect::<Vec<_>>().join(" ");
        if na.is_empty() || nb.is_empty() {
            return false;
        }
        if na.contains(&nb) || nb.contains(&na) {
            return true;
        }
        let ta: std::collections::HashSet<&str> = na.split(' ').collect();
        let tb: std::collections::HashSet<&str> = nb.split(' ').collect();
        let shared = ta.intersection(&tb).count();
        shared * 2 >= ta.len().min(tb.len())
    }
    // Merge is LOSSLESS by design: the failure-mode asymmetry is brutal —
    // a duplicate surviving costs the human one redundant paragraph, while
    // a distinct defect silently deleted is exactly the loss the panel
    // exists to prevent. Merged entries keep the highest severity, credit
    // every specialist, and concatenate divergent titles and details.
    let mut kept: Vec<Finding> = Vec::new();
    for f in findings {
        if let Some(existing) = kept.iter_mut().find(|k| {
            // Proximity is load-bearing, not decorative: the seeded-bug
            // measurement caught an SQL injection devoured by an inverted-
            // validation finding three lines away on quote overlap alone.
            // The threshold is the measured small-model drift (±10) — wide
            // enough for one root cause counted twice, narrow enough that
            // the ten-thousand-repetition boilerplate pattern at distant
            // lines stays two findings as it should.
            let near = k.line.abs_diff(f.line) <= 10;
            k.path == f.path && near && quotes_overlap(&k.quote, &f.quote)
        }) {
            if f.severity > existing.severity {
                existing.severity = f.severity;
            }
            if !existing.specialist.split(',').any(|sp| sp == f.specialist) {
                existing.specialist = format!("{},{}", existing.specialist, f.specialist);
            }
            fn similar(a: &str, b: &str) -> bool {
                let ta: std::collections::HashSet<String> =
                    a.split_whitespace().map(|w| w.to_lowercase()).collect();
                let tb: std::collections::HashSet<String> =
                    b.split_whitespace().map(|w| w.to_lowercase()).collect();
                let shared = ta.intersection(&tb).count();
                !ta.is_empty() && !tb.is_empty() && shared * 5 >= ta.len().min(tb.len()) * 3
            }
            let similar_titles = similar(&existing.title, &f.title);
            if !similar_titles
                && !existing.title.contains(&f.title)
                && !f.title.contains(&existing.title)
            {
                existing.title = format!("{} / {}", existing.title, f.title);
            } else if f.title.len() > existing.title.len() && similar_titles {
                // Near-identical wording: keep the more informative spelling.
                existing.title = f.title.clone();
            }
            if similar(&existing.detail, &f.detail) {
                // Corroborating analyses converge in wording — keep the
                // more informative spelling instead of concatenating
                // restatements. Divergent ones concatenate losslessly.
                if f.detail.len() > existing.detail.len() {
                    existing.detail = f.detail.clone();
                }
            } else if !existing.detail.contains(&f.detail) && !f.detail.contains(&existing.detail) {
                existing.detail = format!("{} — ALSO: {}", existing.detail, f.detail);
            }
        } else {
            kept.push(f);
        }
    }
    kept
}

/// Compute what there is to review: everything since divergence from base,
/// including uncommitted work — "review my changes" means all of them.
/// `git diff <merge-base>` against the working tree covers both committed-
/// ahead and dirty files in one invocation. Returns (diff, truncated).
pub fn compute_diff(workspace: &Path, base: &str, cap_bytes: usize) -> anyhow::Result<(String, bool)> {
    let merge_base = std::process::Command::new("git")
        .args(["merge-base", base, "HEAD"])
        .current_dir(workspace)
        .output()
        .map_err(|e| anyhow::anyhow!("git merge-base failed to start: {e}"))?;
    if !merge_base.status.success() {
        anyhow::bail!(
            "git merge-base {} HEAD failed: {}",
            base,
            String::from_utf8_lossy(&merge_base.stderr).trim()
        );
    }
    let mb = String::from_utf8_lossy(&merge_base.stdout).trim().to_string();
    if mb.is_empty() {
        anyhow::bail!("no merge base with {base} — unrelated histories?");
    }
    let diff = std::process::Command::new("git")
        .args(["diff", &mb])
        .current_dir(workspace)
        .output()
        .map_err(|e| anyhow::anyhow!("git diff failed to start: {e}"))?;
    if !diff.status.success() {
        anyhow::bail!("git diff failed: {}", String::from_utf8_lossy(&diff.stderr).trim());
    }
    let text = String::from_utf8_lossy(&diff.stdout).to_string();
    if text.len() > cap_bytes {
        // Cut at a line boundary — a truncated diff must still be parseable
        // by the evidence gate, and a mid-line cut manufactures false
        // rejections at the boundary.
        let mut end = cap_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        let cut = text[..end].rfind('\n').unwrap_or(end);
        Ok((text[..cut].to_string(), true))
    } else {
        Ok((text, false))
    }
}

pub struct ReviewOutcome {
    pub report: ReviewReport,
    pub markdown: String,
    pub total_usage: opaline_providers::Usage,
}

/// Run the panel. `runtime` carries the shared control plane — permissions,
/// handler, hooks — exactly as subagents do: review must not weaken the
/// perimeter. `outside` is an optional second-vendor runtime: its blind
/// spots decorrelate from the builder's, which is the entire point.
///
/// Parallelism: each specialist is its own delegated run on its own tokio
/// task. They share the runtime's provider connection pool; inference
/// servers batch, so the panel costs wall-time of ONE specialist plus
/// queueing, not the sum.
/// The outcome of one validated specialist run — the retry discipline
/// made explicit in the type.
enum SpecialistRun {
    Parsed { findings: Vec<Finding>, usage: opaline_providers::Usage, retried: bool },
    /// Both attempts failed validation — the LAST output rides the
    /// appendix verbatim; silent emptiness is the panel's worst outcome.
    Unstructured { text: String, usage: opaline_providers::Usage, retried: bool },
    Failed(String),
}

/// One specialist run under NOCA's ModelRetry discipline: output that
/// fails the findings contract earns exactly ONE retry carrying the
/// correction string — the failure named precisely enough to fix. The
/// correction rides as a fresh delegated run because specialists are
/// stateless by design; the diff is repeated so the retry stands alone.
/// Retries are cost, and cost is reported: the panel report names who
/// needed one.
async fn run_validated(
    rt: Arc<AgentRuntime>,
    name: &str,
    prompt: &str,
    body: &str,
    cancel: Arc<std::sync::atomic::AtomicBool>,
) -> SpecialistRun {
    let first = match rt
        .run_delegated_interruptible(&format!("review-{name}-{}", now_id()), prompt, body, cancel.clone())
        .await
    {
        Ok(r) => r,
        Err(e) => return SpecialistRun::Failed(format!("{e}")),
    };
    let crate::agent::DelegatedOutcome { report, usage: mut usage, .. } = first;
    match parse_findings_with_reason(name, &report) {
        // Note: an empty array parses fine — an honest "nothing found"
        // is not a validation failure and earns no retry.
        Ok(findings) => SpecialistRun::Parsed { findings, usage, retried: false },
        Err(reason) => {
            let retry_body = format!(
                "{body}

---
VALIDATION FAILURE: {reason}.                  Respond again, and respond with ONLY the JSON array."
            );
            let second = match rt
                .run_delegated_interruptible(&format!("review-{name}-retry-{}", now_id()), prompt, &retry_body, cancel.clone())
                .await
            {
                Ok(r) => r,
                Err(e) => return SpecialistRun::Failed(format!("retry: {e}")),
            };
            let crate::agent::DelegatedOutcome { report: report2, usage: usage2, .. } = second;
            usage.input += usage2.input;
            usage.output += usage2.output;
            match parse_findings_with_reason(name, &report2) {
                Ok(findings) => SpecialistRun::Parsed { findings, usage, retried: true },
                Err(_) => SpecialistRun::Unstructured { text: report2, usage, retried: true },
            }
        }
    }
}

pub async fn run_panel(
    runtime: Arc<AgentRuntime>,
    outside: Option<Arc<AgentRuntime>>,
    diff: &str,
    diff_truncated: bool,
    sec_findings: Vec<opaline_tools::sec_static::SecFinding>,
) -> ReviewOutcome {
    let files_changed = diff.lines().filter(|l| l.starts_with("diff --git")).count();
    let diff_bytes = diff.len();

    // Cancellation architecture (O5-04): specialists used to be spawned
    // detached — dropping the panel future left them burning tokens and
    // writing sessions nobody would ever read. Two layers now, because
    // they answer different failures: the shared flag ends every child
    // turn GRACEFULLY at its next iteration boundary (tool pairs closed,
    // turn rows honest), and the JoinSet is the backstop — its drop
    // aborts anything still running, covering a genuinely stuck
    // completion the flag cannot reach. Declaration order IS the
    // mechanism: the guard fires first on drop, the abort second.
    let mut set: tokio::task::JoinSet<(&'static str, SpecialistRun)> = tokio::task::JoinSet::new();
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    for &(name, checklist) in SPECIALISTS {
        let rt = runtime.clone();
        let prompt = specialist_prompt(name, checklist);
        let body = format!(
            "Review this diff as the {} specialist.\n\n```diff\n{}\n```",
            name, diff
        );
        let flag = cancel.clone();
        set.spawn(async move {
            let result = run_validated(rt, name, &prompt, &body, flag).await;
            (name, result)
        });
    }
    let _cancel_guard = CancelOnDrop(cancel.clone());
    let outside_configured = outside.is_some();
    if let Some(rt) = outside {
        let prompt = "You are the outside voice on a code review panel — a second model \
            whose entire value is that your blind spots differ from the builders'. \
            Review the diff with fresh eyes: what is actually broken, what will hurt \
            in production. Follow the same findings contract: ONLY a JSON array with \
            severity/path/line/quote/title/detail, quote copied verbatim from the diff, \
            detail carrying the concrete trigger trace. Empty array if nothing."
            .to_string();
        let body = format!("Review this diff.\n\n```diff\n{}\n```", diff);
        let flag = cancel.clone();
        set.spawn(async move {
            let result = run_validated(rt, "outside-voice", &prompt, &body, flag).await;
            ("outside-voice", result)
        });
    }

    let mut raw_findings = Vec::new();
    let mut unstructured: Vec<(String, String)> = Vec::new();
    let mut failed = Vec::new();
    let mut total_usage = opaline_providers::Usage::default();

    let mut retried: Vec<String> = Vec::new();
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((name, SpecialistRun::Parsed { findings, usage, retried: did })) => {
                total_usage.input += usage.input;
                total_usage.output += usage.output;
                if did {
                    retried.push(name.to_string());
                }
                raw_findings.extend(findings);
            }
            Ok((name, SpecialistRun::Unstructured { text, usage, retried: did })) => {
                total_usage.input += usage.input;
                total_usage.output += usage.output;
                if did {
                    retried.push(format!("{name} (still unparseable)"));
                }
                unstructured.push((name.to_string(), text));
            }
            Ok((name, SpecialistRun::Failed(e))) => failed.push(format!("{name} ({e})")),
            Err(e) => {
                // An abort in flight is not a specialist failure — it is
                // the cancellation machinery working. Only genuine panics
                // belong in the report.
                if !e.is_cancelled() {
                    failed.push(format!("join error ({e})"));
                }
            }
        }
    }

    // The gate, then the merge — order matters: deduping hallucinated
    // findings together would smear a real quote across a fake one.
    let mut gate_rejected = 0usize;
    let mut gated = Vec::new();
    for mut f in raw_findings {
        if passes_evidence_gate(&f, diff) {
            // The model's line number is a claim; the quote's position in
            // the diff is a fact. Facts win.
            if let Some(true_line) = derive_true_line(diff, &f.path, &f.quote) {
                f.line = true_line;
            }
            gated.push(f);
        } else {
            gate_rejected += 1;
        }
    }
    // O5-06 — deterministic scanner findings join the pool AFTER passing
    // the same unmodified gate inside integrate_sec_findings; the dedup
    // merge then lets a model finding and a machine finding corroborate
    // one root cause exactly as two model findings would. What the gate
    // cannot honestly admit rides in the report's out-of-diff section.
    let (sec_admitted, out_of_diff_findings) =
        integrate_sec_findings(runtime.workspace(), diff, sec_findings);
    gated.extend(sec_admitted);
    let findings = dedup(gated);

    let report = ReviewReport {
        findings,
        gate_rejected,
        unstructured,
        failed_specialists: failed,
        diff_bytes,
        diff_truncated,
        files_changed,
        outside_voice: outside_configured,
        retried,
        out_of_diff_findings,
    };
    let markdown = report.to_markdown();
    ReviewOutcome { report, markdown, total_usage }
}
