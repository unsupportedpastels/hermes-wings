use super::*;
use crate::markdown::{notes::parse_reply, ordered_list_numbers, table_alignments_for};

/// Everything whose end depends on what follows it.
const PARTS: &[&str] = &[
    "Plain words that go on\nover two lines.\n\n",
    "## A heading\n\nand text right after it\n\n",
    "- one\n- two\n\n  still two\n\n- three\n  - deep\n  - deeper\n\n",
    "1. a\n3. c\n7. g\n\n",
    "2. b\n\n2. b again\n\n5. e\n\n",
    "| Name | Size |\n| :--- | ---: |\n| a | 1 |\n| b | 2 |\n\n",
    "a | b\n\n",
    "```rust\nlet a: Vec<u8> = b;\n\n\n# not a heading\n- no list\n```\n\n",
    "~~~\n```\n\n<div>\n~~~\n\n",
    "- item\n\n  ```sh\n  ls <dir>\n\n  ```\n\n",
    "> quoted\n> more\n\n> another\n\n",
    "> [!NOTE]\n> careful\n\n",
    "$$\nx = 1\n\ny = 2\n$$\n\n",
    "See [the notes](https://docs.example.test/a), `Vec<T>` and a < b, 3 <4.\n\n",
    "Half a [link](https://docs.example.test/\n\nand ` one tick\n\nand ` another\n\n",
    "A claim[^nowhere] and `[^a-z]:`.\n\n",
    "[ref]: https://docs.example.test\n\nText with [ref] in it.\n\n",
    "---\n\n***\n\n",
    "    indented\n\n   three spaces\n\n",
    "::preview{file=\"a.html\"}\n\n",
    "\u{e4}\u{f6}\u{fc} \u{65e5}\u{672c} \u{1f600}\n\n",
];

const NOTE: &str = "A claim[^1].\n\n[^1]: the source\n  goes on\n\n";

const HTML: &[&str] = &[
    "<details><summary>More</summary>\n\nhidden\n\n",
    "</details>\n\n",
    "<!-- a note\n\nthat goes on -->\n\n",
    "Some <b>bold\n\nand</b> text\n\n",
    "<div\n\nclass=\"x\">\n\n</div>\n\n",
    "<script>\n\nno\n\n</script>\n\n",
];

/// Repeatable numbers below `below`.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((self.0 >> 33) as usize) % below
    }
}

/// The list numbers and table alignments that are kept beside the blocks.
fn beside<'a>(blocks: impl IntoIterator<Item = &'a Block>) -> Vec<String> {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            Block::OrderedList { start, items } => {
                out.push(format!("{:?}", ordered_list_numbers(*start, items)));
                items.iter().for_each(|i| out.extend(beside(&i.children)));
            }
            Block::BulletList(items) => {
                items.iter().for_each(|i| out.extend(beside(&i.children)));
            }
            Block::Table { headers, rows } => {
                out.push(format!("{:?}", table_alignments_for(headers, rows)));
            }
            Block::Blockquote(inner) => out.extend(beside(inner)),
            _ => {}
        }
    }
    out
}

fn assert_as_a_whole(text: &str) {
    let (grown, whole) = (parse(text, true), parse_reply(text));
    let grown_blocks: Vec<&Block> = grown.iter().collect();
    assert_eq!(grown_blocks, whole.iter().collect::<Vec<_>>(), "{text:?}");
    assert_eq!(beside(grown.iter()), beside(&whole), "{text:?}");
    assert_eq!(grown.len(), whole.len());
    for (i, block) in whole.iter().enumerate() {
        assert_eq!(&grown[i], block);
    }
    assert!(grown.get(whole.len()).is_none());
}

/// However the text arrives, it is read as if it had been there at once.
#[test]
fn a_reply_in_pieces_reads_like_the_whole() {
    let mut finished = 0;
    for seed in 0..60 {
        let mut dice = Dice(seed * 7_919 + 1);
        let mut text = String::new();
        while text.len() < 9_000 {
            text += PARTS[dice.roll(PARTS.len())];
            // Every third reply has raw HTML somewhere.
            if seed % 3 == 0 && text.len() > 4_000 && dice.roll(12) == 0 {
                text += HTML[dice.roll(HTML.len())];
            }
            // Every fifth has a footnote, which stands at the end of the whole reply.
            if seed % 5 == 1 && text.len() > 6_000 && !text.contains(NOTE) {
                text += NOTE;
            }
        }
        let mut end = 0;
        while end < text.len() {
            end = (end + 1 + dice.roll(180)).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            assert_as_a_whole(&text[..end]);
        }
        finished += usize::from(finished_len() > 4_000);
    }
    assert!(finished > 30, "{finished}");
}

