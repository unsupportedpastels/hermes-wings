//! Delayed historical navigation must reach the painted destination, not just load it.
use super::super::navigation;
use super::*;

type Win = gpui::WindowHandle<WingsWorkspace>;
const LATEST: &str = "transcript-scroll-bottom";
const HEADER: &str = "aui_user-reply-header";

fn settle(win: Win, v: &mut VisualTestContext, expected: &str) {
    for _ in 0..100 {
        draw(v);
        if win
            .read_with(v, |ws, _| {
                navigation::historical(ws)
                    && ws.workspace.transcript.messages[0].content == expected
            })
            .unwrap()
        {
            draw(v);
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("did not display {expected}");
}

fn detach(win: Win, v: &mut VisualTestContext, listener: &TcpListener, page: &[Value]) {
    index(v, listener);
    click(v, 2);
    answer(
        take(listener, "around?row_id=8&"),
        json!({"session_id":SID,"profile":PROFILE,
        "messages":page,"pagination":{"offset":2,"returned":120,"has_older":true,"has_newer":true}}),
    );
    settle(win, v, "turn 8");
}

#[gpui::test]
fn latest_at_history_bottom(cx: &mut TestAppContext) {
    latest(cx, false);
}

#[gpui::test]
fn latest_on_final_short_page(cx: &mut TestAppContext) {
    latest(cx, true);
}

fn latest(cx: &mut TestAppContext, last: bool) {
    install_test_guards();
    let (listener, win, mut v, mut rx) = mounted(cx);
    detach(win, &mut v, &listener, &rows(8, 120));
    drain_rpcs(&mut rx);
    assert!(v.debug_bounds(LATEST).is_some());
    if last {
        click(&mut v, 3);
        answer(
            take(&listener, "order=oldest&offset=121&"),
            json!({"session_id":SID,"profile":PROFILE,
            "messages": rows(127,3),"pagination":{"offset":121,"returned":3,"has_more":false}}),
        );
        settle(win, &mut v, "turn 127");
    } else {
        let position = win
            .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
            .unwrap();
        v.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-30000.))),
            modifiers: Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        draw(&mut v);
    }
    win.update(&mut v, |ws, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let params = json!({"type":"message.delta","session_id":"rt:chat-history", "subscription_id":"sub",
            "replay_epoch":"ep", "seq":2, "payload":{"text":"incoming"}});
        c.event(Event::Notification {method: "event".into(), params});
        ws.project_client_now(cx);
        cx.notify();
    }).unwrap();
    draw(&mut v);
    win.read_with(&v, |ws, cx| {
        assert!(navigation::historical(ws));
        assert_eq!(
            ws.workspace.transcript.messages.len(),
            if last { 3 } else { 120 }
        );
        assert_eq!(ws.transcript_scroll.max_offset().y == px(0.), last);
        assert_eq!(
            ws.transcript_scroll.offset().y,
            -ws.transcript_scroll.max_offset().y
        );
        assert_eq!(cx.global::<Pcg>().0.rows().len(), 31);
    })
    .unwrap();
    let at = v.debug_bounds(LATEST).expect("Latest in history").center();
    v.simulate_click(at, Modifiers::none());
    draw(&mut v);
    draw(&mut v);
    win.read_with(&v, |ws, cx| {
        assert!(!navigation::historical(ws));
        let messages = &ws.workspace.transcript.messages;
        assert_eq!(messages.len(), 31);
        assert_eq!(messages[30].content, "incoming");
        assert_eq!(
            ws.transcript_scroll.offset().y,
            -ws.transcript_scroll.max_offset().y
        );
        assert!(ws.transcript_follow.can_auto_follow());
        assert!(!cx.global::<Pcg>().0.history.is_loading());
    })
    .unwrap();
    assert!(v.debug_bounds(LATEST).is_none());
    assert!(drain_rpcs(&mut rx).is_empty() && listener.accept().is_err());
}

#[derive(Clone, Copy, PartialEq)]
enum During {
    Unchanged,
    Parked,
    Rebound,
    Latest,
}

#[gpui::test]
fn quote_lands_after_prepend(cx: &mut TestAppContext) {
    quote(cx, During::Unchanged);
}

