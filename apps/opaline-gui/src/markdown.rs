//! Minimal block-level Markdown for assistant messages.
//!
//! Supports headings, paragraphs, bullets, block quotes, horizontal rules and
//! fenced code blocks (rendered with the syntax highlighter). Inline emphasis
//! is not styled yet: markers are stripped for bold/italic and inline code is
//! kept as text, so nothing is lost while the renderer stays small.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading(u8, String),
    Paragraph(String),
    Bullet(String),
    Quote(String),
    Code { lang: String, text: String },
    Rule,
}

/// Remove `**bold**`, `__bold__` and `*italic*` markers (content kept).
/// Underscores are left alone: `snake_case` identifiers are far more common in
/// agent output than `_italic_`.
fn strip_emphasis(s: &str) -> String {
    s.replace("**", "").replace("__", "").replace('*', "")
}

/// Parse a markdown document into blocks.
pub fn parse(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut code: Option<(String, Vec<String>)> = None;

    let flush = |para: &mut Vec<String>, blocks: &mut Vec<Block>| {
        if !para.is_empty() {
            blocks.push(Block::Paragraph(strip_emphasis(&para.join(" "))));
            para.clear();
        }
    };

    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if let Some((lang, lines)) = code.as_mut() {
            if trimmed.starts_with("```") {
                blocks.push(Block::Code {
                    lang: std::mem::take(lang),
                    text: lines.join("\n"),
                });
                code = None;
            } else {
                lines.push(line.to_string());
            }
            continue;
        }
        if trimmed.starts_with("```") {
            flush(&mut para, &mut blocks);
            let lang = trimmed.trim_start_matches('`').trim().to_string();
            code = Some((lang, Vec::new()));
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut para, &mut blocks);
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Heading(
                hashes as u8,
                strip_emphasis(trimmed[hashes..].trim()),
            ));
            continue;
        }
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Rule);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Bullet(strip_emphasis(rest)));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("> ") {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Quote(strip_emphasis(rest)));
            continue;
        }
        para.push(line.to_string());
    }
    // An unclosed fence shows everything that followed as code.
    if let Some((lang, lines)) = code {
        blocks.push(Block::Code { lang, text: lines.join("\n") });
    }
    flush(&mut para, &mut blocks);
    blocks
}

/// Render parsed markdown inside a message.
pub fn markdown_ui(ui: &mut egui::Ui, text: &str) {
    for block in parse(text) {
        match block {
            Block::Heading(level, t) => {
                let size = match level {
                    1 => 20.0,
                    2 => 17.0,
                    _ => 15.0,
                };
                ui.add(egui::Label::new(egui::RichText::new(t).size(size).strong()));
            }
            Block::Paragraph(t) => {
                ui.label(t);
            }
            Block::Bullet(t) => {
                ui.horizontal(|ui| {
                    ui.label("•");
                    ui.label(t);
                });
            }
            Block::Quote(t) => {
                ui.horizontal(|ui| {
                    ui.visuals_mut().override_text_color = Some(crate::app::MUTED);
                    // ASCII marker: the default font has no box-drawing glyph.
                    ui.label(">");
                    ui.label(egui::RichText::new(t).italics());
                });
            }
            Block::Code { lang, text } => {
                egui::Frame::new()
                    .fill(ui.visuals().extreme_bg_color)
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        let fake = fake_name(&lang);
                        crate::app::highlighted_text(ui, &fake, &text);
                    });
            }
            Block::Rule => {
                ui.separator();
            }
        }
        ui.add_space(2.0);
    }
}

/// Map a fence language to an extension the highlighter understands.
fn fake_name(lang: &str) -> String {
    let ext = match lang.to_ascii_lowercase().as_str() {
        "rust" | "rs" => "rs",
        "python" | "py" => "py",
        "json" | "jsonl" => "json",
        "toml" => "toml",
        "ts" | "typescript" | "js" | "javascript" | "tsx" | "jsx" => "ts",
        "md" | "markdown" => "md",
        "c" => "c",
        "cpp" | "c++" => "cpp",
        "cs" | "csharp" => "cs",
        "fs" | "fsharp" => "fs",
        "asm" | "assembly" => "asm",
        "sh" | "bash" | "shell" | "powershell" | "pwsh" => "sh",
        _ => "txt",
    };
    format!("block.{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_lists_quotes_rules() {
        let blocks = parse("# Title\n\n## Sub\n- one\n* two\n> quoted\n---\n");
        assert_eq!(
            blocks,
            vec![
                Block::Heading(1, "Title".into()),
                Block::Heading(2, "Sub".into()),
                Block::Bullet("one".into()),
                Block::Bullet("two".into()),
                Block::Quote("quoted".into()),
                Block::Rule,
            ]
        );
    }

    #[test]
    fn paragraphs_join_lines_until_blank() {
        let blocks = parse("first line\nsecond line\n\nnext paragraph");
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph("first line second line".into()),
                Block::Paragraph("next paragraph".into()),
            ]
        );
    }

    #[test]
    fn fenced_code_keeps_lines_and_lang() {
        let blocks = parse("before\n```rust\nfn main() {}\n\n// x\n```\nafter");
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph("before".into()),
                Block::Code {
                    lang: "rust".into(),
                    text: "fn main() {}\n\n// x".into()
                },
                Block::Paragraph("after".into()),
            ]
        );
    }

    #[test]
    fn unclosed_fence_consumes_the_rest() {
        let blocks = parse("text\n```py\nx = 1\ny = 2");
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph("text".into()),
                Block::Code { lang: "py".into(), text: "x = 1\ny = 2".into() },
            ]
        );
    }

    #[test]
    fn hash_without_space_is_not_a_heading() {
        let blocks = parse("#hashtag\n#nope");
        assert_eq!(blocks, vec![Block::Paragraph("#hashtag #nope".into())]);
    }

    #[test]
    fn emphasis_markers_are_stripped_not_dropped() {
        let blocks = parse("**bold** and *italic* text");
        assert_eq!(blocks, vec![Block::Paragraph("bold and italic text".into())]);
    }

    #[test]
    fn empty_input_is_no_blocks() {
        assert!(parse("").is_empty());
        assert!(parse("\n\n\n").is_empty());
    }

    #[test]
    fn fence_language_maps_to_highlighter_extension() {
        assert_eq!(fake_name("rust"), "block.rs");
        assert_eq!(fake_name("JSON"), "block.json");
        assert_eq!(fake_name("unknown"), "block.txt");
    }
}
