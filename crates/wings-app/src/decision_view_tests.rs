//! A card belongs to the window showing it, even when another machine is selected.
use super::*;
use wings_protocol::api::{Connection, Event};
use wings_protocol::remote_owner;

fn pair(cx: &mut TestAppContext, approval: bool) -> (Rig, Rig) {
    let mut home = Rig::open(cx, &[], true);
    home.client(|c| {
        c.chat.busy = true;
        c.draft = "draft A".into();
    });
    let key = remote_owner::encode("decision-peer", "default");
    let account = Connection {
        url: "https://peer.example.test".into(),
        ..Default::default()
    };
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.open_remote_session(&key, account, "s1"));
    });
    let (slot, mut commands) = std::iter::from_fn(|| home.rx.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .unwrap();
    let Command::Connect(conn) = commands.try_recv().unwrap() else {
        panic!("connection")
    };
    assert_eq!(conn.profile, "default");
    let agent = |event| Event::Agent {
        slot,
        event: Box::new(event),
    };
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(agent(Event::Connecting(String::new())));
        c.event(agent(Event::Connected));
        let resume = std::iter::from_fn(|| commands.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
                _ => None,
            })
            .unwrap();
        c.event(agent(Event::Result {
            id: resume,
            result: Ok(json!({"session_id":"s1", "stored_session_id":"s1"})),
        }));
        assert_eq!(c.chat.id, "s1");
        c.draft = "draft B".into();
        c.chat.push("assistant", "peer row".into());
        c.chat.busy = true;
        let questions = json!([{"qid":"q","question":"Which?","choices":["A","B"]}]);
        let params = if approval {
            json!({"session_id":"s1", "request_id":"peer-ask", "command":"synthetic", "choices":["deny"]})
        } else {
            json!({"session_id":"s1", "questions":questions})
        };
        c.event(agent(Event::Request {
            id: json!("peer-ask"),
            method: if approval { "approval" } else { "clarify" }.into(),
            params,
        }));
    });
    let win = open_window(cx);
    let vcx = VisualTestContext::from_window(win.into(), cx);
    let mut peer = Rig {
        win,
        vcx,
        rx: commands,
    };
    peer.with(|ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus, cx);
        let view = cx.global::<Pcg>().0.view_id;
        crate::window_tabs::claim(view, cx);
        ws.live.multi_window_pinned = true;
        ws.project_client_now(cx);
        cx.global_mut::<Pcg>().0.select(0);
        cx.notify();
    });
    // Exclude startup reads, but count receipts separately from the answer and Stop.
    while home.rx.try_recv().is_ok() {}
    let receipts = std::iter::from_fn(|| peer.rx.try_recv().ok())
        .filter(|c| matches!(c, Command::Rpc { method, .. } if method == "approval.received"))
        .count();
    assert_eq!(receipts, usize::from(approval));
    check_windows(&mut home, &mut peer);
    (home, peer)
}

fn check_windows(home: &mut Rig, peer: &mut Rig) {
    for (rig, index, draft, row) in [
        (home, 0, "draft A", "working"),
        (peer, 1, "draft B", "peer row"),
    ] {
        rig.with(|ws, _, cx| {
            let c = &cx.global::<Pcg>().0;
            let tab = &c.tabs[index];
            assert_eq!((c.selected, c.agent_slot()), (0, 0));
            assert_eq!(ws.live.last_timeline_rev.unwrap().0, tab.view_id);
            assert_eq!(ws.workspace.active_profile, tab.profile);
            let last = ws.workspace.transcript.messages.last().unwrap();
            assert_eq!(last.content, row);
            assert_eq!(ws.workspace.composer.text, draft);
            assert_eq!(ws.composer_input.read(cx).text(), draft);
            assert_eq!(tab.draft, draft);
        });
    }
}

fn calls(rig: &mut Rig) -> Vec<Value> {
    std::iter::from_fn(|| rig.rx.try_recv().ok())
        .map(|cmd| match cmd {
            Command::Reply { id, result } => json!([id, result.unwrap()]),
            Command::Rpc { method, params, .. } => json!([method, params]),
            _ => panic!("unexpected command"),
        })
        .collect()
}

#[gpui::test]
fn deny_then_stop_stays_on_peer(cx: &mut TestAppContext) {
    let (mut home, mut peer) = pair(cx, true);
    let old = peer.front_id();
    peer.click("approval-deny");
    assert!(!peer.shows("transcript-approval-card"));
    check_windows(&mut home, &mut peer);
    let reply = json!(["peer-ask", {"choice":"deny", "all":false}]);
    assert_eq!(calls(&mut peer), [reply]);
    assert!(calls(&mut home).is_empty());

    peer.click("portal-composer-stop");
    let params = json!({"session_id":"s1", "execution_generation":0, "profile":"default"});
    assert_eq!(calls(&mut peer), [json!(["session.interrupt", params])]);
    assert!(calls(&mut home).is_empty());

    peer.with(|ws, w, cx| ws.handle_transcript_action_in(TranscriptAction::Deny(old), w, cx));
    assert!(calls(&mut home).is_empty() && calls(&mut peer).is_empty());
    check_windows(&mut home, &mut peer);
}

