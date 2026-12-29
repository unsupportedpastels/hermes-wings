use super::*;
use crate::transport::tests::handshake::asking;
use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Duration, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};
#[path = "chat_open_tests.rs"]
mod chat_open_tests;
const WAIT: Duration = Duration::from_secs(15);
type Socket = WebSocketStream<TcpStream>;
struct Fixture {
    server: TcpListener,
    rx: crate::api::Rx,
    client: Client,
}
/// The next call, without those that wait for the chat; they stay unanswered here.
async fn read(s: &mut Socket) -> Value {
    let mut rpc = read_any(s).await;
    while rpc["method"] == "inbox.list" || rpc["method"] == "provider.auth.status" {
        rpc = read_any(s).await;
    }
    rpc
}
async fn read_any(s: &mut Socket) -> Value {
    let frame = timeout(WAIT, s.next())
        .await
        .expect("missing RPC")
        .unwrap()
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}
async fn post(s: &mut Socket, v: Value) {
    s.send(Message::Text(v.to_string().into())).await.unwrap();
}
impl Fixture {
    fn one(&mut self) {
        self.client
            .event(self.rx.recv_timeout(WAIT).expect("missing client event"));
    }
    async fn result(&mut self, s: &mut Socket, r: &Value, v: Value) {
        post(s, json!({"jsonrpc":"2.0","id":r["id"],"result":v})).await;
        self.one();
    }
    async fn dial(&mut self, ticket: u64) -> Socket {
        self.one(); // Connecting
        let (mut quiet, mut buf) = (Vec::new(), Vec::new());
        let mut http = asking(&self.server, &mut quiet).await;
        while !buf.ends_with(b"\r\n\r\n") {
            buf.push(http.read_u8().await.unwrap());
            assert!(buf.len() < 8192);
        }
        let request = String::from_utf8(buf).unwrap().to_lowercase();
        assert!(
            request.starts_with("post /api/auth/ws-ticket ")
                && request.contains("authorization: bearer synthetic")
        );
        let body = json!({"ticket":format!("synthetic-{ticket}")}).to_string();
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
        let io = asking(&self.server, &mut quiet).await;
        let mut socket = accept_hdr_async(io, move |r: &Request, mut resp: Response| {
            assert_eq!(r.uri(), "/api/ws");
            let proto = "sec-websocket-protocol";
            assert!(
                r.headers()[proto]
                    == format!("hermes-gateway-v1, hermes-gateway-ticket.synthetic-{ticket}")
            );
            resp.headers_mut()
                .insert(proto, "hermes-gateway-v1".parse().unwrap());
            Ok(resp)
        })
        .await
        .unwrap();
        post(&mut socket,json!({"jsonrpc":"2.0","method":"event","params":{"type":"gateway.ready","payload":{"session_authority":true,"resumed_handshake":true}}})).await;
        self.one();
        let hello = read(&mut socket).await;
        assert_eq!(hello["method"], "client.hello");
        self.result(&mut socket, &hello, json!({"capabilities_result":{}}))
            .await;
        self.one(); // capabilities
        socket
    }
    async fn startup(&mut self, s: &mut Socket, p: &str, calls: usize) {
        for _ in 0..calls {
            let rpc = read_any(s).await;
            let params = &rpc["params"];
            if rpc["method"] != "profiles.list" {
                assert_eq!(params["profile"], p);
            }
            let result = match field(&rpc, "method") {
                "profiles.list" => json!({"profiles":[
                {"name":"default","last_session":null,"canonical_session":null,"worker_session":null},
                {"name":"lab","last_session":null,"canonical_session":null,"worker_session":null},
                {"name":"parked","display_name":"lab"}]}),
                "session.list" if params["scope"] == "stored" => {
                    json!({"sessions":[{"session_id":"same","title":p}],"next_cursor":p})
                }
                "session.list" => json!({"sessions":[]}),
                "config.get" => {
                    json!({"key":params["key"],"value":if p=="lab"{"smart"}else{"manual"}})
                }
                "model.options" => json!({"model":p,"provider":"fake"}),
                "inbox.list" => json!({"items":[],"unread_count":0}),
                "provider.auth.status" | "approval.pending" => json!({"providers":[]}),
                _ => panic!("unexpected startup method {}", rpc["method"]),
            };
            self.result(s, &rpc, result).await;
        }
    }
    async fn emit(&mut self, s: &mut Socket, seq: u64, k: &str, p: Value) {
        post(s,json!({"jsonrpc":"2.0","method":"event","params":{"type":k,"session_id":"same","seq":seq,"replay_epoch":"epoch","execution_generation":1,"payload":p}})).await;
        self.one();
    }
}
fn snapshot() -> Value {
    json!({"session_id":"same","stored_session_id":"same","subscription_id":"sub","replay_epoch":"epoch","execution_generation":1})
}
#[tokio::test]
async fn same_origin_colliding_streams_approval_and_reconnect() {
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
    assert_eq!(f.client.agent_profiles(), ["default", "lab"]);
    assert!(!f.client.new_agent_tab("parked"));
    assert!(!f.client.open_agent_session("unknown", "same"));
    f.client.draft = "draft-A".into();
    f.client.search = "search-A".into();
    assert!(f.client.new_agent_tab("lab"));
    let mut b = f.dial(2).await;
    f.client.draft = "draft-B".into();
    f.startup(&mut b, "lab", 7).await;
    f.client.select(0);
    assert_eq!(f.client.sessions[0].title, "default");
    assert_eq!(f.client.cursor, "default");
    assert_eq!(f.client.approval_mode, Some("Manual"));
    assert_eq!(f.client.draft, "draft-A");
    f.client.send();
    f.client.select(1);
    assert_eq!(f.client.sessions[0].title, "lab");
    assert_eq!(f.client.cursor, "lab");
    let mode = |i: usize| f.client.approval_mode_for(&f.client.tabs[i]);
    assert_eq!((mode(0), mode(1)), (Some("Manual"), Some("Smart")));
    assert!(f.client.search.is_empty() && f.client.draft == "draft-B");
    f.client.send();
    for (s, p, text) in [(&mut a, "default", "draft-A"), (&mut b, "lab", "draft-B")] {
        let create = read(s).await;
        assert_eq!(create["method"], "session.create");
        assert_eq!(create["params"]["profile"], p);
        f.result(s, &create, snapshot()).await;
        let submit = read(s).await;
        assert_eq!(submit["method"], "prompt.submit");
        assert_eq!(submit["params"]["profile"], p);
        assert_eq!(submit["params"]["text"], text);
        let cfg = read(s).await;
        assert_eq!(cfg["method"], "config.get");
        f.result(s, &cfg, json!({"value": "queue"})).await;
        f.emit(s, 1, "message.start", json!({"turn_id":"turn"}))
            .await;
        f.emit(s, 2, "message.delta", json!({"text":text})).await;
        f.emit(s,3,"approval.request",json!({"kind":"approval","prompt_id":"same-question","execution_generation":1,"command":p,"choices":["once"]})).await;
    }
    assert!(f.client.open_agent_session("default", "same"));
    assert_eq!(f.client.selected, 0);
    assert_eq!(f.client.rows().last().unwrap().text, "draft-A");
    let choice = f.client.decision().unwrap();
    f.client.select(1);
    f.client.answer_for(&choice, "once");
    let approval = read(&mut a).await;
    assert_eq!(approval["method"], "approval.respond");
    assert_eq!(approval["params"]["profile"], "default");
    f.result(
        &mut a,
        &approval,
        json!({"prompt_id":"same-question","status":"resolved"}),
    )
    .await;
    assert!(f.client.tabs[0].question().is_none());
    assert_eq!(f.client.question().unwrap().data["command"], "lab");
    f.emit(
        &mut b,
        4,
        "message.delta",
        json!({"profile":"default","text":"wrong"}),
    )
    .await;
    assert_eq!(f.client.rows().last().unwrap().text, "draft-B");
    f.client.draft = "another-B".into();
    f.client.select(0);
    drop(b);
    f.one(); // pending RPCs fail before close
    f.one(); // Disconnected
    assert_eq!(f.client.phase, Phase::Online);
    assert_eq!(f.client.phase_for(&f.client.tabs[1]), Phase::Lost);
    f.emit(&mut a, 4, "message.delta", json!({"text":"+live"}))
        .await;
    let timer = f.client.retry_timer().unwrap();
    assert!(f.client.retry_due(timer.0));
    let mut b = f.dial(3).await;
    let replay = read(&mut b).await;
    assert_eq!(replay["method"], "session.events.since");
    assert_eq!(replay["params"]["profile"], "lab");
    assert_eq!(replay["params"]["last_seen"], 3);
    f.result(
        &mut b,
        &replay,
        json!({"snapshot_required":false,"replay_epoch":"epoch","events":[]}),
    )
    .await;
    let resume = read(&mut b).await;
    assert_eq!(resume["method"], "session.resume");
    assert_eq!(resume["params"]["session_id"], "same");
    assert_eq!(resume["params"]["profile"], "lab");
    assert_eq!(resume["params"]["omit_messages"], true);
    let mut next = snapshot();
    next["running"] = json!(true);
    next["last_sequence"] = json!(3);
    f.result(&mut b, &resume, next).await;
    f.emit(&mut b, 4, "message.delta", json!({"text":"+recovered"}))
        .await;
    assert_eq!(f.client.rows().last().unwrap().text, "draft-A+live");
    f.client.select(1);
    f.startup(&mut b, "lab", 7).await;
    assert_eq!(f.client.draft, "another-B");
    assert_eq!(f.client.rows().last().unwrap().text, "draft-B+recovered");
    f.client.disconnect();
    assert!(f.client.agent_profiles().is_empty());
    assert!(f.client.draft.is_empty());
}
#[tokio::test]
async fn cold_resume_scoped_history_close_reopen_and_stale_binding() {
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
    assert!(f.client.open_agent_session("default", "same"));
    let ra = read(&mut a).await;
    assert!(f.client.open_agent_session("lab", "same"));
    let mut b = f.dial(2).await;
    let rb = read(&mut b).await;
    f.startup(&mut b, "lab", 5).await;
    for (s, r, p) in [(&mut b, rb, "lab"), (&mut a, ra, "default")] {
        assert_eq!(r["method"], "session.resume");
        assert_eq!(r["params"]["profile"], p);
        assert_eq!(r["params"]["omit_messages"], true);
        let mut snapshot = snapshot();
        snapshot["messages_omitted"] = json!(true);
        snapshot["message_count"] = json!(1);
        f.result(s, &r, snapshot).await;
        assert_eq!(read(s).await["method"], "config.get");
        assert_eq!(read(s).await["method"], "approval.pending");
    }
    let (ready, signal) = std::sync::mpsc::channel();
    f.client.poll_history(move || ready.send(()).unwrap());
    let mut served = std::collections::HashSet::new();
    for _ in 0..2 {
        let (mut http, _) = timeout(WAIT, f.server.accept()).await.unwrap().unwrap();
        let mut buf = Vec::new();
        while !buf.ends_with(b"\r\n\r\n") {
            buf.push(http.read_u8().await.unwrap());
            assert!(buf.len() < 8192);
        }
        let request = String::from_utf8(buf).unwrap();
        let p = request
            .strip_prefix("GET /api/sessions/same/messages?profile=")
            .unwrap()
            .split('&')
            .next()
            .unwrap();
        assert!(matches!(p, "default" | "lab") && served.insert(p.to_owned()));
        let body=json!({"profile":p,"session_id":"same","pagination":{"returned":1,"order":"latest","limit":120,"has_more":false},"messages":[{"id":1,"role":"user","content":p}]}).to_string();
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
    f.client.select(0);
    signal.recv_timeout(WAIT).unwrap();
    signal.recv_timeout(WAIT).unwrap();
    f.client.poll_history(|| {});
    for t in &f.client.tabs {
        assert_eq!(t.rows()[0].text, t.profile);
    }
    f.client.tabs[1].draft = "lab-unsent".into();
    let old = f.client.tabs[1].slot;
    f.client.close(1);
    let detach = read(&mut b).await;
    assert_eq!(detach["method"], "session.detach");
    assert_eq!(detach["params"]["profile"], "lab");
    assert_eq!(detach["params"]["subscription_id"], "sub");
    f.client.reopen();
    assert_eq!(f.client.profile(), "lab");
    assert_eq!(f.client.draft, "lab-unsent");
    let resume = read(&mut b).await;
    assert_eq!(resume["params"]["profile"], "lab");
    assert_eq!(resume["method"], "session.resume");
    f.client.disconnect();
    f.client.event(Event::Agent {
        slot: old,
        event: Box::new(Event::Connected),
    });
    assert_eq!(f.client.phase, Phase::Setup);
    assert!(f.client.sessions.is_empty());
}

fn account() -> Connection {
    Connection {
        url: "http://127.0.0.1:1".into(),
        token: "synthetic".into(),
        oauth: true,
        profile: "default".into(),
    }
}
#[test]
fn authenticated_discovery() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(account());
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let mut found = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "profiles.list"
        {
            assert_eq!(params, json!({"include_sessions":true}));
            found = true;
        }
    }
    assert!(found, "no socket-bound agent discovery");
    let id = *c
        .pending
        .iter()
        .find(|(_, p)| matches!(p.action, Action::Roster))
        .unwrap()
        .0;
    c.draft = "must stay unsent".into();
    c.event(Event::Result{id,result:Ok(json!({"profiles":[{"name":"other","last_session":null,"canonical_session":null,"worker_session":null},{"name":"default"}]}))});
    c.send();
    assert!(rx.try_recv().is_err());
    assert_eq!(c.draft, "must stay unsent");
    assert!(!c.new_agent_tab("default"));
}

