use super::picking::preview_window;
use super::*;

const MOD: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl"
};

fn press(vcx: &mut Vcx, keys: &str) {
    vcx.simulate_keystrokes(&keys.replace("mod", MOD));
    vcx.run_until_parked();
}

fn count(win: &Win, vcx: &mut Vcx) -> Option<String> {
    act(win, vcx, |ws, _, _| {
        let shown = state(ws).files.preview.as_ref().expect("preview");
        shown.find.as_ref().map(|f| f.found.counter_label())
    })
}

#[gpui::test]
fn find_searches_the_file_in_use_and_gives_the_keys_back(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let text = "let Edge = 1;\n\nedge(edge);\n";
    let (win, mut vcx) = preview_window(cx, &gateway, &dir, text);
    press(&mut vcx, "mod-f");
    assert!(vcx.debug_bounds("file-find").is_some());
    crate::chat_search::input::tests::search_chords(&mut vcx, |v| {
        win.read_with(v, |ws, cx| {
            super::super::find::input(ws)
                .unwrap()
                .read(cx)
                .text()
                .to_owned()
        })
        .unwrap()
    });
    // The letters of the search never reach the shortcuts of the file, such as E for edit.
    vcx.simulate_input("edge");
    vcx.run_until_parked();
    assert_eq!(count(&win, &mut vcx).as_deref(), Some("1 / 3"));
    press(&mut vcx, "enter enter");
    assert_eq!(count(&win, &mut vcx).as_deref(), Some("3 / 3"));
    press(&mut vcx, "shift-enter");
    assert_eq!(count(&win, &mut vcx).as_deref(), Some("2 / 3"));
    press(&mut vcx, "mod-g");
    assert_eq!(count(&win, &mut vcx).as_deref(), Some("3 / 3"));
    act(&win, &mut vcx, |ws, _, _| {
        assert!(!ws.workspace.transcript.find.open);
        assert!(state(ws).files.preview.as_ref().unwrap().edit.is_none());
    });

    // Next Match also works from the text itself, which keeps the search open.
    act(&win, &mut vcx, |ws, w, cx| {
        let focus = super::super::super::focus_handle(ws, cx);
        w.focus(&focus, cx);
    });
    press(&mut vcx, "mod-shift-g");
    assert_eq!(count(&win, &mut vcx).as_deref(), Some("2 / 3"));
    press(&mut vcx, "mod-f");

    // Escape closes the search only, and the file has the keyboard again.
    press(&mut vcx, "escape");
    assert_eq!(count(&win, &mut vcx), None);
    act(&win, &mut vcx, |ws, w, cx| {
        let focus = super::super::super::focus_handle(ws, cx);
        assert!(focus.is_focused(w));
    });

    // While a message is being written, the chat is searched.
    press(&mut vcx, "mod-f");
    act(&win, &mut vcx, |ws, w, cx| ws.focus_composer(w, cx));
    press(&mut vcx, "mod-f");
    assert_eq!(count(&win, &mut vcx), None);
    act(&win, &mut vcx, |ws, _, _| {
        assert!(ws.workspace.transcript.find.open)
    });
}

#[gpui::test]
fn select_all_and_copy_take_the_file_and_nothing_else(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let text = "one\r\n\ttwo\nthree\n";
    let (win, mut vcx) = preview_window(cx, &gateway, &dir, text);
    let copied = |vcx: &mut Vcx| {
        let item = vcx.read_from_clipboard();
        item.and_then(|i| i.text()).unwrap_or_default()
    };
    act(&win, &mut vcx, |ws, w, cx| {
        let glue = crate::workspace::selection_glue::try_key;
        assert!(glue(ws, "a", w, cx) && glue(ws, "c", w, cx));
        assert!(!ws.workspace.transcript.selection.has_selection());
    });
    assert_eq!(copied(&mut vcx), text);
    press(&mut vcx, "escape down shift-down");
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(crate::workspace::selection_glue::try_key(ws, "c", w, cx));
        ws.focus_composer(w, cx);
        assert!(!select_all_for_test(ws, w, cx));
    });
    assert_eq!(copied(&mut vcx), "one\r\n\ttwo");
}

fn select_all_for_test(ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>) -> bool {
    super::super::find::select_all(ws, w, cx)
}

