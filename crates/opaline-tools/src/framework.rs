//! The tool framework: one trait every capability implements, plus the
//! output-cap machinery that keeps context lean.
//!
//! Design contract (from the context discipline in docs/AGENTIC-APP.md §6):
//! no tool result may unboundedly grow the context. Oversized output is
//! spilled into the evidence index; the model receives a capped excerpt plus
//! a pointer it can follow deliberately with `evidence_fetch`/`evidence_search`.

use opaline_storage::EvidenceStore;
use serde_json::Value;
use std::path::PathBuf;

/// Output caps in bytes, calibrated from context-mode's measurements.
pub const READ_CAP: usize = 16 * 1024;
pub const SEARCH_CAP: usize = 8 * 1024;
pub const SHELL_CAP: usize = 8 * 1024;
pub const EVIDENCE_NOTE_CAP: usize = 800;

/// How dangerous a call is, decided before execution. The permission engine
/// in opaline-core maps classes onto the active permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskClass {
    /// Pure read: cannot mutate anything.
    Read,
    /// Mutates the workspace but is reversible via the edit journal.
    Write,
    /// Irreversible or wide-reaching: needs explicit approval in most modes.
    Destructive,
}

#[derive(Debug)]
pub struct ToolOutput {
    /// The capped text the model actually sees.
    pub content: String,
    /// Present when the full output exceeded the cap and was spilled.
    pub evidence: Option<EvidenceRefMeta>,
    pub is_error: bool,
    /// Image payloads (mime, base64) the tool produced for the model to
    /// SEE — screenshots first among them. The runtime injects these as a
    /// synthetic user message after the tool result, because the wire
    /// shape that every provider honors is images in user-role messages.
    /// Empty in the overwhelmingly common case: images are expensive
    /// context and a tool must opt in deliberately.
    pub images: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct EvidenceRefMeta {
    pub id: i64,
    pub byte_len: usize,
    pub hash: String,
}

/// Everything a tool needs beyond its arguments. Owned handles so futures
/// stay `Send` across `.await` points.
pub struct ToolContext {
    pub cwd: PathBuf,
    pub session_id: String,
    pub turn_seq: i64,
    pub evidence: EvidenceStore,
    /// Provenance taint computed by the runtime (O7-06): untrusted content
    /// influenced this context, so knowledge persisted from it is
    /// attacker-derived until a human looks. NEVER model-influenced — the
    /// whole point is that the model cannot declare itself clean.
    /// Construction sites outside the agent runtime (tests, one-off CLI
    /// drivers) default false: no untrusted reads happened there.
    pub derived_from_untrusted: bool,
    /// Terminal/background process sessions (O8-08). SHARED per agent
    /// session through the runtime — a fresh manager per context would
    /// make terminal_open sessions invisible to the next terminal_read,
    /// which is precisely the orphan-with-extra-steps this surface
    /// exists to end. One-off drivers construct their own and never use
    /// the terminal tools.
    pub process_sessions: std::sync::Arc<crate::proc_session::manager::ProcessSessionManager>,
}

/// Explicit-secret path filter — the one restriction on otherwise-open
/// reads. Reading outside the workspace is legitimate development work
/// (registries, system files, reference checkouts), but credential material
/// is different: once read it enters the transcript, and the transcript
/// goes to the model provider. The list is deliberately narrow and
/// conservative — false positives cost a tool error, false negatives cost
/// a key.
///
/// Covered: ssh/gnupg/cloud-cli credential directories, `.env` files
/// anywhere, key material filenames, netrc/git-credentials, and opaline's
/// own config while keys may still sit in it plaintext (pre-O3-10).
pub fn is_secret_path(path: &std::path::Path) -> bool {
    let lower = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    // Credential directories, matched by path component so both home-rooted
    // and nested forms are caught.
    const SECRET_DIRS: &[&str] = &[
        "/.ssh/", "/.gnupg/", "/.aws/", "/.azure/", "/.kube/",
        "/.docker/", "/.config/gh/", "/.opaline/",
    ];
    for dir in SECRET_DIRS {
        if lower.contains(dir) {
            // .opaline holds session transcripts (already provider-bound)
            // alongside the config — only the config carries key material.
            if *dir == "/.opaline/" && !lower.ends_with("config.json") && !lower.contains("/.opaline/config") {
                continue;
            }
            if *dir == "/.docker/" && !lower.ends_with("config.json") {
                continue;
            }
            return true;
        }
    }

    // Secret-bearing files wherever they live.
    if name == ".env" || name.starts_with(".env.") {
        return true;
    }
    if matches!(name.as_str(), ".netrc" | ".git-credentials" | "credentials" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
    {
        return true;
    }
    false
}

impl ToolContext {
    /// Resolve a possibly-relative path against the workspace root.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let p = PathBuf::from(path);
        if p.is_absolute() {
            p
        } else {
            self.cwd.join(p)
        }
    }

    /// The workspace-write half of the restraint triangle: mutations stay
    /// inside the workspace. `..` traversal and absolute paths pointing
    /// elsewhere both count as escapes. Reads are unrestricted — the agent
    /// legitimately reads registries and system files; writes are not,
    /// because the workspace is the unit of isolation and rollback.
    /// Component-wise path resolution through the real filesystem — the fix
    /// for the `link/../pwn` escape. Lexical `..`-cancellation is only valid
    /// when the popped component is a REAL directory: where `link` is a
    /// symlink to /outside/child, the kernel resolves `link/../pwn` to
    /// /outside/pwn while lexical math calls it ws/pwn. This resolver
    /// canonicalizes every existing prefix before applying `..`, verifies
    /// the FINAL canonical target against the workspace root, and fails
    /// closed on anything it cannot prove:
    ///
    /// - `..` after a nonexistent component is rejected (ambiguous — the
    ///   missing directory could BE a symlink by open-time);
    /// - any component that exists per symlink_metadata but cannot be
    ///   canonicalized (dangling symlink) is rejected — a write through it
    ///   lands wherever the dead link points;
    /// - an unresolvable workspace root rejects everything.
    ///
    /// The caller MUST open the returned path, never the original string —
    /// checking one path and opening another is the classic TOCTOU shape
    /// even before symlinks enter the picture. Residual risk documented:
    /// a hostile local process racing symlink swaps between check and open
    /// is outside the threat model (the adversary here is model-generated
    /// paths, not a local attacker).
    pub fn resolve_confined(&self, path: &str) -> Result<PathBuf, String> {
        use std::path::Component;
        let canonical_root = std::fs::canonicalize(&self.cwd)
            .map_err(|e| format!("workspace root cannot be canonicalized: {e}"))?;
        let input = self.resolve(path);

        let mut resolved = PathBuf::new();
        let mut nonexistent_tail = false;
        for comp in input.components() {
            match comp {
                Component::Prefix(_) | Component::RootDir => {
                    resolved.push(comp.as_os_str());
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    if nonexistent_tail {
                        return Err(
                            "'..' after a nonexistent component is ambiguous traversal".into()
                        );
                    }
                    // Canonicalize BEFORE popping: the parent of a symlink is
                    // the parent of its target, not of the link name — the
                    // exact arithmetic the lexical check got wrong.
                    if resolved.symlink_metadata().is_ok() {
                        resolved = std::fs::canonicalize(&resolved)
                            .map_err(|e| format!("cannot canonicalize {}: {e}", resolved.display()))?;
                    }
                    if !resolved.pop() {
                        return Err("traversal above the filesystem root".into());
                    }
                }
                Component::Normal(name) => {
                    resolved.push(name);
                    if nonexistent_tail {
                        continue;
                    }
                    match std::fs::canonicalize(&resolved) {
                        Ok(canon) => resolved = canon,
                        Err(_) => {
                            if resolved.symlink_metadata().is_ok() {
                                // Exists but won't canonicalize — a dangling
                                // symlink. Writes through it land wherever the
                                // dead target points, and that destination is
                                // unverifiable by construction.
                                return Err(format!(
                                    "'{}' is a dangling or unresolvable link — target cannot be verified",
                                    resolved.display()
                                ));
                            }
                            // Genuine first nonexistent component: everything
                            // past here is purely lexical, and no symlinks can
                            // hide in names that do not exist yet.
                            nonexistent_tail = true;
                        }
                    }
                }
            }
        }

        // Final boundary verdict. The existing prefix of `resolved` is fully
        // canonical by construction and the tail is nonexistent-name lexical
        // appends, so starts_with is honest in both cases.
        if !resolved.starts_with(&canonical_root) {
            return Err(format!(
                "'{}' escapes the workspace — confined to the workspace root",
                path
            ));
        }
        Ok(resolved)
    }

    pub fn escapes_workspace(&self, path: &str) -> bool {
        let resolved = self.resolve(path);
        // Lexical normalization catches plain `..` traversal before any
        // filesystem access. It is necessary but not sufficient: a symlink
        // inside the workspace can point outside it while remaining
        // lexically inside, so existing paths are canonicalized below.
        let normalize = |p: &std::path::Path| {
            let mut out = std::path::PathBuf::new();
            for comp in p.components() {
                match comp {
                    std::path::Component::ParentDir => {
                        out.pop();
                    }
                    other => out.push(other.as_os_str()),
                }
            }
            out
        };
        let target = normalize(&resolved);
        let root = normalize(&self.cwd);
        if !target.starts_with(&root) {
            return true;
        }

        // Canonicalize the workspace root once. If even the root cannot be
        // canonicalized, fail closed for mutation: confinement cannot be
        // proven against a path the filesystem itself cannot resolve.
        let canonical_root = match std::fs::canonicalize(&self.cwd) {
            Ok(p) => p,
            Err(_) => return true,
        };

        // `canonicalize(target)` fails for not-yet-created files, which are
        // the common write_file case. Walk up to the nearest existing ancestor
        // and canonicalize THAT: this catches symlinked parent directories
        // (link-out/file.txt where link-out already exists) without requiring
        // the final file to exist. If no ancestor can be canonicalized, fail
        // closed rather than trusting a lexical path the filesystem disputes.
        let mut probe = target.clone();
        loop {
            match std::fs::canonicalize(&probe) {
                Ok(canonical_target) => return !canonical_target.starts_with(&canonical_root),
                Err(_) => {
                    if !probe.pop() {
                        return true;
                    }
                }
            }
        }
    }
}

#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn spec(&self) -> opaline_providers::ToolSpec;
    /// Classify a concrete call before it runs. Default: read-only.
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    /// Whether concurrent execution beside other calls of the same batch
    /// is side-effect-safe (O5-07). Permission risk and parallel safety
    /// are different questions: `task` is `Read`-classified because the
    /// delegation itself performs no direct action, yet it spawns an
    /// agent that writes — two of them in one poll both edit the
    /// workspace AND can collide on a time-derived child session id.
    /// Default preserves O1-11 behavior for honest reads; tools that
    /// mutate shared state despite a `Read` risk class override to false.
    fn parallel_safe(&self, args: &Value) -> bool {
        self.risk(args) == RiskClass::Read
    }
    /// Whether ANY invocation of this tool can mutate shared state (O5-12):
    /// workspace files, arbitrary command execution, rewrites of shared
    /// config/state files, or unsynchronized external resources. Writes to
    /// transactionally-synchronized stores (SQLite-backed evidence/memory,
    /// a mutex-serialized index cache) do NOT count — those are already
    /// safe under concurrency by their own construction. The default is
    /// `true` — fail-closed: an unaudited tool is treated as mutating, so
    /// a newly added tool can never silently widen the parallel-safe
    /// surface. Read-only tools override to `false` only after audit.
    /// Unlike `risk`/`parallel_safe` this takes no args — it answers the
    /// structural question "can this tool mutate at all", which is what
    /// subagent-toolset parallel-safety reasoning needs before any
    /// concrete call exists.
    fn can_mutate(&self) -> bool {
        true
    }
    /// Provenance class of this tool's RESULT content (O6-07): `Some(key)`
    /// means the output is attacker-controllable data — web pages, remote
    /// MCP server output — and the runtime wraps it in a nonce-delimited
    /// untrusted frame before it enters the transcript. The key is the
    /// user-facing origin identity (`browser_fetch`, or the MCP server
    /// name): `security.trusted_output_servers` in user config can clear
    /// individual origins explicitly. `None` — workspace-local tooling
    /// whose output the user already controls (files, cargo, shell).
    /// Honest boundary: a model curling a page through `shell` is not
    /// distinguished by this mechanism — outbound exfiltration control,
    /// not framing, is the real boundary there.
    fn untrusted_result_origin(&self) -> Option<&str> {
        None
    }
    /// Dynamic provenance (O7-06): some results are untrusted depending on
    /// WHAT was returned, not which tool returned it — a vault note is
    /// tainted or clean per-note. The implementation must decide from
    /// machine-written metadata (re-reading the stored provenance), never
    /// from the content's own claims about itself. Default false: most
    /// tools' provenance is fully described by the static origin.
    fn untrusted_output(&self, _args: &Value, _output: &ToolOutput) -> bool {
        false
    }
    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput>;
}

