use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::mpsc,
    time::Duration,
};

pub(super) fn online_client(
    profile: &str,
) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "synthetic-bearer".into(),
        profile: profile.into(),
        oauth: true,
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true}
        }),
    });
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

pub(super) fn rest_page(sid: &str, profile: &str, rows: Value, next: Option<&str>) -> Value {
    let returned = rows.as_array().map_or(0, Vec::len);
    json!({
        "session_id": sid,
        "profile": profile,
        "messages": rows,
        "pagination": {
            "limit": 120,
            "offset": 0,
            "order": "latest",
            "returned": returned,
            "has_more": next.is_some(),
            "next_cursor": next
        }
    })
}

pub(super) fn spawn_history(
    c: &mut Client,
    replies: Vec<(u16, String)>,
) -> std::thread::JoinHandle<()> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    c.connection.as_mut().unwrap().url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for (status, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                let mut b = [0u8; 1];
                stream.read_exact(&mut b).unwrap();
                buf.push(b[0]);
            }
            let head = String::from_utf8_lossy(&buf).to_ascii_lowercase();
            assert!(
                head.contains("authorization: bearer synthetic-bearer\r\n"),
                "missing oauth bearer header: {head}"
            );
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    })
}

pub(super) fn next_resume(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> (u64, Value) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "session.resume"
        {
            return (id, params);
        }
    }
    panic!("expected session.resume RPC");
}

pub(super) fn pump_history(c: &mut Client) {
    let (tx, rx) = mpsc::channel();
    c.poll_history(move || {
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
}

#[test]
fn working_session_loads_prior_history_reasoning_and_mid_turn_tools() {
    let (mut c, mut rx) = online_client("default");
    let sid = "local-working-1";
    let tail_rows = json!([
        {"id": 1, "session_id": sid, "role": "user", "content": "earlier ask"},
        {
            "id": 2,
            "session_id": sid,
            "role": "assistant",
            "reasoning": "checked prior state",
            "content": "earlier reply"
        },
        {"id": 3, "session_id": sid, "role": "user", "content": "Lets get the PRs pushed"},
        {
            "id": 4,
            "session_id": sid,
            "role": "assistant",
            "content": null,
            "tool_calls": [
                {"id": "tc-1", "function": {"name": "terminal", "arguments": "{\"command\":\"git status\"}"}}
            ]
        },
        {
            "id": 5,
            "session_id": sid,
            "role": "tool",
            "tool_call_id": "tc-1",
            "tool_name": "terminal",
            "content": "clean"
        }
    ]);
    let settled_rows = json!([
        {"id": 1, "session_id": sid, "role": "user", "content": "earlier ask"},
        {
            "id": 2,
            "session_id": sid,
            "role": "assistant",
            "reasoning": "checked prior state",
            "content": "earlier reply"
        },
        {"id": 3, "session_id": sid, "role": "user", "content": "Lets get the PRs pushed"},
        {
            "id": 4,
            "session_id": sid,
            "role": "assistant",
            "content": null,
            "tool_calls": [
                {"id": "tc-1", "function": {"name": "terminal", "arguments": "{\"command\":\"git status\"}"}}
            ]
        },
        {
            "id": 5,
            "session_id": sid,
            "role": "tool",
            "tool_call_id": "tc-1",
            "tool_name": "terminal",
            "content": "clean"
        },
        {"id": 6, "session_id": sid, "role": "assistant", "content": "All PRs pushed."}
    ]);
    let server = spawn_history(
        &mut c,
        vec![
            (
                200,
                rest_page(sid, "default", tail_rows, Some("cur-older")).to_string(),
            ),
            (
                200,
                rest_page(sid, "default", settled_rows, None).to_string(),
            ),
        ],
    );

    c.open_session_in_place(sid);
    let (id, params) = next_resume(&mut rx);
    assert_eq!(params["omit_messages"], true);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid,
            "stored_session_id": sid,
            "messages": [],
            "messages_omitted": true,
            "message_count": 5,
            "running": true,
            "replay_epoch": "ep-1",
            "last_sequence": 10,
            "subscription_id": "sub-1",
            "pending": [
                {"status": "started", "steering": true, "text": "steer note", "admission_id": "adm-s"},
                {"status": "started", "text": "Lets get the PRs pushed", "admission_id": "adm-1"}
            ],
            "info": {"branch": "main", "version": "0.25.0"}
        })),
    });
    assert_eq!(c.chat.branch.as_deref(), Some("main"));
    assert_eq!(c.chat.server_version.as_deref(), Some("0.25.0"));
    assert_eq!(c.rows().len(), 1);
    assert_eq!(c.rows()[0].text, "Lets get the PRs pushed");

    // Duplicate tc-1 completion and a brand-new tc-2 tool start arrive while GET runs.
    let (done_tx, done_rx) = mpsc::channel();
    c.poll_history(move || {
        let _ = done_tx.send(());
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "tool.complete",
            "seq": 11,
            "session_id": sid,
            "subscription_id": "sub-1",
            "payload": {"tool_id": "tc-1", "tool_name": "terminal", "result": "clean"}
        }),
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "tool.start",
            "seq": 12,
            "session_id": sid,
            "subscription_id": "sub-1",
            "payload": {"tool_id": "tc-2", "name": "read_file"}
        }),
    });
    assert!(c.chat.process_refresh_needed);
    let rev_before = c.chat.timeline_revision;
    done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
    assert!(c.chat.timeline_revision > rev_before);
    assert!(!c.history.is_loading());
    assert_eq!(c.history.button(), Some("Show earlier messages"));
    let roles: Vec<&str> = c.rows().iter().map(|r| r.role).collect();
    assert_eq!(
        roles,
        vec!["user", "reasoning", "assistant", "user", "tool", "tool"]
    );
    assert_eq!(c.rows()[1].text, "checked prior state");
    assert_eq!(c.rows()[2].text, "earlier reply");
    assert_eq!(c.rows()[3].text, "Lets get the PRs pushed");
    assert_eq!(c.chat.active_user, Some(3));
    assert!(c.rows()[5].streaming);

    // Finishing the turn triggers the one-shot settlement re-read cleanly.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.complete",
            "seq": 13,
            "session_id": sid,
            "subscription_id": "sub-1",
            "admission_id": "adm-1",
            "payload": {"text": "All PRs pushed."}
        }),
    });
    pump_history(&mut c);
    assert_eq!(c.rows().last().unwrap().text, "All PRs pushed.");
    assert!(c.error.is_empty());
    server.join().unwrap();
}

