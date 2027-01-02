//! Structural AST search/replace through the external `ast-grep` binary
//! (MIT) — O9-08. Design truths that shape everything below:
//!
//! - argv is built as a list, never a shell string; `-U`/`-i`/`--interactive`
//!   are never passed (they are incompatible with JSON output and would
//!   hang the agent on a prompt nobody can answer).
//! - File selection is OURS: the walker honors .gitignore/.ignore the same
//!   way the rest of the workspace tooling does, and paths passed to the
//!   binary are confined and explicit — `--globs` is never used because it
//!   OVERRIDES ignore rules, which would silently widen the scan into
//!   exactly the trees the user excluded.
//! - Match spans are trusted only after a byte-exact verification: the
//!   text at [start,end) of the file bytes must equal the match's `text`.
//!   A binary whose offsets lie is worse than no binary.

use crate::framework::{Tool, ToolContext, ToolOutput};

fn ok(text: String) -> ToolOutput {
    ToolOutput { content: text, evidence: None, is_error: false, images: Vec::new() }
}
use opaline_providers::ToolSpec;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Languages we accept — validated against ast-grep's own naming so a
/// hallucinated language string never reaches the binary's argv. Anything
/// starting with '-' is rejected separately as defense in depth even
/// though argv-without-shell cannot inject flags through values.
const LANGS: &[&str] = &[
    "rust", "typescript", "tsx", "javascript", "jsx", "python", "go", "java", "c", "cpp", "csharp",
    "kotlin", "swift", "json", "html", "css",
];

/// Resolve the binary: explicit env override first (tests pin this at a
/// real or fixture binary), then PATH under either name, then the managed
/// directory. The probe result is cached per process — spawning
/// `--version` on every call is a tax no one should pay.
pub fn resolve_ast_grep() -> Option<PathBuf> {
    static RESOLVED: OnceLock<Option<PathBuf>> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            if let Ok(explicit) = std::env::var("OPALINE_AST_GREP") {
                let p = PathBuf::from(explicit);
                if probe(&p) {
                    return Some(p);
                }
            }
            for name in ["ast-grep", "sg"] {
                for dir in std::env::split_paths(&std::env::var("PATH").unwrap_or_default()) {
                    let cand = dir.join(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() });
                    if cand.exists() && probe(&cand) {
                        return Some(cand);
                    }
                }
            }
            let binary_name = if cfg!(windows) { "ast-grep.exe" } else { "ast-grep" };
            let mut candidates = Vec::new();
            if let Ok(appdata) = std::env::var("APPDATA") {
                candidates.push(PathBuf::from(appdata).join("opaline").join("bin").join(binary_name));
            }
            // The canonical managed-bin contract (AGENTS.md): %APPDATA%/opaline/bin
            // on Windows, ~/.local/share/opaline/bin elsewhere. The resolver used
            // to look at ~/.opaline/bin on unix — a path nothing writes to, so a
            // managed install was invisible there by construction.
            #[cfg(not(windows))]
            if let Ok(home) = std::env::var("HOME") {
                candidates.push(PathBuf::from(&home).join(".local/share/opaline/bin").join(binary_name));
            }
            for managed in candidates {
                if managed.exists() && probe(&managed) {
                    return Some(managed);
                }
            }
            None
        })
        .clone()
}

fn probe(binary: &Path) -> bool {
    std::process::Command::new(binary)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("ast-grep"))
        .unwrap_or(false)
}

/// One verified match — byte offsets proven against the file's real bytes.
#[derive(Debug)]
pub struct AstMatch {
    pub file: PathBuf,
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub lines: String,
    /// Meta-variable captures by name — `$A` lives here as `A`, multi
    /// `$$$REST` as `REST`. Used by the rewrite-template expansion.
    pub captures: std::collections::HashMap<String, String>,
}

#[derive(serde::Deserialize)]
struct RawMatch {
    text: String,
    range: RawRange,
    file: String,
    #[serde(default)]
    lines: String,
    #[serde(default, rename = "metaVariables")]
    meta_variables: Option<RawMetaVars>,
}

