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

#[tokio::test]
async fn chat_open_overdue_model_list_does_not_block_reconnect_or_drop_list() {
    let (mut f, mut first) = start().await;
    f.client.load_models_refresh(true);
    let initial = until(&mut first, "model.options").await;
    let catalog = |slug: &str| json!({"model": "m", "provider": slug, "providers": [{"slug": slug, "models": ["m"]}]});
    f.result(&mut first, &initial, catalog("acme")).await;
    assert_eq!(f.client.model_catalog[0].slug, "acme");

    // Refresh times out at 30 s and stays overdue (late) while keeping the cached list.
    f.client.load_models_refresh(true);
    let slow_models = until(&mut first, "model.options").await;
    let slow_id = slow_models["id"].as_u64().unwrap();
    f.client.event(Event::Result {
        id: slow_id,
        result: Err(crate::transport::RPC_TIMED_OUT.into()),
    });
    assert!(f.client.models_outdated() && f.client.models_loading() && !f.client.models_awaited());
    assert!(
        f.client
            .models_error()
            .is_some_and(|e| e.starts_with("Hermes is taking too long"))
    );

    // A full resume stays alive while an overdue model list keeps waiting.
    f.client.reader.modern = false;
    f.client.open_session_in_place("full");
    let full = until(&mut first, "session.resume").await;
    assert_eq!(f.client.phase, Phase::Online);
    f.result(
        &mut first,
        &full,
        json!({"session_id": "full", "stored_session_id": "full"}),
    )
    .await;
    assert_eq!(f.client.chat.id, "full");

    // A paged resume whose first attempt times out still forces a reconnect despite the late read.
    f.client.reader.modern = true;
    f.client.open_session_in_place("same");
    let resume = until(&mut first, "session.resume").await;
    f.client.chat.push("user", "already visible".into());
    f.client.draft = "after reconnect".into();
    assert!(f.client.queue_current_draft());
    f.client.event(Event::Result {
        id: resume["id"].as_u64().unwrap(),
        result: Err(crate::transport::RPC_TIMED_OUT.into()),
    });
    f.client.poll_history(|| {});
    assert_eq!(f.client.phase, Phase::Connecting);
    loop {
        let ev = f.rx.recv_timeout(WAIT).expect("old socket closes");
        let done = matches!(ev, Event::Disconnected(_));
        f.client.event(ev);
        if done {
            break;
        }
    }
    let mut again = f.dial(2).await;
    assert_eq!(f.client.model_catalog[0].slug, "acme");
    assert!(f.client.models_error().is_none() && f.client.models_outdated());
    let mut retry = None;
    let mut fresh_models = None;
    while retry.is_none() || fresh_models.is_none() {
        let rpc = read_any(&mut again).await;
        match rpc["method"].as_str() {
            Some("session.resume") if retry.is_none() => retry = Some(rpc),
            Some("model.options") if fresh_models.is_none() => fresh_models = Some(rpc),
            Some("prompt.submit" | "session.create") => panic!("unexpected rpc: {rpc}"),
            _ => {}
        }
    }
    f.result(&mut again, &fresh_models.unwrap(), catalog("fresh"))
        .await;
    assert_eq!(f.client.model_catalog[0].slug, "fresh");
    assert!(!f.client.models_outdated() && f.client.models_error().is_none());
    f.result(&mut again, &retry.unwrap(), snapshot()).await;
    let sent = until(&mut again, "prompt.submit").await;
    assert_eq!(sent["params"]["text"], "after reconnect");
    assert_eq!(sent["params"]["session_id"], "same");
}

