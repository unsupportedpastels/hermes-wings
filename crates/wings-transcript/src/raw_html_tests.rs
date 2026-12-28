use super::html_details::{count_code_blocks, details_key};
use super::*;
use crate::markdown::{parse_markdown, parse_markdown_for_message};
use crate::markdown_render::{BlockRenderCtx, render_blocks_seq};
use crate::model::{ActionHandler, TranscriptState};
use std::rc::Rc;
use wings_ui::Theme;

fn text(s: &str) -> Inline {
    Inline::Text(s.into())
}

fn para(s: &str) -> Block {
    Block::Paragraph(vec![text(s)])
}

fn only_inlines(src: &str) -> Vec<Inline> {
    match parse_markdown(src).as_slice() {
        [Block::Paragraph(inlines)] => inlines.clone(),
        other => panic!("expected one paragraph for {src}: {other:?}"),
    }
}

#[test]
fn unsafe_elements_and_comments_are_removed_with_their_bodies() {
    for (src, want) in [
        ("a<script>alert(1)</script>b", "ab"),
        ("a<SCRIPT type='x'>if (1 < 2) {}</Script >b", "ab"),
        ("a<style>p{color:red}</style>b", "ab"),
        ("a<iframe src=\"https://evil.example\"></iframe>b", "ab"),
        ("a<svg><svg></svg><path/></svg>b", "ab"),
        ("a<embed src=x>b", "ab"),
        ("a<!-- <b>hidden</b> -->b", "ab"),
        ("a<form><input></form>b", "ab"),
    ] {
        assert_eq!(parse_markdown(src), vec![para(want)], "{src}");
    }
    assert!(parse_markdown("<script>\n\nx\n\n</script>").is_empty());
}

#[test]
fn unclosed_unsafe_tags_never_swallow_prose() {
    for src in [
        "Use a <script> tag here.",
        "a <!-- open comment",
        "<style> then text",
    ] {
        assert_eq!(parse_markdown(src), vec![para(src)], "{src}");
    }
}

#[test]
fn code_is_never_rewritten() {
    let fence = "```html\n<script>x</script>\n<details>\n<b>y</b>\n```";
    assert!(matches!(strip_unsafe_html(fence), Cow::Borrowed(_)));
    assert_eq!(
        parse_markdown(fence),
        vec![Block::CodeBlock {
            lang: Some("html".into()),
            code: "<script>x</script>\n<details>\n<b>y</b>".into(),
        }]
    );
    for src in [
        "> ```\n> <script>x</script>\n> ```",
        "- item\n\n  ```\n  <style>x</style>\n  ```",
        "`<script>x</script>`",
        r"\<script>x\</script>",
    ] {
        assert_eq!(strip_unsafe_html(src), src, "{src}");
    }
    assert_eq!(
        only_inlines("`<b>x</b>`"),
        vec![Inline::Code("<b>x</b>".into())]
    );
    assert_eq!(only_inlines(r"\<b>x\</b>"), vec![text("<b>x</b>")]);
}

#[test]
fn formatting_tags_map_to_inline_nodes() {
    assert_eq!(
        only_inlines("<b>x</b> <EM>y</EM> <del>z</del>"),
        vec![
            Inline::Bold(vec![text("x")]),
            text(" "),
            Inline::Italic(vec![text("y")]),
            text(" "),
            Inline::Strikethrough(vec![text("z")]),
        ]
    );
    assert_eq!(
        only_inlines("<strong>a <i>b</i> `c`</strong>"),
        vec![Inline::Bold(vec![
            text("a "),
            Inline::Italic(vec![text("b")]),
            text(" "),
            Inline::Code("c".into()),
        ])]
    );
    assert_eq!(
        only_inlines("<kbd>Ctrl</kbd>+<code>a &lt; b</code>"),
        vec![
            Inline::Code("Ctrl".into()),
            text("+"),
            Inline::Code("a < b".into()),
        ]
    );
    assert_eq!(only_inlines("x<sup>2</sup>"), vec![text("x²")]);
    assert_eq!(only_inlines("4<sup>th</sup>"), vec![text("4th")]);
    assert_eq!(only_inlines("H<sub>2</sub>O"), vec![text("H₂O")]);
    assert_eq!(
        only_inlines("a <span style=\"color:red\">b</span> <u>c</u>"),
        vec![text("a b c")]
    );
}

