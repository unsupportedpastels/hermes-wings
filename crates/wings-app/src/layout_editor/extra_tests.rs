//! Typing-isolation and preset-save safety tests for the layout editor.
use super::grid::init_columns;
use super::presets::{self, LayoutPreset, MAX_PRESETS};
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

#[gpui::test]
fn preset_save_errors_limit_and_unreadable_file_are_safe(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "save-safe");
    let mut v = VisualTestContext::from_window(win.into(), cx);

    // 1. Unwritable path (a directory sits where the JSON file belongs).
    let bad_dir = dir.join("is-a-dir");
    std::fs::create_dir_all(&bad_dir).unwrap();
    win.update(&mut v, |ws, w, cx| {
        ws.shell.toasts.clear();
        open(ws, w, cx);
        set_path_for_test(ws, Some(bad_dir.clone()));
        begin_save_current(ws, w, cx);
        let inp = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .saving
            .as_ref()
            .unwrap()
            .input
            .clone();
        inp.update(cx, |i, cx| i.set_text("SessionOnly", cx));
        commit_save_current(ws, w, cx);
        let st = ws.live.layout_editor.as_ref().unwrap();
        assert_eq!(
            st.custom.len(),
            1,
            "failed save must keep template for this run"
        );
        assert_eq!(st.custom[0].name, "SessionOnly");
        assert!(
            !ws.shell.toasts.is_empty(),
            "failed save must show a plain notice"
        );
        close(ws, w, cx);
    })
    .unwrap();

    // 2. Limit of 32: saving the 33rd notifies instead of silently dropping.
    let ok_path = dir.join("limit.json");
    win.update(&mut v, |ws, w, cx| {
        ws.shell.toasts.clear();
        open(ws, w, cx);
        set_path_for_test(ws, Some(ok_path.clone()));
        let st = ws.live.layout_editor.as_mut().unwrap();
        for i in 0..MAX_PRESETS {
            st.custom.push(LayoutPreset {
                id: format!("user-p-{i}"),
                name: format!("P{i}"),
                sidebar_open: true,
                right_open: false,
                flipped: false,
                grid: None,
            });
        }
        assert!(presets::save_to(&ok_path, &st.custom).is_ok());
        begin_save_current(ws, w, cx);
        let inp = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .saving
            .as_ref()
            .unwrap()
            .input
            .clone();
        inp.update(cx, |i, cx| i.set_text("ThirtyThird", cx));
        commit_save_current(ws, w, cx);
        let st = ws.live.layout_editor.as_ref().unwrap();
        assert_eq!(st.custom.len(), MAX_PRESETS, "33rd must not be added");
        assert!(
            ws.shell.toasts.iter().any(|t| t.title.contains("32")),
            "must tell user about the 32-layout limit: {:?}",
            ws.shell.toasts.iter().map(|t| &t.title).collect::<Vec<_>>()
        );
        // Also via zone editor save.
        ws.shell.toasts.clear();
        open_zone_editor(ws, w, cx);
        {
            let z = ws
                .live
                .layout_editor
                .as_mut()
                .unwrap()
                .zone
                .as_mut()
                .unwrap();
            z.model = init_columns(2);
            let zin = z.name_input.clone();
            zin.update(cx, |i, cx| i.set_text("ThirtyThirdZone", cx));
        }
        save_and_apply_zone(ws, w, cx);
        assert_eq!(
            ws.live.layout_editor.as_ref().unwrap().custom.len(),
            MAX_PRESETS
        );
        assert!(ws.shell.toasts.iter().any(|t| t.title.contains("32")));
        close(ws, w, cx);
    })
    .unwrap();

    // 3. Newer-version and damaged files must NEVER be overwritten on save.
    for (label, raw) in [
        (
            "newer.json",
            br#"{"version": 99, "presets": [{"id": "user-future"}]}"#.as_slice(),
        ),
        ("damaged.json", b"{not valid json".as_slice()),
    ] {
        let p = dir.join(label);
        std::fs::write(&p, raw).unwrap();
        win.update(&mut v, |ws, w, cx| {
            ws.shell.toasts.clear();
            open(ws, w, cx);
            set_path_for_test(ws, Some(p.clone()));
            begin_save_current(ws, w, cx);
            let inp = ws
                .live
                .layout_editor
                .as_ref()
                .unwrap()
                .saving
                .as_ref()
                .unwrap()
                .input
                .clone();
            inp.update(cx, |i, cx| i.set_text("TempOne", cx));
            commit_save_current(ws, w, cx);
            assert_eq!(ws.live.layout_editor.as_ref().unwrap().custom.len(), 1);
            assert!(
                !ws.shell.toasts.is_empty(),
                "{label}: expected warning toast"
            );
            let id = ws.live.layout_editor.as_ref().unwrap().custom[0].id.clone();
            delete_preset(ws, &id, cx);
            close(ws, w, cx);
        })
        .unwrap();
        assert_eq!(
            std::fs::read(&p).unwrap(),
            raw,
            "{label} was overwritten instead of preserved!"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
