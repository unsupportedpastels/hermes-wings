//! Each rule for agents on this computer, checked where a gateway would meet it.
use super::super::device::Authority;
use super::super::tests::{Scratch, gone as is_gone};
use super::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const GATEWAY: &str = "https://gateway.example/api/ws";
const MACHINE: &str = "https://gateway.example";

/// Prints the number the system knows the last background program by. Git Bash has numbers of its
/// own, and a program gets its Windows number only once it really starts.
#[cfg(unix)]
const NOTE: &str = "echo $!";
#[cfg(windows)]
const NOTE: &str = "sleep 0.5; cat /proc/$!/winpid";

#[cfg(unix)]
fn bash() -> String {
    "/bin/bash".into()
}
#[cfg(windows)]
fn bash() -> String {
    let shell = super::super::tests::git_bash();
    shell.to_str().unwrap().to_owned()
}

struct Rig {
    broker: Broker,
    wire: Commands,
    dir: Arc<Scratch>,
    device: String,
    replies: Vec<(Value, Result<Value, String>)>,
    offers: Vec<Value>,
    next: u64,
}

impl Rig {
    fn new() -> Self {
        Self::at(Arc::new(Scratch::new()))
    }

    /// The app started on settings that may be there already.
    fn at(dir: Arc<Scratch>) -> Self {
        let mut rig = Self::locked_out(dir);
        let device = lock(&rig.broker.shared).prefs.device_id();
        rig.device = device.unwrap();
        rig
    }

    /// The same, without needing the settings to be free.
    fn locked_out(dir: Arc<Scratch>) -> Self {
        let authority = Authority::open(Some(dir.0.join("user-device.json")));
        let (tx, wire) = unbounded_channel();
        let shared = Arc::new(Mutex::new(authority));
        let mut broker = Broker::new(tx, shared, Signal::default());
        broker.host_is(Host::fixture(&dir.0, Some(&bash())));
        Self {
            broker,
            wire,
            dir,
            device: String::new(),
            replies: Vec::new(),
            offers: Vec::new(),
            next: 0,
        }
    }

    fn online() -> Self {
        let mut rig = Self::new();
        rig.connect(GATEWAY, "key-one");
        rig
    }

    fn connect(&mut self, url: &str, token: &str) {
        self.connect_with(
            url,
            token,
            json!({"device_bridge": true, "device_bridge_profiles": true}),
        );
    }

    fn connect_with(&mut self, url: &str, token: &str, caps: Value) {
        let c = Connection {
            url: url.into(),
            token: token.into(),
            ..Default::default()
        };
        assert!(self.broker.primary(Command::Connect(c)));
        self.event(Event::Connecting(String::new()));
        self.event(Event::Connected);
        let method = "native.capabilities".to_owned();
        self.event(Event::Notification {
            method,
            params: caps,
        });
    }

    fn event(&mut self, event: Event) {
        self.broker.consume(event);
        self.broker.offer(true);
        self.read();
    }

    fn read(&mut self) {
        while let Ok(cmd) = self.wire.try_recv() {
            match cmd {
                Command::Reply { id, result } => self.replies.push((id, result)),
                Command::Rpc { mut params, .. } => self.offers.push(params["device"].take()),
                _ => {}
            }
        }
    }

    fn send(&mut self, method: &str, mut params: Value) -> Value {
        self.next += 1;
        let id = json!(format!("srq-{}", self.next));
        for (key, value) in [
            ("device_id", self.device.as_str()),
            ("session_id", "chat"),
            ("profile", "work"),
        ] {
            if params.get(key).is_none() {
                params[key] = json!(value);
            }
        }
        let method = method.to_owned();
        let request = Event::Request {
            id: id.clone(),
            method,
            params,
        };
        self.event(request);
        id
    }

    fn reply(&mut self, id: &Value) -> Option<Result<Value, String>> {
        self.read();
        let at = self.replies.iter().position(|(own, _)| own == id)?;
        Some(self.replies.remove(at).1)
    }

