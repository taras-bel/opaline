//! A small, fast syntax highlighter for the editor view.
//!
//! Not a parser: a lexer per language family that knows comments,
//! strings, numbers, keywords, types and calls — what the eye uses to
//! navigate code. Block comments and multi-line strings carry state across
//! lines, so a file highlights correctly top to bottom. Highlighting runs
//! once per file version (the editor caches it), never per frame.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Keyword,
    String,
    Comment,
    Number,
    Type,
    Call,
    Punct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    CLike,
    Python,
    Shell,
    Toml,
    Json,
    Markdown,
    Html,
    Css,
    Plain,
}

pub fn lang_for(path: &str) -> Lang {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Lang::Rust,
        "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs" | "java" | "kt" | "go"
        | "swift" | "zig" | "dart" | "scala" => Lang::CLike,
        "py" | "pyi" => Lang::Python,
        "sh" | "bash" | "zsh" | "ps1" | "bat" | "cmd" => Lang::Shell,
        "toml" | "ini" | "cfg" | "yaml" | "yml" => Lang::Toml,
        "json" | "jsonc" => Lang::Json,
        "md" | "markdown" => Lang::Markdown,
        "html" | "htm" | "xml" | "svg" | "vue" => Lang::Html,
        "css" | "scss" | "less" => Lang::Css,
        _ => Lang::Plain,
    }
}

fn keywords(lang: Lang) -> &'static [&'static str] {
    match lang {
        Lang::Rust => &[
            "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn",
            "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self",
            "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "Some", "None", "Ok",
            "Err",
        ],
        Lang::CLike => &[
            "async", "await", "break", "case", "catch", "class", "const", "continue", "default", "delete", "do", "else",
            "enum", "export", "extends", "false", "finally", "for", "from", "function", "if", "import", "in", "instanceof",
            "interface", "let", "new", "null", "of", "return", "static", "super", "switch", "this", "throw", "true", "try",
            "type", "typeof", "undefined", "var", "void", "while", "yield", "int", "char", "float", "double", "bool",
            "struct", "public", "private", "protected", "package", "func", "go", "defer", "fn", "val", "fun", "nil",
        ],
        Lang::Python => &[
            "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except",
            "False", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "None", "nonlocal", "not",
            "or", "pass", "raise", "return", "True", "try", "while", "with", "yield", "self",
        ],
        Lang::Shell => &[
            "if", "then", "else", "elif", "fi", "for", "while", "do", "done", "case", "esac", "function", "in", "echo",
            "export", "local", "return", "set", "cd",
        ],
        Lang::Json | Lang::Toml => &["true", "false", "null"],
        _ => &[],
    }
}

/// Lexer state carried across lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Carry {
    #[default]
    None,
    BlockComment,
    /// Python triple-quoted string with its quote char.
    Triple(char),
    /// HTML comment `<!-- -->`.
    HtmlComment,
}

pub type Spans = Vec<(String, Kind)>;

/// Highlight a whole file into per-line spans.
pub fn highlight(text: &str, lang: Lang) -> Vec<Spans> {
    let mut carry = Carry::None;
    text.lines()
        .map(|line| {
            let (spans, next) = highlight_line(line, lang, carry);
            carry = next;
            spans
        })
        .collect()
}

fn push(spans: &mut Spans, s: &str, kind: Kind) {
    if s.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if last.1 == kind {
            last.0.push_str(s);
            return;
        }
    }
    spans.push((s.to_string(), kind));
}

