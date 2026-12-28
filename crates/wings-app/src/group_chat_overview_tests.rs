//! The Overview beside an open group chat.

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use wings_overview::group::GroupTone;
use wings_overview::model::{ItemFilter, OverviewAction};
use wings_protocol::groups::attachments as ga;
use wings_shell::model::ShellAction;

use super::super::attachments::tests::{ATT_ID, caps, drain, upd};
use super::super::parity_tests::{Live, click, draw, member, room, waiting};
use super::{build, items_of, links};
use crate::workspace::WingsWorkspace as Ws;

fn opened(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, window, cx| {
        if !ws.shell.overview_open {
            ws.handle_shell_action(ShellAction::ToggleOverview, window, cx);
        }
    })
    .unwrap();
    draw(win, vcx);
}

fn busy() -> Value {
    json!({ "running": true, "working": true, "member_activity": [
        { "member_id": "ada", "status": "running", "tool": "terminal", "thread_id": "t1" }
    ] })
}

#[gpui::test]
fn an_open_group_has_its_own_overview(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, busy(), json!([]));
    let _ = drain(&mut rx);
    opened(win, &mut vcx);
    assert!(vcx.debug_bounds("group-overview").is_some());
    assert!(vcx.debug_bounds("overview-agent-card").is_none());
    assert!(vcx.debug_bounds("group-overview-face-ada").is_some());
    assert!(vcx.debug_bounds("group-overview-more").is_none());
    assert!(vcx.debug_bounds("overview-needs-section").is_none());
    upd(win, &mut vcx, |ws, _| {
        let group = build(ws, ws.group_chats.active_room.as_ref().unwrap());
        assert_eq!(
            (group.status.as_str(), group.tone),
            ("Ada working", GroupTone::Working)
        );
        let states: Vec<_> = group
            .members
            .iter()
            .map(|m| (m.state.as_str(), m.tone))
            .collect();
        assert!(group.members[0].says.starts_with("terminal"));
        assert_eq!(
            states,
            [("Working", GroupTone::Working), ("Idle", GroupTone::Ready)]
        );
    });
    assert!(
        drain(&mut rx).is_empty(),
        "it shows what the chat already knows"
    );
}

#[gpui::test]
fn the_name_shows_and_hides_the_overview(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    opened(win, &mut vcx);
    click(&mut vcx, "group-room-title");
    assert!(vcx.debug_bounds("group-overview").is_none());
    click(&mut vcx, "group-room-title");
    assert!(vcx.debug_bounds("group-overview").is_some());
}

#[gpui::test]
fn eight_agents_show_four_faces_and_how_many_more(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    upd(win, &mut vcx, |ws, _| {
        let ids = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let all: Vec<_> = ids.map(|id| member(id, id)).into();
        let active = ws.group_chats.active_room.as_mut().unwrap();
        let r = json!({ "room_id": "r1", "name": "Ops", "members": all });
        active.room = Some(serde_json::from_value(r).unwrap());
    });
    opened(win, &mut vcx);
    let left = |vcx: &mut VisualTestContext, s| vcx.debug_bounds(s).map(|b| b.left());
    let a = left(&mut vcx, "group-overview-face-a").unwrap();
    let d = left(&mut vcx, "group-overview-face-d").unwrap();
    assert!(a < d, "the first agent is on the left");
    assert!(vcx.debug_bounds("group-overview-face-e").is_none());
    assert!(vcx.debug_bounds("group-overview-more").is_some());
    assert!(vcx.debug_bounds("group-overview-member-h").is_some());
}

#[gpui::test]
fn what_needs_the_user_comes_first_and_a_press_stays_in_the_group(cx: &mut TestAppContext) {
    let _live = Live::on();
    let driver = json!({ "running": true, "pending_actions": [waiting("retry")] });
    let (win, mut vcx, mut rx) = room(cx, driver, json!([]));
    opened(win, &mut vcx);
    assert!(vcx.debug_bounds("overview-needs-section").is_some());
    upd(win, &mut vcx, |ws, _| {
        let group = build(ws, ws.group_chats.active_room.as_ref().unwrap());
        assert_eq!(group.tone, GroupTone::Attention);
        assert_eq!(
            group.panel.needs_you[0].title,
            "Ada\u{2019}s turn has not finished. Retry it?"
        );
    });
    let _ = drain(&mut rx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_overview_action(OverviewAction::OpenNeedsYou("t1".into()), w, cx);
        assert!(ws.group_chats.active_room.is_some());
    })
    .unwrap();
    assert!(drain(&mut rx).is_empty());
}

