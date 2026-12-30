use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{AppContext, Bounds, VisualTestContext, WindowBounds, WindowOptions, point, size};
use wings_ui::scale::px as ui_px;

use crate::bootstrap::Quit;
use crate::window_bounds::{self, SavedWindowBounds, WindowMode};
use crate::workspace::draft_store::DraftStoreGlobal;

use super::*;

const SECOND_GATEWAY: &str = "https://other.example.test";

fn sample_bounds() -> SavedWindowBounds {
    SavedWindowBounds {
        mode: WindowMode::Windowed,
        x: 120.0,
        y: 90.0,
        width: 1100.0,
        height: 740.0,
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-tabs-close-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn online_client(url: &str, resume: Option<bool>) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut wire) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: url.into(),
        token: "synthetic-token".into(),
        profile: "default".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let roster = std::iter::from_fn(|| wire.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
        _ => None,
    });
    let agent = json!({
        "name": "default",
        "last_session": null,
        "canonical_session": null,
        "worker_session": null,
    });
    client.event(Event::Result {
        id: roster.unwrap(),
        result: Ok(json!({ "profiles": [agent] })),
    });
    client.resume_last_session = resume;
    while wire.try_recv().is_ok() {}
    (client, wire)
}

fn open_ws_window(
    cx: &mut TestAppContext,
    bounds: SavedWindowBounds,
    options: RuntimeOptions,
) -> WindowHandle<Ws> {
    let mut wopts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(ui_px(bounds.x), ui_px(bounds.y)),
            size(ui_px(bounds.width), ui_px(bounds.height)),
        ))),
        ..WindowOptions::default()
    };
    let opened: Rc<Cell<Option<WindowHandle<Ws>>>> = Rc::new(Cell::new(None));
    let slot = Rc::clone(&opened);
    cx.update(|cx| {
        window_bounds::place(&mut wopts, bounds, 0, cx);
        let task = cx.open_window(wopts, move |window, cx| {
            cx.new(move |cx| {
                let mut ws = Ws::from_loaded(
                    LoadedWorkspace::empty(None),
                    ConnectionMode::Connected,
                    options,
                    cx,
                );
                ws.window_bounds_settled = true;
                window_bounds::attach(&mut ws, Some(bounds), window, cx);
                ws
            })
        });
        cx.spawn(async move |_| {
            slot.set(Some(task.await.unwrap()));
        })
        .detach();
    });
    cx.run_until_parked();
    opened.get().unwrap()
}

fn clear_globals(cx: &mut TestAppContext) {
    cx.update(|cx| {
        for h in handles(cx) {
            let _ = h.update(cx, |_, w, _| w.remove_window());
        }
    });
    cx.run_until_parked();
    cx.update(|cx| {
        if cx.has_global::<WindowTabs>() {
            drop(cx.remove_global::<WindowTabs>());
        }
        if cx.has_global::<Pcg>() {
            drop(cx.remove_global::<Pcg>());
        }
        if cx.has_global::<DraftStoreGlobal>() {
            drop(cx.remove_global::<DraftStoreGlobal>());
        }
        crate::unsent_glue::reset_for_test(cx);
    });
}

fn close_and_quit_hooks(cx: &mut TestAppContext, win: WindowHandle<Ws>, via_should_close: bool) {
    if via_should_close {
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        assert!(vcx.simulate_close(), "on_window_should_close should allow");
        cx.run_until_parked();
        // A closing window may draw once more before the platform removes it.
        sync(cx, win);
        win.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
    } else {
        win.update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
            .unwrap();
        cx.run_until_parked();
    }
    // Mirrors main.rs on_window_closed (when empty) and on_app_quit, plus draft/unsent quit hooks.
    cx.update(|cx| {
        flush(cx);
        crate::unsent_glue::save(cx);
        crate::unsent_glue::finish_writes(cx);
    });
}

