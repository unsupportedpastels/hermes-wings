//! Unit tests for [`super`] syntax highlighting.

use gpui::{HighlightStyle, Hsla};
use wings_tokens::code_colors;
use wings_ui::Theme;

use super::{HighlightSpan, TokenKind};
use super::{highlight_code, highlight_lines, slice_line_spans, tokenize_code};

fn assert_valid_spans(code: &str, spans: &[HighlightSpan]) {
    let mut prev_end = 0;
    for (range, _) in spans {
        assert!(range.start < range.end, "empty range {range:?} in {code:?}");
        assert!(range.end <= code.len(), "oob {range:?} > {}", code.len());
        assert!(code.is_char_boundary(range.start), "start {range:?}");
        assert!(code.is_char_boundary(range.end), "end {range:?}");
        assert!(prev_end <= range.start, "overlap {prev_end} > {range:?}");
        prev_end = range.end;
    }
}

fn style_of(code: &str, spans: &[HighlightSpan], needle: &str) -> HighlightStyle {
    let idx = code.find(needle).expect("needle present");
    let target = idx..idx + needle.len();
    spans
        .iter()
        .find(|(r, _)| *r == target)
        .map(|(_, s)| *s)
        .unwrap_or_else(|| panic!("missing span for {needle:?} in {spans:?}"))
}

fn color_of(code: &str, spans: &[HighlightSpan], needle: &str) -> Hsla {
    style_of(code, spans, needle)
        .color
        .unwrap_or_else(|| panic!("missing color for {needle:?} in {spans:?}"))
}

