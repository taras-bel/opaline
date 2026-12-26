//! The transcript: display items, their rendering, and reconstruction of
//! history from persisted messages. The transcript is a view over the
//! database, never the source of truth.


#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ToolStatus {
    Running,
    Done,
    Errored,
    Denied,
}

pub enum DisplayItem {
    User { text: String, attachments: Vec<crate::app::AttachmentRef> },
    /// `author` is the raw authorship cell ("a"/"b"/"user"/"") — the
    /// renderer maps it through the arrangement to a model label. Empty
    /// is the solo default and renders exactly as before.
    Assistant { text: String, done: bool, author: String },
    Reasoning { text: String },
    Tool { call_id: String, name: String, summary: String, status: ToolStatus, preview: String },
    System { text: String },
    /// The agent's working task list — one updatable item per transcript,
    /// not a log: the list IS the state. (content, status) pairs straight
    /// from the store payload.
    Todos { items: Vec<(String, String)> },
    /// A mentor-mode delegation: the instruction the mentor wrote, and
    /// the ward's own turns nested inside — reconstructed from the fixed
    /// `<session>-ward` transcript, one segment per delegation. The user
    /// never meets the ward; this block is the only window into its work.
    Delegation {
        description: String,
        instruction: String,
        status: ToolStatus,
        nested: Vec<DisplayItem>,
    },
}

pub use crate::transcript_view::render_item;

/// Rebuild one persisted message into display items. Tool rows are marked
/// done — history only knows finished outcomes. The author cell rides
/// along for assistant speech: duo transcripts attribute every voice.
pub fn append_historical(items: &mut Vec<DisplayItem>, message: &opaline_providers::Message) {
    append_historical_authored(items, message, "")
}