pub fn highlight_line(line: &str, lang: Lang, carry: Carry) -> (Spans, Carry) {
    let mut spans: Spans = Vec::new();
    if lang == Lang::Plain {
        push(&mut spans, line, Kind::Plain);
        return (spans, Carry::None);
    }
    if lang == Lang::Markdown {
        let t = line.trim_start();
        let kind = if t.starts_with('#') {
            Kind::Keyword
        } else if t.starts_with("```") {
            Kind::Comment
        } else if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("> ") {
            Kind::Type
        } else {
            Kind::Plain
        };
        push(&mut spans, line, kind);
        return (spans, Carry::None);
    }
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let n = chars.len();
    let at = |i: usize| chars.get(i).map(|c| c.1);
    let byte = |i: usize| chars.get(i).map(|c| c.0).unwrap_or(line.len());
    let mut i = 0;
    let mut carry = carry;

    // Continue a construct opened on an earlier line.
    match carry {
        Carry::BlockComment => match line.find("*/") {
            Some(end) => {
                push(&mut spans, &line[..end + 2], Kind::Comment);
                i = chars.iter().position(|c| c.0 >= end + 2).unwrap_or(n);
                carry = Carry::None;
            }
            None => {
                push(&mut spans, line, Kind::Comment);
                return (spans, carry);
            }
        },
        Carry::HtmlComment => match line.find("-->") {
            Some(end) => {
                push(&mut spans, &line[..end + 3], Kind::Comment);
                i = chars.iter().position(|c| c.0 >= end + 3).unwrap_or(n);
                carry = Carry::None;
            }
            None => {
                push(&mut spans, line, Kind::Comment);
                return (spans, carry);
            }
        },
        Carry::Triple(q) => {
            let pat: String = std::iter::repeat(q).take(3).collect();
            match line.find(&pat) {
                Some(end) => {
                    push(&mut spans, &line[..end + 3], Kind::String);
                    i = chars.iter().position(|c| c.0 >= end + 3).unwrap_or(n);
                    carry = Carry::None;
                }
                None => {
                    push(&mut spans, line, Kind::String);
                    return (spans, carry);
                }
            }
        }
        Carry::None => {}
    }

    let line_comment: &[&str] = match lang {
        Lang::Rust | Lang::CLike | Lang::Json | Lang::Css => &["//"],
        Lang::Python | Lang::Shell | Lang::Toml => &["#"],
        _ => &[],
    };
    let block = matches!(lang, Lang::Rust | Lang::CLike | Lang::Css | Lang::Json);
    let kw = keywords(lang);

    while i < n {
        let c = at(i).unwrap();
        let rest = &line[byte(i)..];
        if line_comment.iter().any(|p| rest.starts_with(p)) {
            push(&mut spans, rest, Kind::Comment);
            break;
        }
        if block && rest.starts_with("/*") {
            match rest[2..].find("*/") {
                Some(end) => {
                    let stop = byte(i) + 2 + end + 2;
                    push(&mut spans, &line[byte(i)..stop], Kind::Comment);
                    i = chars.iter().position(|c| c.0 >= stop).unwrap_or(n);
                    continue;
                }
                None => {
                    push(&mut spans, rest, Kind::Comment);
                    return (spans, Carry::BlockComment);
                }
            }
        }
        if lang == Lang::Html && rest.starts_with("<!--") {
            match rest.find("-->") {
                Some(end) => {
                    let stop = byte(i) + end + 3;
                    push(&mut spans, &line[byte(i)..stop], Kind::Comment);
                    i = chars.iter().position(|c| c.0 >= stop).unwrap_or(n);
                    continue;
                }
                None => {
                    push(&mut spans, rest, Kind::Comment);
                    return (spans, Carry::HtmlComment);
                }
            }
        }
        if lang == Lang::Python && (rest.starts_with("\"\"\"") || rest.starts_with("'''")) {
            let q = c;
            let pat: String = std::iter::repeat(q).take(3).collect();
            match rest[3..].find(&pat) {
                Some(end) => {
                    let stop = byte(i) + 3 + end + 3;
                    push(&mut spans, &line[byte(i)..stop], Kind::String);
                    i = chars.iter().position(|c| c.0 >= stop).unwrap_or(n);
                    continue;
                }
                None => {
                    push(&mut spans, rest, Kind::String);
                    return (spans, Carry::Triple(q));
                }
            }
        }
        // Strings: '"', '`' everywhere; '\'' except Rust lifetimes.
        let is_quote = c == '"' || c == '`' || (c == '\'' && lang != Lang::Rust) || (c == '\'' && lang == Lang::Rust && at(i + 2) == Some('\''));
        if is_quote && lang != Lang::Markdown {
            let mut j = i + 1;
            while j < n {
                let d = at(j).unwrap();
                if d == '\\' {
                    j += 2;
                    continue;
                }
                if d == c {
                    break;
                }
                j += 1;
            }
            let stop = byte((j + 1).min(n));
            push(&mut spans, &line[byte(i)..stop], Kind::String);
            i = (j + 1).min(n);
            continue;
        }
        if c.is_ascii_digit() {
            let mut j = i;
            while j < n && at(j).map(|d| d.is_ascii_alphanumeric() || d == '.' || d == '_').unwrap_or(false) {
                j += 1;
            }
            push(&mut spans, &line[byte(i)..byte(j)], Kind::Number);
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' || (c == '-' && lang == Lang::Css) {
            let mut j = i;
            while j < n && at(j).map(|d| d.is_alphanumeric() || d == '_' || (d == '-' && matches!(lang, Lang::Css | Lang::Html))).unwrap_or(false) {
                j += 1;
            }
            let word = &line[byte(i)..byte(j)];
            let next_non_space = (j..n).map(|k| at(k).unwrap()).find(|d| !d.is_whitespace());
            let kind = if kw.contains(&word) {
                Kind::Keyword
            } else if lang == Lang::Html && i > 0 && matches!(at(i - 1), Some('<') | Some('/')) {
                Kind::Keyword
            } else if lang == Lang::Toml && spans.iter().all(|s| s.1 == Kind::Plain && s.0.trim().is_empty()) && next_non_space == Some('=') {
                Kind::Type
            } else if next_non_space == Some('(') || (lang == Lang::Rust && next_non_space == Some('!')) {
                Kind::Call
            } else if word.chars().next().map(|f| f.is_uppercase()).unwrap_or(false) {
                Kind::Type
            } else {
                Kind::Plain
            };
            push(&mut spans, word, kind);
            i = j;
            continue;
        }
        let kind = if "{}[]()<>;,.:=+-*/%&|!?^~@#$".contains(c) { Kind::Punct } else { Kind::Plain };
        push(&mut spans, &line[byte(i)..byte(i + 1)], kind);
        i += 1;
    }
    (spans, carry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(line: &str, lang: Lang) -> Vec<(String, Kind)> {
        highlight_line(line, lang, Carry::None).0
    }

    #[test]
    fn rust_basics() {
        let s = kinds("pub fn main() { let x = \"hi\"; // note", Lang::Rust);
        assert!(s.contains(&("pub".into(), Kind::Keyword)));
        assert!(s.contains(&("main".into(), Kind::Call)));
        assert!(s.contains(&("\"hi\"".into(), Kind::String)));
        assert!(s.iter().any(|(t, k)| *k == Kind::Comment && t.starts_with("// note")));
    }

    #[test]
    fn lifetimes_are_not_strings() {
        let s = kinds("fn f<'a>(x: &'a str) -> char { 'z' }", Lang::Rust);
        assert!(s.contains(&("'z'".into(), Kind::String)), "{s:?}");
        assert!(!s.iter().any(|(t, k)| *k == Kind::String && t.contains("a>")), "{s:?}");
    }

    #[test]
    fn block_comments_carry_across_lines() {
        let lines = highlight("a /* one\ntwo\nthree */ b", Lang::CLike);
        assert_eq!(lines[1], vec![("two".to_string(), Kind::Comment)]);
        assert!(lines[2].iter().any(|(t, k)| t.trim() == "b" && *k == Kind::Plain), "{:?}", lines[2]);
    }

    #[test]
    fn python_triple_strings_carry() {
        let lines = highlight("x = \"\"\"doc\nmore\n\"\"\"\ndef f(): pass", Lang::Python);
        assert_eq!(lines[1][0].1, Kind::String);
        assert!(lines[3].contains(&("def".into(), Kind::Keyword)));
    }

    #[test]
    fn unicode_never_panics() {
        let _ = highlight("let s = \"привет\"; // комментарий ✓\nfn ф() {}", Lang::Rust);
        let _ = highlight("x = 'ё' # тест", Lang::Python);
    }

    #[test]
    fn spans_reassemble_the_line() {
        for line in ["fn a(b: u32) -> Vec<String> { b + 1 }", "  \"k\": [1, 2.5, true]", "name = \"x\" # c"] {
            for lang in [Lang::Rust, Lang::Json, Lang::Toml] {
                let joined: String = kinds(line, lang).into_iter().map(|s| s.0).collect();
                assert_eq!(joined, line, "{lang:?}");
            }
        }
    }
}
