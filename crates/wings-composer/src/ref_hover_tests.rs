use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{EntityInputHandler, Focusable, Keystroke, Modifiers, MouseMoveEvent, point, px};
use wings_protocol::core::slash_catalog::builtin_known_slash;
use wings_ui::Theme;
use wings_ui::tooltip::TIP_DELAY_DEFAULT;

use crate::input::{ComposerInput, ComposerInputEvent};
use crate::ref_display::{chip_title, parse_session_ref};

fn seed_catalog() {
    crate::ref_catalog::reset_for_tests();
    crate::ref_catalog::sync_profile("default", 1, &builtin_known_slash());
}

fn redraw(vcx: &mut gpui::VisualTestContext) {
    vcx.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    vcx.run_until_parked();
}

fn chip_center(
    vcx: &gpui::VisualTestContext,
    inp: &gpui::Entity<ComposerInput>,
    needle: &str,
) -> gpui::Point<gpui::Pixels> {
    vcx.read(|app| {
        let i = inp.read(app);
        let start = i.text().find(needle).expect("needle in text");
        let rects = i.link_rects(&(start..start + needle.len()));
        let r = rects.first().expect("chip rect");
        point(r.left() + r.size.width * 0.5, r.top() + r.size.height * 0.5)
    })
}

fn move_mouse(vcx: &mut gpui::VisualTestContext, pos: gpui::Point<gpui::Pixels>) {
    vcx.simulate_event(MouseMoveEvent {
        position: pos,
        pressed_button: None,
        modifiers: Modifiers::none(),
    });
    vcx.run_until_parked();
}

#[test]
fn chip_title_and_parse_session_ref_match_desktop() {
    // Desktop `rich-editor.ts:144-154`: `chip.title = unwrapReferenceValue(rawValue)`.
    assert_eq!(
        chip_title("@file:src/nested/main.rs"),
        Some("src/nested/main.rs")
    );
    assert_eq!(
        chip_title("@file:`path with space.rs`"),
        Some("path with space.rs")
    );
    assert_eq!(chip_title("@folder:'docs/api'"), Some("docs/api"));
    assert_eq!(
        chip_title("@url:\"https://example.com/a?b=1#c\""),
        Some("https://example.com/a?b=1#c")
    );
    assert_eq!(chip_title("@session:alpha/sess-42"), Some("alpha/sess-42"));
    assert_eq!(chip_title("@url:日本語"), Some("日本語"));
    assert_eq!(chip_title("@url:``"), None);
    assert_eq!(chip_title("@file:"), None);
    // Desktop `slashChipElement` (`rich-editor.ts:162-171`) sets no `title`.
    assert_eq!(chip_title("/help"), None);
    assert_eq!(chip_title("/deploy"), None);

    // Desktop `session-refs.ts:48-61`: `parseSessionRefValue`.
    assert_eq!(parse_session_ref("default/abc"), (Some("default"), "abc"));
    assert_eq!(parse_session_ref("abc"), (None, "abc"));
    assert_eq!(
        parse_session_ref("  alpha / id-1  "),
        (Some("alpha"), "id-1")
    );
    assert_eq!(parse_session_ref("alpha/"), (None, "alpha/"));
    assert_eq!(parse_session_ref("/id-1"), (None, "id-1"));
    assert_eq!(parse_session_ref("日本語/🚀"), (Some("日本語"), "🚀"));
    assert_eq!(parse_session_ref("   "), (None, ""));
}

