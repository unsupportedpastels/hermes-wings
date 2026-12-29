//! The composer queue belongs to a view even before its first handshake.
use super::*;
use crate::core::send_gate::{Answer, Passed, SendGate};

async fn confirm_path(f: &mut Fixture, paths: &[&[&str]]) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let wake = std::sync::Arc::new(move || {
        let _ = tx.send(());
    });
    f.client.poll_redirects(wake.clone());
    for path in paths {
        let mut quiet = vec![];
        let mut http = asking(&f.server, &mut quiet).await;
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(http.read_u8().await.unwrap());
            assert!(request.len() < 8192);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with(&format!(
            "GET /api/sessions/{}/latest-descendant?profile=default ",
            path[0]
        )));
        let body =
            json!({"requested_session_id":path[0],"path":path,"session_id":path.last().unwrap()})
                .to_string();
        http.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    }
    timeout(WAIT, rx.recv()).await.unwrap().unwrap();
    f.client.poll_redirects(wake);
}

#[tokio::test]
async fn chat_open_rotation_after_click_uses_the_agents_own_path() {
    let (mut f, mut s) = start().await;
    f.client.open_session_in_place("same");
    let rpc = until(&mut s, "session.resume").await;
    f.client.draft = "rotated while opening".into();
    assert!(f.client.queue_current_draft());
    f.result(
        &mut s,
        &rpc,
        json!({"session_id":"tip","stored_session_id":"tip","subscription_id":"next"}),
    )
    .await;
    assert!(f.client.opening());
    confirm_path(&mut f, &[&["same", "middle", "tip"]]).await;
    let sent = until(&mut s, "prompt.submit").await;
    assert_eq!(sent["params"]["session_id"], "tip");
    assert_eq!(sent["params"]["text"], "rotated while opening");
}

async fn start() -> (Fixture, Socket) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tx, rx) = crate::transport::start(|| {});
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: format!("http://{}", server.local_addr().unwrap()),
        ..account()
    });
    let mut f = Fixture { server, rx, client };
    let mut a = f.dial(1).await;
    f.startup(&mut a, "default", 9).await;
    (f, a)
}

async fn until(s: &mut Socket, method: &str) -> Value {
    loop {
        let rpc = read_any(s).await;
        if rpc["method"] == method {
            return rpc;
        }
        assert_ne!(rpc["method"], "session.create");
        assert_ne!(
            rpc["method"], "prompt.submit",
            "early or duplicate send: {rpc}"
        );
    }
}

#[tokio::test]
async fn chat_open_queues_through_the_gate_on_the_right_socket_once() {
    let (mut f, mut home) = start().await;
    f.client.set_send_gate(SendGate::Ask);
    f.client.open_session_in_place("same");
    let first = until(&mut home, "session.resume").await;
    f.client.draft = "home".into();
    assert!(f.client.queue_current_draft());
    assert!(f.client.open_agent_session_in_place("lab", "same"));
    f.client.draft = "lab".into();
    assert!(f.client.queue_current_draft());
    let mut lab = f.dial(2).await;
    let second = until(&mut lab, "session.resume").await;
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", other.local_addr().unwrap());
    let key = crate::remote_owner::encode("open-away", "default");
    assert!(
        f.client
            .open_remote_session(&key, Connection { url, ..account() }, "same")
    );
    f.client.draft = "away".into();
    assert!(f.client.queue_current_draft());
    f.server = other;
    let mut away = f.dial(3).await;
    let third = until(&mut away, "session.resume").await;
    assert!(f.client.take_asks().is_empty());
    let mut ids = std::collections::HashSet::new();
    for (s, r, name, profile) in [
        (&mut lab, second, "lab", "lab"),
        (&mut home, first, "home", "default"),
        (&mut away, third, "away", "default"),
    ] {
        let mut body = snapshot();
        body["running"] = json!(name != "home");
        body["pending"] = json!([]);
        f.result(s, &r, body).await;
        if name != "away" {
            assert!(f.client.take_asks().is_empty());
            let idx = if name == "lab" { 1 } else { 0 };
            assert!(f.client.tabs[idx].queue.parked);
            f.client.with_tab(idx, Client::resume_queue);
        }
        let asks = f.client.take_asks();
        assert_eq!(asks.len(), 1, "{name}");
        assert_eq!(asks[0].text, name);
        let answer = Answer::Send(Passed {
            text: format!("checked-{name}"),
            ..Default::default()
        });
        f.client.answer_ask(asks[0].seq, answer.clone());
        f.client.answer_ask(asks[0].seq, answer);
        let sent = until(s, "prompt.submit").await;
        let p = &sent["params"];
        assert_eq!(p["profile"], profile);
        assert_eq!(p["session_id"], "same");
        assert_eq!(p["text"], format!("checked-{name}"));
        assert!(ids.insert(p["submission_id"].clone()));
        f.client.advance_sends();
    }
    for (i, s) in [&mut home, &mut lab, &mut away].into_iter().enumerate() {
        f.client.select(i);
        let _barrier = f
            .client
            .rpc_result("session.info", json!({"session_id":"same"}));
        until(s, "session.info").await;
    }
}