#[test]
fn highlights_rust_tokens_distinctly_across_themes() {
    let code = "\
#[derive(Debug)]
pub fn is_visible<'a>(row: &'a SessionRow) -> bool {
    // line comment
    /* nested /* block */ comment */
    let raw = r#\"hi \\\"🚀\\\"\"#;
    let esc = \"café \\\"ok\\\"\";
    let ch = 'x';
    let hex_ch = '\\x41';
    let my_for = item42 + r_raw;
    let n = 42_usize + 0x1a;
    let _ = (raw, esc, ch, hex_ch, my_for, n, 0..10);
    println!(\"done\");
    !row.archived && row.source.as_deref() != Some(\"subagent\")
}";
    for theme in [Theme::dark(), Theme::light()] {
        let spans = highlight_code(code, "rust", &theme);
        assert_valid_spans(code, &spans);
        let str_color = theme.color(code_colors::STRING);
        let expected = [
            ("#[derive(Debug)]", theme.color(code_colors::CONSTANT)),
            ("'a", theme.color(code_colors::CONSTANT)),
            ("pub", theme.color(code_colors::KEYWORD)),
            ("fn", theme.color(code_colors::KEYWORD)),
            ("let", theme.color(code_colors::KEYWORD)),
            ("is_visible", theme.color(code_colors::FUNCTION)),
            ("println!", theme.color(code_colors::FUNCTION)),
            ("SessionRow", theme.color(code_colors::TYPE)),
            ("bool", theme.color(code_colors::CONSTANT)),
            ("Some", theme.color(code_colors::FUNCTION)),
            ("\"subagent\"", str_color),
            ("r#\"hi \\\"🚀\\\"\"#", str_color),
            ("\"café \\\"ok\\\"\"", str_color),
            ("'x'", str_color),
            ("'\\x41'", str_color),
            ("42_usize", theme.color(code_colors::CONSTANT)),
            ("0x1a", theme.color(code_colors::CONSTANT)),
        ];
        for (needle, color) in expected {
            let style = style_of(code, &spans, needle);
            assert_eq!(style.color, Some(color), "{needle}");
            assert_eq!(style.font_style, None, "{needle}");
            assert_eq!(style.fade_out, None, "{needle}");
        }
        let r0 = code.find("0..10").unwrap();
        assert!(spans.iter().any(
            |(r, s)| *r == (r0..r0 + 1) && s.color == Some(theme.color(code_colors::CONSTANT))
        ));
        for plain in ["my_for", "item42", "r_raw", "if_else"] {
            assert!(highlight_code(plain, "rust", &theme).is_empty(), "{plain}");
        }
        for comment in ["// line comment", "/* nested /* block */ comment */"] {
            let cm_style = style_of(code, &spans, comment);
            assert_eq!(
                cm_style.color,
                Some(theme.color(code_colors::COMMENT)),
                "{comment}"
            );
            assert_eq!(cm_style.font_style, None, "{comment}");
        }
        assert_eq!(highlight_code(code, "RS", &theme), spans);
    }
}

#[test]
fn highlights_other_supported_languages_and_rejects_unknown() {
    let theme = Theme::dark();
    let samples = [
        (
            "ts",
            "const n: number = 3.14; // note\nexport function run() { return `ok`; }",
        ),
        (
            "python",
            "# note\n@dec\ndef f(x: int) -> None:\n    return f\"hi {x}\" or '''ml'''",
        ),
        (
            "bash",
            "# shell\nif [ -n \"$HOME\" ]; then echo 'raw\\' ${USER}; fi",
        ),
        ("json", "{\"key\": \"val\", \"ok\": true, \"n\": -7}"),
        ("toml", "[package]\nname = \"wings\" # note\nedition = 2024"),
        ("yaml", "# cfg\nmode-kind: fast\nenabled: true\nnil: ~"),
        (
            "sql",
            "select id from items where name = 'O''Brien' -- note",
        ),
    ];
    for (lang, code) in samples {
        let spans = highlight_code(code, lang, &theme);
        assert_valid_spans(code, &spans);
        assert!(!spans.is_empty(), "expected highlights for {lang}");
        for (line, line_spans) in slice_line_spans(code, &spans) {
            assert_valid_spans(line, &line_spans);
        }
        assert_eq!(
            highlight_lines(code, Some(lang), &theme).len(),
            code.split('\n').count()
        );
    }
    for unknown in ["", "text", "plain", "markdown", "brainf"] {
        assert!(highlight_code("fn main() {}", unknown, &theme).is_empty());
    }
}

#[test]
fn handles_unicode_emoji_crlf_unclosed_and_multiline_spans_safely() {
    let theme = Theme::dark();
    let tricky = "\
/* multi 🚀 line\r\n\
   café 日本語 */\r\n\
let s = \"\\🚀 unclosed\r\n\
let c = '\\u{1F680}';\r\n\
let raw = r##\"unclosed 🚀";
    let spans = highlight_code(tricky, "rust", &theme);
    assert_valid_spans(tricky, &spans);
    let sliced = slice_line_spans(tricky, &spans);
    assert_eq!(sliced.len(), 5);
    for (line, line_spans) in &sliced {
        assert_valid_spans(line, line_spans);
    }
    assert!(!sliced[0].1.is_empty() && !sliced[1].1.is_empty());

    let mut ends: Vec<usize> = tricky.char_indices().map(|(i, _)| i).collect();
    ends.push(tricky.len());
    for end in ends {
        let prefix = &tricky[..end];
        for lang in ["rust", "ts", "py", "sh", "json", "toml", "yaml", "sql"] {
            let s = highlight_code(prefix, lang, &theme);
            assert_valid_spans(prefix, &s);
        }
    }
    assert_eq!(highlight_lines("a\nb", None, &theme).len(), 2);
}

#[test]
fn rust_not_equal_is_not_highlighted_as_macro() {
    let theme = Theme::dark();
    for (code, op) in [("x!=y", "!="), ("x!==y", "!=="), ("foo!=bar", "!=")] {
        let spans = highlight_code(code, "rust", &theme);
        assert_valid_spans(code, &spans);
        assert_eq!(spans.len(), 1, "{code}: {spans:?}");
        assert_eq!(
            color_of(code, &spans, op),
            theme.color(code_colors::KEYWORD)
        );
    }
    for (code, macro_tok) in [
        ("x!", "x!"),
        ("println!(\"hi\")", "println!"),
        ("vec![1]", "vec!"),
        ("foo!{}", "foo!"),
        ("x!🚀", "x!"),
    ] {
        let spans = highlight_code(code, "rust", &theme);
        assert_valid_spans(code, &spans);
        assert_eq!(
            color_of(code, &spans, macro_tok),
            theme.color(code_colors::FUNCTION),
            "{code}"
        );
    }
}

#[test]
fn rust_bracket_attr_recognizes_raw_strings() {
    let theme = Theme::dark();
    let attrs = [
        r###"#[doc = r#"x\"#]"###,
        r###"#![doc = r#"x\"#]"###,
        r###"#[doc = r"x\"]"###,
        r###"#[doc = br#"x\"#]"###,
        r###"#[doc = br"x\"]"###,
        r###"#[doc = cr##"x\" + ]"##]"###,
        r###"#[doc = cr"x\"]"###,
        "#[doc = r#\"line1\nline2\\\"#]",
        r###"#[doc = r#"🚀\"#]"###,
        r###"#[foo(bar"x\"")]"###,
        r###"#[r#match]"###,
    ];
    for attr in attrs {
        let code = format!("{attr}\nfn f() {{}}");
        let spans = highlight_code(&code, "rust", &theme);
        assert_valid_spans(&code, &spans);
        for (line, line_spans) in slice_line_spans(&code, &spans) {
            assert_valid_spans(line, &line_spans);
        }
        assert_eq!(
            color_of(&code, &spans, attr),
            theme.color(code_colors::CONSTANT),
            "{attr}"
        );
        assert_eq!(
            color_of(&code, &spans, "fn"),
            theme.color(code_colors::KEYWORD),
            "{attr}"
        );
        let fn_pos = code.rfind("fn f").expect("fn f present") + 3;
        assert!(
            spans.iter().any(|(r, s)| *r == (fn_pos..fn_pos + 1)
                && s.color == Some(theme.color(code_colors::FUNCTION))),
            "missing fn name span for {attr}: {spans:?}"
        );
    }
    let digit_prefixed = "#[foo(0r\"x\\\"\")]\nfn f() {}";
    let digit_spans = highlight_code(digit_prefixed, "rust", &theme);
    assert_valid_spans(digit_prefixed, &digit_spans);
    assert_eq!(
        color_of(digit_prefixed, &digit_spans, "#[foo(0r\"x\\\"\")]"),
        theme.color(code_colors::CONSTANT)
    );
    assert_eq!(
        color_of(digit_prefixed, &digit_spans, "fn"),
        theme.color(code_colors::KEYWORD)
    );
}

#[test]
fn lang_tag_strips_comma_separated_modifiers() {
    let theme = Theme::dark();
    let rust = highlight_code("fn f() {}", "rust", &theme);
    assert!(!rust.is_empty());
    for tag in [
        "rust,no_run",
        "rs,ignore",
        "RS,ignore,edition2024",
        " rust , should_panic ",
        "rust,",
    ] {
        assert_eq!(highlight_code("fn f() {}", tag, &theme), rust, "{tag}");
    }
    assert_eq!(
        highlight_code("def f(): pass", "python,linenos", &theme),
        highlight_code("def f(): pass", "python", &theme)
    );
    assert_eq!(
        highlight_code("const x = 1;", "ts,title=app.ts", &theme),
        highlight_code("const x = 1;", "ts", &theme)
    );
    for invalid in [",rust", ",", " , ", "unknown,no_run", "rust no_run"] {
        assert!(
            highlight_code("fn f() {}", invalid, &theme).is_empty(),
            "{invalid}"
        );
    }
}

#[test]
fn sql_quotes_rust_unicode_py_prefixes_and_triple_quotes() {
    let theme = Theme::dark();
    let str_color = theme.color(code_colors::STRING);

    // SQL: doubled-quote escaping only, no backslash escaping.
    let sql = "SELECT 'a\\', 1";
    let spans = highlight_code(sql, "sql", &theme);
    assert_valid_spans(sql, &spans);
    assert_eq!(
        color_of(sql, &spans, "SELECT"),
        theme.color(code_colors::KEYWORD)
    );
    assert_eq!(color_of(sql, &spans, "'a\\'"), str_color);
    assert_eq!(
        color_of(sql, &spans, "1"),
        theme.color(code_colors::CONSTANT)
    );

    let sql_esc = "SELECT 'O''Brien', '''', ''";
    let spans = highlight_code(sql_esc, "sql", &theme);
    assert_valid_spans(sql_esc, &spans);
    assert_eq!(color_of(sql_esc, &spans, "'O''Brien'"), str_color);
    assert_eq!(color_of(sql_esc, &spans, "''''"), str_color);
    let empty_pos = sql_esc.len() - 2;
    assert!(
        spans
            .iter()
            .any(|(r, s)| *r == (empty_pos..sql_esc.len()) && s.color == Some(str_color))
    );

    // Rust: underscores in unicode char escapes.
    let rs = r"let a = '\u{1F_680}'; let b = '\u{1_F_6_8_0}'; let c = '\u{0_}';";
    let spans = highlight_code(rs, "rust", &theme);
    assert_valid_spans(rs, &spans);
    for ch in [r"'\u{1F_680}'", r"'\u{1_F_6_8_0}'", r"'\u{0_}'"] {
        assert_eq!(color_of(rs, &spans, ch), str_color, "{ch}");
    }

    // Python: valid single- and two-letter prefixes only.
    for pfx in [
        "r", "R", "f", "F", "b", "B", "u", "U", "rb", "rB", "Rb", "RB", "br", "bR", "Br", "BR",
        "rf", "rF", "Rf", "RF", "fr", "fR", "Fr", "FR",
    ] {
        let code = format!("{pfx}\"x\"");
        let spans = highlight_code(&code, "py", &theme);
        assert_valid_spans(&code, &spans);
        assert_eq!(spans.len(), 1, "{code}: {spans:?}");
        assert_eq!(spans[0].0, 0..code.len(), "{code}");
        assert_eq!(spans[0].1.color, Some(str_color), "{code}");
    }
    for pfx in [
        "uu", "UU", "rr", "ff", "bb", "bf", "fb", "bu", "ub", "ru", "ur", "fu", "uf", "uR", "fB",
    ] {
        let code = format!("{pfx}\"x\"");
        let spans = highlight_code(&code, "py", &theme);
        assert_valid_spans(&code, &spans);
        let str_span = spans.last().expect("string span present");
        assert_eq!(str_span.0, 2..code.len(), "{code}: {spans:?}");
        assert_eq!(str_span.1.color, Some(str_color), "{code}");
        if pfx.as_bytes()[0].is_ascii_uppercase() {
            assert_eq!(spans.len(), 2, "{code}: {spans:?}");
            assert_eq!(spans[0].0, 0..2, "{code}");
            assert_eq!(
                spans[0].1.color,
                Some(theme.color(code_colors::TYPE)),
                "{code}"
            );
        } else {
            assert_eq!(spans.len(), 1, "{code}: {spans:?}");
        }
    }
    for bare in ["r", "rb", "rbx", "uu"] {
        assert!(highlight_code(bare, "py", &theme).is_empty(), "{bare}");
    }

    // Triple-quoted strings ending in 4 or 5 quotes (and 6-quote adjacency).
    for (lang, code, lit) in [
        ("py", "\"\"\"a\"\"\"\" + 1", "\"\"\"a\"\"\"\""),
        ("py", "\"\"\"a\"\"\"\"\" + 1", "\"\"\"a\"\"\"\"\""),
        ("py", "'''a'''' + 1", "'''a''''"),
        ("py", "'''a''''' + 1", "'''a'''''"),
        ("py", "r\"\"\"a\"\"\"\" + 1", "r\"\"\"a\"\"\"\""),
        ("py", "rf\"\"\"a\"\"\"\"\" + 1", "rf\"\"\"a\"\"\"\"\""),
        ("py", "\"\"\"a\\\"\"\"\" + 1", "\"\"\"a\\\"\"\"\""),
        ("py", "\"\"\"\"\"\" + 1", "\"\"\"\"\"\""),
        ("toml", "s = \"\"\"a\"\"\"\"\nn = 1", "\"\"\"a\"\"\"\""),
        ("toml", "s = \"\"\"a\"\"\"\"\"\nn = 1", "\"\"\"a\"\"\"\"\""),
        ("toml", "s = '''a''''\nn = 1", "'''a''''"),
        ("toml", "s = '''a'''''\nn = 1", "'''a'''''"),
        ("toml", "s = '''a\\''''\nn = 1", "'''a\\''''"),
        ("toml", "s = \"\"\"\"\"\"\"\nn = 1", "\"\"\"\"\"\"\""),
        ("toml", "s = \"\"\"\"\"\"\"\"\nn = 1", "\"\"\"\"\"\"\"\""),
    ] {
        let spans = highlight_code(code, lang, &theme);
        assert_valid_spans(code, &spans);
        assert_eq!(color_of(code, &spans, lit), str_color, "{code}");
        let one = code.rfind('1').expect("1 present");
        assert!(
            spans.iter().any(|(r, s)| *r == (one..one + 1)
                && s.color == Some(theme.color(code_colors::CONSTANT))),
            "trailing 1 swallowed in {code:?}: {spans:?}"
        );
    }

    let adj = "\"\"\"a\"\"\"\"\"\"b\"\"\"";
    let adj_spans = highlight_code(adj, "py", &theme);
    assert_valid_spans(adj, &adj_spans);
    assert_eq!(adj_spans.len(), 2, "{adj_spans:?}");
    assert_eq!(adj_spans[0].0, 0..7);
    assert_eq!(adj_spans[1].0, 7..14);
}

#[test]
fn primitive_types_callable_variants_and_strings_match_github_theme_roles() {
    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::noir_dark(),
        Theme::mono_light(),
    ] {
        let info = theme.color(code_colors::CONSTANT);
        let warn = theme.color(code_colors::TYPE);
        let fn_ink = theme.color(code_colors::FUNCTION);
        let str_ink = theme.color(code_colors::STRING);

        let rs = "let v: Vec<usize> = Vec::<u8>::new(); let _ = (Ok(1), Err(\"e\"), None, parse::<u32>());";
        let spans = highlight_code(rs, "rust", &theme);
        assert_valid_spans(rs, &spans);
        assert_eq!(color_of(rs, &spans, "Vec"), warn);
        let vec_turbo = rs.find("Vec::<u8>").expect("Vec turbofish present");
        assert!(
            spans
                .iter()
                .any(|(r, s)| *r == (vec_turbo..vec_turbo + 3) && s.color == Some(warn))
        );
        assert_eq!(color_of(rs, &spans, "usize"), info);
        assert_eq!(color_of(rs, &spans, "u8"), info);
        assert_eq!(color_of(rs, &spans, "u32"), info);
        assert_eq!(color_of(rs, &spans, "Ok"), fn_ink);
        assert_eq!(color_of(rs, &spans, "Err"), fn_ink);
        assert_eq!(color_of(rs, &spans, "None"), warn);
        assert_eq!(color_of(rs, &spans, "parse"), fn_ink);

        let ts = "const x: number = 1; const r: Row = make();";
        let ts_spans = highlight_code(ts, "ts", &theme);
        assert_eq!(color_of(ts, &ts_spans, "number"), info);
        assert_eq!(color_of(ts, &ts_spans, "Row"), warn);
        assert_eq!(color_of(ts, &ts_spans, "make"), fn_ink);

        let py = "x = int(y) + Foo(z)";
        let py_spans = highlight_code(py, "py", &theme);
        assert_eq!(color_of(py, &py_spans, "int"), info);
        assert_eq!(color_of(py, &py_spans, "Foo"), fn_ink);

        let sql = "CREATE TABLE t (a varchar, b bigint)";
        let sql_spans = highlight_code(sql, "sql", &theme);
        assert_eq!(color_of(sql, &sql_spans, "varchar"), info);
        assert_eq!(color_of(sql, &sql_spans, "bigint"), info);

        let str_style = style_of(rs, &spans, "\"e\"");
        assert_eq!(str_style.color, Some(str_ink));
        assert_eq!(str_style.fade_out, None);
        let blended = str_style.color.expect("color");
        assert_ne!(blended, info);
        if theme.is_dark() {
            assert!(blended.l > info.l, "{theme:?}: {blended:?} vs {info:?}");
        } else {
            assert!(blended.l < info.l, "{theme:?}: {blended:?} vs {info:?}");
        }
    }
}