#[test]
fn a_word_parses_the_end_of_a_long_reply() {
    let part = "Words about `one` step.\n\n- first\n- second\n\n```rust\nlet x = 1;\n```\n\n";
    let mut text = part.repeat(800);
    parse(&text, true);
    parse(&text, true);
    let before = wings_ui::work::so_far();
    for _ in 0..10 {
        text += "more ";
        parse(&text, true);
    }
    let after = wings_ui::work::so_far();
    let each = (after.parsed_bytes - before.parsed_bytes) / 10;
    assert!(each < 2 * PIECE as u64, "{each} of {}", text.len());
}

/// A changed beginning is another text.
#[test]
fn an_edited_reply_is_parsed_afresh() {
    let text = "Words of the reply.\n\n".repeat(400);
    parse(&text, true);
    assert!(finished_len() > 4_000);
    assert_as_a_whole(&text.replacen("Words", "- Words", 3));
    assert_as_a_whole(&text[..3_000]);
}

/// Two replies written at the same time do not disturb each other.
#[test]
fn replies_side_by_side_keep_their_pieces() {
    let texts = ["One. \n\n1. a\n4. b\n\n", "Two. \n\n1. a\n9. b\n\n"].map(|t| t.repeat(300));
    for text in &texts {
        parse(text, true);
    }
    let before = wings_ui::work::so_far().parsed_bytes;
    for _ in 0..5 {
        texts
            .iter()
            .for_each(|text| assert!(parse(text, true).len() > 500));
    }
    let each = (wings_ui::work::so_far().parsed_bytes - before) / 10;
    assert!(each < 2 * PIECE as u64, "{each}");
    texts.iter().for_each(|text| assert_as_a_whole(text));
}

/// Finished code keeps its colors while the rest is written; a diagram still waits for the end.
#[test]
fn only_the_open_code_of_a_reply_is_scanned_again() {
    use crate::markdown::parse_cache::{
        clear_caches, is_syntax_cache_enabled, syntax_cache_stats, with_final_blocks,
        with_syntax_cache,
    };
    use crate::syntax::tokenize_code;
    clear_caches();
    with_syntax_cache(false, || {
        let first = with_final_blocks(true, || {
            assert!(!is_syntax_cache_enabled());
            // A list whose last entry holds code is as finished as the list.
            with_final_blocks(false, || tokenize_code("let a = 1;", "rust"))
        });
        let again = with_final_blocks(true, || tokenize_code("let a = 1;", "rust"));
        assert!(Arc::ptr_eq(&first, &again));
        with_final_blocks(false, || tokenize_code("let b", "rust"));
        assert_eq!(syntax_cache_stats().0, 1);
    });
    clear_caches();
}

/// Count only the visible parser, not the fresh parse used to check each update.
fn checked_parse(input: &str, streaming: bool) -> (Blocks, u64, u64) {
    let before = wings_ui::work::so_far();
    let blocks = parse(input, streaming);
    let after = wings_ui::work::so_far();
    let fresh = parse_reply(input);
    assert!(
        blocks.iter().eq(&fresh),
        "different blocks at {} bytes",
        input.len()
    );
    assert_eq!(beside(blocks.iter()), beside(&fresh));
    (
        blocks,
        after.parses - before.parses,
        after.parsed_bytes - before.parsed_bytes,
    )
}

fn example(rows: usize) -> String {
    format!("An example.\n\n```ts\n{}", "const a = 1;\n".repeat(rows))
}

#[test]
fn growing_code_only_parses_the_seed_and_close() {
    let mut large = String::from("An example.\n\n```ts\nexport const categories = [\n");
    for i in 0..2_000 {
        large +=
            &format!("  {{ id: {i}, slug: 'item-{i}', label: 'Category {i}', visible: true }},\n");
    }
    large += "];\n";
    let mut totals = Vec::new();
    for mut input in [example(300), large] {
        let start = input.len();
        assert_eq!(checked_parse(&input, true).1, 1);
        let (mut parses, mut parsed, mut joined) = (0, 0, 0);
        for n in 0..50 {
            input += &format!("const row{n} = `value`;\n");
            let (blocks, calls, bytes) = checked_parse(&input, true);
            parses += calls;
            parsed += bytes;
            let Block::CodeBlock { lang, code } = &blocks[1] else {
                panic!("expected code")
            };
            assert_eq!(lang.as_deref(), Some("ts"));
            // The Copy Code action takes this string verbatim, without the final LF.
            assert_eq!(
                code,
                input
                    .strip_prefix("An example.\n\n```ts\n")
                    .unwrap()
                    .strip_suffix('\n')
                    .unwrap()
            );
            joined += calls * code.len() as u64;
        }
        eprintln!(
            "seed={start} added={} parses={parses} parsed={parsed} joined={joined}",
            input.len() - start
        );
        totals.push((parses, parsed));
        input += "``";
        checked_parse(&input, true);
        input += "`\n\nDone.";
        let (closed, calls, _) = checked_parse(&input, true);
        assert_eq!(calls, 1);
        assert_eq!(closed.len(), 3);
        checked_parse(&input, false);
    }
    assert_eq!(totals, [(0, 0), (0, 0)]);
}

