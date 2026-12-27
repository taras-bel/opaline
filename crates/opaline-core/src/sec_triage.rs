//! Security triage deterministic core (O5-09): the pieces that must
//! never depend on a model's honest word — the finding status state
//! machine, the majority-vote tally, the severity ceiling derived from
//! the structured questionnaire, the candidate prefilter grouping, and
//! the coverage repair that stops a model from silently losing findings.
//! Model-driven pieces (verification, dedup judgment) plug into these
//! machines; the machines are pure and table-tested.

use serde::{Deserialize, Serialize};

/// Finding lifecycle states, in the order the pipeline visits them.
/// Serialized snake_case into SQLite and reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    Candidate,
    StaticTriaging,
    StaticConfirmed,
    LikelyFp,
    RejectedThreatModel,
    Inconclusive,
    DynamicUnproven,
    ConfirmedExploitable,
    Patching,
    PatchLadderRunning,
    RetestPassed,
    /// Rungs 1/3/4 passed but no dynamic PoC retest ever ran — useful
    /// proof, explicitly weaker than full retest_passed.
    RetestPassedStaticOnly,
}

impl FindingStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::StaticTriaging => "static_triaging",
            Self::StaticConfirmed => "static_confirmed",
            Self::LikelyFp => "likely_fp",
            Self::RejectedThreatModel => "rejected_threat_model",
            Self::Inconclusive => "inconclusive",
            Self::DynamicUnproven => "dynamic_unproven",
            Self::ConfirmedExploitable => "confirmed_exploitable",
            Self::Patching => "patching",
            Self::PatchLadderRunning => "patch_ladder_running",
            Self::RetestPassed => "retest_passed",
            Self::RetestPassedStaticOnly => "retest_passed_static_only",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "candidate" => Self::Candidate,
            "static_triaging" => Self::StaticTriaging,
            "static_confirmed" => Self::StaticConfirmed,
            "likely_fp" => Self::LikelyFp,
            "rejected_threat_model" => Self::RejectedThreatModel,
            "inconclusive" => Self::Inconclusive,
            "dynamic_unproven" => Self::DynamicUnproven,
            "confirmed_exploitable" => Self::ConfirmedExploitable,
            "patching" => Self::Patching,
            "patch_ladder_running" => Self::PatchLadderRunning,
            "retest_passed" => Self::RetestPassed,
            "retest_passed_static_only" => Self::RetestPassedStaticOnly,
            _ => return None,
        })
    }

    pub fn all() -> &'static [Self] {
        &[
            Self::Candidate,
            Self::StaticTriaging,
            Self::StaticConfirmed,
            Self::LikelyFp,
            Self::RejectedThreatModel,
            Self::Inconclusive,
            Self::DynamicUnproven,
            Self::ConfirmedExploitable,
            Self::Patching,
            Self::PatchLadderRunning,
            Self::RetestPassed,
            Self::RetestPassedStaticOnly,
        ]
    }
}

/// The legal transitions, exactly as the spec fixes them:
/// candidate → static_triaging → static outcome; static_confirmed may go
/// dynamic; confirmed states may enter the patch ladder; a failed ladder
/// run returns to the pre-patch confirmed state (the report keeps why).
/// Everything else is forbidden — most importantly the shortcuts:
/// candidate can never jump to retest_passed, rejected states never
/// resurrect without a fresh triage pass.
pub fn can_transition(from: FindingStatus, to: FindingStatus) -> bool {
    use FindingStatus::*;
    let legal: &[(FindingStatus, FindingStatus)] = &[
        (Candidate, StaticTriaging),
        (StaticTriaging, StaticConfirmed),
        (StaticTriaging, LikelyFp),
        (StaticTriaging, RejectedThreatModel),
        (StaticTriaging, Inconclusive),
        // dynamic detonation is an explicit request, never automatic
        (StaticConfirmed, DynamicUnproven),
        (DynamicUnproven, ConfirmedExploitable),
        // a failed dynamic attempt leaves the static verdict standing —
        // no transition back, the state IS the record
        // patch ladder entry from either confirmed state
        (StaticConfirmed, Patching),
        (ConfirmedExploitable, Patching),
        (Patching, PatchLadderRunning),
        (PatchLadderRunning, RetestPassed),
        (PatchLadderRunning, RetestPassedStaticOnly),
        // ladder failure returns to the confirmed state it came from —
        // the failure report rides the ledger, the status honestly says
        // "still vulnerable, patch attempt failed"
        (PatchLadderRunning, StaticConfirmed),
        (PatchLadderRunning, ConfirmedExploitable),
    ];
    legal.iter().any(|&(f, t)| f == from && t == to)
}

