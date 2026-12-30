use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::core::status_stack::ProfileRoster;
use crate::core::subagents::parse_live_work_roster;

/// A client whose only tab shows chat `s` of `default`.
fn client() -> Client {
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.tabs[0].profile = "default".into();
    client.tabs[0].chat.stored = "s".into();
    client
}

fn answer(client: &mut Client, profile: &str, asked_at: Instant, rows: serde_json::Value) {
    let mut roster = ProfileRoster::default();
    roster.entries = parse_live_work_roster(&json!({"sessions": rows}));
    roster.asked_at = Some(asked_at);
    client.profile_rosters.insert(profile.into(), roster);
}

fn count(client: &Client, profile: &str, id: &str) -> (usize, bool) {
    let work = client.chat_subagents(profile, id, "", &[]);
    (work.count, work.from_tab)
}

fn start(client: &mut Client, id: &str) {
    let child = json!({"subagent_id": id, "goal": "Scan", "status": "running"});
    let chat = &mut client.tabs[0].chat;
    chat.upsert_subagent_event(&child, "subagent.start");
}

#[test]
fn the_newer_of_the_open_chat_and_the_roster_speaks() {
    let mut c = client();
    let before = Instant::now();
    start(&mut c, "a");
    c.tabs[0].chat.subagent_controls.feed.hear(true);
    answer(
        &mut c,
        "default",
        before,
        json!([{"session_id": "s", "subagents": 4}]),
    );
    assert_eq!(count(&c, "default", "s"), (1, true));
    let later = Instant::now() + Duration::from_secs(1);
    answer(
        &mut c,
        "default",
        later,
        json!([{"session_id": "s", "subagents": 4}]),
    );
    assert_eq!(count(&c, "default", "s"), (4, false));
    answer(&mut c, "default", later, json!([]));
    assert_eq!(count(&c, "default", "s"), (0, false));
}

#[test]
fn a_roster_that_answered_overrules_an_older_list() {
    let mut c = client();
    let told = SessionExtras {
        delegating: 5,
        ..SessionExtras::default()
    };
    c.session_extras.insert("other".into(), told);
    assert_eq!(count(&c, "default", "other"), (5, false));
    assert_eq!(count(&c, "lab", "other"), (0, false));
    answer(&mut c, "default", Instant::now(), json!([]));
    assert_eq!(count(&c, "default", "other"), (0, false));
}

#[test]
fn another_machine_counts_apart_from_a_chat_with_the_same_id_here() {
    let mut c = client();
    let rows = json!([{"session_id": "same", "subagents": 6}]);
    let entries = parse_live_work_roster(&json!({"sessions": rows}));
    c.set_owner_roster_entries("studio", "default", entries);
    let away = crate::remote_owner::encode("studio", "default");
    assert_eq!(count(&c, &away, "same"), (6, false));
    assert_eq!(count(&c, "default", "same"), (0, false));
    let other = crate::remote_owner::encode("attic", "default");
    assert_eq!(count(&c, &other, "same"), (0, false));
}

#[test]
fn tab_seed_keeps_unheard_siblings_and_other_agents_while_dropping_finished() {
    let mut c = client();
    let mut lab = Tab::new(2);
    lab.profile = "lab".into();
    lab.chat.stored = "s".into();
    c.tabs.push(lab);

    let before = Instant::now() - Duration::from_secs(10);
    let task = |id: &str| json!({"subagent_id": id, "goal": "Scan", "status": "running"});
    answer(
        &mut c,
        "default",
        before,
        json!([{"session_id": "s", "subagents": 2, "tasks": [task("a"), task("b")]}]),
    );
    answer(
        &mut c,
        "lab",
        before,
        json!([{"session_id": "s", "subagents": 2, "tasks": [task("c"), task("d")]}]),
    );

    // Only `a` finishes before `subagent.list` has answered: `b` stays seeded.
    start(&mut c, "a");
    let done_a = json!({"subagent_id": "a", "goal": "Scan", "status": "completed"});
    c.tabs[0]
        .chat
        .upsert_subagent_event(&done_a, "subagent.complete");
    let (n, tasks) = c.tab_subagent_seed(&c.tabs[0]);
    assert_eq!(n, 1);
    assert_eq!(
        tasks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        ["b"]
    );
    // Same chat id on `lab` is untouched.
    assert_eq!(c.tab_subagent_seed(&c.tabs[1]).0, 2);

    // `subagent.list` answering clears any remaining stale seed, including taskless legacy rows.
    answer(
        &mut c,
        "default",
        before,
        json!([{"session_id": "s", "subagents": 2}]),
    );
    assert_eq!(c.tab_subagent_seed(&c.tabs[0]).0, 2);
    c.tabs[0].chat.subagent_controls.feed.hear(true);
    assert_eq!(c.tab_subagent_seed(&c.tabs[0]), (0, Vec::new()));
}
