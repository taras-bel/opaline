//! Filesystem tools: read_file, write_file, edit_file, list_dir.
//!
//! Mutating tools are journaled by the runtime (the journal lives in
//! opaline-core because it needs session context); these tools only perform
//! the mutation and report what changed.

use crate::framework::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput, READ_CAP, SEARCH_CAP};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

pub struct ReadFile;

#[async_trait::async_trait]
impl Tool for ReadFile {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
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
        // The window is seeked, but its size is still an allocation: clamp
        // it so a hostile/absurd limit cannot turn a windowed read back
        // into a whole-file buffer. 1MB pages via offset remain ample.
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(READ_CAP as u64)
            .min(1024 * 1024) as usize;
        // Reads are deliberately wider than writes (O3-06): the workspace
        // confines mutation, but inspection legitimately ranges over
        // registries, system files and reference checkouts. The one hard
        // boundary is credential material — once read it enters the
        // transcript, and the transcript goes to the model provider.
        let full = ctx.resolve(path);
        if crate::framework::is_secret_path(&full) {
            return Ok(error_output(format!(
                "read denied: '{path}' is credential material — secret paths never enter the transcript"
            )));
        }
        // Windowed reads must be windowed at the filesystem too, not merely
        // at presentation: reading a multi-GB file whole just to return 16KB
        // converts a harmless inspection into memory pressure. Metadata gives
        // the total size; seek+read_exact reads only the requested window.
        let meta = match tokio::fs::metadata(&full).await {
            Ok(m) => m,
            Err(e) => return Ok(error_output(format!("cannot read {}: {e}", full.display()))),
        };
        let file_len = meta.len() as usize;
        if file_len == 0 {
            // An empty file is empty content, not an error: the
            // offset-beyond-end guard below is written for nonempty files
            // and would otherwise reject offset 0 of 0 bytes, making an
            // empty file indistinguishable from a broken one.
            return Ok(cap_output(
                format!("[{} — 0 bytes]\n", full.display()),
                READ_CAP,
                &format!("read_file:{}", full.display()),
                ctx,
                false,
            ));
        }
        if offset >= file_len {
            return Ok(error_output(format!(
                "offset {offset} is beyond end of file ({} bytes)",
                file_len
            )));
        }
        let end = (offset + limit).min(file_len);
        let mut file = match tokio::fs::File::open(&full).await {
            Ok(f) => f,
            Err(e) => return Ok(error_output(format!("cannot read {}: {e}", full.display()))),
        };
        if let Err(e) = file.seek(std::io::SeekFrom::Start(offset as u64)).await {
            return Ok(error_output(format!("cannot seek {}: {e}", full.display())));
        }
        let mut bytes = vec![0u8; end - offset];
        if let Err(e) = file.read_exact(&mut bytes).await {
            return Ok(error_output(format!("cannot read {}: {e}", full.display())));
        }
        let slice = &bytes[..];
        let text = String::from_utf8_lossy(slice);
        let header = if end < file_len {
            format!("[{} — bytes {offset}..{end} of {} total]\n", full.display(), file_len)
        } else {
            format!("[{} — {} bytes]\n", full.display(), file_len)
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


/// opaline's own policy files (`security-scope.json`, `config.json` in the
/// user config dir) decide what the agent may do — the agent must never
/// write them itself, in any permission mode (O3-14). This guard is the
/// structural backstop for the workspace-equals-home edge case, where
/// resolve_confined alone would happily write under `~/.opaline`. It is
/// deliberately exact-match on the real paths rather than name-shaped, so
/// project fixtures named `security-scope.json` inside a workspace keep
/// working.
fn is_user_policy_path(full: &std::path::Path) -> bool {
    let scope_path = crate::security_scope::security_scope_path();
    is_user_policy_path_under(full, &scope_path)
}

/// Pure core, split from the env-dependent wrapper so tests exercise the
/// matching without mutating process-wide environment state.
fn is_user_policy_path_under(full: &std::path::Path, scope_path: &std::path::Path) -> bool {
    // Canonicalize so symlinked parents (macOS /var, linked homes) compare
    // equal on both sides. The file itself may not exist yet — creating a
    // scope where none existed is exactly the attack — so fall back to the
    // canonical parent plus file name, and only then to the lexical path.
    fn norm(p: &std::path::Path) -> String {
        let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| {
            p.parent()
                .and_then(|parent| std::fs::canonicalize(parent).ok())
                .and_then(|canonical_parent| p.file_name().map(|name| canonical_parent.join(name)))
                .unwrap_or_else(|| p.to_path_buf())
        });
        resolved
            .to_string_lossy()
            .replace('\\', "/")
            .trim_start_matches("//?/")
            .to_lowercase()
    }
    let full_norm = norm(full);
    if full_norm == norm(scope_path) {
        return true;
    }
    if let Some(dir) = scope_path.parent() {
        if full_norm == norm(&dir.join("config.json")) {
            return true;
        }
    }
    false
}

pub struct WriteFile;

#[async_trait::async_trait]
impl Tool for WriteFile {
    fn name(&self) -> &str {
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
        // Check-and-open must be ONE path: resolve_confined returns the
        // canonical target it verified, and the filesystem operations below
        // open exactly that — opening the original string instead would make
        // the check decorative against symlink-shaped paths (O3-05).
        let full = match ctx.resolve_confined(path) {
            Ok(p) => p,
            Err(e) => return Ok(error_output(format!("write denied: {e}"))),
        };
        if is_user_policy_path(&full) {
            return Ok(error_output(format!(
                "write denied: '{path}' is opaline's own security policy — the scope and config files are edited by the human, never by the agent"
            )));
        }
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
    fn name(&self) -> &str {
        "edit_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Replace a string in a file with another string. Matching is exact in \
                 content but tolerant of line-ending (CRLF/LF) and trailing-whitespace \
                 differences between what you send and what the file stores — git checkouts on \
                 Windows carry CRLF. The old string must be unique in the file unless \
                 replace_all is true. Journaled for rewind."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old_string": {"type": "string", "description": "Text to find"},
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
        // Check-and-open must be ONE path: resolve_confined returns the
        // canonical target it verified, and the filesystem operations below
        // open exactly that — opening the original string instead would make
        // the check decorative against symlink-shaped paths (O3-05).
        let full = match ctx.resolve_confined(path) {
            Ok(p) => p,
            Err(e) => return Ok(error_output(format!("write denied: {e}"))),
        };
        if is_user_policy_path(&full) {
            return Ok(error_output(format!(
                "write denied: '{path}' is opaline's own security policy — the scope and config files are edited by the human, never by the agent"
            )));
        }
        let bytes = match tokio::fs::read(&full).await {
            Ok(b) => b,
            Err(e) => return Ok(error_output(format!("cannot read {}: {e}", full.display()))),
        };
        // Lossy-then-rewrite is file corruption in slow motion: any byte that
        // is not valid UTF-8 (latin-1 sources, mixed encodings, a stray high
        // byte in a comment) becomes U+FFFD in the lossy copy, and the write
        // below rewrites the WHOLE file — bytes nowhere near the edited
        // region included. Refuse honestly instead. Byte-level splice is the
        // theoretical upgrade path, but the matching ladder below is
        // char-indexed end to end, so honest refusal is what correctness
        // looks like at this size.
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(_) => {
                return Ok(error_output(format!(
                    "cannot edit {}: the file is not valid UTF-8 (latin-1 or mixed encoding) — \
                     editing lossy would corrupt bytes outside the edited region. Convert it explicitly first",
                    full.display()
                )))
            }
        };

        // Matching ladder: the model sends LF while the file may store CRLF
        // (a git checkout on Windows carries CRLF for every repo file), and
        // trailing whitespace drifts. Each rung normalizes BOTH sides a
        // little more, but the replacement always lands on the ORIGINAL
        // byte range, so the file keeps its own line endings and bytes.
        let mut matches: Vec<(usize, usize)> = find_normalized(&text, old, Normalize::Exact);
        if matches.is_empty() {
            matches = find_normalized(&text, old, Normalize::LineEndings);
        }
        if matches.is_empty() {
            matches = find_normalized(&text, old, Normalize::TrailingWhitespace);
        }
        if matches.is_empty() {
            return Ok(error_output(not_found_message(&full.display().to_string(), &text, old)));
        }
        if matches.len() > 1 && !replace_all {
            return Ok(error_output(format!(
                "old_string occurs {} times in {} — provide more surrounding context to make it unique, or set replace_all",
                matches.len(),
                full.display()
            )));
        }

        // Line endings of the replacement follow the FILE's dominant style,
        // not the model's: a CRLF file stays CRLF after the edit.
        let new = normalize_new_to_file(&text, new);
        let updated = replace_ranges(&text, &matches, &new, replace_all);
        match tokio::fs::write(&full, &updated).await {
            Ok(()) => Ok(ToolOutput {
                content: format!(
                    "edited {}: replaced {} occurrence{}",
                    full.display(),
                    matches.len(),
                    if matches.len() == 1 { "" } else { "s" }
                ),
                evidence: None,
                is_error: false,
                images: Vec::new(),
            }),
            Err(e) => Ok(error_output(format!("cannot write {}: {e}", full.display()))),
        }
    }
}

/// The normalization rungs of the edit-matching ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Normalize {
    /// Bytes as stored.
    Exact,
    /// `\r` ignored — CRLF/LF agnostic.
    LineEndings,
    /// `\r` ignored and trailing whitespace of every line ignored.
    TrailingWhitespace,
}