#[test]
fn edge_prefixes_and_repeated_delimiters_preserve_span_invariants() {
    let theme = Theme::dark();
    let cases = [
        "x!=y x!==y x!🚀",
        "#[doc = r##\"🚀\\\"##]\nfn f() {}",
        "#[r### br### cr### \"\\🚀",
        "SELECT 'a\\', 'O''Brien', ''''",
        "'\\u{1F_680}' '\\u{___",
        "uu\"x\" rF\"\"\"a\"\"\"\"\" + 1",
        "\"\"\"\"\"\"\"\"\"\"\"\"\"\"\"\"\"\"\"\"",
        "''''''''''''''''''''",
    ];
    let langs = [
        "rust",
        "rust,no_run",
        "ts",
        "py",
        "sh",
        "json",
        "toml",
        "yaml",
        "sql",
        "unknown",
    ];
    for case in cases {
        let mut ends: Vec<usize> = case.char_indices().map(|(i, _)| i).collect();
        ends.push(case.len());
        for end in ends {
            let prefix = &case[..end];
            for lang in langs {
                let spans = highlight_code(prefix, lang, &theme);
                assert_valid_spans(prefix, &spans);
                for (line, line_spans) in slice_line_spans(prefix, &spans) {
                    assert_valid_spans(line, &line_spans);
                }
            }
        }
    }
}