/// One verifier's structured verdict. Broken verifier JSON never counts
/// as exploitable — it degrades to Uncertain with the parse-error flag,
/// so a malfunctioning verifier can't launder a finding through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Exploitable,
    FalsePositive,
    Uncertain,
}

/// The majority outcome. A threat-model conflict overrides into its own
/// honest status — never blended into likely_fp, because "the bug exists
/// but the input is trusted" is a different statement than "no bug".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TallyOutcome {
    Exploitable,
    LikelyFp,
    Inconclusive,
    RejectedThreatModel,
}

/// The majority rule, exactly as the spec fixes it — denominator is ALL
/// requested votes, not just valid ones (a no-show or parse failure
/// dilutes, never vanishes):
/// - `exploitable` iff votes_exploitable > votes_total / 2
/// - `likely_fp` iff votes_exploitable == 0 AND
///   votes_false_positive >= votes_total - votes_exploitable
///   (i.e. every requested vote came back false-positive)
/// - otherwise `inconclusive`
pub fn tally_verdicts(
    verdicts: &[Verdict],
    votes_total: usize,
    threat_model_conflict: bool,
) -> TallyOutcome {
    if threat_model_conflict {
        return TallyOutcome::RejectedThreatModel;
    }
    let exploitable = verdicts.iter().filter(|v| **v == Verdict::Exploitable).count();
    let false_positive = verdicts.iter().filter(|v| **v == Verdict::FalsePositive).count();
    if exploitable * 2 > votes_total {
        return TallyOutcome::Exploitable;
    }
    if exploitable == 0 && false_positive >= votes_total {
        return TallyOutcome::LikelyFp;
    }
    TallyOutcome::Inconclusive
}

