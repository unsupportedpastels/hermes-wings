//! A scripted loopback peer. Only wire replies and pushes advance the client.
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};
use wings_protocol::{
    api::{Command, Connection, Event, Rx, Tx},
    core::{Client, Phase, Tab},
    credentials::deny_os_keychain,
    transport,
};

const WAIT: Duration = Duration::from_secs(15);
struct Peer(WebSocketStream<TcpStream>);

impl Peer {
    async fn write(&mut self, frame: Value) {
        self.0.send(Message::text(frame.to_string())).await.unwrap();
    }

    // Leave unrelated reads outstanding. Every write, replay and resume must be
    // accounted for, including those between the last expected RPC and the ping.
    async fn rpc(&mut self, expected: &str) -> Value {
        loop {
            let msg = timeout(WAIT, self.0.next())
                .await
                .expect(expected)
                .unwrap()
                .unwrap();
            if msg.is_ping() || msg.is_pong() {
                continue;
            }
            let req: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            match req["method"].as_str() {
                Some(
                    "session.list"
                    | "config.get"
                    | "model.options"
                    | "inbox.list"
                    | "provider.auth.status"
                    | "approval.pending"
                    | "session.control.read"
                    | "session.active_list",
                ) => continue,
                _ => assert_eq!(req["method"], expected, "unexpected RPC: {req}"),
            }
            return req;
        }
    }
}

struct Viewer {
    c: Client,
    rx: Rx,
    tx: Tx,
    listener: TcpListener,
}

impl Viewer {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = transport::start(|| {});
        let mut c = Client::new(tx.clone());
        c.connect(Connection {
            url: format!("http://{}", listener.local_addr().unwrap()),
            profile: "work".into(),
            ..Default::default()
        });
        Self {
            c,
            rx,
            tx,
            listener,
        }
    }

    fn pump(&mut self, until: impl Fn(&Event) -> bool) {
        loop {
            let event = self.rx.recv_timeout(WAIT).unwrap();
            let done = until(&event);
            if let Event::Disconnected(reason) = &event {
                assert!(done, "unexpected disconnect: {reason}");
            }
            self.c.event(event);
            if done {
                return;
            }
        }
    }

    async fn accept(&mut self) -> Peer {
        let (stream, _) = timeout(WAIT, self.listener.accept())
            .await
            .unwrap()
            .unwrap();
        stream.set_nodelay(true).unwrap();
        let mut p = Peer(timeout(WAIT, accept_async(stream)).await.unwrap().unwrap());
        // Inline transcript snapshots, not a second HTTP fixture.
        let ready = json!({"type":"gateway.ready","payload":{"session_authority":true}});
        p.write(json!({"jsonrpc":"2.0","method":"event","params":ready}))
            .await;
        let hello = p.rpc("client.capabilities").await;
        p.write(json!({"jsonrpc":"2.0","id":hello["id"],"result":{}}))
            .await;
        self.pump(
            |e| matches!(e, Event::Notification { method, .. } if method == "native.capabilities"),
        );
        assert_eq!(self.c.phase, Phase::Online);
        p
    }

    async fn reply(&mut self, p: &mut Peer, req: &Value, result: Value) {
        p.write(json!({"jsonrpc":"2.0","id":req["id"],"result":result}))
            .await;
        self.pump(|e| matches!(e, Event::Result { id, result: Ok(_) } if req["id"] == *id));
    }

    async fn push(&mut self, p: &mut Peer, params: Value) {
        p.write(json!({"jsonrpc":"2.0","method":"event","params":params}))
            .await;
        self.pump(|e| matches!(e, Event::Notification { params: got, .. } if *got == params));
    }

    async fn fence(&mut self, p: &mut Peer) {
        self.tx.send(Command::ProbeLiveness).unwrap();
        p.rpc("gateway.ping").await;
    }

    async fn redial(&mut self, mut p: Peer) -> Peer {
        self.fence(&mut p).await;
        drop(p);
        self.pump(|e| matches!(e, Event::Disconnected(_)));
        assert_eq!(self.c.phase, Phase::Lost);
        let (id, _) = self.c.retry_timer().unwrap();
        assert!(self.c.retry_due(id));
        self.accept().await
    }

    async fn begin(&mut self, p: &mut Peer, sid: &str, text: &str) -> Value {
        self.c.open_session(sid);
        let req = p.rpc("session.resume").await;
        assert_eq!(req["params"]["session_id"], sid);
        let snapshot = json!({
            "session_id":sid, "stored_session_id":sid,
            "replay_epoch":format!("window-{sid}"),
            "subscription_id":"old", "execution_generation":0, "last_sequence":0,
            "messages":[], "running":false
        });
        self.reply(p, &req, snapshot).await;
        let id = self.submit(p, text, 1, "one").await;
        let start = json!({"turn_id":"first","admission_id":"one"});
        self.push(p, frame(sid, 1, "message.start", start)).await;
        id
    }

    async fn submit(
        &mut self,
        p: &mut Peer,
        text: &str,
        generation: u64,
        admission: &str,
    ) -> Value {
        self.c.draft = text.into();
        assert!(self.c.send_checked());
        let req = p.rpc("prompt.submit").await;
        let params = &req["params"];
        assert_eq!(params["profile"], "work");
        assert_eq!(params["session_id"], self.c.chat.id);
        assert_eq!(params["text"], text);
        assert!(
            params["submission_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        let receipt = json!({
            "ref":{"session_id":self.c.chat.id}, "status":"started",
            "execution_generation":generation, "admission_id":admission
        });
        self.reply(p, &req, receipt).await;
        params["submission_id"].clone()
    }
}

