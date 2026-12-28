//! Purpose, shared notes and who answers, changed through the dialog.

use gpui::{Focusable, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use wings_protocol::groups_room as gr;

use super::super::attachments::tests::{drain, reply, upd};
use super::super::parity_tests::{Live, click, draw, room};
use crate::workspace::WingsWorkspace as Ws;

fn with_context(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, context: Value) {
    upd(win, vcx, |ws, _| {
        let meta = &mut ws.group_chats.active_room.as_mut().unwrap().state_meta;
        meta.context = Some(serde_json::from_value(context).unwrap());
    });
    draw(win, vcx);
}

/// From the purpose in the Overview, which the group's name opens.
fn open(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) {
    let shown = win.update(vcx, |ws, _, _| ws.shell.overview_open).unwrap();
    if !shown {
        click(vcx, "group-room-title");
    }
    click(vcx, "group-overview-purpose");
}

#[gpui::test]
fn purpose_notes_and_the_lead_are_saved_together(cx: &mut TestAppContext) {
    let _live = Live::on();
    let driver = json!({ "running": true, "routing_modes": ["everyone", "lead", "auto"] });
    let (win, mut vcx, mut rx) = room(cx, driver, json!([]));
    let old = json!({ "purpose": "Old", "notes": "", "routing": "everyone" });
    with_context(win, &mut vcx, old);
    let _ = drain(&mut rx);
    open(win, &mut vcx);
    assert!(vcx.debug_bounds("group-settings-dialog").is_some());
    vcx.simulate_input(" plan");
    click(&mut vcx, "group-settings-notes");
    vcx.simulate_input("one");
    vcx.simulate_keystrokes("enter");
    vcx.simulate_input("two");
    click(&mut vcx, "group-settings-routing");
    // Everyone, automatic, Ada, Linus.
    click(&mut vcx, "group-settings-routing-3");
    assert!(vcx.debug_bounds("group-settings-routing-3").is_none());
    assert!(drain(&mut rx).is_empty());
    click(&mut vcx, "group-settings-save");
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_CONTEXT);
    let p = &sent[0].2;
    assert_eq!(
        (&p["purpose"], &p["notes"]),
        (&json!("Old plan"), &json!("one\ntwo"))
    );
    assert_eq!(
        (&p["routing"], &p["lead_member_id"]),
        (&json!("lead"), &json!("linus"))
    );

    // Refused: the words stay, and Save works again.
    reply(&mut vcx, sent[0].0, Err("no room for that".into()));
    assert!(vcx.debug_bounds("group-settings-error").is_some());
    click(&mut vcx, "group-settings-save");
    let sent = drain(&mut rx);
    assert_eq!(sent[0].2["notes"], "one\ntwo");
    reply(&mut vcx, sent[0].0, Ok(json!({ "context": {} })));
    assert!(vcx.debug_bounds("group-settings-dialog").is_none());
    let read = drain(&mut rx);
    assert_eq!(read.len(), 1, "the saved values are read back once");
    assert_eq!(read[0].1, gr::METHOD_GROUPS_STATE);
}

#[gpui::test]
fn notes_over_the_gateways_limit_cannot_be_saved(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    let long = "\u{e9}".repeat(super::MAX_NOTES_BYTES / 2 + 1);
    with_context(win, &mut vcx, json!({ "purpose": "", "notes": long }));
    let _ = drain(&mut rx);
    open(win, &mut vcx);
    // This gateway does not say who answers.
    assert!(vcx.debug_bounds("group-settings-routing").is_none());
    click(&mut vcx, "group-settings-save");
    assert!(drain(&mut rx).is_empty());
    vcx.simulate_keystrokes("escape");
    assert!(vcx.debug_bounds("group-settings-dialog").is_none());
    assert!(drain(&mut rx).is_empty());
}

#[gpui::test]
fn the_purpose_is_one_line_of_five_hundred_characters(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    with_context(win, &mut vcx, json!({ "purpose": "", "notes": "" }));
    open(win, &mut vcx);
    win.update(&mut vcx, |ws, w, cx| {
        let open = ws.group_chats.active_room.as_ref().unwrap();
        let field = &open.settings.as_ref().unwrap().purpose;
        assert!(field.read(cx).focus_handle(cx).is_focused(w));
    })
    .unwrap();
    vcx.simulate_input(&"\u{e9}".repeat(501));
    upd(win, &mut vcx, |ws, cx| {
        let open = ws.group_chats.active_room.as_ref().unwrap();
        let field = open.settings.as_ref().unwrap().purpose.read(cx);
        assert_eq!(field.text().chars().count(), 500);
    });
}