#[test]
fn links_and_images_require_plain_http_addresses() {
    assert_eq!(
        only_inlines(
            "<a href=\"https://example.com/?a=1&amp;b=2\" onclick=\"x()\">go <b>now</b></a>"
        ),
        vec![Inline::Link {
            label: "go now".into(),
            url: "https://example.com/?a=1&b=2".into(),
        }]
    );
    for href in [
        "javascript:alert(1)",
        "data:text/html,x",
        "file:///etc/hosts",
        "https://user:pw@example.com/",
        "//example.com",
        "",
    ] {
        let src = format!("<a href=\"{href}\">label</a>");
        assert_eq!(only_inlines(&src), vec![text("label")], "{href}");
    }
    assert_eq!(
        only_inlines("<img alt='A b' src=https://example.com/a.png>"),
        vec![Inline::Image {
            alt: "A b".into(),
            url: "https://example.com/a.png".into(),
        }]
    );
    assert_eq!(
        only_inlines("see <img src=\"file://host/a.png\" alt=\"pic\">"),
        vec![text("see pic")]
    );
}

#[test]
fn unknown_unmatched_and_autolink_tags_are_preserved() {
    for src in [
        "Calls use <tool_call> and <observation>.",
        "std::vector<int> and Vec<b> stay",
        "stray </b> close",
        "a < b and c > d",
        "<unk><custom>x</custom>",
    ] {
        assert_eq!(only_inlines(src), vec![text(src)], "{src}");
    }
    let url = "https://example.com/x";
    assert_eq!(
        only_inlines(&format!("<{url}> <b>k</b>"))[0],
        Inline::Link {
            label: url.into(),
            url: url.into(),
        }
    );
}

#[test]
fn block_tags_map_to_native_blocks() {
    assert_eq!(
        parse_markdown(
            "<h2>Title</h2>\n<hr>\n<blockquote>q</blockquote>\n<p align=\"center\">p</p>"
        ),
        vec![
            Block::Heading {
                level: 2,
                inlines: vec![text("Title")],
            },
            Block::Rule,
            Block::Blockquote(vec![para("q")]),
            para("p"),
        ]
    );
    assert_eq!(
        parse_markdown("<ol start=\"3\">\n  <li>a</li>\n  <li>b\n<ul><li>c</li></ul></li>\n</ol>"),
        vec![Block::OrderedList {
            start: 3,
            items: vec![
                ListItem::inline(vec![text("a")]),
                ListItem {
                    inlines: vec![text("b")],
                    children: vec![Block::BulletList(vec![ListItem::inline(vec![text("c")])])],
                },
            ],
        }]
    );
    assert_eq!(
        parse_markdown("<pre><code class=\"language-rust\">let a = 1 &lt; 2;\n</code></pre>"),
        vec![Block::CodeBlock {
            lang: Some("rust".into()),
            code: "let a = 1 < 2;".into(),
        }]
    );
    assert_eq!(
        parse_markdown("before\n<div>\n\n**in**\n\n</div>\nafter"),
        vec![
            para("before"),
            Block::Paragraph(vec![Inline::Bold(vec![text("in")])]),
            para("after"),
        ]
    );
}

#[test]
fn details_split_into_summary_and_markdown_body() {
    let src = "intro\n<details open>\n<summary>More <b>info</b></summary>\n\n- one\n\n```rs\nx\n```\n</details>\nafter";
    let blocks = parse_markdown(src);
    assert_eq!(blocks.len(), 3);
    let (summary, body) = details_parts(&blocks[1]).expect("details");
    assert_eq!(summary, [text("More "), Inline::Bold(vec![text("info")])]);
    assert!(matches!(
        body,
        [Block::BulletList(_), Block::CodeBlock { .. }]
    ));
    assert_eq!(count_code_blocks(&blocks), 1);
    assert_eq!(blocks[2], para("after"));

    // Streaming: an unclosed disclosure already owns its partial body.
    let open = parse_markdown("<details><summary>S</summary>\n\npart");
    assert_eq!(
        details_parts(&open[0]),
        Some((&[text("S")][..], &[para("part")][..]))
    );
    let bare = parse_markdown("<details>body</details>");
    assert_eq!(
        details_parts(&bare[0]),
        Some((&[][..], &[para("body")][..]))
    );
}

