//! Both windows on a chat whose running turn the gateway started itself draw what Hermes Desktop
//! draws, and keep those rows when the turn ends.
use super::*;

const FIXTURE: &str = include_str!("../../wings-protocol/src/core/history/held_turn.json");

/// Every tool title, and thoughts by their first line, as `held_turn.json` lists them.
fn drawn(ws: &WingsWorkspace) -> Vec<String> {
    let mut out = Vec::new();
    for m in ws.workspace.transcript.messages.iter() {
        let thought = m.reasoning_summary.as_deref().unwrap_or_default();
        out.extend(thought.lines().next().map(str::to_owned));
        out.extend(m.tool_calls.iter().map(|t| match t.subtitle.as_deref() {
            Some(target) if matches!(t.title.as_str(), "Read" | "Ran") => {
                format!("{} {target}", t.title)
            }
            _ => t.title.clone(),
        }));
    }
    out
}

fn wanted(fixture: &Value) -> Vec<String> {
    let rows = fixture["stored"].as_array().unwrap().iter();
    rows.filter(|r| r[0] == "tool" || r[0] == "thought")
        .map(|r| r[1].as_str().unwrap().lines().next().unwrap().to_owned())
        .collect()
}

fn resumed(running: bool, seq: u64) -> Value {
    json!({
        "session_id": "big-chat", "stored_session_id": "big-chat", "messages": [],
        "message_count": 29, "messages_omitted": true, "subscription_id": "sub-1",
        "running": running, "replay_epoch": "e1", "last_sequence": seq, "live_sequence": seq,
        "execution_generation": 1, "pending": if running {
            json!([{"admission_id": "adm-2", "status": "started", "automation": true}])
        } else { json!([]) }
    })
}

#[gpui::test]
fn both_windows_name_every_call_and_thought_of_a_held_turn(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let server = start_server(Arc::new(SyntheticCorpus {
        rows: fixture["messages"].as_array().unwrap().clone(),
        big_tool_row_id: 0,
        total_bytes: 0,
    }));
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: server.url.clone(),
        token: "synthetic".into(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "gateway.ready", "payload": {"session_authority": true, "resumed_handshake": true}}),
    });
    client.event(Event::Connected);
    client.list_settled = true;
    client.resume_last_session = Some(false);
    while rx.try_recv().is_ok() {}
    client.open_session("big-chat");
    let id = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|cmd| match cmd {
        Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
        _ => None,
    });
    client.event(Event::Result {
        id: id.unwrap(),
        result: Ok(resumed(true, 60)),
    });
    wait_history(&mut client);

    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let windows = [(); 2].map(|()| {
        cx.add_window(|_, cx| {
            let empty = LoadedWorkspace::empty(None);
            WingsWorkspace::from_loaded(empty, ConnectionMode::Connected, opts.clone(), cx)
        })
    });
    let show = |cx: &mut gpui::TestAppContext| {
        for w in windows {
            w.update(cx, |ws, _, cx| ws.project_client_now(cx)).unwrap();
            let mut v = VisualTestContext::from_window(w.into(), cx);
            v.refresh().unwrap();
            v.run_until_parked();
        }
    };
    show(cx);
    for w in windows {
        let rows = w.read_with(cx, |ws, _| drawn(ws)).unwrap();
        assert_eq!(rows, wanted(&fixture));
    }
    let ids = |cx: &gpui::TestAppContext| {
        let read = |ws: &WingsWorkspace, _: &gpui::App| {
            let messages = ws.workspace.transcript.messages.iter();
            messages.map(|m| m.id.clone()).collect::<Vec<_>>()
        };
        windows[0].read_with(cx, read).unwrap()
    };
    let before = ids(cx);

    // The turn ends without a word for the user: what it did stays, in the same rows.
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.event(Event::Notification {
            method: "event".into(),
            params: json!({"type": "session.info", "session_id": "big-chat", "subscription_id": "sub-1",
                "replay_epoch": "e1", "seq": 61, "execution_generation": 1,
                "payload": {"running": false}}),
        });
    });
    show(cx);
    assert_eq!(ids(cx), before);
    let rows = windows[1].read_with(cx, |ws, _| drawn(ws)).unwrap();
    assert_eq!(rows, wanted(&fixture));
    let reads = server.requests.lock().unwrap().clone();
    assert!(reads.len() <= 2, "{reads:?}");
    assert!(reads.iter().all(|r| r.contains("/messages?")), "{reads:?}");
}
