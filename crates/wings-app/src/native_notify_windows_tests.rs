//! The process-wide tracker sees two windows at different points in their local lifetimes.
use super::*;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};
use serde_json::json;

#[gpui::test]
fn another_window_on_the_same_gateway_keeps_the_inbox_baseline(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(wings_protocol::api::Connection {
        url: "http://127.0.0.1:8642".into(),
        profile: "default".into(),
        ..Default::default()
    });
    client.event(wings_protocol::api::Event::Connecting(String::new()));
    client.event(wings_protocol::api::Event::Connected);
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(crate::globals::ProtocolClientGlobal(client));
    });
    for (generation, profile) in [(7, "ops"), (0, "default")] {
        let win = cx.add_window(|w, cx| Ws::new_for_options(RuntimeOptions::default(), w, cx));
        win.update(cx, |ws, w, cx| {
            ws.live.connection_generation = generation;
            let page = json!({"items": [], "unread_count": 0});
            notify_inbox_reply(ws, "east", profile, &page, w, cx);
        })
        .unwrap();
    }
    cx.update(|cx| {
        let tr = cx.global_mut::<EventNotifyTracker>();
        let page = json!({"items": [{"session_id":"report", "job_name":"Report", "unread":true}]});
        let items = parse_inbox_items(&page);
        let now = Instant::now() + Duration::from_millis(SEED_QUIET_MS + 1);
        let request = tr
            .observe_inbox(
                InboxBatch {
                    gen_id: tr.inbox_gen,
                    scope_key: "east",
                    profile: "ops",
                    items: &items,
                    unread_count: Some(1),
                    from_full_list: true,
                },
                &[],
                now,
            )
            .expect("the new run is not a startup baseline");
        assert_eq!(request.profile.as_deref(), Some("ops"));
        assert_eq!(request.title, "Report");
    });
}

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::sounds_glue::{self, PromptTracker, SoundsTracker, TabRunSnapshot};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::status_stack::BackgroundProcess;

/// Count fresh routine results, finished jobs, turn chimes and waiting questions in that order.
fn sample(cx: &mut gpui::App, finished: bool, now: Instant) -> [usize; 4] {
    let epoch = observation_epoch(cx);
    let items = parse_inbox_items(&json!({"items":[
        {"session_id":"old", "unread":true},
        {"session_id":"run", "unread":true, "running":!finished}
    ]}));
    let tr = cx.default_global::<EventNotifyTracker>();
    let mail = tr.observe_inbox(
        InboxBatch {
            gen_id: epoch,
            scope_key: "east",
            profile: "default",
            items: &items,
            unread_count: Some(if finished { 2 } else { 1 }),
            from_full_list: true,
        },
        &[],
        now,
    );
    let jobs = cx.update_global::<EventNotifyTracker, _>(|tr, cx| {
        tr.observe_client(
            epoch,
            true,
            &cx.global::<Pcg>().0,
            &HashMap::new(),
            &[],
            now,
        )
    });
    let c = &cx.global::<Pcg>().0;
    let turn = TabRunSnapshot::from_tab(&c.tabs[0]);
    let mut snap = sounds_glue::snapshot_live_client(c, true, &HashMap::new());
    let sounds = cx
        .default_global::<SoundsTracker>()
        .observe(epoch, true, &[turn]);
    let questions = cx
        .default_global::<PromptTracker>()
        .observe_live(epoch, &mut snap, now);
    if let Some(q) = questions.first() {
        assert_eq!(q.prompt_id, "new");
    }
    [
        usize::from(mail.is_some()),
        jobs.len(),
        sounds.len(),
        questions.len(),
    ]
}

fn reopen(c: &mut Client) {
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert_eq!(c.phase, Phase::Online);
}

