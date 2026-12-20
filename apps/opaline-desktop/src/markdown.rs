//! Minimal Markdown-to-runs conversion for assistant messages.
//!
//! Deliberately small: headings, bold, italic, inline code, fenced code
//! blocks, bullet lists, links. The framework's `rich_text` wants runs; full
//! CommonMark is a later refinement (a pulldown-cmark dependency is not
//! justified until the simple one demonstrably hurts).

/// One block of a message: paragraphs are runs; code blocks are verbatim
/// mono text rendered separately.
#[derive(Debug, Clone)]
pub enum Block {
    Paragraph(Vec<Run>),
    Code { language: String, text: String },
}

#[derive(Debug, Clone)]
pub enum Run {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
    Link { text: String, url: String },
}

pub fn parse(markdown: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut paragraph_lines: Vec<&str> = Vec::new();
    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_lines: Vec<&str> = Vec::new();

    let flush_paragraph = |blocks: &mut Vec<Block>, lines: &mut Vec<&str>| {
        if !lines.is_empty() {
            let joined = lines.join(" ");
            blocks.push(Block::Paragraph(parse_inline(&joined)));
            lines.clear();
        }
    };

    for line in markdown.lines() {
        if let Some(fence) = line.strip_prefix("```") {
            if in_code {
                blocks.push(Block::Code { language: code_lang.clone(), text: code_lines.join("\n") });
                code_lines.clear();
                code_lang.clear();
                in_code = false;
            } else {
                flush_paragraph(&mut blocks, &mut paragraph_lines);
                in_code = true;
                code_lang = fence.trim().to_string();
            }
            continue;
        }
        if in_code {
            code_lines.push(line);
            continue;
        }
        if line.trim().is_empty() {
            flush_paragraph(&mut blocks, &mut paragraph_lines);
            continue;
        }
        // Headings render as bold lead-ins without the hash — vault notes
        // are built on them, and a literal `#` in prose is the parser
        // admitting defeat, not a style.
        if line.starts_with('#') {
            let after = line.trim_start_matches('#');
            if let Some(text) = after.strip_prefix(' ') {
                flush_paragraph(&mut blocks, &mut paragraph_lines);
                blocks.push(Block::Paragraph(vec![Run::Bold(text.trim().to_string())]));
                continue;
            }
        }
        paragraph_lines.push(line);
    }
    if in_code {
        blocks.push(Block::Code { language: code_lang, text: code_lines.join("\n") });
    }
    flush_paragraph(&mut blocks, &mut paragraph_lines);
    blocks
}

/// Inline parsing: `code`, **bold**, *italic*, [text](url). Single pass,
/// no nesting — adequate for model output in practice.
fn parse_inline(text: &str) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        // Find the earliest special token.
        let positions: Vec<(usize, &str)> = ["`", "**", "*", "["]
            .iter()
            .filter_map(|tok| rest.find(tok).map(|p| (p, *tok)))
            .collect();
        let Some(&(pos, tok)) = positions.iter().min_by_key(|(p, _)| p) else {
            runs.push(Run::Text(rest.to_string()));
            break;
        };
        if pos > 0 {
            runs.push(Run::Text(rest[..pos].to_string()));
        }
        rest = &rest[pos..];
        match tok {
            "`" => {
                if let Some(end) = rest[1..].find('`') {
                    runs.push(Run::Code(rest[1..1 + end].to_string()));
                    rest = &rest[1 + end + 1..];
                } else {
                    runs.push(Run::Text(rest.to_string()));
                    break;
                }
            }
            "**" => {
                if let Some(end) = rest[2..].find("**") {
                    runs.push(Run::Bold(rest[2..2 + end].to_string()));
                    rest = &rest[2 + end + 2..];
                } else {
                    runs.push(Run::Text(rest.to_string()));
                    break;
                }
            }
            "*" => {
                if let Some(end) = rest[1..].find('*') {
                    if end > 0 {
                        runs.push(Run::Italic(rest[1..1 + end].to_string()));
                        rest = &rest[1 + end + 1..];
                    } else {
                        runs.push(Run::Text("*".into()));
                        rest = &rest[1..];
                    }
                } else {
                    runs.push(Run::Text(rest.to_string()));
                    break;
                }
            }
            "[" => {
                if let Some(close) = rest.find(']') {
                    let label = &rest[1..close];
                    if rest[close + 1..].starts_with('(') {
                        if let Some(pend) = rest[close + 2..].find(')') {
                            let url = &rest[close + 2..close + 2 + pend];
                            runs.push(Run::Link { text: label.to_string(), url: url.to_string() });
                            rest = &rest[close + 2 + pend + 1..];
                            continue;
                        }
                    }
                    runs.push(Run::Text(rest[..=close].to_string()));
                    rest = &rest[close + 1..];
                } else {
                    runs.push(Run::Text(rest.to_string()));
                    break;
                }
            }
            _ => unreachable!(),
        }
    }
    if runs.is_empty() {
        runs.push(Run::Text(String::new()));
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_code_blocks_from_paragraphs() {
        let blocks = parse("hello **bold**\n\n```rust\nfn main() {}\n```\n\ntail");
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[1], Block::Code { language, .. } if language == "rust"));
    }

    #[test]
    fn inline_runs() {
        let runs = parse_inline("use `cargo test` and **carefully** please");
        assert!(runs.iter().any(|r| matches!(r, Run::Code(c) if c == "cargo test")));
        assert!(runs.iter().any(|r| matches!(r, Run::Bold(b) if b == "carefully")));
    }

    #[test]
    fn unclosed_tokens_degrade_to_text() {
        let runs = parse_inline("a `broken thing");
        assert!(runs.iter().any(|r| matches!(r, Run::Text(_))));
    }
}
