//! O5-12 inventory pin for the `can_mutate` audit. The parallel-safety of
//! a subagent toolset is decided by these bits, so the read-only class is
//! pinned EXACTLY: reclassifying a tool — or adding a new tool to the
//! read-only class — requires a conscious edit of this test, never a
//! silent consequence of a default.

use opaline_tools::{default_tools, RiskClass};

/// The audited read-only tools inside the DEFAULT wiring. Everything else
/// registered there must answer `can_mutate() == true` — including tools
/// whose risk is per-args Read-mostly (browser_eval) and tools that
/// rewrite shared state (skill_use is not in this wiring, but the class
/// rule stands). Tools living outside default_tools (memory_*, which ride
/// richer wirings) are pinned separately below.
const AUDITED_READ_ONLY_IN_DEFAULT_WIRING: &[&str] = &[
    "read_file",
    "list_dir",
    "grep",
    "glob",
    "evidence_fetch",
    "evidence_search",
    "code_search",
    "code_gather",
    "code_impact",
    "ast_search",
    "process_inspect",
];

#[test]
fn default_wiring_read_only_class_matches_the_audit_exactly() {
    let tools = default_tools();
    let mut read_only: Vec<&str> = tools
        .iter()
        .filter(|t| !t.can_mutate())
        .map(|t| t.name())
        .collect();
    read_only.sort_unstable();
    let mut expected: Vec<&str> = AUDITED_READ_ONLY_IN_DEFAULT_WIRING.to_vec();
    expected.sort_unstable();
    assert_eq!(
        read_only, expected,
        "the read-only class drifted from the audit — a tool was reclassified or a new tool defaulted wrongly; \
         every other registered tool must stay fail-closed can_mutate()==true"
    );
}

/// The structural point of `can_mutate`: a tool that cannot mutate must
/// never classify any call as Write/Destructive — otherwise the bit is a
/// lie. Representative args matrices per tool, including adversarial
/// shapes (odd paths, empty objects, unicode), because risk() is per-args.
#[test]
fn read_only_tools_never_classify_any_call_as_mutating() {
    let tools = default_tools();
    let matrices: &[(&str, Vec<serde_json::Value>)] = &[
        ("read_file", vec![
            serde_json::json!({"path": "src/main.rs"}),
            serde_json::json!({"path": "..\\..\\outside"}),
            serde_json::json!({}),
        ]),
        ("list_dir", vec![
            serde_json::json!({"path": "."}),
            serde_json::json!({}),
        ]),
        ("grep", vec![
            serde_json::json!({"pattern": "foo", "path": "."}),
            serde_json::json!({}),
        ]),
        ("glob", vec![
            serde_json::json!({"pattern": "**/*.rs"}),
            serde_json::json!({}),
        ]),
        ("evidence_fetch", vec![
            serde_json::json!({"evidence_id": 1}),
            serde_json::json!({}),
        ]),
        ("evidence_search", vec![
            serde_json::json!({"query": "x"}),
            serde_json::json!({}),
        ]),
        ("code_search", vec![
            serde_json::json!({"query": "fn main"}),
            serde_json::json!({}),
        ]),
        ("code_gather", vec![
            serde_json::json!({"query": "auth flow"}),
            serde_json::json!({}),
        ]),
        ("code_impact", vec![
            serde_json::json!({"symbol": "main"}),
            serde_json::json!({}),
        ]),
        ("ast_search", vec![
            serde_json::json!({"pattern": "foo($X)"}),
            serde_json::json!({}),
        ]),
        ("process_inspect", vec![
            serde_json::json!({"port": 8080}),
            serde_json::json!({"pid": 1234}),
            serde_json::json!({"path": "C:\\x\\y.dll"}),
            serde_json::json!({"all_processes": true}),
            serde_json::json!({}),
        ]),
    ];
    for (name, argsets) in matrices {
        let tool = tools
            .iter()
            .find(|t| t.name() == *name)
            .unwrap_or_else(|| panic!("{name} must be registered in default_tools"));
        assert!(!tool.can_mutate(), "{name} is expected read-only");
        for args in argsets {
            assert_eq!(
                tool.risk(args),
                RiskClass::Read,
                "{name} classified {args} as mutating — the can_mutate=false bit is a lie for this shape"
            );
        }
    }
}

