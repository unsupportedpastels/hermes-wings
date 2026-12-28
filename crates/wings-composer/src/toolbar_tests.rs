use gpui::{Bounds, CursorStyle, Length, point, px, size};

use super::*;
use crate::menus::MenuAnchor;
use crate::model::EffortLevel;

#[test]
fn toolbar_shrinks_model_slot_supports_persistent_and_styles_send_stop() {
    for theme in [Theme::dark(), Theme::light()] {
        let state = ComposerState {
            model_display: "  Very Long Synthetic Reasoning Model Name  ".into(),
            effort_label: "persistent".into(),
            effort_levels: vec![EffortLevel::Medium, EffortLevel::Persistent],
            selected_effort: Some(EffortLevel::Persistent),
            open_menu: ComposerMenu::Model,
            ..ComposerState::default()
        };
        assert_eq!(EffortLevel::Persistent.short_label(), "Persistent");
        assert_eq!(effort_pill_label("Persistent"), "Persistent");
        assert_eq!(effort_pill_label("  persistent  "), "Persistent");

        let bounds = TriggerBounds::new();
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        for tier in [ComposerWidthTier::Wide, ComposerWidthTier::Narrow] {
            let mut tools = render_tools(
                &state,
                ComposerAnchors::default(),
                Some(&bounds),
                tier,
                &theme,
                &handler,
            );
            assert_eq!(tools.style().flex_shrink, Some(1.0));
            assert_eq!(
                tools.style().min_size.width,
                Some(Length::Definite(px(0.0).into()))
            );
            let _ = tools.into_any_element();
        }

        assert_eq!(super::toolbar_primary::TALK_ICON_SIZE_PX, 14.0);
        assert_eq!(strings::COMPOSER_TALK_TO_HERMES, "Talk to Hermes");
        let send_h: ActionHandler = Rc::new(|_, _, _| {});
        for blank in ["", "   \n\t"] {
            let empty = ComposerState {
                text: blank.into(),
                ..ComposerState::default()
            };
            let mut talk = render_send_button(&empty, &theme, &send_h);
            assert_eq!(
                talk.style().background,
                Some(theme.composer_cta_fill().into())
            );
            assert_eq!(talk.style().opacity, None);
            assert_eq!(talk.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(Rc::strong_count(&send_h), 2);
            drop(talk);
        }

        let transcribing = ComposerState {
            transcribing: true,
            ..ComposerState::default()
        };
        let mut busy_talk = render_send_button(&transcribing, &theme, &send_h);
        assert_eq!(
            busy_talk.style().background,
            Some(theme.composer_cta_fill().into())
        );
        assert_eq!(busy_talk.style().opacity, Some(theme.opacity_disabled()));
        assert_eq!(
            busy_talk.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        assert_eq!(Rc::strong_count(&send_h), 2);
        drop(busy_talk);

        for show_caret in [false, true] {
            let mut pill = build_model_pill(&state, show_caret, Some(&bounds), &theme, &send_h);
            assert_eq!(pill.style().padding.left, Some(px(10.0).into()));
            assert_eq!(pill.style().padding.right, Some(px(6.0).into()));
            drop(pill);
        }

        let ready = ComposerState {
            text: "hello".into(),
            ..ComposerState::default()
        };
        let mut with_att = ComposerState::default();
        with_att.attachments.push(crate::model::AttachmentChip {
            id: "a1".into(),
            label: "note.txt".into(),
            is_image: false,
            size_bytes: 12,
            mime: "text/plain".into(),
        });
        for payload in [&ready, &with_att] {
            let mut enabled = render_send_button(payload, &theme, &send_h);
            assert_eq!(enabled.style().background, Some(theme.brand().into()));
            assert_eq!(enabled.style().opacity, None);
            assert_eq!(
                enabled.style().mouse_cursor,
                Some(CursorStyle::PointingHand)
            );
            assert_eq!(Rc::strong_count(&send_h), 2);
            drop(enabled);
        }

        let busy = ComposerState {
            busy: true,
            text: String::new(),
            ..ComposerState::default()
        };
        let mut stop = render_send_button(&busy, &theme, &send_h);
        assert_eq!(
            stop.style().background,
            Some(theme.composer_cta_fill().into())
        );
        assert_eq!(stop.style().opacity, None);
        assert_eq!(stop.style().mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(Rc::strong_count(&send_h), 2);
        drop(stop);

        let busy_payload = ComposerState {
            busy: true,
            text: "hello".into(),
            ..ComposerState::default()
        };
        // Desktop `portal-actions.tsx:129`: Stop stays primary even with a draft payload.
        let mut busy_stop = render_send_button(&busy_payload, &theme, &send_h);
        assert_eq!(
            busy_stop.style().background,
            Some(theme.composer_cta_fill().into())
        );
        assert_eq!(busy_stop.style().opacity, None);
        assert_eq!(
            busy_stop.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        assert_eq!(Rc::strong_count(&send_h), 2);
        drop(busy_stop);

        let guard = ModelFocusGuard {
            sink: bounds.clone(),
        };
        assert_eq!(
            Element::id(&guard),
            Some(ElementId::from("composer-model-focus-guard"))
        );

        let mut mic = idle_mic_icon(&theme);
        let (p14, p10) = (Some(px(14.0).into()), Some(px(10.0).into()));
        assert_eq!(
            (mic.style().size.width, mic.style().size.height),
            (p14, p14)
        );
        assert_eq!(mic.style().text.color, Some(theme.text_tertiary()));
        let _ = mic.into_any_element();
        let ink_90 = theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90);
        for (open, ink) in [
            (false, ink_90),
            (true, ink_90),
            (false, theme.text_tertiary()),
        ] {
            let mut caret = model_pill_caret(open, ink);
            assert_eq!(
                (caret.style().size.width, caret.style().size.height),
                (p10, p10)
            );
            assert_eq!(caret.style().text.color, Some(ink.opacity(0.5)));
            let _ = caret.into_any_element();
        }
    }
}

#[test]
fn folded_effort_menu_mounts_and_scroll_and_focus_guards_work() {
    let mut state = ComposerState {
        model_display: "Mock Pro".into(),
        effort_label: "Medium".into(),
        effort_levels: vec![EffortLevel::Low, EffortLevel::Medium, EffortLevel::High],
        selected_effort: Some(EffortLevel::Medium),
        ..ComposerState::default()
    };
    let anchors = ComposerAnchors {
        more: MenuAnchor::Bounds(Bounds::new(
            point(px(300.0), px(400.0)),
            size(px(36.0), px(36.0)),
        )),
        ..ComposerAnchors::default()
    };
    for tier in [
        ComposerWidthTier::Narrow,
        ComposerWidthTier::Stacked,
        ComposerWidthTier::Tight,
    ] {
        let closed_h: ActionHandler = Rc::new(|_, _, _| {});
        state.open_menu = ComposerMenu::None;
        let _closed =
            render_tools(&state, anchors, None, tier, &Theme::dark(), &closed_h).into_any_element();
        let base = Rc::strong_count(&closed_h);
        let open_h: ActionHandler = Rc::new(|_, _, _| {});
        state.open_menu = ComposerMenu::Effort;
        let _open =
            render_tools(&state, anchors, None, tier, &Theme::dark(), &open_h).into_any_element();
        assert_eq!(Rc::strong_count(&open_h) - base, 4, "tier={tier:?}");
    }
    assert_eq!(crate::view::scroll_span_delta(10.0, 110.0, 20.0, 50.0), 0.0);
    assert_eq!(
        crate::view::scroll_span_delta(10.0, 110.0, -5.0, 25.0),
        15.0
    );
    assert_eq!(
        crate::view::scroll_span_delta(10.0, 110.0, 90.0, 130.0),
        -20.0
    );
    assert_eq!(
        crate::view::scroll_span_delta(10.0, 110.0, 20.0, 200.0),
        -10.0
    );
    assert_eq!(
        crate::view::scroll_span_delta(f32::NAN, 110.0, 0.0, 10.0),
        0.0
    );
    let tb = TriggerBounds::new();
    assert!(!tb.is_model_open());
    tb.set_model_open(true);
    assert!(tb.is_model_open() && tb.should_scroll_model_to(Some(2)));
    assert!(!tb.should_scroll_model_to(Some(2)) && tb.should_scroll_model_to(Some(5)));
    tb.set_model_open(false);
    assert!(!tb.is_model_open() && tb.should_scroll_model_to(Some(5)));
}

#[test]
fn transcribing_mic_cancels_and_talk_starts_a_conversation() {
    use crate::model::record_click_actions;

    for theme in [Theme::dark(), Theme::light()] {
        for stale_active in [false, true] {
            let mut state = ComposerState {
                voice_active: stale_active,
                transcribing: true,
                ..ComposerState::default()
            };
            let handler: ActionHandler = Rc::new(|_, _, _| {});

            let (mut voice_btn, voice_actions) =
                record_click_actions(|| render_voice_button(&state, &theme, &handler));
            assert_eq!(voice_actions, vec![ComposerAction::ToggleVoice]);
            assert_eq!(Rc::strong_count(&handler), 2);
            assert_eq!(
                voice_btn.style().mouse_cursor,
                Some(CursorStyle::PointingHand)
            );
            assert_eq!(voice_btn.style().opacity, Some(theme.opacity_disabled()));
            drop(voice_btn);
            assert_eq!(Rc::strong_count(&handler), 1);

            let (mut talk_btn, talk_actions) =
                record_click_actions(|| render_send_button(&state, &theme, &handler));
            let talk = ComposerAction::Voice(crate::voice_ui::VoiceAction::ToggleTalk);
            assert_eq!(talk_actions, vec![talk]);
            assert_eq!(Rc::strong_count(&handler), 2);
            assert_eq!(
                talk_btn.style().mouse_cursor,
                Some(CursorStyle::PointingHand)
            );
            assert_eq!(talk_btn.style().opacity, Some(theme.opacity_disabled()));
            drop(talk_btn);
            assert_eq!(Rc::strong_count(&handler), 1);

            // Split voice-options chevron stays passive while transcribing.
            let (mut chevron, chevron_actions) =
                record_click_actions(|| render_voice_toggle(&state, &theme, &handler));
            assert!(chevron_actions.is_empty());
            assert_eq!(Rc::strong_count(&handler), 1);
            assert_eq!(chevron.style().mouse_cursor, Some(CursorStyle::Arrow));
            assert_eq!(chevron.style().opacity, Some(theme.opacity_disabled()));
            drop(chevron);

            // Standalone model transition cancels without toggling into active recording.
            assert!(state.apply_action(ComposerAction::ToggleVoice));
            assert!(!state.transcribing);
            assert!(!state.voice_active);
            assert!(state.apply_action(ComposerAction::ToggleVoice));
            assert!(!state.transcribing);
            assert!(state.voice_active);
        }
    }
}

#[test]
fn effort_pill_label_snaps_to_nearest_device_pixel_without_clipping() {
    use gpui::{AbsoluteLength, Overflow, WhiteSpace};

    for theme in [Theme::dark(), Theme::light()] {
        for open in [false, true] {
            let ink = theme.text_primary().opacity(if open { 1.0 } else { 0.72 });
            let mut label = build_effort_label("Med".into(), ink);
            let s = label.style();
            assert_eq!(s.min_size.width, Some(px(0.0).into()));
            assert_eq!(s.text.white_space, Some(WhiteSpace::Nowrap));
            assert_eq!(
                s.text.font_size,
                Some(AbsoluteLength::Pixels(px(font_size::PORTAL_TYPE_BODY_SIZE)))
            );
            assert_eq!(
                s.text.line_height,
                Some(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE).into())
            );
            assert_eq!(s.text.font_weight, Some(Theme::weight_medium()));
            assert_eq!(s.text.color, Some(ink));
            // Keep overflow unclipped so <= 0.5 dp subpixel overhangs paint into the 6px gap.
            assert_ne!(s.overflow.x, Some(Overflow::Hidden));
            let _ = label.into_any_element();
        }
        let mut pill = style_pill_base("composer-effort-trigger", false, false, &theme);
        assert_eq!(pill.style().padding.left, Some(px(10.0).into()));
        assert_eq!(pill.style().padding.right, Some(px(6.0).into()));
        assert_eq!(pill.style().gap.width, Some(px(6.0).into()));
        assert_eq!(pill.style().size.height, Some(px(PILL_HEIGHT_PX).into()));
        drop(pill);
    }

    let chrome_px = 10.0 + 6.0 + EFFORT_CARET_SIZE_PX + 6.0;
    assert_eq!(chrome_px, 32.0);

    // Measured MonaSans-SemiBold 14px (weight 600) advances across effort labels.
    let cases = [
        ("Med", 29.4420_f32, 29.0, 29.5),
        ("High", 31.8780, 32.0, 32.0),
        ("Low", 26.8242, 27.0, 27.0),
        ("Max", 29.8480, 30.0, 30.0),
        ("Min", 25.0320, 25.0, 25.0),
        ("Off", 20.5100, 21.0, 20.5),
        ("XHigh", 42.3080, 42.0, 42.5),
        ("Ultra", 33.5298, 34.0, 33.5),
        ("Persistent", 68.0119, 68.0, 68.0),
        ("Medium", 55.3280, 55.0, 55.5),
    ];
    for (name, raw, want_1x, want_2x) in cases {
        assert_eq!(effort_label_snapped_width(raw, 1.0), want_1x, "{name} @1x");
        assert_eq!(effort_label_snapped_width(raw, 2.0), want_2x, "{name} @2x");
        // Never spuriously truncates at its own rounded slot width.
        assert!(
            !effort_label_needs_truncate(want_1x, raw, 1.0),
            "{name} @1x"
        );
        assert!(
            !effort_label_needs_truncate(want_2x, raw, 2.0),
            "{name} @2x"
        );
        assert!(
            effort_label_needs_truncate(want_1x - 1.0, raw, 1.0),
            "{name}"
        );
    }
    // `Med` pill drops from 62px (ceiled) to 61px, shifting model pill +1px right into Desktop slot.
    let med_pill_1x = chrome_px + effort_label_snapped_width(29.4420, 1.0);
    assert_eq!(med_pill_1x, 61.0);
    assert_eq!(1320.0 - med_pill_1x - 2.0, 1257.0);
    assert_eq!(chrome_px + effort_label_snapped_width(29.4420, 2.0), 61.5);
    assert!((effort_label_snapped_width(29.4420, 1.5) - 44.0 / 1.5).abs() < 1e-6);

    // Half-toward-zero ties match GPUI `AbsoluteLength::to_taffy`.
    assert_eq!(effort_label_snapped_width(20.5, 1.0), 20.0);
    assert_eq!(effort_label_snapped_width(20.5001, 1.0), 21.0);
    assert_eq!(effort_label_snapped_width(29.0, 1.0), 29.0);
    assert_eq!(effort_label_snapped_width(0.0, 1.0), 0.0);

    // Non-finite and degenerate inputs fail closed without panicking.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -3.0] {
        assert_eq!(effort_label_snapped_width(bad, 1.0), 0.0);
        assert_eq!(effort_label_snapped_width(29.4420, bad), 29.4420);
        assert!(!effort_label_needs_truncate(10.0, bad, 1.0));
        assert!(!effort_label_needs_truncate(10.0, 0.0, 1.0));
    }
    assert_eq!(effort_label_snapped_width(f32::MAX, 2.0), f32::MAX);
    assert!(!effort_label_needs_truncate(f32::NAN, 29.4420, 1.0));
    assert!(effort_label_needs_truncate(0.0, 29.4420, 1.0));

    let mask = Bounds::new(point(px(0.0), px(0.0)), size(px(1440.0), px(900.0)));
    let ok = Bounds::new(point(px(1269.0), px(809.0)), size(px(29.0), px(20.0)));
    let zero = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(20.0)));
    let off = Bounds::new(point(px(1500.0), px(0.0)), size(px(29.0), px(20.0)));
    let nan_b = Bounds::new(point(px(f32::NAN), px(0.0)), size(px(29.0), px(20.0)));
    let ovf_b = Bounds::new(point(px(f32::MAX), px(0.0)), size(px(10.0), px(20.0)));
    assert!(effort_bounds_visible(ok, mask));
    assert!(!effort_bounds_visible(zero, mask));
    assert!(!effort_bounds_visible(off, mask));
    assert!(!effort_bounds_visible(nan_b, mask));
    assert!(!effort_bounds_visible(ovf_b, mask));

    let el = EffortPillLabel("Med".into());
    assert_eq!(Element::id(&el), None);
    let _ = el.into_any_element();
}