fn read_gateway(path: &Path, url: &str) -> Option<Vec<SavedWindow>> {
    tabs_file::load(path).remove(url)
}

/// Closing the last window through either `close_window` (titlebar X / CloseWindow)
/// or `on_window_should_close` (native X / Alt+F4) keeps tabs, order, pin, front tab,
/// unsent draft, and window bounds across a restart.
#[gpui::test]
fn closing_last_window_preserves_tabs_draft_pin_and_bounds_across_restart(cx: &mut TestAppContext) {
    for via_should_close in [false, true] {
        let label = if via_should_close {
            "native-x"
        } else {
            "close-btn"
        };
        install_test_guards();
        let dir = temp_dir(label);
        let tabs_path = dir.join("wings-tabs.json");
        let drafts_path = dir.join("wings-drafts.json");
        let unsent_dir = dir.join("wings-unsent");
        let bounds_path = dir.join("wings-window-bounds.json");
        let bounds = sample_bounds();

        let seed = Gateways::from([(GATEWAY.to_owned(), vec![saved(&["a", "b"], 1, &[0])])]);
        tabs_file::save(&tabs_path, &tabs_file::serialize(&seed)).unwrap();

        let options = RuntimeOptions {
            fixture_mode: false,
            ..RuntimeOptions::default()
        };
        let (client, _wire) = online_client(GATEWAY, Some(true));
        let closed_flushed = Arc::new(AtomicBool::new(false));
        let closed_flag = Arc::clone(&closed_flushed);
        cx.update(|cx| {
            register_globals(cx, options.clone(), None);
            cx.set_global(Pcg(client));
            cx.set_global(DraftStoreGlobal::for_path(drafts_path.clone()));
            crate::unsent_glue::start_at(unsent_dir.clone(), cx);
            use_file(&tabs_path, cx);
            cx.on_window_closed(move |cx, _| {
                if cx.windows().is_empty() {
                    flush(cx);
                    closed_flag.store(true, Ordering::SeqCst);
                }
            })
            .detach();
        });

        let win = open_ws_window(cx, bounds, options.clone());
        sync(cx, win);
        sync(cx, win);
        assert_eq!(strip(cx, win), ["a", "*b"], "{label}");

        // Add unsent text to the front stored chat "b" and flush into DraftStore.
        let b_view = cx.read_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter()
                .find(|t| t.chat.stored == "b")
                .unwrap()
                .view_id
        });
        win.update(cx, |ws, _, cx| {
            ws.set_live_draft_snapshot(Some(b_view), "draft on b".into(), cx);
            cx.update_global::<Pcg, _>(|g, _| {
                if let Some(t) = g.0.tabs.iter_mut().find(|t| t.view_id == b_view) {
                    t.draft = "draft on b".into();
                }
            });
        })
        .unwrap();
        cx.run_until_parked();

        // Add a third tab with an unsent new chat, then return focus to "b".
        act(cx, win, Act::NewTab);
        cx.update_global::<Pcg, _>(|g, _| g.0.draft = "fresh unsent note".into());
        sync(cx, win);
        let b_id = tab_id(cx, win, "b");
        act(cx, win, Act::SelectTab(b_id));
        sync(cx, win);
        assert_eq!(strip(cx, win), ["a", "*b", "new"], "{label}");

        let expected_key = cx.read_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter()
                .find(|t| t.chat.stored.is_empty())
                .unwrap()
                .draft_key
                .clone()
        });
        assert!(
            expected_key.starts_with("default:__new__:"),
            "{label}: {expected_key}"
        );

        // Save bounds via window_bounds::save_to as production flush_window_to does when un-isolated.
        window_bounds::save_to(&bounds_path, bounds).unwrap();
        close_and_quit_hooks(cx, win, via_should_close);
        assert!(
            closed_flushed.load(Ordering::SeqCst),
            "{label}: on_window_closed"
        );

        let on_disk = read_gateway(&tabs_path, GATEWAY).unwrap_or_default();
        assert_eq!(
            on_disk.len(),
            1,
            "{label}: expected 1 saved window, got {on_disk:?}"
        );
        let saved_win = &on_disk[0];
        let chats: Vec<&str> = saved_win.tabs.iter().map(|t| t.chat.as_str()).collect();
        assert_eq!(chats, ["a", "b", ""], "{label}");
        assert_eq!(saved_win.tabs[2].draft, expected_key, "{label}");
        assert_eq!(saved_win.pinned, vec![0], "{label}");
        assert_eq!(saved_win.front, Some(1), "{label}");
        assert_eq!(saved_win.bounds, Some(bounds), "{label}");

        // Restart cleanly from disk.
        clear_globals(cx);
        let (client2, _wire2) = online_client(GATEWAY, Some(true));
        let restored_bounds = window_bounds::load_from(&bounds_path).unwrap();
        cx.update(|cx| {
            register_globals(cx, options.clone(), None);
            cx.set_global(Pcg(client2));
            cx.set_global(DraftStoreGlobal::for_path(drafts_path.clone()));
            crate::unsent_glue::start_at(unsent_dir.clone(), cx);
            use_file(&tabs_path, cx);
        });
        let win2 = open_ws_window(cx, restored_bounds, options);
        sync(cx, win2);
        sync(cx, win2);
        assert_eq!(strip(cx, win2), ["a", "*b", "new"], "{label} after restart");
        let a_pinned = win2
            .read_with(cx, |ws, _| {
                let first = ws.shell.visual_tabs()[0];
                ws.shell.is_tab_pinned(first)
            })
            .unwrap();
        assert!(a_pinned, "{label}: tab a pinned after restart");
        let actual_bounds = win2
            .update(cx, |_, w, _| {
                SavedWindowBounds::from_valid_window_bounds(w.window_bounds())
            })
            .unwrap();
        assert_eq!(actual_bounds, Some(bounds), "{label}: bounds after restart");
        let b_draft = cx
            .read_global::<DraftStoreGlobal, _>(|g, _| g.store.get("default:b").map(str::to_owned));
        assert_eq!(
            b_draft.as_deref(),
            Some("draft on b"),
            "{label}: stored draft"
        );
        let new_key_after = cx.read_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter()
                .find(|t| t.chat.stored.is_empty())
                .map(|t| t.draft_key.clone())
        });
        assert_eq!(
            new_key_after.as_deref(),
            Some(expected_key.as_str()),
            "{label}: new draft key"
        );

        clear_globals(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Closing one window while another stays open drops the closed window and keeps the other.
#[gpui::test]
fn closing_one_window_while_another_stays_open_keeps_remaining(cx: &mut TestAppContext) {
    let windows = vec![saved(&["a", "b"], 0, &[0]), saved(&["c"], 0, &[])];
    let rig = launch(cx, "stay-open", windows, true);
    let path = rig.dir.join("wings-tabs.json");
    let second = others(cx, rig.main)[0];
    second
        .update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    sync(cx, rig.main);
    let on_disk = read_gateway(&path, GATEWAY).unwrap();
    assert_eq!(on_disk.len(), 1);
    let chats: Vec<&str> = on_disk[0].tabs.iter().map(|t| t.chat.as_str()).collect();
    assert_eq!(chats, ["a", "b"]);
    assert_eq!(on_disk[0].pinned, vec![0]);
    clear_globals(cx);
}

/// Quitting from the menu (`Quit` action -> `on_app_quit` -> `flush`) keeps every open window.
#[gpui::test]
fn quit_from_menu_keeps_tabs_of_all_windows(cx: &mut TestAppContext) {
    let windows = vec![saved(&["a", "b"], 1, &[0]), saved(&["c"], 0, &[])];
    let rig = launch(cx, "menu-quit", windows, true);
    let path = rig.dir.join("wings-tabs.json");
    cx.update(|cx| {
        crate::bootstrap::install_app_menus(cx);
        cx.on_app_quit(|cx| {
            flush(cx);
            async {}
        })
        .detach();
    });
    cx.update(|cx| cx.dispatch_action(&Quit));
    cx.run_until_parked();
    // TestPlatform::quit does not always fire on_app_quit synchronously, so invoke flush too.
    cx.update(flush);
    let on_disk = read_gateway(&path, GATEWAY).unwrap();
    assert_eq!(on_disk.len(), 2);

    // Update restart (`relaunchApp`) calls `prepare_exit` before `cx.restart()` fires `on_app_quit`.
    cx.update(|cx| {
        crate::bootstrap::prepare_exit(cx);
        flush(cx);
    });
    let after_restart_prep = read_gateway(&path, GATEWAY).unwrap();
    assert_eq!(after_restart_prep.len(), 2);
    clear_globals(cx);
}

/// Closing two windows one after the other keeps the last-closed window's tabs.
#[gpui::test]
fn two_windows_closed_in_sequence_keep_last_closed(cx: &mut TestAppContext) {
    let windows = vec![saved(&["a", "b"], 0, &[]), saved(&["c", "d"], 1, &[0])];
    let rig = launch(cx, "seq-close", windows, true);
    let path = rig.dir.join("wings-tabs.json");
    let second = others(cx, rig.main)[0];
    sync(cx, second);
    // Close the first window first; second stays and becomes the last window.
    rig.main
        .update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    sync(cx, second);
    // Now close the second (last) window.
    second
        .update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    cx.update(flush);
    let on_disk = read_gateway(&path, GATEWAY).unwrap();
    assert_eq!(on_disk.len(), 1);
    let chats: Vec<&str> = on_disk[0].tabs.iter().map(|t| t.chat.as_str()).collect();
    assert_eq!(chats, ["c", "d"]);
    assert_eq!(on_disk[0].pinned, vec![0]);
    assert_eq!(on_disk[0].front, Some(1));
    clear_globals(cx);
}

/// Closing while never connected, transiently disconnected (`Phase::Lost`), or explicitly
/// disconnected (`ws.disconnect`) must not overwrite an existing non-empty file with empty.
#[gpui::test]
fn closing_while_disconnected_does_not_wipe_saved_file(cx: &mut TestAppContext) {
    // 1. Never connected (startup while offline).
    install_test_guards();
    let dir = temp_dir("offline-never");
    let path = dir.join("wings-tabs.json");
    let seed = Gateways::from([(GATEWAY.to_owned(), vec![saved(&["a", "b"], 0, &[])])]);
    tabs_file::save(&path, &tabs_file::serialize(&seed)).unwrap();
    let options = RuntimeOptions {
        fixture_mode: false,
        ..RuntimeOptions::default()
    };
    let (tx, _rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        cx.set_global(Pcg(Client::new(tx)));
        use_file(&path, cx);
    });
    let win = open_ws_window(cx, sample_bounds(), options);
    sync(cx, win);
    win.update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    cx.update(flush);
    let on_disk = read_gateway(&path, GATEWAY).unwrap();
    assert_eq!(on_disk[0].tabs.len(), 2, "never-connected wiped file");
    clear_globals(cx);
    let _ = std::fs::remove_dir_all(&dir);

    // 2. Transient drop (Phase::Lost) while 3 tabs are open.
    let rig = launch(
        cx,
        "offline-lost",
        vec![saved(&["a", "b", "c"], 1, &[0])],
        true,
    );
    let path = rig.dir.join("wings-tabs.json");
    cx.update(flush);
    cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Disconnected("drop".into())));
    sync(cx, rig.main);
    rig.main
        .update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    cx.update(flush);
    let on_disk = read_gateway(&path, GATEWAY).unwrap();
    assert_eq!(on_disk[0].tabs.len(), 3, "Phase::Lost wiped file");
    clear_globals(cx);

    // 3. Explicit disconnect / sign-out before closing.
    let rig = launch(cx, "offline-disc", vec![saved(&["a", "b"], 0, &[])], true);
    let path = rig.dir.join("wings-tabs.json");
    cx.update(flush);
    rig.main.update(cx, |ws, _, cx| ws.disconnect(cx)).unwrap();
    cx.run_until_parked();
    rig.main
        .update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    cx.update(flush);
    let on_disk = read_gateway(&path, GATEWAY).unwrap();
    assert_eq!(on_disk[0].tabs.len(), 2, "explicit disconnect wiped file");
    clear_globals(cx);
}

