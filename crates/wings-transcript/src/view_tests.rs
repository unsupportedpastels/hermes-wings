//! Unit tests for [`crate::view`] transcript rendering, bounds capture, and hover cards.
use super::*;
use crate::link_cards::{render_linear_hover_card, render_pr_hover_card};
use crate::model::{
    ApprovalCardModel, ClarifyCardModel, MessageAttachment, ToolCallItem, ToolCallStatus,
};
use gpui::{Bounds, IntoElement, point, px, size};
use wings_protocol::core::ClarifyQuestionItem;
use wings_protocol::link_previews::{
    GitHubPrPreview, GitHubPrState, LinearIssueLabel, LinearIssuePreview, LinearIssueStateType,
};
fn sample_pr() -> GitHubPrPreview {
    GitHubPrPreview {
        owner: "acme".into(),
        repo: "widget".into(),
        number: 252,
        state: GitHubPrState::Merged,
        title: "Ship native transcript view".into(),
        draft: false,
        merged: true,
        body_excerpt: "Implements pure-Rust markdown, tool cards, and deferred hover cards.".into(),
        head_ref: "feat/transcript".into(),
        base_ref: "main".into(),
        author: "alex".into(),
        updated_at: "14m ago".into(),
        additions: Some(412),
        deletions: Some(29),
        changed_files: Some(6),
        is_private: true,
        url: "https://github.com/acme/widget/pull/252".into(),
    }
}
fn sample_linear() -> LinearIssuePreview {
    LinearIssuePreview {
        workspace: "acme".into(),
        identifier: "ENG-418".into(),
        title: "Portal hover card clamping".into(),
        description_excerpt: "Ensure hover cards stay within viewport bounds.".into(),
        state_name: "In Progress".into(),
        state_type: LinearIssueStateType::Started,
        state_color: String::new(),
        priority: 2,
        priority_label: "High".into(),
        assignee: "sam".into(),
        team_key: "ENG".into(),
        team_name: "Engineering".into(),
        project_name: "Portal".into(),
        labels: vec![LinearIssueLabel {
            name: "ui".into(),
            color: String::new(),
        }],
        updated_at: "1h ago".into(),
        url: "https://linear.app/acme/issue/ENG-418".into(),
    }
}
fn rich_state() -> TranscriptState {
    let mut state = TranscriptState {
        session_title: "Transcript sprint".into(),
        agent_name: "Hermes Agent".into(),
        starter_prompts: vec!["Summarize recent PRs".into(), "Run workspace tests".into()],
        busy: true,
        error_banner: Some("Reconnecting to background service…".into()),
        messages: vec![
            TranscriptMessage {
                id: "u1".into(),
                role: MessageRole::User,
                content: "Please check https://github.com/acme/widget/pull/252".into(),
                timestamp: Some("10:01".into()),
                attachments: vec![MessageAttachment {
                    id: "a1".into(),
                    label: "trace.png".into(),
                    badge: Some("PNG".into()),
                    is_image: true,
                }],
                ..Default::default()
            },
            TranscriptMessage {
                id: "s1".into(),
                role: MessageRole::System,
                content: "Context compacted".into(),
                ..Default::default()
            },
            TranscriptMessage {
                id: "m1".into(),
                role: MessageRole::Assistant,
                content: "# Summary\n\nTracked in [ENG-418](https://linear.app/acme/issue/ENG-418) with $E = mc^2$.\n\n```rust\nfn main() {}\n```".into(),
                timestamp: Some("10:02".into()),
                model_label: Some("Hermes 4".into()),
                reasoning_summary: Some("Verified markdown parsing edge cases.".into()),
                reasoning_expanded: true,
                branch_label: Some("main".into()),
                tool_calls: vec![
                    ToolCallItem {
                        id: "t1".into(),
                        name: "terminal".into(),
                        title: "Ran cargo test".into(),
                        subtitle: Some("wings-transcript".into()),
                        duration_label: Some("1.4s".into()),
                        status: ToolCallStatus::Done,
                        expanded: true,
                        summary_lines: vec!["ok. 12 passed".into()],
                        ..Default::default()
                    },
                    ToolCallItem {
                        id: "t2".into(),
                        name: "web_search".into(),
                        title: "Searching docs".into(),
                        status: ToolCallStatus::Running,
                        ..Default::default()
                    },
                ],
                approval: Some(ApprovalCardModel::command_card(
                    "ap1",
                    "rm -rf target/tmp",
                    "Frees cached build files.",
                )),
                clarify: Some(ClarifyCardModel {
                    id: "cl1".into(),
                    prompt: "Pick a target format".into(),
                    questions: vec![ClarifyQuestionItem {
                        qid: "q1".into(),
                        question: "Output type?".into(),
                        choices: vec!["JSON".into(), "Markdown".into()],
                        multi_select: false,
                    }],
                }),
                ..Default::default()
            },
            TranscriptMessage {
                id: "m2".into(),
                role: MessageRole::Assistant,
                content: "Streaming reply".into(),
                streaming: true,
                ..Default::default()
            },
        ].into(),
        ..Default::default()
    };
    state
        .pr_previews
        .insert("acme/widget#252".into(), sample_pr());
    state
        .linear_previews
        .insert("acme/ENG-418".into(), sample_linear());
    state
}
#[test]
fn renders_welcome_and_rich_transcript_and_hover_cards_in_dark_and_light() {
    let chip_bounds = Bounds::new(point(px(120.0), px(220.0)), size(px(80.0), px(20.0)));
    for theme in [Theme::dark(), Theme::light()] {
        let empty = TranscriptState {
            starter_prompts: vec!["Explain this repo".into()],
            ..Default::default()
        };
        let mut welcome = render_transcript(&empty, &theme, |_, _, _| {});
        assert_eq!(welcome.style().background, Some(theme.transparent().into()));
        let _ = welcome.into_any_element();
        let mut state = rich_state();
        let bounds_map = ChipBoundsMap::new();
        bounds_map.record("acme/widget#252", chip_bounds);
        bounds_map.record("acme/ENG-418", chip_bounds);
        let _ = render_transcript_with_bounds(&state, Some(&bounds_map), &theme, |_, _, _| {})
            .into_any_element();
        // InPlace hover anchor auto-resolves from bounds_map.
        state.active_hover = LinkHoverState::GitHubPr(
            "https://github.com/acme/widget/pull/252".into(),
            Some(sample_pr()),
        );
        let _ = render_transcript_with_bounds(&state, Some(&bounds_map), &theme, |_, _, _| {})
            .into_any_element();
        state.active_hover = LinkHoverState::LinearIssue(
            "https://linear.app/acme/issue/ENG-418".into(),
            Some(sample_linear()),
        );
        let _ = render_transcript_with_bounds(&state, Some(&bounds_map), &theme, |_, _, _| {})
            .into_any_element();
        let _ = render_pr_hover_card(
            "https://github.com/acme/widget/pull/9",
            None,
            true,
            HoverAnchor::InPlace,
            &theme,
            |_, _, _| {},
        )
        .into_any_element();
        let _ = render_pr_hover_card(
            "https://github.com/acme/widget/pull/9",
            None,
            false,
            HoverAnchor::Point(point(px(40.0), px(40.0))),
            &theme,
            |_, _, _| {},
        )
        .into_any_element();
        let _ = render_linear_hover_card(
            "https://linear.app/acme/issue/ENG-9",
            None,
            true,
            HoverAnchor::InPlace,
            &theme,
            |_, _, _| {},
        )
        .into_any_element();
        let _ = render_linear_hover_card(
            "https://linear.app/acme/issue/ENG-9",
            None,
            false,
            HoverAnchor::Bounds(chip_bounds),
            &theme,
            |_, _, _| {},
        )
        .into_any_element();
    }
}
#[test]
fn windowed_transcript_renders_large_history_with_metrics() {
    let mut state = TranscriptState::default();
    for i in 0..40 {
        state.messages.push(TranscriptMessage {
            id: format!("m{i}"),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: format!("Message number {i}"),
            ..Default::default()
        });
    }
    let mut metrics = Metrics::default();
    let viewport = Viewport {
        size: size(px(800.0), px(400.0)),
        anchor: None,
    };
    let _ = render_transcript_windowed(
        &state,
        Some(viewport),
        Some(&mut metrics),
        &Theme::dark(),
        |_, _, _| {},
    )
    .into_any_element();
    let bounds = (0..40)
        .map(|_| Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(48.0))))
        .collect();
    metrics.record(0, bounds);
    let _ = render_transcript_windowed(
        &state,
        Some(viewport),
        Some(&mut metrics),
        &Theme::light(),
        |_, _, _| {},
    )
    .into_any_element();
    state.messages.truncate(36);
    let _ = render_transcript_windowed(
        &state,
        Some(viewport),
        Some(&mut metrics),
        &Theme::dark(),
        |_, _, _| {},
    )
    .into_any_element();
}
#[test]
fn portal_parity_geometry_and_disclosure_surfaces() {
    use crate::cards::{render_reasoning_card, render_tool_card, tool_icon};
    use crate::link_cards::{render_linear_chip, render_pr_chip};
    use wings_protocol::tool_title::tool_icon_key;
    assert_eq!(USER_BUBBLE_MIN_MAX_WIDTH, 380.0);
    assert_eq!(TRANSCRIPT_MAX_WIDTH, 960.0);
    for theme in [Theme::dark(), Theme::light()] {
        let mut root = render_transcript(&TranscriptState::default(), &theme, |_, _, _| {});
        assert_eq!(root.style().size.width, Some(relative(1.0).into()));
        assert_eq!(root.style().min_size.height, Some(relative(1.0).into()));
        let _ = root.into_any_element();
        let mut tool = ToolCallItem {
            id: "t1".into(),
            name: "terminal".into(),
            title: "Worked".into(),
            status: ToolCallStatus::Done,
            expanded: false,
            ..Default::default()
        };
        let mut collapsed_tool = render_tool_card(&tool, &theme, |_, _, _| {});
        assert_eq!(collapsed_tool.style().background, None);
        assert_eq!(collapsed_tool.style().border_widths.top, None);
        let _ = collapsed_tool.into_any_element();
        tool.expanded = true;
        let mut expanded_tool = render_tool_card(&tool, &theme, |_, _, _| {});
        assert_eq!(expanded_tool.style().background, Some(theme.card().into()));
        assert_eq!(
            expanded_tool.style().border_widths.top,
            Some(px(1.0).into())
        );
        let _ = expanded_tool.into_any_element();
        let op = Some(crate::cards::SCAFFOLD_REST_OPACITY);
        for exp in [false, true] {
            let mut r = render_reasoning_card("m1", None, "Note", exp, false, &theme, |_, _, _| {});
            let rs = r.style();
            assert!(rs.background.is_none() && rs.border_widths.top.is_none() && rs.opacity == op);
            let _ = r.into_any_element();
        }
        let mut pr = render_pr_chip(
            "pr1",
            42,
            "https://github.com/acme/widget/pull/42",
            None,
            None,
            &theme,
            |_, _, _| {},
        );
        assert_eq!(pr.style().text.color, Some(theme.primary()));
        assert_eq!(pr.style().text.underline, None);
        let _ = pr.into_any_element();
        let mut lin = render_linear_chip(
            "lin1",
            "ENG-1",
            "https://linear.app/acme/issue/ENG-1",
            None,
            None,
            &theme,
            |_, _, _| {},
        );
        assert_eq!(lin.style().text.color, Some(theme.primary()));
        assert_eq!(lin.style().text.underline, None);
        let _ = lin.into_any_element();
    }
    let cases = [
        ("image", Icon::Image),
        ("circle-question", Icon::CircleQuestion),
        ("date-time", Icon::DateTime),
        ("pencil", Icon::Pencil),
        ("terminal", Icon::Terminal),
        ("file", Icon::Files),
        ("lightbulb", Icon::Lightbulb),
        ("search", Icon::Search),
        ("tools", Icon::Tools),
        ("eye", Icon::Eye),
        ("globe", Icon::Globe),
    ];
    for (slug, expected) in cases {
        assert_eq!(tool_icon(Some(slug)), expected, "mismatch for slug {slug}");
    }
    assert_eq!(tool_icon(None), Icon::Terminal);
    assert_eq!(tool_icon(Some("unknown-tool-slug")), Icon::Terminal);
    assert_eq!(tool_icon(tool_icon_key("terminal")), Icon::Terminal);
    assert_eq!(tool_icon(tool_icon_key("read_file")), Icon::Files);
    assert_eq!(tool_icon(tool_icon_key("web_search")), Icon::Search);
    assert_eq!(tool_icon(tool_icon_key("browser_navigate")), Icon::Globe);
    assert_eq!(tool_icon(tool_icon_key("clarify")), Icon::CircleQuestion);
    assert_eq!(tool_icon(tool_icon_key("cronjob")), Icon::DateTime);
    assert_eq!(tool_icon(tool_icon_key("edit_file")), Icon::Pencil);
    assert_eq!(tool_icon(tool_icon_key("memory")), Icon::Lightbulb);
    assert_eq!(tool_icon(tool_icon_key("todo")), Icon::Tools);
    assert_eq!(tool_icon(tool_icon_key("vision_analyze")), Icon::Eye);
    assert_eq!(
        crate::markdown::ext::callout_style(
            crate::markdown::CalloutKind::Important,
            &Theme::dark()
        )
        .1,
        Icon::Error
    );
    assert_eq!(tool_icon(tool_icon_key("image_generate")), Icon::Image);
}
#[test]
fn transcript_renders_cleanly_in_noir_and_mono_skins() {
    use gpui::Rgba;
    use wings_ui::ThemeSkin;
    let state = rich_state();
    for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
        for base in [Theme::dark(), Theme::light()] {
            let theme = base.with_skin(skin);
            let mut view = render_transcript(&state, &theme, |_, _, _| {});
            assert_eq!(view.style().background, Some(theme.stage().into()));
            for color in [theme.stage(), theme.card(), theme.border_hairline()] {
                let rgb = Rgba::from(color);
                assert!((rgb.r - rgb.b).abs() <= 0.02);
            }
            let _ = view.into_any_element();
        }
    }
}
#[test]
fn turn_work_spans_keep_worked_toggle_when_expanded_and_order_prose_before_tools() {
    use crate::work_runs::work_runs;
    let mut work = TranscriptMessage {
        id: "a1".to_owned(),
        role: MessageRole::Assistant,
        content: "Checking filter.".to_owned(),
        reasoning_summary: Some("Inspecting visibility predicate.".to_owned()),
        tool_calls: vec![
            ToolCallItem {
                id: "t1".to_owned(),
                name: "read_file".to_owned(),
                status: ToolCallStatus::Done,
                expanded: false,
                ..ToolCallItem::default()
            },
            ToolCallItem {
                id: "t2".to_owned(),
                name: "search".to_owned(),
                status: ToolCallStatus::Done,
                expanded: false,
                ..ToolCallItem::default()
            },
        ],
        ..TranscriptMessage::default()
    };
    let answer = TranscriptMessage {
        id: "a2".to_owned(),
        role: MessageRole::Assistant,
        content: "Done.".to_owned(),
        ..TranscriptMessage::default()
    };
    let user = TranscriptMessage {
        id: "u1".to_owned(),
        role: MessageRole::User,
        content: "Check filter.".to_owned(),
        ..TranscriptMessage::default()
    };
    // The note and its calls fold into one disclosure, up to the answer.
    let open = |work: &TranscriptMessage| {
        let runs = work_runs(&[user.clone(), work.clone(), answer.clone()]);
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].start, runs[0].at, runs[0].end), (1, None, 2));
        runs[0].expanded
    };
    assert!(!open(&work));
    // Opening one row or a thought leaves the `Worked` line alone; only its own click opens it.
    work.tool_calls[1].expanded = true;
    work.reasoning_expanded = true;
    assert!(!open(&work));
    work.work_open = true;
    assert!(open(&work));
    // Assistant prose renders strictly before tool_calls (matching 519585b).
    assert_eq!(
        assistant_body_sections(&work, true),
        vec![
            AssistantBodySection::Reasoning,
            AssistantBodySection::Prose,
            AssistantBodySection::ToolCalls,
        ]
    );
    work.reasoning_expanded = false;
    let mut with_approval = work.clone();
    with_approval.approval = Some(ApprovalCardModel::default());
    assert!(work_runs(&[user.clone(), with_approval, answer.clone()]).is_empty());
    let mut streaming_answer = answer;
    streaming_answer.streaming = true;
    assert!(work_runs(&[user, work, streaming_answer]).is_empty());
}
#[test]
fn font_mono_is_reused_without_local_duplicates() {
    use crate::link_card_parts::state_pill;
    use wings_ui::theme::FONT_MONO;
    assert_eq!(FONT_MONO, "JetBrains Mono");
    let theme = Theme::dark();
    let mut pill = state_pill("Merged", theme.pr_merged());
    assert_eq!(pill.style().text.font_family, Some(FONT_MONO.into()));
    let _ = pill.into_any_element();
    for (name, src) in [
        ("approval_card.rs", include_str!("approval_card.rs")),
        ("link_card_parts.rs", include_str!("link_card_parts.rs")),
        ("link_cards.rs", include_str!("link_cards.rs")),
        ("markdown_render.rs", include_str!("markdown_render.rs")),
        ("user_text.rs", include_str!("user_text.rs")),
    ] {
        assert!(
            !src.contains("\"JetBrains Mono\""),
            "duplicate monospace literal found in {name}"
        );
        assert!(
            src.contains("FONT_MONO") || src.contains("faces::signal()"),
            "expected a shared mono face in {name}"
        );
    }
}
#[test]
fn user_bubble_matches_desktop_padding_line_height_clamp_and_attachment_rules() {
    use crate::markdown_render::{
        UserInlineSpan, UserTextSegment, split_user_inline_code, split_user_segments,
    };
    use gpui::Overflow;
    // 1px border top/bottom + 5px padding top/bottom + 92px 4-line clamp = 104px.
    assert_eq!(USER_BUBBLE_PADDING_X, 9.0);
    assert_eq!(USER_BUBBLE_PADDING_Y, 5.0);
    assert_eq!(USER_BUBBLE_GAP, 6.0);
    assert_eq!(USER_BUBBLE_LINE_HEIGHT, 22.4);
    assert_eq!(USER_BUBBLE_BODY_MIN_HEIGHT, 20.0);
    assert!((USER_BUBBLE_CLAMP_MAX_HEIGHT - 92.0).abs() < 0.001);
    assert!(
        (USER_BUBBLE_CLAMP_MAX_HEIGHT + 2.0 * (USER_BUBBLE_PADDING_Y + 1.0) - 104.0).abs() < 0.001
    );
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let file_att = MessageAttachment {
        id: "f1".into(),
        label: "notes.txt".into(),
        badge: Some("TXT".into()),
        is_image: false,
    };
    let img_att = MessageAttachment {
        id: "i1".into(),
        label: "before-fix.png".into(),
        badge: Some("PNG".into()),
        is_image: true,
    };
    assert!(!is_chip_only_turn(true, std::slice::from_ref(&file_att)));
    assert!(!is_chip_only_turn(true, std::slice::from_ref(&img_att)));
    assert!(!is_chip_only_turn(false, std::slice::from_ref(&img_att)));
    assert!(!is_chip_only_turn(false, &[]));
    assert!(is_chip_only_turn(false, std::slice::from_ref(&file_att)));
    assert!(!is_chip_only_turn(
        false,
        &[file_att.clone(), img_att.clone()]
    ));
    let link_prompt = "Check [acme/widget-app#252](https://github.com/acme/widget-app/pull/252)";
    assert_eq!(
        split_user_segments(link_prompt),
        vec![UserTextSegment::Inline(link_prompt)]
    );
    assert_eq!(
        split_user_inline_code(link_prompt),
        vec![UserInlineSpan::Text(link_prompt)]
    );
    let mixed = "Run `cargo test` then\n```rust\nfn main() {}\n```\ndone";
    assert_eq!(
        split_user_segments(mixed),
        vec![
            UserTextSegment::Inline("Run `cargo test` then\n"),
            UserTextSegment::Fence("fn main() {}\n"),
            UserTextSegment::Inline("\ndone"),
        ]
    );
    assert_eq!(
        split_user_inline_code("Run `cargo test` and ``a`b``"),
        vec![
            UserInlineSpan::Text("Run "),
            UserInlineSpan::Code("cargo test"),
            UserInlineSpan::Text(" and "),
            UserInlineSpan::Code("a`b"),
        ]
    );
    let msg = TranscriptMessage {
        id: "u1".into(),
        role: MessageRole::User,
        content: link_prompt.into(),
        attachments: vec![img_att],
        ..Default::default()
    };
    let file_only_msg = TranscriptMessage {
        id: "u2".into(),
        role: MessageRole::User,
        attachments: vec![file_att],
        ..Default::default()
    };
    for theme in [Theme::dark(), Theme::light()] {
        let mut bubble = build_user_bubble("u1", &msg, true, false, &theme, &handler);
        assert_eq!(bubble.style().padding.left, Some(px(9.0).into()));
        assert_eq!(bubble.style().padding.right, Some(px(9.0).into()));
        assert_eq!(bubble.style().padding.top, Some(px(5.0).into()));
        assert_eq!(bubble.style().padding.bottom, Some(px(5.0).into()));
        assert_eq!(bubble.style().gap.height, Some(px(6.0).into()));
        assert_eq!(bubble.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(bubble.style().text.font_size, Some(px(14.0).into()));
        assert_eq!(bubble.style().text.line_height, Some(px(22.4).into()));
        let _ = bubble.into_any_element();
        let mut clamp = build_user_body_clamp(mixed, false, &theme, &handler);
        assert_eq!(clamp.style().min_size.height, Some(px(20.0).into()));
        assert_eq!(
            clamp.style().max_size.height,
            Some(px(USER_BUBBLE_CLAMP_MAX_HEIGHT).into())
        );
        assert_eq!(clamp.style().overflow.y, Some(Overflow::Hidden));
        let _ = clamp.into_any_element();
        let _ = build_user_bubble("u2", &file_only_msg, false, true, &theme, &handler)
            .into_any_element();
        let _ = render_user_message("u1", &msg, &theme, &handler).into_any_element();
        let _ = render_user_message("u2", &file_only_msg, &theme, &handler).into_any_element();
    }
}
#[test]
fn render_transcript_with_scroll_tracks_handle_only_when_some() {
    use gpui::{Overflow, ScrollHandle};
    let state = rich_state();
    let handle = ScrollHandle::new();
    for theme in [Theme::dark(), Theme::light()] {
        let mut unscrolled =
            crate::render_transcript_with_scroll(&state, None, &theme, |_, _, _| {});
        assert_eq!(unscrolled.style().background, Some(theme.stage().into()));
        assert_eq!(
            unscrolled.style().min_size.height,
            Some(relative(1.0).into())
        );
        assert_eq!(unscrolled.style().flex_grow, None);
        let _ = unscrolled.into_any_element();
        let mut scrolled =
            crate::render_transcript_with_scroll(&state, Some(&handle), &theme, |_, _, _| {});
        assert_eq!(scrolled.style().background, Some(theme.stage().into()));
        assert_eq!(scrolled.style().flex_grow, Some(1.0));
        assert_eq!(scrolled.style().min_size.height, Some(px(0.0).into()));
        let _ = scrolled.into_any_element();
    }
    let mut container = wrap_transcript_scroll(div(), &handle);
    assert_eq!(container.style().overflow.y, Some(Overflow::Scroll));
    assert_eq!(container.style().restrict_scroll_to_axis, Some(true));
    assert_eq!(container.style().flex_grow, Some(1.0));
    assert_eq!(container.style().min_size.height, Some(px(0.0).into()));
    let _ = container.into_any_element();
}
#[test]
fn expanded_tool_drawer_body_is_transparent_over_card_surface() {
    use crate::cards::{build_tool_drawer_body, render_tool_card};
    let item = ToolCallItem {
        id: "t1".into(),
        name: "read_file".into(),
        title: "Read filter.rs".into(),
        expanded: true,
        summary_lines: vec!["pub fn is_visible() {}".into()],
        ..ToolCallItem::default()
    };
    let empty_item = ToolCallItem {
        id: "t2".into(),
        expanded: true,
        ..ToolCallItem::default()
    };
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut card = render_tool_card(&item, &theme, |_, _, _| {});
        assert_eq!(card.style().background, Some(theme.card().into()));
        let _ = card.into_any_element();
        let mut body = build_tool_drawer_body(&item, &theme, &handler);
        let bs = body.style();
        assert_eq!(bs.background, Some(theme.transparent().into()));
        assert_ne!(bs.background, Some(theme.elevated().into()));
        assert_eq!(bs.border_widths.top, Some(px(1.0).into()));
        assert_eq!(bs.border_color, Some(theme.border_hairline()));
        assert_eq!(
            (bs.padding.left, bs.padding.right),
            (Some(px(6.0).into()), Some(px(6.0).into()))
        );
        assert_eq!(
            (bs.padding.top, bs.padding.bottom),
            (Some(px(6.0).into()), Some(px(6.0).into()))
        );
        assert_eq!(bs.gap.height, None);
        assert_eq!(bs.text.font_size, Some(px(11.2).into()));
        assert_eq!(bs.text.line_height, Some(px(18.2).into()));
        let _ = body.into_any_element();
        let _ = build_tool_drawer_body(&empty_item, &theme, &handler).into_any_element();
    }
}
#[test]
fn tool_header_metrics_and_assistant_pair_gaps_match_portal_spec() {
    use crate::cards::{
        PORTAL_TURN_BLOCK_GAP_PX, TOOL_HEADER_COLLAPSED_MIN_HEIGHT_PX,
        TOOL_HEADER_EXPANDED_MIN_HEIGHT_PX, tool_header_metrics,
    };
    use crate::model::{ApprovalCardModel, ClarifyCardModel};
    use crate::turn_layout::assistant_pair_gap;
    assert_eq!(
        tool_header_metrics(true),
        (TOOL_HEADER_EXPANDED_MIN_HEIGHT_PX, 8.0, 6.0)
    );
    assert!((TOOL_HEADER_EXPANDED_MIN_HEIGHT_PX - 28.8).abs() < 1e-4);
    assert_eq!(
        tool_header_metrics(false),
        (TOOL_HEADER_COLLAPSED_MIN_HEIGHT_PX, 0.0, 0.0)
    );
    assert_eq!(TOOL_HEADER_COLLAPSED_MIN_HEIGHT_PX, 16.0);
    assert_eq!(PORTAL_TURN_BLOCK_GAP_PX, 20.0);
    let mut tool = ToolCallItem::default();
    (tool.id, tool.name) = ("t1".into(), "read_file".into());
    let asst = |content: &str, with_tool: bool| TranscriptMessage {
        role: MessageRole::Assistant,
        content: content.into(),
        tool_calls: with_tool.then(|| tool.clone()).into_iter().collect(),
        ..TranscriptMessage::default()
    };
    let (text_only, text_and_tool) = (asst("Final answer", false), asst("Inspecting first.", true));
    let (tool_only, mut reasoning_and_text) = (asst("", true), asst("Final answer", false));
    reasoning_and_text.reasoning_summary = Some("Thought".into());
    let mut with_approval = asst("", true);
    with_approval.approval = Some(ApprovalCardModel::default());
    let mut with_clarify = asst("", false);
    with_clarify.clarify = Some(ClarifyCardModel::default());
    assert_eq!(assistant_pair_gap(&text_only, &text_only), 12.0);
    assert_eq!(assistant_pair_gap(&text_and_tool, &tool_only), 6.0);
    assert_eq!(assistant_pair_gap(&tool_only, &tool_only), 6.0);
    assert_eq!(assistant_pair_gap(&tool_only, &reasoning_and_text), 4.0);
    assert_eq!(assistant_pair_gap(&tool_only, &text_only), 20.0);
    assert_eq!(assistant_pair_gap(&text_and_tool, &text_only), 20.0);
    assert_eq!(assistant_pair_gap(&text_and_tool, &text_and_tool), 20.0);
    assert_eq!(assistant_pair_gap(&text_only, &tool_only), 20.0);
    assert_eq!(assistant_pair_gap(&with_approval, &tool_only), 20.0);
    assert_eq!(assistant_pair_gap(&tool_only, &with_clarify), 20.0);
    let chain = [text_and_tool, tool_only, text_only];
    assert_eq!(message_top_margin(1, &chain), 6.0);
    assert_eq!(message_top_margin(2, &chain), 20.0);
}
#[test]
fn scroll_pill_mounts_below_block_threshold_and_hides_when_empty() {
    use gpui::{ListOffset, ScrollHandle};
    assert_eq!(crate::windowing::BLOCK_THRESHOLD, 32);
    let (th, mut m) = (Theme::dark(), Metrics::default());
    let (mut st, sh) = (TranscriptState::default(), ScrollHandle::new());
    let vp_at = |anchor| Viewport {
        size: size(px(800.0), px(400.0)),
        anchor,
    };
    let (bot, top) = (vp_at(None), vp_at(Some(ListOffset::default())));
    let probe = |s: &TranscriptState, w: Option<(Viewport, &mut Metrics)>| {
        let p = ScrollPillState::default();
        assert!(!p.is_visible() && p.update_visible(100.0));
        let _ = match w {
            Some(_) => render_transcript_inner(s, w, None, None, Some(&p), &th, |_, _, _| {}),
            None => render_transcript_with_pill(s, None, Some(&p), &th, |_, _, _| {}),
        };
        p.is_visible()
    };
    assert!(!probe(&st, None));
    for n in [1, 6, 18, 31, 32] {
        st.messages.resize_with(n, TranscriptMessage::default);
        let _ = render_transcript_with_scroll(&st, Some(&sh), &th, |_, _, _| {});
        assert!(probe(&st, None) && probe(&st, Some((bot, &mut m))), "n={n}");
    }
    let row = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(40.0)));
    m.record(0, vec![row; 32]);
    assert!(probe(&st, Some((top, &mut m))) && !probe(&st, Some((bot, &mut m))));
}
#[test]
fn tool_count_label_visibility_and_style_match_scaffold_meta() {
    use crate::cards::{
        TOOL_COUNT_LABEL_FONT_SIZE_PX as SZ, build_tool_count_label, render_tool_card,
        tool_header_count_label as count_of,
    };
    use ToolCallStatus as S;
    use wings_tokens::generated::colors::CONVERSATION_SCAFFOLD_META;
    let mk = |status, count: Option<&str>| ToolCallItem {
        id: "t1".into(),
        name: "clarify".into(),
        title: "Asked a question".into(),
        count_label: count.map(str::to_owned),
        status,
        ..ToolCallItem::default()
    };
    assert!(SZ == 10.0 && count_of(&mk(S::Done, None)).is_none());
    assert!(count_of(&mk(S::Done, Some("  "))).is_none());
    assert!(count_of(&mk(S::Running, Some("1 item"))).is_none());
    assert!(count_of(&mk(S::Error, Some("1 item"))).is_none());
    assert!(count_of(&mk(S::Done, Some(" 1 item "))) == Some("1 item"));
    for theme in [Theme::dark(), Theme::light()] {
        let mut badge = build_tool_count_label("1 item", &theme);
        let s = badge.style();
        assert!((s.flex_grow, s.flex_shrink) == (Some(0.0), Some(0.0)));
        assert!(s.text.white_space == Some(gpui::WhiteSpace::Nowrap));
        assert!(s.text.font_size == Some(px(10.0).into()));
        assert!(s.text.line_height == Some(px(16.0).into()));
        assert!(s.text.font_weight == Some(Theme::weight_regular()));
        let fg = theme.token_color("conversation-scaffold-meta", CONVERSATION_SCAFFOLD_META);
        let ff = s.text.font_features.as_ref().expect("tnum");
        assert!(s.text.color == Some(fg) && ff.tag_value_list() == [("tnum".into(), 1)]);
        let _ = badge.into_any_element();
        for (st, exp) in [
            (S::Done, false),
            (S::Done, true),
            (S::Running, false),
            (S::Error, false),
        ] {
            let mut it = mk(st, Some("1 item"));
            it.expanded = exp;
            let _ = render_tool_card(&it, &theme, |_, _, _| {}).into_any_element();
        }
    }
}
#[path = "view_wait_tests.rs"]
mod wait_tests;