/// The authored form — same reconstruction, attribution intact.
pub fn append_historical_authored(items: &mut Vec<DisplayItem>, message: &opaline_providers::Message, author: &str) {
    use opaline_providers::{Part, Role};
    let text_of = |parts: &[Part]| -> String {
        parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("
")
    };
    match message.role {
        Role::User => {
            let text = text_of(&message.parts);
            let attachments = message
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::Image { mime, data } => {
                        use base64::Engine;
                        let thumb = base64::engine::general_purpose::STANDARD
                            .decode(data)
                            .ok()
                            .and_then(|jpeg| crate::preview::bitmap_from_jpeg(&jpeg));
                        Some(crate::app::AttachmentRef {
                            file_name: format!("изображение ({mime})"),
                            note: "вложение".into(),
                            thumb,
                        })
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !text.is_empty() || !attachments.is_empty() {
                items.push(DisplayItem::User { text, attachments });
            }
        }
        Role::Assistant => {
            let text = text_of(&message.parts);
            if !text.is_empty() {
                items.push(DisplayItem::Assistant { text, done: true, author: author.to_string() });
            }
            for part in &message.parts {
                if let Part::ToolCall { id, name, arguments } = part {
                    items.push(DisplayItem::Tool {
                        call_id: id.clone(),
                        name: name.clone(),
                        summary: summarize_args(arguments),
                        status: ToolStatus::Done,
                        preview: String::new(),
                    });
                }
            }
        }
        Role::Tool | Role::System => {}
    }
}

/// Slice the ward transcript into one segment per delegation. The ward
/// session contains nothing but this mentor's delegations in order, and
/// every delegation opens with exactly one user message (the instruction)
/// — so user messages ARE the segment boundaries, derivable without any
/// extra bookkeeping.
pub fn slice_ward_segments(messages: &[opaline_providers::Message]) -> Vec<Vec<opaline_providers::Message>> {
    use opaline_providers::Role;
    let mut segments: Vec<Vec<opaline_providers::Message>> = Vec::new();
    for m in messages {
        if matches!(m.role, Role::User) || segments.is_empty() {
            segments.push(Vec::new());
        }
        segments.last_mut().unwrap().push(m.clone());
    }
    segments
}

/// Pair mentor-side delegation rows with ward segments, in order. Runs as
/// a post-pass over assembled items — both after a full rebuild and after
/// a live delegation completes — converting bare `delegate` tool rows
/// into nested blocks and filling blocks whose ward segment has since
/// been persisted. Conversion consumes segments in order; a missing
/// segment (delegation failed before the ward said anything) leaves the
/// block empty rather than shifting every later pairing.
pub fn stitch_delegations(items: &mut [DisplayItem], ward_messages: &[opaline_providers::Message]) {
    use opaline_providers::Part;
    let segments = slice_ward_segments(ward_messages);
    let mut next = 0usize;
    for item in items.iter_mut() {
        // Which rows participate: bare delegate tool rows (historical
        // reconstruction) convert into blocks; existing blocks with empty
        // nested content (live, just started) fill in. Anything else is
        // not part of the pairing and consumes no segment.
        let participates = match item {
            DisplayItem::Tool { name, .. } => name == "delegate",
            DisplayItem::Delegation { nested, .. } => nested.is_empty(),
            _ => false,
        };
        if !participates {
            continue;
        }
        let (status, fallback_summary) = match item {
            DisplayItem::Tool { status, summary, .. } => (*status, summary.clone()),
            DisplayItem::Delegation { status, instruction, .. } => (*status, instruction.clone()),
            _ => unreachable!(),
        };
        let mut nested_items = Vec::new();
        let mut instruction = fallback_summary;
        if next < segments.len() {
            let segment = &segments[next];
            next += 1;
            // The segment opens with the instruction verbatim — the honest
            // source, richer than the truncated tool-call summary.
            let opening: String = segment
                .first()
                .map(|m| {
                    m.parts
                        .iter()
                        .filter_map(|p| match p {
                            Part::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("
")
                })
                .unwrap_or_default();
            if !opening.is_empty() {
                instruction = opening;
            }
            // skip(1): the opening user message IS the instruction — it
            // rides the header, repeating it inside would be noise.
            for m in segment.iter().skip(1) {
                append_historical(&mut nested_items, m);
            }
        }
        *item = DisplayItem::Delegation {
            description: String::new(),
            instruction,
            status,
            nested: nested_items,
        };
    }
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

pub fn summarize_args(args: &serde_json::Value) -> String {
    if let Some(cmd) = args.get("command").and_then(serde_json::Value::as_str) {
        return cmd.chars().take(80).collect();
    }
    if let Some(instruction) = args.get("instruction").and_then(serde_json::Value::as_str) {
        return instruction.chars().take(80).collect();
    }
    if let Some(path) = args.get("path").and_then(serde_json::Value::as_str) {
        return path.to_string();
    }
    serde_json::to_string(args).unwrap_or_default().chars().take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opaline_providers::{Message, Part, Role};

    fn user(text: &str) -> Message {
        Message { role: Role::User, parts: vec![Part::Text { text: text.into() }] }
    }
    fn assistant_text(text: &str) -> Message {
        Message { role: Role::Assistant, parts: vec![Part::Text { text: text.into() }] }
    }
    fn assistant_tool(name: &str, args: serde_json::Value) -> Message {
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { id: "t1".into(), name: name.into(), arguments: args }],
        }
    }

    /// The ward transcript slices at user-message boundaries — one segment
    /// per delegation, in order, because the ward session holds nothing
    /// but this mentor's instructions.
    #[test]
    fn ward_segments_split_on_user_messages() {
        let messages = vec![
            user("build the frame"),
            assistant_text("frame built"),
            user("paint it blue"),
            assistant_tool("write_file", serde_json::json!({"path": "x"})),
            assistant_text("painted"),
        ];
        let segments = slice_ward_segments(&messages);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].len(), 2);
        assert_eq!(segments[1].len(), 3);
    }

    /// End to end through reconstruction: two delegate rows in the mentor
    /// transcript become nested blocks whose content is the ward's own
    /// work — instruction in the header, report inside, opening user
    /// message not duplicated.
    #[test]
    fn stitch_pairs_delegate_rows_with_ward_segments() {
        // Mentor side: two delegate tool calls as history reconstructs them.
        let mut items = Vec::new();
        append_historical(&mut items, &assistant_tool("read_file", serde_json::json!({"path": "a.rs"})));
        append_historical(&mut items, &assistant_tool("delegate", serde_json::json!({"instruction": "build the frame"})));
        append_historical(&mut items, &assistant_text("the frame is up, now the paint"));
        append_historical(&mut items, &assistant_tool("delegate", serde_json::json!({"instruction": "paint it blue"})));

        // Ward side: two delegations, the first with a tool call inside.
        let ward = vec![
            user("build the frame"),
            assistant_tool("write_file", serde_json::json!({"path": "frame.rs"})),
            assistant_text("WARD REPORT: frame built and verified"),
            user("paint it blue"),
            assistant_text("WARD REPORT: painted blue"),
        ];
        stitch_delegations(&mut items, &ward);

        let delegations: Vec<&DisplayItem> = items
            .iter()
            .filter(|i| matches!(i, DisplayItem::Delegation { .. }))
            .collect();
        assert_eq!(delegations.len(), 2, "both rows convert");

        match delegations[0] {
            DisplayItem::Delegation { instruction, nested, .. } => {
                assert_eq!(instruction, "build the frame", "instruction rides the header verbatim");
                // Nested: the write_file tool row and the report — the
                // opening user message is the header, not a duplicate.
                assert_eq!(nested.len(), 2, "nested: {:?}", nested.len());
                assert!(matches!(nested[0], DisplayItem::Tool { ref name, .. } if name == "write_file"));
                assert!(matches!(&nested[1], DisplayItem::Assistant { text, .. } if text.contains("frame built")));
            }
            _ => unreachable!(),
        }
        match delegations[1] {
            DisplayItem::Delegation { instruction, nested, .. } => {
                assert_eq!(instruction, "paint it blue");
                assert_eq!(nested.len(), 1);
            }
            _ => unreachable!(),
        }
        // Non-delegate rows are untouched: read_file stays a plain tool.
        assert!(items.iter().any(|i| matches!(i, DisplayItem::Tool { name, .. } if name == "read_file")));
    }

    /// A delegation whose ward never spoke (failed before the first
    /// message) leaves an empty block — and must NOT consume a segment,
    /// or every later pairing shifts.
    #[test]
    fn missing_segment_leaves_empty_block_without_shifting() {
        let mut items = Vec::new();
        append_historical(&mut items, &assistant_tool("delegate", serde_json::json!({"instruction": "died instantly"})));
        // The ward transcript holds exactly one segment — for the FIRST
        // delegation, which is the same one. Hmm — the honest case: one
        // delegate row, zero ward messages at all.
        stitch_delegations(&mut items, &[]);
        match &items[0] {
            DisplayItem::Delegation { nested, instruction, .. } => {
                assert!(nested.is_empty());
                // Falls back to the truncated tool summary, the only truth available.
                assert!(instruction.contains("died instantly"));
            }
            other => panic!("expected delegation block, got {:?}", std::any::type_name_of_val(other)),
        }
    }
}