#[tokio::test]
async fn chat_open_never_retargets_waiting_input_on_a_mismatched_resume() {
    let (mut f, mut socket) = start().await;
    f.client.open_session_in_place("same");
    let rpc = until(&mut socket, "session.resume").await;
    f.client.draft = "for the original only".into();
    assert!(f.client.queue_current_draft());
    let wrong = json!({"session_id":"other","stored_session_id":"other"});
    f.result(&mut socket, &rpc, wrong).await;
    confirm_path(&mut f, &[&["same"], &["other"]]).await;
    assert!(f.client.retry && f.client.chat.id.is_empty());
    assert_eq!(f.client.draft, "for the original only");
    assert!(f.client.queue.entries.is_empty());
    let _barrier = f.client.rpc_result("session.list", json!({}));
    until(&mut socket, "session.list").await;
}

#[tokio::test]
async fn chat_open_timeout_uses_a_new_socket() {
    let (mut f, mut first) = start().await;
    f.client.open_session_in_place("same");
    let resume = until(&mut first, "session.resume").await;
    // Expire the read at the event boundary without making the suite wait
    // for the wire deadline. Both dials and the queued send use real sockets.
    f.client.chat.push("user", "already visible".into());
    f.client.draft = "for this chat".into();
    assert!(f.client.queue_current_draft());
    f.client.event(Event::Result {
        id: resume["id"].as_u64().unwrap(),
        result: Err(crate::transport::RPC_TIMED_OUT.into()),
    });
    f.client.poll_history(|| {});
    assert_eq!(f.client.phase, Phase::Connecting);
    f.one(); // The wire retires the outstanding read.
    f.one(); // The retired socket's Disconnected is fenced by the new dial.
    let mut again = f.dial(2).await;
    let retry = until(&mut again, "session.resume").await;
    assert_eq!(retry["params"]["session_id"], "same");
    f.result(&mut again, &retry, snapshot()).await;
    assert!(!f.client.opening() && !f.client.retry);
    let sent = until(&mut again, "prompt.submit").await;
    assert_eq!(sent["params"]["text"], "for this chat");
    assert_eq!(sent["params"]["session_id"], "same");
}
#[tokio::test]
async fn chat_open_does_not_confuse_a_runtime_id_with_a_different_stored_chat() {
    let (mut f, mut socket) = start().await;
    f.client.open_session_in_place("same");
    let rpc = until(&mut socket, "session.resume").await;
    f.client.draft = "for the original only".into();
    assert!(f.client.queue_current_draft());
    let wrong = json!({"session_id":"same","stored_session_id":"other"});
    f.result(&mut socket, &rpc, wrong).await;
    assert!(f.client.retry && f.client.chat.id.is_empty());
    let _barrier = f.client.rpc_result("session.list", json!({}));
    until(&mut socket, "session.list").await;
}

#[tokio::test]
async fn chat_open_missing_saved_chat_keeps_input_bound_for_retry() {
    let (mut f, mut socket) = start().await;
    f.client.restore_tabs(&[crate::core::saved_tabs::SavedTab {
        agent: "default".into(),
        chat: "same".into(),
        ..Default::default()
    }]);
    f.client.select(1);
    let rpc = until(&mut socket, "session.resume").await;
    f.client.draft = "never send elsewhere".into();
    assert!(f.client.queue_current_draft());
    post(&mut socket, json!({"jsonrpc":"2.0","id":rpc["id"],"error":{"code":-32001,"message":"session not found"}})).await;
    f.one();
    assert_eq!(f.client.chat.stored, "same");
    assert!(f.client.retry && f.client.chat.id.is_empty());
    assert_eq!(f.client.draft, "never send elsewhere");
    assert!(f.client.queue.entries.is_empty());
    let _barrier = f.client.rpc_result("session.list", json!({}));
    until(&mut socket, "session.list").await;
}
#[tokio::test]
async fn chat_open_stop_returns_waiting_input_without_interrupting_the_turn() {
    let (mut f, mut socket) = start().await;
    f.client.open_session_in_place("same");
    let rpc = until(&mut socket, "session.resume").await;
    f.client.draft = "take this back".into();
    assert!(f.client.queue_current_draft());
    f.client.stop();
    assert_eq!(f.client.draft, "take this back");
    assert!(f.client.queue.entries.is_empty());
    f.result(&mut socket, &rpc, snapshot()).await;
    let _barrier = f
        .client
        .rpc_result("session.info", json!({"session_id":"same"}));
    until(&mut socket, "session.info").await;
}