#[gpui::test]
fn cmd_f_routes_by_last_clicked_pane_and_cmd_g_stays_in_open_file(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let text = "alpha\nbeta\nalpha\n";
    let (win, mut vcx) = preview_window(cx, &gateway, &dir, text);
    act(&win, &mut vcx, |ws, _, cx| {
        ws.workspace.transcript.messages = vec![wings_transcript::model::TranscriptMessage {
            id: "a1".into(),
            role: wings_transcript::model::MessageRole::Assistant,
            content: "alpha one and alpha two".into(),
            ..Default::default()
        }]
        .into();
        cx.notify();
    });
    vcx.run_until_parked();

    // Preview starts focused -> Cmd+F opens file find, not chat find.
    press(&mut vcx, "mod-f");
    vcx.simulate_input("alpha");
    vcx.run_until_parked();
    assert_eq!(count(&win, &mut vcx).as_deref(), Some("1 / 2"));
    act(&win, &mut vcx, |ws, _, _| {
        assert!(!ws.workspace.transcript.find.open);
    });

    // Focus composer (outside preview) -> Cmd+G / Shift+Cmd+G must keep stepping in open file find
    // instead of toggling the Review pane (Desktop find-bar.tsx capture listener).
    act(&win, &mut vcx, |ws, w, cx| ws.focus_composer(w, cx));
    press(&mut vcx, "mod-g");
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(
            ws.browser_pane.tools.front(),
            Some(crate::right_panel::Tool::Files),
            "Cmd+G with file find open must not toggle Review"
        );
        assert!(!ws.workspace.transcript.find.open);
    });
    assert_eq!(
        count(&win, &mut vcx).as_deref(),
        Some("2 / 2"),
        "Cmd+G from composer must step forward in open file find"
    );

    press(&mut vcx, "mod-shift-g");
    assert_eq!(
        count(&win, &mut vcx).as_deref(),
        Some("1 / 2"),
        "Shift+Cmd+G from composer must step back in open file find"
    );

    // Cmd+F while composer is focused switches to chat find and closes file find.
    press(&mut vcx, "mod-f");
    vcx.simulate_input("alpha");
    vcx.run_until_parked();
    assert_eq!(
        count(&win, &mut vcx),
        None,
        "file find must close when chat find opens"
    );
    act(&win, &mut vcx, |ws, _, _| {
        assert!(ws.workspace.transcript.find.open);
        assert_eq!(ws.workspace.transcript.find.active_index, 0);
    });

    // Click right-pane preview while chat find is open -> Cmd+G still steps in chat find.
    let files_pt = vcx
        .debug_bounds("files-pane")
        .expect("files-pane mounted")
        .center();
    vcx.simulate_mouse_down(files_pt, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx.simulate_mouse_up(files_pt, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx.run_until_parked();
    press(&mut vcx, "mod-g");
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(
            ws.workspace.transcript.find.active_index, 1,
            "Cmd+G from preview must keep stepping in open chat find"
        );
    });

    // Cmd+F while preview is clicked last switches back to file find.
    press(&mut vcx, "mod-f");
    act(&win, &mut vcx, |ws, _, _| {
        assert!(
            state(ws)
                .files
                .preview
                .as_ref()
                .is_some_and(|s| s.find.is_some()),
            "Cmd+F after clicking preview must open file find"
        );
        assert!(!ws.workspace.transcript.find.open);
    });

    // Click the chat transcript (non-focusable background) -> Cmd+F must switch back to chat.
    let vp_center = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    vcx.simulate_mouse_down(vp_center, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx.simulate_mouse_up(vp_center, gpui::MouseButton::Left, gpui::Modifiers::none());
    vcx.run_until_parked();
    press(&mut vcx, "mod-f");
    act(&win, &mut vcx, |ws, _, _| {
        let file_open = state(ws)
            .files
            .preview
            .as_ref()
            .is_some_and(|s| s.find.is_some());
        let chat_open = ws.workspace.transcript.find.open;
        assert!(
            !file_open && chat_open,
            "Cmd+F after clicking chat transcript must open chat find (file_open={file_open} chat_open={chat_open})"
        );
    });
}
#[gpui::test]
fn tree_search_chords(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut v) = files_window(cx, &gateway, &dir);
    act(&win, &mut v, toggle_search);
    crate::chat_search::input::tests::search_chords(&mut v, |v| {
        win.read_with(v, |ws, _| {
            ws.browser_pane
                .tools
                .files
                .search
                .as_ref()
                .unwrap()
                .query
                .clone()
        })
        .unwrap()
    });
}
