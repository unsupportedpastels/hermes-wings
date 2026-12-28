use std::rc::Rc;

use gpui::{InteractiveElement, IntoElement, Styled, div, point, px};
use wings_ui::Theme;

use super::{
    FIND_BAR_LAYER_PRIORITY, FindActionHandler, FindMatch, FindState, MAX_FIND_MATCHES,
    build_find_bar_surface, highlight_row, intra_row_scroll_offset, is_message_reasoning_visible,
    measured_message_height_px, message_searchable_len_in, message_searchable_text,
    message_searchable_text_in, recompute_transcript, render_find_bar,
    resolve_match_intra_offset_px, search_messages, search_transcript,
};
use crate::model::{
    ApprovalCardModel, ClarifyCardModel, ErrorCardItem, MessageRole, ToolCallItem,
    TranscriptMessage, TranscriptState,
};

fn msg(id: &str, role: MessageRole, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role,
        content: content.into(),
        ..TranscriptMessage::default()
    }
}

#[test]
fn search_is_case_insensitive_skips_empty_and_hidden_and_includes_tool_outputs() {
    let tool = ToolCallItem {
        id: "t1".into(),
        title: "Run Cargo".into(),
        stdout: Some("Found NEEDLE in stdout".into()),
        stderr: Some("needle stderr".into()),
        ..ToolCallItem::default()
    };

    let mut hidden_tool_msg = msg("m-hidden", MessageRole::Assistant, "");
    let hidden_tool = ToolCallItem {
        id: "t-hidden".into(),
        stdout: Some("needle inside collapsed work".into()),
        ..ToolCallItem::default()
    };
    hidden_tool_msg.tool_calls.push(hidden_tool);

    let mut err_msg = msg("m-err", MessageRole::Assistant, "ignored raw needle");
    err_msg.error_card = Some(ErrorCardItem {
        title: "Error card".into(),
        body: "Visible needle body".into(),
        ..ErrorCardItem::default()
    });

    let mut with_tool = msg("m-asst", MessageRole::Assistant, "Final answer");
    with_tool.tool_calls.push(tool);

    let messages = vec![
        msg("m-empty", MessageRole::User, "   \n\t  "),
        msg("m-user", MessageRole::User, "Hello Needle world"),
        hidden_tool_msg,
        with_tool,
        msg("m-user-2", MessageRole::User, "next turn"),
        err_msg,
    ];

    let hits = search_messages(&messages, "needle");
    let ids: Vec<&str> = hits.iter().map(|h| h.message_id.as_str()).collect();
    // The calls of `m-hidden` and `m-asst` are folded behind the `Worked` line, so both are skipped.
    // `m-err` searches error card body instead of replaced raw `content`.
    assert_eq!(ids, vec!["m-user", "m-err"]);

    for hit in &hits {
        let text = message_searchable_text(&messages[hit.message_index]);
        assert!(text.is_char_boundary(hit.byte_start));
        assert!(text.is_char_boundary(hit.byte_end));
        assert!(text[hit.byte_start..hit.byte_end].eq_ignore_ascii_case("needle"));
    }
    // User message byte offsets align directly with `msg.content`.
    assert_eq!(
        &messages[1].content[hits[0].byte_start..hits[0].byte_end],
        "Needle"
    );

    // Opening a `Worked` line makes the calls behind that line visible and searchable.
    let mut expanded_msgs = messages.clone();
    expanded_msgs[2].work_open = true;
    let first = search_messages(&expanded_msgs, "needle");
    let first: Vec<&str> = first.iter().map(|h| h.message_id.as_str()).collect();
    assert_eq!(first, vec!["m-user", "m-hidden", "m-err"]);
    expanded_msgs[3].work_open = true;
    let expanded_hits = search_messages(&expanded_msgs, "needle");
    let expanded_ids: Vec<&str> = expanded_hits
        .iter()
        .map(|h| h.message_id.as_str())
        .collect();
    assert_eq!(
        expanded_ids,
        vec!["m-user", "m-hidden", "m-asst", "m-asst", "m-err"]
    );
}

