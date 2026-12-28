//! Unit tests for [`crate::clarify_slot`] inline clarify input injection and focus parity.

use super::*;
use crate::model::{MessageRole, TranscriptMessage};
use crate::widgets::{build_clarify_input_box, build_clarify_other_row, clarify_row_state};
use gpui::{CursorStyle, IntoElement};
use wings_protocol::core::ClarifyQuestionItem;

fn sample_q(qid: &str, choices: &[&str], multi: bool) -> ClarifyQuestionItem {
    ClarifyQuestionItem {
        qid: qid.into(),
        question: format!("Question {qid}?"),
        choices: choices.iter().map(|s| (*s).to_owned()).collect(),
        multi_select: multi,
    }
}

fn sample_card(id: &str, questions: Vec<ClarifyQuestionItem>) -> ClarifyCardModel {
    ClarifyCardModel {
        id: id.into(),
        prompt: "Choose".into(),
        questions,
    }
}

fn slot(card_id: &str, qid: &str) -> ClarifyInputSlot {
    ClarifyInputSlot {
        card_id: card_id.into(),
        qid: qid.into(),
        element: div().into_any_element(),
    }
}

fn st(active: bool, selected: bool) -> ClarifyRowState {
    ClarifyRowState { active, selected }
}

#[test]
fn resting_box_preserves_exact_style_and_slot_switches_to_primary_ink() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut standalone = build_clarify_input_box("Other", &theme);
        let st_style = standalone.style();
        let want_color = st_style.text.color;
        let want_border = st_style.border_color;
        let want_bg = st_style.background.clone();
        let want_pad = st_style.padding.clone();
        let _ = standalone.into_any_element();

        let rest_active = ActiveClarifyCard {
            card_id: "c1".into(),
            qids: vec!["q1".into()],
            next_idx: 0,
            drafts: HashMap::new(),
            active_badges: HashSet::new(),
            slot_qid: None,
            slot_element: None,
            handler: Rc::clone(&handler),
        };
        {
            let _g = ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(rest_active))));
            assert_eq!(peek_other_state(), st(false, false));
            let mut rest = build_clarify_input_box("Other", &theme);
            let rs = rest.style();
            assert_eq!(rs.text.color, want_color);
            assert_eq!(rs.border_color, want_border);
            assert_eq!(rs.background, want_bg);
            assert_eq!(rs.padding, want_pad);
            assert_eq!(rs.mouse_cursor, Some(CursorStyle::IBeam));
            let _ = rest.into_any_element();
        }

        let focused_active = ActiveClarifyCard {
            card_id: "c1".into(),
            qids: vec!["q1".into()],
            next_idx: 0,
            drafts: HashMap::new(),
            active_badges: HashSet::new(),
            slot_qid: Some("q1".into()),
            slot_element: Some(div().into_any_element()),
            handler: Rc::clone(&handler),
        };
        {
            let _g =
                ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(focused_active))));
            assert_eq!(peek_other_state(), st(true, false));
            let mut row = build_clarify_other_row("C".into(), &theme);
            assert_eq!(row.style().mouse_cursor, Some(CursorStyle::IBeam));
            assert_eq!(
                row.style().background,
                Some(action_hover_fill(&theme).into())
            );
            let _ = row.into_any_element();
            let consumed = ACTIVE_CARD.with(|c| {
                c.borrow()
                    .as_ref()
                    .is_some_and(|a| a.slot_element.is_none())
            });
            assert!(consumed);
        }
    }
}