/// Colors measured from the code blocks Desktop renders, in both themes.
#[test]
fn operators_constants_and_keys_match_desktop() {
    for theme in [Theme::dark(), Theme::light()] {
        let green = theme.color(code_colors::KEY);
        let (red, blue) = (
            theme.color(code_colors::KEYWORD),
            theme.color(code_colors::CONSTANT),
        );
        for (lang, code, token, color) in [
            ("rust", "fn f(n: u32) -> A {}", "->", red),
            ("rust", "fn f(n: u32) -> A {}", "u32", blue),
            ("rust", "if a < b {}", "<", red),
            ("rust", "Vec<T>", "<", red),
            ("rust", "0..n", "..", red),
            ("rust", "let a = true;", "true", blue),
            ("ts", "if (a === b) {}", "===", red),
            ("ts", "x = y => 1", "=>", red),
            ("ts", "let a = null", "null", blue),
            ("py", "x += 2", "+=", red),
            ("py", "return None", "None", blue),
            ("bash", "ls | wc", "|", red),
            ("sql", "where a <> 1", "<>", red),
            ("json", "{\"a\": true}", "\"a\"", green),
            ("json", "{\"a\": true}", "true", blue),
            ("py", "def f() -> int: pass", "->", red),
            ("bash", "a && b", "&&", red),
            ("toml", "[x]\nb = 1", "=", red),
        ] {
            let spans = highlight_code(code, lang, &theme);
            assert_valid_spans(code, &spans);
            assert_eq!(color_of(code, &spans, token), color, "{lang}: {token}");
        }
        for (lang, code, plain) in [
            ("rust", "a.b", "."),
            ("yaml", "a: true", "a"),
            ("toml", "[x]", "[x]"),
            ("toml", "b = 1", "b"),
        ] {
            let at = code.find(plain).unwrap();
            let spans = highlight_code(code, lang, &theme);
            let hit = spans.iter().any(|(r, _)| r.contains(&at));
            assert!(!hit, "{lang}: {plain} stays plain");
        }
    }
}

