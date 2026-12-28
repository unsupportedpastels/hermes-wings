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
