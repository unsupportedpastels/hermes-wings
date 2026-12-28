//! Deterministic unit tests for nested markdown lists, bullet discs, collapsed list margins,
//! `parse_cache` round-trips, and ordinary external-link brand icon resolution/plumbing.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AlignItems, CursorStyle, Display, FlexDirection, IntoElement, JustifyContent, Styled,
    WhiteSpace, px,
};
use wings_icons::generated::Icon;
use wings_ui::Theme;

use super::inline_flow::InlineFlow;
use super::link_brand::{
    BRAND_LINK_CHROME_W_PX, BRAND_LINK_GAP_PX, BRAND_LINK_ICON_SIZE_PX, BRAND_LINK_OPACITY,
    LinkBrand, brand_icon_for_url, build_brand_link_icon, link_el_with_brand,
    push_inline_link_with_brand, resolve_link_brand,
};
use super::{BlockRenderCtx, chip_subpixel_label, render_blocks, shared_link_click};
use crate::markdown::list::{
    BULLET_DOT_OFFSET_X_PX, BULLET_DOT_SIZE_PX, LIST_ITEM_GAP_PX, LIST_ITEM_INSET_PX,
    LIST_MARKER_FONT_SIZE_PX, LIST_MARKER_GUTTER_PX, MAX_LIST_DEPTH, build_bullet_dot,
    build_list_marker, effective_trailing_margin, render_list, render_list_item,
    render_list_item_children,
};
use crate::markdown::parse_cache::{
    clear_caches, markdown_cache_contains, markdown_cache_stats, parse_markdown_cached,
    parse_markdown_for_message,
};
use crate::markdown::{Block, Inline, ListItem, parse_markdown};
use crate::model::{ActionHandler, TranscriptState};
use crate::user_text::InlineStyle;

fn noop() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

fn txt(s: &str) -> Vec<Inline> {
    vec![Inline::Text(s.into())]
}

#[test]
fn blank_lines_space_a_list_out_instead_of_splitting_it() {
    let list = |md: &str| match parse_markdown(md).remove(0) {
        Block::BulletList(items) | Block::OrderedList { items, .. } => items,
        other => panic!("{other:?}"),
    };
    let loose = |md: &str| -> Vec<bool> { list(md).iter().map(|i| i.lead().2).collect() };
    // One blank line spaces every item, as in a browser.
    assert_eq!(loose("1. a\n2. b\n\n3. c"), [true; 3]);
    assert_eq!(loose("- a\n  - x\n\n- b"), [true; 2]);
    assert_eq!(loose("- a\n\n  more\n- b"), [true; 2]);
    assert_eq!(loose("- a\n- b\n\ntext"), [false; 2]);
    let items = list("1. a\n\n   - x\n\n1. b");
    let (text, below, _) = items[0].lead();
    assert_eq!(text, txt("a"));
    assert!(matches!(below, [Block::BulletList(x)] if x.len() == 1));
    // Another kind of list, a rule or text ends it.
    for (md, blocks) in [
        ("- a\n\n* b", 2),
        ("1. a\n\n1) b", 2),
        ("- a\n\n1. b", 2),
        ("- a\n\n- - -", 2),
        ("- a\n\nb\n\n- c", 3),
    ] {
        assert_eq!(parse_markdown(md).len(), blocks, "{md}");
    }
    // Paragraph distance before the list and between its items.
    let block = |md: &str| parse_markdown(md).remove(0);
    let margin = super::block_vertical_margins;
    assert_eq!(margin(&block("- a\n\n- b")).0, 12.0);
    assert_eq!(margin(&block("- a\n- b")).0, 4.0);
}