/// The selectable code rows can outlive a paint while the user is copying a range.
fn selected_code(code: &str, lang: Option<&str>) -> String {
    use crate::selection::{
        BlockKind, SelectionBlockId, SelectionInner, SelectionPoint, ext::CachedBlock,
        extract_selected_text,
    };
    use crate::syntax::highlight_lines_data;
    let lines = crate::markdown::with_syntax_cache(false, || {
        highlight_lines_data(code, lang, &wings_ui::Theme::dark())
    });
    let pinned_blocks: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(i, (text, _))| CachedBlock {
            id: SelectionBlockId {
                msg_idx: 0,
                block_seq: i as u32,
            },
            msg_idx: 0,
            msg_id: Arc::from("reply"),
            kind: BlockKind::CodeLine,
            text: Arc::from(text.as_str()),
        })
        .collect();
    let end = pinned_blocks.last().unwrap();
    let inner = SelectionInner {
        anchor: Some(SelectionPoint {
            id: pinned_blocks[0].id,
            msg_id: Arc::from("reply"),
            byte: 0,
        }),
        head: Some(SelectionPoint {
            id: end.id,
            msg_id: Arc::from("reply"),
            byte: end.text.len(),
        }),
        pinned_blocks,
        ..Default::default()
    };
    extract_selected_text(&inner, &[])
}

#[test]
fn open_code_keeps_copy_text_and_selectable_lines_through_split_markers() {
    for (opener, language, marker) in [("```", None, "`"), ("~~~rs title", Some("rs"), "~")] {
        let head = format!("{opener}\n");
        let mut input = format!("{head}{}", "   α  \n".repeat(320));
        assert_eq!(checked_parse(&input, true).1, 1);
        for delta in ["   ", "日", "\n", "\n\n", "\t ", "\n  ", marker, marker] {
            input += delta;
            let (blocks, calls, _) = checked_parse(&input, true);
            assert_eq!(calls, 0);
            let Block::CodeBlock { code, lang } = &blocks[0] else {
                panic!("expected code")
            };
            let raw = &input[head.len()..];
            let copied = raw.strip_suffix('\n').unwrap_or(raw);
            assert_eq!(code, copied);
            assert_eq!(lang.as_deref(), language);
            assert_eq!(selected_code(code, lang.as_deref()), copied);
        }
        input += marker;
        assert_eq!(checked_parse(&input, true).1, 1);
        input += "\n\nAfter the fence.";
        assert_eq!(checked_parse(&input, true).0.len(), 2);
    }
}

#[test]
fn ambiguous_or_transformed_fences_use_the_parser() {
    for delta in [
        "[^note]: example\n",
        "\r\n",
        "```\n",
        "````\n",
        "   ``` \t",
        "<details>",
    ] {
        let mut input = example(200);
        checked_parse(&input, true);
        input += delta;
        assert_eq!(checked_parse(&input, true).1, 1);
    }
    let mut input = example(200);
    for delta in [
        "[",
        "^",
        "name]: text",
        "\n```\n\nNote[^name].\n\n[^name]: text",
    ] {
        input += delta;
        assert_eq!(checked_parse(&input, true).1, 1);
    }
    for mut input in [
        example(200).replace('\n', "\r\n"),
        format!("```{}", "a".repeat(PIECE)),
        format!("- item\n\n  ```ts\n{}", "  code\n".repeat(350)),
        format!("See [^x]\n\n[^x]: note\n\n{}", example(200)),
        format!("<details>\n\n{}", example(200)),
    ] {
        checked_parse(&input, true);
        input += "more";
        assert_eq!(checked_parse(&input, true).1, 1);
    }
}

#[test]
fn diagrams_keep_the_parsers_closure_state() {
    for tag in ["mermaid", "MMD,no_run", "svg"] {
        let mut input = format!("```{tag}\ngraph TD\n{}", "A --> B\n".repeat(300));
        for (delta, open) in [("", true), ("B --> C\n``", true), ("`", false)] {
            input += delta;
            let (blocks, calls, _) = checked_parse(&input, true);
            assert_eq!(calls, 1);
            let Block::CodeBlock { code, .. } = &blocks[0] else {
                panic!("expected diagram")
            };
            assert_eq!(crate::mermaid::is_fence_unclosed(code), open);
        }
    }
}