/// One kept character of the normalized view: its byte position IN THE
/// NORMALIZED STRING plus the original byte range it came from, so a match
/// in the normalized string maps back onto the file's real bytes. Positions
/// must be byte-based — char indices diverge the moment the file holds any
/// multibyte text (Cyrillic is 2 bytes/char), which was the critical bug of
/// the first draft.
#[derive(Debug, Clone, Copy)]
struct NormEntry {
    norm_pos: usize,
    orig_start: usize,
    orig_end: usize,
}

/// Build the normalized view of `text` with a position map. In normalized
/// modes `\r` and the BOM never survive; TrailingWhitespace additionally
/// drops a space/tab run that ends the line — where "ends" is decided by
/// looking PAST any following `\r` characters, because on CRLF files (the
/// whole reason this ladder exists) the naive next-char check never fires.
fn normalize_view(text: &str, mode: Normalize) -> (String, Vec<NormEntry>) {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.len());
    for (idx, (byte_pos, ch)) in chars.iter().enumerate() {
        if *ch == '\r' || *ch == '\u{feff}' {
            continue;
        }
        if mode == Normalize::TrailingWhitespace && (*ch == ' ' || *ch == '\t') {
            // Trailing iff everything up to the next newline (or EOF) is
            // whitespace or carriage returns.
            let mut j = idx + 1;
            while j < chars.len() && matches!(chars[j].1, ' ' | '\t' | '\r') {
                j += 1;
            }
            let line_ends = j >= chars.len() || chars[j].1 == '\n';
            if line_ends {
                continue;
            }
        }
        let norm_pos = out.len();
        out.push(*ch);
        map.push(NormEntry {
            norm_pos,
            orig_start: *byte_pos,
            orig_end: byte_pos + ch.len_utf8(),
        });
    }
    (out, map)
}

