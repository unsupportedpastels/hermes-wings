//! What keys do while a page is still loading, and what one long press does.
use super::*;

/// `Rig::open` with its reply running, and one page being loaded.
fn loading(cx: &mut TestAppContext, open: fn(&mut Rig)) -> Rig {
    let mut rig = Rig::open(cx);
    open(&mut rig);
    assert!(!rig.nav().is_native());
    rig
}

#[gpui::test]
fn the_window_keeps_the_keyboard_until_the_page_is_ready(cx: &mut TestAppContext) {
    for (what, _, open) in WAYS {
        let mut rig = loading(cx, *open);
        assert_eq!(rig.fr.focus_name(), "root", "{what}");
        // Nothing typed meanwhile gets into the message box behind the page.
        rig.fr.key("z");
        assert_eq!(rig.fr.focus_name(), "root", "{what}");
        // The window leaves every page, as the page itself would.
        rig.escape(5);
        rig.assert_back(what);
    }
    let mut rig = loading(cx, |r| click(r, "portal-nav-item-library"));
    rig.fr.key("z");
    rig.ready();
    // Loaded again, as after its process ended.
    rig.fr.with(|ws, _, cx| {
        let _ = ws
            .secondary
            .with_host_mut(cx, |host| host.load_url("http://127.0.0.1:9/"));
        cx.notify();
    });
    assert_eq!(rig.fr.focus_name(), "root");
    rig.ready();
    rig.escape(2);
    rig.assert_back("loaded twice");
}

#[gpui::test]
fn a_page_ready_behind_another_window_waits_for_its_own(cx: &mut TestAppContext) {
    let mut rig = loading(cx, |r| r.fr.key("secondary-,"));
    let other = cx.open_window(size(px(900.0), px(700.0)), |_, cx| {
        let empty = LoadedWorkspace::empty(None);
        Ws::from_loaded(
            empty,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut second = VisualTestContext::from_window(other.into(), cx);
    let mut front = |rig: &mut Rig, second_in_front: bool| {
        if second_in_front {
            other
                .update(&mut second, |ws, w, cx| {
                    w.activate_window();
                    ws.focus_composer(w, cx);
                })
                .unwrap();
        } else {
            rig.fr.with(|_, w, _| w.activate_window());
        }
        rig.fr.vcx.run_until_parked();
    };
    front(&mut rig, true);
    rig.message(READY);
    assert_eq!(rig.fr.focus_name(), "root", "nothing moves behind");
    front(&mut rig, false);
    assert!(rig.page_has_keyboard(), "{}", rig.fr.focus_name());
}

#[gpui::test]
fn one_press_of_escape_leaves_the_page_however_long_it_is(cx: &mut TestAppContext) {
    for (mac, ready) in [(true, true), (true, false), (false, true), (false, false)] {
        let what = format!("mac: {mac}, page ready: {ready}");
        let mut rig = loading(cx, |r| r.fr.key("secondary-,"));
        rig.mac = mac;
        if ready {
            rig.ready();
            // The page has the first key down; the window hears the repeats and the release.
            rig.message(LEAVE);
        } else {
            rig.key_event("escape", false);
        }
        assert_eq!(rig.nav(), Nav::Chats, "{what}");
        for _ in 0..20 {
            rig.key_event("escape", true);
        }
        assert_eq!(rig.stops(), 0, "{what}: the same press");
        assert_eq!(rig.fr.focus_name(), "composer", "{what}");
        rig.key_up("escape");

        // A new press is the chat's, at once and only once.
        rig.key_event("escape", false);
        assert_eq!(rig.stops(), 1, "{what}: a new press");
        for _ in 0..5 {
            rig.key_event("escape", true);
        }
        rig.key_up("escape");
        assert_eq!(rig.stops(), 0, "{what}: its repeats");
    }
}

#[gpui::test]
fn cache_report_allows_the_panel_shortcut_but_owns_one_whole_escape_press(cx: &mut TestAppContext) {
    for mac in [false, true] {
        let mut rig = Rig::open(cx);
        rig.mac = mac;
        rig.fr.with(|ws, _, cx| {
            ws.shell.hidden_items.clear();
            ws.shell.status_bar.prompt_cache_label = Some("Cache cold".into());
            ws.shell.status_bar.cache_miss = Some(Default::default());
            cx.notify();
        });
        click(&mut rig, "portal-status-bar-prompt-cache");
        assert!(rig.fr.vcx.debug_bounds("prompt-cache-miss-scope").is_some());
        let before = rig.fr.with(|ws, _, _| ws.shell.overview_open);
        rig.fr.key("secondary-j");
        rig.fr
            .with(|ws, _, _| assert_ne!(ws.shell.overview_open, before));
        assert!(rig.fr.vcx.debug_bounds("chip-menu").is_some());
        rig.escape(5);
        assert!(rig.fr.vcx.debug_bounds("chip-menu").is_none());
        assert_eq!(rig.stops(), 0);
        rig.escape(1);
        assert_eq!(rig.stops(), 1);
    }
}