#[test]
fn details_marker_cannot_be_forged_and_nesting_is_bounded() {
    for src in ["> [^]details]: x", "> []details]: x", "> ]details"] {
        assert!(
            parse_markdown(src)
                .iter()
                .all(|b| details_parts(b).is_none())
        );
    }
    let deep = format!("{}core{}", "<details>".repeat(9), "</details>".repeat(9));
    let mut blocks = parse_markdown(&deep);
    let mut levels = 0;
    while let Some(inner) = blocks
        .first()
        .and_then(details_parts)
        .map(|(_, b)| b.to_vec())
    {
        levels += 1;
        blocks = inner;
    }
    assert_eq!(levels, MAX_DETAILS_DEPTH);
    assert_eq!(blocks, vec![para("core")]);
}

#[test]
fn depth_clamp_escapes_only_past_the_limit() {
    let balanced = "<b>x</b>".repeat(20_000);
    assert!(matches!(
        clamp_html_nesting_depth(&balanced),
        Cow::Borrowed(_)
    ));
    let voids = "<br>".repeat(1_000);
    assert!(matches!(clamp_html_nesting_depth(&voids), Cow::Borrowed(_)));
    let at_limit = "<x>".repeat(MAX_HTML_DEPTH);
    assert_eq!(clamp_html_nesting_depth(&at_limit), at_limit);

    let clamped = clamp_html_nesting_depth(&"<x>".repeat(MAX_HTML_DEPTH + 2)).into_owned();
    assert_eq!(clamped, format!("{at_limit}\\<x>\\<x>"));
    let fenced = format!("{at_limit}\n```\n<x>\n```\n<x>");
    assert_eq!(
        clamp_html_nesting_depth(&fenced),
        format!("{at_limit}\n```\n<x>\n```\n\\<x>")
    );

    let spam = "<unk>".repeat(16_383);
    assert_eq!(parse_markdown(&spam), vec![para(&spam)]);
}