/// The original byte position where the normalized character AT `norm_pos`
/// starts — binary search over the position map. `norm_pos` must be the
/// start of a kept character; match boundaries guarantee that because UTF-8
/// is self-synchronizing (a byte-pattern match of valid UTF-8 in valid
/// UTF-8 can only begin at a character boundary).
fn orig_start_at(map: &[NormEntry], norm_pos: usize) -> usize {
    let idx = map.partition_point(|e| e.norm_pos < norm_pos);
    map.get(idx)
        .filter(|e| e.norm_pos == norm_pos)
        .map(|e| e.orig_start)
        .unwrap_or_else(|| map.last().map(|e| e.orig_end).unwrap_or(0))
}

/// Find all matches of `needle` in `text` under a normalization mode,
/// returned as original byte ranges (start, end) in file order. The Exact
/// rung is truly exact — no normalization — because mixed-ending files are
/// where the rungs must distinguish themselves; everything else drops `\r`.
fn find_normalized(text: &str, needle: &str, mode: Normalize) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    if mode == Normalize::Exact {
        return text.match_indices(needle).map(|(i, m)| (i, i + m.len())).collect();
    }
    let (hay, map) = normalize_view(text, mode);
    let (ned, _) = normalize_view(needle, mode);
    if ned.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut from = 0usize;
    while from < hay.len() {
        let Some(pos) = hay[from..].find(&ned) else { break };
        let start = from + pos;
        let end = start + ned.len();
        let start_byte = orig_start_at(&map, start);
        // End boundary: the original end of the match's LAST kept
        // character — never the start of the next one. Dropped bytes
        // between the two (the \r of a CRLF line ending the match does
        // NOT cover) belong to the following line, and swallowing them
        // turns that line's ending into a bare LF — the mixed-endings
        // corruption the O4-19 regression test pins. The orphan-\r worry
        // of the first draft does not exist: a \r the match logically
        // covers always sits BEFORE its \n, hence inside the span already.
        let end_byte = {
            let last_idx = map.partition_point(|e| e.norm_pos < end);
            if last_idx == 0 {
                // No kept character starts inside the match — cannot happen
                // for a non-empty normalized needle, but the fallback is free.
                map.last().map(|e| e.orig_end).unwrap_or(text.len())
            } else {
                map[last_idx - 1].orig_end
            }
        };
        ranges.push((start_byte, end_byte));
        from = end.max(start + 1);
    }
    ranges
}