// A normal mouse-down can redraw the draft field. Change the binding only after that frame.
fn click_across<T>(
    rig: &mut Rig,
    at: gpui::Point<gpui::Pixels>,
    change: impl FnOnce(&mut Ws, &mut C<'_>) -> T,
) -> T {
    let (button, keys) = (gpui::MouseButton::Left, Modifiers::default());
    rig.vcx.simulate_mouse_down(at, button, keys);
    let result = rig.with(|ws, _, cx| change(ws, cx));
    rig.vcx.simulate_mouse_up(at, button, keys);
    rig.vcx.run_until_parked();
    result
}

#[gpui::test]
fn skip_clarify_stays_on_peer(cx: &mut TestAppContext) {
    let (mut home, mut peer) = pair(cx, false);
    let card = peer.vcx.debug_bounds("transcript-clarify-card").unwrap();
    // Skip has no selector. It's just left of the painted Confirm button below the card.
    let skip = peer.with(|_, w, _| {
        let scale = w.scale_factor();
        let bar = gpui::point(card.right(), card.bottom() + px(16.)).scale(scale);
        let confirm = w
            .painted_quads()
            .into_iter()
            .find(|q| q.bounds.top_right() == bar)
            .expect("clarify confirm");
        gpui::point(
            px(confirm.bounds.left().as_f32() / scale - 16.),
            card.bottom() + px(26.),
        )
    });
    // Keep only the projected timeline as the window binding at release.
    click_across(&mut peer, skip, |ws, _| ws.live_draft = None);
    assert_eq!(calls(&mut peer), [json!(["peer-ask", {}])]);
    assert!(calls(&mut home).is_empty());
    assert!(!peer.shows("transcript-clarify-card"));
    check_windows(&mut home, &mut peer);
}

#[gpui::test]
fn failed_reply_refreshes_lost_peer_only(cx: &mut TestAppContext) {
    let (mut home, mut peer) = pair(cx, true);
    peer.rx.close();
    peer.press("escape");
    peer.with(|ws, _, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.phase_for(&c.tabs[1]), Phase::Lost);
        assert_eq!(c.phase_for(&c.tabs[0]), Phase::Online);
        assert!(ws.live.approval_decisions.is_empty());
        assert!(ws.shell.toasts.iter().any(|t| t.id == SEND_FAILED_TOAST));
    });
    assert!(!peer.shows("transcript-approval-card"));
    assert!(calls(&mut home).is_empty() && calls(&mut peer).is_empty());
    check_windows(&mut home, &mut peer);
}

#[gpui::test]
fn closed_peer_ignores_late_deny(cx: &mut TestAppContext) {
    let (mut home, mut peer) = pair(cx, true);
    let at = peer.vcx.debug_bounds("approval-deny").unwrap().center();
    // Retire the tab before the window has repainted. Home still has the same chat id.
    let retired = click_across(&mut peer, at, |_, cx| {
        cx.global_mut::<Pcg>().0.tabs.remove(1)
    });
    peer.with(|ws, _, cx| {
        assert_eq!(ws.live.last_timeline_rev.unwrap().0, retired.view_id);
        assert_eq!(ws.workspace.composer.text, "draft B");
        let c = &cx.global::<Pcg>().0;
        assert_eq!((c.selected, c.agent_slot()), (0, 0));
        assert_eq!(c.draft, "draft A");
        assert!(ws.shell.toasts.iter().any(|t| t.id == SEND_FAILED_TOAST));
    });
    assert!(calls(&mut home).is_empty() && calls(&mut peer).is_empty());
}

#[gpui::test]
fn current_and_unbound_windows_refresh_the_selected_chat(cx: &mut TestAppContext) {
    let ask = command("synthetic", &["deny"]);
    let mut rig = Rig::open(cx, &[ask.clone(), ask], true);
    rig.click("approval-deny");
    assert_eq!(rig.answers(), [said("p0", "deny")]);
    let at = rig.vcx.debug_bounds("approval-deny").unwrap().center();
    click_across(&mut rig, at, |ws, _| {
        ws.live.multi_window_pinned = true;
        ws.live_draft = None;
        ws.live.last_timeline_rev = None;
    });
    assert_eq!(rig.answers(), [said("p1", "deny")]);
    assert!(!rig.shows("transcript-approval-card"));
    rig.with(|ws, _, cx| {
        assert_eq!(
            ws.live.last_timeline_rev.unwrap().0,
            cx.global::<Pcg>().0.view_id
        )
    });
}