/// The severity questionnaire — six structured answers the model must
/// supply as FACTS before any severity label is discussed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthLevel {
    Unauthenticated,
    Authenticated,
    Admin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpactKind {
    Read,
    Write,
    Rce,
    Availability,
    Sql,
    Xss,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlastRadius {
    OneUser,
    Tenant,
    Platform,
    LocalOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeverityInputs {
    pub reachable_from_external: bool,
    pub attacker_controlled: bool,
    pub preconditions: u32,
    pub auth: AuthLevel,
    pub impact_kind: ImpactKind,
    pub blast_radius: BlastRadius,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info = 0,
    Low = 1,
    Medium = 2,
    High = 3,
    Critical = 4,
}

impl Severity {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "info" => Some(Severity::Info),
            "low" => Some(Severity::Low),
            "medium" => Some(Severity::Medium),
            "high" => Some(Severity::High),
            "critical" => Some(Severity::Critical),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

/// The deterministic severity ceiling, exactly as the spec fixes it —
/// the model proposes a severity but the ceiling is computed from the
/// structural answers, so an admin-config SQLi can never inflate into
/// Critical:
/// - unauthenticated remote path with 0 preconditions: ceiling Critical
///   only for rce or platform-wide blast, else High
/// - 1-2 preconditions or merely authenticated: ceiling Medium
///   (rce keeps High — the chain is real)
/// - local_only or 3+ preconditions: ceiling Low, Medium at most for
///   write/rce-class impact
/// - admin-auth inputs are trusted by deployment: ceiling Low, Medium
///   only for rce
pub fn severity_ceiling(inputs: &SeverityInputs) -> Severity {
    // Trusted-local or heavily preconditioned paths cap lowest.
    if inputs.blast_radius == BlastRadius::LocalOnly || inputs.preconditions >= 3 {
        return match inputs.impact_kind {
            ImpactKind::Rce | ImpactKind::Write => Severity::Medium,
            _ => Severity::Low,
        };
    }
    match inputs.auth {
        AuthLevel::Admin => {
            // admin-config inputs are trusted by deployment — the spec's
            // canonical example: admin SQLi is never Critical
            match inputs.impact_kind {
                ImpactKind::Rce => Severity::Medium,
                _ => Severity::Low,
            }
        }
        AuthLevel::Authenticated => match inputs.impact_kind {
            ImpactKind::Rce => Severity::High,
            _ => Severity::Medium,
        },
        AuthLevel::Unauthenticated => {
            if inputs.preconditions == 0 && inputs.reachable_from_external && inputs.attacker_controlled {
                match (inputs.impact_kind, inputs.blast_radius) {
                    (ImpactKind::Rce, _) => Severity::Critical,
                    (_, BlastRadius::Platform) => Severity::Critical,
                    _ => Severity::High,
                }
            } else {
                match inputs.impact_kind {
                    ImpactKind::Rce => Severity::High,
                    _ => Severity::Medium,
                }
            }
        }
    }
}

/// Clamp a model-proposed severity to the deterministic ceiling — the
/// honest composition: the model's judgment inside machine-set bounds.
pub fn clamp_severity(proposed: Severity, inputs: &SeverityInputs) -> Severity {
    let ceiling = severity_ceiling(inputs);
    if proposed > ceiling {
        ceiling
    } else {
        proposed
    }
}

// ---------- deterministic prefilter + coverage repair ----------

/// One scanner finding at the prefilter input — the shape sec_scan
/// emits, minus anything secret-bearing (redaction happens upstream).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindingInput {
    pub path: String,
    pub line: u32,
    pub rule_id: String,
    pub scanner: String,
    pub title_redacted: String,
}

/// A candidate group after the deterministic merge — nothing is dropped,
/// merged provenance rides `merged_from`.
#[derive(Debug, Clone)]
pub struct CandidateGroup {
    pub representative: FindingInput,
    pub merged_from: Vec<(String, String, u32)>, // (scanner, rule_id, line)
}

/// The deterministic prefilter: same normalized path + same rule_id +
/// lines within ±window merge into one candidate group. Pure merging,
/// no deletion — every input's provenance survives in merged_from.
pub fn group_candidates(findings: Vec<FindingInput>, line_window: u32) -> Vec<CandidateGroup> {
    let mut groups: Vec<CandidateGroup> = Vec::new();
    for f in findings {
        let norm_path = f.path.replace('\\', "/");
        let mut hit = None;
        for (i, g) in groups.iter().enumerate() {
            let gpath = g.representative.path.replace('\\', "/");
            if gpath == norm_path
                && g.representative.rule_id == f.rule_id
                && g.representative.line.abs_diff(f.line) <= line_window
            {
                hit = Some(i);
                break;
            }
        }
        match hit {
            Some(i) => {
                groups[i].merged_from.push((f.scanner.clone(), f.rule_id.clone(), f.line));
            }
            None => {
                groups.push(CandidateGroup {
                    merged_from: vec![(f.scanner.clone(), f.rule_id.clone(), f.line)],
                    representative: f,
                });
            }
        }
    }
    groups
}

/// Coverage repair after the model's root-cause clustering: every input
/// index must land in EXACTLY one output cluster. Missing indices are
/// returned as singleton clusters; duplicated indices keep only their
/// first occurrence; out-of-range inventions drop loudly — the report
/// flags `coverage_repaired` either way. The model can regroup but never
/// lose or duplicate a finding silently.
pub fn repair_coverage(
    clusters: &[Vec<usize>],
    total_findings: usize,
) -> (Vec<Vec<usize>>, bool) {
    let mut seen = vec![false; total_findings];
    let mut repaired: Vec<Vec<usize>> = Vec::new();
    let mut was_repaired = false;
    for cluster in clusters {
        let mut kept = Vec::new();
        for &idx in cluster {
            if idx >= total_findings {
                was_repaired = true; // out-of-range indices are invention — dropped loudly
                continue;
            }
            if seen[idx] {
                was_repaired = true; // duplicate — first occurrence wins
                continue;
            }
            seen[idx] = true;
            kept.push(idx);
        }
        if !kept.is_empty() {
            repaired.push(kept);
        }
    }
    for idx in 0..total_findings {
        if !seen[idx] {
            repaired.push(vec![idx]);
            was_repaired = true;
        }
    }
    (repaired, was_repaired)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_matrix_allows_exactly_the_spec_edges() {
        use FindingStatus::*;
        let legal = [
            (Candidate, StaticTriaging),
            (StaticTriaging, StaticConfirmed),
            (StaticTriaging, LikelyFp),
            (StaticTriaging, RejectedThreatModel),
            (StaticTriaging, Inconclusive),
            (StaticConfirmed, DynamicUnproven),
            (DynamicUnproven, ConfirmedExploitable),
            (StaticConfirmed, Patching),
            (ConfirmedExploitable, Patching),
            (Patching, PatchLadderRunning),
            (PatchLadderRunning, RetestPassed),
            (PatchLadderRunning, RetestPassedStaticOnly),
            (PatchLadderRunning, StaticConfirmed),
            (PatchLadderRunning, ConfirmedExploitable),
        ];
        for (f, t) in legal {
            assert!(can_transition(f, t), "{f:?} -> {t:?} must be legal");
        }
        // the full square minus legal edges is forbidden — 100% pair coverage
        let mut forbidden_count = 0;
        for &f in FindingStatus::all() {
            for &t in FindingStatus::all() {
                if !legal.contains(&(f, t)) {
                    assert!(!can_transition(f, t), "{f:?} -> {t:?} must be REFUSED");
                    forbidden_count += 1;
                }
            }
        }
        assert_eq!(forbidden_count, 12 * 12 - 14, "the matrix audit counted every pair");
    }

    #[test]
    fn the_spec_shortcuts_are_impossible() {
        use FindingStatus::*;
        // candidate straight to retest_passed — the cheat the machine exists to prevent
        assert!(!can_transition(Candidate, RetestPassed));
        // rejected-by-trust never resurrects as exploitable without fresh triage
        assert!(!can_transition(RejectedThreatModel, ConfirmedExploitable));
        // likely_fp never enters the patch ladder
        assert!(!can_transition(LikelyFp, Patching));
        // inconclusive never confirms directly
        assert!(!can_transition(Inconclusive, StaticConfirmed));
    }

    #[test]
    fn majority_math_follows_the_spec_formula_exactly() {
        use Verdict::*;
        // 3 votes: 2 exploitable of 3 → exploitable (2*2 > 3)
        assert_eq!(tally_verdicts(&[Exploitable, Exploitable, Uncertain], 3, false), TallyOutcome::Exploitable);
        // 1 of 3 exploitable → inconclusive (1*2 > 3 false)
        assert_eq!(tally_verdicts(&[Exploitable, Uncertain, Uncertain], 3, false), TallyOutcome::Inconclusive);
        // all false_positive, zero exploitable → likely_fp
        assert_eq!(tally_verdicts(&[FalsePositive, FalsePositive, FalsePositive], 3, false), TallyOutcome::LikelyFp);
        // fp majority but also an exploitable → neither rule fires
        assert_eq!(tally_verdicts(&[FalsePositive, FalsePositive, Exploitable], 3, false), TallyOutcome::Inconclusive);
        // parse failures dilute: 1 exploitable of 3 requested with 2 no-shows → inconclusive
        assert_eq!(tally_verdicts(&[Exploitable], 3, false), TallyOutcome::Inconclusive);
        // 5 votes: 3 exploitable → exploitable (3*2 > 5)
        assert_eq!(
            tally_verdicts(&[Exploitable, Exploitable, Exploitable, Uncertain, Uncertain], 5, false),
            TallyOutcome::Exploitable
        );
        // threat-model conflict overrides even a clean exploitable majority
        assert_eq!(tally_verdicts(&[Exploitable, Exploitable, Exploitable], 3, true), TallyOutcome::RejectedThreatModel);
    }

    #[test]
    fn severity_ceiling_stops_admin_config_inflation() {
        // the spec's canonical unit test: admin SQLi never reaches Critical
        let admin_sqli = SeverityInputs {
            reachable_from_external: false,
            attacker_controlled: true,
            preconditions: 2,
            auth: AuthLevel::Admin,
            impact_kind: ImpactKind::Sql,
            blast_radius: BlastRadius::OneUser,
        };
        assert!(
            severity_ceiling(&admin_sqli) <= Severity::Low,
            "admin sqli ceiling: {:?}",
            severity_ceiling(&admin_sqli)
        );
        assert_eq!(clamp_severity(Severity::Critical, &admin_sqli), severity_ceiling(&admin_sqli));

        // unauthenticated remote rce with zero preconditions → Critical ceiling
        let nightmare = SeverityInputs {
            reachable_from_external: true,
            attacker_controlled: true,
            preconditions: 0,
            auth: AuthLevel::Unauthenticated,
            impact_kind: ImpactKind::Rce,
            blast_radius: BlastRadius::Platform,
        };
        assert_eq!(severity_ceiling(&nightmare), Severity::Critical);

        // authenticated with preconditions → Medium unless rce
        let moderate = SeverityInputs {
            reachable_from_external: true,
            attacker_controlled: true,
            preconditions: 1,
            auth: AuthLevel::Authenticated,
            impact_kind: ImpactKind::Read,
            blast_radius: BlastRadius::OneUser,
        };
        assert_eq!(severity_ceiling(&moderate), Severity::Medium);

        // local_only caps low even for scary impact
        let local = SeverityInputs {
            reachable_from_external: false,
            attacker_controlled: true,
            preconditions: 0,
            auth: AuthLevel::Unauthenticated,
            impact_kind: ImpactKind::Write,
            blast_radius: BlastRadius::LocalOnly,
        };
        assert!(severity_ceiling(&local) <= Severity::Medium);
    }

    #[test]
    fn prefilter_merges_same_root_shape_without_losing_provenance() {
        let findings = vec![
            FindingInput { path: "src/a.rs".into(), line: 100, rule_id: "sqli".into(), scanner: "s1".into(), title_redacted: "t".into() },
            FindingInput { path: "src/a.rs".into(), line: 108, rule_id: "sqli".into(), scanner: "s2".into(), title_redacted: "t".into() },
            FindingInput { path: "src/a.rs".into(), line: 120, rule_id: "sqli".into(), scanner: "s1".into(), title_redacted: "t".into() },
            FindingInput { path: "src\\a.rs".into(), line: 101, rule_id: "sqli".into(), scanner: "s3".into(), title_redacted: "t".into() },
            FindingInput { path: "src/b.rs".into(), line: 100, rule_id: "sqli".into(), scanner: "s1".into(), title_redacted: "t".into() },
        ];
        let groups = group_candidates(findings, 10);
        // a.rs:100+108+101 merge (±10, windows normalized); a.rs:120 stands alone; b.rs separate
        assert_eq!(groups.len(), 3, "three distinct candidates: {groups:?}");
        let big = groups.iter().find(|g| g.merged_from.len() == 3).expect("the merged group exists");
        assert!(
            big.merged_from.iter().any(|(s, _, l)| s == "s2" && *l == 108),
            "provenance of every input survives"
        );
        assert!(
            big.merged_from.iter().any(|(s, _, l)| s == "s3" && *l == 101),
            "windows-path input merged by normalized path"
        );
    }

    #[test]
    fn coverage_repair_loses_nothing_and_flags_itself() {
        // clean coverage passes through unflagged
        let (clusters, repaired) = repair_coverage(&[vec![0, 1], vec![2, 3]], 4);
        assert!(!repaired);
        assert_eq!(clusters, vec![vec![0, 1], vec![2, 3]]);

        // a lost index returns as a singleton — the model cannot drop it silently
        let (clusters, repaired) = repair_coverage(&[vec![0, 1]], 4);
        assert!(repaired);
        assert!(clusters.iter().any(|c| *c == vec![2]), "missing 2 returns as singleton: {clusters:?}");
        assert!(clusters.iter().any(|c| *c == vec![3]));

        // duplicates collapse to first occurrence
        let (clusters, repaired) = repair_coverage(&[vec![0, 1], vec![1, 2]], 3);
        assert!(repaired);
        let total: usize = clusters.iter().map(|c| c.len()).sum();
        assert_eq!(total, 3, "every index exactly once: {clusters:?}");

        // out-of-range invention drops loudly
        let (clusters, repaired) = repair_coverage(&[vec![0, 99]], 2);
        assert!(repaired);
        assert!(!clusters.iter().any(|c| c.contains(&99)), "invented indices never survive");
    }
}