/// Replace original byte ranges with `replacement`. With `replace_all`,
/// every range is swapped; otherwise only the first. The ranges must be
/// non-overlapping and in file order.
fn replace_ranges(text: &str, ranges: &[(usize, usize)], replacement: &str, replace_all: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (i, (start, end)) in ranges.iter().enumerate() {
        if !replace_all && i == 1 {
            break;
        }
        out.push_str(&text[cursor..*start]);
        out.push_str(replacement);
        cursor = *end;
        if !replace_all {
            break;
        }
    }
    out.push_str(&text[cursor.min(text.len())..]);
    out
}

/// The replacement's line endings follow the FILE's dominant style: a CRLF
/// file stays CRLF after the edit, whatever the model sent.
fn normalize_new_to_file(text: &str, new: &str) -> String {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    if crlf > lf && !new.contains("\r\n") {
        new.replace('\n', "\r\n")
    } else if lf >= crlf && new.contains("\r\n") && lf > 0 {
        new.replace("\r\n", "\n")
    } else {
        new.to_string()
    }
}

/// The not-found error teaches the fix, not just the fact: the closest
/// candidate line in the file (whitespace-trimmed prefix match against the
/// needle's first non-empty line), with its 1-based number, plus the two
/// usual causes named. A model that sees WHERE the near-miss is re-reads
/// and corrects instead of thrashing.
fn not_found_message(path: &str, text: &str, old: &str) -> String {
    let needle_first = old
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    // Containment-in-either-direction misses the commonest near-miss — the
    // line that starts like the needle but diverges mid-way. Score every
    // file line by shared-prefix length against the needle's first line and
    // take the best, requiring enough agreement that the hint is a real
    // candidate rather than noise.
    let mut closest: Option<(usize, &str)> = None;
    if !needle_first.is_empty() {
        let needle_len = needle_first.chars().count();
        let mut best: Option<(usize, usize, &str)> = None;
        for (i, line) in text.lines().enumerate() {
            let shared = needle_first
                .chars()
                .zip(line.trim().chars())
                .take_while(|(a, b)| a == b)
                .count();
            if shared > best.map(|(_, score, _)| score).unwrap_or(0) {
                best = Some((i + 1, shared, line));
            }
        }
        if let Some((n, shared, line)) = best {
            if shared >= 10 || shared * 5 >= needle_len * 2 {
                closest = Some((n, line));
            }
        }
    }
    let hint = match closest {
        Some((n, line)) => format!(
            "\nthe closest line is file line {n}: {} — copy the text from a fresh read_file, it may differ in line endings or whitespace",
            line.trim().chars().take(120).collect::<String>()
        ),
        None => "\nno similar line found — the content may have changed since you last read it: read the file again".to_string(),
    };
    format!(
        "old_string not found in {path} — exact match failed after ignoring CRLF/LF and trailing-whitespace differences.{hint}"
    )
}

pub struct ListDir;

#[async_trait::async_trait]
impl Tool for ListDir {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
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
        if crate::framework::is_secret_path(&full) {
            return Ok(error_output(format!(
                "list denied: '{path}' is credential material — secret paths never enter the transcript"
            )));
        }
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
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    // Collapse repeated slashes and lexical `.` segments before matching.
    // Windows is case-insensitive and cmd accepts both slash directions, so a
    // case-sensitive literal comparison is a policy bypass rather than a
    // policy. `..` is deliberately NOT collapsed here: if it escapes .opaline
    // the suffix match below simply will not fire, which is the safe outcome.
    let mut comps: Vec<&str> = Vec::new();
    for comp in normalized.split('/') {
        match comp {
            "" | "." => {}
            other => comps.push(other),
        }
    }
    comps.len() >= 2
        && comps[comps.len() - 2] == ".opaline"
        && comps[comps.len() - 1] == "hooks.json"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(text: &str, needle: &str, mode: Normalize) -> Vec<String> {
        find_normalized(text, needle, mode)
            .into_iter()
            .map(|(s, e)| text[s..e].to_string())
            .collect()
    }


