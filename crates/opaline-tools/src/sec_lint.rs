//! O5-06 — the native tree-sitter lint layer: pure Rust, MIT grammar
//! crates, no processes and no network at all. Every query and rule here
//! is ORIGINAL work — the spec is categorical that semgrep-rules (custom
//! non-commercial license) must never be embedded, mirrored, copied or
//! translated, so these patterns are written from the vulnerability
//! shapes themselves, not from anyone's rule files.
//!
//! Honesty contract: every finding carries `confidence: local-heuristic`
//! in its detail. This layer sees one function at a time, cannot follow
//! values across calls, and does not know which variables are hostile —
//! a finding is a hint worth a human's glance, never a proven
//! vulnerability, and the wording must never pretend otherwise.
//!
//! Comments are structurally immune: tree-sitter parses them as comment
//! nodes, so text inside a comment can never become a call_expression —
//! the pin at the bottom proves a hostile-looking comment yields nothing.

use std::collections::HashSet;

use crate::sec_static::SecSeverity;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintFinding {
    pub rule_id: String,
    pub severity: SecSeverity,
    /// 1-based line in the scanned file
    pub line: u32,
    pub column: Option<u32>,
    pub title: String,
    pub detail: String,
}

impl LintFinding {
    fn new(rule: &str, severity: SecSeverity, node: tree_sitter::Node, title: &str, why: &str) -> Self {
        LintFinding {
            rule_id: rule.to_string(),
            severity,
            line: node.start_position().row as u32 + 1,
            column: Some(node.start_position().column as u32 + 1),
            title: title.to_string(),
            detail: format!("{why} [confidence: local-heuristic — intra-function only, no cross-call analysis]"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Python,
}

fn lang_for_path(rel_path: &str) -> Option<Lang> {
    if rel_path.ends_with(".rs") {
        Some(Lang::Rust)
    } else if rel_path.ends_with(".py") {
        Some(Lang::Python)
    } else {
        None
    }
}

/// Lint one source file. `rel_path` decides the grammar by extension;
/// anything else returns empty — the layer honestly covers Rust and
/// Python only.
pub fn lint_source(rel_path: &str, source: &str) -> Vec<LintFinding> {
    let Some(lang) = lang_for_path(rel_path) else {
        return Vec::new();
    };
    let mut parser = tree_sitter::Parser::new();
    let language = match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
    };
    if parser.set_language(&language).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let root = tree.root_node();
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    match lang {
        Lang::Rust => lint_rust(root, bytes, &mut out),
        Lang::Python => lint_python(root, bytes, &mut out),
    }
    out
}

fn text<'a>(node: tree_sitter::Node, bytes: &'a [u8]) -> &'a str {
    node.utf8_text(bytes).unwrap_or("")
}

fn walk<'a>(node: tree_sitter::Node<'a>, out: &mut Vec<tree_sitter::Node<'a>>) {
    out.push(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, out);
    }
}

fn is_literal_kind(kind: &str, lang: Lang) -> bool {
    match lang {
        Lang::Rust => matches!(kind, "string_literal" | "raw_string_literal"),
        Lang::Python => matches!(kind, "string" | "concatenated_string"),
    }
}

// ---------------------------------------------------------------- rust

const RUST_NETWORK_MARKERS: &[&str] = &["reqwest", "TcpStream", "TcpListener", "UdpSocket", "hyper", "ureq", "std::net", "tokio::net"];