#[test]
fn other_focus_preview_selected_clear_and_multi_select_match_desktop() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let single = sample_card("c1", vec![sample_q("q1", &["A", "B", "C"], false)]);
    let multi = sample_card("m1", vec![sample_q("q1", &["A", "B", "C"], true)]);
    let batch = sample_card(
        "b1",
        vec![
            sample_q("q1", &["A", "B"], false),
            sample_q("q2", &["X", "Y"], false),
        ],
    );
    for theme in [Theme::dark(), Theme::light()] {
        let hover = Some(action_hover_fill(&theme).into());
        let (brand, ink_brand, on_brand) =
            (theme.brand(), theme.text_brand(), theme.text_on_brand());
        let (k_fill, k_border, k_ink) = (
            theme.keycap_fill(),
            theme.border_keycap(),
            theme.text_secondary(),
        );
        // Resting card: A has default preview cursor, D is neutral with no row fill.
        let rest = resolve_card(&single, None, &TranscriptState::default(), None, &handler);
        assert_eq!(rest.encoded_merged, None);
        {
            let _g = ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(rest.active))));
            assert!(!has_focused_slot());
            assert_eq!(clarify_row_state(false, false, 0, 0), st(true, false));
            assert_eq!(peek_other_state(), st(false, false));
            let mut b = build_other_badge("D".into(), peek_other_state(), &theme);
            assert_eq!(b.style().background, Some(k_fill.into()));
            assert_eq!(b.style().border_color, Some(k_border));
            assert_eq!(b.style().text.color, Some(k_ink));
            let _ = b.into_any_element();
            let mut r = build_clarify_other_row("D".into(), &theme);
            assert_eq!(r.style().background, None);
            let _ = r.into_any_element();
        }
        // (a)+(b) Focused empty Other (or whitespace draft): A loses fallback active highlight;
        // D renders outline preview (NOT solid fill) with row hover fill.
        for draft in [None, Some("   \t ")] {
            let mut state = TranscriptState::default();
            if let Some(txt) = draft {
                state
                    .clarify_drafts
                    .insert(("c1".into(), "q1".into()), txt.into());
            }
            let res = resolve_card(&single, None, &state, Some(slot("c1", "q1")), &handler);
            let _g = ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(res.active))));
            assert!(has_focused_slot());
            assert_eq!(clarify_row_state(false, false, 0, 0), st(false, false));
            assert_eq!(peek_other_state(), st(true, false));
            let mut b = build_other_badge("D".into(), peek_other_state(), &theme);
            assert_eq!(b.style().background, Some(k_fill.into()));
            assert_ne!(b.style().background, Some(brand.into()));
            assert_eq!(b.style().border_color, Some(ink_brand));
            assert_eq!(b.style().text.color, Some(ink_brand));
            let _ = b.into_any_element();
            let mut r = build_clarify_other_row("D".into(), &theme);
            assert_eq!(r.style().background, hover);
            let _ = r.into_any_element();
        }
        // (c) Typing switches D to solid selected; A remains neutral.
        let mut typed = TranscriptState::default();
        typed
            .clarify_drafts
            .insert(("c1".into(), "q1".into()), "gRPC".into());
        let res = resolve_card(
            &single,
            Some("gRPC"),
            &typed,
            Some(slot("c1", "q1")),
            &handler,
        );
        {
            let _g = ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(res.active))));
            assert_eq!(clarify_row_state(false, true, 0, 0), st(false, false));
            assert_eq!(peek_other_state(), st(true, true));
            let mut b = build_other_badge("D".into(), peek_other_state(), &theme);
            assert_eq!(b.style().background, Some(brand.into()));
            assert_eq!(b.style().border_color, Some(brand));
            assert_eq!(b.style().text.color, Some(on_brand));
            let _ = b.into_any_element();
        }
        // (d) Blurred with draft stays solid without row hover fill; re-picking A clears D badge.
        let blur = resolve_card(&single, Some("gRPC"), &typed, None, &handler);
        {
            let _g = ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(blur.active))));
            assert_eq!(peek_other_state(), st(false, true));
            let mut r = build_clarify_other_row("D".into(), &theme);
            assert_eq!(r.style().background, None);
            let _ = r.into_any_element();
        }
        let repick = resolve_card(&single, Some("A"), &typed, None, &handler);
        {
            let _g =
                ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(repick.active))));
            assert_eq!(peek_other_state(), st(false, false));
        }
        // (e) Multi-select: A stays solid (not active-hovered), empty D is preview outline only,
        // and typed D becomes solid alongside A.
        let m_empty = resolve_card(
            &multi,
            Some("A"),
            &TranscriptState::default(),
            Some(slot("m1", "q1")),
            &handler,
        );
        {
            let _g =
                ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(m_empty.active))));
            assert_eq!(clarify_row_state(true, true, 0, 0), st(false, true));
            assert_eq!(peek_other_state(), st(true, false));
        }
        let mut m_state = TranscriptState::default();
        m_state
            .clarify_drafts
            .insert(("m1".into(), "q1".into()), "extra".into());
        let m_typed = resolve_card(
            &multi,
            Some("A"),
            &m_state,
            Some(slot("m1", "q1")),
            &handler,
        );
        assert!(m_typed.encoded_merged.is_some());
        {
            let _g =
                ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(m_typed.active))));
            assert_eq!(clarify_row_state(true, true, 0, 0), st(false, true));
            assert_eq!(peek_other_state(), st(true, true));
        }
    }
    // Batch: focusing q2 Other suppresses q1's row-0 fallback and only previews q2's Other.
    let b_res = resolve_card(
        &batch,
        None,
        &TranscriptState::default(),
        Some(slot("b1", "q2")),
        &handler,
    );
    let _g = ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(b_res.active))));
    assert_eq!(clarify_row_state(false, false, 0, 0), st(false, false));
    assert_eq!(peek_other_state(), st(false, false));
    let _ = build_clarify_input_box("Other", &Theme::dark()).into_any_element();
    assert_eq!(peek_other_state(), st(true, false));
}

