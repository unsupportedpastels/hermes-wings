//! A link of several words in a group chat message is one link.

use gpui::{Modifiers, TestAppContext, px, size};
use serde_json::json;

use super::parity_tests::{Live, draw, room};

const URL: &str = "https://example.test/market";

#[gpui::test]
fn a_room_message_draws_one_link_under_the_pointer(cx: &mut TestAppContext) {
    let _live = Live::on();
    let event = |seq: u64, kind: &str, actor: serde_json::Value| {
        json!({
            "seq": seq,
            "event_id": format!("e{seq}"),
            "room_id": "r1",
            "kind": kind,
            "actor": actor,
            "payload": { "text": format!("Ready: [Open the Agents Market]({URL}) now.") }
        })
    };
    let events = json!([
        event(1, "message.user", json!({ "kind": "user", "id": "u1" })),
        event(
            2,
            "message.member",
            json!({ "kind": "member", "member_id": "ada" })
        ),
    ]);
    let (win, mut vcx, _rx) = room(cx, json!({ "running": false }), events);
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(720.0)));
    draw(win, &mut vcx);
    draw(win, &mut vcx);
    let all = win.read_with(&vcx, |ws, _| {
        let room = ws.group_chats.active_room.as_ref().unwrap();
        room.selection.debug_link_bounds()
    });
    let all = all.unwrap();
    let links: Vec<_> = all.iter().filter(|(url, _)| url == URL).collect();
    assert!(!links.is_empty() && links.len() % 4 == 0, "{all:?}");
    for words in links.chunks(4) {
        let want = f32::from(words[3].1.right() - words[0].1.left());
        for (_, word) in words {
            vcx.simulate_mouse_move(word.center(), None, Modifiers::none());
            vcx.run_until_parked();
            let (lines, by) = vcx.update(|w, _| (w.painted_underlines(), w.scale_factor()));
            assert_eq!(lines.len(), 1, "{lines:?}");
            let wide = lines[0].bounds.size.width.as_f32() / by;
            assert!((wide - want).abs() < 1.5, "{wide} of {want}");
        }
    }
}