fn lint_rust(root: tree_sitter::Node, bytes: &[u8], out: &mut Vec<LintFinding>) {
    let mut nodes = Vec::new();
    walk(root, &mut nodes);

    // --- structural: Command::new / .arg with non-literal argv pieces
    for node in &nodes {
        if node.kind() != "call_expression" {
            continue;
        }
        let Some(func) = node.child_by_field_name("function") else { continue };
        let Some(args) = node.child_by_field_name("arguments") else { continue };
        let func_text = text(func, bytes);
        let first_arg = first_named_child(args);
        if func_text.ends_with("Command::new") {
            if let Some(arg) = first_arg {
                if !is_literal_kind(arg.kind(), Lang::Rust) {
                    out.push(LintFinding::new(
                        "opaline-rust-command-nonliteral-program",
                        SecSeverity::Minor,
                        *node,
                        "Command::new with a non-literal program path",
                        "the program executed is computed at runtime — if any part of it is influenced by input, this is command injection",
                    ));
                }
            }
        }
        // .arg(...) on a builder — method call with field name `arg`
        if func.kind() == "field_expression" {
            if let Some(field) = func.child_by_field_name("field") {
                if text(field, bytes) == "arg" {
                    if let Some(a) = first_arg {
                        if !is_literal_kind(a.kind(), Lang::Rust) {
                            out.push(LintFinding::new(
                                "opaline-rust-command-arg-nonliteral",
                                SecSeverity::Minor,
                                *node,
                                "Command .arg() with a computed value",
                                "an argv piece is computed at runtime — verify it cannot be shaped by untrusted input",
                            ));
                        }
                    }
                }
            }
        }
    }

    // --- per-function: env::var near network use + taint-lite
    for node in &nodes {
        if node.kind() != "function_item" {
            continue;
        }
        let mut fn_nodes = Vec::new();
        walk(*node, &mut fn_nodes);
        let mut has_env = false;
        let mut has_net = false;
        for n in &fn_nodes {
            if n.kind() == "call_expression" {
                if let Some(f) = n.child_by_field_name("function") {
                    let ft = text(f, bytes);
                    if ft.ends_with("env::var") || ft.ends_with("env::var_os") {
                        has_env = true;
                    }
                    if RUST_NETWORK_MARKERS.iter().any(|m| ft.contains(m)) {
                        has_net = true;
                    }
                }
            }
        }
        if has_env && has_net {
            out.push(LintFinding::new(
                "opaline-rust-env-near-network",
                SecSeverity::Minor,
                *node,
                "environment read and network use in one function",
                "a function reading environment variables while performing network calls may leak variable contents — verify no secret reaches a request",
            ));
        }
        rust_taint_lite(*node, bytes, out);
    }
}

/// Taint-lite, Rust flavour. Sources: `env::var`/`env::var_os` reads and
/// function parameters (a heuristic linter cannot know which inputs are
/// hostile, so parameters are treated as potentially hostile — that is
/// the documented conservative choice). Propagation: `let x = <expr>`
/// and `x = <expr>` carry the taint of any identifier inside the
/// expression. Sinks: `Command::new(...)` / `.arg(...)`. Single pass in
/// document order, no fixpoint — the honest limitation is in every
/// finding's detail string.
fn rust_taint_lite(func: tree_sitter::Node, bytes: &[u8], out: &mut Vec<LintFinding>) {
    let mut tainted: HashSet<String> = HashSet::new();
    // parameters are conservative sources
    if let Some(params) = func.child_by_field_name("parameters") {
        let mut cursor = params.walk();
        for p in params.children(&mut cursor) {
            if p.kind() == "parameter" {
                if let Some(pat) = p.child_by_field_name("pattern") {
                    tainted.insert(text(pat, bytes).to_string());
                }
            }
        }
    }
    let mut nodes = Vec::new();
    if let Some(body) = func.child_by_field_name("body") {
        walk(body, &mut nodes);
    }
    for node in &nodes {
        match node.kind() {
            "let_declaration" => {
                let name = node.child_by_field_name("pattern").map(|p| text(p, bytes).to_string());
                if let (Some(name), Some(value)) = (name, node.child_by_field_name("value")) {
                    if expr_has_env_read(value, bytes) || expr_uses_tainted(value, bytes, &tainted) {
                        tainted.insert(name);
                    }
                }
            }
            "assignment_expression" => {
                if let (Some(left), Some(right)) = (node.child_by_field_name("left"), node.child_by_field_name("right")) {
                    if left.kind() == "identifier" && expr_uses_tainted(right, bytes, &tainted) {
                        tainted.insert(text(left, bytes).to_string());
                    }
                }
            }
            "call_expression" => {
                let Some(f) = node.child_by_field_name("function") else { continue };
                let ft = text(f, bytes);
                let is_sink = ft.ends_with("Command::new")
                    || (f.kind() == "field_expression" && f.child_by_field_name("field").map(|x| text(x, bytes)) == Some("arg"));
                if !is_sink {
                    continue;
                }
                if let Some(args) = node.child_by_field_name("arguments") {
                    if expr_uses_tainted(args, bytes, &tainted) {
                        out.push(LintFinding::new(
                            "opaline-rust-taint-env-to-command",
                            SecSeverity::Major,
                            *node,
                            "tainted value reaches process spawn",
                            "a value derived from environment or function input flows into a Command argument within one function",
                        ));
                    }
                }
            }
            _ => {}
        }
    }
}