#[test]
fn lines_of_a_file_are_searched_and_keep_the_current_match() {
    let old = ["Needle needle", "", "é NEEDLE"];
    let mut find = FindState::default();
    find.open();
    find.set_query("needle");
    find.recompute_lines(old.len(), |at| old[at].to_owned());
    let at = |find: &FindState| {
        let hits = find.matches.iter();
        hits.map(|m| (m.message_index, m.byte_start, m.byte_end))
            .collect::<Vec<_>>()
    };
    assert_eq!(at(&find), [(0, 0, 6), (0, 7, 13), (2, 3, 9)]);
    find.next_match();
    find.next_match();
    // A line that goes away moves the cursor, a match that stays keeps it.
    let new = ["needle", "", "é needle"];
    find.recompute_lines(new.len(), |at| new[at].to_owned());
    assert_eq!((find.counter_label(), at(&find).len()), ("2 / 2".into(), 2));
    find.set_query("");
    find.recompute_lines(new.len(), |at| new[at].to_owned());
    assert!(find.matches.is_empty());
}

#[test]
fn search_handles_unicode_case_folding_and_non_overlapping_boundaries() {
    let messages = vec![
        msg("u1", MessageRole::User, "Café résumé CAFÉ"),
        msg("u2", MessageRole::Assistant, "İstanbul aaaa"),
    ];
    let cafe_hits = search_messages(&messages, "café");
    assert_eq!(cafe_hits.len(), 2);
    assert_eq!(
        &messages[0].content[cafe_hits[0].byte_start..cafe_hits[0].byte_end],
        "Café"
    );
    assert_eq!(
        &messages[0].content[cafe_hits[1].byte_start..cafe_hits[1].byte_end],
        "CAFÉ"
    );

    // Non-overlapping match count matches standard find behavior (`"aaaa"` for `"aa"` -> 2).
    let aa_hits = search_messages(&messages, "aa");
    assert_eq!(aa_hits.len(), 2);
    assert_eq!(
        aa_hits[0],
        FindMatch {
            message_index: 1,
            message_id: "u2".into(),
            byte_start: "İstanbul ".len(),
            byte_end: "İstanbul ".len() + 2,
        }
    );

    // Dotted capital I lowers to 2 scalars (`i\u{307}`); byte span still lands on valid boundary.
    let i_hits = search_messages(&messages, "i");
    assert_eq!(i_hits.len(), 1);
    assert!(messages[1].content.is_char_boundary(i_hits[0].byte_start));
    assert!(messages[1].content.is_char_boundary(i_hits[0].byte_end));
}

#[test]
fn search_caps_at_max_find_matches() {
    let huge = "a".repeat(MAX_FIND_MATCHES + 1_234);
    let messages = vec![msg("m1", MessageRole::Assistant, &huge)];
    let hits = search_messages(&messages, "a");
    assert_eq!(hits.len(), MAX_FIND_MATCHES);
    assert_eq!(
        hits.last().map(|h| h.byte_start),
        Some(MAX_FIND_MATCHES - 1)
    );
}

#[test]
fn find_state_navigation_wrapping_counter_and_lifecycle() {
    let messages = vec![
        msg("m0", MessageRole::User, "alpha one"),
        msg("m1", MessageRole::Assistant, "alpha two alpha three"),
    ];
    let mut state = FindState::default();
    assert!(!state.open);
    assert_eq!(state.counter_label(), "");
    assert_eq!(state.active_match(), None);
    assert_eq!(state.active_message_index(), None);

    state.open();
    assert!(state.open);
    assert_eq!(state.counter_label(), "");

    state.set_query("missing");
    state.recompute(&messages);
    assert_eq!(state.counter_label(), "0 / 0");
    assert_eq!(state.next_match(), None);
    assert_eq!(state.prev_match(), None);

    state.set_query("alpha");
    state.recompute(&messages);
    assert_eq!(state.matches.len(), 3);
    assert_eq!(state.counter_label(), "1 / 3");
    assert_eq!(state.active_message_index(), Some(0));

    // Re-opening while already open preserves query, matches, and active cursor.
    assert_eq!(state.next_match().map(|m| m.message_index), Some(1));
    assert_eq!(state.counter_label(), "2 / 3");
    state.open();
    assert_eq!(state.query, "alpha");
    assert_eq!(state.counter_label(), "2 / 3");

    // Same query preserves active index; appending a new message preserves active match identity.
    state.set_query("alpha");
    let mut extended = messages.clone();
    extended.push(msg("m2", MessageRole::User, "alpha four"));
    state.recompute(&extended);
    assert_eq!(state.counter_label(), "2 / 4");

    // Wrap forward and backward.
    state.next_match();
    state.next_match();
    assert_eq!(state.counter_label(), "4 / 4");
    state.next_match();
    assert_eq!(state.counter_label(), "1 / 4");
    state.prev_match();
    assert_eq!(state.counter_label(), "4 / 4");
    state.prev_match();
    assert_eq!(state.counter_label(), "3 / 4");

    state.close();
    assert!(!state.open);
    assert!(state.query.is_empty());
    assert!(state.matches.is_empty());
    assert_eq!(state.active_index, 0);
    assert_eq!(state.counter_label(), "");
    assert_eq!(state.active_message_index(), None);
}