fn frame(sid: &str, seq: u64, kind: &str, payload: Value) -> Value {
    json!({
        "session_id":sid, "replay_epoch":format!("window-{sid}"), "seq":seq,
        "execution_generation":1, "type":kind, "payload":payload
    })
}

fn delta(seq: u64, prefix: &str, text: &str) -> Value {
    frame(
        "alpha",
        seq,
        "message.delta",
        json!({
            "turn_id":"first", "segment":0, "offset":prefix.encode_utf16().count(), "text":text
        }),
    )
}

fn rows(tab: &Tab) -> Vec<(&str, &str, bool)> {
    tab.rows()
        .iter()
        .map(|r| (r.role, r.text.as_str(), r.streaming))
        .collect()
}

#[tokio::test]
async fn replay_bridges_one_chat_while_a_gap_replaces_the_other() {
    deny_os_keychain();
    let mut v = Viewer::new().await;
    let mut p = v.accept().await;
    let first = v.begin(&mut p, "alpha", "inspect A").await;
    v.push(&mut p, delta(2, "", "1🐝")).await;
    // Reuse tool and question IDs across chats; only the owner may settle them.
    let tool = json!({"tool_id":"shared","name":"read_file"});
    let approval = json!({
        "kind":"approval", "prompt_id":"check", "execution_generation":1,
        "command":"inspect", "choices":["once","deny"]
    });
    v.begin(&mut p, "beta", "inspect B").await;
    v.push(&mut p, frame("beta", 2, "tool.start", tool.clone()))
        .await;
    v.push(
        &mut p,
        frame("beta", 3, "approval.request", approval.clone()),
    )
    .await;
    let old = v.c.decision().unwrap();
    assert_eq!(
        rows(&v.c.tabs[0]),
        [("user", "inspect A", false), ("assistant", "1🐝", true)]
    );
    assert_eq!(
        rows(&v.c.tabs[1]),
        [("user", "inspect B", false), ("tool", "read_file", true)]
    );

    let mut p = v.redial(p).await;
    // Resolve the gap first but hold its snapshot while the background chat resumes.
    let [a, b] = [
        p.rpc("session.events.since").await,
        p.rpc("session.events.since").await,
    ];
    let (a, b) = if a["params"]["session_id"] == "alpha" {
        (a, b)
    } else {
        (b, a)
    };
    for (req, sid, last) in [(&a, "alpha", 2), (&b, "beta", 3)] {
        assert_eq!(
            req["params"],
            json!({
                "session_id":sid, "profile":"work",
                "replay_epoch":format!("window-{sid}"), "last_seen":last
            })
        );
    }
    let gap = json!({
        "snapshot_required":true, "truncated":true, "latest_seq":10,
        "replay_epoch":"window-beta", "events":[]
    });
    v.reply(&mut p, &b, gap).await;
    let b = p.rpc("session.resume").await;
    assert_eq!(b["params"]["session_id"], "beta");
    let replay = json!({
        "snapshot_required":false, "replay_epoch":"window-alpha", "latest_seq":3,
        "events":[delta(3,"1🐝","2水")]
    });
    v.reply(&mut p, &a, replay).await;
    let a = p.rpc("session.resume").await;
    assert_eq!(a["params"]["session_id"], "alpha");
    // The reply covers frame 4. Frame 5 crossed it in flight. Then the
    // same segment offset is restamped with a newer sequence number.
    for event in [
        delta(4, "1🐝2水", "3é"),
        delta(5, "1🐝2水3é", "4🪁"),
        delta(6, "1🐝2水3é", "4🪁"),
    ] {
        v.push(&mut p, event).await;
    }
    let running = json!({
        "session_id":"alpha","subscription_id":"new-a", "execution_generation":1,
        "replay_epoch":"window-alpha", "last_sequence":4, "running":true,
        "pending":[{"status":"started","text":"inspect A","admission_id":"one"}],
        "messages":[{"role":"user","content":"inspect A"}]
    });
    v.reply(&mut p, &a, running).await;
    let prefix = "1🐝2水3é4🪁";
    assert_eq!(v.c.tabs[0].chat.seq, 6);
    assert_eq!(
        rows(&v.c.tabs[0]),
        [("user", "inspect A", false), ("assistant", prefix, true)]
    );
    let interim = json!({"turn_id":"first","segment":0,"text":prefix});
    v.push(&mut p, frame("alpha", 7, "message.interim", interim))
        .await;
    v.push(&mut p, frame("alpha", 8, "tool.start", tool)).await;
    v.push(&mut p, frame("alpha", 9, "approval.request", approval))
        .await;
    let settled = json!({
        "session_id":"beta","subscription_id":"new-b", "execution_generation":1,
        "replay_epoch":"window-beta", "last_sequence":10, "running":false,
        "messages":[
            {"role":"user","content":"inspect B"},
            {"role":"tool","tool_call_id":"shared","name":"read_file","content":"B result"},
            {"role":"assistant","content":"B done"}
        ]
    });
    v.reply(&mut p, &b, settled).await;
    assert_eq!(v.c.chat.id, "beta");
    assert_eq!(v.c.chat.seq, 10);
    assert!(!v.c.chat.busy && v.c.question().is_none());
    let alpha = &v.c.tabs[0];
    assert_eq!(
        rows(alpha),
        [
            ("user", "inspect A", false),
            ("assistant", prefix, false),
            ("tool", "read_file", true)
        ]
    );
    assert_eq!(alpha.chat.questions.len(), 1);
    let current = alpha.decision().unwrap();
    assert!(!v.c.answer_for(&old, "deny"));
    assert!(v.c.answer_for(&current, "once"));
    assert!(!v.c.answer_for(&current, "once"));
    let answer = p.rpc("approval.respond").await;
    assert_eq!(
        answer["params"],
        json!({
            "profile":"work", "session_id":"alpha", "prompt_id":"check",
            "execution_generation":1, "choice":"once"
        })
    );
    v.reply(
        &mut p,
        &answer,
        json!({"prompt_id":"check","status":"resolved"}),
    )
    .await;
    assert!(v.c.tabs[0].question().is_none());

    let result = |seq, text: &str| {
        let payload = json!({"tool_id":"shared","name":"read_file","result":text});
        frame("alpha", seq, "tool.complete", payload)
    };
    let mut stale = result(10, "stale");
    stale["subscription_id"] = json!("old");
    v.push(&mut p, stale).await;
    assert!(v.c.tabs[0].rows()[2].streaming);
    v.push(&mut p, result(10, "A result")).await;
    let call = &v.c.tabs[0].rows()[2];
    assert!(!call.streaming);
    assert_eq!(call.text, "read_file\n\nA result");
    assert_eq!(call.tool.as_ref().unwrap().tool_call_id, "shared");
    let finish = |seq, admission: &str, text: &str| {
        frame(
            "alpha",
            seq,
            "message.complete",
            json!({"admission_id":admission,"text":text}),
        )
    };
    v.push(&mut p, finish(11, "one", "A done")).await;
    v.c.select(0);
    assert_eq!(v.c.chat.id, "alpha");
    assert!(v.c.draft.is_empty() && v.c.failed_submissions().is_empty());
    assert!(!v.c.chat.busy);
    let next = v.submit(&mut p, "next A", 2, "two").await;
    assert_ne!(next, first);
    assert_eq!(v.c.chat.generation, 2);
    // Neither late result from the previous generation may mutate the first new turn.
    v.push(&mut p, result(12, "stale")).await;
    v.push(&mut p, finish(13, "one", "stale")).await;
    assert!(v.c.chat.busy);
    let mut done = finish(14, "two", "5🌱");
    done["execution_generation"] = json!(2);
    v.push(&mut p, done).await;
    v.fence(&mut p).await;
    assert!(!v.c.chat.busy);
    assert_eq!(
        rows(&v.c.tabs[0]),
        [
            ("user", "inspect A", false),
            ("assistant", prefix, false),
            ("tool", "read_file\n\nA result", false),
            ("assistant", "A done", false),
            ("user", "next A", false),
            ("assistant", "5🌱", false)
        ]
    );
    assert_eq!(
        rows(&v.c.tabs[1]),
        [
            ("user", "inspect B", false),
            ("tool", "read_file\n\nB result", false),
            ("assistant", "B done", false)
        ]
    );
}

