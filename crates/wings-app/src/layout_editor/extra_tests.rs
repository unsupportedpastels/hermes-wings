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
    win.update(&mut v, open_zone_editor).unwrap();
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
        set_path_for_test(ws, Some(bad_dir.clone()), cx);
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
        set_path_for_test(ws, Some(ok_path.clone()), cx);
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
            set_path_for_test(ws, Some(p.clone()), cx);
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

#[gpui::test]
fn unsaved_preset_and_failed_delete_survive_close_and_reopen(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "session-reopen");
    let mut v = VisualTestContext::from_window(win.into(), cx);

    // 1. Failed save on an unwritable path (directory) survives close + reopen.
    let bad_dir = dir.join("is-a-dir");
    std::fs::create_dir_all(&bad_dir).unwrap();
    let other_path = dir.join("other.json");
    win.update(&mut v, |ws, w, cx| {
        open(ws, w, cx);
        set_path_for_test(ws, Some(bad_dir.clone()), cx);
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
        inp.update(cx, |i, cx| i.set_text("KeepAfterReopen", cx));
        commit_save_current(ws, w, cx);
        assert_eq!(ws.live.layout_editor.as_ref().unwrap().custom.len(), 1);
        close(ws, w, cx);

        open(ws, w, cx);
        set_path_for_test(ws, Some(bad_dir.clone()), cx);
        let names: Vec<String> = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .custom
            .iter()
            .map(|p| p.name.clone())
            .collect();
        assert_eq!(
            names,
            vec!["KeepAfterReopen"],
            "unsaved template vanished after closing and reopening the Layouts card"
        );
        // Unrelated path stays clean.
        set_path_for_test(ws, Some(other_path.clone()), cx);
        assert!(ws.live.layout_editor.as_ref().unwrap().custom.is_empty());
        close(ws, w, cx);
    })
    .unwrap();

    // 2. Newer-version file: failed save survives reopen, file stays untouched, failed delete persists.
    let newer = dir.join("newer.json");
    let raw = br#"{"version": 99, "presets": [{"id": "user-future"}]}"#;
    std::fs::write(&newer, raw).unwrap();
    win.update(&mut v, |ws, w, cx| {
        open(ws, w, cx);
        set_path_for_test(ws, Some(newer.clone()), cx);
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
            zin.update(cx, |i, cx| i.set_text("ZoneTemp", cx));
        }
        save_and_apply_zone(ws, w, cx);
        close(ws, w, cx);

        open(ws, w, cx);
        set_path_for_test(ws, Some(newer.clone()), cx);
        let st = ws.live.layout_editor.as_ref().unwrap();
        assert_eq!(st.custom.len(), 1);
        assert_eq!(st.custom[0].name, "ZoneTemp");
        let id = st.custom[0].id.clone();
        delete_preset(ws, &id, cx);
        close(ws, w, cx);

        open(ws, w, cx);
        set_path_for_test(ws, Some(newer.clone()), cx);
        assert!(ws.live.layout_editor.as_ref().unwrap().custom.is_empty());
        close(ws, w, cx);
    })
    .unwrap();
    assert_eq!(std::fs::read(&newer).unwrap(), raw);

    // 3. Failed delete of an existing saved preset survives reopen even while disk still holds it,
    //    and a later successful save clears the session override and writes the updated list.
    let del_dir = dir.join("del-case");
    std::fs::create_dir_all(&del_dir).unwrap();
    let del_path = del_dir.join("presets.json");
    let initial = vec![
        LayoutPreset {
            id: "user-alpha".into(),
            name: "Alpha".into(),
            sidebar_open: true,
            right_open: false,
            flipped: false,
            grid: None,
        },
        LayoutPreset {
            id: "user-beta".into(),
            name: "Beta".into(),
            sidebar_open: false,
            right_open: true,
            flipped: false,
            grid: None,
        },
    ];
    presets::save_to(&del_path, &initial).unwrap();
    win.update(&mut v, |ws, w, cx| {
        ws.shell.toasts.clear();
        open(ws, w, cx);
        set_path_for_test(ws, Some(del_path.clone()), cx);
        // Block persistence by replacing the file with a directory, then delete Alpha.
        std::fs::remove_file(&del_path).unwrap();
        std::fs::create_dir(&del_path).unwrap();
        delete_preset(ws, "user-alpha", cx);
        assert!(
            ws.shell
                .toasts
                .iter()
                .any(|t| t.title.contains("until you quit")),
            "failed delete must show until-you-quit warning"
        );
        close(ws, w, cx);

        // Restore the old file on disk; reopening in this run must keep Alpha deleted.
        std::fs::remove_dir(&del_path).unwrap();
        presets::save_to(&del_path, &initial).unwrap();
        open(ws, w, cx);
        set_path_for_test(ws, Some(del_path.clone()), cx);
        let ids: Vec<String> = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .custom
            .iter()
            .map(|p| p.id.clone())
            .collect();
        assert_eq!(ids, vec!["user-beta"], "failed delete came back on reopen");

        // Saving Gamma now succeeds and persists [Beta, Gamma] to disk.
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
        inp.update(cx, |i, cx| i.set_text("Gamma", cx));
        commit_save_current(ws, w, cx);
        close(ws, w, cx);
    })
    .unwrap();
    let on_disk: Vec<String> = presets::load_from(&del_path)
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(on_disk, vec!["Beta", "Gamma"]);

    // Verify the successful save cleared the session override (external edit now loads).
    let delta = vec![LayoutPreset {
        id: "user-delta".into(),
        name: "Delta".into(),
        sidebar_open: true,
        right_open: false,
        flipped: false,
        grid: None,
    }];
    presets::save_to(&del_path, &delta).unwrap();
    win.update(&mut v, |ws, w, cx| {
        open(ws, w, cx);
        set_path_for_test(ws, Some(del_path.clone()), cx);
        let ids: Vec<String> = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .custom
            .iter()
            .map(|p| p.id.clone())
            .collect();
        assert_eq!(
            ids,
            vec!["user-delta"],
            "stale session cache was not cleared"
        );
        close(ws, w, cx);
    })
    .unwrap();

    // 4. On Unix, an unreadable-for-writing parent directory triggers SaveError::Io while the
    //    file itself stays readable; failed save and delete both survive close + reopen.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro_dir = dir.join("ro-parent");
        std::fs::create_dir_all(&ro_dir).unwrap();
        let ro_path = ro_dir.join("presets.json");
        presets::save_to(&ro_path, &initial).unwrap();
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        win.update(&mut v, |ws, w, cx| {
            open(ws, w, cx);
            set_path_for_test(ws, Some(ro_path.clone()), cx);
            delete_preset(ws, "user-alpha", cx);
            close(ws, w, cx);

            open(ws, w, cx);
            set_path_for_test(ws, Some(ro_path.clone()), cx);
            let ids: Vec<String> = ws
                .live
                .layout_editor
                .as_ref()
                .unwrap()
                .custom
                .iter()
                .map(|p| p.id.clone())
                .collect();
            assert_eq!(
                ids,
                vec!["user-beta"],
                "Io failed delete came back on reopen"
            );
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
            inp.update(cx, |i, cx| i.set_text("Epsilon", cx));
            commit_save_current(ws, w, cx);
            close(ws, w, cx);

            open(ws, w, cx);
            set_path_for_test(ws, Some(ro_path.clone()), cx);
            let names: Vec<String> = ws
                .live
                .layout_editor
                .as_ref()
                .unwrap()
                .custom
                .iter()
                .map(|p| p.name.clone())
                .collect();
            assert_eq!(
                names,
                vec!["Beta", "Epsilon"],
                "Io failed save vanished on reopen"
            );
            close(ws, w, cx);
        })
        .unwrap();
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    let _ = std::fs::remove_dir_all(&dir);
}
