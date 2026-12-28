use super::*;

#[test]
fn chip_spans_finds_slash_refs_and_simple_chips() {
    crate::ref_catalog::reset_for_tests();
    let text = " /help @file:src/main.rs @folder:`my dir` @line:a.rs:1 @diff @staged @git:main not@file:x @unknown:x";
    let spans = chip_spans(text);
    let texts: Vec<(&str, ChipTone)> = spans
        .iter()
        .map(|s| (&text[s.range.clone()], s.tone))
        .collect();
    assert_eq!(
        texts,
        vec![
            ("/help", ChipTone::Command),
            ("@file:src/main.rs", ChipTone::File),
            ("@folder:`my dir`", ChipTone::Folder),
            ("@line:a.rs:1", ChipTone::Line),
        ]
    );
}

#[test]
fn chip_spans_ignores_incomplete_slash_and_partial_simple() {
    crate::ref_catalog::reset_for_tests();
    assert!(chip_spans("/help").is_empty());
    assert_eq!(chip_spans_with_options("/help", true).len(), 1);
    assert!(chip_spans("/a/b rest").is_empty());
    assert!(chip_spans("/unknown rest").is_empty());
    assert!(chip_spans("/goal ship it").is_empty());
    assert!(chip_spans("say /help please").is_empty());
    assert!(chip_spans("@file:").is_empty());
    assert!(chip_spans("@diffing").is_empty());
    assert!(chip_spans("@diff").is_empty());
    assert!(chip_spans("@staged").is_empty());

    // Synced skill chips both leading and mid-sentence; quoted ref slash never chips.
    crate::ref_catalog::sync_profile(
        "default",
        1,
        &[wings_protocol::core::slash_catalog::KnownSlashEntry {
            name: "/deploy".into(),
            kind: "skill",
            takes_arg: false,
        }],
    );
    let mid = "run /deploy now and @url:`https://x.t /deploy `";
    let spans = chip_spans(mid);
    let got: Vec<(&str, ChipTone)> = spans
        .iter()
        .map(|s| (&mid[s.range.clone()], s.tone))
        .collect();
    assert_eq!(
        got,
        vec![
            ("/deploy", ChipTone::Skill),
            ("@url:`https://x.t /deploy `", ChipTone::Url),
        ]
    );
    // Every new ChipTone variant resolves to non-empty foreground ink with transparent bg.
    let dark = wings_ui::Theme::dark();
    for tone in [ChipTone::Line, ChipTone::Skill, ChipTone::Theme] {
        let (fg, bg) = tone_colors(tone, &dark);
        assert!(fg.a > 0.0 && bg.a == 0.0, "{tone:?}");
    }
    crate::ref_catalog::reset_for_tests();
}

#[test]
fn delete_chip_before_caret_handles_chip_and_trailing_space() {
    let text = "see @file:src/main.rs now";
    assert_eq!(delete_chip_before_caret(text, 21), Some(4..21));
    assert_eq!(delete_chip_before_caret(text, 22), Some(4..22));
    assert_eq!(delete_chip_before_caret(text, 23), None);
}

#[test]
fn ascend_path_before_caret_walks_up_segments() {
    assert_eq!(
        ascend_path_before_caret("hi @src/ui/button/", 18),
        Some((3..18, "@src/ui/".to_owned()))
    );
    assert_eq!(
        ascend_path_before_caret("@src/", 5),
        Some((0..5, "@".to_owned()))
    );
    assert_eq!(ascend_path_before_caret("src/", 4), None);
    assert_eq!(ascend_path_before_caret("@src", 4), None);
}

