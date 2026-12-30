//! The model list while the gateway is slow, silent or failing: which list may be shown, and how
//! often it is asked for.
use super::*;
use crate::api::{Command, Connection, Event};
use crate::credentials::{NativeTokenSet, StoredRecord, clear_runtime_record, sync_runtime_record};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const TIMED_OUT: &str = "Gateway request timed out; outcome unknown";
const ONE: &str = "https://one.example.test";
const TWO: &str = "https://two.example.test";

struct Rig {
    c: Client,
    rx: UnboundedReceiver<Command>,
    forks: Vec<(u64, UnboundedReceiver<Command>)>,
}

fn list(slug: &str) -> Value {
    json!({"model": "m", "provider": slug, "providers": [{"slug": slug, "models": ["m", "n"]}]})
}

fn account(url: &str, token: &str, oauth: bool) -> Connection {
    Connection {
        url: url.into(),
        token: token.into(),
        profile: "default".into(),
        oauth,
    }
}

impl Rig {
    fn new() -> Self {
        crate::credentials::deny_os_keychain();
        let (tx, rx) = unbounded_channel();
        let mut rig = Self {
            c: Client::new(tx),
            rx,
            forks: Vec::new(),
        };
        rig.dial(ONE);
        rig
    }

    fn dial(&mut self, url: &str) {
        self.dial_as(account(url, "tok", false));
    }

    fn dial_as(&mut self, account: Connection) {
        if self.c.phase != Phase::Setup {
            self.c.disconnect();
        }
        self.c.connect(account);
        self.up();
    }

    fn up(&mut self) {
        self.c.event(Event::Connecting(String::new()));
        self.c.event(Event::Connected);
    }

    /// The reads of the list sent since the last call, on any line.
    fn reads(&mut self) -> Vec<(u64, u64, Value)> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Command::Fork { slot, commands } => self.forks.push((slot, commands)),
                Command::Rpc { id, method, params } if method == "model.options" => {
                    out.push((0, id, params));
                }
                _ => {}
            }
        }
        for (slot, rx) in &mut self.forks {
            while let Ok(cmd) = rx.try_recv() {
                if let Command::Rpc { id, method, params } = cmd
                    && method == "model.options"
                {
                    out.push((*slot, id, params));
                }
            }
        }
        out
    }

    /// Asks for the list and returns the id of the read that is out for it.
    fn ask(&mut self) -> u64 {
        self.c.load_models();
        self.reads().last().expect("a read").1
    }

    fn answer(&mut self, id: u64, result: Result<Value, &str>) {
        let result = result.map_err(str::to_owned);
        self.c.event(Event::Result { id, result });
    }

    fn slugs(&self) -> Vec<&str> {
        let rows = self.c.model_catalog.iter();
        rows.map(|p| p.slug.as_str()).collect()
    }
}

#[test]
fn a_late_answer_still_counts_and_nothing_is_asked_twice_meanwhile() {
    let mut r = Rig::new();
    let id = r.ask();
    r.answer(id, Err(TIMED_OUT));
    assert!(r.c.models_error().is_some());
    for _ in 0..5 {
        r.c.load_models();
    }
    assert!(r.reads().is_empty(), "the gateway still works on the first");
    r.answer(id, Ok(list("acme")));
    assert_eq!(r.slugs(), ["acme"]);
    assert!(r.c.models_error().is_none() && !r.c.models_loading());
}

#[test]
fn after_the_gateway_gave_no_answer_at_all_the_list_is_asked_for_again() {
    let mut r = Rig::new();
    let id = r.ask();
    r.answer(id, Err(TIMED_OUT));
    r.answer(id, Err(TIMED_OUT));
    assert!(!r.c.models_loading());
    let again = r.ask();
    assert_ne!(again, id);
}

#[test]
fn a_failed_read_is_no_error_of_the_chat() {
    let mut r = Rig::new();
    let id = r.ask();
    r.answer(id, Err(TIMED_OUT));
    r.answer(id, Err(TIMED_OUT));
    assert_eq!(r.c.error, "");
    let said = r.c.models_error().unwrap();
    assert!(!said.contains("outcome unknown"), "{said}");
}

#[test]
fn a_dropped_line_keeps_the_list() {
    let mut r = Rig::new();
    let id = r.ask();
    r.answer(id, Ok(list("acme")));
    r.c.event(Event::Disconnected(
        "Gateway network connection interrupted".into(),
    ));
    assert_eq!(r.slugs(), ["acme"]);
    r.c.reconnect();
    r.up();
    assert_eq!(r.slugs(), ["acme"]);
}

#[test]
fn going_to_another_machine_and_back_finds_the_list_of_each() {
    let mut r = Rig::new();
    let id = r.ask();
    r.answer(id, Ok(list("acme")));
    r.dial(TWO);
    assert!(r.slugs().is_empty(), "the other machine has its own list");
    let id = r.ask();
    r.answer(id, Ok(list("zeta")));
    r.dial(ONE);
    assert_eq!(r.slugs(), ["acme"]);
    r.dial(TWO);
    assert_eq!(r.slugs(), ["zeta"]);
}

