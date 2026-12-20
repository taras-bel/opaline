//! Filesystem tools: read_file, write_file, edit_file, list_dir.
//!
//! Mutating tools are journaled by the runtime (the journal lives in
//! opaline-core because it needs session context); these tools only perform
//! the mutation and report what changed.

use crate::framework::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput, READ_CAP, SEARCH_CAP};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};

pub struct ReadFile;

#[async_trait::async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Read a file's contents. Large files are truncated to 16KB with the full \
                 contents stored as evidence — use offset/limit or evidence_fetch for more."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the workspace root, or absolute"},
                    "offset": {"type": "integer", "description": "Byte offset to start reading at", "default": 0},
                    "limit": {"type": "integer", "description": "Max bytes to read", "default": 16384}
                },
                "required": ["path"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: path"));
        };
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(READ_CAP as u64) as usize;
        if ctx.escapes_workspace(path) {
            return Ok(error_output(format!(
                "edit denied: '{path}' escapes the workspace — writes are confined to the workspace root"
            )));
        }
        let full = ctx.resolve(path);
        let bytes = match tokio::fs::read(&full).await {
            Ok(b) => b,
            Err(e) => return Ok(error_output(format!("cannot read {}: {e}", full.display()))),
        };
        if offset >= bytes.len() {
            return Ok(error_output(format!(
                "offset {offset} is beyond end of file ({} bytes)",
                bytes.len()
            )));
        }
        let end = (offset + limit).min(bytes.len());
        let slice = &bytes[offset..end];
        let text = String::from_utf8_lossy(slice);
        let header = if end < bytes.len() {
            format!("[{} — bytes {offset}..{end} of {} total]\n", full.display(), bytes.len())
        } else {
            format!("[{} — {} bytes]\n", full.display(), bytes.len())
        };
        Ok(cap_output(
            format!("{header}{text}"),
            READ_CAP,
            &format!("read_file:{}", full.display()),
            ctx,
            false,
        ))
    }
}

pub struct WriteFile;

#[async_trait::async_trait]
impl Tool for WriteFile {
    fn name(&self) -> &'static str {
        "write_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Write a file, creating parent directories. Overwrites existing files — \
                 the previous contents are journaled and can be rewound."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"}
                },
                "required": ["path", "content"]
            }),
        }
    }

    fn risk(&self, args: &Value) -> RiskClass {
        if targets_hooks_file(args) {
            return RiskClass::Destructive;
        }
        RiskClass::Write
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: path"));
        };
        let Some(content) = args.get("content").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: content"));
        };
        if ctx.escapes_workspace(path) {
            return Ok(error_output(format!(
                "write denied: '{path}' escapes the workspace — writes are confined to the workspace root"
            )));
        }
        let full = ctx.resolve(path);
        if let Some(parent) = full.parent() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                return Ok(error_output(format!("cannot create directories for {}: {e}", full.display())));
            }
        }
        match tokio::fs::write(&full, content).await {
            Ok(()) => Ok(ToolOutput {
                content: format!("wrote {} ({} bytes)", full.display(), content.len()),
                evidence: None,
                is_error: false,
                        images: Vec::new(),
        }),
            Err(e) => Ok(error_output(format!("cannot write {}: {e}", full.display()))),
        }
    }
}

pub struct EditFile;

#[async_trait::async_trait]
impl Tool for EditFile {
    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Replace an exact string in a file with another string. The old string \
                 must be unique in the file unless replace_all is true. Journaled for rewind."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old_string": {"type": "string", "description": "Exact text to find"},
                    "new_string": {"type": "string", "description": "Replacement text"},
                    "replace_all": {"type": "boolean", "default": false}
                },
                "required": ["path", "old_string", "new_string"]
            }),
        }
    }

    fn risk(&self, args: &Value) -> RiskClass {
        if targets_hooks_file(args) {
            return RiskClass::Destructive;
        }
        RiskClass::Write
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: path"));
        };
        let Some(old) = args.get("old_string").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: old_string"));
        };
        let Some(new) = args.get("new_string").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: new_string"));
        };
        let replace_all = args.get("replace_all").and_then(Value::as_bool).unwrap_or(false);
        if old == new {
            return Ok(error_output("old_string and new_string are identical"));
        }
        if ctx.escapes_workspace(path) {
            return Ok(error_output(format!(
                "edit denied: '{path}' escapes the workspace — writes are confined to the workspace root"
            )));
        }
        let full = ctx.resolve(path);
        let bytes = match tokio::fs::read(&full).await {
            Ok(b) => b,
            Err(e) => return Ok(error_output(format!("cannot read {}: {e}", full.display()))),
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let matches = text.matches(old).count();
        if matches == 0 {
            return Ok(error_output(format!(
                "old_string not found in {} — check exact whitespace and content",
                full.display()
            )));
        }
        if matches > 1 && !replace_all {
            return Ok(error_output(format!(
                "old_string occurs {matches} times in {} — provide more surrounding context to make it unique, or set replace_all",
                full.display()
            )));
        }
        let updated = if replace_all {
            text.replace(old, new)
        } else {
            text.replacen(old, new, 1)
        };
        match tokio::fs::write(&full, &updated).await {
            Ok(()) => Ok(ToolOutput {
                content: format!(
                    "edited {}: replaced {matches} occurrence{}",
                    full.display(),
                    if matches == 1 { "" } else { "s" }
                ),
                evidence: None,
                is_error: false,
                        images: Vec::new(),
        }),
            Err(e) => Ok(error_output(format!("cannot write {}: {e}", full.display()))),
        }
    }
}

pub struct ListDir;

#[async_trait::async_trait]
impl Tool for ListDir {
    fn name(&self) -> &'static str {
        "list_dir"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "List entries of a directory with file type and size.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "default": "."}
                },
                "required": []
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let full = ctx.resolve(path);
        let mut entries = match tokio::fs::read_dir(&full).await {
            Ok(rd) => rd,
            Err(e) => return Ok(error_output(format!("cannot list {}: {e}", full.display()))),
        };
        let mut lines = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let meta = entry.metadata().await.ok();
            let kind = if meta.as_ref().map(|m| m.is_dir()).unwrap_or(false) {
                "dir "
            } else {
                "file"
            };
            let size = meta.map(|m| m.len()).unwrap_or(0);
            lines.push(format!(
                "{kind} {:>10} {}",
                size,
                entry.file_name().to_string_lossy()
            ));
        }
        lines.sort();
        Ok(cap_output(
            format!("[{}]\n{}", full.display(), lines.join("\n")),
            SEARCH_CAP,
            &format!("list_dir:{}", full.display()),
            ctx,
            false,
        ))
    }
}

/// The hooks file is executable policy: an agent that can rewrite it can
/// disable the user's automation or weaponize it — so writes there are
/// destructive-classified even though they are technically plain writes.
/// Normalization is deliberately lenient (slashes, ./ prefixes): a strict
/// matcher is a bypass, not a policy.
fn targets_hooks_file(args: &Value) -> bool {
    let Some(path) = args.get("path").and_then(Value::as_str) else { return false };
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    trimmed == ".opaline/hooks.json" || trimmed.ends_with("/.opaline/hooks.json")
}