#[tokio::test]
async fn chat_open_switch_chat_agent_machine_keeps_model_lists_and_sends_once() {
    let (mut f, mut home) = start().await;
    let catalog = |slug: &str| json!({"model": "m", "provider": slug, "providers": [{"slug": slug, "models": ["m"]}]});
    f.client.load_models_refresh(true);
    let home_models = until(&mut home, "model.options").await;
    f.result(&mut home, &home_models, catalog("home-p")).await;

    // Open two chats on home/default; queue on the first and switch to the second.
    f.client.open_session_in_place("same");
    let home_resume = until(&mut home, "session.resume").await;
    f.client.draft = "msg-home".into();
    assert!(f.client.queue_current_draft());
    f.client.open_session_in_place("other");
    let other_resume = until(&mut home, "session.resume").await;
    assert_eq!(f.client.model_catalog[0].slug, "home-p");

    // Switch to agent lab with an overdue model list and queue while opening.
    assert!(f.client.open_agent_session_in_place("lab", "same"));
    f.client.draft = "msg-lab".into();
    assert!(f.client.queue_current_draft());
    let mut lab = f.dial(2).await;
    let lab_slot = f.client.agent_slot();
    let mut lab_resume = None;
    let mut lab_models = None;
    while lab_resume.is_none() || lab_models.is_none() {
        let rpc = read_any(&mut lab).await;
        match rpc["method"].as_str() {
            Some("session.resume") => lab_resume = Some(rpc),
            Some("model.options") => lab_models = Some(rpc),
            Some("prompt.submit" | "session.create") => panic!("unexpected rpc: {rpc}"),
            _ => {}
        }
    }
    let lab_models = lab_models.unwrap();
    f.client.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Result {
            id: lab_models["id"].as_u64().unwrap(),
            result: Err(crate::transport::RPC_TIMED_OUT.into()),
        }),
    });
    assert!(f.client.models_error().is_some());

    // Switch to another machine with its own model list and queue while opening.
    let remote = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", remote.local_addr().unwrap());
    let key = crate::remote_owner::encode("mix-away", "default");
    assert!(
        f.client
            .open_remote_session(&key, Connection { url, ..account() }, "same")
    );
    f.client.draft = "msg-away".into();
    assert!(f.client.queue_current_draft());
    f.server = remote;
    let mut away = f.dial(3).await;
    let mut away_resume = None;
    let mut away_models = None;
    while away_resume.is_none() || away_models.is_none() {
        let rpc = read_any(&mut away).await;
        match rpc["method"].as_str() {
            Some("session.resume") => away_resume = Some(rpc),
            Some("model.options") => away_models = Some(rpc),
            Some("prompt.submit" | "session.create") => panic!("unexpected rpc: {rpc}"),
            _ => {}
        }
    }
    f.result(&mut away, &away_models.unwrap(), catalog("away-p"))
        .await;
    assert_eq!(f.client.model_catalog[0].slug, "away-p");

    // Lab's late model answer lands on lab without touching away's catalog.
    f.result(&mut lab, &lab_models, catalog("lab-p")).await;
    assert_eq!(f.client.model_catalog[0].slug, "away-p");

    // Complete resumes: away sends immediately; lab and home stay paused until resumed.
    f.result(&mut away, &away_resume.unwrap(), snapshot()).await;
    let away_sent = until(&mut away, "prompt.submit").await;
    assert_eq!(away_sent["params"]["text"], "msg-away");

    f.result(&mut lab, &lab_resume.unwrap(), snapshot()).await;
    f.result(&mut home, &home_resume, snapshot()).await;
    f.result(
        &mut home,
        &other_resume,
        json!({"session_id": "other", "stored_session_id": "other", "subscription_id": "sub-o"}),
    )
    .await;

    let home_idx = f
        .client
        .tabs
        .iter()
        .position(|t| t.profile == "default" && t.chat.stored == "same")
        .unwrap();
    let lab_idx = f
        .client
        .tabs
        .iter()
        .position(|t| t.profile == "lab" && t.chat.stored == "same")
        .unwrap();
    assert!(f.client.tabs[home_idx].queue.parked && f.client.tabs[lab_idx].queue.parked);

    f.client.select(lab_idx);
    assert_eq!(f.client.model_catalog[0].slug, "lab-p");
    f.client.resume_queue();
    let lab_sent = until(&mut lab, "prompt.submit").await;
    assert_eq!(lab_sent["params"]["text"], "msg-lab");

    f.client.select(home_idx);
    assert_eq!(f.client.model_catalog[0].slug, "home-p");
    f.client.resume_queue();
    let home_sent = until(&mut home, "prompt.submit").await;
    assert_eq!(home_sent["params"]["text"], "msg-home");

    for (idx, sock) in [
        (home_idx, &mut home),
        (lab_idx, &mut lab),
        (f.client.tabs.len() - 1, &mut away),
    ] {
        f.client.select(idx);
        let _barrier = f
            .client
            .rpc_result("session.info", json!({"session_id": "same"}));
        until(sock, "session.info").await;
    }
}