#[test]
fn streaming_race_paints_prior_history_and_cold_race_avoids_duplicate_complete() {
    let (mut c, mut rx) = online_client("default");
    let sid = "race-stream";
    let committed = json!([
        {"id": 1, "session_id": sid, "role": "user", "content": "old"},
        {"id": 2, "session_id": sid, "role": "assistant", "content": "old-reply"},
        {"id": 3, "session_id": sid, "role": "user", "content": "question"},
        {"id": 4, "session_id": sid, "role": "assistant", "content": "finished"}
    ]);
    let server = spawn_history(
        &mut c,
        vec![
            (
                200,
                rest_page(sid, "default", committed.clone(), None).to_string(),
            ),
            (200, rest_page(sid, "default", committed, None).to_string()),
        ],
    );
    c.open_session(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid,
            "stored_session_id": sid,
            "messages": [],
            "messages_omitted": true,
            "message_count": 4,
            "running": true,
            "replay_epoch": "ep-r",
            "last_sequence": 1,
            "subscription_id": "sub-r",
            "pending": [{"status": "started", "text": "question", "admission_id": "a1"}]
        })),
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.delta",
            "seq": 2,
            "session_id": sid,
            "subscription_id": "sub-r",
            "payload": {"text": "part"}
        }),
    });
    let rev = c.chat.timeline_revision;
    pump_history(&mut c);
    assert!(c.chat.timeline_revision > rev);
    assert_eq!(
        c.rows().iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        vec!["old", "old-reply", "question", "part"]
    );
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.complete",
            "seq": 3,
            "session_id": sid,
            "subscription_id": "sub-r",
            "admission_id": "a1",
            "payload": {"text": "finished"}
        }),
    });
    pump_history(&mut c);
    assert_eq!(
        c.rows().iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        vec!["old", "old-reply", "question", "finished"]
    );
    server.join().unwrap();

    // Cold open without an active stream paints durable "finished" and does not duplicate on complete.
    let (mut c2, mut rx2) = online_client("default");
    let sid2 = "race-cold";
    let committed2 = json!([
        {"id": 1, "session_id": sid2, "role": "user", "content": "question"},
        {"id": 2, "session_id": sid2, "role": "assistant", "content": "finished"}
    ]);
    let server2 = spawn_history(
        &mut c2,
        vec![(
            200,
            rest_page(sid2, "default", committed2, None).to_string(),
        )],
    );
    c2.open_session(sid2);
    let (id2, _) = next_resume(&mut rx2);
    c2.event(Event::Result {
        id: id2,
        result: Ok(json!({
            "session_id": sid2,
            "stored_session_id": sid2,
            "messages": [],
            "messages_omitted": true,
            "message_count": 2,
            "running": true,
            "replay_epoch": "ep-c",
            "last_sequence": 1,
            "subscription_id": "sub-c",
            "pending": [{"status": "started", "text": "question", "admission_id": "a2"}]
        })),
    });
    pump_history(&mut c2);
    assert_eq!(
        c2.rows()
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        vec!["question", "finished"]
    );
    c2.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.complete",
            "seq": 2,
            "session_id": sid2,
            "subscription_id": "sub-c",
            "admission_id": "a2",
            "payload": {"text": "finished"}
        }),
    });
    assert_eq!(
        c2.rows()
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        vec!["question", "finished"]
    );
    c2.poll_history(|| {});
    assert!(!c2.history.is_loading());
    server2.join().unwrap();
}

