use super::*;
mod integration;
pub fn scroll_fixture() -> (Client, std::thread::JoinHandle<()>, impl FnMut(&mut Client)) {
    let (mut c, mut rx) = online(true);
    let rows = |from, to| {
        Value::Array((from..=to).map(|i: usize| json!({"id":i,"role":if i.is_multiple_of(2) {"assistant"} else {"user"},"content":if i%20==1 { "Same question".to_owned() } else { format!("Transcript message {i}") }})).collect())
    };
    let server = serve(
        &mut c,
        vec![
            (200, page(rows(41, 60), Some("c+1"))),
            (200, page(rows(21, 41), Some("next"))),
            (503, Value::Null),
            (200, page(rows(1, 21), None)),
            (200, page(rows(41, 60), Some("c+1"))),
        ],
    );
    attach(&mut c, &mut rx);
    load(&mut c);
    delta(&mut c, 2, "Live reply");
    (c, server, move |c| {
        c.with_tab(0, |c| {
            while rx.try_recv().is_ok() {}
            c.refresh_chat();
            let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else { panic!() };
            assert_eq!(method, "session.resume");
            c.event(Event::Result{id,result:Ok(json!({"session_id":"case","messages_omitted":true,"messages":[],"message_count":60,"running":true,"replay_epoch":"a","last_sequence":3,"subscription_id":"binding"}))});
        });
    })
}
fn online(modern: bool) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "synthetic".into(),
        profile: "qa".into(),
        oauth: true,
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification{method:"event".into(),params:json!({"type":"gateway.ready","payload":{"session_authority":true,"resumed_handshake":modern}})});
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}
#[test]
fn paging_negotiation() {
    for modern in [false, true] {
        let (mut c, mut rx) = online(modern);
        c.open_session("case");
        let Command::Rpc { method, params, .. } = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(method, "session.resume");
        assert_eq!(params["profile"], "qa");
        assert_eq!(params["omit_messages"] == true, modern);
        assert_eq!(params["display_projection"] == true, !modern);
    }
}

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::mpsc,
    time::Duration,
};
fn page(rows: Value, next: Option<&str>) -> Value {
    json!({"session_id":"case","profile":"qa","messages":rows,"pagination":{"limit":120,"order":"latest","returned":rows.as_array().unwrap().len(),"has_more":next.is_some(),"next_cursor":next}})
}
fn serve(c: &mut Client, replies: Vec<(u16, Value)>) -> std::thread::JoinHandle<()> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    c.connection.as_mut().unwrap().url =
        format!("http://{}/prefix", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut pages = replies.into_iter().enumerate();
        let mut saw_pins = false;
        while pages.len() != 0 {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut buf = vec![];
            while !buf.ends_with(b"\r\n\r\n") {
                let mut a = [0];
                s.read_exact(&mut a).unwrap();
                buf.push(a[0]);
                assert!(buf.len() < 8192)
            }
            let request = String::from_utf8(buf).unwrap();
            // Workspace also backfills sidebar pins. This read is not a history page.
            if request.starts_with("GET /prefix/api/profiles/sessions?limit=25&offset=0&min_messages=0&archived=exclude&order=recent&profile=qa ") {
                assert!(!saw_pins);
                saw_pins = true;
                assert!(request.to_lowercase().contains("authorization: bearer "));
                let body = json!({"sessions":[], "total":0}).to_string();
                write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                continue;
            }
            let (n, (status, reply)) = pages.next().unwrap();
            let served = reply["pagination"]["limit"].as_u64().unwrap_or(120);
            // A chat with nothing on screen asks for its first page only.
            let limit = if request.contains("&limit=30&") {
                30
            } else {
                served
            };
            assert!(request.starts_with(&format!("GET /prefix/api/sessions/case/messages?profile=qa&inline_images=false&limit={limit}&order=latest&include_compacted=true&tool_preview_chars=2048")));
            if status == 413 {
                s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
                continue;
            }
            assert!(request.to_lowercase().contains("authorization: bearer "));
            if n == 1 && reply["pagination"]["has_more"] == true {
                assert!(request.contains("before_cursor=c%2B1"));
            }
            let body = reply.to_string();
            write!(
                s,
                "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    })
}
fn attach(c: &mut Client, rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) {
    c.open_session("case");
    let Command::Rpc { id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    c.event(Event::Result{id,result:Ok(json!({"session_id":"case","stored_session_id":"case","messages":[],"message_count":3,"messages_omitted":true,"subscription_id":"binding","running":false,"replay_epoch":"a","last_sequence":1}))});
    let _ = rx.try_recv(); // config.get {key: "busy"}
    assert!(
        matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "approval.pending")
    );
}
fn submit_read(c: &mut Client) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    c.poll_history(move || {
        let _ = tx.send(());
    });
    rx
}
fn load(c: &mut Client) {
    let rx = submit_read(c);
    rx.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
}
pub fn delta(c: &mut Client, n: u64, text: &str) {
    c.event(Event::Notification{method:"event".into(),params:json!({"type":"message.delta","seq":n,"session_id":"case","subscription_id":"binding","payload":{"text":text}})});
}
#[test]
fn background_stream_during_hydration_and_overlap() {
    let (mut c, mut rx) = online(true);
    let server = serve(
        &mut c,
        vec![
            (
                200,
                page(
                    json!([{"id":3,"role":"user","content":"repeat"},{"id":4,"role":"assistant","content":"raw","display_content":"shown"}]),
                    Some("c+1"),
                ),
            ),
            (
                200,
                page(
                    json!([{"id":1,"role":"user","content":"repeat"},{"id":2,"role":"assistant","content":"hide","display_kind":"hidden"},{"id":3,"role":"user","content":"repeat"}]),
                    Some("next"),
                ),
            ),
            (
                200,
                page(
                    json!([{"id":1,"role":"user","content":"repeat"}]),
                    Some("c+1"),
                ),
            ),
        ],
    );
    attach(&mut c, &mut rx);
    let owner = (c.view_id, c.binding);
    let done = submit_read(&mut c);
    c.new_tab();
    c.draft = "background owner".into();
    delta(&mut c, 2, "A");
    done.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
    let key = c.tabs[0].rows()[0].key;
    c.history_click(owner.0, owner.1);
    load(&mut c);
    delta(&mut c, 3, " B");
    delta(&mut c, 3, "duplicate");
    let rows = c.tabs[0].rows();
    assert_eq!(rows[1].key, key);
    assert_eq!(
        rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        ["repeat", "repeat", "shown", "A B"]
    );
    assert!(c.rows().is_empty());
    assert_eq!(c.draft, "background owner");
    c.history_click(owner.0, owner.1);
    load(&mut c);
    assert_eq!(
        c.tabs[0].history.error,
        Some("History cursor did not advance")
    );
    server.join().unwrap();
}
#[test]
fn wrong_owner_empty_page_and_retry_keep_snapshot() {
    let (mut c, mut rx) = online(true);
    let good = page(json!([{"role":"user","id":7,"content":"tail"}]), None);
    let mut wrong = good.clone();
    wrong["profile"] = json!("other");
    let mut swapped = good.clone();
    swapped["session_id"] = json!("another");
    let server = serve(
        &mut c,
        vec![
            (503, json!({})),
            (200, wrong),
            (200, swapped),
            (200, page(json!([]), None)),
            (200, good),
        ],
    );
    c.chat.stored = "case".into();
    c.chat.id = "case".into();
    c.chat.push("user", "preserve".into());
    c.refresh_chat();
    let Command::Rpc { id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    c.event(Event::Result {
        id,
        result: Ok(
            json!({"session_id":"case","messages_omitted":true,"messages":[],"message_count":1}),
        ),
    });
    let _ = rx.try_recv(); // config.get {key: "busy"}
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Rpc { method, .. }) if method == "approval.pending"
    ));
    for _ in 0..4 {
        load(&mut c);
        assert_eq!(c.rows()[0].text, "preserve");
        assert_eq!(c.history.button(), Some("Retry history"));
        c.history_click(c.view_id, c.binding);
    }
    load(&mut c);
    assert_eq!(c.rows()[0].text, "tail");
    assert_eq!(c.phase, Phase::Online);
    assert!(rx.try_recv().is_err());
    server.join().unwrap();
}
#[test]
fn late_page_cannot_cross_disconnect() {
    let (mut c, mut rx) = online(true);
    let server = serve(
        &mut c,
        vec![(
            200,
            page(json!([{"id":1,"role":"user","content":"stale"}]), None),
        )],
    );
    attach(&mut c, &mut rx);
    let done = submit_read(&mut c);
    done.recv_timeout(Duration::from_secs(15)).unwrap();
    c.event(Event::Disconnected("Gateway stopped responding".into()));
    c.poll_history(|| {});
    assert!(c.rows().is_empty());
    server.join().unwrap();
}
#[test]
fn older_rest_is_explicit_bounded_reopen() {
    let (mut c, mut rx) = online(true);
    let server = serve(&mut c, vec![(405, json!({}))]);
    attach(&mut c, &mut rx);
    load(&mut c);
    assert_eq!(c.history.button(), Some("Use basic history"));
    assert!(rx.try_recv().is_err());
    c.history_click(c.view_id, c.binding);
    let Command::Rpc { method, params, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(method, "session.resume");
    assert!(params["omit_messages"].is_null());
    assert_eq!(params["display_projection"], true);
    server.join().unwrap();
}
#[test]
fn large_get_shrinks_but_never_reissues_an_rpc() {
    let (mut c, mut rx) = online(true);
    let mut small = page(json!([{"id":77,"role":"assistant","content":"tail"}]), None);
    small["pagination"]["limit"] = json!(15);
    let server = serve(&mut c, vec![(413, json!({})), (200, small)]);
    attach(&mut c, &mut rx);
    load(&mut c);
    assert!(rx.try_recv().is_err());
    assert_eq!(c.rows()[0].text, "tail");
    server.join().unwrap();
}
#[test]
fn finish_racing_initial_read_uses_new_barrier_once() {
    let (mut c, mut rx) = online(true);
    let server = serve(
        &mut c,
        vec![
            (
                200,
                page(json!([{"id":1,"role":"user","content":"question"}]), None),
            ),
            (
                200,
                page(
                    json!([{"id":1,"role":"user","content":"question"},{"id":2,"role":"assistant","content":"finished"}]),
                    None,
                ),
            ),
        ],
    );
    attach(&mut c, &mut rx);
    let done = submit_read(&mut c);
    done.recv_timeout(Duration::from_secs(15)).unwrap();
    delta(&mut c, 2, "part");
    c.event(Event::Notification{method:"event".into(),params:json!({"type":"message.complete","seq":3,"session_id":"case","subscription_id":"binding","payload":{"text":"finished"}})});
    assert_eq!(c.rows()[0].text, "finished");
    load(&mut c);
    assert_eq!(
        c.rows().iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        ["question", "finished"]
    );
    server.join().unwrap();
}
#[test]
fn explicit_reopen_after_unsupported_omit_only() {
    let (mut c, mut rx) = online(true);
    c.open_session("case");
    let Command::Rpc { id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    c.event(Event::Result {
        id,
        result: Err("unknown field omit_messages".into()),
    });
    assert!(c.retry);
    assert!(rx.try_recv().is_err());
    c.refresh_chat();
    let Command::Rpc { params, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(params["display_projection"], true);
    assert!(params["omit_messages"].is_null());
}
#[test]
fn adjacent_calls_use_the_physical_session_and_nonempty_id() {
    let (mut c, mut rx) = online(true);
    let mut rows = vec![];
    for (i, (owner, id)) in [
        ("one", Some("B")),
        ("one", Some("A")),
        ("two", Some("C")),
        ("one", None),
        ("one", Some("unknown")),
        ("one", Some("")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut m = json!({"id":i+12,"session_id":owner,"role":"tool","tool_name":"read_file","content":format!("result {i}"),"content_truncated":i==1});
        if let Some(id) = id {
            m["tool_call_id"] = json!(id);
        }
        rows.push(m);
    }
    for i in 18..=131 {
        rows.push(json!({"id":i,"role":"assistant","content":"reply"}));
    }
    assert_eq!(rows.len(), 120);
    let newest = page(Value::Array(rows), Some("c+1"));
    let older = page(
        json!([{"id":10,"role":"user","content":"older"},
        {"id":11,"session_id":"one","role":"assistant","tool_calls":[
        {"id":"A","function":{"name":"read_file","arguments":{"path":"alpha.txt"}}},
        {"id":"B","function":{"name":"read_file","arguments":{"path":"beta.txt"}}},
        {"id":"C","function":{"name":"read_file","arguments":{"path":"different-session.txt"}}},
        {"function":{"name":"read_file","arguments":{"path":"never.txt"}}}]}]),
        None,
    );
    let server = serve(
        &mut c,
        vec![(200, newest.clone()), (200, older), (200, newest)],
    );
    c.set_view_height(9_000.0); // Asks for a full page.
    attach(&mut c, &mut rx);
    load(&mut c);
    assert_eq!(c.rows().len(), 120);
    let key = c.rows()[0].key;
    c.draft = "mine".into();
    let owner = (c.view_id, c.binding);
    c.history_click(owner.0, owner.1);
    let done = submit_read(&mut c);
    c.new_tab();
    c.draft = "other".into();
    delta(&mut c, 2, "begin");
    done.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
    delta(&mut c, 3, " end");
    assert_eq!(c.draft, "other");
    c.select(0);
    assert_eq!(c.draft, "mine");
    assert_eq!(c.rows().last().unwrap().text, "begin end");
    for round in 0..2 {
        assert_eq!(c.rows()[1].key, key);
        assert!(c.rows()[1].text.contains("beta.txt"));
        assert!(c.rows()[2].text.contains("alpha.txt"));
        assert!(c.rows()[2].text.ends_with(PREVIEW_SUFFIX));
        for m in &c.rows()[3..7] {
            assert!(!m.text.contains(".txt"));
        }
        if round == 0 {
            assert!(rx.try_recv().is_err());
            c.refresh_chat();
            let Command::Rpc { id, .. } = rx.try_recv().unwrap() else {
                panic!()
            };
            c.event(Event::Result{id,result:Ok(json!({"session_id":"case","messages_omitted":true,"messages":[],"message_count":131,"running":true,"replay_epoch":"a","last_sequence":3,"subscription_id":"binding"}))});
            load(&mut c);
        }
    }
    assert_eq!(c.rows().last().unwrap().text, "begin end");
    server.join().unwrap();
}

#[test]
fn session_list_omits_include_archived_and_keeps_cache_when_live_precedes_stored_error() {
    let (mut c, mut rx) = online(true);
    c.pending
        .retain(|_, p| !matches!(p.action, Action::List { .. }));
    c.search = "alpha".into();
    c.list(false);
    let rev = c.sidebar_revision;
    let mut count = 0;
    while let Ok(Command::Rpc { method, params, .. }) = rx.try_recv() {
        assert_eq!(method, "session.list");
        assert!(params.get("include_archived").is_none(), "params={params}");
        let obj = params.as_object().unwrap();
        if params["scope"] == "stored" {
            assert!(obj.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "scope" | "picker" | "limit" | "query" | "profile"
                )
            }));
        } else {
            assert_eq!(params["scope"], "live");
            assert!(
                obj.keys()
                    .all(|k| matches!(k.as_str(), "scope" | "picker" | "limit" | "profile"))
            );
        }
        count += 1;
    }
    assert_eq!(count, 2);

    // Live replying before stored succeeds waits for stored, then merges both.
    c.event(Event::Result {
        id: rev + 1,
        result: Ok(json!({"sessions": [{"id": "live-1", "title": "alpha live", "running": true}]})),
    });
    assert!(c.sessions.is_empty());
    c.event(Event::Result {
        id: rev,
        result: Ok(json!({"sessions": [{"id": "stored-1", "title": "alpha stored"}], "next_cursor": "cur-1"})),
    });
    let mut ids: Vec<&str> = c.sessions.iter().map(|s| s.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["live-1", "stored-1"]);

    // Cursor append also omits include_archived.
    c.list(true);
    let Command::Rpc {
        id: app_id,
        method,
        params,
    } = rx.try_recv().unwrap()
    else {
        panic!("expected append rpc");
    };
    assert_eq!(method, "session.list");
    assert_eq!(params["cursor"], "cur-1");
    assert!(params.get("include_archived").is_none());
    c.event(Event::Result {
        id: app_id,
        result: Ok(json!({"sessions": []})),
    });

    // Live replying before stored fails must preserve cached sessions.
    c.list(false);
    let rev2 = c.sidebar_revision;
    while rx.try_recv().is_ok() {}
    c.event(Event::Result {
        id: rev2 + 1,
        result: Ok(json!({"sessions": []})),
    });
    c.event(Event::Result {
        id: rev2,
        result: Err("invalid_params".into()),
    });
    assert!(c.list_failed);
    let mut kept: Vec<&str> = c.sessions.iter().map(|s| s.id.as_str()).collect();
    kept.sort_unstable();
    assert_eq!(kept, ["live-1", "stored-1"]);
}

#[test]
fn parse_session_git_branch_trims_and_rejects_empty() {
    let ok = parse_session_git_branch(&json!({"git_branch": "  feat/w25  "}));
    assert_eq!(ok.as_deref(), Some("feat/w25"));
    let bad = json!([{}, {"git_branch": null}, {"git_branch": ""}, {"git_branch": "   \t  "}, {"git_branch": 42}, {"git_branch": true}]);
    let f = parse_session_git_branch;
    assert!(array(&bad).iter().all(|r| f(r).is_none()));
}

#[test]
fn session_list_dedups_filters_query_and_caps_total() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.query = "Alpha".into();
    let live = json!({"sessions": [{"id": "s1", "title": "ALPHA one"}, {"id": "sub-alpha", "title": "other"}, {"id": "beta", "title": "nope"}, {"id": "sub-alpha", "title": "dup"}, {"id": "dup-0", "title": "alpha", "message_count": 0}, {"id": "dup-0", "title": "alpha", "message_count": 0, "running": true}]});
    c.apply_session_list(0, true, &live);
    let mut ids: Vec<&str> = c.sessions.iter().map(|s| s.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["dup-0", "s1", "sub-alpha"]);
    (c.replace_list, c.query) = (true, String::new());
    let cap = sessions::MAX_SESSIONS + 10;
    let row = |i| json!({"id": format!("s-{}", i % cap)});
    let rows: Vec<_> = (0..cap + 20).map(row).collect();
    c.apply_session_list(0, false, &json!({"sessions": rows}));
    let extra = json!({"sessions": [{"id": "extra-1"}, {"id": "extra-2"}]});
    c.apply_session_list(0, false, &extra);
    assert!(
        c.sessions.len() == sessions::MAX_SESSIONS
            && c.session_extras.len() == sessions::MAX_SESSIONS
    );
}

