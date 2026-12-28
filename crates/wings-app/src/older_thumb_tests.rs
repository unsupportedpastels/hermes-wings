//! Drive the mounted thumb through layouts, including one with a page already in flight.
use super::*;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::refetch_tests::harness::drain_rpcs;
use crate::workspace::workspace_scroll::tests::{WsWin, edit};
use gpui::{Modifiers, MouseButton, Pixels, Point};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::Client;
use wings_transcript::timeline_data::scrollbar_geometry;

#[path = "older_edge_anchor_tests.rs"]
mod edge_anchor;

const LEFT: MouseButton = MouseButton::Left;

/// Start the real HTTP read and hold the accepted request until the caller supplies its page.
fn request(
    client: &mut Client,
    listener: &TcpListener,
    older: bool,
) -> impl FnOnce(&mut Client) + use<> {
    request_page(
        client,
        listener,
        older,
        message,
        (!older).then_some("previous"),
    )
}

fn message(id: usize) -> serde_json::Value {
    let role = if id % 2 == 1 { "user" } else { "assistant" };
    json!({"id":id, "role":role, "content": format!("Message {id}.\n\n").repeat(8)})
}

fn request_page(
    client: &mut Client,
    listener: &TcpListener,
    older: bool,
    row: fn(usize) -> serde_json::Value,
    next: Option<&'static str>,
) -> impl FnOnce(&mut Client) + use<> {
    assert!(client.history.is_loading());
    let (tx, rx) = std::sync::mpsc::channel();
    client.poll_history(move || {
        let _ = tx.send(());
    });
    let (mut socket, _) = (0..1000)
        .find_map(|_| {
            let result = listener.accept().ok();
            if result.is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            result
        })
        .expect("history GET");
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut lines = BufReader::new(&mut socket).lines();
    let first = lines.next().unwrap().unwrap();
    assert!(
        first.starts_with("GET /api/sessions/thumb/messages?"),
        "{first}"
    );
    assert_eq!(first.contains("before_cursor=previous"), older, "{first}");
    while !lines.next().unwrap().unwrap().is_empty() {}
    move |client| {
        let ids = if older { 1..121 } else { 121..151 };
        let rows: Vec<_> = ids.map(row).collect();
        let body = json!({"session_id":"thumb", "profile":"default", "messages":rows,
            "pagination":{"order":"latest", "limit":rows.len(), "returned":rows.len(),
                "has_more":next.is_some(), "next_cursor":next}})
        .to_string();
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        client.poll_history(|| {});
        assert_eq!(client.rows().len(), if older { 150 } else { 30 });
    }
}

fn mounted(cx: &mut TestAppContext) -> (WsWin, VisualTestContext, TcpListener) {
    mounted_with(cx, message, 1280.)
}