#[test]
fn thread_local_slot_is_cleared_after_render_and_on_mismatch() {
    let mut state = TranscriptState::default();
    state.messages.push(TranscriptMessage {
        id: "m1".into(),
        role: MessageRole::Assistant,
        clarify: Some(sample_card("c1", vec![sample_q("q1", &["A", "B"], false)])),
        ..Default::default()
    });
    let theme = Theme::dark();
    let scroll = ScrollHandle::new();
    let _ = render_with_slot_and_scroll(
        &state,
        Some(&scroll),
        Some(slot("c1", "q1")),
        &theme,
        |_, _, _| {},
    )
    .into_any_element();
    assert!(PENDING_SLOT.with(|c| c.borrow().is_none()));
    assert!(ACTIVE_CARD.with(|c| c.borrow().is_none()));

    let _ = render_transcript_with_clarify_input(
        &state,
        None,
        None,
        Some(slot("other-card", "q1")),
        &theme,
        |_, _, _| {},
    )
    .into_any_element();
    assert!(PENDING_SLOT.with(|c| c.borrow().is_none()));
}

#[test]
fn submit_answer_merges_single_multi_and_batch_drafts_and_clears_on_answer() {
    let single = sample_card("c1", vec![sample_q("q1", &["A", "B"], false)]);
    let mut state = TranscriptState::default();
    sync_single_other_selection(&mut state, "c1", "q1", "  custom  ", false);
    assert_eq!(
        clarify_submit_answer(
            &single,
            state.clarify_selections.get("c1").map(String::as_str),
            &state.clarify_drafts,
        ),
        Some("custom".into())
    );
    sync_single_other_selection(&mut state, "c1", "q1", "   ", false);
    assert!(!state.clarify_selections.contains_key("c1"));

    let multi = sample_card("c2", vec![sample_q("q1", &["A", "B"], true)]);
    let mut drafts = HashMap::new();
    drafts.insert(("c2".into(), "q1".into()), "  extra  ".into());
    assert_eq!(
        clarify_submit_answer(&multi, Some("A"), &drafts),
        Some("[\"A\",\"extra\"]".into())
    );

    let batch = sample_card(
        "c3",
        vec![
            sample_q("q1", &["A", "B"], false),
            sample_q("q2", &[], false),
        ],
    );
    sync_single_other_selection(&mut state, "c3", "q1", "first", true);
    let sel = state.clarify_selections.get("c3").map(String::as_str);
    assert_eq!(
        next_unanswered_single_qid(&batch, sel, &state.clarify_drafts, "q1"),
        Some("q2")
    );
    sync_single_other_selection(&mut state, "c3", "q2", "second", true);
    let sel = state.clarify_selections.get("c3").map(String::as_str);
    assert_eq!(
        next_unanswered_single_qid(&batch, sel, &state.clarify_drafts, "q2"),
        None
    );
    assert_eq!(
        clarify_submit_answer(&batch, sel, &state.clarify_drafts),
        Some("{\"q1\":\"first\",\"q2\":\"second\"}".into())
    );

    state
        .clarify_drafts
        .insert(("c1".into(), "q1".into()), "d1".into());
    state
        .clarify_drafts
        .insert(("c2".into(), "q1".into()), "d2".into());
    assert!(state.apply_action(&TranscriptAction::AnswerClarify("c1".into(), "ok".into())));
    assert!(
        !state
            .clarify_drafts
            .contains_key(&("c1".into(), "q1".into()))
    );
    assert!(
        state
            .clarify_drafts
            .contains_key(&("c2".into(), "q1".into()))
    );
}

