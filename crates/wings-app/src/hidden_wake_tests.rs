use super::*;
use gpui::AppContext;
use wings_protocol::{api::Connection, core::Attachment, remote_owner};

#[gpui::test]
fn hidden_progress_services_a_file_after_its_window_closes(cx: &mut TestAppContext) {
    let mut p = Pump::new(cx);
    p.first(cx);
    p.send(cx, [delta("a", " one"), delta("b", " two")]);
    tick(cx, 16);
    let (done, ready) = mpsc::channel();
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.stage_files(
            11,
            vec![Attachment::Bytes {
                name: "handoff.txt".into(),
                data: b"note".to_vec(),
            }],
            move || done.send(()).unwrap(),
        );
        cx.update_window(p.a.into(), |_, w, cx| {
            crate::window_tabs::window_closing(w, cx);
            w.remove_window();
        })
        .unwrap();
    });
    cx.run_until_parked();
    assert!(p.a.read_with(cx, |_, _| ()).is_err());
    // Projecting B cancels its hidden deadline but doesn't consume A's worker result.
    cx.update(crate::live_client::attention::refresh_windows);
    cx.run_until_parked();
    assert_eq!(text(p.b, cx), "B two");
    assert!(cx.update(|cx| cx.global::<Pcg>().0.tabs[0].files.reading()));
    while p.wire.try_recv().is_ok() {}
    let progress = || event("b", "subagent.progress", json!({"subagent_id":"job"}));
    let before = work(p.b, cx);
    ready.recv().unwrap();
    p.wake.signal();
    p.send(cx, [progress()]);
    tick(cx, 8);
    let Command::Rpc { method, params, .. } = p.wire.try_recv().expect("worker due by t40") else {
        panic!("expected upload")
    };
    assert_eq!(method, "file.attach");
    assert_eq!(params["session_id"], "a");
    // The same progress with no worker should not cause another poll or projection.
    let settled = work(p.b, cx);
    assert_eq!(since(p.b, cx, before)[3], 1);
    p.send(cx, [progress()]);
    tick(cx, 300);
    assert_eq!(work(p.b, cx), settled);
    assert!(p.wire.try_recv().is_err());
}

// Both machines use the same session ID and wire profile. Only B's socket
// connected via the synthetic handshake, so its revision differs from A's.
fn split_pair(cx: &mut TestAppContext) -> (Pump, u64, UnboundedReceiver<Command>) {
    let mut p = Pump::new(cx);
    while p.wire.try_recv().is_ok() {}
    let (slot, mut peer) = cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs.pop();
        let key = remote_owner::encode("stream-peer", "default");
        let conn = Connection {
            url: "https://stream.example.test".into(),
            ..Default::default()
        };
        assert!(c.open_remote_session(&key, conn, "a"));
        let Command::Fork { slot, mut commands } = p.wire.try_recv().unwrap() else {
            panic!("expected peer")
        };
        assert!(matches!(commands.try_recv(), Ok(Command::Connect(_))));
        let route = |event| Event::Agent {
            slot,
            event: Box::new(event),
        };
        c.event(route(Event::Connecting(String::new())));
        c.event(route(Event::Connected));
        let id = std::iter::from_fn(|| commands.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
                _ => None,
            })
            .unwrap();
        c.event(route(Event::Result {
            id,
            result: Ok(json!({
                "session_id":"a", "stored_session_id":"a",
                "messages":[{"role":"user","content":"Peer"}]
            })),
        }));
        c.tabs[1].view_id = 22;
        c.select(0);
        (slot, commands)
    });
    let peer_event = |e| Event::Agent {
        slot,
        event: Box::new(e),
    };
    let start = || event("a", "message.start", json!({}));
    p.send(cx, [start(), peer_event(start())]);
    p.send(cx, [delta("a", "start"), peer_event(delta("a", "start"))]);
    tick(cx, 16);
    assert_eq!(text(p.b, cx), "start");
    assert_ne!(shown(p.b, cx), shown(p.a, cx));
    while peer.try_recv().is_ok() {}
    (p, slot, peer)
}

fn shown(win: Win, cx: &TestAppContext) -> u64 {
    win.read_with(cx, |ws, _| ws.live.last_timeline_rev.unwrap().2)
        .unwrap()
}

#[gpui::test]
fn another_machines_text_does_not_wake_an_unchanged_chat(cx: &mut TestAppContext) {
    let (p, _, mut peer) = split_pair(cx);
    let before = work(p.b, cx);
    p.send(cx, [delta("a", " home")]);
    tick(cx, 24);
    assert_eq!(text(p.a, cx), "start home");
    assert_eq!(since(p.b, cx, before)[2], 0);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(text(p.b, cx), "start");
    assert_eq!(since(p.b, cx, before), [1, 0, 0, 0, 0]);
    assert!(
        std::iter::from_fn(|| peer.try_recv().ok()).all(|c| match c {
            Command::ProbeLiveness => true,
            Command::Rpc { method, .. } => method == "process.list",
            _ => false,
        })
    );
}

#[gpui::test]
fn a_changed_owner_revision_is_not_hidden_by_another_machines_text(cx: &mut TestAppContext) {
    let (p, slot, _peer) = split_pair(cx);
    let old = shown(p.b, cx);
    // Make the global slot agree with B's previous projection, then change only B's revision.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.approval_revision = old;
        c.focus_slot(slot);
        c.approval_revision += 1;
        c.focus_slot(0);
    });
    let before = work(p.b, cx);
    p.send(cx, [delta("a", " home")]);
    tick(cx, 24);
    assert_eq!(since(p.b, cx, before)[2], 1);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(shown(p.b, cx), old + 1);
    assert_eq!(text(p.b, cx), "start");
    // This time reveal before the timer. Only the revision changed in B.
    cx.simulate_window_visibility_change(p.b.into(), Hidden);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.focus_slot(slot);
        c.approval_revision += 1;
        c.focus_slot(0);
    });
    p.send(cx, [delta("a", " again")]);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(shown(p.b, cx), old + 2);
    tick(cx, 300);
    assert_eq!(since(p.b, cx, before)[4], 2);
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(
            (c.selected, c.agent_slot(), c.approval_revision),
            (0, 0, old)
        );
    });
}