#[derive(serde::Deserialize)]
struct RawMetaVars {
    #[serde(default)]
    single: std::collections::HashMap<String, RawCapture>,
    #[serde(default)]
    multi: std::collections::HashMap<String, RawCapture>,
}

#[derive(serde::Deserialize)]
struct RawCapture {
    text: String,
}

#[derive(serde::Deserialize)]
struct RawRange {
    #[serde(rename = "byteOffset")]
    byte_offset: RawOffsets,
}

#[derive(serde::Deserialize)]
struct RawOffsets {
    start: usize,
    end: usize,
}

fn lang_extensions(lang: &str) -> &'static [&'static str] {
    match lang {
        "rust" => &["rs"],
        "typescript" => &["ts"],
        "tsx" => &["tsx"],
        "javascript" => &["js", "mjs", "cjs"],
        "jsx" => &["jsx"],
        "python" => &["py"],
        "go" => &["go"],
        "java" => &["java"],
        "c" => &["c", "h"],
        "cpp" => &["cpp", "cc", "cxx", "hpp", "hh"],
        "csharp" => &["cs"],
        "kotlin" => &["kt", "kts"],
        "swift" => &["swift"],
        "json" => &["json"],
        "html" => &["html", "htm"],
        "css" => &["css"],
        _ => &[],
    }
}

/// Collect candidate files for the language under the confined roots,
/// honoring the same ignore rules as every other workspace walk.
fn collect_files(roots: &[PathBuf], lang: &str) -> Vec<PathBuf> {
    let exts = lang_extensions(lang);
    let mut out = Vec::new();
    for root in roots {
        if root.is_file() {
            if root.extension().and_then(|e| e.to_str()).is_some_and(|e| exts.contains(&e)) {
                out.push(root.clone());
            }
            continue;
        }
        for entry in ignore::WalkBuilder::new(root).hidden(false).build().flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()).is_some_and(|e| exts.contains(&e)) {
                out.push(path.to_path_buf());
            }
        }
    }
    out
}

/// Run the binary over the file list and parse+verify matches. Files are
/// batched so argv never outgrows the OS limit; verification reads each
/// file once. Matches whose byte offsets disagree with the file content
/// are DROPPED — a lying span is worse than a missing one.
pub fn run_search(
    binary: &Path,
    lang: &str,
    pattern: &str,
    roots: &[PathBuf],
    max_results: usize,
) -> Result<Vec<AstMatch>, String> {
    let files = collect_files(roots, lang);
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut matches = Vec::new();
    for batch in files.chunks(64) {
        if matches.len() >= max_results {
            break;
        }
        let mut cmd = std::process::Command::new(binary);
        cmd.arg("run")
            .arg("--lang")
            .arg(lang)
            .arg("--pattern")
            .arg(pattern)
            .arg("--json=compact")
            .arg("--")
            .args(batch)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let output = cmd.output().map_err(|e| format!("ast-grep spawn failed: {e}"))?;
        if !output.status.success() && output.stdout.is_empty() {
            return Err(format!("ast-grep failed: {}", String::from_utf8_lossy(&output.stderr).chars().take(300).collect::<String>()));
        }
        let raw: Vec<RawMatch> = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("ast-grep output is not the expected JSON array: {e}"))?;
        // byte-exact verification cache — read each file once per batch
        let mut cache: std::collections::HashMap<String, Vec<u8>> = std::collections::HashMap::new();
        for m in raw {
            if matches.len() >= max_results {
                break;
            }
            let bytes = match cache.entry(m.file.clone()).or_insert_with(|| std::fs::read(&m.file).unwrap_or_default()) {
                b if b.is_empty() => continue,
                b => b,
            };
            let start = m.range.byte_offset.start;
            let end = m.range.byte_offset.end;
            if end > bytes.len() || start >= end {
                continue; // lying span — dropped, not trusted
            }
            if &bytes[start..end] != m.text.as_bytes() {
                continue; // offset/content mismatch — dropped loudly by absence
            }
            let mut captures = std::collections::HashMap::new();
            if let Some(vars) = m.meta_variables {
                for (k, v) in vars.single.into_iter().chain(vars.multi) {
                    captures.insert(k, v.text);
                }
            }
            matches.push(AstMatch {
                file: PathBuf::from(&m.file),
                start,
                end,
                text: m.text,
                lines: m.lines,
                captures,
            });
        }
    }
    Ok(matches)
}