#[test]
fn tail_fallback_error_surfacing_lineage_and_session_info_fields() {
    // 404 and invalid JSON fall back once to session.resume(display_projection: true).
    for reply in [
        (404, "{}".to_owned()),
        (200, r#"{"object":"list"}"#.to_owned()),
    ] {
        let (mut c, mut rx) = online_client("default");
        let server = spawn_history(&mut c, vec![reply]);
        c.open_session("s-fb");
        let (id, _) = next_resume(&mut rx);
        c.event(Event::Result {
            id,
            result: Ok(json!({
                "session_id": "s-fb",
                "stored_session_id": "s-fb",
                "messages": [],
                "messages_omitted": true,
                "message_count": 3,
                "running": true,
                "pending": [{"status": "started", "text": "keep me"}]
            })),
        });
        while rx.try_recv().is_ok() {}
        pump_history(&mut c);
        let (id2, params2) = next_resume(&mut rx);
        assert_eq!(params2["display_projection"], true);
        assert!(params2["omit_messages"].is_null());
        c.event(Event::Result {
            id: id2,
            result: Ok(json!({
                "session_id": "s-fb",
                "stored_session_id": "s-fb",
                "messages": [{"id": 1, "role": "user", "content": "hi"}],
                "running": true,
                "pending": [{"status": "started", "text": "keep me"}]
            })),
        });
        assert!(c.history.legacy);
        assert!(c.error.is_empty());
        server.join().unwrap();
    }

    // 503 surfaces into tab.error, re-clicking retries, success clears it, lineage tip + case-insensitive profile pass.
    let (mut c, mut rx) = online_client("Default");
    let lineage_page = rest_page(
        "tip-2",
        "default",
        json!([
            {"id": 1, "session_id": "root-1", "role": "user", "display_kind": "hidden", "content": "skip"},
            {"id": 2, "session_id": "tip-2", "role": "assistant", "content": null, "tool_calls": [{"id": "x", "function": {"name": "terminal", "arguments": "{}"}}]}
        ]),
        None,
    );
    let server = spawn_history(
        &mut c,
        vec![
            (503, "{}".into()),
            (405, "{}".into()),
            (200, lineage_page.to_string()),
        ],
    );
    c.open_session("tip-2");
    let (id, _) = next_resume(&mut rx);
    // Unexpected empty without messages_omitted while pending exists still requests Kind::Tail.
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": "root-1",
            "stored_session_id": "root-1",
            "messages": [],
            "message_count": 2,
            "running": true,
            "replay_epoch": "ep-l",
            "last_sequence": 1,
            "subscription_id": "sub-l",
            "pending": [{"status": "started", "text": "ping"}]
        })),
    });
    while rx.try_recv().is_ok() {}
    pump_history(&mut c);
    assert_eq!(c.error, "History unavailable");
    assert_eq!(c.history.error, Some("History unavailable"));

    // Re-opening the same already-open failed tab retries the failed tail.
    c.open_session_in_place("root-1");
    pump_history(&mut c);
    assert_eq!(c.history.button(), Some("Use basic history"));
    assert_eq!(c.error, http::LEGACY);
    assert!(rx.try_recv().is_err());

    // Hidden-only + tool-call-only page with lineage tip & lowercase profile succeeds without error.
    c.history.error = Some("History unavailable");
    c.history.failed = Some(Kind::Tail);
    c.open_session_in_place("root-1");
    pump_history(&mut c);
    assert!(c.error.is_empty());
    assert!(c.history.error.is_none());

    // tool.progress never overwrites chat-wide status (Desktop gateway-event/tools.ts:74-102);
    // id-less frames are ignored (tool-progress.ts:40), keyed frames track per-call progress.
    c.chat.status = "Working…".into();
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "tool.progress", "seq": 2, "session_id": "root-1", "subscription_id": "sub-l",
            "payload": {"name": "mcp_sync", "message": null, "percent": 50}}),
    });
    assert_eq!(c.chat.status, "Working…");
    assert!(c.chat.tool_progress.is_empty());
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "tool.progress",
            "session_id": "root-1",
            "subscription_id": "sub-l",
            "payload": {"tool_id": "mcp-1", "name": "mcp_sync", "message": null, "percent": 50}
        }),
    });
    assert_eq!(c.chat.status, "Working…");
    let got = c.chat.tool_progress.format_for("mcp-1", "");
    assert_eq!(got.as_deref(), Some("50%"));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.info",
            "seq": 3,
            "session_id": "root-1",
            "subscription_id": "sub-l",
            "payload": {"branch": "", "version": "0.26.0"}
        }),
    });
    assert_eq!(c.chat.branch, None);
    assert_eq!(c.chat.server_version.as_deref(), Some("0.26.0"));
    c.disconnect();
    assert_eq!(c.chat.branch, None);
    assert_eq!(c.chat.server_version, None);
    server.join().unwrap();
}