    fn wait(&mut self, id: &Value) -> Result<Value, String> {
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            if let Some(reply) = self.reply(id) {
                return reply;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no answer");
    }

    fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send(method, params);
        self.wait(&id)
    }

    fn click(&mut self, allow: bool) {
        let key = self.broker.view().asks[0].key;
        self.broker.act(Action::Answer(key, allow));
        self.broker.offer(true);
    }

    fn switch(&mut self, profile: &str, allow: bool) {
        let action = Action::Allow(MACHINE.into(), profile.into(), allow);
        self.broker.act(action);
        self.broker.offer(true);
    }

    fn grant(&mut self) -> String {
        let answer = self.ask("device.authorize", json!({})).unwrap();
        answer["grant"].as_str().expect("a grant").to_owned()
    }

    fn exec(&mut self, exec: &str, grant: &str, command: &str) -> Value {
        let params = json!({"exec_id": exec, "grant": grant, "command": command});
        self.send("device.exec", params)
    }

    fn file(&self, name: &str) -> std::path::PathBuf {
        self.dir.0.join(name)
    }

    /// Runs a script that leaves a job behind, and one that is still busy. Their process ids.
    fn busy(&mut self, grant: &str) -> [String; 2] {
        #[cfg(unix)]
        let leader = super::super::tests::LEADER;
        // Git Bash cannot start a session.
        #[cfg(windows)]
        let leader = "";
        let left = format!("{leader} sleep 60 & {NOTE} > left");
        let done = self.exec("left", grant, &left);
        assert_eq!(self.wait(&done).unwrap()["exit_code"], 0);
        self.exec("busy", grant, &format!("sleep 60 & {NOTE} > busy; wait"));
        ["left", "busy"].map(|name| {
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                match std::fs::read_to_string(self.file(name)) {
                    Ok(pid) if pid.ends_with('\n') => break pid.trim().to_owned(),
                    _ => assert!(Instant::now() < end, "{name} never started"),
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    }
}

fn code(result: Result<Value, String>) -> i64 {
    let error = result.expect_err("refused");
    wings_protocol::api::split_reply_error(&error)
        .expect("a code")
        .0
}

#[test]
fn nothing_runs_until_the_user_allows_it_and_then_only_for_that_agent_and_chat() {
    let mut rig = Rig::online();
    let made_up = rig.exec("e0", "made-up", "touch ran");
    assert_eq!(code(rig.wait(&made_up)), 4403);

    let summary = json!({"summary": "Run a command"});
    let card = rig.send("device.authorize", summary);
    assert!(rig.reply(&card).is_none(), "waits for the user");
    let asks = rig.broker.view().asks;
    assert_eq!(
        (asks[0].profile.as_deref(), asks[0].session.as_str()),
        (Some("work"), "chat")
    );
    assert_eq!(
        (asks[0].machine.as_str(), asks[0].summary.as_str()),
        (MACHINE, "Run a command")
    );
    rig.click(true);
    let answer = rig.wait(&card).unwrap();
    assert_eq!(
        (&answer["scope"], &answer["expires_in_s"]),
        (&json!("session"), &json!(43_200))
    );
    let grant = answer["grant"].as_str().unwrap().to_owned();

    for (name, wrong) in [
        ("chat", json!({"session_id": "other"})),
        ("agent", json!({"profile": "play"})),
        ("unnamed", json!({"profile": null})),
        ("nothing", json!({"session_id": ""})),
    ] {
        let mut params = wrong;
        params["exec_id"] = json!(name);
        params["grant"] = json!(grant);
        params["command"] = json!("touch ran");
        assert_eq!(code(rig.ask("device.exec", params)), 4403, "{name}");
    }
    let elsewhere = json!({"device_id": "another-computer", "grant": grant, "exec_id": "x",
        "command": "touch ran"});
    assert_eq!(code(rig.ask("device.exec", elsewhere)), 4404);
    assert!(!rig.file("ran").exists());

    let id = rig.exec("e1", &grant, "echo hi; touch ran");
    let expected = json!({"output": "hi\n", "exit_code": 0, "truncated": false});
    assert_eq!(rig.wait(&id).unwrap(), expected);
    assert!(rig.file("ran").exists());

    // Handed back, it is worth nothing. Another chat cannot hand it back.
    let other = json!({"grant": grant, "session_id": "other"});
    assert_eq!(rig.ask("device.release", other).unwrap()["released"], false);
    let own = json!({"grant": grant});
    assert_eq!(rig.ask("device.release", own).unwrap()["released"], true);
    let id = rig.exec("e2", &grant, "true");
    assert_eq!(code(rig.wait(&id)), 4403);
}

#[test]
fn an_answer_is_saved_and_a_refusal_or_a_damaged_file_allows_nothing() {
    let mut rig = Rig::online();
    let card = rig.send("device.authorize", json!({}));
    let second = rig.send("device.authorize", json!({"session_id": "other"}));
    rig.click(false);
    for id in [card, second] {
        let answer = rig.wait(&id).unwrap();
        assert_eq!(answer, json!({"denied": true, "reason": "off"}));
    }
    assert!(rig.broker.view().asks.is_empty());
    assert_eq!(
        rig.ask("device.authorize", json!({})).unwrap()["denied"],
        true
    );

    rig.switch("work", true);
    let grant = rig.grant();
    let id = rig.exec("e1", &grant, "true");
    rig.wait(&id).unwrap();
    let dir = rig.dir.clone();
    drop(rig);
    let start = |dir: &Arc<Scratch>| {
        let mut rig = Rig::at(dir.clone());
        rig.connect(GATEWAY, "key-one");
        rig
    };
    let mut rig = start(&dir);
    assert!(!rig.grant().is_empty(), "still allowed after a restart");
    let id = rig.exec("e2", &grant, "true");
    assert_eq!(code(rig.wait(&id)), 4403, "a grant is not");
    drop(rig);

    // Without the list of started commands a repeat could not be told from a new one.
    let (settings, runs) = (
        dir.0.join("user-device.json"),
        dir.0.join("user-device.runs"),
    );
    let saved = std::fs::read(&settings).unwrap();
    for damage in ["runs", "settings"] {
        std::fs::write(&settings, &saved).unwrap();
        match damage {
            "runs" => std::fs::remove_file(&runs).unwrap(),
            _ => std::fs::write(&settings, "{\"agents\": {").unwrap(),
        }
        let mut rig = start(&dir);
        let id = rig.send("device.authorize", json!({}));
        assert!(rig.reply(&id).is_none(), "{damage}: asks again");
    }
}

#[test]
fn an_agent_without_a_name_is_judged_by_the_strictest_setting_there() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    let unnamed = || json!({"profile": null});
    let card = rig.send("device.authorize", unnamed());
    assert!(rig.reply(&card).is_none(), "work's yes is not its yes");
    rig.click(true);
    let grant = rig.wait(&card).unwrap()["grant"].clone();
    let run =
        |id: &str| json!({"profile": null, "exec_id": id, "grant": grant, "command": "echo 1"});
    assert_eq!(rig.ask("device.exec", run("e1")).unwrap()["output"], "1\n");
    let again = rig.send("device.authorize", unnamed());
    assert!(rig.reply(&again).is_none(), "asked every time");

    rig.switch("play", false);
    assert_eq!(rig.wait(&again).unwrap()["denied"], true);
    assert_eq!(
        rig.ask("device.authorize", unnamed()).unwrap()["reason"],
        "off"
    );
    assert_eq!(code(rig.ask("device.exec", run("e2"))), 4403);
}

#[test]
fn a_repeated_command_never_starts_twice_across_reconnect_and_restart() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    let grant = rig.grant();
    let script = "echo x >> count";
    let first = rig.exec("same", &grant, script);
    rig.wait(&first).unwrap();
    let again = rig.exec("same", &grant, script);
    assert_eq!(
        code(rig.wait(&again)),
        4500,
        "4403 would make the gateway try again"
    );

    rig.event(Event::Disconnected(String::new()));
    rig.connect(GATEWAY, "key-one");
    let grant = rig.grant();
    let again = rig.exec("same", &grant, script);
    assert_eq!(code(rig.wait(&again)), 4500);

    let dir = rig.dir.clone();
    drop(rig);
    let mut rig = Rig::at(dir);
    rig.connect(GATEWAY, "key-one");
    let grant = rig.grant();
    let again = rig.exec("same", &grant, script);
    assert_eq!(code(rig.wait(&again)), 4500);
    assert_eq!(std::fs::read_to_string(rig.file("count")).unwrap(), "x\n");
}

#[test]
fn off_sign_out_another_account_or_gateway_removal_and_quitting_end_everything() {
    type End = fn(&mut Rig);
    let ends: [(&str, End); 6] = [
        ("switch", |rig| rig.switch("work", false)),
        ("sign-out", |rig| {
            lock(&rig.broker.shared).sign_out(MACHINE);
        }),
        ("account", |rig| rig.connect(GATEWAY, "key-two")),
        ("gateway", |rig| {
            rig.connect("https://other.example", "key-one")
        }),
        ("removal", |rig| lock(&rig.broker.shared).forget(MACHINE)),
        ("disconnect", |rig| {
            rig.broker.primary(Command::Disconnect);
        }),
    ];
    for (name, end) in ends {
        let mut rig = Rig::online();
        rig.switch("work", true);
        let grant = rig.grant();
        let jobs = rig.busy(&grant);
        assert!(jobs.iter().all(|pid| !is_gone(pid)), "{name}");
        end(&mut rig);
        assert!(jobs.iter().all(|pid| is_gone(pid)), "{name}");
        rig.connect(GATEWAY, "key-one");
        let id = rig.exec("after", &grant, "touch ran");
        assert_eq!(code(rig.wait(&id)), 4403, "{name}");
        assert!(!rig.file("ran").exists(), "{name}");
    }
    let mut rig = Rig::online();
    rig.switch("work", true);
    let grant = rig.grant();
    let jobs = rig.busy(&grant);
    drop(rig);
    assert!(jobs.iter().all(|pid| is_gone(pid)), "quit");
}

#[test]
fn after_a_sign_out_the_open_socket_gets_nothing_more() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    rig.grant();
    lock(&rig.broker.shared).sign_out(MACHINE);
    assert_eq!(code(rig.ask("device.authorize", json!({}))), 4403);
    rig.broker.offer(true);
    rig.read();
    assert!(rig.offers.last().unwrap().is_null(), "taken back");
}

