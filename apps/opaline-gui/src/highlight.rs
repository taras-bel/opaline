//! Small syntax highlighter for the file viewer.
//!
//! One line-oriented tokenizer with per-language keyword sets, comments and
//! strings; block comments carry state across lines. It is deliberately
//! approximate (highlighting is cosmetic) but never loses text: every line's
//! spans concatenate back to the input line, which the tests assert.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Python,
    Js,
    Json,
    Toml,
    Markdown,
    C,
    Cpp,
    CSharp,
    FSharp,
    Asm,
    Shell,
    Plain,
}

/// Language from a file name/extension.
pub fn lang_for_path(path: &str) -> Lang {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "rs" => Lang::Rust,
        "py" | "pyi" => Lang::Python,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" => Lang::Js,
        "json" | "jsonl" | "jsonc" => Lang::Json,
        "toml" => Lang::Toml,
        "md" | "markdown" => Lang::Markdown,
        "c" | "h" => Lang::C,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => Lang::Cpp,
        "cs" => Lang::CSharp,
        "fs" | "fsi" | "fsx" => Lang::FSharp,
        "s" | "asm" => Lang::Asm,
        "sh" | "bash" | "zsh" | "ps1" | "psm1" => Lang::Shell,
        _ => Lang::Plain,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Keyword,
    Str,
    Comment,
    Number,
    Punct,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub kind: Kind,
}

struct Line {
    spans: Vec<Span>,
}

impl Line {
    fn push(&mut self, text: &str, kind: Kind) {
        if text.is_empty() {
            return;
        }
        match self.spans.last_mut() {
            Some(last) if last.kind == kind => last.text.push_str(text),
            _ => self.spans.push(Span { text: text.to_string(), kind }),
        }
    }
}

fn keyword(lang: Lang, word: &str) -> bool {
    const RUST: &[&str] = &[
        "fn", "let", "mut", "pub", "use", "mod", "impl", "struct", "enum", "trait", "match",
        "if", "else", "for", "while", "loop", "return", "self", "Self", "const", "static",
        "async", "await", "move", "ref", "where", "type", "dyn", "crate", "super", "in", "as",
        "break", "continue", "unsafe", "extern", "true", "false",
    ];
    const PY: &[&str] = &[
        "def", "class", "import", "from", "return", "if", "elif", "else", "for", "while",
        "try", "except", "finally", "with", "as", "lambda", "None", "True", "False", "and",
        "or", "not", "in", "is", "pass", "raise", "yield", "async", "await", "global",
        "nonlocal", "assert", "del",
    ];
    const JS: &[&str] = &[
        "function", "const", "let", "var", "return", "if", "else", "for", "while", "class",
        "new", "import", "export", "from", "async", "await", "try", "catch", "finally",
        "throw", "typeof", "instanceof", "true", "false", "null", "undefined", "interface",
        "type", "enum", "extends", "implements", "public", "private", "protected",
        "readonly",
    ];
    const C: &[&str] = &[
        "int", "char", "float", "double", "void", "struct", "enum", "union", "typedef",
        "static", "const", "if", "else", "for", "while", "return", "switch", "case",
        "break", "continue", "sizeof", "unsigned", "signed", "long", "short", "extern",
        "inline",
    ];
    const CS: &[&str] = &[
        "using", "namespace", "class", "struct", "record", "interface", "public", "private",
        "protected", "internal", "static", "readonly", "void", "int", "string", "bool", "var",
        "if", "else", "for", "foreach", "while", "return", "new", "async", "await", "try",
        "catch", "finally", "throw", "true", "false", "null",
    ];
    const FS: &[&str] = &[
        "let", "mutable", "module", "namespace", "open", "type", "member", "match", "with",
        "fun", "function", "if", "then", "else", "for", "while", "return", "true", "false",
        "None", "Some", "async", "use", "rec", "and",
    ];
    const ASM: &[&str] = &[
        "mov", "add", "sub", "mul", "div", "push", "pop", "call", "ret", "jmp", "je", "jne",
        "cmp", "test", "lea", "xor", "and", "or", "not", "shl", "shr", "nop", "section",
        "global", "db", "dw", "dd", "dq",
    ];
    const SH: &[&str] = &[
        "if", "then", "else", "fi", "for", "while", "do", "done", "case", "esac", "function",
        "return", "export", "local", "echo", "in",
    ];
    let set: &[&str] = match lang {
        Lang::Rust => RUST,
        Lang::Python => PY,
        Lang::Js => JS,
        Lang::C | Lang::Cpp => C,
        Lang::CSharp => CS,
        Lang::FSharp => FS,
        Lang::Asm => ASM,
        Lang::Shell => SH,
        Lang::Json => &["true", "false", "null"],
        _ => &[],
    };
    set.contains(&word)
}