/// Closing all tabs on purpose before closing the last window must not bring old tabs back.
#[gpui::test]
fn closing_all_tabs_on_purpose_does_not_restore_them(cx: &mut TestAppContext) {
    let rig = launch(cx, "close-all", vec![saved(&["a", "b"], 0, &[])], true);
    let path = rig.dir.join("wings-tabs.json");
    cx.update(flush);
    for chat in ["a", "b"] {
        let id = tab_id(cx, rig.main, chat);
        act(cx, rig.main, Act::CloseTab(id));
    }
    sync(cx, rig.main);
    assert_eq!(strip(cx, rig.main), ["*new"]);
    // Close immediately without waiting for the 400 ms debounce timer.
    rig.main
        .update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    cx.update(flush);
    assert!(
        read_gateway(&path, GATEWAY).is_none(),
        "old tabs must not remain after closing all tabs"
    );
    clear_globals(cx);
    // Restarting from that file opens only a fresh empty chat.
    let (client2, _wire2) = online_client(GATEWAY, Some(true));
    let options = RuntimeOptions {
        fixture_mode: false,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        cx.set_global(Pcg(client2));
        use_file(&path, cx);
    });
    let win2 = open_ws_window(cx, sample_bounds(), options);
    sync(cx, win2);
    sync(cx, win2);
    assert_eq!(strip(cx, win2), ["*new"]);
    clear_globals(cx);
}