#[test]
fn agent_status_and_new_chat_follow_their_own_slot() {
    check_agent_slots(account());
}

#[test]
fn reusable_session_token_discovers_and_opens_served_agents() {
    check_agent_slots(Connection {
        oauth: false,
        ..account()
    });
}

fn check_agent_slots(connection: Connection) {
    let (tx, mut root) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(connection);
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while let Ok(cmd) = root.try_recv() {
        assert!(!matches!(cmd, Command::Fork { .. }));
        if let Command::Rpc { id, method, .. } = cmd
            && method == "profiles.list"
        {
            c.event(Event::Result { id, result: Ok(json!({"profiles":[
                {"name":"default","canonical_session":null,"worker_session":null,"last_session":null},
                {"name":"scout","canonical_session":null,"worker_session":null,"last_session":null}
            ]})) });
        }
    }
    assert!(c.parked.is_empty());
    assert!(c.new_agent_tab("scout"));
    let Command::Fork {
        slot,
        commands: mut child,
    } = root.try_recv().unwrap()
    else {
        panic!()
    };
    let scout = |event| Event::Agent {
        slot,
        event: Box::new(event),
    };
    assert!(matches!(child.try_recv(),Ok(Command::Connect(a)) if a.profile=="scout"));
    c.event(scout(Event::Connecting(String::new())));
    c.event(scout(Event::Connected));
    while let Ok(cmd) = child.try_recv() {
        assert!(matches!(cmd,Command::Rpc{params,..} if params["profile"]=="scout"));
    }
    let mut all = Vec::new();
    for i in [1, 0] {
        c.select(i);
        let owner = c.profile().to_owned();
        c.chat = Chat::snapshot(
            &json!({"session_id":"qa-common","stored_session_id":"qa-common","subscription_id":"sub"}),
        );
        c.draft = format!("{owner}-unsent");
        c.pending
            .retain(|_, p| !matches!(p.action, Action::List { .. }));
        for live in [false, true] {
            c.receipt(
                500,
                Action::List { live },
                json!({"sessions":[
                    {"session_id":"qa-common","title":owner}, {"session_id":format!("qa-{owner}")},
                    {"session_id":"foreign","profile":"unrelated"}
                ]}),
            );
        }
        assert_eq!(c.sessions.len(), 2);
        all.extend(c.sessions.iter().map(|s| (owner.clone(), s.id.clone())));
    }
    all.sort();
    assert_eq!(
        all,
        [
            ("default".into(), "qa-common".into()),
            ("default".into(), "qa-default".into()),
            ("scout".into(), "qa-common".into()),
            ("scout".into(), "qa-scout".into())
        ]
    );
    let frame = |n, kind: &str, payload: Value| Event::Notification {
        method: "event".into(),
        params: json!({"type":kind,"session_id":"qa-common","subscription_id":"sub","seq":n,"payload":payload}),
    };
    for (i, used, max) in [(0, 8224, 131072), (1, 16416, 65536)] {
        for e in [
            frame(1, "message.start", json!({"turn_id":"same"})),
            frame(2, "message.delta", json!({"text":format!("partial-{i}")})),
            frame(
                3,
                "session.usage",
                json!({"last_prompt_tokens":used,"context_length":max}),
            ),
        ] {
            c.event(if i == 1 { scout(e) } else { e });
        }
    }
    for (i, used, max) in [(1, 16416, 65536), (0, 8224, 131072)] {
        c.select(i);
        assert_eq!(c.rows().last().unwrap().text, format!("partial-{i}"));
        let m = c.status_metrics();
        assert_eq!((m.context_used, m.context_max), (Some(used), Some(max)));
    }
    c.status_tick(true);
    let focus = c.status_focus;
    c.event(scout(Event::Disconnected(
        "Gateway stopped responding".into(),
    )));
    assert_eq!(
        c.status_focus, focus,
        "background drop reset the foreground timer"
    );
    assert_eq!(c.status_metrics().context_used, Some(8224));
    c.select(1);
    assert_eq!(c.status_metrics().context_used, None);
    assert_eq!(
        c.status_metrics_for(c.tabs[0].view_id).context_used,
        Some(8224)
    );
    c.select(0);
    c.chat.finish();
    assert!(c.park_primary());
    assert_eq!(c.profile(), "default");
    assert_eq!(c.tabs[1].draft, "scout-unsent");
    c.reopen();
    assert_eq!(c.profile(), "default");
    assert_eq!(c.draft, "default-unsent");
    c.disconnect();
    assert!(child.is_closed());
    assert!(c.parked.is_empty());
    assert!(c.retry_timer().is_none());
}