#[test]
fn offline_send_disabled_holds_send_and_toolbar_controls_until_recovery() {
    use crate::model::{AttachmentChip, record_click_actions};

    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let bounds = TriggerBounds::new();
    for theme in [Theme::dark(), Theme::light()] {
        let mut state = ComposerState {
            text: "unsent draft".into(),
            send_disabled: true,
            model_display: "Synthetic Model".into(),
            effort_label: "medium".into(),
            effort_levels: vec![EffortLevel::Low, EffortLevel::Medium],
            selected_effort: Some(EffortLevel::Medium),
            open_menu: ComposerMenu::Model,
            ..ComposerState::default()
        };
        assert!(!state.can_submit());
        assert!(!state.apply_action(ComposerAction::RetryConnection));

        // Payload + send_disabled stays a dimmed Send button (never falls through to Voice CTA).
        let (mut send_el, send_acts) =
            record_click_actions(|| render_send_button(&state, &theme, &handler));
        assert_eq!(send_el.style().background, Some(theme.brand().into()));
        assert_eq!(send_el.style().opacity, Some(theme.opacity_disabled()));
        assert_eq!(send_el.style().mouse_cursor, Some(CursorStyle::Arrow));
        assert!(send_acts.is_empty());

        // Attachment-only payload also stays a dimmed Send button.
        state.text.clear();
        state.attachments.push(AttachmentChip {
            id: "a1".into(),
            label: "a.txt".into(),
            is_image: false,
            size_bytes: 4,
            mime: "text/plain".into(),
        });
        let (mut att_send, att_acts) =
            record_click_actions(|| render_send_button(&state, &theme, &handler));
        assert_eq!(att_send.style().background, Some(theme.brand().into()));
        assert_eq!(att_send.style().opacity, Some(theme.opacity_disabled()));
        assert!(att_acts.is_empty());

        // Empty + send_disabled renders a dimmed non-interactive Talk CTA.
        state.attachments.clear();
        let (mut talk_el, talk_acts) =
            record_click_actions(|| render_send_button(&state, &theme, &handler));
        assert_eq!(
            talk_el.style().background,
            Some(theme.composer_cta_fill().into())
        );
        assert_eq!(talk_el.style().opacity, Some(theme.opacity_disabled()));
        assert_eq!(talk_el.style().mouse_cursor, Some(CursorStyle::Arrow));
        assert!(talk_acts.is_empty());

        // Voice button, voice toggle, model pill, and effort pill suppress clicks while disabled.
        let (mut voice_el, voice_acts) =
            record_click_actions(|| render_voice_button(&state, &theme, &handler));
        assert_eq!(voice_el.style().opacity, Some(theme.opacity_disabled()));
        assert_eq!(voice_el.style().mouse_cursor, Some(CursorStyle::Arrow));
        assert!(voice_acts.is_empty());

        let (mut toggle_el, toggle_acts) =
            record_click_actions(|| render_voice_toggle(&state, &theme, &handler));
        assert_eq!(toggle_el.style().opacity, Some(theme.opacity_disabled()));
        assert!(toggle_acts.is_empty());

        let (mut pill_el, pill_acts) = record_click_actions(|| {
            build_model_pill(&state, true, Some(&bounds), &theme, &handler)
        });
        assert_eq!(pill_el.style().opacity, Some(theme.opacity_disabled()));
        assert_eq!(pill_el.style().mouse_cursor, Some(CursorStyle::Arrow));
        assert!(pill_acts.is_empty());
        assert_eq!(Rc::strong_count(&handler), 1);

        let (_, tools_acts) = record_click_actions(|| {
            render_tools(
                &state,
                ComposerAnchors::default(),
                Some(&bounds),
                ComposerWidthTier::Wide,
                &theme,
                &handler,
            )
        });
        assert!(tools_acts.is_empty());

        // Online recovery restores submission and toolbar actions.
        state.send_disabled = false;
        state.text = "unsent draft".into();
        assert!(state.can_submit());
        let (_, recovered_acts) =
            record_click_actions(|| render_send_button(&state, &theme, &handler));
        assert_eq!(recovered_acts, vec![ComposerAction::Submit]);
    }
}
