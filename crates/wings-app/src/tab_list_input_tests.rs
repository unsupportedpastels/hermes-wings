//! Mounted GPUI tests for parity13 finding #16: "All tabs" dropdown search field reuses
//! `ComposerInput` (paste, select-all, word-delete, cursor navigation, undo/redo, IME,
//! list-owned Up/Down/Enter/Escape, and no draft leakage).
use gpui::{ClipboardItem, TestAppContext, VisualTestContext};
use wings_shell::model::{ShellAction, TabItem};

use super::actions_tests::{active_tab_id, two_agent_rig};

#[gpui::test]
fn tab_list_search_supports_full_editing_keys_and_preserves_escape_order(cx: &mut TestAppContext) {
    let (win, mut vcx, _http, _hrx, _arx, def_tab, alpha_tab) = two_agent_rig(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("keep-draft", cx));
        ws.workspace.composer.text = "keep-draft".into();
        // Open find bar behind the tab list to verify Escape order closes tab list first.
        ws.workspace.transcript.find.open = true;
        // Also ensure a third tab for filtering.
        ws.shell.tabs.push(TabItem::new("notes", "Release notes"));
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::ToggleTabList, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-tab-list-menu").is_some());
    assert!(vcx.debug_bounds("portal-tab-list-search").is_some());

    crate::chat_search::input::tests::search_chords(&mut vcx, |v| {
        win.read_with(v, |ws, _| ws.shell.tab_list.as_ref().unwrap().query.clone())
            .unwrap()
    });
    // Type "ac", press Left, insert "b" -> "abc" (proves real caret movement, not push_str).
    vcx.simulate_keystrokes("a c left b");
    vcx.run_until_parked();
    let query = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            ws.shell.tab_list.as_ref().map(|l| l.query.clone())
        })
        .unwrap()
    };
    assert_eq!(query(&vcx).as_deref(), Some("abc"));

    // Select all (secondary-a) and paste (secondary-v) -> replaces buffer.
    vcx.write_to_clipboard(ClipboardItem::new_string("hello world".into()));
    vcx.simulate_keystrokes("secondary-a secondary-v");
    vcx.run_until_parked();
    assert_eq!(query(&vcx).as_deref(), Some("hello world"));

    // Word delete (alt-backspace) removes "world".
    vcx.simulate_keystrokes("alt-backspace");
    vcx.run_until_parked();
    assert_eq!(query(&vcx).as_deref(), Some("hello "));

    // Undo (secondary-z) restores "hello world".
    vcx.simulate_keystrokes("secondary-z");
    vcx.run_until_parked();
    assert_eq!(query(&vcx).as_deref(), Some("hello world"));

    // Replace with "alpha" to filter down to Alpha Shared.
    vcx.write_to_clipboard(ClipboardItem::new_string("alpha".into()));
    vcx.simulate_keystrokes("secondary-a secondary-v");
    vcx.run_until_parked();
    assert_eq!(query(&vcx).as_deref(), Some("alpha"));

    // Composer draft untouched and no key leaked into it.
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap(),
        "keep-draft"
    );

    // Escape closes the tab list ONLY; find bar behind it stays open and active tab unchanged.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.shell.tab_menu_open);
        assert!(ws.shell.tab_list.is_none());
        assert!(
            ws.workspace.transcript.find.open,
            "Escape must not dismiss find bar behind list"
        );
    })
    .unwrap();
    assert_eq!(active_tab_id(win, &vcx), def_tab);

    // Re-opening starts with a clean buffer (and cleared undo history).
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::ToggleTabList, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(query(&vcx).as_deref(), Some(""));
    vcx.simulate_keystrokes("secondary-z");
    vcx.run_until_parked();
    assert_eq!(
        query(&vcx).as_deref(),
        Some(""),
        "undo history must clear on close"
    );

    // Down + Enter navigates and picks Alpha Shared, closing the list.
    vcx.simulate_keystrokes("down enter");
    vcx.run_until_parked();
    assert!(!win.read_with(&vcx, |ws, _| ws.shell.tab_menu_open).unwrap());
    assert_eq!(active_tab_id(win, &vcx), alpha_tab);
}

#[gpui::test]
fn tab_list_search_field_menu_escape_order_and_moved_tab_refusal(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};

    let (win, mut vcx, _http, mut hrx, _arx, _def_tab, alpha_tab) = two_agent_rig(cx);
    vcx.run_until_parked();

    // 1. Right-click inside tab list search -> field menu opens; Escape closes field menu first,
    //    keeping tab list open and focused; second Escape closes tab list.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::ToggleTabList, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let search = vcx
        .debug_bounds("portal-tab-list-search")
        .expect("tab list search");
    vcx.simulate_mouse_down(search.center(), MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(search.center(), MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("field-context-menu").is_some());
    assert!(win.read_with(&vcx, |ws, _| ws.shell.tab_menu_open).unwrap());

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("field-context-menu").is_none());
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.tab_menu_open).unwrap(),
        "first Escape must close only field_menu"
    );
    vcx.simulate_keystrokes("x");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws
            .shell
            .tab_list
            .as_ref()
            .map(|l| l.query.clone()))
            .unwrap()
            .as_deref(),
        Some("x"),
        "focus must return to tab list search after field_menu Escape"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!win.read_with(&vcx, |ws, _| ws.shell.tab_menu_open).unwrap());

    // 2. Tab moved to another window (`tabs_elsewhere`) refuses Delete/Archive/Rename.
    for verb in ["delete", "archive", "rename"] {
        win.update(&mut vcx, |ws, _, _| ws.live.tabs_elsewhere.clear())
            .unwrap();
        super::actions_tests::right_click_tab(&mut vcx, &alpha_tab);
        assert!(vcx.debug_bounds("portal-tab-context-menu").is_some());
        win.update(&mut vcx, |ws, _, _| {
            let view = *ws.live.tab_view_ids.get(&alpha_tab).expect("alpha view");
            ws.live.tabs_elsewhere.insert(view);
        })
        .unwrap();
        while hrx.try_recv().is_ok() {}
        win.update(&mut vcx, |ws, w, cx| {
            ws.handle_shell_action(
                ShellAction::RunCommand(format!("tab:{verb}:{alpha_tab}")),
                w,
                cx,
            );
        })
        .unwrap();
        vcx.run_until_parked();
        assert!(hrx.try_recv().is_err(), "moved tab must refuse {verb}");
        assert!(win.read_with(&vcx, |ws, _| ws.rename.is_none()).unwrap());
        assert!(win.read_with(&vcx, |ws, _| ws.delete.is_none()).unwrap());
    }
}