fn mounted_with(
    cx: &mut TestAppContext,
    row: fn(usize) -> serde_json::Value,
    width: f32,
) -> (WsWin, VisualTestContext, TcpListener) {
    install_test_guards();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: format!("http://{}", listener.local_addr().unwrap()),
        profile: "default".into(),
        token: "synthetic-token".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"gateway.ready", "payload":{
            "session_authority":true,"resumed_handshake":true
        }}),
    });
    c.event(Event::Connected);
    c.list_settled = true;
    c.resume_last_session = Some(false);
    drain_rpcs(&mut rx);
    c.open_session_in_place("thumb");
    let (id, _, _) = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "session.resume")
        .unwrap();
    let resumed = json!({
        "session_id":"rt:thumb", "stored_session_id":"thumb", "profile":"default",
        "subscription_id":"sub", "replay_epoch":"ep", "last_sequence":1,"revision":1,
        "execution_generation":1, "message_count":150, "messages":[],
        "messages_omitted":true,"running":false
    });
    c.event(Event::Result {
        id,
        result: Ok(resumed),
    });
    request_page(&mut c, &listener, false, row, Some("previous"))(&mut c);
    assert!(c.history.has_older() && !c.history.is_loading() && !c.history.is_historical());
    let (w, mut v) = open_ws(
        crate::LoadedWorkspace::empty(None),
        ConnectionMode::Connected,
        (width, 800.),
        cx,
    );
    w.update(&mut v, |ws, window, cx| {
        cx.set_global(Pcg(c));
        window.activate_window();
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    edit(&w, &mut v, |ws| {
        assert!(ws.workspace.transcript.has_older);
        ws.transcript_follow
            .jump_to_offset(&ws.transcript_scroll, 2100.);
    });
    assert_eq!(scroll_pos(&w, &v).1, px(-2100.));
    assert!(!queued(&mut v));
    (w, v, listener)
}

fn queued(v: &mut VisualTestContext) -> bool {
    v.update(|_, cx| cx.global::<Pcg>().0.history.loading_older())
}

fn press(w: &WsWin, v: &mut VisualTestContext) -> Point<Pixels> {
    let lane = v.debug_bounds("portal-transcript-scrollbar").unwrap();
    let (max, y) = scroll_pos(w, v);
    eprintln!(
        "press at {y:?}, maximum {max:?}, viewport {:?}",
        lane.size.height
    );
    let geom =
        scrollbar_geometry(-f32::from(y), f32::from(max), f32::from(lane.size.height)).unwrap();
    let at = point(
        lane.center().x,
        lane.origin.y + px(geom.thumb_y + geom.thumb_h * 0.5),
    );
    v.simulate_mouse_down(at, LEFT, Modifiers::default());
    assert!(
        w.read_with(v, |ws, _| ws.workspace.transcript.scrollbar.is_dragging())
            .unwrap()
    );
    at
}

fn drag(v: &mut VisualTestContext, at: Point<Pixels>) {
    v.simulate_mouse_move(at, LEFT, Modifiers::default());
    draw_frame(v);
    assert!(v.update(|_, cx| cx.has_active_drag()));
}

fn release(w: &WsWin, v: &mut VisualTestContext, at: Point<Pixels>) {
    v.simulate_mouse_up(at, LEFT, Modifiers::default());
    v.run_until_parked();
    assert!(
        !w.read_with(v, |ws, _| ws.workspace.transcript.scrollbar.is_dragging())
            .unwrap()
    );
}

fn edge(cx: &mut TestAppContext, return_to_middle: bool) {
    let (w, mut v, listener) = mounted(cx);
    let start = press(&w, &mut v);
    drag(&mut v, point(start.x, start.y - px(8.)));
    let edge = point(
        start.x,
        v.debug_bounds("portal-transcript-scrollbar")
            .unwrap()
            .origin
            .y,
    );
    drag(&mut v, edge);
    draw_frame(&mut v);
    assert_eq!(scroll_pos(&w, &v).1, px(0.));
    assert!(
        w.read_with(&v, |ws, _| ws.workspace.transcript.scrollbar.is_dragging())
            .unwrap()
    );
    let held = queued(&mut v);
    if return_to_middle {
        drag(&mut v, start);
        assert!((f32::from(scroll_pos(&w, &v).1) + 2100.).abs() < 1.);
    }
    release(&w, &mut v, if return_to_middle { start } else { edge });
    let released = queued(&mut v);
    draw_frame(&mut v);
    let reads = v.update(|_, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let pending = c.history.loading_older();
        if pending {
            request(c, &listener, true)(c);
        }
        c.poll_history(|| {});
        assert!(!c.history.is_loading());
        assert!(listener.accept().is_err());
        usize::from(pending)
    });
    eprintln!(
        "return_to_middle={return_to_middle} held={held} released={released} older_GETs={reads}"
    );
    assert_eq!(
        (held, released, reads),
        (false, !return_to_middle, usize::from(!return_to_middle))
    );
}

#[gpui::test]
fn older_messages_skipped_when_drag_returns_to_middle(cx: &mut TestAppContext) {
    edge(cx, true);
}

#[gpui::test]
fn older_messages_load_once_on_release_at_top(cx: &mut TestAppContext) {
    edge(cx, false);
}