/// Opening a new window while the process still runs after the last one closed keeps tabs and pins.
#[gpui::test]
fn reopening_window_after_last_closed_keeps_tabs_and_pins(cx: &mut TestAppContext) {
    // Pin index 2 ("c") so restoring pins visibly moves "c" to the front of the strip.
    let rig = launch(
        cx,
        "reopen-win",
        vec![saved(&["a", "b", "c"], 1, &[2])],
        true,
    );
    let path = rig.dir.join("wings-tabs.json");
    sync(cx, rig.main);
    let shown = strip(cx, rig.main);
    assert_eq!(shown, ["c", "a", "*b"]);
    cx.update(flush);
    let before = read_gateway(&path, GATEWAY).unwrap();

    rig.main
        .update(cx, |_, w, cx| w.defer(cx, window_closing))
        .unwrap();
    cx.run_until_parked();
    // A dying window redrawing once more must not re-register itself.
    sync(cx, rig.main);
    rig.main.update(cx, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    cx.update(flush);
    assert_eq!(read_gateway(&path, GATEWAY).as_ref(), Some(&before));

    let again = cx.add_window(|_, cx| {
        let options = RuntimeOptions {
            fixture_mode: false,
            ..RuntimeOptions::default()
        };
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            options,
            cx,
        )
    });
    sync(cx, again);
    sync(cx, again);
    assert_eq!(strip(cx, again), shown);
    let first_pinned = again
        .read_with(cx, |ws, _| {
            ws.shell.is_tab_pinned(ws.shell.visual_tabs()[0])
        })
        .unwrap();
    assert!(first_pinned, "pinned tab c must remain pinned after reopen");
    let now = cx.update(saved_now).remove(GATEWAY).unwrap();
    assert_eq!(now.len(), 1);
    assert_eq!(now[0].pinned, before[0].pinned);
    assert_eq!(now[0].front, before[0].front);
    clear_globals(cx);
}

