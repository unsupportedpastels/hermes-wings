use gpui::TestAppContext;
use serde_json::{Value, json};
use wings_sidebar::model::ChatRowModel;

use super::*;
use crate::plugin_host::tests::{Live, live};

fn pinned(live: &mut Live, ids: &[&str]) {
    let row = |id: &&str| ChatRowModel {
        id: (*id).to_owned(),
        pinned: true,
        ..ChatRowModel::default()
    };
    let rows = ids.iter().map(row).collect();
    live.edit(|ws, _, _| ws.workspace.sidebar.pinned = rows);
}

fn reply(live: &Live, id: &str) -> Value {
    let all = live.posted("reply");
    all.into_iter().find(|r| r["id"] == id).expect("reply")
}

#[gpui::test]
fn a_setting_is_applied_and_reported_back(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let set = |live: &mut Live, id: &str, key: &str, value: Value| {
        live.report(json!({ "op": "setSetting", "id": id, "key": key, "value": value }));
        reply(live, id)["ok"] == true
    };
    let key = "reasoning.collapsedByDefault";
    assert!(set(&mut live, "1", key, json!("false")));
    live.edit(|ws, _, _| assert!(!ws.workspace.transcript.reasoning_collapsed_by_default));
    let state = live.posted("state").pop().expect("state");
    assert_eq!(state["settings"][key], "false");
    assert!(!set(&mut live, "2", "hermes.desktop.keybinds", json!("{}")));
    assert!(!set(&mut live, "3", "chatTextScale", json!({ "a": 1 })));
}

#[gpui::test]
fn chats_are_ordered_and_colored(cx: &mut TestAppContext) {
    let mut live = live(cx);
    pinned(&mut live, &["a", "b", "c"]);
    live.report(json!({ "op": "session", "do": "reorder", "ids": ["x", "y"] }));
    live.report(json!({ "op": "session", "do": "reorderPinned", "ids": ["c", "a"] }));
    let color = SessionColor::ALL[0].as_str();
    live.report(json!({ "op": "session", "do": "color", "sessionId": "a", "color": color }));
    live.report(json!({ "op": "session", "do": "color", "sessionId": "b", "color": "url(x)" }));
    live.edit(|ws, _, _| {
        let sidebar = &ws.workspace.sidebar;
        assert_eq!(sidebar.filter.session_order, ["x", "y"]);
        assert_eq!(sidebar.filter.pinned_order, ["c", "b", "a"]);
        assert_eq!(sidebar.session_colors.len(), 1);
        assert_eq!(sidebar.session_colors["a"], SessionColor::ALL[0]);
    });
    let out = live.requests();
    assert!(out.is_empty(), "ordering asks the gateway nothing: {out:?}");
}

#[gpui::test]
fn agents_of_other_gateways_are_not_listed(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.edit(|ws, _, _| {
        let here = ws.workspace.connection_id.clone();
        ws.secondary.upstream().set_roster_snapshot(
            json!([
                { "connectionId": here, "profile": "mine" },
                { "connectionId": "elsewhere", "profile": "theirs" },
            ]),
            json!([{ "connectionId": here }, { "connectionId": "elsewhere" }]),
        );
    });
    live.report(json!({ "op": "agents", "id": "1" }));
    let roster = reply(&live, "1")["value"].clone();
    let agents = roster["agents"].as_array().expect("agents");
    assert_eq!((agents.len(), &agents[0]["profile"]), (1, &json!("mine")));
    assert_eq!(roster["sources"].as_array().map(Vec::len), Some(1));
}

#[gpui::test]
fn a_pin_is_kept_and_placed_where_asked(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut live = live(cx);
    pinned(&mut live, &["a", "b"]);
    live.edit(|ws, _, _| {
        ws.workspace.active_profile = "default".into();
        let pins = &mut ws.live.cached_pinned;
        pins.insert("default".into(), Default::default());
    });
    let pin = |live: &mut Live, yes: bool| {
        // The window returns to its own connection after a pin, and here it has none.
        live.edit(|ws, _, _| {
            let nobody = crate::live_client::direct_conn("http://127.0.0.1:9".into(), "t".into());
            ws.secondary.upstream().set_connection(Some(nobody));
        });
        let pin =
            json!({ "op": "session", "do": "pin", "sessionId": "c", "pinned": yes, "index": 1 });
        live.report(pin);
        live.edit(|ws, _, _| ws.live.cached_pinned["default"].contains("c"))
    };
    assert!(pin(&mut live, true));
    live.edit(|ws, _, _| {
        assert_eq!(ws.workspace.sidebar.filter.pinned_order, ["a", "c", "b"]);
    });
    assert!(!pin(&mut live, false));
}