#[test]
fn blurred_draft_clamps_to_max_height_and_whitespace_shows_placeholder() {
    use gpui::{Display, Overflow};
    let theme = Theme::dark();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let mut scroller = draft_scroll_box("c1", "q1", "line\n".repeat(40));
    let ss = scroller.style();
    assert_eq!(
        ss.max_size.height,
        Some(px(CLARIFY_INPUT_MAX_HEIGHT_PX).into())
    );
    assert_eq!(ss.overflow.y, Some(Overflow::Scroll));
    assert_ne!(ss.display, Some(Display::Flex));
    let _ = scroller.into_any_element();

    let ws_card = ActiveClarifyCard {
        card_id: "c1".into(),
        qids: vec!["q1".into(), "q2".into()],
        next_idx: 0,
        drafts: HashMap::from([
            ("q1".into(), "   \n\t ".into()),
            ("q2".into(), "real draft".into()),
        ]),
        active_badges: HashSet::new(),
        slot_qid: None,
        slot_element: None,
        handler: Rc::clone(&handler),
    };
    let _g = ACTIVE_CARD.with(|c| CardGuard(c.borrow_mut().replace_opt(Some(ws_card))));
    let mut ws_box = build_clarify_input_box("Other", &theme);
    assert_eq!(ws_box.style().text.color, Some(theme.text_tertiary()));
    let _ = ws_box.into_any_element();
    let mut filled = build_clarify_input_box("Other", &theme);
    assert_eq!(filled.style().text.color, Some(theme.text_primary()));
    let _ = filled.into_any_element();
    drop(_g);

    ACTIVE_CARD.with(|c| {
        let _borrow = c.borrow();
        drop(CardGuard(None));
    });
    PENDING_SLOT.with(|c| {
        let _borrow = c.borrow();
        drop(SlotGuard(None));
    });
}

#[test]
fn clarify_confirm_disabled_preserves_css_composited_contrast() {
    use crate::widgets::{build_clarify_confirm_button, clarify_confirm_colors};
    use gpui::{Fill, Hsla, Rgba};
    use wings_ui::custom_skin::contrast_ratio;

    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let to_rgb = |c: Hsla| {
        let r = Rgba::from(c);
        [r.r, r.g, r.b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
    };
    for (theme, min_ratio) in [
        (Theme::dark(), 1.94),
        (Theme::light(), 1.94),
        (Theme::noir_dark(), 1.94),
        (Theme::noir_light(), 1.94),
        (Theme::mono_dark(), 1.94),
        // Mono light's `6ecdb1f` CSS `opacity: 0.4` disabled primary yields ~1.77:1.
        (Theme::mono_light(), 1.75),
    ] {
        let [bg, _, _, fg] = clarify_confirm_colors(&theme);
        let (stage, op) = (theme.stage(), theme.opacity_disabled());
        let mut btn = build_clarify_confirm_button("clr_1", None, &theme, &handler);
        let style = btn.style();
        let fill = style
            .background
            .as_ref()
            .and_then(Fill::color)
            .and_then(|b| b.as_solid())
            .unwrap();
        let ink = style.text.color.unwrap();
        let op_el = style.opacity.unwrap_or(1.0);
        assert_eq!(op_el, 1.0, "{theme:?}");
        assert_eq!(fill, stage.blend(bg.opacity(op)), "{theme:?}");
        assert_eq!(ink, stage.blend(fg.opacity(op)), "{theme:?}");
        assert_ne!(fill, bg, "disabled fill stays muted for {theme:?}");
        let composited_bg = stage.blend(fill.opacity(op_el));
        let composited_fg = composited_bg.blend(ink.opacity(op_el));
        let ratio = contrast_ratio(to_rgb(composited_fg), to_rgb(composited_bg));
        assert!(
            ratio >= min_ratio,
            "{theme:?} disabled contrast {ratio:.3} < {min_ratio}"
        );
        let _ = btn.into_any_element();
    }
}