    #[test]
    fn hooks_file_classifier_normalizes_case_separators_and_dot_segments() {
        for path in [
            ".opaline/hooks.json",
            ".OPALINE/HOOKS.JSON",
            ".opaline//hooks.json",
            ".opaline/./hooks.json",
            r".opaline\hooks.json",
            "subdir/../.opaline/hooks.json",
        ] {
            let args = serde_json::json!({"path": path});
            assert!(targets_hooks_file(&args), "{path} must classify as hooks policy");
        }
        let benign = serde_json::json!({"path": ".opaline/other.json"});
        assert!(!targets_hooks_file(&benign));
    }

    #[test]
    fn exact_is_truly_exact_and_crlf_is_significant() {
        // Mixed-ending file: the LF occurrence and the CRLF occurrence are
        // distinct targets, and Exact must see only the byte-precise one.
        let text = "abc\ndef\nabc\r\ndef\r\n";
        let lf = find_normalized(text, "abc\ndef\n", Normalize::Exact);
        assert_eq!(lf.len(), 1);
        assert_eq!(&text[lf[0].0..lf[0].1], "abc\ndef\n");
        // A needle with LF endings does NOT exact-match the CRLF occurrence.
        assert_eq!(find_normalized(text, "abc\ndef\r\n", Normalize::Exact).len(), 0);
    }

    #[test]
    fn line_endings_rung_bridges_crlf_file_and_lf_needle() {
        // The money case: git checkout on Windows, model sends LF.
        let text = "fn main() {\r\n    println!(\"hi\");\r\n}\r\n";
        let m = find_normalized(text, "fn main() {\n    println!(\"hi\");\n", Normalize::LineEndings);
        assert_eq!(m.len(), 1, "LF needle must match CRLF content");
        // The original byte range INCLUDES the \r bytes — replacement must
        // consume them or orphan carriage returns would survive the edit.
        assert_eq!(&text[m[0].0..m[0].1], "fn main() {\r\n    println!(\"hi\");\r\n");
    }

    #[test]
    fn line_endings_rung_bridges_lf_file_and_crlf_needle() {
        let text = "one\ntwo\nthree\n";
        let m = find_normalized(text, "one\r\ntwo\r\n", Normalize::LineEndings);
        assert_eq!(m.len(), 1);
        assert_eq!(&text[m[0].0..m[0].1], "one\ntwo\n");
    }

    #[test]
    fn trailing_whitespace_before_crlf_is_dropped() {
        // Regression for the first-draft bug: on CRLF files the char after
        // trailing whitespace is \r, not \n — the naive lookahead never fired.
        let text = "let x = 1;   \r\nlet y = 2;\r\n";
        let m = find_normalized(text, "let x = 1;\r\n", Normalize::TrailingWhitespace);
        assert_eq!(m.len(), 1, "needle without the trailing spaces must match");
        assert!(m[0].1 > m[0].0);
    }

    #[test]
    fn multibyte_cyrillic_positions_map_correctly() {
        // Regression for the critical byte/char confusion: Cyrillic is 2
        // bytes per char — a map indexed by chars but read by bytes lands
        // anywhere. The match must come back over the exact original span.
        let text = "привет\r\nмир\r\nпока\r\n";
        let m = find_normalized(text, "мир\n", Normalize::LineEndings);
        assert_eq!(m.len(), 1);
        assert_eq!(&text[m[0].0..m[0].1], "мир\r\n", "byte range must cover the original CRLF span");
        // And the start must be exactly at the м of мир, not inside a char.
        assert_eq!(m[0].0, "привет\r\n".len());
    }

    #[test]
    fn multibyte_exact_end_at_file_end() {
        let text = "αβγ\r\nδεζ";
        let m = find_normalized(text, "δεζ", Normalize::LineEndings);
        assert_eq!(m.len(), 1);
        assert_eq!(&text[m[0].0..m[0].1], "δεζ");
    }