#[test]
fn nested_two_and_three_level_lists_preserve_hierarchy_and_continuations() {
    let md = "\
- **Minor findings**
  - Finding one
  - Finding two
    wrapped line
  - Finding three
  - Finding four
- **Verification**
  - Check 1
  - Check 2
  - Check 3
  - Check 4
  - Check 5
  - Check 6
- Merge note
- Slack note
";
    let blocks = parse_markdown(md);
    let [Block::BulletList(parents)] = blocks.as_slice() else {
        panic!("expected single outer bullet list, got {blocks:?}");
    };
    assert_eq!(parents.len(), 4);
    assert_eq!(
        parents[0].inlines,
        vec![Inline::Bold(txt("Minor findings"))]
    );
    let [Block::BulletList(minor)] = parents[0].children.as_slice() else {
        panic!("expected child list under Minor findings: {:?}", parents[0]);
    };
    assert_eq!(minor.len(), 4);
    assert_eq!(minor[1].inlines, txt("Finding two\nwrapped line"));
    let [Block::BulletList(verify)] = parents[1].children.as_slice() else {
        panic!("expected child list under Verification: {:?}", parents[1]);
    };
    assert_eq!(verify.len(), 6);
    assert!(parents[2].children.is_empty() && parents[2].inlines == txt("Merge note"));
    assert!(parents[3].children.is_empty() && parents[3].inlines == txt("Slack note"));

    // 3-level nesting with both 2-space and 4-space indentation, plus tab indentation.
    for sample in [
        "- L0\n  - L1\n    - L2\n- L0b",
        "- L0\n    - L1\n        - L2\n- L0b",
        "- L0\n\t- L1\n\t\t- L2\n- L0b",
    ] {
        let parsed = parse_markdown(sample);
        let [Block::BulletList(root)] = parsed.as_slice() else {
            panic!("expected root list for {sample:?}, got {parsed:?}");
        };
        assert_eq!(root.len(), 2, "sample={sample:?}");
        let [Block::BulletList(l1)] = root[0].children.as_slice() else {
            panic!("expected L1 list for {sample:?}");
        };
        let [Block::BulletList(l2)] = l1[0].children.as_slice() else {
            panic!("expected L2 list for {sample:?}");
        };
        assert_eq!(l2, &[ListItem::inline(txt("L2"))], "sample={sample:?}");
        assert_eq!(root[1], ListItem::inline(txt("L0b")), "sample={sample:?}");
    }
}

#[test]
fn mixed_ordered_unordered_starts_tasks_rules_and_depth_cap() {
    let md = "\
1. First
   - Sub A
   - Sub B
2. Second
   5. Five
   6. Six

- Outer
  3. Three
  4. Four

1. Ordered
  - Peer under content col

- [ ] Parent task
  - [x] Done child
  - [ ] Open child

- Before rule
- - -
";
    let blocks = parse_markdown(md);
    assert_eq!(blocks.len(), 5, "got {blocks:?}");
    let Block::OrderedList { start: 1, items } = &blocks[0] else {
        panic!("expected ordered list 1");
    };
    assert_eq!(items.len(), 2);
    assert!(matches!(items[0].children.as_slice(), [Block::BulletList(xs)] if xs.len() == 2));
    assert!(matches!(
        items[1].children.as_slice(),
        [Block::OrderedList { start: 5, items: xs }] if xs.len() == 2
    ));

    let Block::BulletList(outer) = &blocks[1] else {
        panic!("expected bullet list");
    };
    assert!(matches!(
        outer[0].children.as_slice(),
        [Block::OrderedList { start: 3, items: xs }] if xs.len() == 2
    ));

    assert!(matches!(&blocks[2], Block::OrderedList { start: 1, items } if items.len() == 1));
    // Blank lines between items of one kind do not end their list.
    let Block::BulletList(tasks) = &blocks[3] else {
        panic!("expected task list");
    };
    assert_eq!(tasks.len(), 3);
    assert!(matches!(tasks[1].lead().1, [Block::BulletList(xs)] if xs.len() == 2));
    assert_eq!(blocks[4], Block::Rule);

    // Deeper than MAX_LIST_DEPTH flattens cleanly without panicking or dropping text.
    let mut deep = String::new();
    for level in 0..=(MAX_LIST_DEPTH + 4) {
        deep.push_str(&"  ".repeat(level));
        deep.push_str(&format!("- node{level}\n"));
    }
    let parsed_deep = parse_markdown(&deep);
    assert!(matches!(parsed_deep.as_slice(), [Block::BulletList(_)]));
    assert!(format!("{parsed_deep:?}").contains(&format!("node{}", MAX_LIST_DEPTH + 4)));
}