/// Every colored token of `code`, as `text kind`.
fn colored(code: &str, lang: &str) -> Vec<String> {
    let tokens = tokenize_code(code, lang);
    let mut end = 0;
    for (r, _) in tokens.iter() {
        assert!(r.start >= end && r.end > r.start, "{code:?}: {tokens:?}");
        assert!(code.get(r.clone()).is_some(), "{code:?}: {r:?}");
        end = r.end;
    }
    let name = |k: &TokenKind| match k {
        TokenKind::Keyword => "kw",
        TokenKind::Function => "fn",
        TokenKind::Type => "ty",
        TokenKind::String => "str",
        TokenKind::Comment => "note",
        _ => "lit",
    };
    let tokens = tokens.iter();
    tokens
        .map(|(r, k)| format!("{} {}", &code[r.clone()], name(k)))
        .collect()
}

/// Expected values are read from the code blocks Desktop renders.
#[test]
fn shell_colors_the_command_not_its_arguments() {
    for (code, want) in [
        ("sudo apt-get install -y curl", &["sudo fn"][..]),
        (
            "FOO=1 ./run.sh --flag=2 $HOME ${X}",
            &["= kw", "1 lit", "./run.sh fn", "${ kw", "} kw"],
        ),
        (
            "ls -la | grep in.txt && echo \"$a\" > f",
            &[
                "ls fn",
                "| kw",
                "grep fn",
                "&& kw",
                "echo fn",
                "\"$a\" str",
                "> kw",
            ],
        ),
        (
            "if [ -f a ]; then cat a; fi",
            &["if kw", "; kw", "then kw", "cat fn", "; kw", "fi kw"],
        ),
        (
            "for f in *.rs; do wc -l; done",
            &[
                "for kw", "in kw", "; kw", "do kw", "wc fn", "; kw", "done kw",
            ],
        ),
        (
            "x=$(git status | wc -l)",
            &["= kw", "$( kw", "git fn", "| kw", "wc fn"],
        ),
        ("build() { cargo test; }", &["build fn", "cargo fn", "; kw"]),
        (
            "export PATH=/bin\ncd /tmp || exit 1",
            &["export kw", "= kw", "cd fn", "|| kw", "exit fn", "1 lit"],
        ),
        (
            "python3 a.py 2>&1 # note",
            &["python3 fn", "2 lit", ">& kw", "1 lit", "# note note"],
        ),
        ("echo if then done", &["echo fn"]),
        ("docker run \\\n  --rm app", &["docker fn"]),
        ("'quoted cmd' arg", &["'quoted cmd' str"]),
        ("caf\u{e9} \\\u{e9} x", &["caf\u{e9} fn"]),
    ] {
        assert_eq!(colored(code, "bash"), want, "{code}");
    }
}