fn sleep_and_resume(cx: &mut gpui::TestAppContext, windows: &[u64]) {
    install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    let connection = Connection {
        url: "http://127.0.0.1:8642".into(),
        profile: "default".into(),
        ..Default::default()
    };
    client.connect(connection.clone());
    reopen(&mut client);
    let tab = &mut client.tabs[0];
    tab.chat.id = "runtime".into();
    tab.chat.stored = "chat".into();
    tab.chat.busy = true;
    tab.chat.status_stack.background.push(BackgroundProcess {
        id: "job".into(),
        title: "build".into(),
        state: BackgroundState::Running,
        exit_code: None,
        output: None,
    });
    tab.chat.generation = 1;
    tab.chat
        .questions
        .push_back(wings_protocol::core::Question {
            id: json!("old"),
            generation: Some(1),
            approval: true,
            data: json!({"kind":"command", "command":"echo old", "choices":["once","deny"]}),
            answer: String::new(),
            answers: Value::Null,
            waiting: false,
        });
    let view = tab.view_id;
    let first_socket = client.sidebar_epoch;
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let wins: Vec<_> = windows
        .iter()
        .map(|&generation| {
            cx.add_window(|w, cx| {
                let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
                ws.live.connection_generation = generation;
                ws.connection_mode = crate::workspace::ConnectionMode::Connected;
                ws
            })
        })
        .collect();
    let after = Instant::now();
    let t = after - Duration::from_secs(60);
    cx.update(|cx| {
        assert_eq!(sample(cx, false, t), [0; 4]);
        let client = &mut cx.global_mut::<Pcg>().0;
        client.event(Event::Disconnected("network lost".into()));
        assert_eq!(client.phase, Phase::Lost);
    });
    for win in &wins {
        win.update(cx, |ws, _, cx| sounds_glue::on_sync(ws, cx))
            .unwrap();
    }
    cx.update(|cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        client.dial();
        reopen(client);
        assert_ne!(client.sidebar_epoch, first_socket);
        assert!(client.opening_tab(view));
    });
    // The socket is back before the gateway sends the authoritative rows.
    for win in &wins {
        win.update(cx, |ws, _, cx| sounds_glue::on_sync(ws, cx))
            .unwrap();
    }
    let mut rpc = |want: &str| {
        std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, .. } if method == want => Some(id),
                _ => None,
            })
            .expect(want)
    };
    cx.update(|cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        client.event(Event::Result {
            id: rpc("session.resume"),
            result: Ok(json!({
                "session_id":"runtime-2", "stored_session_id":"chat", "subscription_id":"sub2",
                "execution_generation":1, "running":false,
                "messages":[{"role":"assistant", "content":"done"}],
                "prompts":[{"kind":"approval", "prompt_id":"old", "execution_generation":1,
                    "command":"echo old", "choices":["once","deny"]},
                    {"kind":"approval", "prompt_id":"new", "execution_generation":1,
                    "command":"echo ok", "choices":["once","deny"]}]
            })),
        });
        assert!(!client.opening_tab(view));
        let turn = TabRunSnapshot::from_tab(&client.tabs[0]);
        assert!(!turn.running);
        assert_eq!(turn.settled_assistant_count, 1);
        assert_eq!(client.tabs[0].chat.questions.len(), 2);
        client.try_refresh_background_processes(view);
        client.event(Event::Result {id:rpc("process.list"), result:Ok(json!({
            "processes":[{"session_id":"job", "command":"build", "status":"exited", "exit_code":0}]
        }))});
        assert_eq!(
            client.tabs[0].chat.status_stack.background[0].state,
            BackgroundState::Done
        );
    });
    for (i, win) in wins.iter().enumerate() {
        win.update(cx, |_, _, cx| {
            assert_eq!(
                sample(cx, true, after),
                [usize::from(i == 0); 4],
                "Inbox / job / sound / question"
            );
            assert_eq!(sample(cx, true, after), [0; 4]);
        })
        .unwrap();
    }
    cx.update(|cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        client.disconnect();
        client.connect(connection);
        reopen(client);
        assert_eq!(sample(cx, true, after), [0; 4]);
    });
}

#[gpui::test]
fn sleep_reconnect_announces_each_transition_once(cx: &mut gpui::TestAppContext) {
    sleep_and_resume(cx, &[7]);
}

#[gpui::test]
fn sleep_reconnect_across_windows_announces_each_transition_once(cx: &mut gpui::TestAppContext) {
    sleep_and_resume(cx, &[7, 0]);
}

#[gpui::test]
fn sign_in_scope_changes_only_at_backend_or_account_boundaries(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    let url = "http://127.0.0.1:8642";
    client.connect(Connection {
        url: url.into(),
        profile: "default".into(),
        ..Default::default()
    });
    reopen(&mut client);
    cx.update(|cx| {
        cx.set_global(Pcg(client));
        let start = observation_epoch(cx);
        let c = &mut cx.global_mut::<Pcg>().0;
        c.lost(String::new());
        c.retarget(url.into(), String::new(), false).unwrap();
        reopen(c);
        assert_eq!(
            observation_epoch(cx),
            start,
            "redialing must not start a new sign-in"
        );
        let c = &mut cx.global_mut::<Pcg>().0;
        c.reauthenticate("synthetic-second".into()).unwrap();
        reopen(c);
        let second = observation_epoch(cx);
        assert_ne!(second, start);
        let c = &mut cx.global_mut::<Pcg>().0;
        c.retarget(
            "http://127.0.0.1:8643".into(),
            "synthetic-second".into(),
            false,
        )
        .unwrap();
        reopen(c);
        let replacement = observation_epoch(cx);
        assert_ne!(replacement, second);
        cx.global_mut::<Pcg>().0.disconnect();
        assert_ne!(observation_epoch(cx), replacement);
    });
}