/// Strip the `\\?\` verbatim prefix Rust's canonicalize produces on
/// Windows. External tools — docker, kern, anything parsing `host:guest`
/// mount specs — do not understand verbatim paths, and the drive colon
/// inside them corrupts spec parsing downstream. Paths without the
/// prefix pass through unchanged.
pub fn strip_verbatim(p: &std::path::Path) -> std::path::PathBuf {
    let s = p.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(stripped)
    } else {
        p.to_path_buf()
    }
}

/// Apply the spillover discipline: small outputs pass through; oversized ones
/// land in the evidence index and the model gets the head plus a pointer.
pub fn cap_output(
    text: String,
    cap: usize,
    source: &str,
    ctx: &mut ToolContext,
    is_error: bool,
) -> ToolOutput {
    if text.len() <= cap {
        return ToolOutput { content: text, evidence: None, is_error, images: Vec::new() };
    }
    let evidence = ctx
        .evidence
        .insert(&ctx.session_id, ctx.turn_seq, source, &text)
        .ok()
        .map(|r| EvidenceRefMeta { id: r.id, byte_len: r.byte_len, hash: r.hash });

    // Middle truncation — the Freehand refinement: beginnings carry
    // structure (command echoes, headers, first errors), endings carry
    // conclusions (test summaries, final error lines), and the middle
    // is where bulk repetition lives. Head-only display used to throw
    // the conclusion away precisely when output was large enough to
    // matter. 60/40 split, both cuts on char boundaries.
    let head_cap = cap * 3 / 5;
    let tail_cap = cap - head_cap;
    let mut head_end = head_cap.min(text.len());
    while !text.is_char_boundary(head_end) && head_end > 0 {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(tail_cap);
    while !text.is_char_boundary(tail_start) && tail_start < text.len() {
        tail_start += 1;
    }
    let head = &text[..head_end];
    let tail = if tail_start > head_end { &text[tail_start..] } else { "" };
    let omitted = text.len().saturating_sub(head_end + (text.len() - tail_start));
    let note = match &evidence {
        Some(meta) => format!(
            "\n\n[…{omitted} bytes omitted here of {total} total. Full output is evidence #{id}. \
             Offsets are BYTES, not lines. To read what was omitted: evidence_fetch(id={id}, offset={mid_offset}). \
             To find specific content: evidence_search(query=\"...\")]\n\n",
            omitted = omitted,
            total = text.len(),
            id = meta.id,
            mid_offset = head_end,
        ),
        None => format!(
            "\n\n[…{omitted} bytes omitted of {total} total; evidence store unavailable]\n\n",
            omitted = omitted,
            total = text.len(),
        ),
    };
    ToolOutput { content: format!("{head}{note}{tail}"), evidence, is_error, images: Vec::new() }
}

pub fn error_output(message: impl Into<String>) -> ToolOutput {
    ToolOutput { content: message.into(), evidence: None, is_error: true , images: Vec::new() }
}

/// Serialize a `ToolOutput` into the single string a tool-result message
/// carries on the wire.
pub fn render(out: &ToolOutput) -> String {
    out.content.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx(root: &std::path::Path) -> ToolContext {
        let store = opaline_storage::Store::open_memory().expect("memory store");
        ToolContext {
            cwd: root.to_path_buf(),
            session_id: "test".into(),
            turn_seq: 0,
            evidence: opaline_storage::EvidenceStore::new(store),
            derived_from_untrusted: false,
            process_sessions: crate::proc_session::manager::ProcessSessionManager::detached(),
        }
    }

    #[test]
    fn lexical_escape_detection_catches_dotdot() {
        let cwd = if cfg!(windows) { PathBuf::from(r"C:\ws") } else { PathBuf::from("/ws") };
        let ctx_cwd = cwd.clone();
        let resolved = ctx_cwd.join("../outside.txt");
        let normalize = |p: &std::path::Path| {
            let mut out = std::path::PathBuf::new();
            for comp in p.components() {
                match comp {
                    std::path::Component::ParentDir => { out.pop(); }
                    other => out.push(other.as_os_str()),
                }
            }
            out
        };
        assert!(!normalize(&resolved).starts_with(normalize(&cwd)));
    }
    #[test]
    fn symlink_inside_workspace_pointing_outside_counts_as_escape() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let link = root.join("link-out");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside, &link).expect("symlink dir");
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(&outside, &link).expect("symlink dir");
        let ctx = test_ctx(&root);
        assert!(ctx.escapes_workspace("link-out/file.txt"), "symlink escape must be detected");
        assert!(!ctx.escapes_workspace("inside/file.txt"), "ordinary nested writes stay allowed");
    }

    fn link_fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        // ws/link -> outside/child — the shape behind the `link/../pwn`
        // escape: the kernel resolves `..` against the TARGET's parent,
        // lexical math resolves it against the link's parent.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(outside.join("child")).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(outside.join("child"), root.join("link")).expect("symlink dir");
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(outside.join("child"), root.join("link")).expect("symlink dir");
        (tmp, root, outside)
    }

    #[test]
    fn link_dotdot_traversal_is_denied() {
        // THE headline O3-05 case: `link/../pwn` lexically cancels to
        // ws/pwn while the kernel writes outside/pwn.
        let (_tmp, root, _outside) = link_fixture();
        let ctx = test_ctx(&root);
        let res = ctx.resolve_confined("link/../pwn");
        assert!(res.is_err(), "link/../pwn must be denied, got {:?}", res.map(|p| p.display().to_string()));
    }

    #[test]
    fn real_dir_dotdot_stays_allowed() {
        // `subdir/../file` through a REAL directory is honest arithmetic —
        // the fix must not regress ordinary writes into noise.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(root.join("subdir")).unwrap();
        let ctx = test_ctx(&root);
        let res = ctx.resolve_confined("subdir/../file.txt");
        assert!(res.is_ok(), "real-dir .. must stay allowed: {:?}", res.err());
    }

    #[test]
    fn dangling_symlink_is_denied() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(root.join("no-such-target"), root.join("dead")).expect("symlink");
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(root.join("no-such-target"), root.join("dead")).expect("symlink");
        let ctx = test_ctx(&root);
        assert!(ctx.resolve_confined("dead").is_err(), "dangling symlink targets are unverifiable");
        assert!(ctx.resolve_confined("dead/file.txt").is_err());
    }

    #[test]
    fn dotdot_after_nonexistent_component_is_denied() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let ctx = test_ctx(&root);
        assert!(ctx.resolve_confined("nosuch/../file.txt").is_err());
    }

    #[test]
    fn fresh_nonexistent_tail_is_allowed() {
        // write_file's common case: creating new/dir/file where nothing of
        // the tail exists yet. Nonexistent names cannot be symlinks.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let ctx = test_ctx(&root);
        let res = ctx.resolve_confined("new/dir/file.txt");
        assert!(res.is_ok(), "fresh tails must pass: {:?}", res.err());
    }

    #[test]
    fn secret_paths_are_flagged_and_ordinary_reads_are_not() {
        use std::path::Path;
        // credential material
        assert!(crate::framework::is_secret_path(Path::new("/home/u/.ssh/id_rsa")));
        assert!(crate::framework::is_secret_path(Path::new("C:/Users/u/.ssh/config")));
        assert!(crate::framework::is_secret_path(Path::new("/proj/.env")));
        assert!(crate::framework::is_secret_path(Path::new("/proj/.env.local")));
        assert!(crate::framework::is_secret_path(Path::new("/home/u/.aws/credentials")));
        assert!(crate::framework::is_secret_path(Path::new("/home/u/.netrc")));
        assert!(crate::framework::is_secret_path(Path::new("/x/id_ed25519")));
        assert!(crate::framework::is_secret_path(Path::new("/home/u/.opaline/config.json")));
        assert!(crate::framework::is_secret_path(Path::new("/home/u/.docker/config.json")));
        // ordinary development reads must not trip the filter — noise here
        // trains users to dismiss the boundary entirely
        assert!(!crate::framework::is_secret_path(Path::new("/proj/src/main.rs")));
        assert!(!crate::framework::is_secret_path(Path::new("/proj/.opaline/transcript-s1.json")));
        assert!(!crate::framework::is_secret_path(Path::new("/etc/passwd")));
        assert!(!crate::framework::is_secret_path(Path::new("/proj/environment.txt")));
    }

    #[test]
    fn plain_escape_is_denied() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let ctx = test_ctx(&root);
        assert!(ctx.resolve_confined("../outside.txt").is_err());
        assert!(ctx.resolve_confined("sub/../../outside.txt").is_err());
    }
}
