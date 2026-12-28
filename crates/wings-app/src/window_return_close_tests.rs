//! Shared-tab close, reopen, archive/delete, and repeat-open focus tests.
use super::*;
use crate::secret_prompt_modal::close_tab as close_modal;
use gpui::{MouseDownEvent, MouseUpEvent};
use std::time::Duration;
use wings_shell::model::ShellAction;

pub(super) fn last_text(cx: &TestAppContext, win: Win) -> String {
    win.read_with(cx, |ws, _| {
        ws.workspace
            .transcript
            .messages
            .last()
            .map(|m| m.content.to_string())
            .unwrap_or_default()
    })
    .unwrap()
}

pub(super) fn send_delta(rig: &Rig, cx: &mut TestAppContext, session_id: &str, text: &str) {
    rig.send(
        cx,
        [Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "message.delta",
                "session_id": session_id,
                "payload": {"text": text}
            }),
        }],
    );
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
}

pub(super) fn no_long_or_session_io(wire: &mut Wire, stage: &str) {
    let calls = take(wire, stage);
    let bad: Vec<_> = calls
        .iter()
        .filter(|(_, m, p)| {
            SESSION_LIFECYCLE.contains(&m.as_str())
                || m.starts_with("prompt.")
                || matches!(
                    m.as_str(),
                    "session.interrupt" | "session.close" | "session.delete" | "session.archive"
                )
                || (p["session_id"] == "rt-long"
                    && !matches!(
                        m.as_str(),
                        "session.context_breakdown" | "session.control.read" | "subagent.list"
                    ))
        })
        .collect();
    assert!(
        bad.is_empty(),
        "unexpected RPC for long/session at {stage}: {bad:?}"
    );
}

fn select_word(cx: &mut TestAppContext, win: Win, needle: &str) -> String {
    let mut v = activate(cx, win);
    let bounds = win
        .read_with(&v, |ws, _| {
            let view = ws.transcript_scroll.bounds();
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, text, b)| text.contains(needle) && view.contains(&b.center()))
                .unwrap_or_else(|| panic!("missing visible block containing {needle:?}"))
                .2
        })
        .unwrap();
    let position = point(bounds.left() + px(2.), bounds.center().y);
    let modifiers = Modifiers::default();
    v.simulate_mouse_move(position, None, modifiers);
    v.simulate_event(MouseDownEvent {
        position,
        button: MouseButton::Left,
        modifiers,
        click_count: 2,
        first_mouse: false,
    });
    v.simulate_event(MouseUpEvent {
        position,
        button: MouseButton::Left,
        modifiers,
        click_count: 2,
    });
    v.run_until_parked();
    let picked = selected(cx, win);
    assert!(
        !picked.is_empty(),
        "expected non-empty selection for {needle}"
    );
    picked
}

fn selected(cx: &TestAppContext, win: Win) -> String {
    win.read_with(cx, |ws, _| {
        let tr = &ws.workspace.transcript;
        tr.selection.selected_text(&tr.messages)
    })
    .unwrap()
}

