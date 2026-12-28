use super::*;
use crate::transport::WRITE_TIMEOUT;
use futures_util::StreamExt;
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;
use tokio_tungstenite::{MaybeTlsStream, accept_async, client_async};

async fn ws_pair() -> (Socket, tokio_tungstenite::WebSocketStream<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        accept_async(s).await.unwrap()
    });
    let tcp = TcpStream::connect(addr).await.unwrap();
    let url = format!("ws://{addr}/");
    let (client, _) = client_async(url, MaybeTlsStream::Plain(tcp)).await.unwrap();
    let server = accept.await.unwrap();
    (client, server)
}

#[test]
fn large_text_fragments_on_utf8_boundary_and_interleaves_ping_and_priority() {
    let mut out = Outbound::default();
    // Multibyte UTF-8 spanning the 32 KiB boundary.
    let big_body = "é".repeat(20_000); // 40,000 bytes
    out.push_frame(
        json!({"jsonrpc":"2.0","id":1,"method":"file.attach","params":{"data":big_body}}),
    );
    out.push_frame(
        json!({"jsonrpc":"2.0","id":2,"method":"file.attach","params":{"data":"b".repeat(40_000)}}),
    );
    // Urgent reply and interrupt queued behind bulk #2 must run before bulk #2 starts.
    out.push_frame(json!({"jsonrpc":"2.0","id":3,"method":"session.interrupt","params":{}}));
    out.push_frame(json!({"jsonrpc":"2.0","id":"q1","result":{"approved":true}}));

    let mut reassembled = Vec::new();
    let mut order = Vec::new();
    let mut ping_seen_mid_fragment = false;
    let mut bulk1_started = false;
    let mut bulk1_frags = 0usize;

    while let Some((msg, done_id)) = out.next_message() {
        match msg {
            Message::Frame(f) => {
                let op = f.header().opcode;
                let fin = f.header().is_final;
                let bytes = f.into_payload();
                assert!(bytes.len() <= FRAGMENT_BYTES);
                if matches!(op, OpCode::Data(OpData::Text)) && !fin {
                    // Validate first fragment is valid UTF-8.
                    assert!(std::str::from_utf8(&bytes).is_ok());
                    bulk1_frags += 1;
                    if !bulk1_started && order.len() == 2 {
                        bulk1_started = true;
                        // Inject WS Ping mid-fragment (RFC 6455 §5.4).
                        out.push_control(Message::Ping(Bytes::from_static(b"hi")));
                        // Duplicate Ping coalesces.
                        out.push_control(Message::Ping(Bytes::from_static(b"hi")));
                    }
                    reassembled.extend_from_slice(&bytes);
                } else if matches!(op, OpCode::Data(OpData::Continue)) {
                    assert!(std::str::from_utf8(&bytes).is_ok());
                    bulk1_frags += 1;
                    reassembled.extend_from_slice(&bytes);
                    if fin {
                        let s = String::from_utf8(std::mem::take(&mut reassembled)).unwrap();
                        let v: Value = serde_json::from_str(&s).unwrap();
                        order.push((v["id"].clone(), done_id));
                    }
                } else if matches!(op, OpCode::Data(OpData::Text)) && fin {
                    let s = String::from_utf8(bytes.to_vec()).unwrap();
                    let v: Value = serde_json::from_str(&s).unwrap();
                    order.push((v["id"].clone(), done_id));
                }
            }
            Message::Ping(_) => {
                assert!(out.is_mid_fragment(), "ping must interleave before FIN=1");
                assert!(!ping_seen_mid_fragment, "duplicate ping should coalesce");
                ping_seen_mid_fragment = true;
            }
            other => panic!("unexpected msg: {other:?}"),
        }
    }
    assert!(ping_seen_mid_fragment);
    assert!(bulk1_frags >= 4);
    assert_eq!(
        order,
        vec![
            (json!(3), Some(3)),
            (json!("q1"), None),
            (json!(1), Some(1)),
            (json!(2), Some(2)),
        ]
    );
}