#[test]
fn adversarial_input_stays_linear() {
    let started = std::time::Instant::now();
    for unit in [
        "<b>",
        "</b>",
        "<b><i></b>",
        "<div>\n",
        "<svg><svg></svg>",
        "<script>",
        "<!--",
        "<a x=\"",
        "`<b>``",
        "<details>",
        "<li><ul>",
        "<p\n",
    ] {
        let _ = parse_markdown(&unit.repeat(8_000));
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

#[test]
fn attributes_parse_all_quoting_styles() {
    let tag = "<a disabled href = 'x &amp; y' data-href=\"no\" id=z>";
    assert_eq!(attribute(tag, "href").as_deref(), Some("x & y"));
    assert_eq!(attribute(tag, "ID").as_deref(), Some("z"));
    assert_eq!(attribute(tag, "missing"), None);
    assert_eq!(attribute("<a href=\"open>", "href"), None);
}

#[test]
fn html_scope_does_not_leak_into_literal_inline_parsing() {
    let _ = parse_markdown("<b>x</b>");
    assert_eq!(parse_inlines("<b>x</b>"), vec![text("<b>x</b>")]);
}

#[test]
fn collapsed_details_keep_later_code_keys_stable() {
    let src = "<details><summary>S</summary>\n\n```\na\n```\n\n</details>\n\n```\nb\n```";
    let blocks = parse_markdown_for_message(src, false);
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    let mut state = TranscriptState::default();
    let key = details_key("m", "p-b0");
    for expanded in [false, true] {
        assert_eq!(state.is_code_block_expanded(&key), expanded);
        let mut ctx = BlockRenderCtx {
            message_id: "m",
            code_index: 0,
            state: &state,
            theme: &theme,
            handler: &handler,
            bounds_sink: None,
        };
        let _ = render_blocks_seq(&blocks, "p", &mut ctx);
        assert_eq!(ctx.code_index, 2);
        state.toggle_code_block(&key);
    }
}

#[test]
fn fence_closing_matches_opening_container() {
    let quoted_in_fence = "```md\n> ```\n<details>example</details>\n```\nafter";
    assert_eq!(
        parse_markdown(quoted_in_fence),
        vec![
            Block::CodeBlock {
                lang: Some("md".into()),
                code: "> ```\n<details>example</details>".into(),
            },
            para("after"),
        ]
    );
    let list_in_fence = "```md\n- ```\n    ```\n<details>example</details>\n```\nafter";
    assert_eq!(
        parse_markdown(list_in_fence),
        vec![
            Block::CodeBlock {
                lang: Some("md".into()),
                code: "- ```\n    ```\n<details>example</details>".into(),
            },
            para("after"),
        ]
    );
    let nested_quote = "> ```md\n> > ```\n> <details>example</details>\n> ```\n> after";
    assert_eq!(
        parse_markdown(nested_quote),
        vec![Block::Blockquote(vec![
            Block::CodeBlock {
                lang: Some("md".into()),
                code: "> ```\n<details>example</details>".into(),
            },
            para("after"),
        ])]
    );
    let unclosed_quote = "> ```md\n> code\n<details><summary>S</summary>body</details>";
    let blocks = parse_markdown(unclosed_quote);
    assert_eq!(blocks.len(), 2);
    assert!(details_parts(&blocks[1]).is_some());

    let nested_list = "- a\n  - b\n\n    ```md\n    > ```\n    <script>x</script>\n    ```";
    assert_eq!(strip_unsafe_html(nested_list), nested_list);
}

#[test]
fn indented_details_ignores_prior_paragraph_and_single_line_divs_stay_fast() {
    let want_details = parse_markdown("  <details><summary>S</summary>body</details>");
    assert_eq!(
        want_details.first().and_then(details_parts),
        Some((&[text("S")][..], &[para("body")][..]))
    );
    assert_eq!(
        parse_markdown("intro\n\n  <details><summary>S</summary>body</details>"),
        vec![para("intro"), want_details[0].clone()]
    );
    // Four leading spaces stay outside top-level block HTML (0..=3 spaces only).
    let four = parse_markdown("intro\n\n    <details><summary>S</summary>body</details>");
    assert!(four.iter().all(|b| details_parts(b).is_none()));

    let single_line = format!("intro {}", "<div></div>".repeat(8_000));
    let started = std::time::Instant::now();
    assert_eq!(parse_markdown(&single_line), vec![para("intro ")]);
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn synthetic_block_copy_matches_mounted_details_and_preview() {
    fn render_copy(out: &mut String, blocks: &[Block], expand_details: bool) {
        for block in blocks {
            if push_synthetic_block_copy(
                out,
                block,
                expand_details,
                flatten_inline_plain,
                |o, body| render_copy(o, body, false),
            ) {
                continue;
            }
            if let Block::Paragraph(inlines) | Block::Footnote { inlines, .. } = block {
                let text = flatten_inline_plain(inlines);
                if !text.is_empty() {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&text);
                }
            }
        }
    }

    let blocks = parse_markdown(
        "<details><summary>More</summary>hidden</details>\n\n::preview{file=\"chart.html\"}",
    );
    let mut collapsed = String::new();
    render_copy(&mut collapsed, &blocks, false);
    assert_eq!(collapsed, "More\nchart.html");

    let mut expanded = String::new();
    render_copy(&mut expanded, &blocks, true);
    assert_eq!(expanded, "More\nhidden\nchart.html");

    let empty_summary = parse_markdown("<details>hidden</details>");
    let mut empty = String::new();
    render_copy(&mut empty, &empty_summary, false);
    assert_eq!(empty, "");

    let regular = parse_markdown("> quoted\n\n[^a]: note");
    for block in &regular {
        let mut out = String::new();
        assert!(!push_synthetic_block_copy(
            &mut out,
            block,
            false,
            flatten_inline_plain,
            |_, _| {}
        ));
    }
}