/// Switching gateways preserves the first gateway's tabs; disconnecting and reconnecting
/// to the same gateway in the same process must not overwrite its saved tabs with empty,
/// and once the gateway is ready again its tabs come back.
#[gpui::test]
fn disconnect_reconnect_same_gateway_and_switch_preserve_tabs(cx: &mut TestAppContext) {
    let rig = launch(cx, "disc-reconn", vec![saved(&["a", "b"], 0, &[0])], true);
    let path = rig.dir.join("wings-tabs.json");
    cx.update(flush);

    // Explicit disconnect (sign-out / Disconnect button), then reconnect to the same gateway
    // before resume_last_session and the agent roster arrive.
    rig.main.update(cx, |ws, _, cx| ws.disconnect(cx)).unwrap();
    cx.run_until_parked();
    let (tx, mut wire) = unbounded_channel();
    cx.update(|cx| {
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: GATEWAY.into(),
            token: "synthetic-token".into(),
            profile: "default".into(),
            ..Connection::default()
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        cx.set_global(Pcg(client));
    });
    sync(cx, rig.main);
    cx.update(flush);
    let on_disk = read_gateway(&path, GATEWAY).unwrap_or_default();
    assert_eq!(
        on_disk.len(),
        1,
        "reconnecting to same gateway before ready wiped saved tabs"
    );
    assert_eq!(on_disk[0].tabs.len(), 2);

    // Once the roster and resume preference arrive, the saved tabs are restored.
    let roster = std::iter::from_fn(|| wire.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
        _ => None,
    });
    let agent = json!({
        "name": "default",
        "last_session": null,
        "canonical_session": null,
        "worker_session": null,
    });
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.event(Event::Result {
            id: roster.unwrap(),
            result: Ok(json!({ "profiles": [agent] })),
        });
        g.0.resume_last_session = Some(true);
    });
    sync(cx, rig.main);
    sync(cx, rig.main);
    let restored: Vec<String> = strip(cx, rig.main);
    assert!(restored.iter().any(|t| t == "a"), "restored={restored:?}");
    assert!(
        restored.iter().any(|t| t == "b" || t == "*b"),
        "restored={restored:?}"
    );
    cx.update(flush);
    let on_disk = read_gateway(&path, GATEWAY).unwrap_or_default();
    assert_eq!(on_disk[0].tabs.len(), 2);

    // Switching to a second gateway leaves the first gateway's entry intact.
    let (other_client, _wire) = online_client(SECOND_GATEWAY, Some(true));
    cx.update(|cx| cx.set_global(Pcg(other_client)));
    sync(cx, rig.main);
    cx.update(flush);
    let first_still = read_gateway(&path, GATEWAY).unwrap_or_default();
    assert_eq!(first_still.len(), 1);
    assert_eq!(first_still[0].tabs.len(), 2);
    clear_globals(cx);
}