#[test]
fn search_includes_expanded_reasoning_approval_and_clarify_but_skips_collapsed_reasoning() {
    let mut m = msg("m1", MessageRole::Assistant, "");
    m.reasoning_summary = Some("thought token".into());
    m.reasoning_expanded = false;
    m.approval = Some(ApprovalCardModel::command_card(
        "a1",
        "echo approve",
        "reason",
    ));
    m.clarify = Some(ClarifyCardModel {
        prompt: "Clarify token".into(),
        ..ClarifyCardModel::default()
    });

    assert!(search_messages(std::slice::from_ref(&m), "thought").is_empty());
    assert_eq!(
        search_messages(std::slice::from_ref(&m), "approve").len(),
        1
    );
    assert_eq!(
        search_messages(std::slice::from_ref(&m), "clarify").len(),
        1
    );

    m.reasoning_expanded = true;
    assert_eq!(
        search_messages(std::slice::from_ref(&m), "thought").len(),
        1
    );
}

#[test]
fn highlight_row_is_noop_when_closed_and_find_bar_renders_for_both_themes() {
    let mut state = FindState::default();
    let messages = vec![msg("m0", MessageRole::User, "hello")];
    for theme in [Theme::dark(), Theme::light()] {
        let base = div().debug_selector(|| "orig".to_owned());
        let mut resting = highlight_row(base, 0, &state, &theme);
        assert!(resting.style().background.is_none());

        state.open();
        state.set_query("hello");
        state.recompute(&messages);
        // Inline marks (not a full-row border/tint) highlight matches, keeping row heights unchanged.
        let mut active = highlight_row(div(), 0, &state, &theme);
        assert!(active.style().background.is_none());
        assert!(active.style().border_color.is_none());
        let colors = super::mark_colors(&theme);
        assert_ne!(colors.inactive_bg, colors.active_bg);
        assert_ne!(colors.active_bg, colors.ink);
        assert_ne!(colors.inactive_bg, colors.ink);

        let mut other = highlight_row(div(), 1, &state, &theme);
        assert!(other.style().background.is_none());

        let handler: FindActionHandler = Rc::new(|_, _: &mut gpui::Window, _: &mut gpui::App| {});
        let _surface = build_find_bar_surface(&state, div().into_any_element(), &theme, &handler)
            .into_any_element();
        let _deferred = render_find_bar(
            &state,
            div().into_any_element(),
            point(px(f32::NAN), px(f32::INFINITY)),
            &theme,
            |_, _, _| {},
        )
        .into_any_element();
        state.close();
    }
    const {
        assert!(FIND_BAR_LAYER_PRIORITY > wings_ui::z_order::STAGE_OVERLAY);
        assert!(FIND_BAR_LAYER_PRIORITY < wings_ui::z_order::POPOVER);
    }
    let src = include_str!("find.rs");
    assert!(!src.contains(".absolute()"));
    assert!(src.contains("deferred_layer"));
}