#[gpui::test]
fn quote_follows_displayed_view_not_foreground(cx: &mut TestAppContext) {
    quote(cx, During::Parked);
}

#[gpui::test]
fn quote_expires_on_rebinding(cx: &mut TestAppContext) {
    quote(cx, During::Rebound);
}

#[gpui::test]
fn latest_supersedes_quote(cx: &mut TestAppContext) {
    quote(cx, During::Latest);
}

fn quote(cx: &mut TestAppContext, during: During) {
    install_test_guards();
    let (listener, win, mut v, mut rx) = mounted(cx);
    win.update(&mut v, |ws, window, cx| {
        ws.live.multi_window_pinned = true;
        crate::live_client::live_pump::sync_for_window(ws, window, cx, false);
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    let mut full = rows(6, 122);
    full[4]["display_metadata"] =
        json!({"reply_to":{"author":"user","row_id":6,"excerpt":"turn 6"}});
    detach(win, &mut v, &listener, &full[2..]);
    drain_rpcs(&mut rx);
    let at = v.debug_bounds(HEADER).unwrap().center();
    v.simulate_mouse_down(at, gpui::MouseButton::Left, Modifiers::none());
    draw(&mut v);
    assert_eq!(at, v.debug_bounds(HEADER).unwrap().center());
    v.simulate_mouse_up(at, gpui::MouseButton::Left, Modifiers::none());
    v.run_until_parked();
    let (tx, wait) = std::sync::mpsc::channel();
    win.update(&mut v, |_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.history.is_reading_whole());
        c.poll_history(move || {
            let _ = tx.send(());
        });
    })
    .unwrap();
    let socket = take(&listener, "before_cursor=before");
    win.read_with(&v, |ws, _| {
        assert!(ws.transcript_follow.after_whole.is_some());
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some(SID));
    })
    .unwrap();
    if during == During::Parked {
        win.update(&mut v, |_, _, cx| {
            let c = &mut cx.global_mut::<Pcg>().0;
            let mut peer = wings_protocol::core::Tab::default();
            peer.view_id = c.tabs[0].view_id + 1;
            peer.profile = "peer".into();
            peer.chat.stored = SID.into();
            let row = peer.chat.push("user", "peer six".into());
            peer.chat.rows[row].durable_id = Some(6);
            c.tabs.push(peer);
            assert!(c.select_silent(1));
        })
        .unwrap();
    } else if during == During::Latest {
        draw(&mut v);
        let latest = v.debug_bounds(LATEST).unwrap().center();
        v.simulate_click(latest, Modifiers::none());
        draw(&mut v);
        win.read_with(&v, |ws, _| assert!(ws.transcript_follow.can_auto_follow()))
            .unwrap();
    }
    answer(
        socket,
        json!({"session_id":SID,"profile":PROFILE,"messages":full,
        "pagination":{"limit":500,"returned":122,"order":"latest","has_more":false}}),
    );
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    win.update(&mut v, |ws, window, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.poll_history(|| {});
        if during == During::Rebound {
            c.binding += 1;
        }
        crate::live_client::live_pump::sync_for_window(ws, window, cx, false);
        cx.notify();
    })
    .unwrap();
    for _ in 0..12 {
        v.executor().advance_clock(Duration::from_millis(16));
        draw(&mut v);
    }
    win.read_with(&v, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, usize::from(during == During::Parked));
        let tr = &ws.workspace.transcript;
        assert_eq!(tr.messages.len(), 152);
        assert_eq!(tr.messages[0].content, "turn 6");
        let pulse = tr.selection.reply_highlight_target();
        if matches!(during, During::Rebound | During::Latest) {
            assert!(pulse.is_none());
            if during == During::Latest {
                assert!(ws.transcript_follow.can_auto_follow());
            }
        } else {
            let id = &tr.messages[0].id;
            assert_eq!(pulse.as_deref(), Some(id.as_str()));
            assert_eq!(ws.transcript_scroll.offset().y, px(0.));
            assert!(tr.message_tops.borrow().get(id).unwrap().abs() < 1.);
        }
    })
    .unwrap();
    assert!(listener.accept().is_err());
}

#[path = "timeline_rail_click_tests.rs"]
mod rail_click;
#[path = "timeline_sticky_jump_tests.rs"]
mod sticky_jump;