/// Closing one of two windows after an explicit disconnect must not overwrite the
/// disconnected gateway's saved tabs with an empty window.
#[gpui::test]
fn closing_window_while_disconnected_with_sibling_keeps_saved_file(cx: &mut TestAppContext) {
    let rig = launch(cx, "disc-two", vec![saved(&["a", "b"], 0, &[])], true);
    let path = rig.dir.join("wings-tabs.json");
    cx.update(flush);
    rig.main.update(cx, |ws, _, cx| ws.disconnect(cx)).unwrap();
    cx.run_until_parked();
    let second = cx.add_window(|_, cx| {
        let options = RuntimeOptions {
            fixture_mode: false,
            ..RuntimeOptions::default()
        };
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Disconnected,
            options,
            cx,
        )
    });
    sync(cx, second);
    rig.main
        .update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    cx.update(flush);
    let on_disk = read_gateway(&path, GATEWAY).unwrap_or_default();
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0].tabs.len(), 2);
    clear_globals(cx);
}

/// When `should_close_window` declines (the same gate used by close-to-tray and active-work
/// prompts), `close_window` does not run `window_closing`, leaving the window and tabs intact.
#[gpui::test]
fn declined_close_leaves_window_and_saved_tabs_intact(cx: &mut TestAppContext) {
    let rig = launch(cx, "declined-close", vec![saved(&["a", "b"], 0, &[])], true);
    let path = rig.dir.join("wings-tabs.json");
    cx.update(|cx| {
        flush(cx);
        crate::bootstrap::quit_guard_glue::set_allow_test_prompt(true, cx);
    });
    busy(cx, &["a"]);
    rig.main
        .update(cx, |_, w, cx| w.defer(cx, window_bounds::close_window))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| handles(cx).len()), 1);
    assert_eq!(cx.update(|cx| global(cx).windows.len()), 1);
    let on_disk = read_gateway(&path, GATEWAY).unwrap_or_default();
    assert_eq!(on_disk[0].tabs.len(), 2);
    clear_globals(cx);
}