fn offset_y(cx: &TestAppContext, win: Win) -> gpui::Pixels {
    win.read_with(cx, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap()
}

pub(super) fn draft_text(cx: &TestAppContext, win: Win) -> String {
    win.read_with(cx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
        .unwrap()
}

fn pending_row(cx: &TestAppContext, win: Win) -> Option<u64> {
    win.read_with(cx, |ws, _| {
        ws.workspace
            .composer
            .pending_reply
            .as_ref()
            .and_then(|r| r.row_id)
    })
    .unwrap()
}

pub(super) fn close_via_action(cx: &mut TestAppContext, win: Win, action: ShellAction) {
    win.update(cx, |ws, w, cx| ws.handle_shell_action(action, w, cx))
        .unwrap();
    cx.run_until_parked();
}

pub(super) fn close_all(cx: &mut TestAppContext, win: Win) {
    win.update(cx, crate::tab_actions::close_all_tabs).unwrap();
    cx.run_until_parked();
}

pub(super) fn reset_windows(cx: &mut TestAppContext, a: Win, b: Win) {
    close_win(cx, b);
    close_win(cx, a);
    cx.update(|cx| {
        if cx.has_global::<super::super::WindowTabs>() {
            cx.remove_global::<super::super::WindowTabs>();
        }
    });
}

#[gpui::test]
fn close_tab_in_a_keeps_b_and_state(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    let y_b = scroll(cx, b);
    quote(cx, b, 48, "keep-b");
    let sel_b = select_word(cx, b, "long harbor");
    assert_eq!(selected(cx, b), sel_b);
    b.update(cx, |ws, _, _| ws.workspace.composer.voice_active = true)
        .unwrap();
    let _ = take(&mut rig.wire, "before close A");

    // Close via the real tab X button in A while B holds Long.
    close_tab(cx, a, LONG, "portal-tab-close-long");
    noop_pump(&rig, cx);
    no_long_or_session_io(&mut rig.wire, "close Long in A");
    assert_eq!(inspect(cx, a, "A after close Long"), [true, false]);
    assert_eq!(session(cx, a), "tiny");
    assert_eq!(session(cx, b), "long");
    assert!(has_tab(cx, b, LONG));
    assert_eq!(offset_y(cx, b), y_b);
    assert_eq!(selected(cx, b), sel_b);
    assert_eq!(draft_text(cx, b), "keep-b");
    assert_eq!(
        cx.read(|cx| cx.global::<Pcg>().0.tabs[1].draft.clone()),
        "keep-b"
    );
    assert_eq!(pending_row(cx, b), Some(1048));
    assert!(
        b.read_with(cx, |ws, _| ws.workspace.composer.voice_active)
            .unwrap()
    );

    // Closing in B (last holder) detaches as before.
    let _ = take(&mut rig.wire, "before last close B");
    close_via_action(cx, b, ShellAction::CloseTab("long".into()));
    noop_pump(&rig, cx);
    assert_detached(&mut rig.wire, "last close B", "long", "sub-long");
    assert_eq!(
        cx.read(|cx| cx
            .global::<Pcg>()
            .0
            .tabs
            .iter()
            .filter(|t| t.owns_session("long"))
            .count()),
        0
    );
}

#[gpui::test]
fn close_tab_in_b_keeps_a_and_state(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    let y_a = scroll(cx, a);
    quote(cx, a, 48, "keep-a");
    let sel_a = select_word(cx, a, "long harbor");
    assert_eq!(selected(cx, a), sel_a);
    // B's composer stays clean (empty) — closing B must not overwrite A's draft.
    assert_eq!(draft_text(cx, b), "");
    a.update(cx, |ws, _, _| ws.workspace.composer.voice_active = true)
        .unwrap();
    b.update(cx, |ws, _, _| ws.workspace.composer.voice_active = true)
        .unwrap();
    let _ = take(&mut rig.wire, "before close B");

    close_via_action(cx, b, ShellAction::CloseTab("long".into()));
    noop_pump(&rig, cx);
    no_long_or_session_io(&mut rig.wire, "close Long in B");
    assert!(!tab_ids(cx, b).iter().any(|id| id == "long"));
    assert_eq!(inspect(cx, a, "A after close B"), [true, true]);
    assert_eq!(session(cx, a), "long");
    assert_eq!(offset_y(cx, a), y_a);
    assert_eq!(selected(cx, a), sel_a);
    assert_eq!(draft_text(cx, a), "keep-a");
    assert_eq!(
        cx.read(|cx| cx.global::<Pcg>().0.tabs[1].draft.clone()),
        "keep-a"
    );
    assert_eq!(pending_row(cx, a), Some(1048));
    assert!(
        a.read_with(cx, |ws, _| ws.workspace.composer.voice_active)
            .unwrap()
    );
    assert!(
        !b.read_with(cx, |ws, _| ws.workspace.composer.voice_active)
            .unwrap()
    );

    // Closing in A (last holder) detaches.
    let _ = take(&mut rig.wire, "before last close A");
    close_tab(cx, a, LONG, "portal-tab-close-long");
    noop_pump(&rig, cx);
    assert_detached(&mut rig.wire, "last close A", "long", "sub-long");
}

#[gpui::test]
fn middle_click_inactive_long_in_a_keeps_b_and_tiny(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    click(&mut activate(cx, a), TINY);
    // Point global selected at Long (simulating B activity) while A displays Tiny.
    let _ = activate(cx, b);
    cx.update(|cx| cx.global_mut::<Pcg>().0.select(1));
    let _ = take(&mut rig.wire, "before middle click");

    let mut va = V::from_window(a.into(), cx);
    let pos = va.debug_bounds(LONG).expect(LONG).center();
    let mods = Modifiers::default();
    va.simulate_event(MouseDownEvent {
        position: pos,
        button: MouseButton::Middle,
        modifiers: mods,
        click_count: 1,
        first_mouse: false,
    });
    va.simulate_event(MouseUpEvent {
        position: pos,
        button: MouseButton::Middle,
        modifiers: mods,
        click_count: 1,
    });
    va.run_until_parked();
    no_long_or_session_io(&mut rig.wire, "middle click Long in A");
    assert_eq!(inspect(cx, a, "A after middle click"), [true, false]);
    assert_eq!(session(cx, a), "tiny");
    assert_eq!(session(cx, b), "long");
    assert!(has_tab(cx, b, LONG));
}

#[gpui::test]
fn close_running_tab_both_orders(cx: &mut TestAppContext) {
    for close_a_first in [true, false] {
        let mut rig = Rig::new(cx);
        let a = rig.a;
        cx.update(|cx| {
            let chat = &mut cx.global_mut::<Pcg>().0.tabs[1].chat;
            chat.push("user", "Prompt".into());
            chat.busy = true;
        });
        let b = rig.open(cx, true);
        send_delta(&rig, cx, "rt-long", "part1-");
        let (first, second) = if close_a_first { (a, b) } else { (b, a) };
        let _ = take(&mut rig.wire, "before first busy close");

        close_via_action(cx, first, ShellAction::CloseTab("long".into()));
        assert!(
            first
                .read_with(cx, |ws, _| close_modal::asked(ws).is_empty())
                .unwrap(),
            "shared busy tab must not prompt when another window still holds it (close_a_first={close_a_first})"
        );
        no_long_or_session_io(&mut rig.wire, "first busy close");
        assert!(!tab_ids(cx, first).iter().any(|id| id == "long"));
        assert!(tab_ids(cx, second).iter().any(|id| id == "long"));
        send_delta(&rig, cx, "rt-long", "part2");
        assert!(
            last_text(cx, second).contains("part1-part2"),
            "survivor lost stream: {:?}",
            last_text(cx, second)
        );

        // Last holder prompts and detaches only after confirming.
        let _ = take(&mut rig.wire, "before last busy close");
        close_via_action(cx, second, ShellAction::CloseTab("long".into()));
        assert_eq!(
            second
                .read_with(cx, |ws, _| close_modal::asked(ws).len())
                .unwrap(),
            1
        );
        no_long_or_session_io(&mut rig.wire, "prompt before confirm");
        second
            .update(cx, |ws, w, cx| {
                crate::tab_actions::close_working_tab(ws, ("long".into(), "Long".into()), w, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_detached(&mut rig.wire, "last busy close", "long", "sub-long");
        reset_windows(cx, a, b);
    }
}

#[gpui::test]
fn close_all_others_and_right_in_a_keep_b(cx: &mut TestAppContext) {
    // Close All in A detaches Tiny (sole holder) and keeps Long in B.
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    let y_b = scroll(cx, b);
    quote(cx, b, 48, "b-all");
    let _ = take(&mut rig.wire, "before close all");
    close_all(cx, a);
    noop_pump(&rig, cx);
    assert_detached(&mut rig.wire, "close all A", "tiny", "sub-tiny");
    assert_eq!(inspect(cx, a, "A after close all"), [false, false]);
    assert_eq!(session(cx, b), "long");
    assert_eq!(offset_y(cx, b), y_b);
    assert_eq!(draft_text(cx, b), "b-all");
    assert_eq!(pending_row(cx, b), Some(1048));
    reset_windows(cx, a, b);

    // CloseOtherTabs and CloseTabsToRight from Tiny in A both spare Long in B.
    for right in [false, true] {
        let mut rig = Rig::new(cx);
        let a = rig.a;
        let b = rig.open(cx, true);
        let _ = take(&mut rig.wire, "before close siblings");
        let act = if right {
            ShellAction::CloseTabsToRight("tiny".into())
        } else {
            ShellAction::CloseOtherTabs("tiny".into())
        };
        close_via_action(cx, a, act);
        no_long_or_session_io(&mut rig.wire, "close siblings A");
        assert_eq!(inspect(cx, a, "A after close siblings"), [true, false]);
        assert_eq!(session(cx, b), "long");
        assert!(has_tab(cx, b, LONG));
        reset_windows(cx, a, b);
    }
}

#[gpui::test]
fn reopen_closed_tab_both_windows_keeps_other(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    let y_b = scroll(cx, b);
    quote(cx, b, 48, "shared-draft");
    let _ = take(&mut rig.wire, "before close A");

    // Close and reopen in A — B must keep Long even when B adds a second tab.
    close_tab(cx, a, LONG, "portal-tab-close-long");
    assert_eq!(inspect(cx, a, "A closed"), [true, false]);
    let _ = take(&mut rig.wire, "before reopen A");
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    no_long_or_session_io(&mut rig.wire, "reopen A");
    assert_eq!(inspect(cx, a, "A reopened"), [true, true]);
    assert_eq!(session(cx, a), "long");
    assert_eq!(draft_text(cx, a), "shared-draft");
    assert_eq!(offset_y(cx, b), y_b);
    close_via_action(cx, b, ShellAction::NewTab);
    assert!(
        tab_ids(cx, b).iter().any(|id| id == "long"),
        "reopening Long in A stole it from B: {:?}",
        tab_ids(cx, b)
    );

    // Close and reopen in B — A must keep Long even when A switches to Tiny.
    close_via_action(cx, b, ShellAction::CloseTab("long".into()));
    assert!(!tab_ids(cx, b).iter().any(|id| id == "long"));
    let _ = take(&mut rig.wire, "before reopen B");
    close_via_action(cx, b, ShellAction::ReopenClosedTab);
    no_long_or_session_io(&mut rig.wire, "reopen B");
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));
    click(&mut activate(cx, a), TINY);
    assert_eq!(
        inspect(cx, a, "A still has Long after B reopen"),
        [true, true]
    );
}

#[gpui::test]
fn archive_or_delete_closes_everywhere(cx: &mut TestAppContext) {
    for from_b in [false, true] {
        let mut rig = Rig::new(cx);
        let a = rig.a;
        let b = rig.open(cx, true);
        let _ = take(&mut rig.wire, "before archive/delete");
        let actor = if from_b { b } else { a };
        actor
            .update(cx, |ws, _, cx| {
                ws.apply_live_session_delete("default", "long", cx)
            })
            .unwrap();
        cx.run_until_parked();
        assert_detached(&mut rig.wire, "archive/delete", "long", "sub-long");
        assert!(
            !tab_ids(cx, a).iter().any(|id| id == "long"),
            "Long remained in A (from_b={from_b}): {:?}",
            tab_ids(cx, a)
        );
        assert!(
            !tab_ids(cx, b).iter().any(|id| id == "long"),
            "Long remained in B (from_b={from_b}): {:?}",
            tab_ids(cx, b)
        );
        assert!(
            tab_ids(cx, a).iter().any(|id| id == "tiny"),
            "Tiny stolen from A (from_b={from_b}): {:?}",
            tab_ids(cx, a)
        );
        assert!(
            !tab_ids(cx, b).iter().any(|id| id == "tiny"),
            "B leaked A's Tiny after archive/delete (from_b={from_b}): {:?}",
            tab_ids(cx, b)
        );
        assert_eq!(session(cx, a), "tiny");
        assert_ne!(session(cx, b), "tiny");
        reset_windows(cx, a, b);
    }
}

#[gpui::test]
fn remote_tabs_and_page_calls_focus_existing_window(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    // Register a remote peer chat and open it twice via remote_tabs::open(Place::Window).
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
    a.update(cx, |ws, w, cx| {
        ws.shell.toasts.clear();
        crate::remote_tabs::open(
            ws,
            &key,
            "long".into(),
            crate::remote_tabs::Place::Window,
            w,
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    let b = rig.other(cx);
    assert_eq!(a.read_with(cx, |ws, _| ws.shell.toasts.len()).unwrap(), 1);
    let _ = activate(cx, a);
    a.update(cx, |ws, w, cx| {
        crate::remote_tabs::open(
            ws,
            &key,
            "long".into(),
            crate::remote_tabs::Place::Window,
            w,
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| handles(cx)).len(),
        2,
        "remote_tabs duplicated window"
    );
    assert_eq!(
        a.read_with(cx, |ws, _| ws.shell.toasts.len()).unwrap(),
        1,
        "repeat focus must not toast"
    );
    assert!(V::from_window(b.into(), cx).update(|w, _| w.is_window_active()));

    // Closing the colliding-ID peer tab ("view-2") in A and reopening restores it without taking it from B.
    let _ = activate(cx, a);
    let peer_tid = a
        .read_with(cx, |ws, _| {
            ws.live
                .tab_view_ids
                .iter()
                .find_map(|(id, &v)| (v == 2).then(|| id.clone()))
                .expect("peer tab in A")
        })
        .unwrap();
    close_via_action(cx, a, ShellAction::CloseTab(peer_tid.clone()));
    assert!(!tab_ids(cx, a).contains(&peer_tid));
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));
    close_via_action(cx, a, ShellAction::ReopenClosedTab);
    assert!(
        a.read_with(cx, |ws, _| ws.live.tab_view_ids.values().any(|&v| v == 2))
            .unwrap(),
        "reopen must bring back colliding-ID peer view 2 in A"
    );
    close_via_action(cx, b, ShellAction::NewTab);
    assert!(
        b.read_with(cx, |ws, _| ws.live.tab_view_ids.values().any(|&v| v == 2))
            .unwrap(),
        "reopening peer view 2 in A must not steal it from B"
    );
}