#[gpui::test]
fn hover_tooltip_shows_after_delay_hides_on_typing_and_skips_masked(cx: &mut gpui::TestAppContext) {
    seed_catalog();
    let theme = Theme::dark();
    let (inp, vcx) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", false, cx);
        i.set_text("See @file:src/nested/main.rs /help now", cx);
        i
    });
    vcx.update(|w, app| {
        w.activate_window();
        let fh = inp.read(app).focus_handle(app);
        w.focus(&fh, app);
    });
    redraw(vcx);

    // Inspect current AccessKit tree when active for Item 3 verification.
    if let Some(json) = vcx.update(|w, _| w.debug_a11y_tree_json()) {
        assert!(json.contains("MultilineTextInput"), "a11y={json}");
    }

    let file_pt = chip_center(vcx, &inp, "@file:src/nested/main.rs");
    // Ensure cold tooltip state.
    vcx.background_executor
        .advance_clock(Duration::from_millis(350));
    vcx.run_until_parked();

    move_mouse(vcx, file_pt);
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        None,
        "tooltip must wait for TIP_DELAY_DEFAULT before appearing"
    );

    vcx.background_executor
        .advance_clock(TIP_DELAY_DEFAULT - Duration::from_millis(1));
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        None,
        "tooltip must not appear 1ms before TIP_DELAY_DEFAULT"
    );

    vcx.background_executor
        .advance_clock(Duration::from_millis(1));
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        Some("src/nested/main.rs".to_owned())
    );
    assert!(
        vcx.update(|_, app| inp.update(app, |i, cx| i.render_ref_tooltip(&theme, cx).is_some()))
    );

    // Slash commands get no tooltip (matching Desktop slashChipElement).
    let slash_pt = chip_center(vcx, &inp, "/help");
    move_mouse(vcx, slash_pt);
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        None
    );

    // Re-hover @file: and start typing before the delay expires: timer must be canceled.
    move_mouse(vcx, file_pt);
    vcx.background_executor
        .advance_clock(Duration::from_millis(100));
    vcx.run_until_parked();
    vcx.update(|w, app| {
        inp.update(app, |i, cx| i.replace_text_in_range(None, "!", w, cx));
    });
    vcx.background_executor
        .advance_clock(Duration::from_millis(300));
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        None,
        "typing must cancel pending tooltip timer"
    );

    // Show tooltip again, then press a key: must dismiss immediately.
    redraw(vcx);
    let file_pt = chip_center(vcx, &inp, "@file:src/nested/main.rs");
    move_mouse(vcx, file_pt);
    vcx.background_executor.advance_clock(TIP_DELAY_DEFAULT);
    vcx.run_until_parked();
    assert!(vcx.read(|app| inp.read(app).active_ref_tip_text().is_some()));
    let ks = Keystroke::parse("left").unwrap();
    let _ = vcx.update(|w, app| w.dispatch_keystroke(ks, app));
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        None,
        "keystroke must dismiss visible tooltip immediately"
    );

    // Hover then enable masked mode: tooltip must vanish and never reappear while masked.
    move_mouse(vcx, file_pt);
    vcx.background_executor.advance_clock(TIP_DELAY_DEFAULT);
    vcx.run_until_parked();
    assert!(vcx.read(|app| inp.read(app).active_ref_tip_text().is_some()));
    vcx.update(|_, app| {
        inp.update(app, |i, _| i.set_masked(true));
    });
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        None
    );
    redraw(vcx);
    move_mouse(vcx, file_pt);
    vcx.background_executor
        .advance_clock(Duration::from_millis(350));
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        None,
        "masked field must never show hover tooltip"
    );

    // Single-line field must also never show hover tooltip.
    let (sl, vcx_s) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", true, cx);
        i.set_text("@file:src/a.rs", cx);
        i
    });
    redraw(vcx_s);
    move_mouse(vcx_s, point(px(12.0), px(10.0)));
    vcx_s
        .background_executor
        .advance_clock(Duration::from_millis(350));
    vcx_s.run_until_parked();
    assert_eq!(
        vcx_s.read(|app| sl.read(app).active_ref_tip_text().map(str::to_owned)),
        None
    );

    crate::ref_catalog::reset_for_tests();
}

#[gpui::test]
fn hover_tooltip_flips_away_from_caret_row(cx: &mut gpui::TestAppContext) {
    seed_catalog();
    let (inp, vcx) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", false, cx);
        i.set_text("line zero\n@file:src/main.rs\nline two", cx);
        // Place caret on line 0 right above the chip on line 1.
        i.set_cursor_offset(4, cx);
        i
    });
    vcx.update(|w, app| {
        w.activate_window();
        let fh = inp.read(app).focus_handle(app);
        w.focus(&fh, app);
    });
    redraw(vcx);
    vcx.background_executor
        .advance_clock(Duration::from_millis(350));
    vcx.run_until_parked();

    let file_pt = chip_center(vcx, &inp, "@file:src/main.rs");
    move_mouse(vcx, file_pt);
    vcx.background_executor.advance_clock(TIP_DELAY_DEFAULT);
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_below()),
        Some(true),
        "tooltip should flip below line 1 so it does not cover the caret on line 0"
    );

    // Move caret to line 2 below the chip: tooltip goes back above.
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(32, cx)));
    redraw(vcx);
    move_mouse(vcx, file_pt);
    vcx.background_executor.advance_clock(TIP_DELAY_DEFAULT);
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_below()),
        Some(false),
        "tooltip should sit above line 1 when caret is on line 2"
    );

    crate::ref_catalog::reset_for_tests();
}