#[test]
fn agent_single_profile_and_projection_isolation() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(account());
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    let roster_id = *c
        .pending
        .iter()
        .find(|(_, p)| matches!(p.action, Action::Roster))
        .unwrap()
        .0;
    let list_id = *c
        .pending
        .iter()
        .find(|(_, p)| matches!(p.action, Action::List { live: false }))
        .unwrap()
        .0;
    let models_id = *c
        .pending
        .iter()
        .find(|(_, p)| matches!(p.action, Action::Models))
        .unwrap()
        .0;
    // Single default profile works without forking and rejects unknown names.
    c.event(Event::Result {
        id: roster_id,
        result: Ok(json!({"profiles": [
            {"name": "default", "last_session": null, "worker_session": null, "canonical_session": null}
        ]})),
    });
    assert!(c.new_agent_tab("default"));
    assert!(c.parked.is_empty());
    assert!(!c.new_agent_tab("missing"));
    c.event(Event::Result {
        id: list_id,
        result: Ok(json!({"sessions": []})),
    });
    c.event(Event::Result {
        id: models_id,
        result: Ok(json!({"providers": [{"slug": "nous", "name": "Nous", "models": ["nous/a"]}]})),
    });
    assert!(c.list_settled);
    assert_eq!(c.model_catalog.len(), 1);

    // Add second served profile and verify `list_settled` / `model_catalog` stay isolated.
    c.refresh_agents();
    let roster_id2 = *c
        .pending
        .iter()
        .find(|(_, p)| matches!(p.action, Action::Roster))
        .unwrap()
        .0;
    c.event(Event::Result {
        id: roster_id2,
        result: Ok(json!({"profiles": [
            {"name": "default", "last_session": null, "worker_session": null, "canonical_session": null},
            {"name": "lab", "last_session": null, "worker_session": null, "canonical_session": null}
        ]})),
    });
    assert!(c.new_agent_tab("lab"));
    let lab_slot = c.slot;
    assert!(!c.list_settled);
    assert!(c.model_catalog.is_empty());
    c.select(0);
    assert!(c.list_settled);
    assert_eq!(c.model_catalog.len(), 1);
    // Background `Connected` on `lab` must not overwrite `default`'s `list_settled`.
    // Keep the forked receiver alive so `lab` does not immediately disconnect on send.
    let mut lab_rx = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Fork { commands, .. } = cmd {
            lab_rx = Some(commands);
        }
    }
    let _lab_rx = lab_rx;
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Connected),
    });
    assert!(c.list_settled);
}