    #[test]
    fn trailing_whitespace_only_lines_normalize_consistently() {
        // Whitespace-only lines vanish in BOTH sides of the comparison, so
        // a needle with clean empty lines matches a file with indented ones.
        let text = "a\n   \nb\n";
        let m = find_normalized(text, "a\n\nb\n", Normalize::TrailingWhitespace);
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn replace_ranges_single_and_all() {
        let text = "x=1; x=2; x=3;";
        let rs: Vec<(usize, usize)> = text.match_indices("x").map(|(i, m)| (i, i + m.len())).collect();
        assert_eq!(replace_ranges(text, &rs, "y", false), "y=1; x=2; x=3;");
        assert_eq!(replace_ranges(text, &rs, "y", true), "y=1; y=2; y=3;");
    }

    #[test]
    fn replacement_endings_follow_the_file_not_the_model() {
        assert_eq!(normalize_new_to_file("a\r\nb\r\n", "x\ny\n"), "x\r\ny\r\n");
        assert_eq!(normalize_new_to_file("a\nb\n", "x\r\ny\r\n"), "x\ny\n");
        // No dominant style (no newlines at all): replacement passes through.
        assert_eq!(normalize_new_to_file("abc", "x\ny\n"), "x\ny\n");
        // CRLF already in the replacement: no double conversion.
        assert_eq!(normalize_new_to_file("a\r\nb\r\n", "x\r\ny\r\n"), "x\r\ny\r\n");
    }

    #[test]
    fn not_found_message_points_at_the_near_miss() {
        let text = "line one\nline two with content\nline three\n";
        let msg = not_found_message("f.rs", text, "line two with different tail\nmore");
        assert!(msg.contains("file line 2"), "the hint must locate the near-miss line: {msg}");
        let nowhere = not_found_message("f.rs", text, "zzzznothing\n");
        assert!(nowhere.contains("no similar line"), "{nowhere}");
    }

    #[test]
    fn empty_needle_never_matches() {
        assert!(find_normalized("abc", "", Normalize::LineEndings).is_empty());
        assert!(find_normalized("", "x", Normalize::LineEndings).is_empty());
    }

    #[test]
    fn overlapping_matches_do_not_double_consume() {
        // Non-overlap in normalized space translates to contiguous,
        // non-overlapping original ranges even with \r bytes between them.
        let text = "ab\r\nab\r\n";
        let m = find_normalized(text, "ab\n", Normalize::LineEndings);
        assert_eq!(m.len(), 2);
        assert!(m[0].1 <= m[1].0, "ranges must not overlap: {m:?}");
    }

    #[test]
    fn bom_is_transparent_in_normalized_modes() {
        let text = "\u{feff}fn main() {}\r\n";
        let m = find_normalized(text, "fn main() {}\n", Normalize::LineEndings);
        assert_eq!(m.len(), 1, "the BOM must not defeat the match");
    }

    #[test]
    fn user_policy_path_matches_scope_and_config_but_not_fixtures() {
        let scope = std::path::Path::new("/home/u/.opaline/security-scope.json");
        assert!(is_user_policy_path_under(std::path::Path::new("/home/u/.opaline/security-scope.json"), scope));
        assert!(is_user_policy_path_under(std::path::Path::new("/home/u/.opaline/config.json"), scope), "config.json carries the sandbox egress policy and keys — same protection");
        // Windows verbatim and case variations must still match a
        // Windows-shaped config location.
        let win_scope = std::path::Path::new("C:/Users/u/.opaline/security-scope.json");
        assert!(is_user_policy_path_under(std::path::Path::new("//?/C:/Users/u/.opaline/SECURITY-SCOPE.json"), win_scope));
        assert!(is_user_policy_path_under(std::path::Path::new("C:/Users/u/.opaline/config.json"), win_scope));
        // A project fixture with the same file name outside the real config
        // location is legitimate workspace content, not a policy write.
        assert!(!is_user_policy_path_under(std::path::Path::new("/proj/tests/fixtures/security-scope.json"), scope));
        assert!(!is_user_policy_path_under(std::path::Path::new("/proj/config.json"), scope));
        assert!(!is_user_policy_path_under(std::path::Path::new("/home/u/.opaline/sessions.db"), scope), "only the policy files are protected");
    }
}
