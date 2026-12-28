//! Exhaustive route & edge-case coverage for closing and reopening shared tabs.
use super::close_tests::{
    close_all, close_via_action, draft_text, last_text, no_long_or_session_io, reset_windows,
    send_delta,
};
use super::*;
use crate::secret_prompt_modal::close_tab as close_modal;
use wings_shell::model::ShellAction;
use wings_sidebar::model::SidebarAction;

fn has_view(cx: &TestAppContext, win: Win, view: u64) -> bool {
    win.read_with(cx, |ws, _| {
        ws.live.tab_view_ids.values().any(|&v| v == view)
    })
    .unwrap()
}

fn type_draft(cx: &mut TestAppContext, win: Win, text: &str) {
    let mut v = activate(cx, win);
    let inp = win
        .read_with(cx, |ws, _| ws.composer_input.clone())
        .unwrap();
    v.update(|w, cx| inp.read(cx).focus_handle(cx).focus(w, cx));
    v.run_until_parked();
    v.simulate_input(text);
    v.run_until_parked();
}

#[gpui::test]
fn keyboard_shortcut_and_menu_close_and_reopen_shared_tab(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    let _ = activate(cx, a);
    let _ = take(&mut rig.wire, "before shortcut close");

    // view.closeTab (used by keyboard shortcut and File > Close menu bar item).
    a.update(cx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "view.closeTab", w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    no_long_or_session_io(&mut rig.wire, "shortcut close A");
    assert_eq!(inspect(cx, a, "A after view.closeTab"), [true, false]);
    assert_eq!(session(cx, a), "tiny");
    assert_eq!(session(cx, b), "long");
    assert!(has_tab(cx, b, LONG));

    // view.reopenTab (used by keyboard shortcut and File > Reopen Closed Tab menu bar item).
    let _ = take(&mut rig.wire, "before shortcut reopen");
    a.update(cx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "view.reopenTab", w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    no_long_or_session_io(&mut rig.wire, "shortcut reopen A");
    assert_eq!(inspect(cx, a, "A after view.reopenTab"), [true, true]);
    assert_eq!(session(cx, a), "long");
    close_via_action(cx, b, ShellAction::NewTab);
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));
}

#[gpui::test]
fn platform_click_tab_list_and_context_menu_close_shared_tab(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    let _ = take(&mut rig.wire, "before platform click");

    // 1. Platform-click (Cmd-click) on tab pill in A.
    {
        let mut v = activate(cx, a);
        let p = v.debug_bounds(LONG).expect(LONG).center();
        let cmd = Modifiers {
            platform: true,
            ..Default::default()
        };
        v.simulate_mouse_down(p, MouseButton::Left, cmd);
        v.simulate_mouse_up(p, MouseButton::Left, cmd);
        v.run_until_parked();
    }
    no_long_or_session_io(&mut rig.wire, "platform click A");
    assert_eq!(inspect(cx, a, "A after platform click"), [true, false]);
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));

    // 2. Reopen, then close via tab-list popover X button.
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    assert_eq!(inspect(cx, a, "A reopened for list"), [true, true]);
    let _ = take(&mut rig.wire, "before tab list close");
    close_via_action(cx, a, ShellAction::ToggleTabList);
    {
        let mut v = activate(cx, a);
        let row = v
            .debug_bounds("portal-tab-list-long")
            .expect("tab list row")
            .center();
        v.simulate_mouse_move(row, None, Modifiers::none());
        v.run_until_parked();
        click(&mut v, "portal-tab-list-close-long");
    }
    close_via_action(cx, a, ShellAction::ToggleTabList);
    no_long_or_session_io(&mut rig.wire, "tab list close A");
    assert_eq!(inspect(cx, a, "A after tab list close"), [true, false]);
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));

    // 3. Reopen, then close via tab context menu Close row.
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    let _ = take(&mut rig.wire, "before ctx close");
    close_via_action(cx, a, ShellAction::OpenTabMenu("long".into(), None));
    click(&mut activate(cx, a), "portal-tab-ctx-close");
    no_long_or_session_io(&mut rig.wire, "ctx close A");
    assert_eq!(inspect(cx, a, "A after ctx close"), [true, false]);
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));

    // 4. Reopen, then Close All via tab context menu (shell_links -> close_all_tabs).
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    let _ = take(&mut rig.wire, "before ctx close all");
    close_via_action(cx, a, ShellAction::OpenTabMenu("tiny".into(), None));
    click(&mut activate(cx, a), "portal-tab-ctx-close-all");
    assert_detached(&mut rig.wire, "ctx close all A", "tiny", "sub-tiny");
    assert_eq!(inspect(cx, a, "A after ctx close all"), [false, false]);
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));

    // ReopenClosedTab in A after Close All brings Long back without stealing it from B.
    let _ = take(&mut rig.wire, "before reopen after close all");
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    no_long_or_session_io(&mut rig.wire, "reopen after close all");
    assert!(tab_ids(cx, a).iter().any(|id| id == "long"));
    close_via_action(cx, b, ShellAction::NewTab);
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));
}