#[gpui::test]
fn session_pill_shows_emits_open_session_and_keeps_tooltip_below(cx: &mut gpui::TestAppContext) {
    seed_catalog();
    crate::session_titles::remember("@session:alpha/sess-42", "Release");
    let theme = Theme::dark();
    let events: Rc<RefCell<Vec<ComposerInputEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let (inp, vcx) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", false, cx);
        // Leading blank lines leave room above the row so the snapped Open pill sits above the chip.
        i.set_text("\n\n\nSee @session:alpha/sess-42 and @file:a.rs", cx);
        i.set_cursor_offset(5, cx);
        i
    });
    let ev_sink = Rc::clone(&events);
    let _sub = vcx.update(|w, app| {
        w.activate_window();
        let fh = inp.read(app).focus_handle(app);
        w.focus(&fh, app);
        app.subscribe(&inp, move |_, ev: &ComposerInputEvent, _| {
            if !matches!(ev, ComposerInputEvent::FocusChanged(_)) {
                ev_sink.borrow_mut().push(ev.clone());
            }
        })
    });
    redraw(vcx);

    // Non-actionable @file: gets no Open pill.
    let file_pt = chip_center(vcx, &inp, "@file:a.rs");
    move_mouse(vcx, file_pt);
    assert!(vcx.update(|_, app| inp.update(app, |i, cx| i.render_link_pill(&theme, cx).is_none())));

    // Hovering @session: opens the Open pill above and places tooltip below after delay.
    let sess_pt = chip_center(vcx, &inp, "@session:alpha/sess-42");
    vcx.background_executor
        .advance_clock(Duration::from_millis(350));
    vcx.run_until_parked();
    move_mouse(vcx, sess_pt);
    assert!(vcx.update(|_, app| inp.update(app, |i, cx| i.render_link_pill(&theme, cx).is_some())));
    assert_eq!(
        vcx.read(|app| inp.read(app).active_pill_session().map(str::to_owned)),
        Some("alpha/sess-42".to_owned())
    );
    vcx.background_executor.advance_clock(TIP_DELAY_DEFAULT);
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        Some("alpha/sess-42".to_owned())
    );
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_below()),
        Some(true),
        "tooltip must sit below chip when Open pill occupies above"
    );

    // Leaving chip keeps pill during 500ms grace window, drops tooltip immediately, hides pill at 500ms.
    move_mouse(vcx, point(px(1.0), px(1.0)));
    assert_eq!(
        vcx.read(|app| inp.read(app).active_ref_tip_text().map(str::to_owned)),
        None
    );
    vcx.background_executor
        .advance_clock(Duration::from_millis(400));
    vcx.run_until_parked();
    assert!(vcx.read(|app| inp.read(app).active_pill_session().is_some()));
    vcx.background_executor
        .advance_clock(Duration::from_millis(100));
    vcx.run_until_parked();
    assert!(vcx.read(|app| inp.read(app).active_pill_session().is_none()));

    // Hover again and trigger the pill: emits OpenSession without moving caret.
    move_mouse(vcx, sess_pt);
    redraw(vcx);
    let caret_before = vcx.read(|app| inp.read(app).draft.state.head);
    vcx.update(|_, app| {
        inp.update(app, |i, cx| i.activate_link_pill_for_test(false, cx));
    });
    vcx.run_until_parked();
    assert_eq!(
        events.borrow().as_slice(),
        &[ComposerInputEvent::OpenSession("alpha/sess-42".to_owned())]
    );
    assert_eq!(
        vcx.read(|app| inp.read(app).draft.state.head),
        caret_before,
        "activating Open pill must not move caret"
    );
    assert!(vcx.read(|app| inp.read(app).active_pill_session().is_none()));

    // Quoted & bare @session: values and empty/masked exclusions.
    assert_eq!(
        super::session_pill_value("@session:`beta/id-9`"),
        Some("beta/id-9")
    );
    assert_eq!(super::session_pill_value("@session:bare-1"), Some("bare-1"));
    assert_eq!(super::session_pill_value("@session:``"), None);
    assert_eq!(super::session_pill_value("@session:   "), None);

    vcx.update(|_, app| inp.update(app, |i, _| i.set_masked(true)));
    redraw(vcx);
    move_mouse(vcx, sess_pt);
    assert!(vcx.read(|app| inp.read(app).active_pill_session().is_none()));
    assert!(vcx.update(|_, app| inp.update(app, |i, cx| i.render_link_pill(&theme, cx).is_none())));

    crate::ref_catalog::reset_for_tests();
}