fn grow(ws: &mut WingsWorkspace) {
    let last = ws.workspace.transcript.messages.last_mut().unwrap();
    last.streaming = true;
    last.content.push_str(&"\n\nMore of the reply.".repeat(10));
}

fn anchor(ws: &WingsWorkspace) -> (String, f32) {
    let tr = &ws.workspace.transcript;
    let row = tr.messages.iter().find(|m| top(ws, &m.id) >= 0.).unwrap();
    let y = top(ws, &row.id);
    assert!(px(y) < ws.transcript_scroll.bounds().size.height);
    (row.id.clone(), y)
}

#[gpui::test]
fn older_messages_wheel_request_lands_during_drag(cx: &mut TestAppContext) {
    let (w, mut v, listener) = mounted(cx);
    let position = w
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    v.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(1500.))),
        modifiers: Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    draw_frame(&mut v);
    assert!(queued(&mut v));
    let complete = v.update(|_, cx| request(&mut cx.global_mut::<Pcg>().0, &listener, true));
    let start = press(&w, &mut v);
    drag(&mut v, point(start.x, start.y + px(8.)));
    let held = point(start.x, start.y + px(32.));
    drag(&mut v, held);
    let before = w.read_with(&v, |ws, _| anchor(ws)).unwrap();
    w.update(&mut v, |ws, _, cx| {
        complete(&mut cx.global_mut::<Pcg>().0);
        ws.project_client_now(cx);
        assert_eq!(ws.workspace.transcript.messages.len(), 150);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    let check = |v: &VisualTestContext| {
        let now = w.read_with(v, |ws, _| anchor(ws)).unwrap();
        eprintln!("anchor {before:?} -> {now:?}");
        assert_eq!(now.0, before.0);
        assert!((now.1 - before.1).abs() < 1.5, "{before:?} -> {now:?}");
    };
    check(&v);
    for _ in 0..2 {
        edit(&w, &mut v, grow);
        check(&v);
    }
    // A horizontal pointer move after the prepend must not undo the anchor correction.
    drag(&mut v, point(held.x + px(1.), held.y));
    check(&v);
    let away = point(held.x, held.y + px(50.));
    drag(&mut v, away);
    let moved = w.read_with(&v, |ws, _| anchor(ws)).unwrap();
    assert_ne!(moved.0, before.0);
    release(&w, &mut v, away);
    draw_frame(&mut v);
    assert_eq!(w.read_with(&v, |ws, _| anchor(ws)).unwrap(), moved);
    assert!(!queued(&mut v));
}

fn wheel(
    v: &mut VisualTestContext,
    position: Point<Pixels>,
    delta: gpui::ScrollDelta,
    control: bool,
) {
    v.simulate_event(gpui::ScrollEvent {
        position,
        delta,
        modifiers: Modifiers {
            control,
            ..Modifiers::default()
        },
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    draw_frame(v);
    assert!(v.update(|_, cx| cx.has_active_drag()));
}

fn pixels(dy: f32) -> gpui::ScrollDelta {
    gpui::ScrollDelta::Pixels(point(px(0.), px(dy)))
}

fn held_at_top(w: &WsWin, v: &mut VisualTestContext) -> Point<Pixels> {
    let start = press(w, v);
    drag(v, point(start.x, start.y - px(8.)));
    let lane = v.debug_bounds("portal-transcript-scrollbar").unwrap();
    let at = point(start.x, lane.origin.y + px(12.));
    drag(v, at);
    assert_eq!(scroll_pos(w, v).1, px(0.));
    assert!(!queued(v));
    at
}

#[gpui::test]
fn held_trackpad_at_clamp_pages_before_release_and_keeps_anchor(cx: &mut TestAppContext) {
    let (w, mut v, listener) = mounted(cx);
    let at = held_at_top(&w, &mut v);
    wheel(&mut v, at, pixels(8.), true);
    assert!(!queued(&mut v), "zoom is not paging intent");
    wheel(&mut v, at, pixels(0.75), false);
    eprintln!(
        "trackpad held: queued={} at={:?}",
        queued(&mut v),
        scroll_pos(&w, &v)
    );
    assert!(queued(&mut v), "upward trackpad input while held at zero");
    let complete = v.update(|_, cx| request(&mut cx.global_mut::<Pcg>().0, &listener, true));
    wheel(&mut v, at, pixels(12.), false);
    // While the socket is unanswered, keep reading below the edge. The page must
    // preserve this new position, not restore the original top on mouse-up.
    wheel(&mut v, at, pixels(-600.), false);
    assert_eq!(scroll_pos(&w, &v).1, px(-600.));
    let before = w.read_with(&v, |ws, _| anchor(ws)).unwrap();
    w.update(&mut v, |ws, _, cx| {
        assert!(ws.workspace.transcript.scrollbar.is_dragging());
        complete(&mut cx.global_mut::<Pcg>().0);
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    let after = w.read_with(&v, |ws, _| anchor(ws)).unwrap();
    eprintln!("held trackpad: one older GET, anchor {before:?} -> {after:?}");
    assert_eq!(after.0, before.0);
    assert!((after.1 - before.1).abs() < 1.5);
    drag(&mut v, point(at.x - px(1.), at.y));
    release(&w, &mut v, at);
    assert_eq!(w.read_with(&v, |ws, _| anchor(ws)).unwrap(), after);
    assert!(!queued(&mut v));
    assert!(listener.accept().is_err());
}

#[gpui::test]
fn held_wheel_uses_starting_edge_and_displayed_view(cx: &mut TestAppContext) {
    let (w, mut v, listener) = mounted(cx);
    let at = held_at_top(&w, &mut v);
    // Neither a downward tick nor an upward one arriving from outside the edge pages.
    wheel(&mut v, at, pixels(-96.), false);
    assert_eq!(scroll_pos(&w, &v).1, px(-96.));
    assert!(!queued(&mut v));
    wheel(&mut v, at, pixels(48.), false);
    assert_eq!(scroll_pos(&w, &v).1, px(-48.));
    assert!(!queued(&mut v));
    // Another window now owns the global selection, not this drag.
    let shown = w
        .update(&mut v, |ws, _, cx| {
            ws.live.multi_window_pinned = true;
            let c = &mut cx.global_mut::<Pcg>().0;
            let shown = c.selected;
            let mut other = wings_protocol::core::Tab::default();
            other.view_id = c.tabs[shown].view_id + 1;
            other.profile = "other".into();
            other.chat.stored = "thumb".into();
            c.tabs.push(other);
            c.selected = c.tabs.len() - 1;
            shown
        })
        .unwrap();
    wheel(&mut v, at, gpui::ScrollDelta::Lines(point(0., 4.)), false);
    assert_eq!(scroll_pos(&w, &v).1, px(0.));
    v.update(|_, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        eprintln!(
            "notch held: displayed queued={}, global queued={}",
            c.tabs[shown].history.loading_older(),
            c.history.is_loading()
        );
        assert_ne!(c.selected, shown);
        assert!(!c.history.is_loading());
        assert!(c.tabs[shown].history.loading_older(), "wheel notch at 48px");
        c.selected = shown;
    });
    let complete = v.update(|_, cx| request(&mut cx.global_mut::<Pcg>().0, &listener, true));
    release(&w, &mut v, at);
    v.update(|_, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.poll_history(|| {});
        complete(c);
        assert!(c.tabs.iter().all(|t| !t.history.is_loading()));
    });
    assert!(listener.accept().is_err());
}

#[gpui::test]
fn held_wheel_from_middle_defers_until_final_position(cx: &mut TestAppContext) {
    let (w, mut v, listener) = mounted(cx);
    let start = press(&w, &mut v);
    let at = point(start.x - px(64.), start.y);
    drag(&mut v, at);
    wheel(&mut v, at, pixels(2300.), false);
    assert_eq!(scroll_pos(&w, &v).1, px(0.));
    assert!(!queued(&mut v));
    wheel(&mut v, at, pixels(-1500.), false);
    assert_eq!(scroll_pos(&w, &v).1, px(-1500.));
    v.update(|win, app| assert!(app.stop_active_drag(win)));
    draw_frame(&mut v);
    assert!(
        !w.read_with(&v, |ws, _| ws.workspace.transcript.scrollbar.is_dragging())
            .unwrap()
    );
    assert!(!queued(&mut v));
    assert!(listener.accept().is_err());
    let start = press(&w, &mut v);
    let at = point(start.x - px(64.), start.y);
    drag(&mut v, at);
    wheel(&mut v, at, pixels(1700.), false);
    assert_eq!(scroll_pos(&w, &v).1, px(0.));
    assert!(!queued(&mut v));
    release(&w, &mut v, at);
    assert!(queued(&mut v));
    v.update(|_, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        request(c, &listener, true)(c);
        assert!(!c.history.is_loading());
    });
    assert!(listener.accept().is_err());
}

#[gpui::test]
fn explicit_earlier_can_land_between_press_and_first_move(cx: &mut TestAppContext) {
    let (w, mut v, listener) = mounted(cx);
    let start = press(&w, &mut v);
    let before = w.read_with(&v, |ws, _| anchor(ws)).unwrap();
    w.update(&mut v, |ws, _, cx| {
        let view = super::super::displayed_tab(ws, cx).unwrap().view_id;
        super::super::show_earlier(view, cx);
        let c = &mut cx.global_mut::<Pcg>().0;
        request(c, &listener, true)(c);
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    drag(&mut v, point(start.x - px(10.), start.y));
    drag(&mut v, point(start.x - px(12.), start.y));
    release(&w, &mut v, start);
    let after = w.read_with(&v, |ws, _| anchor(ws)).unwrap();
    assert_eq!(before.0, after.0);
    assert!((before.1 - after.1).abs() < 1.5, "{before:?} -> {after:?}");
}

#[gpui::test]
fn older_messages_stationary_press_retains_bottom_follow(cx: &mut TestAppContext) {
    install_test_guards();
    let mut chat = long_transcript_workspace("thumb-follow", 20);
    chat.transcript.has_older = true;
    let (w, mut v) = open_ws(chat, ConnectionMode::Connected, (1200., 600.), cx);
    draw_frame(&mut v);
    let start = press(&w, &mut v);
    let old_max = scroll_pos(&w, &v).0;
    edit(&w, &mut v, grow);
    release(&w, &mut v, start);
    edit(&w, &mut v, grow);
    let (max, at) = scroll_pos(&w, &v);
    assert!(max > old_max && at == -max);
    assert!(
        w.read_with(&v, |ws, _| ws.transcript_follow.is_following_bottom())
            .unwrap()
    );
}

#[gpui::test]
fn older_messages_retired_drag_cannot_move_the_replacement(cx: &mut TestAppContext) {
    install_test_guards();
    let mut chat = long_transcript_workspace("thumb-first", 50);
    chat.transcript.has_older = true;
    let (w, mut v) = open_ws(chat, ConnectionMode::Connected, (1200., 600.), cx);
    draw_frame(&mut v);
    let start = press(&w, &mut v);
    drag(&mut v, point(start.x, start.y - px(12.)));
    drag(&mut v, point(start.x, start.y - px(100.)));
    edit(&w, &mut v, |ws| prepend(ws, 30));
    edit(&w, &mut v, |ws| {
        let next = long_transcript_workspace("thumb-next", 60);
        ws.workspace.active_session_id = next.active_session_id;
        ws.workspace.transcript.messages = next.transcript.messages;
    });
    let (max, at) = scroll_pos(&w, &v);
    assert_eq!(at, -max);
    let away = point(start.x, start.y - px(180.));
    v.simulate_mouse_move(away, LEFT, Modifiers::default());
    release(&w, &mut v, away);
    draw_frame(&mut v);
    assert_eq!(scroll_pos(&w, &v), (max, at));
}
