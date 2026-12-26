//! How transcript items look. Data and history reconstruction live in
//! transcript.rs; this is only the rendering, so the visual language can
//! change without touching what the transcript means.

use crate::markdown;
use crate::theme::tokens;
use crate::transcript::{truncate, DisplayItem, ToolStatus};
use cpui::{IconName, Ui};

pub fn render_item(ui: &mut Ui<'_>, item: &DisplayItem) {
    let tk = tokens(ui);
    let t = ui.theme();
    match item {
        DisplayItem::User { text, attachments } => {
            // Mine on the right in a soft bubble, the agent's plain on the
            // canvas — the chat idiom every reference shares.
            ui.row().w_fill().justify_end().pt(10).children(|ui| {
                ui.column().max_w(600).px(14).py(10).bg(tk.bubble).rounded(16).gap(8).children(|ui| {
                    if !text.is_empty() {
                        ui.text(text).line_height(22).selectable();
                    }
                    for att in attachments {
                        ui.row().gap(10).items_center().children(|ui| {
                            if let Some(thumb) = &att.thumb {
                                ui.image(thumb).size(96, 64).alt(att.file_name.as_str());
                            } else {
                                ui.icon(IconName::File).size(18).text_color(t.muted_foreground);
                            }
                            ui.column().children(|ui| {
                                ui.text(&att.file_name).text_sm().font_medium();
                                ui.text(&att.note).text_size(12).text_color(tk.faint);
                            });
                        });
                    }
                });
            });
        }
        DisplayItem::Assistant { text, author, .. } => {
            ui.column().w_fill().pt(4).children(|ui| {
                // Duo attribution: the voice's name rides above its words,
                // small and tinted by chair — in solo the label is empty
                // and the layout is pixel-identical to before.
                if !author.is_empty() {
                    ui.row().gap(6).pb(2).items_center().children(|ui| {
                        ui.text(author).text_size(11).text_color(tk.faint).font_medium();
                    });
                }
                if let Some(url) = markdown::render(ui, text) {
                    markdown::open_url(&url);
                }
            });
        }
        DisplayItem::Reasoning { text } => {
            ui.column().w_fill().children(|ui| {
                ui.collapsible("Размышления").children(|ui| {
                    ui.row().w_fill().gap(10).children(|ui| {
                        ui.column().w(2).h_fill().bg(t.border_strong).rounded(1).children(|_| {});
                        ui.text(text)
                            .text_sm()
                            .text_color(t.muted_foreground)
                            .line_height(20)
                            .selectable();
                    });
                });
            });
        }
        DisplayItem::Tool { name, summary, status, preview, .. } => tool_row(ui, name, summary, *status, preview),
        DisplayItem::Delegation { instruction, status, nested, .. } => delegation_block(ui, instruction, *status, nested),
        DisplayItem::System { text } => {
            // A divider with the note in the middle: session boundaries and
            // interruptions are structure, not conversation.
            ui.row().w_fill().gap(12).py(6).items_center().children(|ui| {
                ui.column().w_fill().h(1).bg(t.border).children(|_| {});
                ui.text(text).text_size(12).text_color(tk.faint);
                ui.column().w_fill().h(1).bg(t.border).children(|_| {});
            });
        }
        DisplayItem::Todos { items } => todos_card(ui, items),
    }
}

/// Which icon a tool wears — recognizable at a glance in a long run.
pub fn tool_icon(name: &str) -> IconName {
    let n = name.to_ascii_lowercase();
    if n.contains("shell") || n.contains("container") {
        IconName::Terminal
    } else if n.contains("write") || n.contains("edit") {
        IconName::Edit
    } else if n.contains("read") || n.contains("list_dir") || n.contains("file") {
        IconName::FileText
    } else if n.contains("grep") || n.contains("search") || n.contains("glob") || n.contains("code_") {
        IconName::Search
    } else if n.contains("browser") || n.contains("fetch") || n.contains("web") {
        IconName::Globe
    } else if n.contains("memory") || n.contains("vault") || n.contains("skill") {
        IconName::Lightbulb
    } else if n.contains("todo") {
        IconName::Checklist
    } else if n.contains("task") || n.contains("agent") {
        IconName::Users
    } else if n.contains("evidence") {
        IconName::Layers
    } else {
        IconName::Wrench
    }
}

/// One tool call: icon, name, what it touched, state at the end of the row.
/// Errors open their output under the row — a failure you have to click to
/// see is a failure you miss.
fn tool_row(ui: &mut Ui<'_>, name: &str, summary: &str, status: ToolStatus, preview: &str) {
    let tk = tokens(ui);
    let t = ui.theme();
    let failed = matches!(status, ToolStatus::Errored | ToolStatus::Denied);
    ui.column().w_fill().gap(4).children(|ui| {
        ui.row()
            .w_fill()
            .gap(10)
            .px(10)
            .py(6)
            .rounded(8)
            .items_center()
            .hover(|s| s.bg(tk.hover))
            .children(|ui| {
                let icon_color = if failed { tk.danger } else { t.muted_foreground };
                ui.icon(tool_icon(name)).size(15).text_color(icon_color);
                ui.text(name).text_sm().font_medium();
                if !summary.is_empty() {
                    ui.text(truncate(summary, 90)).mono().text_size(12).text_color(tk.faint).truncate();
                }
                ui.spacer();
                match status {
                    ToolStatus::Running => {
                        ui.spinner().size(13);
                        ui.text("выполняется").text_size(12).text_color(tk.faint);
                    }
                    ToolStatus::Done => {
                        ui.icon(IconName::Check).size(14).text_color(tk.success);
                    }
                    ToolStatus::Errored => {
                        ui.text("ошибка").text_size(12).text_color(tk.danger);
                        ui.icon(IconName::Close).size(14).text_color(tk.danger);
                    }
                    ToolStatus::Denied => {
                        ui.text("запрещено").text_size(12).text_color(tk.warning);
                        ui.icon(IconName::Ban).size(14).text_color(tk.warning);
                    }
                }
            });
        if !preview.is_empty() {
            if failed {
                ui.row().w_fill().pl(34).children(|ui| {
                    ui.column()
                        .w_fill()
                        .px(12)
                        .py(8)
                        .rounded(8)
                        .bg(tk.danger.alpha(0.08))
                        .border(1, tk.danger.alpha(0.25))
                        .children(|ui| {
                            ui.text(truncate(preview, 600)).mono().text_size(12).line_height(18).selectable();
                        });
                });
            } else {
                ui.row().w_fill().pl(36).children(|ui| {
                    ui.text(truncate(preview, 140)).text_size(12).text_color(tk.faint).truncate();
                });
            }
        }
    });
}