#[test]
fn a_dropped_connection_ends_what_nobody_waits_for_and_keeps_the_rest() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    let grant = rig.grant();
    let [left, busy] = rig.busy(&grant);
    rig.event(Event::Disconnected(String::new()));
    assert!(is_gone(&busy) && !is_gone(&left));
    rig.connect(GATEWAY, "key-one");
    let id = rig.exec("after", &grant, "echo back");
    assert_eq!(rig.wait(&id).unwrap()["output"], "back\n");
}

#[test]
fn only_the_chat_that_started_a_command_can_cancel_it() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    rig.switch("play", true);
    let grant = rig.grant();
    let [_, busy] = rig.busy(&grant);
    for other in [json!({"session_id": "other"}), json!({"profile": "play"})] {
        let mut params = other;
        params["exec_id"] = json!("busy");
        assert_eq!(
            rig.ask("device.cancel", params).unwrap()["cancelled"],
            false
        );
    }
    assert!(!is_gone(&busy));
    let own = json!({"exec_id": "busy"});
    assert_eq!(rig.ask("device.cancel", own).unwrap()["cancelled"], true);
    assert!(is_gone(&busy));

    // The gateway takes a request back: its command ends, or its card goes.
    let id = rig.exec("again", &grant, &format!("sleep 60 & {NOTE} > again; wait"));
    while !std::fs::read_to_string(rig.file("again")).is_ok_and(|t| t.ends_with('\n')) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let card = rig.send("device.authorize", json!({"profile": "new"}));
    for id in [id, card] {
        let params = json!({"type": "request.cancel", "payload": {"id": id}});
        let method = "event".to_owned();
        rig.event(Event::Notification { method, params });
    }
    let pid = std::fs::read_to_string(rig.file("again")).unwrap();
    assert!(is_gone(pid.trim()) && rig.broker.view().asks.is_empty());
}