#[gpui::test]
fn tab_list_close_all_keeps_shared_tab_in_other_window(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    let _ = take(&mut rig.wire, "before list close all");
    close_via_action(cx, a, ShellAction::ToggleTabList);
    click(&mut activate(cx, a), "portal-tab-list-close-all");
    assert_detached(&mut rig.wire, "list close all A", "tiny", "sub-tiny");
    assert_eq!(inspect(cx, a, "A after list close all"), [false, false]);
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));
}

#[gpui::test]
fn close_working_modal_confirm_after_sharing_releases_locally(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    cx.update(|cx| {
        let chat = &mut cx.global_mut::<Pcg>().0.tabs[1].chat;
        chat.push("user", "Prompt".into());
        chat.busy = true;
    });
    send_delta(&rig, cx, "rt-long", "alpha-");
    // Close while A is the sole holder -> modal asks.
    close_via_action(cx, a, ShellAction::CloseTab("long".into()));
    assert_eq!(
        a.read_with(cx, |ws, _| close_modal::asked(ws)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>())
            .unwrap(),
        vec!["long".to_owned()]
    );
    // Share Long into B while the modal is open (e.g. from another window or IPC route).
    a.update(cx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::OpenSessionInNewWindow("long".into()), w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let b = rig.other(cx);
    let _ = take(&mut rig.wire, "before modal confirm");
    a.update(cx, |ws, w, cx| {
        crate::tab_actions::close_working_tab(ws, ("long".into(), "Long".into()), w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    no_long_or_session_io(&mut rig.wire, "modal confirm after share");
    assert_eq!(inspect(cx, a, "A after modal confirm"), [true, false]);
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));
    send_delta(&rig, cx, "rt-long", "beta");
    assert!(last_text(cx, b).contains("alpha-beta"));

    // B is now the last holder -> closing prompts and confirming detaches.
    close_via_action(cx, b, ShellAction::CloseTab("long".into()));
    assert_eq!(
        b.read_with(cx, |ws, _| close_modal::asked(ws).len())
            .unwrap(),
        1
    );
    let _ = take(&mut rig.wire, "before last confirm");
    b.update(cx, |ws, w, cx| {
        crate::tab_actions::close_working_tab(ws, ("long".into(), "Long".into()), w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_detached(&mut rig.wire, "last confirm B", "long", "sub-long");
}

#[gpui::test]
fn closing_inactive_tab_while_viewing_clean_shared_tab_keeps_peer_draft(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    quote(cx, b, 48, "keep-b");
    let long_draft = |cx: &TestAppContext| {
        cx.read(|cx| {
            cx.global::<Pcg>()
                .0
                .tabs
                .iter()
                .find(|t| t.owns_session("long"))
                .unwrap()
                .draft
                .clone()
        })
    };
    assert_eq!(draft_text(cx, a), "");
    assert_eq!(long_draft(cx), "keep-b");

    // Closing inactive Tiny in A while A displays clean shared Long must not wipe B's draft.
    close_via_action(cx, a, ShellAction::CloseTab("tiny".into()));
    assert_eq!(
        long_draft(cx),
        "keep-b",
        "closing inactive Tiny in clean A wiped B's shared draft"
    );

    // ReopenClosedTab in A while viewing clean shared Long must also preserve B's draft.
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    assert_eq!(
        long_draft(cx),
        "keep-b",
        "reopening Tiny while A showed clean shared Long wiped B's shared draft"
    );

    // When A actually edits the shared tab, closing Long in A flushes A's edit.
    click(&mut activate(cx, a), LONG);
    type_draft(cx, a, "edited-a");
    close_via_action(cx, a, ShellAction::CloseTab("long".into()));
    let draft = cx.read(|cx| {
        cx.global::<Pcg>()
            .0
            .tabs
            .iter()
            .find(|t| t.owns_session("long"))
            .unwrap()
            .draft
            .clone()
    });
    assert!(draft.contains("edited-a"), "dirty A edit lost: {draft:?}");
}

#[gpui::test]
fn reopen_via_sidebar_pinned_close_all_and_after_both_close(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);

    // Close Long in A, then reopen via sidebar SelectSession -> B keeps Long.
    close_tab(cx, a, LONG, "portal-tab-close-long");
    assert_eq!(inspect(cx, a, "A closed before sidebar"), [true, false]);
    a.update(cx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectSession("long".into()), w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(inspect(cx, a, "A reopened via sidebar"), [true, true]);
    close_via_action(cx, b, ShellAction::NewTab);
    assert!(
        tab_ids(cx, b).iter().any(|id| id == "long"),
        "sidebar reopen in A stole Long from B: {:?}",
        tab_ids(cx, b)
    );

    // Close Long in A, then Open in New Window again -> focuses B (no 3rd window).
    close_tab(cx, a, LONG, "portal-tab-close-long");
    let _ = activate(cx, a);
    a.update(cx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::OpenSessionInNewWindow("long".into()), w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| handles(cx)).len(), 2);
    assert!(V::from_window(b.into(), cx).update(|w, _| w.is_window_active()));
    assert_eq!(session(cx, b), "long");

    // Reopen via OpenSessionInNewTab -> still keeps Long in B.
    let _ = activate(cx, a);
    a.update(cx, |ws, w, cx| {
        ws.handle_sidebar_action(SidebarAction::OpenSessionInNewTab("long".into()), w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(tab_ids(cx, a).iter().any(|id| id == "long"));
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));

    // Pinned shared Long survives Close All in A while Tiny detaches.
    a.update(cx, |ws, _, _| {
        ws.shell.pinned_tab_ids.insert("long".into());
    })
    .unwrap();
    let _ = take(&mut rig.wire, "before pinned close all");
    close_all(cx, a);
    assert_detached(&mut rig.wire, "pinned close all", "tiny", "sub-tiny");
    assert!(tab_ids(cx, a).iter().any(|id| id == "long"));
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));

    // Unpin, close in A (release), then close in B (last holder detaches), then A reopens via resume.
    a.update(cx, |ws, _, _| {
        ws.shell.pinned_tab_ids.remove("long");
    })
    .unwrap();
    let _ = take(&mut rig.wire, "before both close A");
    close_via_action(cx, a, ShellAction::CloseTab("long".into()));
    no_long_or_session_io(&mut rig.wire, "both close A");
    let _ = take(&mut rig.wire, "before both close B");
    close_via_action(cx, b, ShellAction::CloseTab("long".into()));
    assert_detached(&mut rig.wire, "both close B", "long", "sub-long");
    let _ = take(&mut rig.wire, "before reopen after both closed");
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    let calls = take(&mut rig.wire, "reopen after both closed");
    assert!(
        calls
            .iter()
            .any(|(_, m, p)| m == "session.resume" && p["session_id"] == "long"),
        "expected session.resume after both holders closed, got {calls:?}"
    );
}

#[gpui::test]
fn reopen_colliding_id_default_tab_while_peer_long_stays_open(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    // Open a peer-machine chat with the same stored id "long" (view 2, tab_id "view-2").
    let key = wings_protocol::remote_owner::encode("offshore", "default");
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let account = Connection {
            url: "http://localhost:0".into(),
            ..Default::default()
        };
        wings_protocol::remote_owner::register(&key, &account);
        assert!(c.open_remote_session(&key, account, "long"));
        c.select(1);
    });
    let Command::Fork { slot, mut commands } = rig.wire.try_recv().unwrap() else {
        panic!("expected fork")
    };
    let _ = commands.try_recv();
    let peer = |event| Event::Agent {
        slot,
        event: Box::new(event),
    };
    rig.send(
        cx,
        [
            peer(Event::Connecting("http://localhost:0".into())),
            peer(Event::Connected),
        ],
    );
    let resumes: Vec<_> = take(&mut commands, "peer resume")
        .into_iter()
        .filter(|(_, m, _)| m == "session.resume")
        .collect();
    let mut data = snapshot("long", "peer-sub");
    data["session_id"] = json!("rt-peer");
    rig.send(
        cx,
        [peer(Event::Result {
            id: resumes[0].0,
            result: Ok(data),
        })],
    );

    // Share default Long (view 1) into B while peer Long (view 2) stays in A.
    let b = rig.open(cx, true);
    assert!(has_view(cx, b, 1));
    assert!(has_view(cx, a, 1) && has_view(cx, a, 2));

    // Close default Long (view 1, tab_id "long") in A; peer view 2 is promoted to tab_id "long".
    close_via_action(cx, a, ShellAction::CloseTab("long".into()));
    assert!(!has_view(cx, a, 1));
    assert_eq!(
        a.read_with(cx, |ws, _| ws.live.tab_view_ids.get("long").copied())
            .unwrap(),
        Some(2),
        "expected peer view 2 to take tab_id 'long' after view 1 closed"
    );

    // ReopenClosedTab in A must restore default view 1, not jump to peer view 2.
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    assert!(has_view(cx, a, 1), "default view 1 was not restored in A");
    assert!(has_view(cx, a, 2), "peer view 2 was lost in A");
    close_via_action(cx, b, ShellAction::NewTab);
    assert!(has_view(cx, b, 1), "default view 1 was stolen from B");
}

#[gpui::test]
fn open_pins_source_immediately_and_window_close_after_tab_close(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    click(&mut activate(cx, a), TINY);
    assert!(
        !a.read_with(cx, |ws, _| ws.live.multi_window_pinned)
            .unwrap()
    );
    let b = rig.open(cx, true);
    assert!(
        a.read_with(cx, |ws, _| ws.live.multi_window_pinned)
            .unwrap(),
        "source window A must be pinned immediately after Open in New Window"
    );
    close_via_action(cx, b, ShellAction::NewTab);
    noop_pump(&rig, cx);
    assert_eq!(session(cx, a), "tiny");

    // Closing Long tab in A then closing window B detaches Long (last holder).
    close_via_action(cx, a, ShellAction::CloseTab("long".into()));
    let _ = take(&mut rig.wire, "before close B window");
    close_win(cx, b);
    assert_detached(
        &mut rig.wire,
        "close B window after A tab close",
        "long",
        "sub-long",
    );
    close_win(cx, a);
    cx.update(|cx| {
        cx.remove_global::<Pcg>();
        cx.remove_global::<super::super::WindowTabs>();
    });

    // Archive last tab in both windows closes Long everywhere.
    let rig = Rig::with_tabs(cx, &["long"]);
    let a = rig.a;
    let b = {
        open_row(&mut activate(cx, a), true);
        rig.other(cx)
    };
    a.update(cx, |ws, _, cx| {
        ws.apply_live_session_delete("default", "long", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!tab_ids(cx, a).iter().any(|id| id == "long"));
    assert!(!tab_ids(cx, b).iter().any(|id| id == "long"));
    reset_windows(cx, a, b);

    // Busy tab whose window A closed its tab stays open (handed back to A) if window B closes.
    let mut rig = Rig::new(cx);
    let a = rig.a;
    cx.update(|cx| {
        let chat = &mut cx.global_mut::<Pcg>().0.tabs[1].chat;
        chat.push("user", "Prompt".into());
        chat.busy = true;
    });
    let b = rig.open(cx, true);
    send_delta(&rig, cx, "rt-long", "keep-");
    close_via_action(cx, a, ShellAction::CloseTab("long".into()));
    let _ = take(&mut rig.wire, "before busy window B close");
    close_win(cx, b);
    no_long_or_session_io(&mut rig.wire, "busy window B close");
    send_delta(&rig, cx, "rt-long", "alive");
    assert!(cx.read(|cx| {
        cx.global::<Pcg>()
            .0
            .tabs
            .iter()
            .any(|t| t.owns_session("long"))
    }));
}