#[test]
fn endpoint_accepts_localhost_plaintext_and_rejects_remote_plaintext() {
    let conn = |url: &str| Connection {
        url: url.into(),
        token: "synthetic-token".into(),
        oauth: false,
        profile: "default".into(),
    };
    for (raw, expected) in [
        (
            "http://localhost:8000",
            "http://localhost:8000/api/sessions/s1/messages",
        ),
        (
            "http://LOCALHOST:8000",
            "http://localhost:8000/api/sessions/s1/messages",
        ),
        (
            "ws://localhost:8000/api/ws",
            "http://localhost:8000/api/sessions/s1/messages",
        ),
        (
            "http://127.0.0.1:8000",
            "http://127.0.0.1:8000/api/sessions/s1/messages",
        ),
        (
            "http://[::1]:8000",
            "http://[::1]:8000/api/sessions/s1/messages",
        ),
        (
            "https://example.com",
            "https://example.com/api/sessions/s1/messages",
        ),
        (
            "wss://example.com/api/ws",
            "https://example.com/api/sessions/s1/messages",
        ),
    ] {
        let got = http::endpoint(&conn(raw), "s1").expect(raw);
        assert_eq!(got.as_str(), expected, "raw={raw}");
    }
    for bad in [
        "http://example.com",
        "ws://example.com/api/ws",
        "http://localhost.:8000",
        "http://localhost.example.com:8000",
        "http://198.51.100.10:8000",
    ] {
        assert_eq!(
            http::endpoint(&conn(bad), "s1"),
            Err(http::INVALID),
            "expected rejection for {bad}"
        );
    }
}

