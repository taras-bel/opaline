//! Search tools: grep (content), glob (paths) — both gitignore-aware via the
//! `ignore` crate, capped, with spillover.

use crate::framework::{cap_output, error_output, Tool, ToolContext, ToolOutput, SEARCH_CAP};
use ignore::WalkBuilder;
use opaline_providers::ToolSpec;
use serde_json::{json, Value};


/// Library-level content search — the mechanical pass other subsystems
/// (variant search O5-10) ride on. Same walker semantics as the Grep
/// tool: gitignore-aware, binary files skipped by utf8 failure. Returns
/// (path, 1-based line, content) tuples capped at the given cap — deterministic
/// order is NOT promised across filesystems, callers sort if they care.
pub fn grep_paths(root: &std::path::Path, regex: &regex::Regex, cap: usize) -> Vec<(std::path::PathBuf, usize, String)> {
    let mut matches: Vec<(std::path::PathBuf, usize, String)> = Vec::new();
    let walker = WalkBuilder::new(root).hidden(false).build();
    'outer: for entry in walker.flatten() {
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        for (line_no, line) in content.lines().enumerate() {
            if regex.is_match(line) {
                matches.push((entry.path().to_path_buf(), line_no + 1, line.to_string()));
                if matches.len() >= cap {
                    break 'outer;
                }
            }
        }
    }
    matches
}

/// Library-level file discovery without a UTF-8 requirement. Isolated PoC
/// copies need binary fixtures too; snapshot diffing uses text_file_paths.
pub fn file_paths(root: &std::path::Path, cap: usize) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in WalkBuilder::new(root).hidden(false).build().flatten() {
        if out.len() >= cap {
            break;
        }
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            out.push(entry.path().to_path_buf());
        }
    }
    out.sort();
    out
}

/// Library-level UTF-8 text file discovery with the same gitignore-aware
/// walker semantics as grep. Security snapshotting uses this to build a
/// manifest without shelling out or inventing a second ignore engine.
pub fn text_file_paths(root: &std::path::Path, cap: usize) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in WalkBuilder::new(root).hidden(false).build().flatten() {
        if out.len() >= cap {
            break;
        }
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        if std::fs::read_to_string(entry.path()).is_ok() {
            out.push(entry.path().to_path_buf());
        }
    }
    out.sort();
    out
}

pub struct Grep;

#[async_trait::async_trait]
impl Tool for Grep {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "grep"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Search file contents with a regex. Respects .gitignore. Returns \
                 path:line:content matches, capped at 8KB."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Regular expression (Rust regex syntax)"},
                    "path": {"type": "string", "description": "Directory or file to search", "default": "."},
                    "glob": {"type": "string", "description": "Restrict to files matching a glob, e.g. '*.rs'"},
                    "max_results": {"type": "integer", "default": 100}
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: pattern"));
        };
        let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let glob_filter = args.get("glob").and_then(Value::as_str).map(str::to_string);
        // Result cardinality is user-visible output volume and scan work in
        // one knob; the model cannot raise it without bound. 500 is generous
        // for navigation while small enough to keep both memory and context
        // bounded before the final presentation cap.
        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .min(500) as usize;

        let regex = match regex::Regex::new(pattern) {
            Ok(r) => r,
            Err(e) => return Ok(error_output(format!("invalid regex: {e}"))),
        };
        let root = ctx.resolve(path);
        let root_for_strip = root.clone();
        let glob_matcher = glob_filter.as_deref().and_then(|g| globset::Glob::new(g).ok().map(|x| x.compile_matcher()));

        let root_clone = root.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut matches: Vec<String> = Vec::new();
            let walker = WalkBuilder::new(&root_clone).hidden(false).build();
            for entry in walker.flatten() {
                if matches.len() >= max_results {
                    break;
                }
                let file_type = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
                if !file_type {
                    continue;
                }
                if let Some(matcher) = &glob_matcher {
                    let name = entry.file_name().to_string_lossy();
                    if !matcher.is_match(name.as_ref()) {
                        continue;
                    }
                }
                let Ok(content) = std::fs::read_to_string(entry.path()) else {
                    continue;
                };
                for (line_no, line) in content.lines().enumerate() {
                    if regex.is_match(line) {
                        let display = entry
                            .path()
                            .strip_prefix(&root_for_strip)
                            .unwrap_or(entry.path());
                        matches.push(format!("{}:{}:{}", display.display(), line_no + 1, line));
                        if matches.len() >= max_results {
                            break;
                        }
                    }
                }
            }
            matches
        })
        .await?;

        let body = if result.is_empty() {
            format!("no matches for pattern in {}", root.display())
        } else {
            format!("{} match(es)\n{}", result.len(), result.join("\n"))
        };
        Ok(cap_output(body, SEARCH_CAP, &format!("grep:{pattern}"), ctx, false))
    }
}

pub struct Glob;

#[async_trait::async_trait]
impl Tool for Glob {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "glob"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Find files by glob pattern (e.g. 'src/**/*.rs'). Respects .gitignore.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string", "default": "."},
                    "max_results": {"type": "integer", "default": 200}
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: pattern"));
        };
        let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let max_results = args
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(200)
            .min(500) as usize;

        let glob = match globset::GlobBuilder::new(pattern).literal_separator(false).build() {
            Ok(g) => g.compile_matcher(),
            Err(e) => return Ok(error_output(format!("invalid glob: {e}"))),
        };
        let root = ctx.resolve(path);
        let root_clone = root.clone();
        let root_for_strip = root.clone();

        let result = tokio::task::spawn_blocking(move || {
            let mut hits = Vec::new();
            for entry in WalkBuilder::new(&root_clone).hidden(false).build().flatten() {
                if hits.len() >= max_results {
                    break;
                }
                if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                let rel = entry.path().strip_prefix(&root_for_strip).unwrap_or(entry.path());
                if glob.is_match(rel) {
                    hits.push(rel.display().to_string());
                }
            }
            hits.sort();
            hits
        })
        .await?;

        let body = if result.is_empty() {
            format!("no files match '{pattern}' under {}", root.display())
        } else {
            format!("{} file(s)\n{}", result.len(), result.join("\n"))
        };
        Ok(cap_output(body, SEARCH_CAP, &format!("glob:{pattern}"), ctx, false))
    }
}
