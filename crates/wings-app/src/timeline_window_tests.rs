//! Headless workspace, synthetic socket handshake and real loopback history reads.
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::refetch_tests::harness::drain_rpcs;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};
use gpui::{Modifiers, TestAppContext, VisualTestContext, point, size};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::core::ReplyTo;
use wings_transcript::model::TranscriptAction as Action;
use wings_ui::scale::px;

#[path = "timeline_return_tests.rs"]
mod returns;

const SID: &str = "chat-history";
const PROFILE: &str = "primary-agent";

fn take(listener: &TcpListener, route: &str) -> impl Write + Read {
    let mut stream = (0..1000)
        .find_map(|_| {
            let socket = listener.accept().ok();
            if socket.is_none() {
                std::thread::sleep(Duration::from_millis(2));
            }
            socket
        })
        .unwrap_or_else(|| panic!("no request for {route}"))
        .0;
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut lines = BufReader::new(&mut stream).lines();
    let first = lines.next().unwrap().unwrap();
    assert!(
        first.contains(route) && first.contains("profile=primary-agent"),
        "{first}"
    );
    while !lines.next().unwrap().unwrap().is_empty() {}
    stream
}

fn answer(mut stream: impl Write, body: Value) {
    let body = body.to_string();
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
}

fn rows(first: u64, n: u64) -> Vec<Value> {
    (first..first + n)
        .map(|id| {
            let role = if id % 2 == 0 { "user" } else { "assistant" };
            json!({"id":id,"role":role,"content":format!("turn {id}")})
        })
        .collect()
}

fn open(
    listener: &TcpListener,
) -> (
    Client,
    tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: format!("http://{}", listener.local_addr().unwrap()),
        profile: PROFILE.into(),
        token: "synthetic-token".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    let params = json!({"type":"gateway.ready", "payload":{
        "session_authority":true, "resumed_handshake":true
    }});
    c.event(Event::Notification {
        method: "event".into(),
        params,
    });
    c.event(Event::Connected);
    c.list_settled = true;
    c.resume_last_session = Some(false);
    drain_rpcs(&mut rx);
    c.open_session_in_place(SID);
    let (id, _, params) = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "session.resume")
        .expect("resume");
    assert_eq!(params["omit_messages"], true);
    let resumed = json!({
        "session_id":"rt:chat-history", "stored_session_id":SID, "profile":PROFILE,
        "subscription_id":"sub", "replay_epoch":"ep", "last_sequence":1, "revision":1,
        "execution_generation":1, "message_count":10000, "messages":[],
        "messages_omitted":true, "running":false
    });
    c.event(Event::Result {
        id,
        result: Ok(resumed),
    });
    let (tx, wait) = std::sync::mpsc::channel();
    c.poll_history(move || {
        let _ = tx.send(());
    });
    answer(
        take(listener, "/chat-history/messages?"),
        json!({"session_id":SID,"profile":PROFILE,"messages":rows(1000, 30), "pagination":{"limit":30,"returned":30,"order":"latest","has_more":true,"next_cursor":"before"}}),
    );
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    c.poll_history(|| {});
    assert_eq!(c.rows().len(), 30);
    (c, rx)
}

fn click(v: &mut VisualTestContext, tick: usize) {
    let rail = v.debug_bounds("thread-timeline").unwrap();
    let at = point(rail.center().x, rail.origin.y + px(7. * tick as f32 + 3.5));
    v.simulate_mouse_move(at, None, Modifiers::default());
    v.simulate_click(at, Modifiers::default());
    v.run_until_parked();
}

