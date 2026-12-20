//! The transcript: display items, their rendering, and reconstruction of
//! history from persisted messages. The transcript is a view over the
//! database, never the source of truth.

use crate::markdown::{self, Block, Run};
use cpui::Ui;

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

pub fn render_item(ui: &mut Ui<'_>, item: &DisplayItem) {
    match item {
        DisplayItem::User { text, attachments } => {
            // Right-aligned bubble, a faint accent over the surface — the
            // chat idiom: mine on the right, the agent's plain on the left.
            let t = ui.theme();
            let bubble = t.surface.mix(t.accent, 0.22);
            ui.row().w_fill().justify_end().children(|ui| {
                ui.column().max_w(560).p(10).px(12).bg(bubble).rounded_lg().gap(6).children(|ui| {
                    if !text.is_empty() {
                        ui.text(text);
                    }
                    for att in attachments {
                        ui.row().gap(8).items_center().children(|ui| {
                            if let Some(thumb) = &att.thumb {
                                ui.image(thumb).size(96, 64).alt(att.file_name.as_str());
                            }
                            ui.column().children(|ui| {
                                ui.text(&att.file_name).text_sm();
                                ui.text(&att.note).muted().text_sm();
                            });
                        });
                    }
                });
            });
        }
        DisplayItem::Assistant { text, .. } => {
            let blocks = markdown::parse(text);
            ui.column().max_w(720).p(4).children(|ui| {
                for block in &blocks {
                    match block {
                        Block::Paragraph(runs) => {
                            ui.rich_text::<()>(|t| {
                                for run in runs {
                                    match run {
                                        Run::Text(s) => t.text(s),
                                        Run::Bold(s) => t.bold(s),
                                        Run::Italic(s) => t.italic(s),
                                        Run::Code(s) => t.code(s),
                                        Run::Link { text, .. } => t.text(text),
                                    };
                                }
                            });
                        }
                        Block::Code { text, .. } => {
                            ui.column().w_fill().p(8).bg_muted().rounded_md().children(|ui| {
                                ui.text(text).mono();
                            });
                        }
                    }
                }
            });
        }
        DisplayItem::Reasoning { text } => {
            ui.collapsible("рассуждения").children(|ui| {
                ui.text(text).muted().text_sm();
            });
        }
        DisplayItem::Tool { name, summary, status, preview } => {
            let (mark, label) = match status {
                ToolStatus::Running => ("…", "выполняется"),
                ToolStatus::Done => ("✓", "готово"),
                ToolStatus::Errored => ("✗", "ошибка"),
                ToolStatus::Denied => ("⊘", "запрещено"),
            };
            ui.row().gap(8).children(|ui| {
                ui.text(format_args!("{mark}")).muted();
                ui.rich_text::<()>(|t| {
                    t.bold(name.as_str());
                });
                if !summary.is_empty() {
                    ui.text(truncate(summary, 60)).muted().text_sm();
                }
                ui.text(label).muted().text_sm();
            });
            if !preview.is_empty() {
                ui.text(truncate(preview, 120)).muted().text_sm();
            }
        }
        DisplayItem::System { text } => {
            ui.row().w_fill().justify_center().children(|ui| {
                ui.text(text).muted().text_sm();
            });
        }
        DisplayItem::Todos { items } => {
            let done = items.iter().filter(|(_, st)| st == "completed").count();
            ui.collapsible(&format!("задачи — {done}/{}", items.len())).children(|ui| {
                for (content, status) in items {
                    let mark = match status.as_str() {
                        "completed" => "✓",
                        "in_progress" => "▸",
                        _ => "○",
                    };
                    ui.row().gap(8).children(|ui| {
                        ui.text(mark).muted();
                        if status == "in_progress" {
                            ui.rich_text::<()>(|t| {
                                t.bold(content.as_str());
                            });
                        } else {
                            ui.text(content).muted().text_sm();
                        }
                    });
                }
            });
        }
    }
}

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
