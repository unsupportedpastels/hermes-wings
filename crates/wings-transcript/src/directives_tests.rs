use super::*;
use crate::markdown::parse_markdown;

fn first(text: &str) -> Option<TranscriptDirective> {
    segment_transcript_directives(text)?
        .into_iter()
        .find_map(|s| match s {
            DirectiveSegment::Directive(d) => Some(d),
            DirectiveSegment::Prose(_) => None,
        })
}

fn attrs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn parses_names_and_quoted_attributes() {
    let bare = first("::tasks").expect("bare");
    assert_eq!(
        (bare.name.as_str(), bare.source.as_str()),
        ("tasks", "::tasks")
    );
    assert!(bare.attrs.is_empty());
    let src = r#"::vis{File="a b.html" height='480' x=1 é="n"}"#;
    let d = first(src).expect("attrs");
    assert_eq!(d.source, src);
    assert_eq!(d.attrs, attrs(&[("file", "a b.html"), ("height", "480")]));
    let link = first(r#"::m{url="<https://example.com/a>" t="<b>"}"#).expect("link");
    assert_eq!(
        link.attrs,
        attrs(&[("url", "https://example.com/a"), ("t", "<b>")])
    );
    assert!(
        first("::preview{file=demo.html}")
            .expect("d")
            .attrs
            .is_empty()
    );
}

#[test]
fn rejects_scope_resolution_malformed_and_oversized_input() {
    for text in [
        "std::vector<int>",
        "::Vector",
        "::x{unclosed",
        "::x{a{b}}",
        "::previewFile",
        "a::preview{file=\"x.html\"}",
        "`use ::preview{file=\"x.html\"} here`",
        ":: preview",
        "",
    ] {
        assert_eq!(segment_transcript_directives(text), None, "{text}");
    }
    let body = |n: usize| format!("::x{{{}}}", "é".repeat(n));
    assert!(first(&body(DIRECTIVE_BODY_MAX)).is_some());
    assert!(first(&body(DIRECTIVE_BODY_MAX + 1)).is_none());
    assert!(first(&format!("::x {}", "a".repeat(MAX_PARAGRAPH_LEN))).is_none());
    assert!(first(&format!("::{}", "a".repeat(MAX_NAME_LEN + 1))).is_none());
}

#[test]
fn segments_keep_every_byte_in_order() {
    let text = "Before ::a{k=\"v\"} mid\n::b end";
    let segments = segment_transcript_directives(text).expect("segments");
    let joined: String = segments
        .iter()
        .map(|s| match s {
            DirectiveSegment::Prose(p) => *p,
            DirectiveSegment::Directive(d) => d.source.as_str(),
        })
        .collect();
    assert_eq!(joined, text);
    assert_eq!(segments.len(), 5);
}

#[test]
fn paragraphs_split_around_claimed_previews_only() {
    let src = "See ::preview{file=\"a_b_c.html\"} then **go**";
    let blocks = parse_markdown(src);
    assert_eq!(blocks.len(), 3);
    let d = directive_from_block(&blocks[1]).expect("card");
    assert_eq!(preview_file(&d), Some("a_b_c.html"));
    assert!(matches!(&blocks[0], Block::Paragraph(x) if x == &[Inline::Text("See".into())]));

    for prose in [
        "::tasks{a=\"b\"} stays",
        "::preview without a file",
        "::preview{file=\"  \"}",
        "::preview{file=\"open.html\"",
    ] {
        assert_eq!(
            parse_markdown(prose),
            vec![Block::Paragraph(parse_inlines(prose))],
            "{prose}"
        );
    }
    let fenced = parse_markdown("```\n::preview{file=\"a.html\"}\n```");
    assert!(matches!(fenced.as_slice(), [Block::CodeBlock { .. }]));
    assert_eq!(
        directive_from_block(&parse_markdown("[^a]: ::preview{file=\"a.html\"}")[0]),
        None
    );
}

#[test]
fn frame_heights_are_integers_within_range() {
    for (raw, want) in [
        (Some("480"), Some(480)),
        (Some(" 1 "), Some(120)),
        (Some("99999999999999"), Some(1200)),
        (Some("48.5"), None),
        (Some("-200"), None),
        (Some("200px"), None),
        (Some(""), None),
        (None, None),
    ] {
        assert_eq!(directive_frame_height(raw), want, "{raw:?}");
    }
}

#[test]
fn html_files_are_recognized_by_extension() {
    for ok in ["a.html", "dir/a.HTM", "C:\\x\\a.xhtml", ".html"] {
        assert!(is_html_file(ok), "{ok}");
    }
    for bad in ["a.txt", "html", "a.html/b", "a.html.exe", "a.html?x", ""] {
        assert!(!is_html_file(bad), "{bad}");
    }
}

#[test]
fn skips_escaped_backticks_and_inline_html_code_tags() {
    let escaped = r#"\``use ::preview{file="x.html"}`"#;
    assert_eq!(segment_transcript_directives(escaped), None);
    assert_eq!(
        parse_markdown(escaped),
        vec![Block::Paragraph(vec![
            Inline::Text("`".into()),
            Inline::Code(r#"use ::preview{file="x.html"}"#.into()),
        ])]
    );
    let even_bs = r#"\\`::preview{file="x.html"}`"#;
    assert_eq!(segment_transcript_directives(even_bs), None);

    for html in [
        r#"<code>use ::preview{file="x.html"}</code>"#,
        r#"<code class="md">use ::preview{file="x.html"}</code>"#,
        r#"<CODE>use ::preview{file="x.html"}</CODE>"#,
        r#"<kbd>use ::preview{file="x.html"}</kbd>"#,
        r#"\\<code>use ::preview{file="x.html"}</code>"#,
    ] {
        assert_eq!(segment_transcript_directives(html), None, "{html}");
        assert!(
            parse_markdown(html)
                .iter()
                .all(|b| directive_from_block(b).is_none()),
            "{html}"
        );
    }
    assert_eq!(
        parse_markdown(r#"<code>use ::preview{file="x.html"}</code>"#),
        vec![Block::Paragraph(vec![Inline::Code(
            r#"use ::preview{file="x.html"}"#.into()
        )])]
    );
    // Escaped opening tag stays literal text, so a following directive still parses.
    assert!(
        segment_transcript_directives(r#"\<code> use ::preview{file="x.html"} </code>"#).is_some()
    );
}

#[test]
fn quoted_attributes_keep_braces_escapes_and_reject_unterminated_strings() {
    let brace = first(r#"::preview{file="x.html" title="a}b"}"#).unwrap_or_else(|| panic!("brace"));
    assert_eq!(brace.attrs, attrs(&[("file", "x.html"), ("title", "a}b")]));
    assert_eq!(
        parse_markdown(r#"::preview{file="x.html" title="a}b"}"#).len(),
        1
    );

    let single =
        first(r#"::preview{file="x.html" title='a}b'}"#).unwrap_or_else(|| panic!("single"));
    assert_eq!(single.attrs.get("title").map(String::as_str), Some("a}b"));

    let escaped =
        first(r#"::preview{file="x.html" title="a\"b\\}"}"#).unwrap_or_else(|| panic!("esc"));
    assert_eq!(
        escaped.attrs.get("title").map(String::as_str),
        Some(r#"a"b\}"#)
    );

    for bad in [
        r#"::preview{file="x.html" title="oops}"#,
        r#"::preview{file="x.html" title='oops}"#,
        r#"::preview{file="x.html" title="a\"}"#,
    ] {
        assert_eq!(segment_transcript_directives(bad), None, "{bad}");
        assert_eq!(
            parse_markdown(bad),
            vec![Block::Paragraph(parse_inlines(bad))],
            "{bad}"
        );
    }
}