#[test]
fn urgent_jumps_ahead_of_second_bulk_while_first_bulk_is_active() {
    let mut out = Outbound::default();
    out.push_frame(
        json!({"jsonrpc":"2.0","id":1,"method":"file.attach","params":{"d":"a".repeat(50_000)}}),
    );
    out.push_frame(
        json!({"jsonrpc":"2.0","id":2,"method":"file.attach","params":{"d":"b".repeat(50_000)}}),
    );

    // Pop first fragment of bulk #1 so bulk #1 is active.
    let (first, _) = out.next_message().unwrap();
    assert!(matches!(first, Message::Frame(ref f) if !f.header().is_final));
    assert!(out.is_mid_fragment());

    // Stop arrives while bulk #1 is active.
    out.push_frame(json!({"jsonrpc":"2.0","id":9,"method":"session.interrupt","params":{}}));

    let mut finished = Vec::new();
    while let Some((msg, done_id)) = out.next_message() {
        if let Message::Frame(f) = msg
            && f.header().is_final
        {
            finished.push(done_id);
        }
    }
    assert_eq!(finished, vec![Some(1), Some(9), Some(2)]);
}

#[test]
fn roundtrip_fragmented_message_over_real_tungstenite_socket() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (mut client, mut server) = ws_pair().await;
        let payload = "x".repeat(120_000);
        let frame = json!({"jsonrpc":"2.0","id":42,"method":"file.attach","params":{"d":payload}});
        let mut out = Outbound::default();
        out.push_frame(frame.clone());

        let reader = tokio::spawn(async move {
            let msg = server.next().await.unwrap().unwrap();
            match msg {
                Message::Text(t) => serde_json::from_str::<Value>(&t).unwrap(),
                other => panic!("expected Text, got {other:?}"),
            }
        });
        while out.has_work() {
            match out.drive_io(&mut client).await.unwrap() {
                SocketIo::Wrote => {}
                SocketIo::Read(other) => panic!("unexpected read: {other:?}"),
            }
        }
        assert_eq!(out.finished_rpcs, vec![42]);
        assert_eq!(reader.await.unwrap(), frame);
    });
}

#[test]
fn stalled_socket_hits_write_timeout_while_progressing_socket_survives() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // Stalled peer: never reads once upgraded -> send buffer fills -> WRITE_TIMEOUT.
        let (mut client, server) = ws_pair().await;
        let _hold = server;
        let mut out = Outbound::with_stall(Duration::from_millis(120));
        // 8 MiB exceeds loopback TCP send+recv buffers (~4-6 MiB combined) so flush blocks.
        out.push_frame(json!({"jsonrpc":"2.0","id":7,"method":"file.attach","params":{"d":"z".repeat(8 * 1024 * 1024)}}));
        let start = Instant::now();
        let mut hit_timeout = false;
        while start.elapsed() < Duration::from_secs(5) {
            if out.stall_deadline().is_some_and(|d| Instant::now() >= d) {
                hit_timeout = true;
                break;
            }
            let wake = out
                .stall_deadline()
                .unwrap_or_else(|| Instant::now() + Duration::from_millis(50));
            tokio::select! {
                _ = tokio::time::sleep_until(wake) => {}
                res = out.drive_io(&mut client) => {
                    if let Err(e) = res {
                        assert_eq!(e, WRITE_TIMEOUT);
                        hit_timeout = true;
                        break;
                    }
                    if !out.has_work() {
                        // Loopback kernel autotuned buffer beyond 8 MiB; push another chunk.
                        out.push_frame(json!({"jsonrpc":"2.0","id":8,"method":"file.attach","params":{"d":"z".repeat(8 * 1024 * 1024)}}));
                    }
                }
            }
        }
        assert!(hit_timeout, "dead/unreading socket must hit WRITE_TIMEOUT");
        assert!(start.elapsed() < Duration::from_secs(3), "must not wait excessively");

        // Progressing peer: drains slowly (40 ms between reads) past a single 150 ms stall window.
        let (mut client2, mut server2) = ws_pair().await;
        let drain = tokio::spawn(async move {
            let mut got = 0usize;
            while let Some(Ok(Message::Text(_))) = server2.next().await {
                got += 1;
                if got == 3 {
                    break;
                }
                sleep(Duration::from_millis(60)).await;
            }
            got
        });
        let mut out2 = Outbound::with_stall(Duration::from_millis(500));
        for id in 1..=3u64 {
            out2.push_frame(json!({"jsonrpc":"2.0","id":id,"method":"file.attach","params":{"d":"p".repeat(128 * 1024)}}));
        }
        while out2.has_work() {
            assert!(out2.stall_deadline().is_none_or(|d| Instant::now() < d));
            out2.drive_io(&mut client2).await.unwrap();
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(drain.await.unwrap(), 3);
    });
}