/// Update restart checkpoint writes every tab of every window once, synchronously,
/// including after a transient gateway disconnect, without duplicating on quit flush,
/// and without overwriting saved tabs after an explicit disconnect.
#[gpui::test]
fn update_checkpoint_writes_every_window_tab_once_including_when_disconnected(
    cx: &mut TestAppContext,
) {
    let rig = launch(
        cx,
        "upd-ckpt-disc",
        vec![saved(&["a", "b"], 0, &[0]), saved(&["c"], 0, &[])],
        true,
    );
    let second = others(cx, rig.main)[0];
    let path = rig.dir.join("wings-tabs.json");
    cx.update(flush);

    // Add a new tab without flushing yet (only debounced in memory).
    cx.update_global::<Pcg, _>(|g, _| g.0.open_session("d"));
    sync(cx, rig.main);
    sync(cx, second);
    let before: Vec<Vec<String>> = read_gateway(&path, GATEWAY)
        .unwrap_or_default()
        .into_iter()
        .map(|w| w.tabs.into_iter().map(|t| t.chat).collect())
        .collect();
    assert_eq!(before, vec![vec!["a", "b"], vec!["c"]]);

    // Transient gateway disconnect before clicking Restart to update.
    cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Disconnected("drop".into())));
    sync(cx, rig.main);
    sync(cx, second);

    cx.update(|cx| crate::self_update::checkpoint_for_test(cx).unwrap());
    let after: Vec<Vec<String>> = read_gateway(&path, GATEWAY)
        .unwrap_or_default()
        .into_iter()
        .map(|w| w.tabs.into_iter().map(|t| t.chat).collect())
        .collect();
    let expected = vec![vec!["a", "b", "d"], vec!["c"]];
    assert_eq!(
        after, expected,
        "checkpoint must flush every tab of every window immediately even when disconnected"
    );

    // Subsequent quit flush must be a no-op (written once, no duplicate).
    assert!(cx.update(to_write).is_none(), "quit flush would rewrite");
    cx.update(flush);

    // Explicit disconnect (resume_last_session = None) + checkpoint + quit_app must not wipe saved tabs.
    rig.main.update(cx, |ws, _, cx| ws.disconnect(cx)).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        cx.on_app_quit(|cx| {
            flush(cx);
            async {}
        })
        .detach();
        crate::self_update::checkpoint_for_test(cx).unwrap();
        crate::bootstrap::quit_app(cx);
    });
    cx.run_until_parked();
    let kept: Vec<Vec<String>> = read_gateway(&path, GATEWAY)
        .unwrap_or_default()
        .into_iter()
        .map(|w| w.tabs.into_iter().map(|t| t.chat).collect())
        .collect();
    assert_eq!(kept, expected);
    clear_globals(cx);
}
