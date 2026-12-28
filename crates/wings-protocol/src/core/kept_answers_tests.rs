use crate::api::{Command, Connection, Event};
use crate::core::{Client, Phase};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

struct Rig {
    c: Client,
    rx: UnboundedReceiver<Command>,
}

impl Rig {
    fn new() -> Self {
        let (tx, rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.connection = Some(Connection {
            profile: "default".into(),
            ..Default::default()
        });
        Self { c, rx }
    }

    /// The calls that went out, as `(id, method, key)`.
    fn calls(&mut self) -> Vec<(u64, String, String)> {
        let sent = std::iter::from_fn(|| self.rx.try_recv().ok());
        sent.filter_map(|c| match c {
            Command::Rpc { id, method, params } => {
                let key = params["key"].as_str().unwrap_or_default().to_owned();
                Some((id, method, key))
            }
            _ => None,
        })
        .collect()
    }

    fn answer(&mut self, id: u64, v: Value) {
        self.c.event(Event::Result { id, result: Ok(v) });
    }

    fn open(&mut self, sid: &str, running: bool) -> Vec<(u64, String, String)> {
        self.c.open_session_in_place(sid);
        let sent = self.calls();
        let (id, ..) = sent.iter().find(|c| c.1 == "session.resume").unwrap();
        self.answer(
            *id,
            json!({"session_id": sid, "stored_session_id": sid, "subscription_id": format!("sub-{sid}"),
                "messages": [], "message_count": 0, "running": running, "replay_epoch": "e",
                "last_sequence": 1, "revision": 1, "execution_generation": 1,
                "info": {"model": "big-model", "provider": "acme"}}),
        );
        self.calls()
    }

    fn answer_all(&mut self, calls: &[(u64, String, String)]) {
        for (id, method, key) in calls {
            if method == "model.options" {
                self.answer(
                    *id,
                    json!({"model": "big-model", "provider": "acme", "providers": []}),
                );
            } else if key == "busy" {
                self.answer(*id, json!({"key": "busy", "value": "steer"}));
            }
        }
        self.calls();
    }

    /// Opens `sid` and tells which of the two questions it asked.
    fn asks(&mut self, sid: &str, running: bool) -> (bool, bool) {
        let calls = self.open(sid, running);
        let asked = (
            calls.iter().any(|c| c.1 == "model.options"),
            calls.iter().any(|c| c.2 == "busy"),
        );
        self.answer_all(&calls);
        asked
    }
}

#[test]
fn going_back_to_a_chat_asks_neither_again() {
    let mut r = Rig::new();
    assert_eq!(r.asks("a", false), (true, true));
    let mode = r.c.busy_input_mode;
    assert_eq!(
        r.asks("b", false),
        (true, true),
        "another chat has its own answers"
    );
    assert_eq!(r.asks("a", false), (false, false));
    assert_eq!(r.c.busy_input_mode, mode);
    assert!(mode.is_some());
}

#[test]
fn what_can_change_an_answer_makes_it_be_read_again() {
    let mut r = Rig::new();
    r.asks("a", false);
    r.asks("b", false);
    // A running chat: Enter must do what is set now, wherever that was changed.
    assert_eq!(r.asks("a", true), (false, true));

    let changed = json!({"type": "model_catalog.changed", "payload": {}});
    type Change<'a> = &'a dyn Fn(&mut Client);
    let ways: [(&str, Change<'_>); 3] = [
        ("the gateway says so", &|c| {
            c.event(Event::Notification {
                method: "event".into(),
                params: changed.clone(),
            });
        }),
        ("a setting is written", &|c| c.approval(Some("off"))),
        ("the settings page was left", &|c| c.refresh_display_prefs()),
    ];
    for (why, change) in ways {
        r.asks("b", false);
        r.asks("c", false);
        r.asks("b", false);
        assert_eq!(r.asks("c", false), (false, false), "before: {why}");
        r.asks("b", false);
        change(&mut r.c);
        r.calls();
        assert_eq!(r.asks("c", false), (true, true), "{why}");
    }
}

#[test]
fn answer_that_was_under_way_when_things_changed_is_not_kept() {
    let mut r = Rig::new();
    let calls = r.open("a", false);
    r.c.refresh_display_prefs();
    r.answer_all(&calls);
    r.asks("b", false);
    assert_eq!(r.asks("a", false), (true, true));
}

#[test]
fn readings_of_a_kept_list_are_as_old_as_the_list() {
    let mut r = Rig::new();
    let calls = r.open("a", false);
    let list = json!({"model": "big-model", "provider": "acme", "providers": [{"slug": "acme",
        "models": ["big-model"], "usage": {"windows": [{"label": "5h", "used_percent": 10.0}]}}]});
    for (id, method, _) in &calls {
        if method == "model.options" {
            r.answer(*id, list.clone());
        }
    }
    let read = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(20));
    r.c.load_models_of_chat();
    let life = std::time::Duration::from_secs(15 * 60);
    assert!(r.c.usage_out_of_date(read + life));
}