#[test]
fn auto_chip_on_space_promotes_urls_and_paths() {
    assert_eq!(
        auto_chip_on_space("https://hermes.example/doc", 26),
        Some((0..26, "@url:https://hermes.example/doc ".to_owned()))
    );
    assert_eq!(
        auto_chip_on_space("see https://hermes.example/a_(b).", 33),
        // Parens require quoting per `28e866ada7` `directive-text.tsx:151` & `url-refs.test.ts:43`.
        Some((4..33, "@url:`https://hermes.example/a_(b)`. ".to_owned()))
    );
    assert_eq!(auto_chip_on_space("https://", 8), None);
    assert_eq!(
        auto_chip_on_space("open @src/main.rs", 17),
        Some((5..17, "@file:src/main.rs ".to_owned()))
    );
    assert_eq!(
        auto_chip_on_space("open @src/ui/", 13),
        Some((5..13, "@folder:src/ui ".to_owned()))
    );
    assert_eq!(auto_chip_on_space("@file:src/main.rs", 17), None);
    assert_eq!(auto_chip_on_space("@/", 2), None);
}

#[test]
fn format_ref_value_quotes_trailing_punctuation_for_files_and_folders() {
    // `28e866ada7` `directive-text.test.ts:6-30`
    for name in ["notes!", "notes,", "notes.", "notes;", "notes?", "notes?!"] {
        let quoted = format!("`{name}`");
        assert_eq!(format_ref_value(name, Some("file")), quoted);
        assert_eq!(format_ref_value(name, Some("folder")), quoted);
        assert_eq!(format_ref_value(name, Some("image")), name);
        assert_eq!(format_ref_value(name, Some("url")), name);
        assert_eq!(format_ref_value(name, None), name);
    }
    assert_eq!(
        format_ref_value("src/index.ts", Some("file")),
        "src/index.ts"
    );
    assert_eq!(
        format_ref_value("https://example.com/post", Some("url")),
        "https://example.com/post"
    );
    assert_eq!(
        format_ref_value("apple-touch-icon (1).png", Some("file")),
        "`apple-touch-icon (1).png`"
    );
    assert_eq!(
        format_ref_value("weird `name` (1).md", Some("file")),
        "\"weird `name` (1).md\""
    );
    assert_eq!(
        format_ref_value("weird `a` \"b\"", Some("file")),
        "'weird `a` \"b\"'"
    );
    assert_eq!(
        format_ref_value("a `b` \"c\" 'd'", Some("file")),
        "a `b` \"c\" 'd'"
    );

    assert_eq!(
        auto_chip_on_space("open @src/notes!", 16),
        Some((5..16, "@file:`src/notes!` ".to_owned()))
    );
    assert_eq!(
        auto_chip_on_space("open @src/notes?/", 17),
        Some((5..17, "@folder:`src/notes?` ".to_owned()))
    );
    let utf8 = "open @src/café/日本語.rs";
    assert_eq!(
        auto_chip_on_space(utf8, utf8.len()),
        Some((5..utf8.len(), "@file:src/café/日本語.rs ".to_owned()))
    );
}

#[test]
fn chip_spans_handles_all_quote_styles_utf8_and_unclosed_lines() {
    let text = "@file:`my file.rs` @folder:\"weird `dir` (1)\" @file:'a \"b\"' @file:café/本.rs";
    let spans = chip_spans(text);
    let texts: Vec<&str> = spans.iter().map(|s| &text[s.range.clone()]).collect();
    assert_eq!(
        texts,
        vec![
            "@file:`my file.rs`",
            "@folder:\"weird `dir` (1)\"",
            "@file:'a \"b\"'",
            "@file:café/本.rs",
        ]
    );
    // Unclosed quote never swallows across lines; next line's chip still resolves.
    let unclosed = "@file:`unclosed rest\n@folder:src/ui";
    let unclosed_texts: Vec<&str> = chip_spans(unclosed)
        .iter()
        .map(|s| &unclosed[s.range.clone()])
        .collect();
    assert_eq!(unclosed_texts, vec!["@file:`unclosed", "@folder:src/ui"]);

    // Already-quoted `@url:` values stay untouched under linkification.
    let quoted_url = "@url:\"https://hermes.example/a_(b)\"";
    assert_eq!(linkify_urls(quoted_url), quoted_url);
}