#[tokio::test]
async fn chat_open_refusal_and_timeout_return_text_with_plain_words() {
    // 1. Draft-only paged resume timeout uses the plain read wording.
    {
        let (mut f, mut s) = start().await;
        f.client.open_session_in_place("same");
        let rpc = until(&mut s, "session.resume").await;
        f.client.draft = "still typing".into();
        f.client.event(Event::Result {
            id: rpc["id"].as_u64().unwrap(),
            result: Err(crate::transport::RPC_TIMED_OUT.into()),
        });
        assert_eq!(f.client.draft, "still typing");
        assert_eq!(
            f.client.error,
            "Could not open the chat: Hermes is taking too long to answer. Try again in a moment."
        );
    }
    // 2. Queued opening input returns to draft with plain wording on refusal or full timeout.
    for (full, err, want) in [
        (
            false,
            "4003: forbidden",
            "Hermes could not confirm this chat. Your message was not sent.",
        ),
        (
            false,
            "session not found",
            "Hermes could not find this chat. Your message was not sent.",
        ),
        (
            false,
            "Chat archived",
            "This chat was archived. Your message was not sent.",
        ),
        (
            true,
            crate::transport::RPC_TIMED_OUT,
            "Hermes could not confirm this chat. Your message was not sent.",
        ),
    ] {
        let (mut f, mut s) = start().await;
        f.client.reader.modern = !full;
        f.client.open_session_in_place("same");
        let rpc = until(&mut s, "session.resume").await;
        f.client.draft = "keep my words".into();
        assert!(f.client.queue_current_draft());
        if err == crate::transport::RPC_TIMED_OUT {
            f.client.event(Event::Result {
                id: rpc["id"].as_u64().unwrap(),
                result: Err(err.into()),
            });
        } else {
            post(
                &mut s,
                json!({"jsonrpc": "2.0", "id": rpc["id"], "error": {"code": -32001, "message": err}}),
            )
            .await;
            f.one();
        }
        assert_eq!(f.client.draft, "keep my words", "{err}");
        assert!(f.client.queue.entries.is_empty(), "{err}");
        assert_eq!(f.client.error, want, "{err}");
        assert!(!f.client.error.contains("outcome unknown"), "{err}");
    }
    // 3. Queued opening input refused at prompt.submit returns to draft with plain error line.
    {
        let (mut f, mut s) = start().await;
        f.client.open_session_in_place("same");
        let rpc = until(&mut s, "session.resume").await;
        f.client.draft = "refused submit".into();
        assert!(f.client.queue_current_draft());
        f.result(&mut s, &rpc, snapshot()).await;
        let submit = until(&mut s, "prompt.submit").await;
        post(
            &mut s,
            json!({"jsonrpc": "2.0", "id": submit["id"], "error": {"code": -32003, "message": "4003: denied", "data": {"admitted": false}}}),
        )
        .await;
        f.one();
        assert_eq!(f.client.draft, "refused submit");
        assert_eq!(f.client.error, "Could not queue message: 4003: denied");
    }
}