#[test]
fn bullet_dot_is_filled_disc_and_nested_margins_collapse_without_doubling() {
    assert_eq!(LIST_MARKER_GUTTER_PX + LIST_ITEM_INSET_PX, 20.0);
    assert_eq!(BULLET_DOT_SIZE_PX, 4.5);
    assert_eq!(BULLET_DOT_OFFSET_X_PX, 5.75);
    assert_eq!(LIST_ITEM_GAP_PX, 2.0);
    assert_eq!(LIST_MARKER_FONT_SIZE_PX, 11.9);

    let state = TranscriptState::default();
    let handler = noop();
    for theme in [Theme::dark(), Theme::light()] {
        let mut dot = build_bullet_dot(&theme);
        let ds = dot.style();
        assert_eq!(ds.size.width, Some(px(4.5).into()));
        assert_eq!(ds.size.height, Some(px(4.5).into()));
        assert_eq!(ds.background, Some(theme.text_secondary().into()));
        assert_eq!(ds.border_widths.top, None);
        assert_eq!(ds.border_widths.left, None);
        assert!(ds.corner_radii.top_left.is_some());

        let mut marker = build_list_marker(None, 0, &theme);
        let ms = marker.style();
        assert_eq!(ms.size.width, Some(px(18.0).into()));
        assert_eq!(ms.min_size.width, Some(px(18.0).into()));
        assert_eq!(ms.size.height, Some(px(22.4).into()));
        assert_eq!(ms.padding.left, Some(px(5.75).into()));
        assert_eq!(ms.align_items, Some(AlignItems::Center));
        assert_eq!(ms.justify_content, Some(JustifyContent::Start));
        let _ = (dot.into_any_element(), marker.into_any_element());
    }

    let theme = Theme::dark();
    let mut ctx = BlockRenderCtx {
        message_id: "m",
        code_index: 0,
        state: &state,
        theme: &theme,
        handler: &handler,
        bounds_sink: None,
    };
    let grandchild = Block::BulletList(vec![ListItem::inline(txt("g1"))]);
    let child_list = Block::BulletList(vec![ListItem {
        inlines: txt("c1"),
        children: vec![grandchild],
    }]);
    assert_eq!(effective_trailing_margin(&child_list), 4.0);

    let (mut with_lead, mb) =
        render_list_item_children(std::slice::from_ref(&child_list), "m-li0", true, &mut ctx)
            .expect("children");
    assert_eq!(with_lead.style().margin.top, Some(px(4.0).into()));
    assert_eq!(mb, 4.0);
    let _ = with_lead.into_any_element();

    let (mut no_lead, _) =
        render_list_item_children(std::slice::from_ref(&child_list), "m-li1", false, &mut ctx)
            .expect("children");
    assert_eq!(no_lead.style().margin.top, None);
    let _ = no_lead.into_any_element();

    let parent_item = ListItem {
        inlines: txt("p1"),
        children: vec![child_list],
    };
    // Non-last parent with nested list: 2px list gap + 2px mb = 4px collapsed (not additive).
    let mut mid_row = render_list_item("m-li0", None, 0, &parent_item, true, &mut ctx);
    assert_eq!(mid_row.style().gap.width, Some(px(2.0).into()));
    assert_eq!(mid_row.style().margin.bottom, Some(px(2.0).into()));
    // Last parent with nested list: 0px extra mb so outer 4px bottom margin is not doubled.
    let mut last_row = render_list_item("m-li1", None, 1, &parent_item, false, &mut ctx);
    assert_eq!(last_row.style().margin.bottom, None);

    // Nested heading (mb=8) before a sibling item collapses to 8px (2px gap + 6px mb).
    let heading_item = ListItem {
        inlines: txt("p"),
        children: vec![Block::Heading {
            level: 3,
            inlines: txt("h"),
        }],
    };
    let mut heading_row = render_list_item("m-h", None, 0, &heading_item, true, &mut ctx);
    assert_eq!(heading_row.style().margin.bottom, Some(px(6.0).into()));

    // Nested code block increments shared `code_index`; empty streaming fence is skipped.
    let code_item = ListItem {
        inlines: txt("code"),
        children: vec![
            Block::CodeBlock {
                lang: None,
                code: "   ".into(),
            },
            Block::CodeBlock {
                lang: Some("rs".into()),
                code: "let x = 1;".into(),
            },
        ],
    };
    let start_idx = ctx.code_index;
    let mut list = render_list("m-ul", None, &[code_item], &mut ctx);
    assert_eq!(ctx.code_index, start_idx + 2);
    assert_eq!(list.style().padding.left, Some(px(0.0).into()));
    assert_eq!(list.style().gap.height, Some(px(2.0).into()));

    let mut rendered = render_blocks(
        &parse_markdown("- p1\n  - c1\n    - g1\n"),
        "m-end",
        &state,
        &theme,
        |_, _, _| {},
    );
    assert_eq!(rendered.style().padding.bottom, Some(px(4.0).into()));
    let _ = (
        mid_row.into_any_element(),
        last_row.into_any_element(),
        heading_row.into_any_element(),
        list.into_any_element(),
        rendered.into_any_element(),
    );
}