#[tokio::test]
async fn chat_open_timeout_keeps_streaming_neighbor_on_its_socket() {
    let (mut f, mut s) = start().await;
    f.client.open_session_in_place("same");
    let first = until(&mut s, "session.resume").await;
    let mut live = snapshot();
    live["running"] = json!(true);
    f.result(&mut s, &first, live).await;
    f.emit(&mut s, 1, "message.delta", json!({"text":"first"}))
        .await;
    let owner = f.client.view_id;
    f.client.open_session("other");
    let resume = until(&mut s, "session.resume").await;
    f.emit(&mut s, 2, "message.delta", json!({"text":" second"}))
        .await;
    f.client.event(Event::Result {
        id: resume["id"].as_u64().unwrap(),
        result: Err(crate::transport::RPC_TIMED_OUT.into()),
    });
    f.client.poll_history(|| {});
    assert_eq!(f.client.phase, Phase::Online);
    let retry = until(&mut s, "session.resume").await;
    assert_eq!(retry["params"]["session_id"], "other");
    f.emit(&mut s, 3, "message.delta", json!({"text":" third"}))
        .await;
    let tab = &f.client.tabs[f.client.index_of(owner).unwrap()];
    assert!(tab.rows().iter().any(|r| r.text == "first second third"));
}

#[tokio::test]
async fn chat_open_gateway_resolves_legacy_tip_and_logical_owner() {
    for (asked, target) in [
        ("root", "tip"),
        ("middle", "tip"),
        ("tip", "root"),
        ("middle", "root"),
    ] {
        let (mut f, mut s) = start().await;
        f.client.apply_session_list(100,false,&json!({"sessions":[{"id":"tip","_lineage_root_id":"root","_lineage_ids":["root","middle","tip"]}]}));
        f.client.open_session_in_place(asked);
        let rpc = until(&mut s, "session.resume").await;
        f.client.draft = "for this chain".into();
        assert!(f.client.queue_current_draft());
        f.result(
            &mut s,
            &rpc,
            json!({"session_id":target,"stored_session_id":target,"subscription_id":"here"}),
        )
        .await;
        assert_eq!(f.client.chat.id, target, "{asked}");
        let sent = until(&mut s, "prompt.submit").await;
        assert_eq!(sent["params"]["session_id"], target);
    }
}

#[tokio::test]
async fn chat_open_archived_during_resume_returns_input() {
    let (mut f, mut s) = start().await;
    f.client.open_session_in_place("same");
    let rpc = until(&mut s, "session.resume").await;
    f.client.draft = "do not unarchive".into();
    assert!(f.client.queue_current_draft());
    f.result(
        &mut s,
        &rpc,
        json!({"session_id":"same","info":{"archived":true}}),
    )
    .await;
    assert_eq!(f.client.draft, "do not unarchive");
    assert!(f.client.error.contains("archived"));
    let _barrier = f.client.rpc_result("session.list", json!({}));
    until(&mut s, "session.list").await;
}

#[tokio::test]
async fn chat_open_gateway_pauses_when_the_person_leaves_the_agent() {
    let (mut f, mut s) = start().await;
    f.client.open_session_in_place("same");
    let rpc = until(&mut s, "session.resume").await;
    let owner = f.client.view_id;
    f.client.draft = "review before sending".into();
    assert!(f.client.queue_current_draft());
    assert!(f.client.open_agent_session_in_place("lab", "same"));
    let idx = f.client.index_of(owner).unwrap();
    assert!(f.client.tabs[idx].queue.parked);
    let mut lab = f.dial(2).await;
    let _ = until(&mut lab, "session.resume").await;
    f.result(&mut s, &rpc, snapshot()).await;
    f.client.select(idx);
    let _barrier = f
        .client
        .rpc_result("session.info", json!({"session_id":"same"}));
    until(&mut s, "session.info").await;
    assert_eq!(f.client.queue.entries[0].text, "review before sending");
}

#[tokio::test]
async fn chat_open_gateway_two_waiting_inputs_stay_in_order() {
    let (mut f, mut s) = start().await;
    f.client.open_session_in_place("same");
    let rpc = until(&mut s, "session.resume").await;
    for text in ["first", "second"] {
        f.client.draft = text.into();
        assert!(f.client.queue_current_draft());
    }
    let mut body = snapshot();
    body["running"] = json!(true);
    f.result(&mut s, &rpc, body).await;
    let mut ids = std::collections::HashSet::new();
    for text in ["first", "second"] {
        let rpc = until(&mut s, "prompt.submit").await;
        assert_eq!(rpc["params"]["text"], text);
        assert!(ids.insert(rpc["params"]["submission_id"].clone()));
    }
    let _barrier = f
        .client
        .rpc_result("session.info", json!({"session_id":"same"}));
    until(&mut s, "session.info").await;
}

#[tokio::test]
async fn chat_open_gateway_full_timeout_waits_for_explicit_retry() {
    let (mut f, mut s) = start().await;
    f.client.reader.modern = false;
    f.client.open_session_in_place("same");
    let rpc = until(&mut s, "session.resume").await;
    assert_eq!(rpc["params"]["display_projection"], true);
    f.client.event(Event::Result {
        id: rpc["id"].as_u64().unwrap(),
        result: Err(crate::transport::RPC_TIMED_OUT.into()),
    });
    f.client.poll_history(|| {});
    assert!(f.client.retry && !f.client.opening());
    assert_eq!(f.client.phase, Phase::Online);
}