type Commands = tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>;
fn mounted(
    cx: &mut TestAppContext,
) -> (
    TcpListener,
    gpui::WindowHandle<WingsWorkspace>,
    VisualTestContext,
    Commands,
) {
    install_test_guards();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (c, rx) = open(&listener);
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(c));
    });
    let win = cx.open_window(size(px(1280.), px(640.)), |_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts.clone(),
            cx,
        )
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.background_executor.allow_parking();
    win.update(&mut v, |ws, w, cx| {
        w.activate_window();
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    draw(&mut v);
    assert!(listener.accept().is_err());
    (listener, win, v, rx)
}

fn draw(v: &mut VisualTestContext) {
    v.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    v.run_until_parked();
}

fn index(v: &mut VisualTestContext, listener: &TcpListener) {
    v.executor().advance_clock(Duration::from_millis(210));
    v.run_until_parked();
    answer(
        take(listener, "/chat-history/timeline?"),
        json!({"session_id":SID,"profile":PROFILE,
        "entries":[{"row_id":9000,"preview":"first"},{"row_id":8,"preview":"second"}],
        "pagination":{"has_more":true,"next_cursor":4}}),
    );
    let initial = v.debug_bounds("thread-timeline").unwrap().size.height;
    for _ in 0..100 {
        draw(v);
        if v.debug_bounds("thread-timeline").unwrap().size.height > initial {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(v.debug_bounds("thread-timeline").unwrap().size.height > initial);
}

#[gpui::test]
fn remote_tick_leaves_the_live_transcript_intact(cx: &mut TestAppContext) {
    install_test_guards();
    let (listener, win, mut v, _rx) = mounted(cx);
    index(&mut v, &listener);
    click(&mut v, 2);
    answer(
        take(&listener, "/chat-history/messages/around?row_id=8&"),
        json!({"session_id":SID,"profile":PROFILE,
        "messages":rows(8,120),"pagination":{"offset":2,"returned":120,"has_newer":true,"has_older":true}}),
    );
    let first = |v: &VisualTestContext| {
        win.read_with(v, |ws, _| {
            ws.workspace.transcript.messages[0].content.clone()
        })
        .unwrap()
    };
    for _ in 0..100 {
        draw(&mut v);
        if first(&v) == "turn 8" {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(first(&v), "turn 8");
    win.read_with(&v, |ws, cx| {
        assert_eq!(ws.workspace.transcript.messages.len(), 120);
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.rows().len(), 30);
        assert_eq!(c.rows()[0].durable_id, Some(1000));
        assert!(c.history.has_older() && !c.history.is_historical() && !c.history.is_loading());
    })
    .unwrap();
    win.update(&mut v, |ws, w, cx| {
        let msg = &ws.workspace.transcript.messages[0];
        let reply = ReplyTo::parse(&json!({
            "author":"user", "excerpt":msg.content, "message_id":msg.id
        }))
        .unwrap();
        ws.handle_transcript_action_in(Action::ReplyTo(reply), w, cx);
        let pending = cx.global::<Pcg>().0.pending_reply().unwrap();
        assert_eq!(
            (pending.row_id, pending.message_id.as_ref()),
            (Some(8), None)
        );
        let c = &mut cx.global_mut::<Pcg>().0;
        let params = json!({
            "type":"message.delta", "session_id":"rt:chat-history", "subscription_id":"sub",
            "replay_epoch":"ep", "seq":2, "payload":{"text":"live delta"}
        });
        c.event(Event::Notification {
            method: "event".into(),
            params,
        });
        assert_eq!(c.rows().last().unwrap().text, "live delta");
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    assert_eq!(first(&v), "turn 8");
    let expect_first = |v: &mut VisualTestContext, want: &str| {
        for _ in 0..100 {
            draw(v);
            if first(v) == want {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(first(v), want);
    };
    // Page forward by raw offset, with the final row of the previous page as proof.
    click(&mut v, 3);
    answer(
        take(&listener, "order=oldest&offset=121&"),
        json!({"session_id":SID,"profile":PROFILE,"messages":rows(127,120),"pagination":{"offset":121,"returned":120,"has_more":true}}),
    );
    expect_first(&mut v, "turn 127");
    click(&mut v, 0);
    answer(
        take(&listener, "/messages/around?row_id=8&"),
        json!({"session_id":SID,"profile":PROFILE,"messages":rows(8,120),"pagination":{"offset":2,"returned":120,"has_newer":true,"has_older":true}}),
    );
    expect_first(&mut v, "turn 8");
    // A wheel gesture past the top reads the preceding mark. Landing alone did not.
    // Metadata predecessor is 9000, not a smaller row ID or the stable cursor.
    let position = win
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    v.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(42.))),
        modifiers: Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    v.run_until_parked();
    answer(
        take(&listener, "/messages/around?row_id=9000&"),
        json!({"session_id":SID,"profile":PROFILE,"messages":rows(9000,120),"pagination":{"offset":0,"returned":120,"has_newer":true,"has_older":false}}),
    );
    expect_first(&mut v, "turn 9000");
    win.update(&mut v, |ws, w, cx| {
        ws.handle_transcript_action_in(Action::ScrollToBottom, w, cx)
    })
    .unwrap();
    draw(&mut v);
    assert_eq!(first(&v), "turn 1000");
    win.read_with(&v, |ws, _| {
        assert_eq!(
            ws.workspace.transcript.messages.last().unwrap().content,
            "live delta"
        )
    })
    .unwrap();
    assert!(listener.accept().is_err());
}
#[gpui::test]
fn hidden_rail_skips_reads_and_a_new_binding_retires_the_jump(cx: &mut TestAppContext) {
    install_test_guards();
    let (listener, win, mut v, _rx) = mounted(cx);
    win.update(&mut v, |ws, _, cx| super::apply_hide_pref(ws, true, cx))
        .unwrap();
    draw(&mut v);
    v.executor().advance_clock(Duration::from_millis(300));
    v.run_until_parked();
    assert!(listener.accept().is_err());
    win.update(&mut v, |ws, _, cx| super::apply_hide_pref(ws, false, cx))
        .unwrap();
    draw(&mut v);
    index(&mut v, &listener);
    click(&mut v, 2);
    let mut first = take(&listener, "around?row_id=8&");
    click(&mut v, 1);
    let mut second = take(&listener, "around?row_id=9000&");
    let closed = |result: std::io::Result<usize>| {
        matches!(result, Ok(0))
            || result.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset)
    };
    assert!(closed(first.read(&mut [0; 1])));
    win.update(&mut v, |_, _, cx| {
        cx.global_mut::<Pcg>().0.binding += 1;
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    assert!(closed(second.read(&mut [0; 1])));
    win.read_with(&v, |ws, cx| {
        assert!(!super::navigation::historical(ws));
        assert_eq!(ws.workspace.transcript.messages[0].content, "turn 1000");
        assert_eq!(cx.global::<Pcg>().0.rows().len(), 30);
    })
    .unwrap();
}

#[gpui::test]
fn failed_around_keeps_latest_and_a_retry_can_edit_the_durable_prompt(cx: &mut TestAppContext) {
    install_test_guards();
    whole_action(
        cx,
        true,
        |ws, w, cx| {
            let id = ws.workspace.transcript.messages[0].id.clone();
            ws.handle_transcript_action_in(Action::EditMessage(id), w, cx);
        },
        |ws| {
            let tr = &ws.workspace.transcript;
            assert_eq!(tr.messages[2].content, "turn 8");
            assert_eq!(tr.prompt_ui.editing.as_ref(), Some(&tr.messages[2].id));
        },
    );
}

#[gpui::test]
fn select_all_in_history_covers_the_first_and_last_messages(cx: &mut TestAppContext) {
    install_test_guards();
    whole_action(
        cx,
        false,
        |ws, _, cx| {
            use super::super::older;
            let tr = &ws.workspace.transcript;
            assert!(tr.selection.select_all(&tr.messages));
            older::want_whole(ws, Some(older::AfterWhole::SelectAll), cx);
        },
        |ws| {
            let tr = &ws.workspace.transcript;
            let text = tr.selection.selected_text(&tr.messages);
            assert!(text.contains("turn 6") && text.contains("turn 1029"));
        },
    );
}

#[gpui::test]
fn find_in_history_includes_rows_before_the_page(cx: &mut TestAppContext) {
    install_test_guards();
    whole_action(
        cx,
        false,
        |ws, w, cx| {
            use crate::workspace::find_glue;
            find_glue::open_or_refocus(ws, w, cx);
            find_glue::apply_query(ws, "turn 6".into(), true, cx);
        },
        |ws| {
            let hits = &ws.workspace.transcript.find.matches;
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].message_index, 0);
        },
    );
}

fn whole_action(
    cx: &mut TestAppContext,
    fail_first: bool,
    perform: impl FnOnce(&mut WingsWorkspace, &mut gpui::Window, &mut gpui::Context<WingsWorkspace>),
    check: impl FnOnce(&WingsWorkspace),
) {
    install_test_guards();
    let (listener, win, mut v, _rx) = mounted(cx);
    index(&mut v, &listener);
    let wait = |v: &mut VisualTestContext| {
        for _ in 0..100 {
            draw(v);
            if win
                .read_with(v, |ws, _| ws.timeline.navigation.reading.is_none())
                .unwrap()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("timeline read not settled");
    };
    if fail_first {
        click(&mut v, 2);
        answer(
            take(&listener, "around?row_id=8&"),
            json!({"session_id":"retired","profile":PROFILE,"messages":rows(8,4),"pagination":{"offset":0,"returned":4}}),
        );
        wait(&mut v);
        assert!(
            win.read_with(&v, |ws, _| !super::navigation::historical(ws))
                .unwrap()
        );
    }
    click(&mut v, 2);
    answer(
        take(&listener, "around?row_id=8&"),
        json!({"session_id":SID,"profile":PROFILE,"messages":rows(8,4),"pagination":{"offset":0,"returned":4,"has_newer":true}}),
    );
    wait(&mut v);
    let (tx, rx) = std::sync::mpsc::channel();
    win.update(&mut v, |ws, w, cx| {
        assert!(super::navigation::historical(ws));
        perform(ws, w, cx);
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.history.is_reading_whole());
        c.poll_history(move || {
            let _ = tx.send(());
        });
    })
    .unwrap();
    answer(
        take(&listener, "before_cursor=before"),
        json!({"session_id":SID,"profile":PROFILE,"messages":rows(6,6),"pagination":{"limit":500,"returned":6,"order":"latest","has_more":false}}),
    );
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    win.update(&mut v, |ws, _, cx| {
        cx.global_mut::<Pcg>().0.poll_history(|| {});
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    draw(&mut v);
    win.read_with(&v, |ws, _| {
        assert!(!super::navigation::historical(ws));
        check(ws);
    })
    .unwrap();
    assert!(listener.accept().is_err());
}

#[gpui::test]
fn pinned_window_reads_and_quotes_only_the_displayed_owner(cx: &mut TestAppContext) {
    install_test_guards();
    let (listener, win, mut v, _rx) = mounted(cx);
    let displayed = win
        .update(&mut v, |ws, _, cx| {
            ws.live.multi_window_pinned = true;
            let c = &mut cx.global_mut::<Pcg>().0;
            let displayed = c.tabs[c.selected].view_id;
            let mut other = wings_protocol::core::Tab::default();
            other.view_id = displayed + 1;
            other.profile = "another-agent".into();
            other.chat.stored = SID.into();
            c.tabs.push(other);
            c.selected = c.tabs.len() - 1;
            displayed
        })
        .unwrap();
    index(&mut v, &listener);
    click(&mut v, 2);
    answer(
        take(&listener, "around?row_id=8&"),
        json!({
            "session_id":SID,"profile":PROFILE,"messages":rows(8,20),
            "pagination":{"offset":2,"returned":20,"has_older":true,"has_newer":true}
        }),
    );
    for _ in 0..100 {
        draw(&mut v);
        if win
            .read_with(&v, |ws, _| super::navigation::historical(ws))
            .unwrap()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    win.update(&mut v, |ws, w, cx| {
        assert!(super::navigation::historical(ws));
        let msg = &ws.workspace.transcript.messages[0];
        let reply = ReplyTo::parse(&json!({
            "author":"user","excerpt":msg.content,"message_id":msg.id
        }))
        .unwrap();
        ws.handle_transcript_action_in(Action::ReplyTo(reply), w, cx);
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[c.selected].profile, "another-agent");
        assert!(c.tabs[c.selected].pending_reply().is_none());
        let owner = &c.tabs[c.index_of(displayed).unwrap()];
        assert_eq!(owner.pending_reply().unwrap().row_id, Some(8));
        assert_eq!(owner.rows().len(), 30);
    })
    .unwrap();
    assert!(listener.accept().is_err());
}

fn reaction_page(
    win: gpui::WindowHandle<WingsWorkspace>,
    v: &mut VisualTestContext,
    listener: &TcpListener,
    rx: &mut Commands,
    during_read: impl FnOnce(&mut Client),
) -> String {
    assert!(drain_rpcs(rx).iter().all(|(_, m, _)| matches!(
        m.as_str(),
        "config.get" | "approval.pending" | "session.control.read"
    )));
    win.update(v, |_, _, cx| {
        cx.global_mut::<Pcg>().0.reactions.enabled = true;
        cx.notify();
    })
    .unwrap();
    draw(v);
    win.read_with(v, |ws, _| {
        let m = &ws.workspace.transcript.messages[0];
        assert!(m.reactions.enabled, "live");
    })
    .unwrap();
    index(v, listener);
    click(v, 2);
    let socket = take(listener, "around?row_id=8&");
    win.update(v, |_, _, cx| during_read(&mut cx.global_mut::<Pcg>().0))
        .unwrap();
    let mut page = rows(8, 4);
    page[2]["display_metadata"] = json!({"reactions":[{"author":"user","emoji":"👍"}]});
    answer(
        socket,
        json!({"session_id":SID,"profile":PROFILE,"messages":page,
        "pagination":{"offset":2,"returned":4,"has_older":true,"has_newer":true}}),
    );
    for _ in 0..100 {
        draw(v);
        if win
            .read_with(v, |ws, _| super::navigation::historical(ws))
            .unwrap()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    win.read_with(v, |ws, _| {
        let m = &ws.workspace.transcript.messages;
        assert_eq!(m[0].content, "turn 8");
        assert!(m[0].reactions.enabled, "page");
        assert!(m[1].reactions.enabled, "assistant");
        assert_eq!(m[2].content, "turn 10");
        m[2].id.clone()
    })
    .unwrap()
}

fn pick_heart(v: &mut VisualTestContext) {
    // Use the ordinary second prompt, not the sticky copy at the top edge.
    let chip = v.debug_bounds("aui_msg-reactions").unwrap().center();
    let at = point(chip.x, chip.y - px(32.));
    v.simulate_mouse_move(at, None, Modifiers::none());
    v.run_until_parked();
    v.simulate_mouse_down(at, gpui::MouseButton::Right, Modifiers::none());
    v.simulate_mouse_up(at, gpui::MouseButton::Right, Modifiers::none());
    v.run_until_parked();
    let bar = v
        .debug_bounds("aui_msg-reaction-picker")
        .expect("prompt picker");
    v.simulate_click(
        point(bar.origin.x + px(16.), bar.center().y),
        Modifiers::none(),
    );
    v.run_until_parked();
    assert!(v.debug_bounds("aui_msg-reaction-picker").is_none());
}

fn reaction_write(rx: &mut Commands, row: u64, emoji: Value) -> u64 {
    let sent = drain_rpcs(rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (id, method, params) = &sent[0];
    assert_eq!(method, "message.react");
    assert_eq!(
        *params,
        json!({"session_id":"rt:chat-history", "profile":PROFILE,
        "author":"user", "row_id":row, "emoji":emoji})
    );
    *id
}

#[gpui::test]
fn detached_reactions_use_the_picker_and_chips_without_loading_history(cx: &mut TestAppContext) {
    install_test_guards();
    let (listener, win, mut v, mut rx) = mounted(cx);
    let id = reaction_page(win, &mut v, &listener, &mut rx, |_| {});
    let check = |v: &mut VisualTestContext, mine: Option<&str>| {
        draw(v);
        win.read_with(v, |ws, cx| {
            let m = &ws.workspace.transcript.messages[2];
            assert_eq!(m.id, id);
            let chips = &m.reactions.chips;
            assert_eq!(chips.len(), usize::from(mine.is_some()));
            assert_eq!(
                chips.first().filter(|c| c.mine).map(|c| c.emoji.as_str()),
                mine
            );
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.rows().len(), 30);
            assert!(!c.history.is_reading_whole() && !c.history.is_loading());
        })
        .unwrap();
        assert_eq!(
            v.debug_bounds("aui_msg-reactions").is_some(),
            mine.is_some()
        );
        assert!(listener.accept().is_err());
    };
    check(&mut v, Some("👍"));
    assert!(drain_rpcs(&mut rx).is_empty());

    pick_heart(&mut v);
    let add = reaction_write(&mut rx, 10, json!("❤️"));
    check(&mut v, Some("❤️"));
    let settle = |v: &mut VisualTestContext, id, result| {
        win.update(v, |_, _, cx| {
            cx.global_mut::<Pcg>().0.event(Event::Result { id, result })
        })
        .unwrap();
        v.run_until_parked();
    };
    settle(
        &mut v,
        add,
        Ok(json!({"row_id":10,"reactions":[{"author":"user","emoji":"❤️"}]})),
    );
    check(&mut v, Some("❤️"));
    let chip = v.debug_bounds("aui_msg-reactions").unwrap().center();
    v.simulate_mouse_move(chip, None, Modifiers::none());
    v.run_until_parked();
    v.simulate_click(chip, Modifiers::none());
    v.run_until_parked();
    let retract = reaction_write(&mut rx, 10, Value::Null);
    check(&mut v, None);
    settle(&mut v, retract, Err("rejected".into()));
    check(&mut v, Some("❤️"));
    win.read_with(&v, |ws, _| {
        assert_eq!(ws.shell.toasts.last().unwrap().title, "Could not react")
    })
    .unwrap();
    // The button is still painted, but the session binding has expired.
    v.simulate_mouse_down(chip, gpui::MouseButton::Left, Modifiers::none());
    win.update(&mut v, |_, _, cx| cx.global_mut::<Pcg>().0.binding += 1)
        .unwrap();
    assert!(v.debug_bounds("aui_msg-reactions").is_some());
    v.simulate_mouse_up(chip, gpui::MouseButton::Left, Modifiers::none());
    draw(&mut v);
    assert!(drain_rpcs(&mut rx).is_empty());
    assert!(v.debug_bounds("aui_msg-reactions").is_none());
    // Only the page the reader is on is read again, over the new binding.
    drop(take(&listener, "around?row_id=8&"));
    assert!(listener.accept().is_err());
}

#[gpui::test]
fn detached_reactions_keep_newer_pushes_and_restore_the_live_overlay(cx: &mut TestAppContext) {
    install_test_guards();
    let (listener, win, mut v, mut rx) = mounted(cx);
    let push = |c: &mut Client, row: u64, emoji: &str| {
        c.event(Event::Notification {
            method:"event".into(), params:json!({"type":"message.reaction", "session_id":"rt:chat-history",
                "payload":{"role":"user", "row_id":row, "reactions":[{"author":"agent","emoji":emoji}]}})
        });
    };
    let id = reaction_page(win, &mut v, &listener, &mut rx, |c| push(c, 10, "❓"));
    win.update(&mut v, |ws, w, cx| {
        let msg = &ws.workspace.transcript.messages[2];
        assert_eq!(msg.reactions.chips[0].emoji, "❓");
        ws.handle_transcript_action_in(Action::Heart(id.clone()), w, cx);
        let c = &mut cx.global_mut::<Pcg>().0;
        push(c, 10, "😂");
        push(c, 1000, "‼️");
        cx.notify();
    })
    .unwrap();
    let rpc = reaction_write(&mut rx, 10, json!("❤️"));
    draw(&mut v);
    win.update(&mut v, |ws, w, cx| {
        let msg = &ws.workspace.transcript.messages[2];
        let chips = msg
            .reactions
            .chips
            .iter()
            .map(|c| (c.emoji.as_str(), c.mine))
            .collect::<Vec<_>>();
        assert_eq!(chips, [("❤️", true), ("😂", false)]);
        ws.handle_transcript_action_in(Action::ScrollToBottom, w, cx);
        ws.handle_transcript_action_in(
            Action::React {
                message_id: id,
                emoji: "👍".into(),
            },
            w,
            cx,
        );
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: rpc,
            result: Ok(json!({"row_id":10,"reactions":[{"author":"user","emoji":"❤️"}]})),
        });
    })
    .unwrap();
    v.run_until_parked();
    draw(&mut v);
    win.read_with(&v, |ws, cx| {
        let messages = &ws.workspace.transcript.messages;
        assert_eq!(messages.len(), 30);
        assert_eq!(messages[0].content, "turn 1000");
        assert_eq!(messages[0].reactions.chips.len(), 1);
        assert_eq!(messages[0].reactions.chips[0].emoji, "‼️");
        assert!(messages[1..].iter().all(|m| m.reactions.chips.is_empty()));
        assert!(!cx.global::<Pcg>().0.history.is_reading_whole());
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
    assert!(listener.accept().is_err());
}

#[gpui::test]
fn detached_reactions_survive_a_peer_machine_switch(cx: &mut TestAppContext) {
    install_test_guards();
    let (listener, win, mut v, mut rx) = mounted(cx);
    let id = reaction_page(win, &mut v, &listener, &mut rx, |_| {});
    let peer = TcpListener::bind("127.0.0.1:0").unwrap();
    peer.set_nonblocking(true).unwrap();
    let key = wings_protocol::remote_owner::encode("timeline-peer", PROFILE);
    wings_protocol::remote_owner::register(
        &key,
        &Connection {
            url: format!("http://{}", peer.local_addr().unwrap()),
            profile: PROFILE.into(),
            ..Default::default()
        },
    );
    win.update(&mut v, |ws, _, cx| {
        ws.live.multi_window_pinned = true;
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.open_session_in_new_tab(&key, SID));
        let slot = c.agent_slot();
        assert_ne!(slot, 0);
        for event in [Event::Connecting(String::new()), Event::Connected] {
            c.event(Event::Agent {
                slot,
                event: Box::new(event),
            });
        }
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    win.read_with(&v, |ws, cx| {
        assert_eq!(cx.global::<Pcg>().0.selected, 1);
        let msg = &ws.workspace.transcript.messages[2];
        assert_eq!(msg.id, id, "a peer switch must not restore the live tail");
        assert_eq!(msg.reactions.chips[0].emoji, "👍");
    })
    .unwrap();
    assert!(v.debug_bounds("aui_msg-reactions").is_some());
    assert!(listener.accept().is_err() && peer.accept().is_err());
}