#[test]
fn session_list_out_of_scope_stored_clears_replace_list_and_many_clients_do_not_evict() {
    // Seed one client (profile "qa") with cached session.
    let (mut c, mut rx) = online(true);
    c.pending
        .retain(|_, p| !matches!(p.action, Action::List { .. }));
    c.list(false);
    let r0 = c.sidebar_revision;
    while rx.try_recv().is_ok() {}
    c.event(Event::Result {
        id: r0,
        result: Ok(json!({"sessions": [{"id": "keep-1", "title": "Keep"}]})),
    });
    c.event(Event::Result {
        id: r0 + 1,
        result: Ok(json!({"sessions": []})),
    });
    assert_eq!(c.sessions.len(), 1);

    // Out-of-scope stored reply before live clears replace_list so live cannot wipe cache.
    c.list(false);
    let r1 = c.sidebar_revision;
    while rx.try_recv().is_ok() {}
    c.event(Event::Result {
        id: r1,
        result: Ok(json!({"profile": "other", "sessions": []})),
    });
    assert!(!c.replace_list);
    c.event(Event::Result {
        id: r1 + 1,
        result: Ok(json!({"sessions": []})),
    });
    assert_eq!(c.sessions.len(), 1);
    assert_eq!(c.sessions[0].id, "keep-1");

    // Live reply before out-of-scope stored also clears replace_list and preserves cache.
    c.list(false);
    let r2 = c.sidebar_revision;
    while rx.try_recv().is_ok() {}
    c.event(Event::Result {
        id: r2 + 1,
        result: Ok(json!({"sessions": [{"id": "l-tmp", "title": "Tmp"}]})),
    });
    c.event(Event::Result {
        id: r2,
        result: Ok(json!({"profile": "other", "sessions": []})),
    });
    assert!(!c.replace_list);
    assert_eq!(c.sessions.len(), 1);
    assert_eq!(c.sessions[0].id, "keep-1");

    // Offline list() call prunes any pending deferred live entry cleanly.
    c.list(false);
    let r3 = c.sidebar_revision;
    c.event(Event::Result {
        id: r3 + 1,
        result: Ok(json!({"sessions": [{"id": "stale-live", "title": "Stale"}]})),
    });
    c.phase = Phase::Lost;
    c.list(false);
    c.phase = Phase::Online;
    c.event(Event::Result {
        id: r3,
        result: Ok(json!({"sessions": [{"id": "fresh-1", "title": "Fresh"}]})),
    });
    assert_eq!(
        c.sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["fresh-1"]
    );

    // 12 concurrent clients receiving live before stored do not evict each other.
    let mut clients: Vec<_> = (0..12)
        .map(|i| {
            let (mut cl, _rx) = online(true);
            cl.pending
                .retain(|_, p| !matches!(p.action, Action::List { .. }));
            cl.list(false);
            let rev = cl.sidebar_revision;
            cl.event(Event::Result {
                id: rev + 1,
                result: Ok(json!({"sessions": [{"id": format!("live-{i}"), "title": "L"}]})),
            });
            (i, cl, _rx, rev)
        })
        .collect();
    for (i, cl, _rx, rev) in &mut clients {
        cl.event(Event::Result {
            id: *rev,
            result: Ok(json!({"sessions": [{"id": format!("stored-{i}"), "title": "S"}]})),
        });
        let mut ids: Vec<&str> = cl.sessions.iter().map(|s| s.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, [format!("live-{i}"), format!("stored-{i}")]);
    }
}
