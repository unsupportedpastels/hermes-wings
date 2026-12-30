//! A chat reopened while its subagents still run.

use std::time::Instant;

use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::ComposerState;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_transcript::WaitRowModel;

use super::*;
use crate::status_stack_glue::has_dock;

#[test]
fn background_subagents_come_back_on_the_composer_and_in_the_chat() {
    crate::install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18655".into(),
        token: "test".into(),
        oauth: false,
        profile: "default".into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    // The reopened chat holds no subagent events, only its id.
    let chat = &mut client.tabs[0].chat;
    (chat.id, chat.stored) = ("sess-1".into(), "sess-1".into());
    let mut polls = SubagentPollState::default();
    let (mut composer, mut wait) = (ComposerState::default(), WaitRowModel::default());
    let mut draw = |client: &Client, composer: &mut ComposerState| {
        let tab = &client.tabs[0];
        sync_tab_subagents(client, tab, &mut polls, &mut composer.subagents, 9_000);
        project_wait_row_at(client, tab, &mut polls, &mut wait, Instant::now());
        (
            has_dock(composer),
            composer.subagents.count(),
            wait.resume_count,
        )
    };
    assert_eq!(draw(&client, &mut composer), (false, 0, 0));

    let mut fresh = SubagentPollState::default();
    on_client_connected(&mut client, &mut fresh, true, Instant::now());
    let mut asked = 0;
    while let Ok(command) = rx.try_recv() {
        let Command::Rpc { id, method, .. } = command else {
            continue;
        };
        if method == "subagent.list" {
            asked += 1;
            let child = |id: &str, goal: &str| json!({"subagent_id": id, "goal": goal, "status": "running"});
            let list = [
                child("a", "Audit the sidebar"),
                child("b", "Check the composer"),
            ];
            let result = Ok(json!({"subagents": list, "delegations": []}));
            client.event(Event::Result { id, result });
        }
    }
    assert_eq!(asked, 1);
    assert_eq!(draw(&client, &mut composer), (true, 2, 2));
}

#[test]
fn a_reopened_chat_asks_once_how_its_background_tasks_ended() {
    crate::install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18655".into(),
        token: "test".into(),
        oauth: false,
        profile: "default".into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    // The gateway pushes changes, so an idle chat is not asked about its subagents.
    client.mail.pushes = true;
    let chat = &mut client.tabs[0].chat;
    (chat.id, chat.stored) = ("sess-1".into(), "sess-1".into());
    let mut polls = SubagentPollState::default();
    let mut asked = |client: &mut Client| {
        while rx.try_recv().is_ok() {}
        for _ in 0..3 {
            sync_client_hydration(client, &mut polls, true, Instant::now());
        }
        let sent = std::iter::from_fn(|| rx.try_recv().ok());
        let lists =
            sent.filter(|c| matches!(c, Command::Rpc { method, .. } if method == "subagent.list"));
        lists.count()
    };
    assert_eq!(asked(&mut client), 0);
    let payload = json!({
        "name": "delegate_task", "tool_call_id": "call-1", "args": {"goal": "Audit"},
        "result": {"status": "dispatched", "delegation_id": "deleg_a"}
    });
    let done = json!({"type": "tool.complete", "payload": payload});
    client.tabs[0].chat.receive(&done);
    assert_eq!(asked(&mut client), 1);
    assert_eq!(asked(&mut client), 0);
}