#[test]
fn pagination_terminates_on_empty_end_identical_cursor_and_duplicate_newer_ids() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-term";
    let around = json!({
        "session_id": sid, "profile": "default",
        "messages": [
            {"id": 99, "role": "user", "content": "u"},
            {"id": 100, "role": "assistant", "content": "a"}
        ],
        "pagination": {"offset": 98, "returned": 2, "has_older": true, "has_newer": true, "next_cursor": "c1"}
    });
    let dup_newer = json!({
        "session_id": sid, "profile": "default",
        "messages": [
            {"id": 100, "role": "assistant", "content": "a"},
            {"id": 99, "role": "user", "content": "u"}
        ],
        "pagination": {"offset": 99, "limit": 120, "order": "oldest", "returned": 2, "has_more": true}
    });
    let server = spawn_history(
        &mut c,
        vec![
            (200, rest_page(sid, "default", json!([{"id": 10, "role": "user", "content": "hi"}]), Some("c-same")).to_string()),
            (200, rest_page(sid, "default", json!([{"id": 9, "role": "user", "content": "x"}]), Some("c-same")).to_string()),
            (200, rest_page(sid, "default", json!([]), None).to_string()),
            (200, around.to_string()),
            (200, dup_newer.to_string()),
            (200, json!({"session_id": sid, "profile": "default", "messages": [], "pagination": {"offset": 0, "returned": 0, "has_older": true, "has_newer": true, "next_cursor": "c-empty"}}).to_string()),
        ],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid, "messages": [],
            "messages_omitted": true, "message_count": 1, "running": false
        })),
    });
    pump_history(&mut c);
    let (view, binding) = (c.view_id, c.binding);

    // Identical cursor -> rejected.
    c.history_click(view, binding);
    pump_history(&mut c);
    assert_eq!(c.history.error, Some("History cursor did not advance"));

    // Empty has_more: false page -> terminates cleanly and clears cursor.
    c.history_click(view, binding);
    pump_history(&mut c);
    assert_eq!(c.history.error, None);
    assert_eq!(c.history.button(), None);

    // Around -> Newer returning only already-seen IDs stops instead of oscillating.
    c.history_around(view, 100);
    pump_history(&mut c);
    assert!(c.history.is_historical());
    assert!(c.history.newer_available);
    c.history_newer_click(view, binding);
    pump_history(&mut c);
    assert!(!c.history.newer_available);
    assert!(!c.history.is_historical());
    assert_eq!(c.rows().len(), 2);

    // Around returning 0 rows clears both cursors.
    c.history_around(view, 1);
    pump_history(&mut c);
    assert!(!c.history.newer_available);
    assert_eq!(c.history.button(), None);
    server.join().unwrap();
}