#[test]
fn only_new_markers_from_a_pending_file_confirm_progress_after_local_fin() {
    let (events, _rx) = std::sync::mpsc::channel();
    let ui = super::super::Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = super::super::Session::new(&ui, "work".into());
    s.phase = super::super::Phase::Open;
    let frame = s
        .outgoing(crate::api::Command::Rpc {
            id: 25,
            method: "file.attach".into(),
            params: json!({"body":"a".repeat(3 * 1024 * 1024)}),
        })
        .unwrap();
    let mut out = Outbound::default();
    out.push_frame(frame);
    let mut marks = Vec::new();
    while let Some((message, _)) = out.next_message() {
        match message {
            Message::Frame(_) => out.mark_upload(&s.pending),
            Message::Ping(mark) => marks.push(mark),
            _ => panic!("unexpected frame"),
        }
    }
    assert_eq!(marks.len(), 3);
    assert!(!out.is_mid_fragment());
    assert!(!out.upload_progress(b"", &s.pending));
    assert!(!out.upload_progress(b"upload:25:4", &s.pending));
    assert!(out.upload_progress(&marks[1], &s.pending));
    assert!(!out.upload_progress(&marks[1], &s.pending));
    assert!(!out.upload_progress(&marks[0], &s.pending));
    s.pending.remove(&25);
    assert!(!out.upload_progress(&marks[2], &s.pending));
}

fn ordered_call(id: u64, method: &str, key: &str, large: bool) -> Value {
    let field = if method.starts_with("groups.") {
        "room_id"
    } else {
        "session_id"
    };
    let text = if large {
        "x".repeat(FRAGMENT_BYTES + 1)
    } else {
        "small".into()
    };
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":{(field):key,"profile":"work","text":text}})
}

fn finish_order(out: &mut Outbound) -> Vec<u64> {
    let mut ids = Vec::new();
    while let Some((msg, id)) = out.next_message() {
        if let Message::Frame(frame) = msg
            && frame.header().is_final
        {
            ids.push(id.unwrap_or_default());
        }
    }
    ids
}

fn after_large_send(send: &str, next: &str, uploading: bool) -> Vec<u64> {
    let mut out = Outbound::default();
    if uploading {
        out.push_frame(ordered_call(1, "file.attach", "a", true));
        assert!(
            matches!(out.next_message(), Some((Message::Frame(f), None)) if !f.header().is_final)
        );
    }
    out.push_frame(ordered_call(2, send, "a", true));
    out.push_frame(ordered_call(3, next, "a", false));
    finish_order(&mut out)
}

#[test]
fn send_order_stop_behind_active_file() {
    assert_eq!(
        after_large_send("prompt.submit", "session.interrupt", true),
        [1, 2, 3]
    );
}
#[test]
fn send_order_steer_behind_active_file() {
    assert_eq!(
        after_large_send("prompt.submit", "session.steer", true),
        [1, 2, 3]
    );
}
#[test]
fn send_order_redirect_behind_active_file() {
    assert_eq!(
        after_large_send("prompt.submit", "session.redirect", true),
        [1, 2, 3]
    );
}
#[test]
fn send_order_two_prompts_behind_active_file() {
    assert_eq!(
        after_large_send("prompt.submit", "prompt.submit", true),
        [1, 2, 3]
    );
}
#[test]
fn send_order_room_behind_active_file() {
    for next in ["groups.send", "groups.stop"] {
        assert_eq!(after_large_send("groups.send", next, true), [1, 2, 3]);
    }
}
#[test]
fn send_order_two_arrivals_before_first_write() {
    for (first, second) in [
        ("prompt.submit", "session.interrupt"),
        ("session.submit", "prompt.submit"),
        ("groups.send", "groups.send"),
    ] {
        assert_eq!(after_large_send(first, second, false), [2, 3]);
    }
}

