//! Deterministic unit tests for modifier-click external link routing.

use std::rc::Rc;

use gpui::{
    ClickEvent, CursorStyle, InteractiveElement, IntoElement, KeyboardClickEvent, Modifiers,
    MouseButton, MouseClickEvent, MouseDownEvent, MouseUpEvent, Styled,
};
use wings_ui::Theme;

use super::{link_action_for, render_linear_chip, render_pr_chip};
use crate::markdown_render::{build_inline_link, shared_link_click};
use crate::model::{ActionHandler, TranscriptAction};

fn mouse_click(modifiers: Modifiers) -> ClickEvent {
    ClickEvent::Mouse(MouseClickEvent {
        down: MouseDownEvent {
            button: MouseButton::Left,
            modifiers,
            ..MouseDownEvent::default()
        },
        up: MouseUpEvent {
            button: MouseButton::Left,
            modifiers,
            ..MouseUpEvent::default()
        },
    })
}

#[test]
fn link_action_for_routes_platform_secondary_modifier_only() {
    let url = "https://example.com/guide";
    let cmd = Modifiers {
        platform: true,
        ..Modifiers::none()
    };
    let ctrl = Modifiers::control();

    for (is_mac, sec, other) in [(true, cmd, ctrl), (false, ctrl, cmd)] {
        assert_eq!(
            link_action_for(url.into(), &mouse_click(Modifiers::none()), is_mac),
            TranscriptAction::OpenUrl(url.into()),
            "is_mac={is_mac}"
        );
        assert_eq!(
            link_action_for(url.into(), &mouse_click(sec), is_mac),
            TranscriptAction::OpenUrlExternal(url.into()),
            "is_mac={is_mac}"
        );
        for non_sec in [other, Modifiers::alt(), Modifiers::shift()] {
            assert_eq!(
                link_action_for(url.into(), &mouse_click(non_sec), is_mac),
                TranscriptAction::OpenUrl(url.into()),
                "is_mac={is_mac} mods={non_sec:?}"
            );
        }
        assert_eq!(
            link_action_for(
                url.into(),
                &ClickEvent::Keyboard(KeyboardClickEvent::default()),
                is_mac
            ),
            TranscriptAction::OpenUrl(url.into()),
            "keyboard is_mac={is_mac}"
        );
    }
}

#[test]
fn shared_link_click_and_chips_admit_only_http_and_https() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    for bad in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hi",
        "mailto:user@example.com",
        "-flag",
        "https://",
        "https://example.com/\n",
    ] {
        assert!(shared_link_click(bad, &handler).is_none(), "bad={bad}");
        let mut pr = render_pr_chip("p", 1, bad, None, None, &theme, |_, _, _| {});
        assert_eq!(pr.style().mouse_cursor, None, "pr bad={bad}");
        let mut lin = render_linear_chip("l", "ENG-1", bad, None, None, &theme, |_, _, _| {});
        assert_eq!(lin.style().mouse_cursor, None, "lin bad={bad}");
    }
    for good in ["https://example.com/docs", "http://example.com/path"] {
        assert!(shared_link_click(good, &handler).is_some(), "good={good}");
        let mut link = build_inline_link("i", "Docs", good, &theme, &handler);
        assert_eq!(link.style().mouse_cursor, Some(CursorStyle::PointingHand));
        let _ = link.into_any_element();
    }
    let mut pr = render_pr_chip(
        "p-ok",
        42,
        "https://github.com/acme/repo/pull/42",
        None,
        None,
        &theme,
        |_, _, _| {},
    );
    assert_eq!(pr.style().mouse_cursor, Some(CursorStyle::PointingHand));
    let mut lin = render_linear_chip(
        "l-ok",
        "ENG-7",
        "https://linear.app/acme/issue/ENG-7/fix",
        None,
        None,
        &theme,
        |_, _, _| {},
    );
    assert_eq!(lin.style().mouse_cursor, Some(CursorStyle::PointingHand));
}

#[test]
fn mailto_links_match_http_link_styling_and_reject_malformed() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        for good in [
            "mailto:team@example.com",
            "MAILTO:team@example.com?subject=hi",
            "mailto:user@github.com",
        ] {
            let mut link = build_inline_link("m", "team@example.com", good, &theme, &handler);
            assert_eq!(
                link.style().text.color,
                Some(theme.primary()),
                "good={good}"
            );
            assert_eq!(
                link.style().mouse_cursor,
                Some(CursorStyle::PointingHand),
                "good={good}"
            );
            assert!(link.style().text.underline.is_none(), "good={good}");
            // GPUI debug-asserts `hover_style.is_none()` on a second `.hover(...)`.
            let has_hover = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _ = link.hover(|s| s);
            }))
            .is_err();
            assert!(
                has_hover,
                "mailto link must register hover underline: {good}"
            );
            assert!(
                crate::markdown_render::link_brand::brand_icon_for_url(good).is_none(),
                "mailto must not receive an HTTP brand icon: {good}"
            );
        }
        for bad in [
            "mailto:",
            "mailto://evil.example",
            "mailto:a@b.com\ncc:c@d.com",
            "mailto:a@b.com?x=\"y\"",
        ] {
            let mut link = build_inline_link("mb", "bad", bad, &theme, &handler);
            assert_eq!(
                link.style().text.color,
                Some(theme.text_primary()),
                "bad={bad}"
            );
            assert_eq!(link.style().mouse_cursor, None, "bad={bad}");
            let _ = link.into_any_element();
        }
    }
}

#[gpui::test]
fn mailto_link_inside_table_cell_dispatches_open_url_external(cx: &mut gpui::TestAppContext) {
    use gpui::{Context, ParentElement, Render, VisualTestContext, Window, div, px, size};
    use std::cell::RefCell;

    struct Host {
        actions: Rc<RefCell<Vec<TranscriptAction>>>,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let actions = Rc::clone(&self.actions);
            let handler: ActionHandler = Rc::new(move |act, _, _| actions.borrow_mut().push(act));
            let blocks = crate::file_markdown::parse(
                "| [hdr@example.com](mailto:hdr@example.com) | Site |\n| --- | --- |\n| [team@example.com](mailto:team@example.com) | [docs](https://example.com) |",
            );
            let state = crate::model::TranscriptState::default();
            let theme = Theme::dark();
            let mut ctx = crate::markdown_render::BlockRenderCtx {
                message_id: "m1",
                state: &state,
                theme: &theme,
                handler: &handler,
                code_index: 0,
                bounds_sink: None,
            };
            let mut root = div().w(px(600.0)).h(px(300.0));
            for (i, b) in blocks.iter().enumerate() {
                root = root.child(crate::markdown_render::render_block(
                    b,
                    &format!("b{i}"),
                    &mut ctx,
                ));
            }
            root
        }
    }
    let actions = Rc::new(RefCell::new(Vec::new()));
    let win = cx.add_window(|_, _| Host {
        actions: Rc::clone(&actions),
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(600.0), px(300.0)));
    vcx.run_until_parked();
    let hdr = vcx
        .debug_bounds("transcript-link-mailto-hdr@example.com")
        .expect("header mailto link mounted");
    let cell = vcx
        .debug_bounds("transcript-link-mailto-team@example.com")
        .expect("body cell mailto link mounted");
    vcx.simulate_click(hdr.center(), Modifiers::none());
    vcx.simulate_click(cell.center(), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        *actions.borrow(),
        vec![
            TranscriptAction::OpenUrlExternal("mailto:hdr@example.com".into()),
            TranscriptAction::OpenUrlExternal("mailto:team@example.com".into()),
        ]
    );
}
