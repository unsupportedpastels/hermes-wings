//! Unit tests for [`crate::widgets`] clarify card and floating scroll-to-bottom pill.
use super::*;
use crate::cards::render_clarify_card;
use crate::model::{ClarifyCardModel, MessageRole, TranscriptMessage, TranscriptState};
use crate::view::{render_scroll_to_bottom, render_transcript, render_transcript_with_scroll};
use crate::windowing::BLOCK_THRESHOLD;
use gpui::{Bounds, FlexDirection, IntoElement, Styled, point, px, relative, size};
use std::rc::Rc;
use wings_protocol::core::ClarifyQuestionItem;
use wings_tokens::generated::colors;
use wings_ui::Theme;
#[test]
fn clarify_card_renders_stacked_full_width_rows_and_other_row() {
    assert!([0, 1, 2, 3].map(clarify_letter) == ["A", "B", "C", "D"]);
    let (rec, rest) = ("Both caches (Recommended)", "REST only");
    assert!(split_recommended(rec) == ("Both caches", Some("(Recommended)")));
    assert!(split_recommended(rest) == (rest, None));
    let hdr = (clarify_header_label(1, 0), clarify_header_label(3, 1));
    assert!(hdr == ("1 question".into(), "1 of 3 answered".into()));
    let h: ActionHandler = Rc::new(|_, _, _| {});
    let mk_q = |qid: &str, q: &str, cs: &[&str], multi_select| ClarifyQuestionItem {
        qid: qid.into(),
        question: q.into(),
        choices: cs.iter().map(|&s| s.into()).collect(),
        multi_select,
    };
    let cs = [rec, rest, "Sidebar only"];
    let qs = vec![mk_q("q1", "Which layer?", &cs, false)];
    let (mut model, mut open_ended) = (ClarifyCardModel::default(), ClarifyCardModel::default());
    (model.id, model.prompt, model.questions) = ("clr_1".into(), "Unused prompt".into(), qs);
    (open_ended.id, open_ended.questions) = ("clr_2".into(), vec![mk_q("q2", "Notes?", &[], true)]);
    let empty = ClarifyCardModel::default();
    let (p, l, r1) = (
        |v| Some(px(v).into()),
        |v| Some(px(v).into()),
        Some(relative(1.0).into()),
    );
    for t in [Theme::dark(), Theme::light()] {
        let hover_fill = t.token_color("chrome-action-hover", colors::CHROME_ACTION_HOVER);
        let mut shell = build_clarify_shell(&t);
        let ss = shell.style();
        assert!(ss.flex_direction == Some(FlexDirection::Column) && ss.size.width == r1);
        assert!(
            ss.padding.left == p(CLARIFY_SHELL_PAD_X) && ss.padding.top == p(CLARIFY_SHELL_PAD_Y)
        );
        assert!(ss.gap.height == l(12.0) && ss.background == Some(t.card_inline().into()));
        assert!(ss.border_color == Some(t.transparent()) && ss.border_widths.top.is_none());
        assert_eq!(ss.text.font_weight, Some(Theme::weight_regular()));
        let act_a = TranscriptAction::AnswerClarify("clr_1".into(), rec.into());
        let st_a = ClarifyRowState {
            active: true,
            selected: false,
        };
        let l0 = clarify_letter(0);
        let mut a_row = build_clarify_choice_row("opt-a".into(), l0, rec, st_a, &t, act_a, &h);
        let ar = a_row.style();
        assert!(ar.size.width == r1 && ar.padding.left == p(6.0) && ar.padding.top == p(4.0));
        assert!(ar.gap.width == l(8.0) && ar.background == Some(hover_fill.into()));
        assert_eq!(ar.text.color, Some(t.text_primary()));
        let (act_b, st_b) = (
            TranscriptAction::AnswerClarify("clr_1".into(), rest.into()),
            ClarifyRowState::default(),
        );
        let l1 = clarify_letter(1);
        let mut i_row = build_clarify_choice_row("opt-b".into(), l1, rest, st_b, &t, act_b, &h);
        let ir = i_row.style();
        assert!(
            ir.background == Some(t.transparent().into())
                && ir.text.color == Some(t.text_secondary())
        );
        let mut pb = build_clarify_key_badge("A".into(), true, false, &t);
        assert_eq!(pb.style().border_color, Some(t.text_brand()));
        let mut sb = build_clarify_key_badge("B".into(), false, true, &t);
        assert_eq!(sb.style().background, Some(t.brand().into()));
        let mut other = build_clarify_other_row("D".into(), &t);
        assert_eq!(other.style().size.width, r1);
        drop((shell, a_row, i_row, pb, sb, other));
        drop(build_clarify_confirm_bar("clr_1", None, &t, &h));
        for m in [&model, &open_ended, &empty] {
            let _ = render_clarify_card(m, &t, |_, _, _| {}).into_any_element();
        }
    }
}
#[test]
fn floating_scroll_to_bottom_pill_uses_composer_fill_and_centers_above_bottom() {
    use gpui::ScrollHandle;
    assert_eq!(format_scroll_to_bottom_label(None), "Scroll to bottom");
    assert_eq!(format_scroll_to_bottom_label(Some(0)), "Scroll to bottom");
    assert_eq!(format_scroll_to_bottom_label(Some(1)), "1 message");
    assert_eq!(format_scroll_to_bottom_label(Some(33)), "33 messages");
    let viewport = Bounds::new(point(px(541.0), px(55.0)), size(px(892.0), px(668.0)));
    let origin = compute_scroll_pill_origin(viewport, size(px(122.0), px(32.0)), 0.0);
    assert_eq!(origin, point(px(926.0), px(691.0)));
    assert!(is_scrolled_above_bottom(px(1200.0), viewport.bottom()));
    assert!(!is_scrolled_above_bottom(px(723.0), viewport.bottom()));
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let handle = ScrollHandle::new();
    let mut long_state = TranscriptState::default();
    for i in 0..BLOCK_THRESHOLD {
        long_state.messages.push(TranscriptMessage {
            id: format!("m{i}"),
            role: MessageRole::Assistant,
            content: format!("Row {i}"),
            ..TranscriptMessage::default()
        });
    }
    let p = |v| Some(px(v).into());
    for theme in [Theme::dark(), Theme::light()] {
        let mut pill = build_scroll_to_bottom_pill(Some(33), &theme, &handler);
        let ps = pill.style();
        let bc = theme.token_color("color-border", colors::COLOR_BORDER);
        assert!(ps.size.height == p(SCROLL_TO_BOTTOM_HEIGHT_PX));
        assert!(ps.background == Some(theme.composer_fill().into()));
        assert!(ps.border_color == Some(bc.opacity(0.65)));
        assert!(ps.border_widths.top == Some(px(1.0).into()));
        assert!(ps.text.color == Some(theme.text_tertiary()));
        assert!(ps.text.font_weight == Some(Theme::weight_medium()));
        assert!(ps.text.white_space.is_none());
        let _ = pill.into_any_element();
        let _ = render_floating_scroll_to_bottom(33, None, 14.0, None, &theme, &handler)
            .into_any_element();
        let _ = render_scroll_to_bottom(&theme, |_, _, _| {}).into_any_element();
        let _ = render_transcript(&long_state, &theme, |_, _, _| {}).into_any_element();
        let _ = render_transcript_with_scroll(&long_state, Some(&handle), &theme, |_, _, _| {})
            .into_any_element();
    }
}
#[test]
fn scroll_pill_host_offset_mask_and_below_count_match_desktop() {
    let host_viewport = Bounds::new(point(px(541.0), px(55.0)), size(px(892.0), px(667.0)));
    let pill_size = size(px(122.0), px(SCROLL_TO_BOTTOM_HEIGHT_PX));
    let origin = compute_scroll_pill_origin(
        host_viewport,
        pill_size,
        SCROLL_TO_BOTTOM_HOST_BOTTOM_INSET_PX,
    );
    assert_eq!(origin, point(px(926.0), px(693.0)));
    let mask = compute_scroll_pill_mask(host_viewport, origin, pill_size);
    assert_eq!(mask.origin, host_viewport.origin);
    assert_eq!(mask.bottom(), px(725.0));
    let inside_origin = compute_scroll_pill_origin(host_viewport, pill_size, 14.0);
    assert_eq!(
        compute_scroll_pill_mask(host_viewport, inside_origin, pill_size),
        host_viewport
    );
    let entries = vec![
        (px(135.0), 1),
        (px(270.0), 1),
        (px(722.0), 1),
        (px(723.0), 1),
        (px(723.5), 1),
        (px(900.0), 2),
    ];
    assert_eq!(count_messages_below(&entries, px(722.0)), 3);
    assert_eq!(count_messages_below(&entries, px(900.0)), 0);
    let (ctr, nw) = (
        Some(gpui::TextAlign::Center),
        Some(gpui::WhiteSpace::Nowrap),
    );
    for none_like in [None, Some(0)] {
        let mut lbl = build_scroll_to_bottom_label(none_like);
        let t = &lbl.style().text;
        assert!(t.white_space.is_none() && t.text_align == ctr);
    }
    let want_tnum = [("tnum".to_owned(), 1)];
    for n in [1, 32] {
        let mut lbl = build_scroll_to_bottom_label(Some(n));
        let t = &lbl.style().text;
        let feats = t.font_features.as_ref().map(|f| f.0.as_slice());
        assert!(t.white_space == nw && feats == Some(&want_tnum[..]));
    }
    assert!(scroll_pill_wrap_width(px(272.0)) == Some(px(136.0)));
    assert!(scroll_pill_wrap_width(px(892.0)) == Some(px(446.0)));
    for bad in [0.0, -4.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(scroll_pill_wrap_width(px(bad)), None, "bad={bad}");
    }
    use crate::model::ToolCallItem;
    use crate::view::message_below_weights as w_of;
    let mk = |role, s: &str, tool: bool| TranscriptMessage {
        role,
        content: s.into(),
        tool_calls: tool.then(ToolCallItem::default).into_iter().collect(),
        ..Default::default()
    };
    let (u, a) = (
        mk(MessageRole::User, "hi", false),
        mk(MessageRole::Assistant, "ok", false),
    );
    let (at, to) = (
        mk(MessageRole::Assistant, "r", true),
        mk(MessageRole::Assistant, "", true),
    );
    let cases = [
        (vec![], vec![]),
        (
            vec![u.clone(), at.clone(), to.clone(), a.clone()],
            vec![1, 0, 0, 1],
        ),
        (vec![a.clone(), a.clone()], vec![1, 1]),
        (
            vec![a.clone(), a.clone(), to.clone(), a.clone()],
            vec![1, 0, 0, 1],
        ),
        (vec![to.clone(), a.clone()], vec![0, 1]),
        (vec![to.clone(), u.clone()], vec![1, 1]),
        (vec![a.clone(), to.clone(), u.clone()], vec![0, 1, 1]),
    ];
    for (msgs, want) in cases {
        assert_eq!(w_of(&msgs), want);
    }
    let mut long: Vec<TranscriptMessage> = (0..18).flat_map(|_| [u.clone(), a.clone()]).collect();
    long.extend([u, at, to, a]);
    let w = w_of(&long);
    assert_eq!(
        (w.iter().sum::<usize>(), w[6..].iter().sum::<usize>()),
        (38, 32)
    );
}
#[test]
fn message_top_margin_reserves_action_bar_between_settled_assistant_and_user() {
    use crate::view::message_top_margin;
    let msg = |role, content: &str| TranscriptMessage {
        role,
        content: content.to_owned(),
        ..TranscriptMessage::default()
    };
    let msgs = vec![
        msg(MessageRole::User, "Hello"),
        msg(MessageRole::Assistant, "Reply"),
        msg(MessageRole::User, "Follow-up"),
        msg(MessageRole::User, "Another"),
        msg(MessageRole::Assistant, ""),
        msg(MessageRole::User, "After tool-only"),
        msg(MessageRole::Assistant, "One"),
        msg(MessageRole::Assistant, "Two"),
    ];
    assert_eq!(message_top_margin(0, &msgs), 0.0);
    assert_eq!(message_top_margin(1, &msgs), 18.0);
    assert_eq!(message_top_margin(2, &msgs), 30.0);
    assert_eq!(message_top_margin(3, &msgs), 6.0);
    assert_eq!(message_top_margin(5, &msgs), 18.0);
    assert_eq!(message_top_margin(7, &msgs), 12.0);
}
#[test]
fn clarify_skip_confirm_hover_actions_and_approval_session_are_wired() {
    use crate::cards::render_approval_card;
    use crate::message_actions::{
        ACTION_BUTTON_REST_OPACITY, ASSISTANT_ACTION_BAR_HEIGHT_PX, build_assistant_action_button,
        render_assistant_hover_actions,
    };
    use crate::model::ApprovalCardModel;
    use gpui::{CursorStyle, Visibility};
    use wings_protocol::core::ApprovalKind;
    let empty_ans = TranscriptAction::AnswerClarify("clr_1".into(), String::new());
    assert_eq!(clarify_skip_action("clr_1"), empty_ans);
    let mut state = TranscriptState::default();
    let sel_r = TranscriptAction::SelectClarify("clr_1".into(), "REST only".into());
    assert!(state.apply_action(&sel_r) && !state.apply_action(&sel_r));
    assert!(state.clarify_selections.get("clr_1").map(String::as_str) == Some("REST only"));
    assert!(state.apply_action(&empty_ans) && !state.clarify_selections.contains_key("clr_1"));
    let (handler, theme): (ActionHandler, Theme) = (Rc::new(|_, _, _| {}), Theme::dark());
    let hand = Some(CursorStyle::PointingHand);
    let mut skip = build_clarify_skip_button("clr_1", &theme, &handler);
    assert_eq!(skip.style().mouse_cursor, hand);
    let (p, l) = (|v| Some(px(v).into()), |v| Some(px(v).into()));
    let mut dis = build_clarify_confirm_button("clr_1", None, &theme, &handler);
    let (ds, op) = (dis.style(), theme.opacity_disabled());
    let d_bg = theme.stage().blend(theme.primary().opacity(op));
    assert!(op == 0.4 && ds.opacity == Some(1.0) && ds.background == Some(d_bg.into()));
    assert!(ds.corner_radii.top_left == Some(px(radius::PORTAL_RADIUS_CONTROL).into()));
    assert!(ds.gap.width == p(4.0) && ds.mouse_cursor.is_none());
    let mut en = build_clarify_confirm_button("clr_1", Some("REST only"), &theme, &handler);
    assert!(en.style().opacity == Some(1.0) && en.style().mouse_cursor == hand);
    drop((skip, dis, en));
    let mut model = ClarifyCardModel {
        id: "clr_1".into(),
        ..Default::default()
    };
    model.questions.push(ClarifyQuestionItem {
        qid: "q1".into(),
        question: "Which layer?".into(),
        choices: vec!["Both".into(), "REST only".into()],
        multi_select: false,
    });
    let _ = render_clarify_card_with_handler(&model, Some("REST only"), &theme, &handler);
    for branch_label in [None, Some("main".to_owned())] {
        let mut msg = TranscriptMessage {
            branch_label,
            ..Default::default()
        };
        (msg.id, msg.role, msg.content) =
            ("a1".into(), MessageRole::Assistant, "Settled reply.".into());
        let grp = SharedString::new_static("msg-a1-msg-group");
        let mut bar = render_assistant_hover_actions("msg-a1", &msg, grp, &theme, &handler);
        let (bs, h) = (bar.style(), ASSISTANT_ACTION_BAR_HEIGHT_PX);
        assert!(h == 30.0 && bs.visibility == Some(Visibility::Hidden) && bs.gap.width == p(6.0));
        assert!(bs.size.height == l(h) && bs.margin.bottom == l(-h));
    }
    let (act, lbl) = (
        TranscriptAction::CopyCode("hi".into()),
        strings::ASSISTANT_THREAD_COPY,
    );
    let mut btn =
        build_assistant_action_button("act-copy".into(), Icon::Copy, lbl, act, &theme, &handler);
    let (s, reg) = (btn.style(), Some(Theme::weight_regular()));
    let bg = theme.token_color("portal-raw-ink-2", colors::PORTAL_RAW_INK_2);
    assert!(s.size.width == l(30.0) && s.size.height == l(30.0));
    assert!(s.corner_radii.top_left == Some(px(radius::PORTAL_RADIUS_CONTROL).into()));
    assert!(s.background == Some(bg.into()) && s.text.color == Some(theme.text_tertiary()));
    assert!(s.opacity == Some(ACTION_BUTTON_REST_OPACITY) && s.text.font_weight == reg);
    assert!(s.text.font_size == Some(px(font_size::PORTAL_TYPE_META_SIZE).into()));
    let mut tip = wings_ui::tooltip::tooltip_surface("Copy", &theme);
    assert_eq!(
        tip.style().corner_radii.top_left,
        Some(px(radius::PORTAL_RADIUS_CARD).into())
    );
    assert_eq!(tip.style().text.font_weight, reg);
    let mut pill = build_scroll_to_bottom_pill(Some(2), &theme, &handler);
    assert_eq!(pill.style().mouse_cursor, hand);
    assert!(
        TranscriptAction::ApproveSession("ap1".into()) != TranscriptAction::Approve("ap1".into())
    );
    for kind in [
        ApprovalKind::Command,
        ApprovalKind::Folder,
        ApprovalKind::Website,
        ApprovalKind::Schedule,
    ] {
        let mut card = ApprovalCardModel::command_card("ap1", "cargo test", "Run check");
        card.facts.kind = kind;
        let _ = render_approval_card(&card, &theme, |_, _, _| {}).into_any_element();
    }
}
#[test]
fn user_hover_actions_hide_at_rest_and_emit_copy() {
    use crate::message_actions::{
        render_user_hover_actions, user_copy_action, user_message_group_name,
    };
    use crate::model::MessageAttachment;
    use gpui::Visibility;
    let content = "Please summarize this diff.";
    assert_eq!(
        user_copy_action(content),
        TranscriptAction::CopyCode(content.to_owned())
    );
    assert_eq!(
        user_message_group_name("msg-u1").as_ref(),
        "transcript-user-msg-group"
    );
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut bar = render_user_hover_actions("msg-u1", content, &theme, &handler);
        assert_eq!(bar.style().visibility, Some(Visibility::Hidden));
        let _ = bar.into_any_element();
        let mk_u = |id: &str, c: &str, streaming, attachments| TranscriptMessage {
            id: id.into(),
            role: MessageRole::User,
            content: c.into(),
            streaming,
            attachments,
            ..Default::default()
        };
        let att = MessageAttachment {
            id: "a1".into(),
            label: "notes.txt".into(),
            badge: Some("TXT".into()),
            is_image: false,
        };
        let state = TranscriptState {
            messages: vec![
                mk_u("u1", content, false, vec![]),
                mk_u("u2", "Still sending...", true, vec![]),
                mk_u("u3", "   ", false, vec![att]),
            ]
            .into(),
            ..Default::default()
        };
        let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
    }
}
#[test]
fn scroll_pill_fold_extension_sanitization_and_below_counts_match_desktop() {
    for bad in [0.0, -0.0, -12.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(sanitize_fold_extension(bad), 0.0, "bad={bad}");
        assert_eq!(scroll_pill_fold_extension(bad, 54.0), 0.0, "d={bad}");
        assert_eq!(scroll_pill_fold_extension(82.0, bad), 0.0, "s={bad}");
        assert_eq!(scroll_pill_fold_y(px(601.0), bad), px(601.0), "y={bad}");
    }
    for (dh, sf, want) in [
        (158.0, 130.0, 126.0), // narrow-width-chat: 601 + 126 = 727
        (82.0, 54.0, 58.0),    // transcript-scroll-bottom-pill / rich: 777 + 58 = 835
        (137.0, 83.0, 81.0),   // tray + coding row: 722 + 81 = 803
        (108.0, 54.0, 52.0),   // tray, no coding row: 751 + 52 = 803
        (178.0, 150.0, 154.0), // attachments expanded: 681 + 154 = 835
        (82.0, 200.0, 82.0),   // surface clamped to dock
        (100.0, 2.0, 0.0),     // negative net bucket delta clamped to 0
        (f32::MAX, 130.0, 128.0),
    ] {
        assert_eq!(scroll_pill_fold_extension(dh, sf), want, "{dh}/{sf}");
    }
    let f_nar = scroll_pill_fold_y(px(601.0), 126.0);
    assert!(f_nar == px(727.0) && scroll_pill_fold_y(px(f32::MAX), 126.0) == px(f32::MAX));
    let narrow = [(px(171.0), 1), (px(668.8), 1)];
    let cnt = count_messages_below;
    assert!(cnt(&narrow, px(601.0)) == 1 && cnt(&narrow, f_nar) == 0);
    assert!(cnt(&[(px(728.0), 1)], f_nar) == 0 && cnt(&[(px(728.5), 1)], f_nar) == 1);
    let f_long = scroll_pill_fold_y(px(777.0), 58.0);
    for (t3, t4) in [(772.0, 873.0), (778.0, 882.0)] {
        let mut e = vec![(px(t3), 1); 6];
        e.push((px(t4), 1));
        e.extend(std::iter::repeat_n((px(1200.0), 1), 31));
        assert!(cnt(&e, px(777.0)) == 32 && cnt(&e, f_long) == 32);
    }
    assert!(cnt(&[(px(836.0), 1)], f_long) == 0 && cnt(&[(px(836.5), 1)], f_long) == 1);
    let p = ScrollPillState::default();
    assert!(p.fold_extension_px() == 0.0 && !p.record_dock_height(137.0));
    assert!(p.record_fold_extension(81.0) && p.fold_extension_px() == 81.0);
    assert!(!p.record_fold_extension(81.5) && p.record_fold_extension(81.6));
    assert!(p.sync_session(Some("s1")) && !p.update_visible(48.0) && p.update_visible(48.5));
    assert!(p.update_visible(16.5) && !p.update_visible(16.0));
    assert!(p.sync_session(Some("s2")) && (p.fold_extension_px() - 81.6).abs() < 1e-4);
    assert!(p.record_fold_extension(f32::NAN) && p.fold_extension_px() == 0.0);
    assert!(p.record_fold_extension(126.0));
    p.reset();
    assert_eq!(p.fold_extension_px(), 0.0);
}
#[test]
fn link_cards_enforce_http_https_urls_and_pointer_cursor() {
    use crate::link_card_parts::is_http_url;
    use crate::link_cards::{
        render_linear_chip, render_linear_hover_card, render_pr_chip, render_pr_hover_card,
    };
    use crate::model::HoverAnchor;
    use gpui::CursorStyle;
    for safe in [
        "https://github.com/acme/widget/pull/12",
        "http://example.com/issue",
        "HTTPS://LINEAR.APP/acme/issue/ENG-1",
        "http://é",
    ] {
        assert!(is_http_url(safe), "expected safe: {safe}");
    }
    for unsafe_url in [
        "",
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "file:///etc/passwd",
        "data:text/html,<script>",
        "ftp://example.com/a",
        "https://",
        "https:///etc/passwd",
        "https://?a=1",
        "https://#frag",
        "https://example.com/a b",
        "https://example.com/\n",
        "acme/widget#12",
    ] {
        assert!(!is_http_url(unsafe_url), "expected rejected: {unsafe_url}");
    }
    let theme = Theme::dark();
    let noop = |_: TranscriptAction, _: &mut gpui::Window, _: &mut gpui::App| {};
    let (pr_u, lin_u) = (
        "https://github.com/acme/widget/pull/12",
        "http://linear.app/acme/issue/ENG-1",
    );
    let (hand, mut pr_ok) = (
        Some(CursorStyle::PointingHand),
        render_pr_chip("pr-ok", 12, pr_u, None, None, &theme, noop),
    );
    assert!(pr_ok.style().mouse_cursor == hand && pr_ok.style().background.is_none());
    let mut lin_ok = render_linear_chip("lin-ok", "ENG-1", lin_u, None, None, &theme, noop);
    assert!(lin_ok.style().mouse_cursor == hand && lin_ok.style().background.is_none());
    let _ = (pr_ok.into_any_element(), lin_ok.into_any_element());
    let bads = [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hi",
    ];
    for bad in bads {
        let mut pr_bad = render_pr_chip("pr-bad", 1, bad, None, None, &theme, noop);
        let mut lin_bad = render_linear_chip("lin-bad", "ENG-1", bad, None, None, &theme, noop);
        assert!(pr_bad.style().mouse_cursor.is_none() && lin_bad.style().mouse_cursor.is_none());
        let _ = (pr_bad.into_any_element(), lin_bad.into_any_element());
        let a = HoverAnchor::InPlace;
        let _ = render_pr_hover_card(bad, None, false, a, &theme, noop).into_any_element();
        let _ = render_linear_hover_card(bad, None, false, a, &theme, noop).into_any_element();
    }
}
#[test]
fn transcript_wait_row_and_card_spinners_match_portal_specs() {
    use crate::cards::{
        STATUS_GLYPH_CELL_PX, STATUS_SPINNER_PX, WAIT_LABEL_LINE_HEIGHT_PX, WAIT_ROW_MIN_HEIGHT_PX,
        build_status_glyph_cell, build_tool_running_spinner, build_wait_label, build_wait_spinner,
        render_reasoning_card, render_tool_card,
    };
    use crate::model::{ToolCallItem, ToolCallStatus};
    use crate::view::{build_user_bubble, render_wait_row};
    use gpui::{AlignItems, JustifyContent};
    use wings_tokens::generated::{font_size, opacity, spacing};
    use wings_ui::assets::icon_path;
    assert_eq!(STATUS_GLYPH_CELL_PX, 16.0);
    assert_eq!(STATUS_SPINNER_PX, 14.0);
    assert_eq!(
        (WAIT_ROW_MIN_HEIGHT_PX, WAIT_LABEL_LINE_HEIGHT_PX),
        (24.0, 16.8)
    );
    assert!(icon_path(Icon::StatusSpinner).ends_with("status-spinner.svg"));
    let (cs_src, vs_src) = (include_str!("cards.rs"), include_str!("view.rs"));
    assert!(cs_src.contains("spinner(STATUS_SPINNER_PX") && !cs_src.contains("status_working()"));
    assert!(!vs_src.contains("status_working()") && !cs_src.contains("Icon::Loader"));
    assert!(!vs_src.contains("Icon::Loader"));
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let quiet_pair = opacity("portal-text-quiet-opacity").expect("quiet opacity token");
    let mut u = TranscriptMessage::default();
    (u.id, u.role, u.content) = ("u1".into(), MessageRole::User, "Hello".into());
    let (p, reg) = (|v| Some(px(v).into()), Some(Theme::weight_regular()));
    for theme in [Theme::dark(), Theme::light()] {
        let mut wait_spin = build_wait_spinner(&theme);
        let ws = wait_spin.style();
        assert!(ws.size.width == p(14.0) && ws.size.height == p(14.0));
        assert!(
            ws.text.color == Some(theme.text_brand())
                && ws.text.color != Some(theme.status_working())
        );
        let _ = wait_spin.into_any_element();
        let mut cell = build_status_glyph_cell(build_wait_spinner(&theme));
        let cs = cell.style();
        assert!(
            cs.size.width == p(16.0) && cs.size.height == p(16.0) && cs.flex_shrink == Some(0.0)
        );
        assert!(
            cs.align_items == Some(AlignItems::Center)
                && cs.justify_content == Some(JustifyContent::Center)
        );
        let _ = cell.into_any_element();
        let mut label = build_wait_label(strings::ASSISTANT_THREAD_THINKING, &theme);
        let lt = &label.style().text;
        assert!(lt.font_size == Some(px(font_size::PORTAL_TYPE_META_SIZE).into()));
        assert!(lt.line_height == Some(px(16.8).into()) && lt.font_weight == reg);
        assert!(lt.color == Some(theme.text_primary()));
        let _ = label.into_any_element();
        let mut row = render_wait_row(&theme);
        let rs = row.style();
        let gap = Some(px(spacing::PORTAL_SPACE_TIGHT).into());
        assert!(rs.min_size.height == p(24.0) && rs.gap.width == gap);
        assert!(rs.text.font_weight == reg && rs.opacity == Some(theme.scalar(quiet_pair)));
        let _ = row.into_any_element();
        let mut spin = build_tool_running_spinner(&theme);
        let ss = spin.style();
        assert!(ss.size.width == p(14.0) && ss.size.height == p(14.0));
        assert!(ss.text.color == Some(theme.text_tertiary()));
        assert!(ss.text.color != Some(theme.status_working()));
        let _ = spin.into_any_element();
        let mut bubble = build_user_bubble("u1", &u, true, false, &theme, &handler);
        assert!(bubble.style().text.font_weight == reg);
        let _ = bubble.into_any_element();
        let mut wm = TranscriptMessage::default();
        (wm.id, wm.role, wm.streaming) = ("m-wait".into(), MessageRole::Assistant, true);
        let waiting = TranscriptState {
            busy: true,
            messages: vec![wm].into(),
            ..Default::default()
        };
        let mut root = render_transcript(&waiting, &theme, |_, _, _| {});
        assert!(root.style().text.font_weight == reg);
        let _ = root.into_any_element();
        let mut rt = ToolCallItem::default();
        (rt.id, rt.name, rt.title) = ("t-run".into(), "terminal".into(), "Running tests".into());
        rt.status = ToolCallStatus::Running;
        let _ = render_tool_card(&rt, &theme, |_, _, _| {}).into_any_element();
        let rc = render_reasoning_card(
            "m-wait",
            None,
            "Checking",
            false,
            true,
            &theme,
            |_, _, _| {},
        );
        let _ = rc.into_any_element();
    }
}
#[test]
fn attachment_image_format_and_thumbnails_render_in_dark_and_light() {
    use crate::cards::render_attachments_strip;
    use crate::model::{AttachmentImage, AttachmentImageFormat as Fmt, MessageAttachment};
    use crate::view::attachment_thumb::{
        TEST_PNG_1X1, THUMB_MAX_HEIGHT_PX, THUMB_RADIUS_PX, THUMB_STRIP_GAP_PX,
        render_attachments_strip_with_images,
    };
    use gpui::{AlignItems, FlexWrap};
    use std::collections::HashMap;
    use std::sync::Arc;
    use wings_tokens::generated::radius;
    for (mime, expected) in [
        ("image/png", Some(Fmt::Png)),
        (" IMAGE/JPEG ", Some(Fmt::Jpeg)),
        ("image/jpg", Some(Fmt::Jpeg)),
        ("image/webp;base64", Some(Fmt::Webp)),
        ("image/gif", Some(Fmt::Gif)),
        ("image/svg+xml", None),
        ("application/pdf", None),
        ("image/bmp", None),
        ("text/plain", None),
        ("", None),
    ] {
        assert_eq!(Fmt::from_mime(mime), expected, "mime={mime}");
    }
    let mk = |id: &str, label: &str, badge: &str, is_image: bool| MessageAttachment {
        id: id.into(),
        label: label.into(),
        badge: Some(badge.into()),
        is_image,
    };
    let atts = vec![
        mk("a1", "shot-1.png", "PNG", true),
        mk("a2", "shot-2.png", "PNG", true),
        mk("f1", "notes.txt", "TXT", false),
    ];
    let png = || AttachmentImage {
        format: Fmt::Png,
        bytes: Arc::from(TEST_PNG_1X1),
    };
    let empty = HashMap::new();
    let images = HashMap::from([("a1".into(), png()), ("shot-2.png".into(), png())]);
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    assert_eq!(THUMB_MAX_HEIGHT_PX, 192.0);
    assert_eq!(THUMB_RADIUS_PX, radius::RADIUS_LG);
    assert_eq!(THUMB_STRIP_GAP_PX, 8.0);
    for theme in [Theme::dark(), Theme::light()] {
        let mut base = render_attachments_strip("u0", &atts, &theme, &handler);
        let mut fb = render_attachments_strip_with_images("u0", &atts, &empty, &theme, &handler);
        let (bs, fs) = (base.style().clone(), fb.style());
        assert!(fs.gap.width == bs.gap.width && fs.align_items == bs.align_items);
        let mut strip =
            render_attachments_strip_with_images("u1", &atts, &images, &theme, &handler);
        let ss = strip.style();
        assert!(
            ss.flex_wrap == Some(FlexWrap::Wrap) && ss.align_items == Some(AlignItems::FlexStart)
        );
        assert_eq!(ss.gap.width, Some(px(THUMB_STRIP_GAP_PX).into()));
        let _ = (
            base.into_any_element(),
            fb.into_any_element(),
            strip.into_any_element(),
        );
        let roles = [MessageRole::User, MessageRole::Assistant];
        let messages = roles.into_iter().enumerate().map(|(i, role)| {
            let mut m = TranscriptMessage {
                id: format!("m{i}"),
                role,
                ..Default::default()
            };
            (m.content, m.attachments) = ("Compare".into(), atts.clone());
            m
        });
        let mut state = TranscriptState::default();
        (state.messages, state.attachment_images) = (messages.collect(), images.clone());
        let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
    }
}
#[test]
fn clarify_multi_select_batch_encoding_and_bounds() {
    use gpui::CursorStyle;
    let q = |qid: &str, cs: &[&str], multi_select| ClarifyQuestionItem {
        qid: qid.into(),
        question: format!("{qid}?"),
        choices: cs.iter().map(|&s| s.into()).collect(),
        multi_select,
    };
    let card = |id: &str, questions| ClarifyCardModel {
        id: id.into(),
        questions,
        ..Default::default()
    };
    fn raw<'a>(s: &'a TranscriptState, id: &str) -> Option<&'a str> {
        s.clarify_selections.get(id).map(String::as_str)
    }
    fn pks<'a>(s: &'a TranscriptState, m: &ClarifyCardModel) -> ClarifyPicks<'a> {
        ClarifyPicks::from_raw(m, raw(s, &m.id))
    }
    let pk = clarify_pick_action;
    let ans = |s: &TranscriptState, m: &ClarifyCardModel| confirm_answer_from_picks(m, &pks(s, m));
    let cnt = |s: &TranscriptState, m: &ClarifyCardModel| pks(s, m).answered_count(m);
    let has =
        |s: &TranscriptState, m: &ClarifyCardModel, qid: &str, c| pks(s, m).list(qid).contains(&c);
    let (h, t): (ActionHandler, Theme) = (Rc::new(|_, _, _| {}), Theme::dark());
    let (rec, rest, gql) = ("Both caches (Recommended)", "REST only", "GraphQL");
    let hand = Some(CursorStyle::PointingHand);
    // 1. Single-question single-select preserves exact raw action, state, and Confirm payload.
    let single = card("s1", vec![q("q1", &[rec, rest], false)]);
    let mut st = TranscriptState::default();
    let p_rec = pk("s1", "q1", rec, false, false);
    assert!(p_rec == TranscriptAction::SelectClarify("s1".into(), rec.into()));
    assert!(st.apply_action(&p_rec) && !st.apply_action(&p_rec) && raw(&st, "s1") == Some(rec));
    assert!(ans(&st, &single).as_deref() == Some(rec) && cnt(&st, &single) == 1);
    assert!(st.apply_action(&TranscriptAction::AnswerClarify("s1".into(), "ok".into())));
    assert!(raw(&st, "s1").is_none());
    // 2. Single-question multi-select toggles on/off, strips (Recommended), encodes JSON array.
    let multi = card("m1", vec![q("q1", &[rec, rest], true)]);
    let pm_a = pk("m1", "q1", rec, true, true);
    let pm_b = pk("m1", "q1", rest, true, true);
    assert!(ans(&st, &multi).is_none() && st.apply_action(&pm_a) && st.apply_action(&pm_b));
    let both = r#"["Both caches","REST only"]"#;
    assert_eq!(ans(&st, &multi).as_deref(), Some(both));
    let mut on = build_clarify_confirm_button("m1", Some(both), &t, &h);
    assert!(on.style().opacity == Some(1.0) && on.style().mouse_cursor == hand);
    assert!(st.apply_action(&pm_a) && ans(&st, &multi).as_deref() == Some(r#"["REST only"]"#));
    assert!(st.apply_action(&pm_b) && raw(&st, "m1").is_none() && ans(&st, &multi).is_none());
    let mut off = build_clarify_confirm_button("m1", None, &t, &h);
    let (os, p) = (off.style(), t.primary().into());
    assert!(os.background != Some(p) && os.opacity == Some(1.0) && os.mouse_cursor.is_none());
    drop((on, off));
    // Raw SelectClarify toggles when multi-select card is mounted and migrates legacy scalar.
    let mut mm = TranscriptMessage::default();
    (mm.id, mm.clarify) = ("msg-m".into(), Some(multi.clone()));
    st.messages.push(mm);
    st.clarify_selections.insert("m1".into(), rec.into());
    assert!(st.select_clarify("m1", rest) && ans(&st, &multi).as_deref() == Some(both));
    assert!(
        st.select_clarify("m1", rec) && ans(&st, &multi).as_deref() == Some(r#"["REST only"]"#)
    );
    // 3. Multi-question batch: independent per-qid selections, no cross-highlight, JSON object.
    let q1 = q("q1", &["Both (Recommended)", rest], false);
    let batch = card("b1", vec![q1, q("q2", &[rest, gql], true)]);
    let (r_act, r_idle) = (
        ClarifyRowState {
            active: true,
            selected: false,
        },
        ClarifyRowState::default(),
    );
    assert!(cnt(&st, &batch) == 0 && clarify_row_state(false, false, 0, 0) == r_act);
    assert!(clarify_row_state(false, false, 1, 0) == r_idle);
    let bq1_r = pk("b1", "q1", "Both (Recommended)", false, true);
    let bq1_s = pk("b1", "q1", rest, false, true);
    let bq2_s = pk("b1", "q2", rest, true, true);
    let bq2_g = pk("b1", "q2", gql, true, true);
    assert!(st.apply_action(&bq1_r) && !st.apply_action(&bq1_r) && cnt(&st, &batch) == 1);
    assert_eq!(ans(&st, &batch).as_deref(), Some(r#"{"q1":"Both"}"#));
    assert!(st.apply_action(&bq1_s) && has(&st, &batch, "q1", rest));
    assert!(!has(&st, &batch, "q2", rest) && clarify_row_state(false, true, 1, 0) == r_idle);
    assert!(st.apply_action(&bq2_s) && st.apply_action(&bq2_g) && cnt(&st, &batch) == 2);
    let wb = r#"{"q1":"REST only","q2":"[\"REST only\",\"GraphQL\"]"}"#;
    assert_eq!(ans(&st, &batch).as_deref(), Some(wb));
    let (r_b1, q2a) = (raw(&st, "b1"), q("q:1\"", &["x"], false));
    drop(render_clarify_card_with_handler(&batch, r_b1, &t, &h));
    assert!(st.apply_action(&bq2_s) && st.apply_action(&bq2_g));
    assert_eq!(ans(&st, &batch).as_deref(), Some(r#"{"q1":"REST only"}"#));
    // Direct map removal (workspace_actions.rs) and AnswerClarify both clear batch state cleanly.
    st.clarify_selections.remove("b1");
    assert!(ans(&st, &batch).is_none() && raw(&st, "m1").is_some() && st.apply_action(&bq1_s));
    let ab = TranscriptAction::AnswerClarify("b1".into(), wb.into());
    assert!(st.apply_action(&ab) && !st.apply_action(&clarify_skip_action("b1")));
    assert!(raw(&st, "b1").is_none());
    // 4. Special characters in qid & choice escape per RFC 8259 without panicking.
    let weird = "a\\b\nc\t\x08\x0c\x01é (Recommended)";
    let esc = card("e1", vec![q("q:1\"\\", &[weird], true)]);
    assert!(st.apply_action(&pk("e1", "q:1\"\\", weird, true, true)));
    let we = r#"["a\\b\nc\t\b\f\u0001é"]"#;
    assert_eq!(ans(&st, &esc).as_deref(), Some(we));
    let esc2 = card("e2", vec![q2a, q("q:2", &["y"], false)]);
    assert!(st.apply_action(&pk("e2", "q:1\"", "x", false, true)));
    assert_eq!(ans(&st, &esc2).as_deref(), Some(r#"{"q:1\"":"x"}"#));
}
#[test]
fn clarify_recommended_highlight_dims_to_tertiary_in_dark_theme() {
    use gpui::{Rgba, TextStyle};
    let eq = |a: Rgba, b: Rgba| (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() < 3e-3;
    let nf = |c, t: &Theme| recommended_highlight(c, t).fade_out.is_none();
    for (dark, base) in [(true, Theme::dark()), (false, Theme::light())] {
        for skin in wings_ui::ThemeSkin::ALL {
            let t = base.with_skin(skin);
            let (card, want) = (Rgba::from(t.card_inline()), t.text_tertiary());
            let (wr, low) = (card.blend(Rgba::from(want)), want.opacity(0.25));
            for ink in [t.text_primary(), t.text_secondary()] {
                let (mut ts, hi) = (TextStyle::default(), recommended_highlight(ink, &t));
                ts.color = ink;
                let out = ts.highlight(hi).color;
                let (gr, ir) = (card.blend(Rgba::from(out)), card.blend(Rgba::from(ink)));
                let dir = if dark { gr.r < ir.r } else { gr.r > ir.r };
                assert!((out.a - want.a).abs() < 1e-4 && out.a < ink.a && dir && eq(gr, wr));
            }
            assert!(low.a > 0.0 && low.a < want.a && nf(low, &t) && nf(t.transparent(), &t));
        }
    }
}