#[test]
fn ascii_ci_kmp_scales_linearly_and_preserves_offsets_and_non_overlap() {
    let mut counts = Vec::new();
    for n in [1_024usize, 4_096, 16_384] {
        let haystack = "a".repeat(2 * n);
        let query = format!("{}b", "a".repeat(n - 1));
        let (matches, steps) = super::search::count_ascii_ci_kmp_steps(&haystack, &query);
        assert_eq!(matches, 0);
        assert!(
            steps <= 2 * haystack.len(),
            "n={n}: expected steps ({steps}) <= {}",
            2 * haystack.len()
        );
        counts.push(steps);
    }
    // 4x input growth yields ~4x KMP comparisons rather than 16x quadratic work.
    assert!(counts[1] <= counts[0] * 5, "counts={counts:?}");
    assert!(counts[2] <= counts[1] * 5, "counts={counts:?}");

    let cases = [
        ("aAab", "AaB", &["Aab"][..], &[(1usize, 4usize)][..]),
        ("AbAbA", "aba", &["AbA"][..], &[(0, 3)][..]),
        ("aBaBaBa", "ABA", &["aBa", "aBa"][..], &[(0, 3), (4, 7)][..]),
        ("xAx", "a", &["A"][..], &[(1, 2)][..]),
    ];
    for (body, query, expected_slices, expected_ranges) in cases {
        let hits = search_messages(&[msg("k", MessageRole::Assistant, body)], query);
        let slices: Vec<&str> = hits
            .iter()
            .map(|h| &body[h.byte_start..h.byte_end])
            .collect();
        let ranges: Vec<(usize, usize)> = hits.iter().map(|h| (h.byte_start, h.byte_end)).collect();
        assert_eq!(slices, expected_slices, "body={body} query={query}");
        assert_eq!(ranges, expected_ranges, "body={body} query={query}");
    }
}

#[test]
fn unicode_per_scalar_folding_matches_uppercase_greek_and_controls() {
    for word in ["ΟΣ", "Καφές", "İ", "Café"] {
        let hits = search_messages(&[msg("g", MessageRole::Assistant, word)], word);
        let slices: Vec<&str> = hits
            .iter()
            .map(|h| &word[h.byte_start..h.byte_end])
            .collect();
        assert_eq!(slices, vec![word], "word={word}");
    }
    let body = "αΟΣβ";
    for query in ["ΟΣ", "\u{03bf}\u{03c3}"] {
        let hits = search_messages(&[msg("g2", MessageRole::Assistant, body)], query);
        assert_eq!(hits.len(), 1, "query={query}");
        assert_eq!(&body[hits[0].byte_start..hits[0].byte_end], "ΟΣ");
    }
    let forms = ["ΟΣ", "\u{03bf}\u{03c2}", "\u{03bf}\u{03c3}"];
    for query in forms {
        for word in forms {
            let hits = search_messages(&[msg("g3", MessageRole::Assistant, word)], query);
            assert_eq!(hits.len(), 1, "query={query} word={word}");
            assert_eq!(&word[hits[0].byte_start..hits[0].byte_end], word);
        }
        let mixed = "αΟΣβ ος οσ";
        let hits = search_messages(&[msg("g4", MessageRole::Assistant, mixed)], query);
        let slices: Vec<&str> = hits
            .iter()
            .map(|h| &mixed[h.byte_start..h.byte_end])
            .collect();
        assert_eq!(slices, forms, "query={query}");
    }
    let cafe = search_messages(&[msg("g5", MessageRole::Assistant, "Καφές")], "ΚΑΦΈΣ");
    assert_eq!(cafe.len(), 1);
    assert_eq!(&"Καφές"[cafe[0].byte_start..cafe[0].byte_end], "Καφές");
}

#[test]
fn search_transcript_uses_effective_reasoning_expansion_and_overrides() {
    let mut tr = TranscriptState {
        reasoning_collapsed_by_default: false,
        ..TranscriptState::default()
    };
    let mut m = msg("r0", MessageRole::Assistant, "");
    m.streaming = true;
    m.reasoning_summary = Some("visible reasoning".into());
    tr.messages.push(m);

    assert!(is_message_reasoning_visible(&tr, 0));
    let hits = search_transcript(&tr, "visible");
    assert_eq!(hits.len(), 1);
    let text = message_searchable_text_in(&tr, 0);
    assert_eq!(text.len(), message_searchable_len_in(&tr, 0));
    assert_eq!(&text[hits[0].byte_start..hits[0].byte_end], "visible");

    tr.find.open();
    tr.find.set_query("visible");
    recompute_transcript(&mut tr);
    assert_eq!(tr.find.counter_label(), "1 / 1");

    // Collapsed-by-default suppresses streaming auto-expand.
    tr.reasoning_collapsed_by_default = true;
    assert!(!is_message_reasoning_visible(&tr, 0));
    assert!(search_transcript(&tr, "visible").is_empty());

    // Manual override overrides both collapsed-by-default and streaming auto-expand.
    tr.reasoning_overrides.insert("r0".into(), true);
    assert_eq!(search_transcript(&tr, "visible").len(), 1);
    tr.reasoning_collapsed_by_default = false;
    tr.reasoning_overrides.insert("r0".into(), false);
    assert!(search_transcript(&tr, "visible").is_empty());

    // Trailing non-streaming assistant with `busy = true` is live until prose starts or idle.
    tr.reasoning_overrides.clear();
    tr.messages[0].streaming = false;
    tr.busy = true;
    assert_eq!(search_transcript(&tr, "visible").len(), 1);
    tr.messages[0].content = "final answer".into();
    assert!(search_transcript(&tr, "visible").is_empty());
    tr.messages[0].content.clear();
    tr.busy = false;
    assert!(search_transcript(&tr, "visible").is_empty());
}