#[test]
fn parse_cache_round_trips_nested_lists_and_counts_descendants() {
    clear_caches();
    let shallow = "- parent\n";
    let nested = "- parent\n  - child one\n  - child two\n    - grandchild\n";
    let s1 = parse_markdown_cached(shallow);
    let (_, shallow_bytes) = markdown_cache_stats();
    clear_caches();

    let n1 = parse_markdown_cached(nested);
    let n2 = parse_markdown_cached(nested);
    assert!(Arc::ptr_eq(&n1, &n2));
    assert_eq!(n1.as_ref(), parse_markdown(nested).as_slice());
    let (count, nested_bytes) = markdown_cache_stats();
    assert_eq!(count, 1);
    assert!(nested_bytes > shallow_bytes);
    assert!(!s1.is_empty());

    let streaming = "- parent\n  - streaming child\n";
    let st = parse_markdown_for_message(streaming, true);
    assert_eq!(st.as_ref(), parse_markdown(streaming).as_slice());
    assert!(!markdown_cache_contains(streaming));
    assert_eq!(markdown_cache_stats(), (1, nested_bytes));
    clear_caches();
}

#[test]
fn ordinary_link_brand_resolution_chrome_width_and_tracked_chip_precedence() {
    assert_eq!(BRAND_LINK_ICON_SIZE_PX, 12.25);
    assert_eq!(BRAND_LINK_GAP_PX, 3.5);
    assert_eq!(BRAND_LINK_CHROME_W_PX, 15.75);
    assert_eq!(BRAND_LINK_OPACITY, 0.8);

    for gh in [
        "https://github.com/acme/repo",
        "http://github.com/acme/repo/issues/12",
        "https://github.com/acme/repo/commit/abcdef12",
        "https://WWW.GITHUB.COM/acme/repo",
        "https://gist.github.com/acme/123",
        "https://api.github.com:443/repos/acme/repo",
        "https://docs.github.io/guide",
        "https://raw.githubusercontent.com/acme/repo/main/README.md",
    ] {
        assert_eq!(resolve_link_brand(gh), Some(LinkBrand::GitHub), "url={gh}");
    }
    for non_gh in [
        "https://example.com/docs",
        "https://notgithub.com/acme/repo",
        "https://github.com.evil.com/acme",
        "https://github.com@evil.com/acme",
        "https://.github.com/acme",
        "https://github.com./acme",
        "https://github.com\\evil.com",
        "javascript:alert('https://github.com')",
        "file:///github.com/acme",
        "data:text/html,https://github.com",
        "mailto:user@github.com",
        "https://",
        "https://[::1]/github.com",
    ] {
        assert_eq!(resolve_link_brand(non_gh), None, "url={non_gh}");
    }
    assert_eq!(LinkBrand::GitHub.icon(), Some(Icon::Github));
    assert_eq!(
        brand_icon_for_url("https://github.com/acme/repo"),
        Some(Icon::Github)
    );

    // Tracked PR URLs stay on the PR-chip path (no double icon); issue/commit URLs do not.
    for pr_url in [
        "https://github.com/acme/repo/pull/42",
        "https://github.com/acme/repo/pull/42#pullrequestreview-999",
    ] {
        assert_eq!(
            chip_subpixel_label(&Inline::Link {
                label: "review comment".into(),
                url: pr_url.into(),
            }),
            Some("review comment".into())
        );
    }
    assert_eq!(
        chip_subpixel_label(&Inline::Link {
            label: "issue".into(),
            url: "https://github.com/acme/repo/issues/1".into(),
        }),
        None
    );

    let handler = noop();
    let click = shared_link_click("https://github.com/acme/repo/issues/1", &handler).unwrap();
    for theme in [Theme::dark(), Theme::light()] {
        let mut glyph = build_brand_link_icon(Icon::Globe, theme.text_brand());
        let gs = glyph.style();
        assert_eq!(gs.size.width, Some(px(12.25).into()));
        assert_eq!(gs.size.height, Some(px(12.25).into()));
        assert_eq!(gs.margin.right, Some(px(3.5).into()));
        assert_eq!(gs.text.color, Some(theme.text_brand().opacity(0.8)));

        let mut branded = link_el_with_brand("b", "issue", Some(&click), Some(Icon::Globe), &theme);
        let mut bs = gpui::Style::default();
        gpui::Refineable::refine(&mut bs, branded.style());
        assert_eq!(bs.display, Display::Flex);
        assert_eq!(bs.flex_direction, FlexDirection::Row);
        assert_eq!(bs.align_items, Some(AlignItems::Center));
        assert_eq!(branded.style().text.white_space, Some(WhiteSpace::Nowrap));
        assert_eq!(bs.mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(branded.style().text.color, Some(theme.primary()));

        let mut rejected = link_el_with_brand("r", "issue", None, Some(Icon::Globe), &theme);
        let rs = rejected.style();
        assert_eq!(rs.display, None);
        assert_eq!(rs.mouse_cursor, None);
        assert_eq!(rs.text.color, Some(theme.text_primary()));
        let _ = (
            glyph.into_any_element(),
            branded.into_any_element(),
            rejected.into_any_element(),
        );
    }

    let theme = Theme::dark();
    let mut flow = InlineFlow::new();
    push_inline_link_with_brand(
        &mut flow,
        "l1",
        "first second third",
        Some(&click),
        Some(Icon::Globe),
        InlineStyle::default(),
        &theme,
    );
    assert_eq!(
        flow.widget_chrome_widths(),
        vec![Some(15.75), Some(0.0), Some(0.0)]
    );
    assert_eq!(Rc::strong_count(&handler), 2);
    drop(flow);

    let mut lead_ws = InlineFlow::new();
    push_inline_link_with_brand(
        &mut lead_ws,
        "l2",
        "  first second",
        Some(&click),
        Some(Icon::Globe),
        InlineStyle::default(),
        &theme,
    );
    assert_eq!(
        lead_ws.widget_chrome_widths(),
        vec![Some(0.0), Some(15.75), Some(0.0)]
    );

    let (mut empty, mut spaces) = (InlineFlow::new(), InlineFlow::new());
    for (f, id, lbl) in [(&mut empty, "le", ""), (&mut spaces, "ls", "   ")] {
        push_inline_link_with_brand(
            f,
            id,
            lbl,
            Some(&click),
            Some(Icon::Globe),
            InlineStyle::default(),
            &theme,
        );
    }
    assert_eq!(empty.widget_chrome_widths(), vec![None]);
    assert_eq!(spaces.widget_chrome_widths(), vec![Some(0.0)]);

    let mut invalid = InlineFlow::new();
    push_inline_link_with_brand(
        &mut invalid,
        "l3",
        "first second",
        None,
        Some(Icon::Globe),
        InlineStyle::default(),
        &theme,
    );
    assert_eq!(invalid.widget_chrome_widths(), vec![Some(0.0), Some(0.0)]);
    // Shared `click` allocation budget: `handler` is cloned only once across all split segments,
    // and direct `Stateful<Div>` wrappers release it on drop (before entering GPUI's `AnyElement` arena).
    assert_eq!(Rc::strong_count(&handler), 2);
    drop((lead_ws, invalid, click));
    let drop_handler = noop();
    let drop_click =
        shared_link_click("https://github.com/acme/repo/issues/2", &drop_handler).unwrap();
    let seg_a = link_el_with_brand("da", "one ", Some(&drop_click), Some(Icon::Globe), &theme);
    let seg_b = link_el_with_brand("db", "two", Some(&drop_click), None, &theme);
    assert_eq!(
        (
            Rc::strong_count(&drop_handler),
            Rc::strong_count(&drop_click)
        ),
        (2, 3)
    );
    drop((seg_a, seg_b, drop_click));
    assert_eq!(Rc::strong_count(&drop_handler), 1);

    // Code-wrapped GitHub URL stays `Inline::Code`, never an `Inline::Link`.
    let blocks = parse_markdown("See `https://github.com/acme/repo/issues/1`.");
    assert_eq!(
        blocks,
        vec![Block::Paragraph(vec![
            Inline::Text("See ".into()),
            Inline::Code("https://github.com/acme/repo/issues/1".into()),
            Inline::Text(".".into()),
        ])]
    );
}

#[test]
fn unindented_table_directly_under_list_stays_lazy_text_like_remark_gfm() {
    let no_blank =
        "10. Inline in a table:\n| Name | Formula |\n| --- | --- |\n| Area | $\\pi r^2$ |";
    let blocks = parse_markdown(no_blank);
    assert_eq!(
        blocks.len(),
        1,
        "no blank line must stay inside list: {blocks:?}"
    );
    let Block::OrderedList { items, .. } = &blocks[0] else {
        panic!("expected OrderedList, got {blocks:?}");
    };
    assert!(items[0].children.is_empty());
    assert!(
        items[0]
            .inlines
            .iter()
            .any(|i| matches!(i, Inline::Text(t) if t.contains("| Name | Formula |")))
    );

    let bullet_no_blank = "- Item\n| A | B |\n| - | - |\n| 1 | 2 |";
    let bblocks = parse_markdown(bullet_no_blank);
    assert_eq!(bblocks.len(), 1, "{bblocks:?}");
    assert!(matches!(bblocks[0], Block::BulletList(_)));

    let with_blank =
        "10. Inline in a table:\n\n| Name | Formula |\n| --- | --- |\n| Area | $\\pi r^2$ |";
    let wblocks = parse_markdown(with_blank);
    assert_eq!(wblocks.len(), 2, "{wblocks:?}");
    assert!(matches!(wblocks[0], Block::OrderedList { .. }));
    assert!(matches!(wblocks[1], Block::Table { .. }));

    // Indented table under a list item still becomes a nested table (matching remark-gfm).
    let indented = "10. Inline:\n    | A | B |\n    | - | - |\n    | 1 | 2 |";
    let iblocks = parse_markdown(indented);
    let Block::OrderedList { items, .. } = &iblocks[0] else {
        panic!("expected OrderedList: {iblocks:?}");
    };
    assert!(matches!(
        items[0].children.as_slice(),
        [Block::Table { .. }]
    ));

    // Pipe handling inside a real GFM table matches remark-gfm: raw `|` splits, `\|` stays.
    let raw = parse_markdown("| Expr | B |\n| --- | --- |\n| $|r| < 1$ | 1 |");
    let Block::Table { rows, .. } = &raw[0] else {
        panic!("expected Table: {raw:?}");
    };
    assert_eq!(
        rows[0].len(),
        4,
        "raw unescaped | splits cell in GFM: {:?}",
        rows[0]
    );

    let esc = parse_markdown("| Expr | B |\n| --- | --- |\n| $\\|r\\| < 1$ | 1 |");
    let Block::Table { rows: erows, .. } = &esc[0] else {
        panic!("expected Table: {esc:?}");
    };
    assert_eq!(
        erows[0].len(),
        2,
        "escaped \\| stays in one cell: {:?}",
        erows[0]
    );
    assert!(matches!(erows[0][0].as_slice(), [Inline::Math(m)] if m == r"\|r\| < 1"));
}