#[test]
fn tray_clears_when_subagents_end_before_next_roster_read() {
    use crate::live_client::sync::SUBAGENT_LIST_BACKSTOP;
    use std::time::Duration;
    use wings_protocol::core::Tab;

    crate::install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18655".into(),
        token: "test".into(),
        oauth: false,
        profile: "default".into(),
    });
    let connect = |client: &mut Client, rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
        client.event(Event::Connecting("dial".into()));
        client.event(Event::Connected);
        while rx.try_recv().is_ok() {}
    };
    connect(&mut client, &mut rx);
    client.mail.pushes = true;
    (client.tabs[0].chat.id, client.tabs[0].chat.stored) = ("rt-1".into(), "s1".into());
    let mut t2 = Tab::new(2);
    t2.profile = "default".into();
    (t2.chat.id, t2.chat.stored) = ("rt-2".into(), "s2".into());
    client.tabs.push(t2);

    let send_roster =
        |client: &mut Client,
         at: Instant,
         rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
            while rx.try_recv().is_ok() {}
            client.refresh_live_work_rosters(&["default".into()], at);
            std::iter::from_fn(|| rx.try_recv().ok())
                .find_map(|c| match c {
                    Command::Rpc { id, method, .. } if method == "subagent.roster" => Some(id),
                    _ => None,
                })
                .expect("subagent.roster rpc")
        };
    let reply_roster = |client: &mut Client, id: u64, sessions: serde_json::Value| {
        client.event(Event::Result {
            id,
            result: Ok(json!({ "sessions": sessions })),
        });
    };
    let notify = |client: &mut Client, runtime: &str, kind: &str, id: &str, status: &str| {
        client.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": kind,
                "session_id": runtime,
                "payload": { "subagent_id": id, "goal": "Scan", "status": status },
            }),
        });
    };
    let task = |id: &str| json!({ "subagent_id": id, "goal": "Scan", "status": "running", "started_at": 1.0 });

    // Both s1 and neighboring s2 have 2 running subagents in the roster read sent before events.
    let before = Instant::now() - Duration::from_secs(120);
    let rid = send_roster(&mut client, before, &mut rx);
    reply_roster(
        &mut client,
        rid,
        json!([
            { "session_id": "s1", "subagents": 2, "background": 0, "tasks": [task("a"), task("b")] },
            { "session_id": "s2", "subagents": 2, "background": 0, "tasks": [task("c"), task("d")] },
        ]),
    );
    notify(&mut client, "rt-1", "subagent.start", "a", "running");
    notify(&mut client, "rt-1", "subagent.start", "b", "running");

    let mut polls = SubagentPollState::default();
    // Run the initial hydration while `a` and `b` are active, without answering `subagent.list`,
    // so `feed.listed` remains false and only the initial `runstate_dirty` flag is drained.
    sync_client_hydration(&mut client, &mut polls, true, before);
    while rx.try_recv().is_ok() {}
    let mut composer = ComposerState::default();
    let sync_ix = |client: &Client,
                   ix: usize,
                   polls: &mut SubagentPollState,
                   composer: &mut ComposerState| {
        sync_tab_subagents(
            client,
            &client.tabs[ix],
            polls,
            &mut composer.subagents,
            9_000,
        );
        (
            composer.subagents.count(),
            composer.subagents.seed_count,
            has_dock(composer),
        )
    };
    assert_eq!(sync_ix(&client, 0, &mut polls, &mut composer).0, 2);
    assert!(has_dock(&composer));

    // One finishes: tray stays at 1 while the second still works.
    notify(&mut client, "rt-1", "subagent.complete", "a", "completed");
    assert_eq!(sync_ix(&client, 0, &mut polls, &mut composer).0, 1);
    assert!(has_dock(&composer));

    // Both finish with NO new roster read: tray and dock clear immediately.
    notify(&mut client, "rt-1", "subagent.complete", "b", "completed");
    assert_eq!(
        sync_ix(&client, 0, &mut polls, &mut composer),
        (0, 0, false)
    );

    // Idle ticks do not fire redundant `subagent.list` polls from the stale roster.
    polls.last_list_poll = Some(before);
    while rx.try_recv().is_ok() {}
    tick_client_polls(
        &mut client,
        &mut polls,
        false,
        true,
        None,
        before + SUBAGENT_LIST_BACKSTOP,
    );
    let extra = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|c| matches!(c, Command::Rpc { method, .. } if method == "subagent.list"))
        .count();
    assert_eq!(extra, 0);

    // Neighboring chat s2 keeps its 2 subagents intact.
    assert_eq!(sync_ix(&client, 1, &mut polls, &mut composer), (2, 2, true));

    // An in-flight roster asked before e/f finished cannot resurrect them when it replies later.
    let stale_at = Instant::now();
    let rid3 = send_roster(&mut client, stale_at, &mut rx);
    notify(&mut client, "rt-1", "subagent.start", "e", "running");
    notify(&mut client, "rt-1", "subagent.start", "f", "running");
    notify(&mut client, "rt-1", "subagent.complete", "e", "completed");
    notify(&mut client, "rt-1", "subagent.complete", "f", "completed");
    reply_roster(
        &mut client,
        rid3,
        json!([
            { "session_id": "s1", "subagents": 2, "background": 0, "tasks": [task("e"), task("f")] },
        ]),
    );
    assert_eq!(
        sync_ix(&client, 0, &mut polls, &mut composer),
        (0, 0, false)
    );

    // After reconnect, a newer roster read brings running subagents back.
    client.event(Event::Disconnected("drop".into()));
    polls.on_disconnect();
    client.force_reconnect();
    connect(&mut client, &mut rx);
    let after = Instant::now() + Duration::from_secs(1);
    let rid2 = send_roster(&mut client, after, &mut rx);
    reply_roster(
        &mut client,
        rid2,
        json!([
            { "session_id": "s1", "subagents": 2, "background": 0, "tasks": [task("g"), task("h")] },
        ]),
    );
    assert_eq!(sync_ix(&client, 0, &mut polls, &mut composer), (2, 2, true));
}