#[test]
fn omitted_reconnect_rearms_reasoning_checks_admission_and_keeps_unpersisted_tail() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-rearm";
    let server = spawn_history(
        &mut c,
        vec![
            (200, rest_page(sid, "default", json!([
                {"id": 1, "role": "user", "content": "go"},
                {"id": 2, "role": "tool", "tool_call_id": "t1", "name": "terminal", "content": "ok"},
                {"id": 3, "role": "assistant", "content": "done"}
            ]), None).to_string()),
            (200, rest_page(sid, "default", json!([
                {"id": 1, "role": "user", "content": "go"},
                {"id": 3, "role": "assistant", "display_reasoning": "", "content": "done"}
            ]), None).to_string()),
        ],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid, "messages": [],
            "messages_omitted": true, "message_count": 1, "running": true,
            "execution_generation": 2, "replay_epoch": "ep", "last_sequence": 1,
            "subscription_id": "sub-1",
            "pending": [{"status": "started", "text": "go", "admission_id": "adm-1"}]
        })),
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "reasoning.delta", "seq": 2, "session_id": sid, "subscription_id": "sub-1", "payload": {"text": "part1"}}),
    });
    // Mid-turn refresh while reasoning is streaming re-arms chat.reasoning & streaming.
    c.refresh_chat();
    let (id2, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id: id2,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid, "messages": [],
            "messages_omitted": true, "message_count": 1, "running": true,
            "execution_generation": 2, "replay_epoch": "ep", "last_sequence": 2,
            "subscription_id": "sub-2",
            "pending": [{"status": "started", "text": "go", "admission_id": "adm-1"}]
        })),
    });
    assert_eq!(c.chat.reasoning, Some(1));
    assert!(c.rows()[1].streaming);
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "reasoning.delta", "seq": 3, "session_id": sid, "subscription_id": "sub-2", "payload": {"text": "+part2"}}),
    });
    assert_eq!(c.rows().len(), 2);
    assert_eq!(c.rows()[1].text, "part1+part2");

    // Different admission does not inherit the previous turn's mid-turn rows past prefix.
    c.chat.push("tool", "old-tool".into());
    c.refresh_chat();
    let (id3, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id: id3,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid, "messages": [],
            "messages_omitted": true, "message_count": 2, "running": true,
            "execution_generation": 2, "replay_epoch": "ep", "last_sequence": 3,
            "subscription_id": "sub-3",
            "pending": [{"status": "started", "text": "go", "admission_id": "adm-2"}]
        })),
    });
    assert_eq!(c.chat.reasoning, None);

    // Settled tail preserves omitted unpersisted reasoning before the matched tool,
    // and suppresses it when display_reasoning is explicitly "".
    c.chat.finish();
    c.chat.rows = vec![
        Row::test("user", "go"),
        Row::test("reasoning", "kept"),
        Row::test("assistant", "done"),
    ];
    c.history.prefix = 3;
    c.history.expected = true;
    c.history.request(Kind::Tail);
    pump_history(&mut c);
    assert_eq!(
        c.rows().iter().map(|r| r.role).collect::<Vec<_>>(),
        vec!["user", "reasoning", "tool", "assistant"]
    );
    assert_eq!(c.rows()[1].text, "kept");
    c.history.prefix = c.rows().len();
    c.history.request(Kind::Tail);
    pump_history(&mut c);
    assert!(c.rows().iter().all(|r| r.role != "reasoning"));
    server.join().unwrap();
}

#[test]
fn newer_page_enforces_window_cap_and_retain_shifts_active_user() {
    let mut tab = Tab::new(1);
    tab.history.historical = true;
    tab.history.newer_available = true;
    tab.history.ids = (1..=12000).collect();
    let mut page = Page::default();
    page.ids.insert(12001);
    page.rows.push(Row::test("user", "overflow"));
    let kind = Kind::Newer {
        offset: 11999,
        boundary_row_id: Some(12000),
    };
    assert_eq!(tab.apply_page(&kind, page), Err("History window full"));
    assert!(tab.history.ids.len() == 12000 && tab.chat.rows.is_empty() && tab.history.historical);

    let mut prev = Chat::default();
    prev.id = "s".into();
    prev.busy = true;
    prev.rows = vec![Row::test("user", "hi"), Row::test("tool", "t")];
    prev.active_user = Some(0);
    let mut next = Chat::default();
    next.id = "s".into();
    next.busy = true;
    next.rows = vec![Row::test("assistant", "a"), Row::test("user", "hi")];
    next.stream = Some(0);
    next.active_user = Some(1);
    let old = std::mem::take(&mut prev.rows);
    merge::retain_live_rows(&prev, &mut next, old);
    assert_eq!((next.stream, next.active_user), (Some(1), Some(2)));
}