fn line_comment( lang: Lang) -> Option<&'static str> {
    match lang {
        Lang::Rust | Lang::Js | Lang::C | Lang::Cpp | Lang::CSharp | Lang::FSharp => Some("//"),
        Lang::Python | Lang::Toml | Lang::Shell => Some("#"),
        Lang::Asm => Some(";"),
        _ => None,
    }
}

fn block_comments(lang: Lang) -> bool {
    matches!(
        lang,
        Lang::Rust | Lang::Js | Lang::C | Lang::Cpp | Lang::CSharp | Lang::FSharp
    )
}

fn string_quotes(lang: Lang) -> &'static [char] {
    match lang {
        Lang::Rust | Lang::C | Lang::Cpp | Lang::CSharp | Lang::FSharp | Lang::Toml => &['"'],
        Lang::Python | Lang::Js | Lang::Shell => &['"', '\'', '`'],
        Lang::Json => &['"'],
        Lang::Markdown => &['`'],
        _ => &[],
    }
}

/// Highlight up to `max_lines` lines; block-comment state carries over.
pub fn highlight_lines(text: &str, lang: Lang, max_lines: usize) -> Vec<Vec<Span>> {
    let mut in_block = false;
    let mut out = Vec::new();
    for line in text.lines().take(max_lines) {
        let mut l = Line { spans: Vec::new() };
        highlight_line(line, lang, &mut in_block, &mut l);
        out.push(l.spans);
    }
    out
}