#[gpui::test]
fn the_purpose_opens_the_settings(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    upd(win, &mut vcx, |ws, _| {
        let meta = &mut ws.group_chats.active_room.as_mut().unwrap().state_meta;
        meta.context = Some(serde_json::from_value(json!({ "purpose": "Ship it" })).unwrap());
    });
    opened(win, &mut vcx);
    click(&mut vcx, "group-overview-purpose");
    assert!(vcx.debug_bounds("group-settings-dialog").is_some());
}

fn shared() -> Value {
    json!([
        { "seq": 1, "event_id": "e1", "kind": "message.user", "payload": {
            "text": "see https://docs.example.test/a/, and (http://b.example.test/x?q=1).",
            "attachments": [{ "attachment_id": ATT_ID, "event_id": "e1", "kind": "file",
                "name": "plan.md", "mime": "text/markdown", "size": 4 }] } },
        { "seq": 2, "event_id": "e2", "kind": "turn.settled",
          "payload": { "text": "https://no.example.test/x" } },
        { "seq": 3, "event_id": "e3", "kind": "message.member", "payload": {
            "text": "again https://docs.example.test/a/ and https://" } }
    ])
}

#[gpui::test]
fn files_and_links_are_listed_and_a_file_is_downloaded(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), shared());
    upd(win, &mut vcx, |ws, _| {
        let all = [ga::METHOD_GROUPS_ATTACHMENT_DOWNLOAD];
        ws.group_chats.last_capabilities = Some(caps(&all, None));
    });
    opened(win, &mut vcx);
    let _ = drain(&mut rx);
    win.update(&mut vcx, |ws, w, cx| {
        let id = format!("file:e1:{ATT_ID}");
        ws.handle_overview_action(OverviewAction::OpenItem(id), w, cx);
        ws.handle_overview_action(OverviewAction::SetItemFilter(ItemFilter::Files), w, cx);
        let group = build(ws, ws.group_chats.active_room.as_ref().unwrap());
        assert_eq!(group.panel.filtered_items().len(), 1);
        assert_eq!(ws.workspace.overview.item_filter, ItemFilter::All);
    })
    .unwrap();
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, ga::METHOD_GROUPS_ATTACHMENT_DOWNLOAD);
    assert_eq!(sent[0].2["attachment_id"], ATT_ID);
}

#[test]
fn items_are_newest_first_and_each_only_once() {
    let items = items_of(&serde_json::from_value::<Vec<_>>(shared()).unwrap());
    let shown: Vec<_> = items
        .items
        .iter()
        .map(|i| (i.label.as_str(), i.badge.as_str()))
        .collect();
    let docs = ("docs.example.test/a", "LINK");
    assert_eq!(
        shown,
        [docs, ("plan.md", "MD"), ("b.example.test/x", "LINK")]
    );
    assert_eq!((items.file_count, items.web_count), (1, 2));
    assert!(links("httpx http:// \u{e9}https://").is_empty());
}

#[gpui::test]
fn the_three_dot_menu_hides_the_panel_of_a_group_too(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    opened(win, &mut vcx);
    click(&mut vcx, "overview-more");
    draw(win, &mut vcx);
    click(&mut vcx, "overview-more-hide");
    draw(win, &mut vcx);
    assert!(vcx.debug_bounds("group-overview").is_none());
}

#[gpui::test]
fn reload_in_the_chat_menu_reads_the_group_again(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    let _ = drain(&mut rx);
    win.update(&mut vcx, |ws, window, cx| {
        assert!(crate::palette::run(ws, "palette:reload-chat", window, cx));
    })
    .unwrap();
    assert!(!drain(&mut rx).is_empty());
}

#[gpui::test]
fn a_card_of_a_group_counts_as_waiting(cx: &mut TestAppContext) {
    let _live = Live::on();
    let state = json!({ "running": true, "pending_actions": [waiting("approval")] });
    let (win, mut vcx, _rx) = room(cx, state, json!([]));
    win.update(&mut vcx, |ws, _, cx| {
        assert!(crate::narrow_glue::card_waits(ws, cx));
        ws.group_chats.active_room = None;
        assert!(!crate::narrow_glue::card_waits(ws, cx));
    })
    .unwrap();
}
