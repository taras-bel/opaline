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
    Assistant { text: String, done: bool },
    Reasoning { text: String },
    Tool { name: String, summary: String, status: ToolStatus, preview: String },
    System { text: String },
    /// The agent's working task list — one updatable item per transcript,
    /// not a log: the list IS the state. (content, status) pairs straight
    /// from the store payload.
    Todos { items: Vec<(String, String)> },
}

pub use crate::transcript_view::render_item;

/// Rebuild one persisted message into display items. Tool rows are marked
/// done — history only knows finished outcomes.
pub fn append_historical(items: &mut Vec<DisplayItem>, message: &opaline_providers::Message) {
    use opaline_providers::{Part, Role};
    let text_of = |parts: &[Part]| -> String {
        parts
            .iter()
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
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
                items.push(DisplayItem::Assistant { text, done: true });
            }
            for part in &message.parts {
                if let Part::ToolCall { name, arguments, .. } = part {
                    items.push(DisplayItem::Tool {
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
    if let Some(path) = args.get("path").and_then(serde_json::Value::as_str) {
        return path.to_string();
    }
    serde_json::to_string(args).unwrap_or_default().chars().take(80).collect()
}