#[test]
fn split_chip_lines_preserves_multiline_refs_and_blank_lines() {
    crate::ref_catalog::reset_for_tests();
    let text = "/help @file:src/a.rs\n\ncompare @file:src/b.rs and @diff";
    let lines = split_chip_lines(text);
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        vec![
            TextSegment::Chip("/help", ChipTone::Command),
            TextSegment::Plain(" "),
            TextSegment::Chip("@file:src/a.rs", ChipTone::File),
        ]
    );
    assert!(lines[1].is_empty());
    assert_eq!(
        lines[2],
        vec![
            TextSegment::Plain("compare "),
            TextSegment::Chip("@file:src/b.rs", ChipTone::File),
            TextSegment::Plain(" and @diff"),
        ]
    );
}

#[test]
fn quoted_chips_and_protected_ranges_stay_linear_and_exact() {
    // Long single lines of quoted / empty-quoted chips stay exact and linear.
    let many_quoted = "@file:`a` ".repeat(20_000);
    assert_eq!(chip_spans(&many_quoted).len(), 20_000);
    let many_empty_quotes = "@file:`` ".repeat(20_000);
    assert_eq!(chip_spans(&many_empty_quotes).len(), 20_000);

    // Long trailing unbalanced `)` runs strip cleanly in a single pass.
    let parens = format!("https://example.com/{}", ")".repeat(20_000));
    let (url, tail) = split_url_tail(&parens);
    assert_eq!(url, "https://example.com/");
    assert_eq!(tail.len(), 20_000);
    assert_eq!(
        split_url_tail("https://example.com/(a_(b)))"),
        ("https://example.com/(a_(b))", ")")
    );

    // Repeated nested `](` and interleaved links stay exact without quadratic scans.
    let brackets = format!("@a/b[{}", "](".repeat(10_000));
    assert!(auto_chip_on_space(&brackets, brackets.len()).is_some());
    let links = format!("@a/b{}", "[](x)@a/b".repeat(8_000));
    assert!(auto_chip_on_space(&links, links.len()).is_some());

    // Incremental bracket tracking and range merging preserve exact markdown semantics.
    assert_eq!(
        pathify_refs("[a](foo[b](@c/d)@e/f) @g/h"),
        "[a](foo[b](@c/d)@e/f) @file:g/h"
    );
    assert_eq!(pathify_refs("[a](b\nc](@d/e "), "[a](b\nc](@file:d/e ");
    assert_eq!(pathify_refs("[a](b\n[c](@d/e)"), "[a](b\n[c](@d/e)");
    assert_eq!(pathify_refs("[a](b)c](@d/e)"), "[a](b)c](@d/e)");
    assert_eq!(pathify_refs("a](@b/c [d](@e/f)"), "a](@file:b/c [d](@e/f)");
    assert_eq!(
        pathify_refs("[a](b`@c/d)@e/f` @g/h"),
        "[a](b`@c/d)@e/f` @file:g/h"
    );
    assert_eq!(pathify_refs("[a](b]("), "[a](b](");
    assert_eq!(
        pathify_refs("[日本語](@café/本.rs) @café/本.rs"),
        "[日本語](@café/本.rs) @file:café/本.rs"
    );
}

#[test]
fn linkify_urls_is_linear_on_repeated_invalid_url_prefixes() {
    let bomb = "https://:".repeat(8_000);
    let t0 = std::time::Instant::now();
    assert_eq!(linkify_urls(&bomb), bomb);
    assert!(t0.elapsed().as_secs_f64() < 1.0, "took {:?}", t0.elapsed());
    assert_eq!(auto_chip_on_space(&bomb, bomb.len()), None);
    assert_eq!(
        linkify_urls("https://: https://example.com/a"),
        "https://: @url:https://example.com/a"
    );
    assert_eq!(
        linkify_urls("https://:<https://example.com/b>"),
        "https://:<@url:https://example.com/b>"
    );
    assert_eq!(
        linkify_urls("https://:https://example.com"),
        "https://:https://example.com"
    );
}