#[test]
fn intra_row_scroll_offset_prefers_measured_falls_back_proportionally_and_skips_short_rows() {
    assert_eq!(intra_row_scroll_offset(200.0, 600.0, None, 500, 600), 0.0);
    assert_eq!(intra_row_scroll_offset(0.0, 600.0, None, 500, 600), 0.0);
    assert_eq!(intra_row_scroll_offset(f32::NAN, 600.0, None, 10, 20), 0.0);
    assert_eq!(intra_row_scroll_offset(3_000.0, 600.0, None, 0, 606), 0.0);
    let prop = intra_row_scroll_offset(3_000.0, 600.0, None, 603, 606);
    assert!(prop > 2_500.0, "expected prop > 2500, got {prop}");
    let measured = intra_row_scroll_offset(3_000.0, 600.0, Some(1_500.0), 300, 606);
    assert_eq!(measured, 1_380.0);
    let after_reasoning = intra_row_scroll_offset(3_000.0, 600.0, Some(800.0), 0, 606);
    assert_eq!(after_reasoning, 680.0);
    let no_vp = intra_row_scroll_offset(3_000.0, 0.0, None, 603, 606);
    assert!(no_vp > 2_900.0, "expected no_vp > 2900, got {no_vp}");

    let mut tr = TranscriptState::default();
    tr.messages.push(msg("m0", MessageRole::Assistant, "hit"));
    tr.find.set_query("hit");
    let hit = FindMatch {
        message_index: 0,
        message_id: "m0".into(),
        byte_start: 0,
        byte_end: 3,
    };
    assert_eq!(measured_message_height_px(&tr, 0), None);
    assert!(!super::has_mounted_message_blocks(&tr, 0));
    assert!(!super::has_mounted_message_blocks(&tr, 99));
    assert_eq!(resolve_match_intra_offset_px(&tr, &hit), None);
}

