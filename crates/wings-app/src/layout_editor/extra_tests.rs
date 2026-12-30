//! Typing-isolation and preset-save safety tests for the layout editor.
use super::tests::open_live;
use super::*;
use gpui::{Focusable, TestAppContext, VisualTestContext};

#[gpui::test]
fn floating_card_allows_chat_typing_and_zone_editor_blocks_it(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "typing");
    let mut v = VisualTestContext::from_window(win.into(), cx);
    // Focus composer and start with known text.
    win.update(&mut v, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.set_text("keep", cx));
        ws.workspace.composer.text = "keep".into();
        ws.focus_composer(w, cx);
        open(ws, w, cx);
    })
    .unwrap();
    v.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    v.run_until_parked();

    // Floating card alone is modeless (matching pin edit-bar.tsx): user can keep typing in chat.
    let (is_blocking, focused) = win
        .update(&mut v, |ws, w, cx| {
            (
                crate::menu_gate::any_blocking_surface(ws, w, cx),
                ws.composer_input.focus_handle(cx).is_focused(w),
            )
        })
        .unwrap();
    assert!(
        !is_blocking,
        "floating Layouts card alone must not block chat typing"
    );
    assert!(
        focused,
        "composer must stay focused when only the floating card is open"
    );
    v.simulate_input(" ok");
    v.run_until_parked();
    assert_eq!(
        win.read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap(),
        "keep ok"
    );

    // Open Zone editor: focus must leave composer immediately and keys/Enter must not leak.
    win.update(&mut v, |ws, w, cx| open_zone_editor(ws, w, cx))
        .unwrap();
    // Same-frame check before refresh!
    v.simulate_input("xyz");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
    let (text_after, zone_blocking) = win
        .update(&mut v, |ws, w, cx| {
            (
                ws.composer_input.read(cx).text().to_owned(),
                crate::menu_gate::any_blocking_surface(ws, w, cx),
            )
        })
        .unwrap();
    assert!(zone_blocking, "Zone editor must block message box typing");
    assert_eq!(
        text_after, "keep ok",
        "Zone editor leaked input or Enter into composer"
    );

    // Next-frame check after refresh.
    v.simulate_keystrokes("a b enter");
    v.run_until_parked();
    assert_eq!(
        win.read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap(),
        "keep ok"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