#[test]
fn changing_the_header_body_or_final_lf_invalidates_the_prefix() {
    let initial = example(250);
    checked_parse(&initial, true);
    let mut same_size = initial.replacen("An example.", "An excerpt.", 1);
    assert_eq!(same_size.len(), initial.len());
    assert_eq!(checked_parse(&same_size, true).1, 1);
    same_size += "another line";
    assert_eq!(checked_parse(&same_size, true).1, 0);
    for mut update in [
        initial.replacen("An example.", "My example.", 1),
        initial.replacen("ts", "js", 1),
        initial.replacen("a = 1", "b = 1", 1),
        format!("{}界", initial.trim_end()),
    ] {
        checked_parse(&initial, true);
        update += "next";
        assert_eq!(checked_parse(&update, true).1, 1);
        update += "!";
        assert_eq!(checked_parse(&update, true).1, 0);
    }
}

#[test]
fn repaint_reuses_the_exact_open_fence_even_with_a_newer_shorter_reply() {
    let shorter = example(240);
    let input = format!("{shorter}let name = '港';\n``");
    let first = checked_parse(&input, true).0;
    let (repaint, calls, bytes) = checked_parse(&input, true);
    assert_eq!((calls, bytes), (0, 0));
    assert!(Arc::ptr_eq(&first.pieces[0], &repaint.pieces[0]));
    drop(repaint);
    assert_eq!(checked_parse(&input.replace('港', "湾"), true).1, 1);

    // Another reader's reply is a prefix, not the tip we want to grow.
    checked_parse(&shorter, true);
    let again = checked_parse(&input, true).0;
    assert!(Arc::ptr_eq(&first.pieces[0], &again.pieces[0]));
    drop(again);
    assert_eq!(Arc::strong_count(&first.pieces[0]), 2); // paint and tip only
    assert_eq!(checked_parse(&(input + "`"), true).1, 1);
    assert_eq!(checked_parse(&shorter, true).1, 0);
}

#[test]
fn interleaved_open_blocks_keep_one_tip_each_and_never_change_old_copies() {
    use crate::markdown::parse_cache::{
        clear_caches, markdown_cache_contains, markdown_cache_stats,
    };
    clear_caches();
    let mut left = example(310);
    let mut right = left.replacen("ts", "js", 1);
    let saved = checked_parse(&left, true).0;
    let original = parse_reply(&left);
    checked_parse(&right, true);
    for _ in 0..8 {
        for input in [&mut left, &mut right] {
            input.push_str("update\n");
            assert_eq!(checked_parse(input, true).1, 0);
        }
    }
    assert!(saved.iter().eq(&original));
    assert_eq!(markdown_cache_stats().0, 0);
    let settled = checked_parse(&left, false);
    assert_eq!(settled.1, 1);
    assert!(markdown_cache_contains(&left));
    let again = checked_parse(&left, false);
    assert_eq!(again.1, 0);
    assert!(Arc::ptr_eq(&settled.0.pieces[0], &again.0.pieces[0]));
}

#[test]
fn fence_tips_expire_and_oversize_sources_bypass_them() {
    use crate::markdown::parse_cache::MAX_MARKDOWN_ENTRY_BYTES;
    let first = example(333);
    checked_parse(&first, true);
    for n in 0..fence::MAX_FENCES {
        checked_parse(
            &first.replacen("An example.", &format!("File {n}."), 1),
            true,
        );
    }
    assert_eq!(checked_parse(&(first + "more"), true).1, 1);
    let mut huge = String::from("```rs\n");
    huge += &"x".repeat(MAX_MARKDOWN_ENTRY_BYTES - huge.len());
    checked_parse(&huge, true);
    huge.push('!');
    assert_eq!(checked_parse(&huge, true).1, 1);
    huge.push('!');
    assert_eq!(checked_parse(&huge, true).1, 1);
}

#[test]
fn literal_runs_end_before_inline_markup_even_while_typing() {
    use crate::markdown::{Inline, parse_inlines};

    let prefix = "There’s 水 🌊 here. ";
    for markup in [
        "\\*",
        "`code`",
        "$x$",
        "![art](https://example.test/a.png)",
        "[link](https://example.test)",
        "<br>",
        "*bold*",
        "_em_",
        "~~old~~",
        "https://example.test",
        "http://example.test",
    ] {
        for (end, _) in markup.char_indices().chain([(markup.len(), ' ')]) {
            let part = &markup[..end];
            let mut expected = vec![Inline::Text(prefix.to_owned())];
            for inline in parse_inlines(part) {
                match inline {
                    Inline::Text(text) => crate::markdown::push_text(&mut expected, &text),
                    other => expected.push(other),
                }
            }
            assert_eq!(
                parse_inlines(&format!("{prefix}{part}")),
                expected,
                "{part}"
            );
        }
    }
}