fn expr_has_env_read(node: tree_sitter::Node, bytes: &[u8]) -> bool {
    let mut nodes = Vec::new();
    walk(node, &mut nodes);
    nodes.iter().any(|n| {
        n.kind() == "call_expression"
            && n.child_by_field_name("function")
                .map(|f| {
                    let ft = text(f, bytes);
                    ft.ends_with("env::var") || ft.ends_with("env::var_os")
                })
                .unwrap_or(false)
    })
}

fn expr_uses_tainted(node: tree_sitter::Node, bytes: &[u8], tainted: &HashSet<String>) -> bool {
    if tainted.is_empty() {
        return false;
    }
    let mut nodes = Vec::new();
    walk(node, &mut nodes);
    nodes.iter().any(|n| n.kind() == "identifier" && tainted.contains(text(*n, bytes)))
}

fn first_named_child(node: tree_sitter::Node) -> Option<tree_sitter::Node> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).next()
}

// ---------------------------------------------------------------- python

fn lint_python(root: tree_sitter::Node, bytes: &[u8], out: &mut Vec<LintFinding>) {
    let mut nodes = Vec::new();
    walk(root, &mut nodes);

    for node in &nodes {
        match node.kind() {
            "call" => {
                let Some(func) = node.child_by_field_name("function") else { continue };
                let func_text = dotted_text(func, bytes);
                let Some(args) = node.child_by_field_name("arguments") else { continue };

                // subprocess.run/Popen/call/check_output/check_call with shell=True
                let is_subprocess = matches!(
                    func_text.as_str(),
                    "subprocess.run" | "subprocess.Popen" | "subprocess.call" | "subprocess.check_output" | "subprocess.check_call"
                ) || matches!(func_text.as_str(), "run" | "Popen" | "call" | "check_output" | "check_call");
                if is_subprocess {
                    let mut cursor = args.walk();
                    let shell_true = args.named_children(&mut cursor).any(|a| {
                        a.kind() == "keyword_argument"
                            && a.child_by_field_name("name").map(|n| text(n, bytes)) == Some("shell")
                            && a.child_by_field_name("value").map(|v| text(v, bytes) == "True").unwrap_or(false)
                    });
                    if shell_true {
                        out.push(LintFinding::new(
                            "opaline-py-subprocess-shell-true",
                            SecSeverity::Major,
                            *node,
                            "subprocess invocation with shell=True",
                            "shell=True passes the command through the platform shell — any input-shaped part is shell injection",
                        ));
                    }
                }

                // os.system / eval / exec with non-literal argument
                let dangerous = matches!(func_text.as_str(), "os.system" | "system" | "eval" | "exec");
                if dangerous {
                    if let Some(first) = first_named_child(args) {
                        if !is_literal_kind(first.kind(), Lang::Python) {
                            let rule = if func_text.contains("system") {
                                "opaline-py-os-system-nonliteral"
                            } else {
                                "opaline-py-eval-exec-nonliteral"
                            };
                            out.push(LintFinding::new(
                                rule,
                                SecSeverity::Major,
                                *node,
                                &format!("{func_text}() with a computed argument"),
                                "the argument is computed at runtime — if input-influenced, this is code execution",
                            ));
                        }
                    }
                }
            }
            "binary_operator" => {
                // string concatenation shaping SQL: literal starting with a
                // SQL verb glued with `+` to anything
                let op = node.child_by_field_name("operator").map(|o| text(o, bytes));
                if op != Some("+") {
                    continue;
                }
                for side in ["left", "right"] {
                    if let Some(operand) = node.child_by_field_name(side) {
                        if operand.kind() == "string" {
                            let content = text(operand, bytes).trim_start_matches(['"', '\'', 'r', 'u', 'b']).trim_start().to_uppercase();
                            if ["SELECT", "INSERT", "UPDATE", "DELETE", "DROP", "CREATE", "ALTER"]
                                .iter()
                                .any(|kw| content.starts_with(kw))
                            {
                                out.push(LintFinding::new(
                                    "opaline-py-sql-string-concat",
                                    SecSeverity::Major,
                                    *node,
                                    "SQL text built by string concatenation",
                                    "SQL assembled with `+` instead of bound parameters is the classic injection shape — verify no value part is input-influenced",
                                ));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // --- per-function python taint-lite
    for node in &nodes {
        if node.kind() == "function_definition" {
            python_taint_lite(*node, bytes, out);
        }
    }
}

/// Dotted access path text: `os.system` for attribute chains, plain
/// `eval` for bare identifiers.
fn dotted_text(node: tree_sitter::Node, bytes: &[u8]) -> String {
    if node.kind() == "attribute" {
        let obj = node.child_by_field_name("object").map(|o| dotted_text(o, bytes)).unwrap_or_default();
        let attr = node.child_by_field_name("attribute").map(|a| text(a, bytes)).unwrap_or("");
        if obj.is_empty() {
            attr.to_string()
        } else {
            format!("{obj}.{attr}")
        }
    } else {
        text(node, bytes).to_string()
    }
}

fn python_taint_lite(func: tree_sitter::Node, bytes: &[u8], out: &mut Vec<LintFinding>) {
    let mut tainted: HashSet<String> = HashSet::new();
    if let Some(params) = func.child_by_field_name("parameters") {
        let mut cursor = params.walk();
        for p in params.named_children(&mut cursor) {
            let name = match p.kind() {
                "identifier" => Some(text(p, bytes).to_string()),
                "default_parameter" | "typed_parameter" => first_named_child(p).map(|n| text(n, bytes).to_string()),
                _ => None,
            };
            if let Some(n) = name {
                tainted.insert(n);
            }
        }
    }
    let mut nodes = Vec::new();
    if let Some(body) = func.child_by_field_name("body") {
        walk(body, &mut nodes);
    }
    for node in &nodes {
        match node.kind() {
            "assignment" => {
                if let (Some(left), Some(right)) = (node.child_by_field_name("left"), node.child_by_field_name("right")) {
                    if left.kind() == "identifier" && (py_expr_is_source(right, bytes) || py_expr_uses_tainted(right, bytes, &tainted)) {
                        tainted.insert(text(left, bytes).to_string());
                    }
                }
            }
            "call" => {
                let Some(f) = node.child_by_field_name("function") else { continue };
                let ft = dotted_text(f, bytes);
                let is_sink = matches!(ft.as_str(), "os.system" | "system" | "eval" | "exec")
                    || matches!(ft.as_str(), "subprocess.run" | "subprocess.Popen" | "subprocess.call" | "subprocess.check_output" | "subprocess.check_call");
                if !is_sink {
                    continue;
                }
                if let Some(args) = node.child_by_field_name("arguments") {
                    if py_expr_uses_tainted(args, bytes, &tainted) {
                        out.push(LintFinding::new(
                            "opaline-py-taint-input-to-exec",
                            SecSeverity::Major,
                            *node,
                            "tainted value reaches code/process execution",
                            "a value derived from os.environ/input/sys.argv or function input flows into an execution sink within one function",
                        ));
                    }
                }
            }
            _ => {}
        }
    }
}

fn py_expr_is_source(node: tree_sitter::Node, bytes: &[u8]) -> bool {
    let mut nodes = Vec::new();
    walk(node, &mut nodes);
    nodes.iter().any(|n| {
        let t = text(*n, bytes);
        if n.kind() == "call" {
            if let Some(f) = n.child_by_field_name("function") {
                let ft = dotted_text(f, bytes);
                if ft == "input" || ft == "os.getenv" || ft == "os.environ.get" {
                    return true;
                }
            }
        }
        // os.environ[...] subscripts and sys.argv indexing
        (n.kind() == "subscript" && (t.starts_with("os.environ") || t.starts_with("sys.argv"))) || t == "sys.argv"
    })
}

fn py_expr_uses_tainted(node: tree_sitter::Node, bytes: &[u8], tainted: &HashSet<String>) -> bool {
    if tainted.is_empty() {
        return false;
    }
    let mut nodes = Vec::new();
    walk(node, &mut nodes);
    nodes.iter().any(|n| n.kind() == "identifier" && tainted.contains(text(*n, bytes)))
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(findings: &[LintFinding]) -> Vec<&str> {
        findings.iter().map(|f| f.rule_id.as_str()).collect()
    }

    #[test]
    fn rust_command_nonliteral_program_flagged() {
        let src = r#"
fn run(user_bin: String) {
    let _c = std::process::Command::new(user_bin).spawn();
}
"#;
        let f = lint_source("src/x.rs", src);
        assert!(rules(&f).contains(&"opaline-rust-command-nonliteral-program"), "{f:?}");
    }

    #[test]
    fn rust_command_literal_program_clean() {
        let src = r#"
fn run() {
    let _c = std::process::Command::new("git").arg("status").spawn();
}
"#;
        let f = lint_source("src/x.rs", src);
        assert!(f.is_empty(), "{f:?}");
    }

    #[test]
    fn rust_env_near_network_flagged() {
        let src = r#"
fn fetch() {
    let key = std::env::var("API_KEY").unwrap();
    let _resp = reqwest::blocking::get("https://x.test").unwrap();
    println!("{key}");
}
"#;
        let f = lint_source("src/net.rs", src);
        assert!(rules(&f).contains(&"opaline-rust-env-near-network"), "{f:?}");
    }

    #[test]
    fn rust_taint_env_to_command_flagged() {
        let src = r#"
fn run() {
    let target = std::env::var("TARGET").unwrap();
    let host = target.clone();
    let _c = std::process::Command::new(host).spawn();
}
"#;
        let f = lint_source("src/t.rs", src);
        assert!(rules(&f).contains(&"opaline-rust-taint-env-to-command"), "{f:?}");
    }

    #[test]
    fn rust_no_taint_when_value_literal() {
        let src = r#"
fn run() {
    let host = "example.com".to_string();
    let _c = std::process::Command::new("ping").arg(host).spawn();
}
"#;
        let f = lint_source("src/t.rs", src);
        assert!(!rules(&f).contains(&"opaline-py-taint-input-to-exec"));
        assert!(!rules(&f).contains(&"opaline-rust-taint-env-to-command"), "{f:?}");
    }

    #[test]
    fn python_shell_true_flagged() {
        let src = "import subprocess\nsubprocess.run(user_cmd, shell=True)\n";
        let f = lint_source("x.py", src);
        assert!(rules(&f).contains(&"opaline-py-subprocess-shell-true"), "{f:?}");
        let finding = f.iter().find(|x| x.rule_id == "opaline-py-subprocess-shell-true").unwrap();
        assert_eq!(finding.severity, SecSeverity::Major);
        assert_eq!(finding.line, 2);
    }

    #[test]
    fn python_eval_nonliteral_flagged_literal_clean() {
        let bad = "eval(expr)\n";
        let f = lint_source("x.py", bad);
        assert!(rules(&f).contains(&"opaline-py-eval-exec-nonliteral"), "{f:?}");
        let ok = "eval('1 + 1')\n";
        let f2 = lint_source("x.py", ok);
        assert!(f2.is_empty(), "{f2:?}");
    }

    #[test]
    fn python_sql_concat_flagged() {
        let src = "q = \"SELECT * FROM users WHERE id = \" + user_id\n";
        let f = lint_source("x.py", src);
        assert!(rules(&f).contains(&"opaline-py-sql-string-concat"), "{f:?}");
    }

    #[test]
    fn python_taint_environ_to_system() {
        let src = "import os\ndef go():\n    target = os.environ['HOST']\n    os.system('ping ' + target)\n";
        let f = lint_source("x.py", src);
        assert!(rules(&f).contains(&"opaline-py-taint-input-to-exec"), "{f:?}");
    }

    #[test]
    fn python_taint_parameter_to_subprocess() {
        let src = "import subprocess\ndef run(cmd):\n    subprocess.run(cmd, shell=True)\n";
        let f = lint_source("x.py", src);
        assert!(rules(&f).contains(&"opaline-py-taint-input-to-exec"), "{f:?}");
    }

    #[test]
    fn comments_never_produce_findings() {
        // the structural immunity pin: tree-sitter parses comments as
        // comment nodes — hostile-looking text inside one is invisible
        // to every rule by construction, not by filtering
        let py = "# os.system(user_input)\n# eval(x)\n# subprocess.run(c, shell=True)\nx = 1\n";
        assert!(lint_source("x.py", py).is_empty(), "{:?}", lint_source("x.py", py));
        let rs = "// std::process::Command::new(user_bin).spawn();\n// env::var(\"K\")\nfn f() {}\n";
        assert!(lint_source("x.rs", rs).is_empty(), "{:?}", lint_source("x.rs", rs));
    }

    #[test]
    fn every_finding_carries_local_heuristic_confidence() {
        let src = "import subprocess\ndef run(cmd):\n    subprocess.run(cmd, shell=True)\n";
        let f = lint_source("x.py", src);
        assert!(!f.is_empty());
        for finding in &f {
            assert!(finding.detail.contains("confidence: local-heuristic"), "{} missing honesty marker", finding.rule_id);
        }
    }

    #[test]
    fn non_target_languages_yield_nothing() {
        assert!(lint_source("x.js", "eval(x)").is_empty());
        assert!(lint_source("README.md", "os.system(x)").is_empty());
    }
}