/// A mentor-mode delegation: the row reads as a tool call — icon, what
/// the ward was asked, status — and opening it reveals the ward's own
/// turns nested under a rail. The user never meets the ward anywhere
/// else; this block is the entire window into what the hands did.
fn delegation_block(ui: &mut Ui<'_>, instruction: &str, status: ToolStatus, nested: &[DisplayItem]) {
    let tk = tokens(ui);
    let t = ui.theme();
    let failed = matches!(status, ToolStatus::Errored | ToolStatus::Denied);
    ui.column().w_fill().gap(4).children(|ui| {
        let header = format!("делегирование — {}", truncate(instruction.lines().next().unwrap_or(""), 70));
        ui.collapsible(&header).children(|ui| {
            ui.row().w_fill().gap(10).pl(8).children(|ui| {
                ui.column().w(2).h_fill().bg(t.border_strong).rounded(1).children(|_| {});
                ui.column().w_fill().gap(6).children(|ui| {
                    // The full instruction first — it is the mentor's own
                    // words, the contract the ward worked against.
                    ui.text(truncate(instruction, 800))
                        .text_sm()
                        .text_color(t.muted_foreground)
                        .line_height(20)
                        .selectable();
                    if nested.is_empty() {
                        let note = match status {
                            ToolStatus::Running => "подопечная работает…",
                            _ => "ходов подопечной не записано",
                        };
                        ui.text(note).text_size(12).text_color(tk.faint);
                    } else {
                        for item in nested {
                            render_item(ui, item);
                        }
                    }
                });
            });
        });
        // The status line rides under the header, same visual language as
        // tool rows — a running delegation must read as live at a glance.
        ui.row().w_fill().pl(28).gap(8).items_center().children(|ui| {
            let icon_color = if failed { tk.danger } else { t.muted_foreground };
            ui.icon(IconName::Users).size(14).text_color(icon_color);
            match status {
                ToolStatus::Running => {
                    ui.spinner().size(12);
                    ui.text("подопечная выполняет").text_size(12).text_color(tk.faint);
                }
                ToolStatus::Done => {
                    ui.icon(IconName::Check).size(13).text_color(tk.success);
                    ui.text(format!("{} — ходов: {}", "завершено", nested.len())).text_size(12).text_color(tk.faint);
                }
                ToolStatus::Errored => {
                    ui.icon(IconName::Close).size(13).text_color(tk.danger);
                    ui.text("делегация failed").text_size(12).text_color(tk.danger);
                }
                ToolStatus::Denied => {
                    ui.icon(IconName::Ban).size(13).text_color(tk.warning);
                    ui.text("запрещено").text_size(12).text_color(tk.warning);
                }
            }
        });
    });
}

/// The agent's plan as a card: progress plus the list, the current step
/// emphasized. State, not log — one card that updates in place.
fn todos_card(ui: &mut Ui<'_>, items: &[(String, String)]) {
    let tk = tokens(ui);
    let t = ui.theme();
    let done = items.iter().filter(|(_, st)| st == "completed").count();
    let total = items.len().max(1);
    ui.column()
        .w_fill()
        .p(14)
        .gap(10)
        .rounded(12)
        .bg(t.surface)
        .border(1, t.border)
        .children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.icon(IconName::Checklist).size(15).text_color(tk.accent);
                ui.text("План").text_sm().font_semibold();
                ui.spacer();
                ui.text(format!("{done} из {}", items.len()))
                    .text_size(12)
                    .text_color(tk.faint)
                    .tabular_nums(true);
            });
            ui.progress(done as f64 / total as f64).w_fill();
            ui.column().w_fill().gap(6).children(|ui| {
                for (content, status) in items {
                    ui.row().w_fill().gap(10).items_center().children(|ui| match status.as_str() {
                        "completed" => {
                            ui.icon(IconName::SquareCheck).size(15).text_color(tk.success);
                            ui.text(content).text_sm().text_color(tk.faint);
                        }
                        "in_progress" => {
                            ui.icon(IconName::ChevronRight).size(15).text_color(tk.accent);
                            ui.text(content).text_sm().font_medium();
                        }
                        _ => {
                            ui.icon(IconName::Circle).size(15).text_color(tk.faint);
                            ui.text(content).text_sm().text_color(t.muted_foreground);
                        }
                    });
                }
            });
        });
}

/// The "working" line under the last item while a turn runs.
pub fn working_indicator(ui: &mut Ui<'_>) {
    let tk = tokens(ui);
    ui.row().gap(10).px(10).py(6).items_center().children(|ui| {
        ui.spinner().size(14);
        ui.text("Работаю…").text_sm().text_color(tk.faint);
    });
}
