use gpui::{
    ClipboardItem, Entity, EntityInputHandler, Focusable, Keystroke, TestAppContext,
    VisualTestContext, WindowHandle,
};
use wings_composer::ComposerInput;
use wings_composer::model::{ComposerAction, ComposerMenu, ModelOption};
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::{MessageRole, TranscriptMessage};

use crate::RuntimeOptions;
use crate::bootstrap::{Copy, Cut, Paste, SelectAll, install_app_menus};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::keymap_glue;
use crate::workspace::{ConnectionMode, WingsWorkspace};

fn open_window(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    crate::install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.transcript.has_session = true;
        loaded.transcript.messages = vec![
            TranscriptMessage {
                id: "m1".into(),
                role: MessageRole::User,
                content: "Transcript line one".into(),
                ..Default::default()
            },
            TranscriptMessage {
                id: "m2".into(),
                role: MessageRole::Assistant,
                content: "Transcript line two".into(),
                ..Default::default()
            },
        ]
        .into();
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.sidebar_open = true;
        ws.open_sidebar_search(w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    (win, vcx)
}

fn send_key(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let ks = Keystroke::parse_with_os(spec, os).unwrap();
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
}

fn type_text(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, text: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    for ch in text.chars() {
        let s = ch.to_string();
        let spec = if ch == ' ' { "space" } else { s.as_str() };
        let mut ks = Keystroke::parse_with_os(spec, os).unwrap();
        ks.key_char = Some(s);
        vcx.dispatch_keystroke(win.into(), ks);
    }
    vcx.run_until_parked();
}

fn query(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> String {
    win.read_with(vcx, |ws, _| ws.workspace.sidebar.search_query.clone())
        .unwrap()
}

fn is_focused(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext) -> bool {
    win.update(vcx, |ws, w, cx| super::is_focused(ws, w, cx))
        .unwrap()
}

#[gpui::test]
fn sidebar_search_supports_select_all_clipboard_navigation_undo_and_leaves_transcript(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = open_window(cx);
    assert!(is_focused(win, &mut vcx));

    search_chords(&mut vcx, |v| query(win, v));
    type_text(win, &mut vcx, "agent mark");
    assert_eq!(query(win, &vcx), "agent mark");

    // Secondary+A (Cmd+A on macOS, Ctrl+A on Linux/Windows) selects the search field, not transcript.
    send_key(win, &mut vcx, "secondary-a");
    let tr_selected = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.has_selection()
        })
        .unwrap();
    assert!(!tr_selected);
    send_key(win, &mut vcx, "secondary-c");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("agent mark")
    );
    send_key(win, &mut vcx, "backspace");
    assert_eq!(query(win, &vcx), "");

    // Edit-menu actions (SelectAll, Copy, Cut, Paste) target the focused search box.
    vcx.write_to_clipboard(ClipboardItem::new_string("hello world".into()));
    vcx.dispatch_action(Paste);
    vcx.run_until_parked();
    assert_eq!(query(win, &vcx), "hello world");

    vcx.dispatch_action(SelectAll);
    vcx.dispatch_action(Copy);
    vcx.dispatch_action(Cut);
    vcx.run_until_parked();
    assert_eq!(query(win, &vcx), "");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("hello world")
    );

    // Undo / redo (undoing Cut restores the selection; Right collapses it to line end).
    send_key(win, &mut vcx, "secondary-z");
    assert_eq!(query(win, &vcx), "hello world");
    send_key(win, &mut vcx, "secondary-shift-z");
    assert_eq!(query(win, &vcx), "");
    send_key(win, &mut vcx, "secondary-z");
    assert_eq!(query(win, &vcx), "hello world");
    send_key(win, &mut vcx, "right");

    // Word delete (Option/Alt+Backspace), caret left + delete, Shift+Left selection + cut.
    send_key(win, &mut vcx, "alt-backspace");
    assert_eq!(query(win, &vcx), "hello ");
    send_key(win, &mut vcx, "left");
    send_key(win, &mut vcx, "delete");
    assert_eq!(query(win, &vcx), "hello");
    send_key(win, &mut vcx, "shift-left");
    send_key(win, &mut vcx, "shift-left");
    send_key(win, &mut vcx, "backspace");
    assert_eq!(query(win, &vcx), "hel");

    // Plain Enter does not inject a space through fallback IME dispatch.
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let mut enter = Keystroke::parse_with_os("enter", os).unwrap();
    enter.key_char = Some("\r".into());
    vcx.dispatch_keystroke(win.into(), enter);
    vcx.run_until_parked();
    assert_eq!(query(win, &vcx), "hel");

    // Two-step Escape clears query while staying focused, then closes search.
    send_key(win, &mut vcx, "escape");
    assert_eq!(query(win, &vcx), "");
    assert!(
        win.read_with(&vcx, |ws, _| ws.workspace.sidebar.search_open
            && ws.workspace.sidebar.search_focused)
            .unwrap()
    );
    send_key(win, &mut vcx, "escape");
    assert!(
        win.read_with(&vcx, |ws, _| !ws.workspace.sidebar.search_open)
            .unwrap()
    );

    // BlurSearch releases real ComposerInput focus.
    win.update(&mut vcx, |ws, w, cx| {
        ws.open_sidebar_search(w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::BlurSearch, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(!is_focused(win, &mut vcx));
}

#[gpui::test]
fn user_keymap_keeps_priority_over_select_all_in_sidebar_search(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    type_text(win, &mut vcx, "keep me");
    vcx.update(|_, cx| {
        keymap_glue::set_stored(Some(r#"{"nav.commandPalette":["mod+a"]}"#), cx);
    });
    vcx.run_until_parked();

    send_key(win, &mut vcx, "secondary-a");
    let palette_open = win
        .read_with(&vcx, |ws, _| ws.shell.command_palette_open)
        .unwrap();
    assert!(
        palette_open,
        "user-rebound mod+a must keep priority over SelectAll"
    );
    assert_eq!(query(win, &vcx), "keep me");
    vcx.update(|_, cx| keymap_glue::set_stored(None, cx));
}

#[gpui::test]
fn sidebar_search_ime_clear_toggle_and_undo_after_select_all(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    let input = win
        .read_with(&vcx, |ws, _| {
            ws.live.chat_searches.input().expect("sidebar search input")
        })
        .unwrap();

    // IME composition: Escape unmarks without closing the search row.
    win.update(&mut vcx, |_, w, cx| {
        input.update(cx, |inp, cx| {
            inp.replace_and_mark_text_in_range(None, "ni", None, w, cx);
            assert!(inp.marked_range().is_some());
        });
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(query(win, &vcx), "ni");
    send_key(win, &mut vcx, "escape");
    win.update(&mut vcx, |ws, _, cx| {
        assert!(input.read(cx).marked_range().is_none());
        assert!(ws.workspace.sidebar.search_open);
    })
    .unwrap();

    // Select-all + Backspace keeps undo history intact across sync_text.
    send_key(win, &mut vcx, "secondary-a");
    send_key(win, &mut vcx, "backspace");
    assert_eq!(query(win, &vcx), "");
    send_key(win, &mut vcx, "secondary-z");
    assert_eq!(query(win, &vcx), "ni");

    // External clear (e.g. clicking the clear button) clears ComposerInput and preserves focus.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SetSearch(String::new()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(vcx.read(|cx| input.read(cx).text().to_owned()), "");
    assert!(is_focused(win, &mut vcx));

    // ToggleSearch closes the row and drops real focus.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::ToggleSearch, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(
        !win.read_with(&vcx, |ws, _| ws.workspace.sidebar.search_open)
            .unwrap()
    );
    assert!(!is_focused(win, &mut vcx));
}

fn check_edit_menu_roundtrip(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    input: &Entity<ComposerInput>,
) {
    vcx.write_to_clipboard(ClipboardItem::new_string("shared edit".into()));
    vcx.dispatch_action(SelectAll);
    vcx.dispatch_action(Paste);
    vcx.run_until_parked();
    assert_eq!(
        vcx.read(|cx| input.read(cx).text().to_owned()),
        "shared edit"
    );
    vcx.write_to_clipboard(ClipboardItem::new_string("stale".into()));
    vcx.dispatch_action(SelectAll);
    vcx.dispatch_action(Copy);
    vcx.dispatch_action(Cut);
    vcx.run_until_parked();
    assert_eq!(vcx.read(|cx| input.read(cx).text().to_owned()), "");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("shared edit")
    );
    send_key(win, vcx, "secondary-z");
    assert_eq!(
        vcx.read(|cx| input.read(cx).text().to_owned()),
        "shared edit"
    );
}

#[gpui::test]
fn shared_composer_inputs_handle_edit_menu_actions(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.composer.available_models = vec![ModelOption {
            id: "m1".into(),
            display_name: "Alpha".into(),
            provider: "Acme".into(),
            context_label: String::new(),
            is_selected: false,
            badge: None,
        }];
    })
    .unwrap();

    // 1. Message box.
    let composer = win
        .update(&mut vcx, |ws, w, cx| {
            ws.focus_composer(w, cx);
            ws.composer_input.clone()
        })
        .unwrap();
    vcx.run_until_parked();
    check_edit_menu_roundtrip(win, &mut vcx, &composer);

    // 2. Transcript find bar.
    let find_input = win
        .update(&mut vcx, |ws, w, cx| {
            crate::keymap_run::run_menu(ws, "view.findInPage", w, cx);
            ws.find.input.clone()
        })
        .unwrap();
    vcx.run_until_parked();
    check_edit_menu_roundtrip(win, &mut vcx, &find_input);

    // 3. Session rename modal.
    let rename_input = win
        .update(&mut vcx, |ws, w, cx| {
            ws.workspace.transcript.find.open = false;
            ws.rename = Some(crate::rename_modal::RenameSessionState::new(
                "s1".into(),
                "Old".into(),
            ));
            w.focus(&ws.rename_input.focus_handle(cx), cx);
            ws.rename_input.clone()
        })
        .unwrap();
    vcx.run_until_parked();
    check_edit_menu_roundtrip(win, &mut vcx, &rename_input);

    // 4. Command palette search.
    let palette_input = win
        .update(&mut vcx, |ws, w, cx| {
            ws.rename = None;
            ws.toggle_command_palette(w, cx);
            ws.palette.input().expect("palette input")
        })
        .unwrap();
    vcx.run_until_parked();
    check_edit_menu_roundtrip(win, &mut vcx, &palette_input);

    // 5. Model picker search.
    win.update(&mut vcx, |ws, w, cx| {
        ws.toggle_command_palette(w, cx);
        ws.handle_composer_action_in(ComposerAction::ToggleMenu(ComposerMenu::Model), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let model_input = win
        .read_with(&vcx, |ws, _| {
            ws.trigger_bounds
                .model_search_input()
                .expect("model search input")
        })
        .unwrap();
    check_edit_menu_roundtrip(win, &mut vcx, &model_input);
}

#[test]
fn macos_default_keymap_leaves_system_ctrl_editing_keys_free_except_voice_default() {
    let default_mac = crate::keymap::Keymap::new(None, true);
    for combo in [
        "ctrl+a", "ctrl+e", "ctrl+f", "ctrl+d", "ctrl+h", "ctrl+k", "ctrl+t", "ctrl+y",
    ] {
        assert!(
            default_mac.actions_for(combo).is_empty(),
            "{combo} should reach ComposerInput by default on macOS"
        );
    }
    assert_eq!(
        default_mac.actions_for("ctrl+b"),
        vec!["composer.voice".to_owned()]
    );
    let unbound = crate::keymap::Keymap::new(Some(r#"{"composer.voice":[]}"#), true);
    assert!(unbound.actions_for("ctrl+b").is_empty());
}
/// Exercise the physical modifiers separately: on macOS Control-A is the native
/// beginning-of-line chord, not another spelling of Command-A.
pub(crate) fn search_chords(
    v: &mut VisualTestContext,
    query: impl Fn(&VisualTestContext) -> String,
) {
    v.simulate_keystrokes("a b ctrl-a x");
    v.run_until_parked();
    let mac = v.update(|_, cx| cx.platform_info().os == gpui::OperatingSystem::Mac);
    assert_eq!(query(v), if mac { "xab" } else { "x" });
    v.simulate_keystrokes("cmd-a z");
    v.run_until_parked();
    assert_eq!(query(v), "z");
    v.simulate_keystrokes("backspace");
    v.run_until_parked();
    assert_eq!(query(v), "");
}