#[test]
fn send_order_only_blocks_the_same_destination_not_other_controls() {
    let mut out = Outbound::default();
    out.push_frame(ordered_call(1, "prompt.submit", "a", true));
    out.push_frame(ordered_call(2, "session.interrupt", "a", false));
    out.push_frame(ordered_call(3, "prompt.submit", "b", false));
    out.push_frame(ordered_call(4, "approval.respond", "b", false));
    out.push_frame(ordered_call(5, "groups.send", "a", false));
    out.push_frame(json!({"id":"server","result":{"ok":true}}));
    for (id, method) in [
        (6, "gateway.ping"),
        (7, "client.hello"),
        (8, "client.capabilities"),
    ] {
        out.push_frame(json!({"id":id,"method":method,"params":{}}));
    }
    out.push_frame(ordered_call(9, "prompt.submit", "a", false));
    out.push_frame(ordered_call(10, "file.attach", "c", true));
    out.push_frame(ordered_call(11, "session.interrupt", "c", false));
    assert_eq!(
        finish_order(&mut out),
        [3, 4, 5, 0, 6, 7, 8, 11, 1, 2, 9, 10]
    );
}

#[test]
fn send_order_room_profiles_and_a_waiting_file_do_not_share_a_fence() {
    let mut out = Outbound::default();
    out.push_frame(ordered_call(1, "groups.send", "room", true));
    out.push_frame(ordered_call(2, "groups.attachment.upload", "room", true));
    let mut other = ordered_call(3, "groups.send", "room", false);
    other["params"]["profile"] = json!("other");
    out.push_frame(other);
    out.push_frame(ordered_call(4, "groups.stop", "room", false));
    out.push_frame(ordered_call(5, "groups.send", "room", false));
    out.push_frame(ordered_call(6, "groups.send", "another", false));
    assert_eq!(finish_order(&mut out), [3, 6, 1, 4, 5, 2]);
}

#[tokio::test]
async fn send_order_flush_rearms_only_the_completed_rpc() {
    use super::super::{Phase, RPC_TIMED_OUT, Session, Ui};
    use crate::api::{Command, Event};
    let (events, rx) = std::sync::mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = Session::new(&ui, "work".into());
    s.phase = Phase::Open;
    let (mut writer, mut reader) = ws_pair().await;
    // Both requests arrive before the first write. Model an elapsed 60 s
    // in the queue without making the test wait on a wall clock.
    for (id, method) in [(2, "prompt.submit"), (3, "session.interrupt")] {
        let frame = s
            .outgoing(Command::Rpc {
                id,
                method: method.into(),
                params: ordered_call(id, method, "a", id == 2)["params"].take(),
            })
            .unwrap();
        s.outbound.push_frame(frame);
    }
    let queued = Duration::from_secs(60);
    for start in s.outbound.queued_at.values_mut() {
        *start -= queued;
    }
    let old = [s.pending[&2].deadline, s.pending[&3].deadline];
    assert!(!s.expire_pending(old[1]));
    let mut written = Vec::new();
    while s.outbound.has_work() {
        assert!(matches!(
            s.outbound.drive_io(&mut writer).await.unwrap(),
            SocketIo::Wrote
        ));
        if let Some(&id) = s.outbound.finished_rpcs.first() {
            written.push(id);
        }
        s.outbound
            .refresh_finished_deadlines(&mut s.pending, &mut s.next_deadline);
        if written.len() == 1 {
            assert_eq!(written, [2]);
            assert!(!s.outbound.buffered(2) && s.outbound.buffered(3));
            assert_eq!(s.pending[&3].deadline, old[1]);
        }
    }
    assert_eq!(written, [2, 3]);
    for id in [2, 3] {
        let Message::Text(text) = reader.next().await.unwrap().unwrap() else {
            panic!("expected RPC")
        };
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["id"], id);
        assert!(s.pending[&id].deadline >= old[(id - 2) as usize] + queued);
    }
    assert!(s.outbound.queued_at.is_empty());
    assert!(!s.expire_pending(old[1]));
    assert!(rx.try_recv().is_err());
    assert!(s.expire_pending(s.pending[&3].deadline));
    assert!(matches!(rx.try_recv(),Ok(Event::Result {id:3,result:Err(e)}) if e == RPC_TIMED_OUT));
    assert_eq!(s.next_deadline, Some(s.pending[&2].deadline));
}
