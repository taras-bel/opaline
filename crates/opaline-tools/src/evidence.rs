//! Evidence tools: the model's deliberate retrieval path into spilled
//! outputs. `evidence_fetch` pulls a byte window of one blob;
//! `evidence_search` BM25-searches the session's evidence index.

use crate::framework::{cap_output, error_output, Tool, ToolContext, ToolOutput, SEARCH_CAP};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};

pub struct EvidenceFetch;

#[async_trait::async_trait]
impl Tool for EvidenceFetch {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "evidence_fetch"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Retrieve a byte window of a stored evidence blob by id. Use after a tool \
                 reports truncated output or after evidence_search finds a relevant blob."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "Evidence id from a truncation notice or search hit"},
                    "offset": {"type": "integer", "default": 0},
                    "limit": {"type": "integer", "default": 8192}
                },
                "required": ["id"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(id) = args.get("id").and_then(Value::as_i64) else {
            return Ok(error_output("missing required argument: id"));
        };
        // Model-supplied numbers are adversarial input: `as usize` on a
        // 64-bit u64 is identity here but the offset+len addition below can
        // still overflow into a wrap (u64::MAX offsets are one hallucinated
        // argument away), and an unbounded limit is an unbounded blob read.
        // Saturating end keeps the header honest even at the extremes; the
        // limit cap matches the largest cap this layer otherwise enforces.
        const MAX_FETCH_LIMIT: u64 = 256 * 1024;
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(8192)
            .min(MAX_FETCH_LIMIT) as usize;
        match ctx.evidence.fetch_for_session(&ctx.session_id, id, offset, limit) {
            Ok(opaline_storage::evidence::EvidenceFetch::Found(text)) => Ok(cap_output(
                format!("[evidence #{id} bytes {offset}..{}]\n{text}", offset.saturating_add(text.len())),
                SEARCH_CAP,
                &format!("evidence_fetch:{id}"),
                ctx,
                false,
            )),
            // Missing covers never-existed and foreign alike — one face,
            // because existence across the session boundary is not the
            // model's business. Evicted is the honest dead end: the row
            // was real, retention took it, guessing is over.
            Ok(opaline_storage::evidence::EvidenceFetch::Missing) => {
                Ok(error_output(format!("no evidence with id {id} in this session")))
            }
            Ok(opaline_storage::evidence::EvidenceFetch::Evicted) => Ok(error_output(format!(
                "evidence #{id} was evicted by retention — the bytes are gone for good; re-derive them from the original tool if it is rerunnable"
            ))),
            Err(e) => Ok(error_output(format!("evidence fetch failed: {e}"))),
        }
    }
}

pub struct EvidenceSearch;

#[async_trait::async_trait]
impl Tool for EvidenceSearch {
    /// Audited read-only (O5-12): no invocation of this tool mutates the
    /// workspace, runs commands, or rewrites shared state outside
    /// concurrency-safe synchronized stores.
    fn can_mutate(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        "evidence_search"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "BM25-search this session's spilled tool outputs. Returns ranked hits with \
                 snippets; follow up with evidence_fetch on promising ids."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "max_results": {"type": "integer", "default": 10}
                },
                "required": ["query"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(query) = args.get("query").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: query"));
        };
        let max_results = args.get("max_results").and_then(Value::as_u64).unwrap_or(10) as usize;
        match ctx.evidence.search(&ctx.session_id, query, max_results) {
            Ok(hits) if hits.is_empty() => Ok(ToolOutput {
                content: format!("no evidence matches '{query}'"),
                evidence: None,
                is_error: false,
                        images: Vec::new(),
        }),
            Ok(hits) => {
                let lines: Vec<String> = hits
                    .iter()
                    .map(|h| format!("#{} ({} bytes, {}) — {}", h.id, h.byte_len, h.source, h.snippet))
                    .collect();
                Ok(cap_output(
                    format!("{} hit(s)\n{}", hits.len(), lines.join("\n")),
                    SEARCH_CAP,
                    &format!("evidence_search:{query}"),
                    ctx,
                    false,
                ))
            }
            Err(e) => Ok(error_output(format!("evidence search failed: {e}"))),
        }
    }
}