#[gpui::test]
fn disabled_find_nav_buttons_ignore_clicks_while_close_and_enabled_fire(
    cx: &mut gpui::TestAppContext,
) {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{
        Context, IntoElement, Modifiers, MouseButton, Render, Styled, VisualTestContext, Window,
        div, px,
    };

    use super::{FindAction, FindActionHandler, Theme, build_find_bar_surface};

    struct Host {
        state: FindState,
        events: Rc<RefCell<Vec<FindAction>>>,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let events = Rc::clone(&self.events);
            let handler: FindActionHandler = Rc::new(move |a, _, _| events.borrow_mut().push(a));
            build_find_bar_surface(
                &self.state,
                div().w(px(60.0)).h(px(20.0)).into_any_element(),
                &Theme::dark(),
                &handler,
            )
        }
    }

    let events = Rc::new(RefCell::new(Vec::new()));
    let mut state = FindState::default();
    state.open();
    let win = cx.add_window(|_, _| Host {
        state,
        events: Rc::clone(&events),
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();

    let prev = vcx.debug_bounds("transcript-find-prev").unwrap();
    let next = vcx.debug_bounds("transcript-find-next").unwrap();
    let close = vcx.debug_bounds("transcript-find-close").unwrap();
    vcx.simulate_click(prev.center(), Modifiers::none());
    vcx.simulate_click(next.center(), Modifiers::none());
    assert!(
        events.borrow().is_empty(),
        "0-match prev/next must not fire"
    );
    vcx.simulate_click(close.center(), Modifiers::none());
    assert_eq!(*events.borrow(), vec![FindAction::Close]);

    events.borrow_mut().clear();
    win.update(&mut vcx, |host, _, cx| {
        host.state.matches.push(FindMatch {
            message_index: 0,
            message_id: "m0".into(),
            byte_start: 0,
            byte_end: 2,
        });
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let prev = vcx.debug_bounds("transcript-find-prev").unwrap();
    let next = vcx.debug_bounds("transcript-find-next").unwrap();
    vcx.simulate_mouse_down(prev.center(), MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(prev.center(), MouseButton::Left, Modifiers::none());
    vcx.simulate_click(next.center(), Modifiers::none());
    assert_eq!(*events.borrow(), vec![FindAction::Prev, FindAction::Next]);
}

#[test]
fn search_skips_hidden_markdown_urls_and_fence_info_only() {
    let cases = [
        // Hidden link destination and image destination skipped; visible label kept.
        (
            MessageRole::Assistant,
            "Open [signal guide](https://example.test/signal) and ![alt](https://example.test/signal.png)",
            "signal",
            1,
        ),
        (
            MessageRole::Assistant,
            "Open [guide](https://example.test/hidden)",
            "example.test",
            0,
        ),
        // Nested balanced parens inside URL are skipped.
        (
            MessageRole::Assistant,
            "See [wiki](https://en.wikipedia.org/wiki/Signal_(physics))",
            "physics",
            0,
        ),
        // Headerless fenced-code info string is skipped; code body stays searchable.
        (
            MessageRole::Assistant,
            "```rust\nlet x = 1;\n// [a](https://example.test/rust)\n```",
            "rust",
            1,
        ),
        (
            MessageRole::Assistant,
            "~~~python\nprint('ok')\n~~~",
            "python",
            0,
        ),
        // Empty-label link renders the URL itself, so it stays searchable.
        (
            MessageRole::Assistant,
            "Bare [](https://example.test/signal)",
            "signal",
            1,
        ),
        // Autolink renders the URL itself, so it stays searchable.
        (
            MessageRole::Assistant,
            "Visit <https://example.test/signal>",
            "signal",
            1,
        ),
        // Inline code shows literal Markdown, so it stays searchable.
        (
            MessageRole::Assistant,
            "Use `[label](https://example.test/signal)`",
            "signal",
            1,
        ),
        // Stray unclosed backtick does not disable link-destination hiding.
        (
            MessageRole::Assistant,
            "don`t break [label](https://example.test/signal)",
            "signal",
            0,
        ),
        // Escaped bracket, stray `](`, or blank line between `[` and `](` are NOT links.
        (
            MessageRole::Assistant,
            r"\[label](https://example.test/signal)",
            "signal",
            1,
        ),
        (
            MessageRole::Assistant,
            "foo](https://example.test/signal)",
            "signal",
            1,
        ),
        (
            MessageRole::Assistant,
            "[open\n\nclose](https://example.test/signal)",
            "signal",
            1,
        ),
        // User bubbles do not parse Markdown links, so literal text stays searchable.
        (
            MessageRole::User,
            "Paste [label](https://example.test/signal)",
            "signal",
            1,
        ),
        // Query overlapping the `](` or fence opening boundary is also skipped.
        (
            MessageRole::Assistant,
            "Open [guide](https://example.test/x)",
            "(https",
            0,
        ),
        (
            MessageRole::Assistant,
            "```rust\nlet x = 1;\n```",
            "```r",
            0,
        ),
        // Two links on line 0: second URL is hidden, visible text between them stays searchable.
        (
            MessageRole::Assistant,
            "[a](https://example.test/one) mid [b](https://example.test/mid)",
            "mid",
            1,
        ),
        // Prose + inline code + link with matching URL: 5 visible matches, not 6.
        (
            MessageRole::Assistant,
            "Check the signal path, verify the signal timing, and log the final signal count.\n\nInspect `signal_bus` or open the [signal routing guide](https://example.test/signal) before editing.",
            "signal",
            5,
        ),
    ];
    for (i, (role, content, query, want)) in cases.into_iter().enumerate() {
        let hits = search_messages(&[msg("m0", role, content)], query);
        assert_eq!(
            hits.len(),
            want,
            "case {i}: role={role:?} query={query:?} content={content:?} hits={hits:?}"
        );
    }

    // Hidden matches before visible matches must not consume MAX_FIND_MATCHES capacity.
    let mut big = String::new();
    for _ in 0..=MAX_FIND_MATCHES {
        big.push_str("[x](https://example.test/needle) ");
    }
    big.push_str("visible needle");
    let hits = search_messages(&[msg("cap", MessageRole::Assistant, &big)], "needle");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].byte_start, big.len() - "needle".len());

    // Fast SWAR-prefixed ASCII KMP matches counted scalar KMP identically across edge lengths.
    for (hay, needle) in [
        ("a", "A"),
        ("ab", "AB"),
        ("01234567ab", "AB"),
        ("0123456ab", "AB"),
        ("012345678ab", "AB"),
        ("0123456789abcdefSIG", "sig"),
        ("aaaaAAaaab", "aaab"),
        ("foo-bar.baz FOO-BAR.BAZ", "foo-bar.baz"),
        ("e____x____t EXAMPLE.TEST end", "example.test"),
        ("short", "longer_than_haystack"),
    ] {
        let q = super::search::CompiledQuery::new(needle);
        let (mut fast, mut slow) = (Vec::new(), Vec::new());
        q.find_ranges_fast(hay, MAX_FIND_MATCHES, |s, e| {
            fast.push((s, e));
            true
        });
        q.find_ranges_in(hay, MAX_FIND_MATCHES, |s, e| slow.push((s, e)), || {});
        assert_eq!(fast, slow, "hay={hay:?} needle={needle:?}");
    }
}

struct ToolPrefsGuard(crate::cards::ToolDrawerPrefs);

impl ToolPrefsGuard {
    fn set(next: crate::cards::ToolDrawerPrefs) -> Self {
        let prev = crate::cards::tool_drawer_prefs();
        crate::cards::set_tool_drawer_prefs(next);
        Self(prev)
    }
}

impl Drop for ToolPrefsGuard {
    fn drop(&mut self) {
        crate::cards::set_tool_drawer_prefs(self.0);
    }
}

#[test]
fn hide_code_diffs_skips_inline_diff_including_errors_and_keeps_stderr_searchable() {
    use super::search::{
        message_searchable_len_in, message_searchable_text, message_searchable_text_in,
    };
    use crate::cards::ToolDrawerPrefs;
    use crate::model::{ToolCallItem, ToolCallStatus};

    for status in [
        ToolCallStatus::Done,
        ToolCallStatus::Running,
        ToolCallStatus::Error,
    ] {
        for name in ["edit_file", "patch", "write_file", "terminal"] {
            let tool = ToolCallItem {
                id: "t-edit".into(),
                name: name.into(),
                title: "Edit file".into(),
                subtitle: Some("src/lib.rs".into()),
                status,
                stdout: Some("stdout-marker".into()),
                stderr: Some("stderr-failure-marker".into()),
                inline_diff: Some("@@ -1 +1 @@\n-old-secret-diff\n+new-secret-diff".into()),
                ..ToolCallItem::default()
            };
            let msg = TranscriptMessage {
                id: "m1".into(),
                role: MessageRole::Assistant,
                content: "Applied change".into(),
                tool_calls: vec![tool],
                work_open: true,
                ..TranscriptMessage::default()
            };
            let mut state = TranscriptState::default();
            state.messages.push(msg.clone());

            let _show = ToolPrefsGuard::set(ToolDrawerPrefs {
                hide_code_diffs: false,
                technical: false,
            });
            assert_eq!(
                search_messages(std::slice::from_ref(&msg), "secret-diff").len(),
                2
            );
            assert_eq!(search_transcript(&state, "secret-diff").len(), 2);
            assert_eq!(
                message_searchable_text_in(&state, 0).len(),
                message_searchable_len_in(&state, 0)
            );
            drop(_show);

            for technical in [false, true] {
                let _hide = ToolPrefsGuard::set(ToolDrawerPrefs {
                    hide_code_diffs: true,
                    technical,
                });
                assert!(
                    search_messages(std::slice::from_ref(&msg), "secret-diff").is_empty(),
                    "{name} {status:?} technical={technical}"
                );
                assert!(search_transcript(&state, "secret-diff").is_empty());
                assert!(!message_searchable_text(&msg).contains("secret-diff"));
                let text = message_searchable_text_in(&state, 0);
                assert!(!text.contains("secret-diff"));
                assert_eq!(text.len(), message_searchable_len_in(&state, 0));

                for needle in [
                    "stderr-failure-marker",
                    "stdout-marker",
                    "Edit file",
                    "Applied",
                ] {
                    let hits = search_transcript(&state, needle);
                    assert_eq!(hits.len(), 1, "{name} {status:?} needle={needle}");
                    assert_eq!(&text[hits[0].byte_start..hits[0].byte_end], needle);
                }
            }
        }
    }
}