fn highlight_line(line: &str, lang: Lang, in_block: &mut bool, out: &mut Line) {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let slice = |a: usize, b: usize| -> String { chars[a..b].iter().collect() };
    let mut i = 0;
    while i < n {
        if *in_block {
            let rest: String = chars[i..].iter().collect();
            match rest.find("*/") {
                Some(end) => {
                    // `end` is a byte index into `rest`; count chars to map it
                    // back into the char array, and include the closing `*/`.
                    let stop = (i + rest[..end].chars().count() + 2).min(n);
                    out.push(&slice(i, stop), Kind::Comment);
                    i = stop;
                    *in_block = false;
                }
                None => {
                    out.push(&slice(i, n), Kind::Comment);
                    return;
                }
            }
            continue;
        }
        // Block comment start: do not consume "/*" here, the block branch
        // above emits it (and everything up to "*/") as comment text.
        if block_comments(lang) && chars[i] == '/' && i + 1 < n && chars[i + 1] == '*' {
            *in_block = true;
            continue;
        }
        // line comment
        if let Some(marker) = line_comment(lang) {
            let m: Vec<char> = marker.chars().collect();
            if chars[i..].starts_with(&m) {
                out.push(&slice(i, n), Kind::Comment);
                return;
            }
        }
        // markdown heading
        if lang == Lang::Markdown && chars[i] == '#' && i == 0 {
            out.push(&slice(i, n), Kind::Keyword);
            return;
        }
        // strings
        if string_quotes(lang).contains(&chars[i]) {
            let quote = chars[i];
            let mut j = i + 1;
            while j < n {
                if chars[j] == '\\' {
                    j += 2;
                    continue;
                }
                if chars[j] == quote {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let j = j.min(n);
            out.push(&slice(i, j), Kind::Str);
            i = j;
            continue;
        }
        // numbers
        if chars[i].is_ascii_digit() {
            let mut j = i;
            while j < n
                && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '.' | '_' | 'x'))
            {
                j += 1;
            }
            out.push(&slice(i, j), Kind::Number);
            i = j;
            continue;
        }
        // identifiers / keywords
        if chars[i].is_alphabetic() || chars[i] == '_' {
            let mut j = i;
            while j < n && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let word = slice(i, j);
            let kind = if keyword(lang, &word) { Kind::Keyword } else { Kind::Text };
            out.push(&word, kind);
            i = j;
            continue;
        }
        // punctuation (one char, merged with neighbours)
        out.push(&slice(i, i + 1), Kind::Punct);
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(lines: &[Vec<Span>]) -> Vec<String> {
        lines
            .iter()
            .map(|spans| spans.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect()
    }

    #[test]
    fn languages_by_extension() {
        assert_eq!(lang_for_path("src/main.rs"), Lang::Rust);
        assert_eq!(lang_for_path("a/b.py"), Lang::Python);
        assert_eq!(lang_for_path("x.tsx"), Lang::Js);
        assert_eq!(lang_for_path("data.json"), Lang::Json);
        assert_eq!(lang_for_path("Cargo.toml"), Lang::Toml);
        assert_eq!(lang_for_path("README.md"), Lang::Markdown);
        assert_eq!(lang_for_path("k.cu"), Lang::Plain);
        assert_eq!(lang_for_path("noext"), Lang::Plain);
    }

    #[test]
    fn spans_never_lose_text() {
        let samples = [
            ("fn main() { let x = 42; // hi\n    println!(\"ok\\n\");\n}", Lang::Rust),
            ("def f(x):\n    # comment\n    return \"s\" + x\n", Lang::Python),
            ("{\"a\": 1, \"b\": [true, null]}\n", Lang::Json),
            ("[package]\nname = \"opaline\" # c\n", Lang::Toml),
            ("# Title\n- item `code`\n", Lang::Markdown),
            ("let x = 1 // f#\n", Lang::FSharp),
            ("mov rax, 1 ; c\n", Lang::Asm),
        ];
        for (src, lang) in samples {
            let lines = highlight_lines(src, lang, 100);
            assert_eq!(joined(&lines), src.lines().collect::<Vec<_>>(), "{src:?}");
        }
    }

    #[test]
    fn rust_tokens_are_classified() {
        let lines = highlight_lines("fn main() {\n    let s = \"hi\"; // c\n    let n = 0x1F;\n}", Lang::Rust, 100);
        let kind_of = |l: usize, text: &str| {
            lines[l]
                .iter()
                .find(|s| s.text == text)
                .map(|s| s.kind)
        };
        assert_eq!(kind_of(0, "fn"), Some(Kind::Keyword));
        assert_eq!(kind_of(1, "\"hi\""), Some(Kind::Str));
        assert_eq!(kind_of(1, "// c"), Some(Kind::Comment));
        assert_eq!(kind_of(2, "0x1F"), Some(Kind::Number));
    }

    #[test]
    fn python_hash_comments_and_keywords() {
        let lines = highlight_lines("def f(): # note\n    return None\n", Lang::Python, 10);
        assert_eq!(lines[0][0].kind, Kind::Keyword);
        assert!(lines[0].iter().any(|s| s.kind == Kind::Comment && s.text == "# note"));
        assert!(lines[1].iter().any(|s| s.kind == Kind::Keyword && s.text == "None"));
    }

    #[test]
    fn json_keywords_and_strings() {
        let lines = highlight_lines("{\"k\": true, \"n\": 12}", Lang::Json, 10);
        let kinds: Vec<(String, Kind)> = lines[0].iter().map(|s| (s.text.clone(), s.kind)).collect();
        assert!(kinds.contains(&("\"k\"".to_string(), Kind::Str)));
        assert!(kinds.contains(&("true".to_string(), Kind::Keyword)));
        assert!(kinds.contains(&("12".to_string(), Kind::Number)));
    }

    #[test]
    fn block_comments_carry_state() {
        let src = "let a = 1; /* start\nstill comment\nend */ let b = 2;\n";
        let lines = highlight_lines(src, Lang::Rust, 10);
        assert!(lines[0].iter().any(|s| s.kind == Kind::Comment && s.text.contains("/* start")));
        assert_eq!(lines[1].len(), 1);
        assert_eq!(lines[1][0].kind, Kind::Comment);
        // after `end */` the code is tokenized again
        assert!(lines[2].iter().any(|s| s.text == "let" && s.kind == Kind::Keyword));
    }

    #[test]
    fn unterminated_string_keeps_rest_of_line() {
        let lines = highlight_lines("let s = \"unterminated\nlet x = 1;\n", Lang::Rust, 10);
        assert_eq!(joined(&lines)[0], "let s = \"unterminated");
        // the next line is highlighted normally
        assert!(lines[1].iter().any(|s| s.text == "let" && s.kind == Kind::Keyword));
    }

    #[test]
    fn max_lines_bounds_work() {
        let src = (0..100).map(|i| format!("line {i}\n")).collect::<String>();
        assert_eq!(highlight_lines(&src, Lang::Rust, 5).len(), 5);
    }

    #[test]
    fn markdown_heading() {
        let lines = highlight_lines("# Title\ntext\n", Lang::Markdown, 10);
        assert_eq!(lines[0][0].kind, Kind::Keyword);
        assert_eq!(lines[0][0].text, "# Title");
    }
}