async fn resume_tool(events: Vec<Value>) -> (Viewer, Peer) {
    let mut v = Viewer::new().await;
    let mut p = v.accept().await;
    v.begin(&mut p, "alpha", "read notes").await;
    v.push(
        &mut p,
        frame(
            "alpha",
            2,
            "tool.start",
            json!({"tool_id":"call","name":"read_file"}),
        ),
    )
    .await;
    let before = &v.c.rows()[1];
    assert!(before.streaming);
    let key = before.key;
    let started = before.tool.as_ref().unwrap().started_at.unwrap();
    let mut p = v.redial(p).await;
    let replay = p.rpc("session.events.since").await;
    assert_eq!(replay["params"]["last_seen"], 2);
    let last = 2 + events.len();
    let replayed = json!({
        "replay_epoch":"window-alpha", "snapshot_required":false,
        "latest_seq":last, "events":events
    });
    v.reply(&mut p, &replay, replayed).await;
    let resume = p.rpc("session.resume").await;
    assert!(!v.c.rows()[1].streaming, "resume not yet confirmed");
    let snapshot = json!({
        "session_id":"alpha", "stored_session_id":"alpha", "subscription_id":"new",
        "execution_generation":1, "replay_epoch":"window-alpha", "last_sequence":last,
        "running":true, "pending":[{"status":"started","text":"read notes","admission_id":"one"}],
        "messages":[{"role":"user","content":"read notes"}]
    });
    v.reply(&mut p, &resume, snapshot).await;
    assert!(v.c.chat.busy);
    assert_eq!(v.c.rows().len(), 2);
    let row = &v.c.rows()[1];
    assert_eq!(row.key, key);
    let tool = row.tool.as_ref().unwrap();
    assert_eq!(tool.tool_call_id, "call");
    assert_eq!(tool.started_at, (last == 2).then_some(started));
    (v, p)
}