#[test]
fn parameters_are_colored_where_they_are_declared() {
    let params = |code: &str, lang: &str| -> Vec<String> {
        let all = colored(code, lang).into_iter();
        all.filter_map(|t| t.strip_suffix(" ty").map(str::to_owned))
            .collect()
    };
    for (lang, code, want) in [
        (
            "rust",
            "fn f(a: u8, mut b: &str, c: u8) { g(a, b) }",
            &["a", "b", "c"][..],
        ),
        (
            "rust",
            "fn f<F: Fn(u8) -> u8>(run: F, m: Map<u8, u8>, z: u8) {}",
            &["F", "run", "F", "m", "Map", "z"],
        ),
        ("rust", "let c = |x, y| x + y;", &[]),
        ("rust", "run(a, b);", &[]),
        (
            "ts",
            "function run(a: string, b = 2, { c, d }, ...rest) { go(a) }",
            &["a", "b", "c", "d", "rest"],
        ),
        (
            "ts",
            "class Q { constructor(private id: string) {} get(key: string): void { use(key) } }",
            &["Q", "id", "key"],
        ),
        (
            "ts",
            "list.map(item => item.id); const f = (x) => x",
            &["item", "x"],
        ),
        ("ts", "if (a) { b(c) } while (d) { }", &[]),
        (
            "py",
            "def go(self, x, *args, y: int = f(1, 2), **kw): return go(x, y=1)",
            &["x", "args", "y", "kw"],
        ),
        ("py", "k = lambda q: q", &[]),
        ("ts", "function broken(a, b", &[]),
    ] {
        assert_eq!(params(code, lang), want, "{lang}: {code}");
    }
    assert!(colored("class A { get(k) { } }", "ts").contains(&"get fn".to_owned()));
    assert!(colored("def f(self): self.a", "py").contains(&"self lit".to_owned()));
}

