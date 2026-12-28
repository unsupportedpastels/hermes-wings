use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::api::{Command, Connection};

fn rpcs(rx: &mut UnboundedReceiver<Command>, method: &str) -> Vec<u64> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method: m, .. } if m == method => Some(id),
            _ => None,
        })
        .collect()
}

fn online() -> (Client, UnboundedReceiver<Command>, u64) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:9".into(),
        token: "tok".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    let first = rpcs(&mut rx, "profiles.list")[0];
    (client, rx, first)
}

fn list(bot: Value) -> Value {
    json!({"profiles": [
        {"name": "alpha", "last_session": {"id": "s9"}, "canonical_session": null,
         "worker_session": null, "ui_meta": {"hermes-bots": bot}},
        {"name": "default", "is_default": true, "last_session": null,
         "canonical_session": null, "worker_session": null}]})
}

fn reply(client: &mut Client, id: u64, v: Value) {
    client.event(Event::Result { id, result: Ok(v) });
}

fn section(id: &str, name: &str) -> SectionRef {
    SectionRef {
        id: id.into(),
        name: name.into(),
    }
}

#[test]
fn a_write_keeps_what_others_stored_and_names_the_revision_it_read() {
    let mut stored = list(json!({"color": "teal", "pinned": true, "chat": "x",
                                 "sectionId": "a", "sectionName": "A"}));
    let patch = BotMetaPatch {
        section: Some(Some(section("b", "Bee"))),
        ..BotMetaPatch::default()
    };
    let want = json!({"color": "teal", "pinned": true, "sectionId": "b", "sectionName": "Bee"});
    let params = configure_params(&stored, "alpha", &patch).unwrap();
    assert_eq!(
        params,
        json!({"name": "alpha", "ui_meta": {"hermes-bots": want}})
    );

    stored["profiles"][0]["ui_meta_revisions"] = json!({"hermes-bots": 7});
    let params = configure_params(&stored, "alpha", &patch).unwrap();
    assert_eq!(
        params["ui_meta_expected_revisions"],
        json!({"hermes-bots": 7})
    );
    stored["profiles"][0]["ui_meta_revisions"] = json!({});
    let params = configure_params(&stored, "alpha", &patch).unwrap();
    assert_eq!(
        params["ui_meta_expected_revisions"],
        json!({"hermes-bots": 0})
    );

    let out = BotMetaPatch {
        section: Some(None),
        ..BotMetaPatch::default()
    };
    let params = configure_params(&stored, "alpha", &out).unwrap();
    assert_eq!(params["ui_meta"]["hermes-bots"]["sectionId"], Value::Null);
    assert_eq!(configure_params(&stored, "gone", &patch), None);
}

#[test]
fn replies_are_told_apart() {
    let read = |applied: Value| SaveReply::read(&json!({"applied": applied}));
    assert_eq!(read(json!({"ui_meta": true})), SaveReply::Saved);
    assert_eq!(
        read(json!({"ui_meta_conflicts": {"hermes-bots": 3}})),
        SaveReply::Conflict
    );
    assert_eq!(read(json!({"ui_meta": false})), SaveReply::Refused);
    assert_eq!(
        SaveReply::read(&json!({"ok": true})),
        SaveReply::Unsupported
    );
}

#[test]
fn a_list_asked_for_before_a_change_does_not_undo_it() {
    let (mut client, mut rx, first) = online();
    reply(&mut client, first, list(json!({"pinned": false})));
    assert_eq!(
        client.bots.get("alpha").unwrap().recent_chat.as_deref(),
        Some("s9")
    );

    client.refresh_agents();
    let early = rpcs(&mut rx, "profiles.list")[0];
    let pinned = BotMeta {
        pinned: true,
        ..BotMeta::default()
    };
    client.hold_bot_meta("alpha", pinned);
    client.settle_bot_meta("alpha");
    reply(&mut client, early, list(json!({"pinned": false})));
    assert!(client.bots.get("alpha").unwrap().pinned, "late reply");

    client.refresh_agents();
    let later = rpcs(&mut rx, "profiles.list")[0];
    reply(&mut client, later, list(json!({"pinned": false})));
    assert!(
        !client.bots.get("alpha").unwrap().pinned,
        "a newer list counts"
    );
}

#[test]
fn a_new_connection_ends_a_hold_left_open() {
    let (mut client, mut rx, first) = online();
    reply(&mut client, first, list(json!({"pinned": true})));
    client.hold_bot_meta("alpha", BotMeta::default());
    client.release_bot_metas();
    client.refresh_agents();
    let id = rpcs(&mut rx, "profiles.list")[0];
    reply(&mut client, id, list(json!({"pinned": true})));
    assert!(client.bots.get("alpha").unwrap().pinned);
}

#[test]
fn the_same_list_again_changes_nothing() {
    let (mut client, mut rx, first) = online();
    reply(&mut client, first, list(json!({"pinned": true})));
    let seen = client.bots.revision();
    client.refresh_agents();
    let id = rpcs(&mut rx, "profiles.list")[0];
    reply(&mut client, id, list(json!({"pinned": true})));
    assert_eq!(client.bots.revision(), seen);
}

#[test]
fn only_screen_tools_report_an_agent_at_its_screen() {
    let (mut client, _rx, _) = online();
    let start = |tool: &str, kind: &str| Event::Notification {
        method: "event".into(),
        params: json!({"type": kind, "profile": "alpha", "payload": {"name": tool}}),
    };
    client.event(start("terminal", "tool.start"));
    client.event(start("computer_use", "tool.complete"));
    assert_eq!(client.take_screen_starts(), Vec::<String>::new());
    client.event(start("computer_use", "tool.start"));
    client.event(start("browser_click", "tool.start"));
    assert_eq!(client.take_screen_starts(), ["alpha"]);
    assert_eq!(client.take_screen_starts(), Vec::<String>::new());
}

#[test]
fn groups_are_joined_and_left_on_what_the_gateway_holds() {
    let list = |bot: Value| {
        json!({"profiles": [{"name": "ada", "ui_meta": {"hermes-bots": bot},
                             "ui_meta_revisions": {"hermes-bots": 4}}]})
    };
    let edit = |bot: Value, groups: &[(&str, bool)]| {
        let patch = BotMetaPatch {
            groups: groups
                .iter()
                .map(|(g, on)| ((*g).to_owned(), *on))
                .collect(),
            ..BotMetaPatch::default()
        };
        let sent = configure_params(&list(bot), "ada", &patch).unwrap();
        sent["ui_meta"]["hermes-bots"].clone()
    };
    // A single name from an older app counts until there is a list.
    let old = json!({"group": "Ops", "color": "red"});
    assert_eq!(
        edit(old, &[("Research", true)]),
        json!({"group": "Ops", "groups": ["Ops", "Research"], "color": "red"})
    );
    let both = json!({"group": "x", "groups": ["Ops", " Ops ", 3, "Lab"]});
    assert_eq!(
        parse_bot_metas(&list(both.clone()))["ada"].groups,
        ["Ops", "Lab"]
    );
    assert_eq!(
        edit(both, &[("Ops", false), ("Lab", false)]),
        json!({"group": null, "groups": []})
    );
    // Other changes leave the groups as they are.
    let pin = BotMetaPatch {
        pinned: Some(true),
        ..BotMetaPatch::default()
    };
    let sent = configure_params(&list(json!({"group": "Ops"})), "ada", &pin).unwrap();
    assert_eq!(
        sent["ui_meta"]["hermes-bots"],
        json!({"group": "Ops", "pinned": true})
    );
}