#[tokio::test]
async fn pending_tool_remains_running_until_result() {
    deny_os_keychain();
    let (mut v, mut p) = resume_tool(vec![]).await;
    let r = &v.c.rows()[1];
    let key = r.key;
    let state = (
        r.streaming,
        r.tool.as_ref().unwrap().started_at.is_some(),
        r.tool.as_ref().unwrap().result_json.is_some(),
    );
    v.push(
        &mut p,
        frame(
            "alpha",
            3,
            "tool.complete",
            json!({"tool_id":"call","name":"read_file","result":"ok"}),
        ),
    )
    .await;
    assert_eq!(v.c.rows().len(), 2);
    v.fence(&mut p).await;
    let done = &v.c.rows()[1];
    assert_eq!(done.key, key);
    assert_eq!(done.text, "read_file\n\nok");
    assert!(!done.streaming);
    let tool = done.tool.as_ref().unwrap();
    assert!(tool.started_at.is_none() && tool.result_json.is_some());
    assert_eq!(
        state,
        (true, true, false),
        "resumed tool before completion: (running, has start, has result)"
    );
}

#[tokio::test]
async fn replayed_completions_stay_settled_on_a_running_turn() {
    deny_os_keychain();
    for failed in [false, true] {
        let payload =
            json!({"tool_id":"call", "name":"read_file", "result":"reply", "is_error":failed});
        let (mut v, mut p) = resume_tool(vec![frame("alpha", 3, "tool.complete", payload)]).await;
        v.fence(&mut p).await;
        let row = &v.c.rows()[1];
        assert!(!row.streaming);
        let tool = row.tool.as_ref().unwrap();
        assert!(tool.result_json.is_some());
        assert_eq!(tool.is_error, failed);
    }
}