#[test]
fn half_written_code_never_panics() {
    let code = "function f({ a, b }: X<Y>, ...c) { return `é${a}` }; $(x ${y \\é <<EOF 'q\" => ) > } fn def";
    for lang in ["bash", "ts", "rust", "py"] {
        for (at, _) in code.char_indices() {
            colored(&code[..at], lang);
            colored(&code[at..], lang);
        }
    }
}

/// Every color Desktop paints a code block with, as read from the page in all of its themes.
#[test]
fn code_has_the_same_two_palettes_in_every_theme() {
    use wings_tokens::generated::ColorPair;
    let palette = |theme: &Theme| {
        let kinds = [
            TokenKind::Comment,
            TokenKind::String,
            TokenKind::Keyword,
            TokenKind::Function,
            TokenKind::Type,
            TokenKind::Number,
            TokenKind::Key,
        ];
        kinds.map(|kind| super::style_for(kind, theme).color)
    };
    let hex = |light, dark| ColorPair { light, dark };
    let measured = [
        hex(0x5963_6eff, 0x868c_92ff),
        hex(0x0a30_69ff, 0x92be_e1ff),
        hex(0xcf22_2eff, 0xcf6c_65ff),
        hex(0x8250_dfff, 0xc7b0_deff),
        hex(0x9538_00ff, 0xd693_59ff),
        hex(0x0550_aeff, 0x6ea6_ddff),
        hex(0x1163_29ff, 0x8bc6_8aff),
    ];
    for base in [Theme::dark(), Theme::light()] {
        assert_eq!(palette(&base), measured.map(|pair| Some(base.color(pair))));
    }
    for theme in wings_tokens::themes::generated::THEMES {
        for base in [Theme::dark(), Theme::light()] {
            let painted = base.with_builtin(theme.name).expect(theme.name);
            assert_eq!(palette(&painted), palette(&base), "{}", theme.name);
        }
    }
    assert_eq!(palette(&Theme::noir_dark()), palette(&Theme::dark()));
    assert_eq!(palette(&Theme::mono_light()), palette(&Theme::light()));
}