#[test]
fn an_expired_grant_and_a_missing_bash_are_refused() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    let grant = rig.grant();
    lock(&rig.broker.shared).expire_grants();
    let id = rig.exec("late", &grant, "touch ran");
    assert_eq!(code(rig.wait(&id)), 4403);

    let grant = rig.grant();
    let bare = Host::fixture(&rig.dir.0, None);
    rig.broker.host_is(bare);
    let id = rig.exec("bare", &grant, "touch ran");
    assert_eq!(code(rig.wait(&id)), 4500);
    assert!(!rig.file("ran").exists());
}

#[test]
fn an_agent_that_is_not_on_runs_nothing_even_with_a_grant() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    let grant = rig.grant();
    // The saved answer changes without the usual end of the grants.
    let saved = lock(&rig.broker.shared).prefs.set(MACHINE, "work", false);
    assert!(saved.is_ok());
    let id = rig.exec("e1", &grant, "touch ran");
    assert_eq!(code(rig.wait(&id)), 4403);
    assert!(!rig.file("ran").exists());
}

#[test]
fn a_command_running_when_its_request_comes_again_is_answered_once_by_itself() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    let grant = rig.grant();
    let params = json!({"exec_id": "slow", "grant": grant, "command": "sleep 0.3; echo x >> count; echo ok"});
    let id = rig.send("device.exec", params.clone());
    rig.next -= 1;
    assert_eq!(rig.send("device.exec", params), id);
    assert!(rig.reply(&id).is_none(), "no early refusal");
    assert_eq!(rig.wait(&id).unwrap()["output"], "ok\n");
    assert!(rig.reply(&id).is_none());
    assert_eq!(std::fs::read_to_string(rig.file("count")).unwrap(), "x\n");
    let saved = ["user-device.json", "user-device.runs"].map(|name| rig.file(name));
    let saved = saved
        .map(|path| std::fs::read_to_string(path).unwrap())
        .concat();
    assert!(
        !saved.contains("sleep") && !saved.contains(&grant),
        "{saved}"
    );
}