#[test]
fn another_account_at_the_same_address_never_sees_the_list() {
    const URL: &str = "https://accounts.example.test";
    let sign_in = |user: &str| {
        let oauth = Some(NativeTokenSet {
            access_token: format!("access-{user}"),
            refresh_token: format!("refresh-{user}"),
            provider: "synthetic".into(),
            user_id: user.into(),
            ..Default::default()
        });
        let record = StoredRecord {
            oauth,
            ..Default::default()
        };
        sync_runtime_record(URL, &record);
        format!("access-{user}")
    };
    let mut r = Rig::new();
    let token = sign_in("ann");
    r.dial_as(account(URL, &token, true));
    let id = r.ask();
    r.answer(id, Ok(list("acme")));
    // Signed in as someone else before the old line is hung up.
    let token = sign_in("ben");
    r.dial_as(account(URL, &token, true));
    assert!(r.slugs().is_empty(), "{:?}", r.slugs());
    // The same on the same line, dialed again in place.
    let id = r.ask();
    r.answer(id, Ok(list("bens")));
    r.c.event(Event::Disconnected(
        "Gateway network connection interrupted".into(),
    ));
    let token = sign_in("ann");
    r.c.retarget(URL.into(), token, true);
    r.up();
    assert_eq!(r.slugs(), ["acme"]);
    clear_runtime_record(URL);
}

#[test]
fn equal_chats_of_two_agents_keep_their_own_list_and_error() {
    let mut r = Rig::new();
    let id = r.ask();
    r.answer(id, Ok(list("acme")));
    let agents = ["default", "beta"].map(str::to_owned).to_vec();
    r.c.set_agents_for_test(agents);
    assert!(r.c.open_agent_session("beta", "s1"));
    r.reads();
    let slot = r.forks[0].0;
    for event in [Event::Connecting(String::new()), Event::Connected] {
        let event = Box::new(event);
        r.c.event(Event::Agent { slot, event });
    }
    assert_eq!(r.c.profile(), "beta");
    assert!(r.slugs().is_empty(), "beta's list is not known yet");
    r.c.load_models();
    let reads = r.reads();
    let (at, id, params) = reads.last().unwrap();
    assert_eq!((*at, &params["profile"]), (slot, &json!("beta")));
    let failed = Event::Result {
        id: *id,
        result: Err(TIMED_OUT.into()),
    };
    r.c.event(Event::Agent {
        slot,
        event: Box::new(failed),
    });
    assert!(r.c.models_error().is_some());
    r.c.select(0);
    assert_eq!((r.c.profile(), r.slugs()), ("default", vec!["acme"]));
    assert!(r.c.models_error().is_none(), "it was beta's");
    // The late answer goes to beta, whoever is in front.
    let late = Event::Result {
        id: *id,
        result: Ok(list("betas")),
    };
    r.c.event(Event::Agent {
        slot,
        event: Box::new(late),
    });
    assert_eq!(r.slugs(), ["acme"]);
    r.c.select(1);
    assert_eq!(r.slugs(), ["betas"]);
}

/// Opens chat `s1` in front and returns the read of the list as that chat sees it.
fn open_s1(r: &mut Rig) -> u64 {
    while r.rx.try_recv().is_ok() {}
    r.c.open_session_in_place("s1");
    let mut resume = None;
    while let Ok(cmd) = r.rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "session.resume"
        {
            resume = Some(id);
        }
    }
    let chat = json!({"session_id": "s1", "stored_session_id": "s1", "subscription_id": "sub",
        "messages": [], "running": true, "last_sequence": 1, "revision": 1,
        "execution_generation": 1, "info": {"model": "own", "provider": "hidden"}});
    r.answer(resume.expect("the chat is opened"), Ok(chat));
    assert_eq!(r.c.chat.id, "s1");
    let reads = r.reads();
    let read = reads.iter().find(|(_, id, _)| {
        let pending = r.c.pending.get(id);
        pending.is_some_and(|p| matches!(p.action, Action::Models))
    });
    let (_, id, params) = read.expect("the list as the chat sees it");
    assert_eq!(params["session_id"], "s1");
    *id
}

#[test]
fn a_late_answer_for_an_equal_chat_on_another_machine_is_not_taken() {
    let mut r = Rig::new();
    let first = open_s1(&mut r);
    r.answer(first, Err(TIMED_OUT));
    r.dial(TWO);
    let second = open_s1(&mut r);
    assert_ne!(first, second);
    r.answer(second, Err(TIMED_OUT));
    r.answer(first, Ok(list("ones")));
    assert!(r.slugs().is_empty(), "{:?}", r.slugs());
    r.answer(second, Ok(list("twos")));
    assert_eq!(r.slugs(), ["twos"]);
    r.dial(ONE);
    assert!(r.slugs().is_empty(), "nothing was ever known here");
}

#[test]
fn unscoped_model_options_json_keeps_only_unscoped_answers_and_clears_on_change() {
    let mut r = Rig::new();
    let reads = r.reads();
    let (_, id, _) = reads
        .iter()
        .find(|(_, id, _)| {
            r.c.pending
                .get(id)
                .is_some_and(|p| matches!(p.action, Action::Models))
        })
        .expect("initial unscoped model.options");
    let id = *id;
    r.answer(id, Ok(list("nous")));
    let (rev, bytes) =
        r.c.unscoped_model_options_json()
            .expect("unscoped snapshot kept");
    let parsed: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["provider"], "nous");
    assert_eq!(parsed["providers"][0]["slug"], "nous");

    // A chat-scoped answer must not overwrite the unscoped snapshot.
    let scoped_id = open_s1(&mut r);
    r.answer(scoped_id, Ok(json!({"session_id": "s1", "provider": "other", "providers": [{"slug": "other", "models": ["x"]}]})));
    let (rev2, bytes2) =
        r.c.unscoped_model_options_json()
            .expect("unscoped snapshot kept");
    assert_eq!(rev2, rev);
    assert_eq!(bytes2.as_ref(), bytes.as_ref());

    // Switching gateway drops the raw snapshot for the old gateway.
    r.dial(TWO);
    assert!(r.c.unscoped_model_options_json().is_none());
}
