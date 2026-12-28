use gpui::TestAppContext;
use serde_json::{Value, json};
use wings_sidebar::model::ChatRowModel;

use super::*;
use crate::plugin_host::tests::{Live, live};

fn mark(area: &str, key: &str, text: &str) -> Value {
    json!({ "pluginId": "p", "id": "a--0", "area": area, "key": key, "text": text })
}

fn themes() -> Value {
    let colors = json!({ "background": "#102030", "foreground": "#ffffff", "primary": "#ff8800" });
    json!([
        { "name": "night", "label": "Night", "colors": colors },
        { "name": "portal", "label": "Mine now", "colors": colors },
        { "name": "broken", "label": "Broken", "colors": {} },
    ])
}

fn report(live: &mut Live, mut what: Value) {
    what["op"] = json!("contributions");
    live.report(what);
}

#[gpui::test]
fn the_document_hears_what_is_on_screen_only_when_asked(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let row = ChatRowModel {
        id: "live-1".into(),
        lineage_root_id: Some("root-1".into()),
        ..ChatRowModel::default()
    };
    live.edit(|ws, _, cx| {
        ws.workspace.sidebar.pinned = vec![row];
        cx.notify();
    });
    assert!(live.posted("views").is_empty());
    report(
        &mut live,
        json!({ "wants": { "rows": true, "chats": true } }),
    );
    let views = live.posted("views").pop().expect("views");
    assert_eq!(views["rows"], json!(["root-1"]));
    assert_eq!(views["chats"][0]["sessionId"], "sess-1");
    assert_eq!(views["models"], json!([]), "not asked for");
    let sent = live.posted("views").len();
    live.edit(|_, _, cx| cx.notify());
    assert_eq!(live.posted("views").len(), sent, "nothing changed");
}

#[gpui::test]
fn marks_reach_their_own_chat_row_and_model(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let marks = json!([
        mark("composer.top", "sess-1", "Banner"),
        mark("composer.top", "other", "Not here"),
        mark("chat.empty", "sess-1", "Say hi"),
        mark("sessionRow.trailing", "root-1", "VIP"),
        { "pluginId": "../x", "id": "a", "area": "composer.top", "key": "sess-1", "text": "bad" },
    ]);
    let models = json!([{ "provider": "p", "model": "m", "badge": "$3", "icon": "" }]);
    report(&mut live, json!({ "marks": marks, "models": models }));
    live.edit(|ws, _, _| {
        let top = &ws.workspace.composer.plugin_top;
        assert_eq!((top.len(), top[0].text.as_str()), (1, "Banner"));
        let empty = ws.workspace.transcript.plugin_empty.as_ref();
        assert_eq!(empty.map(|m| m.text.as_str()), Some("Say hi"));
    });
    let shown = plugin_marks::current();
    assert_eq!(shown.row_trailing["root-1"][0].text, "VIP");
    assert_eq!(shown.models[&("p".to_owned(), "m".to_owned())].badge, "$3");
    let row = ChatRowModel {
        id: "root-1".into(),
        title: "A chat".into(),
        ..ChatRowModel::default()
    };
    live.edit(|ws, _, cx| {
        ws.workspace.sidebar.pinned = vec![row];
        ws.workspace.transcript.has_session = true;
        cx.notify();
    });
    let drawn = |live: &mut Live, name: &'static str| {
        live.draw();
        live.cx.debug_bounds(name).is_some()
    };
    assert!(drawn(&mut live, "plugin-chat-empty"));
    assert!(drawn(&mut live, "plugin-row-mark"));
    live.edit(|_, window, cx| crate::plugin_host::restart(window, cx));
    assert!(!drawn(&mut live, "plugin-row-mark"));
    live.edit(|ws, _, _| assert!(ws.workspace.composer.plugin_top.is_empty()));
    assert_eq!(
        *plugin_marks::current(),
        PluginMarks::default(),
        "gone with the page"
    );
}

#[gpui::test]
fn an_attach_row_inserts_into_the_window_it_was_clicked_in(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let other = live.second_window();
    let area = "composer.attachments";
    other
        .update(&mut live.cx, |_, _, cx| run(area, "p", "row", cx))
        .expect("window");
    assert_eq!(live.posted("invoke")[0]["area"], area);
    let op = json!({ "op": "composer", "id": "1", "composerOp": "insertText", "sessionId": "", "text": "ABC-1" });
    live.report(op);
    let draft = |ws: &WingsWorkspace| ws.workspace.composer.text.clone();
    assert_eq!(live.edit(|ws, _, _| draft(ws)), "");
    let there = other.update(&mut live.cx, |ws, _, _| draft(ws));
    assert_eq!(there.expect("window"), "ABC-1");
}

#[gpui::test]
fn a_contributed_theme_can_be_picked_and_leaves_with_its_plugin(cx: &mut TestAppContext) {
    let mut live = live(cx);
    report(&mut live, json!({ "themes": themes() }));
    let rows = live.edit(|ws, _, _| {
        let theme = |id: &str| id.starts_with("plugin:theme:");
        let all = ws.shell.commands.iter().filter(|c| theme(&c.id));
        all.map(|c| c.label.clone()).collect::<Vec<_>>()
    });
    assert_eq!(
        rows,
        ["Night"],
        "no broken theme, and no other look for a built-in name"
    );
    live.edit(|ws, _, cx| pick_theme(ws, "night", cx));
    live.edit(|ws, _, _| assert!(ws.skin == "night" && ws.theme.has_custom_skin()));
    // A reload brings it back in time.
    report(&mut live, json!({ "themes": [] }));
    live.wait(Duration::from_secs(1));
    report(&mut live, json!({ "themes": themes() }));
    live.wait(RELOAD_GRACE);
    live.edit(|ws, _, _| assert_eq!(ws.skin, "night"));
    report(&mut live, json!({ "themes": [] }));
    live.wait(RELOAD_GRACE * 2);
    live.edit(|ws, _, _| assert_eq!(ws.skin, crate::DEFAULT_SKIN));
}

#[test]
fn attach_slots_drop_blank_deduplicate_and_cap() {
    let mut raw = vec![
        json!({ "pluginId": "p", "id": "color-only", "text": "   ", "color": "#ff0000" }),
        json!({ "pluginId": "p", "id": "dup", "text": "First" }),
        json!({ "pluginId": "p", "id": "dup", "text": "Second" }),
    ];
    for i in 0..(MAX_ATTACH_ROWS + 8) {
        raw.push(json!({ "pluginId": "p", "id": format!("r{i}"), "text": format!("Row {i}") }));
    }
    let slots = Slots::parse(&json!({ "attach": raw }));
    assert_eq!(slots.marks.attach.len(), MAX_ATTACH_ROWS);
    assert_eq!(slots.marks.attach[0].id, "dup");
    assert_eq!(slots.marks.attach[0].text, "First");
    assert_eq!(slots.marks.attach[1].id, "r0");
}