#[test]
fn a_command_never_sees_the_connection_key() {
    let mut rig = Rig::new();
    rig.connect(GATEWAY, "/usr/bin:/synthetic-key");
    rig.switch("work", true);
    let grant = rig.grant();
    let id = rig.exec("env", &grant, "env");
    let output = rig.wait(&id).unwrap()["output"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(output.contains("HOME=") && !output.contains("synthetic-key"));
    let names = output.lines().filter_map(|line| line.split_once('='));
    let private: Vec<_> = names
        .map(|(name, _)| name.trim_start_matches('_'))
        .filter(|name| name.starts_with("HERMES_") || name.contains("TOKEN"))
        .collect();
    assert_eq!(private, Vec::<&str>::new());
}

#[test]
fn only_an_encrypted_gateway_elsewhere_that_names_its_agents_is_offered_this_computer() {
    let full = json!({"device_bridge": true, "device_bridge_profiles": true,
        "device_bridge_connections": true});
    for (url, caps) in [
        ("http://gateway.example", full.clone()),
        ("https://localhost:8642", full.clone()),
        ("https://127.0.0.1:9", full.clone()),
        ("https://[::1]", full.clone()),
        (GATEWAY, json!({"device_bridge": true})),
        (GATEWAY, json!({})),
    ] {
        let mut rig = Rig::new();
        rig.connect_with(url, "key-one", caps);
        assert!(
            rig.offers.is_empty() && rig.broker.view().machine.is_none(),
            "{url}"
        );
        assert_eq!(code(rig.ask("device.authorize", json!({}))), 4403, "{url}");
    }
    let mut rig = Rig::new();
    rig.connect_with(GATEWAY, "key-one", full);
    let offer = rig.offers.pop().unwrap();
    assert_eq!(offer["device_id"], json!(rig.device));
    assert_eq!(
        (&offer["mode"], &offer["off_profiles"]),
        (&json!("always"), &json!([]))
    );
    assert!(
        offer["connection_id"]
            .as_str()
            .unwrap()
            .starts_with("wings-")
    );
    rig.switch("work", false);
    rig.read();
    assert_eq!(rig.offers.pop().unwrap()["off_profiles"], json!(["work"]));
    rig.event(Event::Connecting(String::new()));
    assert!(rig.offers.is_empty(), "said once");
    assert_eq!(
        machine("WSS://Gateway.Example:443/api/ws/").as_deref(),
        Some(MACHINE)
    );
}

fn stop(rig: &mut Rig, id: u64) {
    let params = json!({"session_id": "chat"});
    let method = "session.interrupt".to_owned();
    assert!(rig.broker.primary(Command::Rpc { id, method, params }));
    rig.broker.offer(true);
}

#[test]
fn stop_takes_the_chats_question_back_and_a_late_allow_gives_nothing() {
    let mut rig = Rig::online();
    let card = rig.send("device.authorize", json!({}));
    let other = rig.send("device.authorize", json!({"session_id": "other"}));
    let key = rig.broker.view().asks[0].key;
    stop(&mut rig, 5);
    let left = rig.broker.view().asks;
    assert_eq!((left.len(), left[0].session.as_str()), (1, "other"));
    rig.broker.act(Action::Answer(key, true));
    assert!(rig.wait(&card).is_err(), "no grant");
    assert!(rig.broker.view().answers.is_empty(), "nothing saved");
    assert!(rig.reply(&other).is_none());

    // Until the gateway confirms, what the chat asks still belongs to the stopped turn.
    let late = rig.send("device.authorize", json!({}));
    assert!(rig.reply(&late).expect("answered at once").is_err());
    let result = Ok(json!({}));
    rig.event(Event::Result { id: 5, result });
    let next = rig.send("device.authorize", json!({}));
    assert!(rig.reply(&next).is_none(), "a new turn may ask");
    assert_eq!(rig.broker.view().asks.len(), 2);
}

#[test]
fn a_deleted_agents_answer_goes_and_a_renamed_ones_moves() {
    let mut rig = Rig::online();
    let gone = |rig: &Rig, name: &str, renamed: Option<&str>| {
        lock(&rig.broker.shared).agent_gone(Some(MACHINE), name, renamed);
    };
    let modes = |rig: &Rig| -> Vec<(String, bool)> {
        let answers = rig.broker.view().answers.into_iter();
        let on = |mode| mode == super::super::UserDeviceMode::On;
        answers.map(|((_, name), mode)| (name, on(mode))).collect()
    };
    rig.switch("work", true);
    let grant = rig.grant();
    let jobs = rig.busy(&grant);
    gone(&rig, "work", None);
    assert!(jobs.iter().all(|pid| is_gone(pid)), "its commands end");
    let again = rig.send("device.authorize", json!({}));
    assert!(
        rig.reply(&again).is_none(),
        "the next agent of that name is asked about"
    );

    rig.switch("work", true);
    rig.switch("play", false);
    gone(&rig, "work", Some("office"));
    gone(&rig, "play", Some("fun"));
    assert_eq!(
        modes(&rig),
        [("fun".into(), false), ("office".into(), true)]
    );
    // An answer under the new name was somebody else's.
    gone(&rig, "office", Some("fun"));
    assert_eq!(modes(&rig), []);

    // Deleted or renamed elsewhere. A "no" stays.
    rig.switch("work", true);
    rig.switch("play", false);
    rig.switch("kept", true);
    lock(&rig.broker.shared).agents_listed(MACHINE, &["default".into(), "kept".into()]);
    assert_eq!(modes(&rig), [("kept".into(), true), ("play".into(), false)]);
    lock(&rig.broker.shared).agent_gone(None, "kept", None);
    assert_eq!(modes(&rig), [("play".into(), false)], "unknown whose");
}

#[test]
fn the_key_of_an_earlier_gateway_stays_out_of_every_command() {
    let mut rig = Rig::new();
    // Cargo's variable stands for one that holds a key under a name nothing gives away.
    let key = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    rig.connect("https://first.example", &key);
    rig.connect(GATEWAY, "key-two");
    rig.switch("work", true);
    let grant = rig.grant();
    let id = rig.exec("env", &grant, "echo \"[$CARGO_MANIFEST_DIR]\"");
    assert_eq!(rig.wait(&id).unwrap()["output"], "[]\n");
}

#[test]
fn a_second_app_on_the_same_settings_is_offered_nothing_until_the_first_ends() {
    let mut first = Rig::online();
    first.switch("work", true);
    let grant = first.grant();
    let mut second = Rig::locked_out(first.dir.clone());
    second.device.clone_from(&first.device);
    second.connect(GATEWAY, "key-one");
    assert!(second.offers.is_empty() && second.broker.view().machine.is_none());
    second.switch("work", true);
    assert_eq!(second.broker.view().save_failures, 1);
    assert_eq!(code(second.ask("device.authorize", json!({}))), 4403);
    let id = first.exec("e1", &grant, "echo first");
    assert_eq!(first.wait(&id).unwrap()["output"], "first\n");
    drop(first);
    second.connect(GATEWAY, "key-one");
    assert!(
        !second.grant().is_empty(),
        "it has the first one's answer now"
    );
}

#[test]
fn quitting_frees_the_settings_even_while_a_process_is_being_started() {
    let rig = Rig::online();
    let (dir, copy) = (rig.dir.clone(), lock(&rig.broker.shared).copy_of_lock());
    assert!(copy.is_some());
    drop(rig);
    let mut next = Rig::at(dir);
    next.connect(GATEWAY, "key-one");
    assert_eq!(next.offers.len(), 1);
}

#[test]
fn a_time_limit_can_be_a_decimal() {
    let mut rig = Rig::online();
    rig.switch("work", true);
    let grant = rig.grant();
    for (limit, note) in [(json!(1), "1s"), (json!(1.0), "1s"), (json!(1.5), "2s")] {
        let params = json!({"exec_id": limit.to_string(), "grant": grant, "command": "sleep 10",
            "timeout_s": limit});
        let start = Instant::now();
        let result = rig.ask("device.exec", params).unwrap();
        assert_eq!(result["exit_code"], 124, "{limit}");
        assert!(
            result["output"].as_str().unwrap().contains(note),
            "{result}"
        );
        assert!(start.elapsed() < Duration::from_secs(5), "{limit}");
    }
}

#[test]
fn an_agent_whose_name_shows_nothing_is_as_good_as_unnamed() {
    let mut rig = Rig::online();
    for name in [
        "\u{3164}",
        "\u{2800} \u{200b}",
        "\u{e0041}\u{fe0f}",
        "\u{ffa0}\u{180b}",
    ] {
        rig.switch(name, true);
        let card = rig.send("device.authorize", json!({"profile": name}));
        assert!(rig.reply(&card).is_none(), "asked every time");
        assert_eq!(rig.broker.view().asks[0].profile, None);
        rig.click(true);
        assert!(rig.wait(&card).unwrap()["grant"].is_string());
    }
    rig.switch("play", false);
    let answer = rig.ask("device.authorize", json!({"profile": "\u{3164}"}));
    assert_eq!(answer.unwrap()["reason"], "off");
}

#[test]
fn every_agent_that_becomes_allowed_is_reported_once() {
    let mut rig = Rig::online();
    rig.send("device.authorize", json!({}));
    rig.click(true);
    rig.switch("work", true);
    rig.switch("work", false);
    rig.switch("play", true);
    rig.switch("work", false);
    let names = |rig: &Rig| -> Vec<Option<String>> {
        let allowed = rig.broker.view().allowed.into_iter();
        allowed.map(|allowed| allowed.profile).collect()
    };
    assert_eq!(names(&rig), [Some("work".into()), Some("play".into())]);
    rig.switch("work", true);
    rig.send("device.authorize", json!({"profile": null}));
    rig.click(true);
    assert_eq!(names(&rig)[2..], [Some("work".into()), None]);
}