#[test]
fn agent_remove_stored_session_retires_parked_closed_entry() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(account());
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    let roster_id = *c
        .pending
        .iter()
        .find(|(_, p)| matches!(p.action, Action::Roster))
        .unwrap()
        .0;
    c.event(Event::Result {
        id: roster_id,
        result: Ok(json!({"profiles": [
            {"name": "default", "last_session": null, "worker_session": null, "canonical_session": null},
            {"name": "lab", "last_session": null, "worker_session": null, "canonical_session": null}
        ]})),
    });
    assert!(c.new_agent_tab("lab"));
    let lab_slot = c.slot;
    // Keep the forked receiver alive so `lab` does not immediately disconnect on send.
    let mut lab_rx = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Fork { commands, .. } = cmd {
            lab_rx = Some(commands);
        }
    }
    let _lab_rx = lab_rx;
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Connected),
    });
    c.chat.id = "old-lab".into();
    c.chat.stored = "old-lab".into();
    let lab_idx = c.selected;
    c.close(lab_idx);
    assert_eq!(c.closed.len(), 1);
    assert_eq!(c.profile(), "default");
    c.remove_stored_session("lab", "old-lab");
    assert!(c.closed.is_empty());
}

#[test]
fn mention_unicode_dismiss_starter_and_folder_descent() {
    // Empty, Unicode, and mid-char-boundary carets never panic.
    assert_eq!(mentions::active_at_token("", 0), None);
    let text = "héllo @cafÉ";
    assert_eq!(mentions::active_at_token(text, 2), None); // inside 'é'
    assert_eq!(
        mentions::active_at_token(text, text.len()),
        Some((7, text.len(), "cafÉ"))
    );

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(account());
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let roster_id = *c
        .pending
        .iter()
        .find(|(_, p)| matches!(p.action, Action::Roster))
        .unwrap()
        .0;
    c.event(Event::Result {
        id: roster_id,
        result: Ok(json!({"profiles": [
            {"name": "default", "last_session": null, "worker_session": null, "canonical_session": null},
            {"name": "cafe", "display_name": "Café Bot", "last_session": null, "worker_session": null, "canonical_session": null}
        ]})),
    });
    c.binding = 42;
    c.chat.id = "s1".into();
    c.draft = "@".into();
    while rx.try_recv().is_ok() {}
    c.complete_at(1);
    let rpc_id = match rx.try_recv().expect("complete.path") {
        Command::Rpc { id, method, params } => {
            assert_eq!(method, "complete.path");
            assert_eq!(params["word"], "@");
            assert_eq!(params["session_id"], "s1");
            id
        }
        _ => panic!("unexpected command"),
    };
    c.event(Event::Result {
        id: rpc_id,
        result: Ok(json!({"items": [
            {"text": "@skill:", "display": "@skill:", "meta": "plugin"}
        ]})),
    });
    let skill = c
        .mentions
        .rows
        .iter()
        .position(|i| i.insert == "@skill:")
        .expect("plugin starter");
    assert!(c.mentions.rows[skill].is_starter);

    // Dismissing preserves `binding` so the same query stays suppressed.
    c.dismiss_at();
    assert!(!c.mentions.active);
    c.complete_at(1);
    assert!(!c.mentions.active);
    assert!(rx.try_recv().is_err());

    // Tab-descending inside `@folder:` preserves the `folder:` scope.
    c.draft = "@folder:".into();
    c.complete_at(c.draft.len());
    let fid = match rx.try_recv().expect("complete.path") {
        Command::Rpc { id, .. } => id,
        _ => panic!("unexpected command"),
    };
    c.event(Event::Result {
        id: fid,
        result: Ok(json!({"items": [{"text": "@folder:src/", "display": "src/", "meta": "dir"}]})),
    });
    let _ = c.accept_at(None, true);
    assert_eq!(c.draft, "@folder:src/");

    // Unicode case-insensitive agent filter matches `Café Bot` on `@café`.
    c.draft = "@café".into();
    c.complete_at(c.draft.len());
    assert!(
        c.mentions
            .rows
            .iter()
            .any(|i| i.detail == "Agent · Café Bot")
    );

    // Closed channel does not leave `mentions.loading` stuck true.
    drop(rx);
    c.draft = "@x".into();
    c.complete_at(c.draft.len());
    assert!(!c.mentions.loading);
}