#[gpui::test]
fn escape_and_editor_drag_dismiss_open_pill_and_pill_click_does_not_select(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{Focusable, Modifiers, MouseButton};

    seed_catalog();
    crate::session_titles::remember("@session:alpha/sess-42", "Release");
    let events: Rc<RefCell<Vec<ComposerInputEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let (inp, vcx) = cx.add_window_view(|_, cx| {
        let mut i = ComposerInput::new("", false, cx);
        i.set_text("\n\n\nSee @session:alpha/sess-42 tail", cx);
        i.set_cursor_offset(5, cx);
        i
    });
    let ev_sink = Rc::clone(&events);
    let _sub = vcx.update(|w, app| {
        w.activate_window();
        let fh = inp.read(app).focus_handle(app);
        w.focus(&fh, app);
        app.subscribe(&inp, move |_, ev: &ComposerInputEvent, _| {
            if !matches!(ev, ComposerInputEvent::FocusChanged(_)) {
                ev_sink.borrow_mut().push(ev.clone());
            }
        })
    });
    redraw(vcx);

    let sess_pt = chip_center(vcx, &inp, "@session:alpha/sess-42");
    move_mouse(vcx, sess_pt);
    assert_eq!(
        vcx.read(|app| inp.read(app).active_pill_session().map(str::to_owned)),
        Some("alpha/sess-42".to_owned())
    );

    // 1. Escape with Open pill visible dismisses the pill without emitting Escape.
    vcx.simulate_keystrokes("escape");
    assert!(vcx.read(|app| inp.read(app).active_pill_session().is_none()));
    assert!(
        events.borrow().is_empty(),
        "first Escape must dismiss Open pill, got {:?}",
        *events.borrow()
    );

    // 2. Second Escape (no pill) emits ComposerInputEvent::Escape.
    vcx.simulate_keystrokes("escape");
    assert_eq!(&*events.borrow(), &[ComposerInputEvent::Escape]);
    events.borrow_mut().clear();

    // 3. When completion_open is true, Escape stays owned by the completion popover (pill untouched).
    move_mouse(vcx, sess_pt);
    assert!(vcx.read(|app| inp.read(app).active_pill_session().is_some()));
    vcx.update(|_, app| inp.update(app, |i, _| i.set_completion_open(true)));
    vcx.simulate_keystrokes("escape");
    assert!(vcx.read(|app| inp.read(app).active_pill_session().is_some()));
    assert!(events.borrow().is_empty());
    vcx.update(|_, app| inp.update(app, |i, _| i.set_completion_open(false)));

    // 4. Mouse press inside the editor text to start a drag dismisses the floating Open pill.
    let start_pt = chip_center(vcx, &inp, "See");
    vcx.simulate_mouse_down(start_pt, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.read(|app| inp.read(app).active_pill_session().is_none()));
    vcx.simulate_mouse_up(start_pt, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    // 5. Clicking the rendered Open pill fires OpenSession without moving caret or selecting.
    vcx.update(|_, app| inp.update(app, |i, cx| i.set_cursor_offset(5, cx)));
    redraw(vcx);
    move_mouse(vcx, sess_pt);
    redraw(vcx);
    let pill_box = vcx
        .debug_bounds("composer-link-open")
        .expect("rendered composer-link-open pill");
    vcx.simulate_click(pill_box.center(), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        &*events.borrow(),
        &[ComposerInputEvent::OpenSession("alpha/sess-42".into())]
    );
    assert_eq!(vcx.read(|app| inp.read(app).cursor_offset()), 5);
    assert!(vcx.read(|app| inp.read(app).selected_range().is_empty()));

    crate::ref_catalog::reset_for_tests();
}