fn valid_pattern(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('-') && p.len() <= 4096
}

pub struct AstSearch;

#[async_trait::async_trait]
impl Tool for AstSearch {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "ast_search"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Structural code search by AST pattern (ast-grep). Unlike text grep, patterns match syntax nodes: `compute($$$)` finds calls with any arguments. Requires ast-grep installed (OPALINE_AST_GREP or PATH).".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "ast-grep pattern with $META variables"},
                    "lang": {"type": "string", "description": "language identifier (rust, typescript, python, go, ...)"},
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "workspace-relative roots to scan (default: whole workspace)"},
                    "max_results": {"type": "integer", "description": "cap (default 100, max 1000)"}
                },
                "required": ["pattern", "lang"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(binary) = resolve_ast_grep() else {
            return Ok(crate::error_output(
                "ast-grep is not installed — install it (cargo install ast-grep / winget / scoop) or set OPALINE_AST_GREP to the binary path",
            ));
        };
        let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
            return Ok(crate::error_output("missing required argument: pattern"));
        };
        if !valid_pattern(pattern) {
            return Ok(crate::error_output("invalid pattern — empty, flag-shaped, or oversized"));
        }
        let Some(lang) = args.get("lang").and_then(Value::as_str) else {
            return Ok(crate::error_output("missing required argument: lang"));
        };
        if !LANGS.contains(&lang) || lang.starts_with('-') {
            return Ok(crate::error_output(format!("unsupported lang '{lang}'")));
        }
        let max_results = args.get("max_results").and_then(Value::as_u64).unwrap_or(100).clamp(1, 1000) as usize;

        let mut roots = Vec::new();
        if let Some(arr) = args.get("paths").and_then(Value::as_array) {
            for v in arr.iter().filter_map(Value::as_str) {
                match ctx.resolve_confined(v) {
                    Ok(p) => roots.push(p),
                    Err(e) => return Ok(crate::error_output(format!("path '{v}' escapes the workspace: {e}"))),
                }
            }
        }
        if roots.is_empty() {
            roots.push(ctx.cwd.clone());
        }

        match run_search(&binary, lang, pattern, &roots, max_results) {
            Ok(matches) => {
                if matches.is_empty() {
                    return Ok(ok("no matches".to_string()));
                }
                let mut out = String::new();
                for m in &matches {
                    let rel = m.file.strip_prefix(&ctx.cwd).unwrap_or(&m.file);
                    out.push_str(&format!("{}:{}..{}: {}
", rel.display(), m.start, m.end, m.lines.trim()));
                }
                Ok(ok(format!("{} match(es)

{out}", matches.len())))
            }
            Err(e) => Ok(crate::error_output(e)),
        }
    }
}


/// Expand a rewrite template against one match's captures. `$$$NAME`
/// multi-variables are scanned before `$NAME` singles — the prefix
/// ordering is what keeps `$$$REST` from being read as the single `REST`
/// with two literal dollar signs. Unknown variables stay literal: a
/// rewrite mentioning a variable the pattern never bound is almost
/// always intentional verbatim text or a typo the preview will reveal.
pub fn expand_rewrite(template: &str, captures: &std::collections::HashMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let var_start = if bytes.len() > i + 3 && &bytes[i + 1..i + 3] == b"$$" {
                i + 3
            } else {
                i + 1
            };
            let mut j = var_start;
            while j < bytes.len() && (bytes[j].is_ascii_uppercase() || bytes[j] == b'_' || bytes[j].is_ascii_digit()) {
                j += 1;
            }
            if j > var_start {
                let name = &template[var_start..j];
                if let Some(text) = captures.get(name) {
                    out.push_str(text);
                } else {
                    out.push_str(&template[i..j]);
                }
                i = j;
                continue;
            }
        }
        // multibyte UTF-8 passes through byte-exact — casting bytes to
        // char would shred any non-ASCII template (identifiers, comments
        // in any language using them), and those templates are the norm
        // for real-world rewrites, not the edge.
        let ch_len = template[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&template[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// sha256 hex of a file's bytes — the TOCTOU pin: apply proceeds only
/// when every target file is byte-identical to what the preview saw.
fn file_sha256(path: &Path) -> Option<String> {
    use sha2::Digest;
    let bytes = std::fs::read(path).ok()?;
    let mut h = sha2::Sha256::new();
    h.update(&bytes);
    Some(format!("{:x}", h.finalize()))
}

pub struct AstReplace;

#[async_trait::async_trait]
impl Tool for AstReplace {
    fn name(&self) -> &str {
        "ast_replace"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Structural AST find-and-replace (ast-grep). Two-phase by design: without apply it is a preview showing exact replacements plus file hashes; apply=true REQUIRES expected_hashes from that preview and refuses on any drift.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "rewrite": {"type": "string", "description": "template with $META vars — may be empty to delete matched nodes"},
                    "lang": {"type": "string"},
                    "paths": {"type": "array", "items": {"type": "string"}},
                    "apply": {"type": "boolean", "description": "default false — preview only"},
                    "expected_hashes": {"type": "object", "description": "relative path -> sha256 hex from the preview; REQUIRED when apply=true"}
                },
                "required": ["pattern", "rewrite", "lang"]
            }),
        }
    }

    fn risk(&self, args: &Value) -> crate::framework::RiskClass {
        if args.get("apply").and_then(Value::as_bool).unwrap_or(false) {
            crate::framework::RiskClass::Write
        } else {
            crate::framework::RiskClass::Read
        }
    }

    fn parallel_safe(&self, args: &Value) -> bool {
        !args.get("apply").and_then(Value::as_bool).unwrap_or(false)
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(binary) = resolve_ast_grep() else {
            return Ok(crate::error_output("ast-grep is not installed — see ast_search"));
        };
        let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
            return Ok(crate::error_output("missing required argument: pattern"));
        };
        if !valid_pattern(pattern) {
            return Ok(crate::error_output("invalid pattern — empty, flag-shaped, or oversized"));
        }
        let Some(rewrite) = args.get("rewrite").and_then(Value::as_str) else {
            return Ok(crate::error_output("missing required argument: rewrite (use an empty string to delete matched nodes)"));
        };
        let Some(lang) = args.get("lang").and_then(Value::as_str) else {
            return Ok(crate::error_output("missing required argument: lang"));
        };
        if !LANGS.contains(&lang) || lang.starts_with('-') {
            return Ok(crate::error_output(format!("unsupported lang '{lang}'")));
        }
        let apply = args.get("apply").and_then(Value::as_bool).unwrap_or(false);

        let mut roots = Vec::new();
        if let Some(arr) = args.get("paths").and_then(Value::as_array) {
            for v in arr.iter().filter_map(Value::as_str) {
                match ctx.resolve_confined(v) {
                    Ok(p) => roots.push(p),
                    Err(e) => return Ok(crate::error_output(format!("path '{v}' escapes the workspace: {e}"))),
                }
            }
        }
        if roots.is_empty() {
            roots.push(ctx.cwd.clone());
        }

        let matches = match run_search(&binary, lang, pattern, &roots, 1000) {
            Ok(m) => m,
            Err(e) => return Ok(crate::error_output(e)),
        };
        if matches.is_empty() {
            return Ok(ok("no matches — nothing to replace".into()));
        }

        // Group by file; expand templates; overlap is a hard error in both
        // phases — ambiguous rewrites never touch disk.
        let mut per_file: std::collections::BTreeMap<PathBuf, Vec<(usize, usize, String, String)>> = std::collections::BTreeMap::new();
        for m in &matches {
            let expanded = expand_rewrite(rewrite, &m.captures);
            per_file.entry(m.file.clone()).or_default().push((m.start, m.end, m.text.clone(), expanded));
        }
        for (file, spans) in &per_file {
            let mut sorted: Vec<(usize, usize)> = spans.iter().map(|(s, e, _, _)| (*s, *e)).collect();
            sorted.sort();
            for w in sorted.windows(2) {
                if w[1].0 < w[0].1 {
                    return Ok(crate::error_output(format!(
                        "overlapping match spans in {} — the rewrite is ambiguous, nothing was written",
                        file.display()
                    )));
                }
            }
        }

        if !apply {
            let mut out = format!("PREVIEW — {} replacement(s) in {} file(s); nothing written.\n\n", matches.len(), per_file.len());
            let mut hashes = serde_json::Map::new();
            for (file, spans) in &per_file {
                let rel = file.strip_prefix(&ctx.cwd).unwrap_or(file);
                let hash = file_sha256(file).unwrap_or_else(|| "unreadable".into());
                hashes.insert(rel.display().to_string(), serde_json::Value::String(hash.clone()));
                out.push_str(&format!("{} (sha256 {}):\n", rel.display(), &hash[..12.min(hash.len())]));
                for (_, _, before, after) in spans.iter().take(8) {
                    let one_line = |s: &str| s.replace('\n', "\\n");
                    out.push_str(&format!("  - {}\n  + {}\n", one_line(before), one_line(after)));
                }
                if spans.len() > 8 {
                    out.push_str(&format!("  ... {} more\n", spans.len() - 8));
                }
            }
            out.push_str(&format!("\nto apply: call again with apply=true and expected_hashes={}", serde_json::Value::Object(hashes)));
            return Ok(ok(out));
        }

        // APPLY: hashes are the contract. Any drift — any file changed
        // since the preview, or a missing entry — refuses the whole run.
        let Some(expected) = args.get("expected_hashes").and_then(Value::as_object) else {
            return Ok(crate::error_output("apply=true REQUIRES expected_hashes from the preview — rewriting blind is how stale replacements corrupt files"));
        };
        for file in per_file.keys() {
            let rel = file.strip_prefix(&ctx.cwd).unwrap_or(file).display().to_string();
            let want = expected.get(&rel).and_then(Value::as_str);
            let have = file_sha256(file);
            match (want, have) {
                (Some(w), Some(h)) if w == h => {}
                (Some(_), _) => {
                    return Ok(crate::error_output(format!(
                        "refusing to apply: {rel} changed since the preview — re-run the preview and review the drift"
                    )));
                }
                (None, _) => {
                    return Ok(crate::error_output(format!(
                        "refusing to apply: {rel} is missing from expected_hashes — partial contracts are not contracts"
                    )));
                }
            }
        }

        // Write end-to-start so earlier offsets stay valid; confined
        // paths were resolved through the same check as everything else.
        let mut total = 0usize;
        for (file, spans) in &per_file {
            let mut bytes = std::fs::read(file).map_err(|e| anyhow::anyhow!("read {}: {e}", file.display()))?;
            let mut ordered: Vec<(usize, usize, String)> = spans.iter().map(|(s, e, _, r)| (*s, *e, r.clone())).collect();
            ordered.sort_by(|a, b| b.0.cmp(&a.0));
            for (start, end, replacement) in ordered {
                bytes.splice(start..end, replacement.into_bytes());
                total += 1;
            }
            std::fs::write(file, bytes).map_err(|e| anyhow::anyhow!("write {}: {e}", file.display()))?;
        }
        Ok(ok(format!("applied {total} replacement(s) across {} file(s)", per_file.len())))
    }
}
