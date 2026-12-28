//! Which terminals an agent's `terminal.read` may see.
use super::*;

#[gpui::test]
fn the_agent_reads_the_terminal_in_front_by_line(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    list_process(&win, &mut vcx, "p1", "");
    vcx.simulate_input("echo hi");
    vcx.simulate_keystrokes("enter");
    until(&win, &mut vcx, "the echo", |ws, cx| {
        shown_text(ws, cx).contains("echo hi\n$")
    });
    act(&win, &mut vcx, |ws, _, cx| {
        let all = ws
            .read_terminal("rt1", "default", &json!({}), cx)
            .expect("a terminal");
        assert!(all["text"].as_str().unwrap().contains("$ echo hi\n$"));
        assert_eq!(all["total_lines"], all["viewport_rows"]);
        let first = ws
            .read_terminal("rt1", "default", &json!({"start": 0, "count": 1}), cx)
            .unwrap();
        assert_eq!(first["text"], "$ echo hi");
        assert_eq!((&first["start"], &first["end"]), (&json!(0), &json!(1)));
        ws.workspace.connection_id = "another-machine".into();
        assert!(ws.read_terminal("rt1", "default", &json!({}), cx).is_none());
    });
}

#[gpui::test]
fn an_agent_reads_only_its_own_chats_terminals(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    list_process(&win, &mut vcx, "p1", "from the process\n");
    enter(&win, &mut vcx, "echo hi");
    act(&win, &mut vcx, |ws, w, cx| {
        let read = |ws: &mut Ws, session: &str, params: Value, cx: &Cx<'_>| {
            read::read(ws, session, "default", &params, cx)
        };
        let all = read(ws, "rt1", json!({}), cx).expect("the chat's terminal");
        assert!(all["text"].as_str().expect("text").contains("$ echo hi\n$"));
        assert_eq!(all["total_lines"], all["viewport_rows"]);
        let first = read(ws, "rt1", json!({ "start": 0, "count": 1 }), cx).expect("line");
        assert_eq!(first["text"], "$ echo hi");
        assert_eq!((&first["start"], &first["end"]), (&json!(0), &json!(1)));
        let odd = json!({ "start": -5, "count": 1_000_000_000_000_i64 });
        assert_eq!(read(ws, "rt1", odd, cx).expect("all")["start"], 0);
        assert!(read(ws, "rt1", json!({ "start": 9_999 }), cx).is_some());

        // Another chat, an unknown one, and another profile get nothing.
        for (session, profile) in [("s2", "default"), ("", "default"), ("rt1", "work")] {
            let got = read::read(ws, session, profile, &json!({}), cx);
            assert!(got.is_none(), "{session} {profile}");
        }

        // A terminal of another chat in front is passed over for the chat's own.
        assert!(create(ws, w, cx));
        let other = state(ws).terminal.active;
        let tabs = &mut state(ws).terminal.tabs;
        let tab = tabs.iter_mut().find(|t| t.id == other).expect("tab");
        tab.chat = "s2".into();
        let text = read(ws, "rt1", json!({}), cx).expect("own")["text"].to_string();
        assert!(text.contains("echo hi"), "{text}");
        // Its process's output counts as its own once shown.
        agent::open_process(ws, "p1", w, cx);
        let text = read(ws, "rt1", json!({}), cx).expect("own")["text"].to_string();
        assert!(text.contains("from the process"), "{text}");

        // Neither shells nor process output on another machine are read for a chat on this one.
        ws.workspace.connection_id = "another-machine".into();
        assert!(read(ws, "rt1", json!({}), cx).is_none());
    });
}

#[gpui::test]
fn the_same_chat_id_under_another_agent_or_machine_is_another_chat(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    list_process(&win, &mut vcx, "p1", "from the process\n");
    act(&win, &mut vcx, |ws, w, cx| {
        agent::open_process(ws, "p1", w, cx)
    });
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(count(ws), 2, "a shell and a process");
        let read = |ws: &mut Ws, profile: &str, cx: &Cx<'_>| {
            ws.read_terminal("rt1", profile, &json!({}), cx).is_some()
        };
        assert!(read(ws, "default", cx));
        // An agent named work has a chat with the very same ids.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.tabs[0].profile = "work".into();
        });
        assert!(!read(ws, "work", cx), "the other agent's");
        for tab in &mut state(ws).terminal.tabs {
            tab.profile = "work".into();
        }
        assert!(read(ws, "work", cx));
        for tab in &mut state(ws).terminal.tabs {
            tab.machine = "another-machine".into();
        }
        assert!(!read(ws, "work", cx), "the other machine's");
    });
}

/// The whole way from the gateway's request to its answer.
#[gpui::test]
fn a_request_of_another_chat_is_answered_without_text(cx: &mut TestAppContext) {
    use wings_protocol::api::{Command, Connection, Event};
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    enter(&win, &mut vcx, "echo secret");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    vcx.update(|_, cx| {
        let mut client = wings_protocol::core::Client::new(tx);
        client.connect(Connection {
            url: "https://gateway.invalid".into(),
            profile: "default".into(),
            ..Default::default()
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        client.tabs = [("rt1", "s1", 1), ("rt2", "s2", 2)]
            .into_iter()
            .map(|(id, stored, view)| {
                let mut tab = wings_protocol::core::Tab::new(view);
                (tab.chat.id, tab.chat.stored) = (id.into(), stored.into());
                tab
            })
            .collect();
        cx.set_global(ProtocolClientGlobal(client));
    });
    let mut ask = |vcx: &mut Vcx, id: u64, session: &str| {
        vcx.cx.update(|cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.event(Event::Request {
                    id: json!(id),
                    method: "terminal.read".into(),
                    params: json!({"session_id": session}),
                });
            });
            let waiting = crate::agent_requests::take(cx);
            crate::agent_requests::run(waiting, &[win], cx);
        });
        vcx.run_until_parked();
        let answers = std::iter::from_fn(|| rx.try_recv().ok());
        let mut replies = answers.filter_map(|c| match c {
            Command::Reply { result, .. } => Some(format!("{result:?}")),
            _ => None,
        });
        replies.next().expect("answered")
    };
    // The window shows each chat in turn; the shell belongs to the first.
    for (view, session, stored, sees) in [
        (1, "rt1", "s1", true),
        (2, "rt2", "s2", false),
        (1, "rt2", "s1", false),
    ] {
        act(&win, &mut vcx, |ws, _, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.selected = view as usize - 1);
            (ws.live.last_timeline_rev, ws.live_draft) = (None, None);
            ws.workspace.active_session_id = Some(stored.into());
            cx.notify();
        });
        let answer = ask(&mut vcx, view * 10 + u64::from(sees), session);
        assert_eq!(answer.contains("secret"), sees, "{session}: {answer}");
    }
}
