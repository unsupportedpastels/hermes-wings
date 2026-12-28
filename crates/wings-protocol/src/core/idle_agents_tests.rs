use super::*;
use std::collections::BTreeMap;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const S: Duration = Duration::from_secs(1);

/// A gateway that counts sockets and requests, for the main connection and every other one.
struct Rig {
    c: Client,
    root: UnboundedReceiver<Command>,
    agents: BTreeMap<u64, UnboundedReceiver<Command>>,
    open: std::collections::BTreeSet<u64>,
    dials: usize,
    asked: Vec<(u64, String)>,
    process: &'static str,
    ready: Value,
    t0: Instant,
}

fn name(i: usize) -> String {
    format!("agent-{i}")
}

fn answer(method: &str, params: &Value) -> Value {
    match method {
        "session.list" => json!({"sessions": [{"id": "s1", "title": "One"}]}),
        "inbox.list" => json!({"items": [], "unread_count": 0}),
        "provider.auth.status" => json!({"providers": []}),
        "session.active_list" => json!({"sessions": []}),
        "config.get" => json!({"key": params["key"], "value": "manual"}),
        _ => json!({}),
    }
}

impl Rig {
    fn new(agents: usize) -> Self {
        Self::on(
            agents,
            json!({"change_events": true, "skin_profile": "default"}),
        )
    }

    fn on(agents: usize, ready: Value) -> Self {
        let (tx, root) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1:18650".into(),
            token: "synthetic".into(),
            ..Default::default()
        });
        let served = std::iter::once("default".to_owned()).chain((0..agents).map(name));
        c.set_agents_for_test(served.collect());
        let mut rig = Self {
            c,
            root,
            agents: BTreeMap::new(),
            open: Default::default(),
            dials: 0,
            asked: vec![],
            process: "p1",
            ready,
            t0: Instant::now(),
        };
        rig.settle();
        rig.asked.clear();
        rig
    }

    fn send(&mut self, slot: u64, event: Event) {
        self.c.event(match slot {
            0 => event,
            slot => Event::Agent {
                slot,
                event: Box::new(event),
            },
        });
    }

    fn push(&mut self, slot: u64, kind: &str, payload: Value) {
        let params = json!({"type": kind, "payload": payload});
        let method = "event".into();
        self.send(slot, Event::Notification { method, params });
    }

    /// Lets the gateway answer until nothing is left to do.
    fn settle(&mut self) {
        loop {
            let mut got: Vec<(u64, Command)> = vec![];
            while let Ok(cmd) = self.root.try_recv() {
                got.push((0, cmd));
            }
            for (slot, rx) in &mut self.agents {
                while let Ok(cmd) = rx.try_recv() {
                    got.push((*slot, cmd));
                }
            }
            if got.is_empty() {
                return;
            }
            for (slot, cmd) in got {
                self.serve(slot, cmd);
            }
        }
    }

    fn serve(&mut self, slot: u64, cmd: Command) {
        match cmd {
            Command::Fork { slot, commands } => drop(self.agents.insert(slot, commands)),
            Command::Connect(_) => {
                self.dials += 1;
                self.open.insert(slot);
                self.send(slot, Event::Connecting(String::new()));
                let mut ready = self.ready.clone();
                ready["replay_epoch"] = json!(self.process);
                self.push(slot, "gateway.ready", ready);
                self.send(slot, Event::Connected);
            }
            Command::Disconnect => {
                self.open.remove(&slot);
                self.send(slot, Event::Disconnected("Disconnected".into()));
            }
            Command::Rpc { id, method, params } => {
                let result = Ok(answer(&method, &params));
                self.asked.push((slot, method));
                self.send(slot, Event::Result { id, result });
            }
            _ => {}
        }
    }

    fn slot(&self, agent: usize) -> u64 {
        let of = |a: &agents::Parked| a.connection.as_ref().unwrap().profile == name(agent);
        *self.c.parked.iter().find(|(_, a)| of(a)).unwrap().0
    }

    /// Opens a chat of each agent, one after the other in the same tab, and returns to the first.
    fn visit_all(&mut self, agents: usize) {
        for i in 0..agents {
            assert!(self.c.open_agent_session_in_place(&name(i), "s1"));
            self.settle();
        }
        self.c.open_agent_session_in_place("default", "s1");
        self.settle();
    }

    fn pass(&mut self, after: Duration) -> usize {
        let closed = self.c.rest_idle_agents(self.t0 + after);
        self.settle();
        closed
    }

    fn drop_all(&mut self) {
        for slot in std::mem::take(&mut self.open) {
            self.send(
                slot,
                Event::Disconnected("Gateway connection reset by peer".into()),
            );
        }
        while let Some((id, _)) = self.c.retry_timer() {
            assert!(self.c.retry_due(id));
        }
        self.settle();
    }

    fn count(&self, method: &str) -> usize {
        self.asked.iter().filter(|(_, m)| m == method).count()
    }
}

#[test]
fn used_agents_keep_one_socket_after_half_a_minute_whatever_their_number() {
    for agents in [1, 10, 30] {
        let mut r = Rig::new(agents);
        r.visit_all(agents);
        assert_eq!(r.open.len(), agents + 1);
        r.asked.clear();
        r.pass(S);
        assert_eq!(r.pass(S * 20), 0, "not yet");
        assert_eq!(r.pass(S * 62), agents);
        assert_eq!((r.open.len(), r.asked.len()), (1, 0));
        // A drop concerns the main connection only.
        r.dials = 0;
        r.drop_all();
        assert_eq!((r.dials, r.open.len()), (1, 1));
        let used: Vec<_> = r.asked.iter().filter(|(slot, _)| *slot != 0).collect();
        assert!(used.is_empty(), "{used:?}");
    }
}

#[test]
fn an_agent_nobody_needs_is_not_dialed_again_after_a_drop() {
    let mut r = Rig::new(10);
    r.visit_all(10);
    r.dials = 0;
    r.drop_all();
    assert_eq!((r.dials, r.open.len()), (1, 1));
    // Its lists are still there, and a click dials it.
    assert!(r.c.open_agent_session_in_place(&name(3), "s1"));
    assert_eq!(r.c.sessions.len(), 1, "the old list shows at once");
    assert_eq!(r.c.phase, Phase::Connecting);
    r.settle();
    assert_eq!((r.dials, r.open.len()), (2, 2));
}

#[test]
fn coming_back_shows_the_list_at_once_and_only_checks_it() {
    let mut r = Rig::new(1);
    r.visit_all(1);
    r.pass(S);
    assert_eq!(r.pass(S * 62), 1);
    r.asked.clear();
    assert!(r.c.new_agent_tab(&name(0)));
    assert_eq!((r.c.phase, r.c.sessions.len()), (Phase::Connecting, 1));
    r.settle();
    assert_eq!(r.c.phase, Phase::Online);
    assert_eq!(r.count("session.list"), 0);
    assert!(r.c.take_list_check(), "compared with the server's");
}

#[test]
fn everything_in_use_keeps_the_connection() {
    let mut r = Rig::new(1);
    assert_eq!(r.c.agent_need(0), Some(Need::Main));
    assert!(r.c.new_agent_tab(&name(0)));
    r.settle();
    r.c.select(0);
    let slot = r.slot(0);
    assert_eq!(
        r.c.agent_need(slot),
        None,
        "an empty chat in the background"
    );
    let last = r.c.tabs.len() - 1;
    r.c.tabs[last].draft = "half a sentence".into();
    assert_eq!(r.c.agent_need(slot), Some(Need::Tab));
    r.c.tabs[last].draft.clear();
    r.c.tabs[last].chat.stored = "s1".into();
    assert_eq!(r.c.agent_need(slot), Some(Need::Tab));
    r.pass(S);
    assert_eq!(r.pass(S * 90), 0);
    r.c.close(last);
    assert_eq!(r.c.agent_need(slot), None);
    let need = |r: &mut Rig, set: &dyn Fn(&mut Client)| {
        set(&mut r.c);
        r.c.agent_need(slot)
    };
    let busy = |on: bool| {
        move |c: &mut Client| {
            c.parked.get_mut(&slot).unwrap().sessions = vec![Session {
                id: "s9".into(),
                title: String::new(),
                detail: String::new(),
                active_at: 0.0,
                busy: on,
            }]
        }
    };
    assert_eq!(need(&mut r, &busy(true)), Some(Need::Work));
    assert_eq!(need(&mut r, &busy(false)), None);
    let roster = |n: usize| {
        move |c: &mut Client| {
            let source = c.profile_rosters.entry(name(0)).or_default();
            let entry = subagents::LiveWorkEntry {
                subagents: n,
                ..Default::default()
            };
            source.entries.insert("s9".into(), entry);
        }
    };
    assert_eq!(need(&mut r, &roster(1)), Some(Need::Work));
    assert_eq!(need(&mut r, &roster(0)), None);
    let reply =
        r.c.plugin_request(Some(&name(0)), "files.upload", json!({}));
    assert_eq!(r.c.agent_need(slot), Some(Need::Request));
    r.settle();
    assert!(reply.unwrap().try_recv().is_ok());
    assert_eq!(r.c.agent_need(slot), None);
    assert!(r.c.start_bot(&name(0)));
    assert_eq!(r.c.agent_need(slot), Some(Need::Opening));
}

#[test]
fn work_in_a_chat_that_is_not_open_is_asked_about_once_a_minute() {
    let mut r = Rig::new(1);
    r.visit_all(1);
    let slot = r.slot(0);
    r.c.parked.get_mut(&slot).unwrap().sessions[0].busy = true;
    r.asked.clear();
    // The gateway says nothing runs any more, so the agent rests half a minute later.
    assert_eq!(r.pass(S), 0);
    assert_eq!(r.asked, [(slot, "session.active_list".to_owned())]);
    assert_eq!(r.pass(S * 20), 0);
    assert_eq!(r.pass(S * 32), 1);
    assert_eq!(r.asked.len(), 1);
}

#[test]
fn a_gateway_that_tells_each_connection_only_its_own_keeps_them_all() {
    for ready in [
        json!({"change_events": true}),
        json!({"skin_profile": "default"}),
    ] {
        let mut r = Rig::on(2, ready);
        r.visit_all(2);
        r.pass(S);
        assert_eq!(r.pass(S * 90), 0);
        r.dials = 0;
        r.drop_all();
        assert_eq!((r.dials, r.open.len()), (3, 3));
    }
}

#[test]
fn the_main_connection_brings_the_notices_of_a_resting_agent() {
    let mut r = Rig::new(2);
    r.visit_all(1);
    let expired = |at: f64| {
        json!({"profile": name(0), "provider": "p", "status": "stale", "reason": "expired",
               "checked_at": at})
    };
    let slot = r.slot(0);
    r.push(0, "provider.auth.changed", expired(1.0));
    assert!(
        r.c.take_provider_auth_notices().is_none(),
        "its own socket brings it"
    );
    r.push(slot, "provider.auth.changed", expired(1.0));
    let told = r.c.take_provider_auth_notices().unwrap();
    assert_eq!((told.stale.len(), told.expired.len()), (1, 1));
    assert_eq!(
        r.c.agent_need(slot),
        Some(Need::SignIn),
        "its button needs the connection"
    );
    r.c.dismiss_provider_auth(&name(0), "p");
    r.pass(S);
    assert_eq!(r.pass(S * 62), 1);
    let healthy = json!({"profile": name(0), "provider": "p", "status": "healthy",
                         "checked_at": 2.0});
    r.push(0, "provider.auth.changed", healthy);
    assert_eq!(r.c.take_provider_auth_notices().unwrap().restored.len(), 1);
    // Another agent's change still marks the lists the app reads for all agents.
    r.push(0, "sessions.changed", json!({"profiles": [name(0)]}));
    assert!(r.c.take_other_profiles_changed());
}

const SETTINGS: [&str; 3] = ["model.options", "provider.auth.status", "profiles.list"];

#[test]
fn a_short_drop_to_the_same_process_reads_the_settings_once_and_later() {
    let mut r = Rig::new(3);
    r.visit_all(3);
    r.asked.clear();
    r.drop_all();
    r.drop_all();
    let early = |r: &Rig| SETTINGS.map(|m| r.count(m));
    assert_eq!(early(&r), [0, 0, 0]);
    r.c.read_when_shown(Instant::now() + S * 4);
    r.settle();
    assert_eq!(early(&r), [0, 0, 0]);
    for _ in 0..3 {
        r.c.read_when_shown(Instant::now() + S * 6);
        r.settle();
    }
    assert_eq!(early(&r), [1, 1, 1], "once for both drops");
    // Another process may have other settings.
    r.process = "p2";
    r.asked.clear();
    r.drop_all();
    assert_eq!(early(&r), [1, 1, 1]);
}

#[test]
fn an_agent_in_a_background_tab_reads_nothing_until_it_is_shown() {
    let mut r = Rig::new(1);
    assert!(r.c.open_session_in_new_tab(&name(0), "s1"));
    r.settle();
    r.c.select(0);
    r.asked.clear();
    r.process = "p2";
    r.drop_all();
    let slot = r.slot(0);
    let own = |r: &Rig| r.asked.iter().filter(|(s, _)| *s == slot).count();
    assert_eq!(own(&r), 0);
    r.c.select(1);
    r.settle();
    assert!(own(&r) > 0);
    let read = own(&r);
    r.c.select(0);
    r.c.select(1);
    r.settle();
    assert_eq!(own(&r), read, "once");
}

#[test]
fn a_plugin_request_waits_for_the_connection_it_wakes() {
    let mut r = Rig::new(1);
    r.visit_all(1);
    r.pass(S);
    assert_eq!(r.pass(S * 62), 1);
    let reply = r.c.plugin_request(Some(&name(0)), "skills.list", json!({}));
    let reply = reply.expect("a connection is being made");
    assert!(reply.try_recv().is_err());
    r.settle();
    assert!(matches!(reply.try_recv(), Ok(Ok(_))));
}

#[test]
fn a_closed_tab_of_a_resting_agent_comes_back() {
    let mut r = Rig::new(1);
    assert!(r.c.open_agent_session(&name(0), "s1"));
    r.settle();
    let last = r.c.selected;
    r.c.close(last);
    r.c.select(0);
    r.settle();
    r.pass(S);
    assert_eq!(r.pass(S * 62), 1);
    r.c.reopen();
    r.settle();
    assert_eq!((r.c.profile(), r.c.phase), (&*name(0), Phase::Online));
    assert_eq!(r.c.chat.stored, "s1");
}

#[test]
fn an_agent_pointed_at_is_connected_once_a_minute_and_one_at_a_time() {
    let mut r = Rig::new(3);
    let t = Instant::now();
    r.dials = 0;
    assert!(!r.c.prepare_agent("default", t), "already here");
    assert!(!r.c.prepare_agent("unknown", t));
    assert!(r.c.prepare_agent(&name(0), t));
    assert!(!r.c.prepare_agent(&name(1), t), "one at a time");
    r.settle();
    assert_eq!(
        (r.dials, r.asked.len()),
        (1, 0),
        "a connection and no reads"
    );
    assert!(!r.c.prepare_agent(&name(0), t + S), "connected");
    // Nobody clicked: it rests again, and only a minute later pointing dials it once more.
    r.pass(S);
    assert_eq!(r.pass(S * 40), 1);
    assert!(!r.c.prepare_agent(&name(0), t + S * 59));
    assert!(r.c.prepare_agent(&name(0), t + S * 61));
    r.settle();
    // The click finds an open connection.
    assert!(r.c.new_agent_tab(&name(0)));
    assert_eq!((r.c.phase, r.dials), (Phase::Online, 2));
}

#[test]
fn nothing_is_prepared_on_a_gateway_that_is_slow_or_away() {
    let mut r = Rig::new(2);
    let now = Instant::now();
    r.c.idle.seat(0).dialed_at = Some(now);
    r.c.read_after_connect(now + S * 3);
    r.settle();
    assert!(!r.c.prepare_agent(&name(0), now + S * 4));
    assert!(r.c.prepare_agent(&name(0), now + S * 124));
    r.settle();
    r.send(
        0,
        Event::Disconnected("Gateway connection reset by peer".into()),
    );
    assert!(!r.c.prepare_agent(&name(1), now + S * 125));
}

#[test]
fn after_sleep_the_other_agents_are_redialed_one_after_the_other() {
    let mut r = Rig::new(12);
    for i in 0..12 {
        assert!(r.c.open_session_in_new_tab(&name(i), "s1"));
        r.settle();
    }
    r.c.select(0);
    r.dials = 0;
    for slot in std::mem::take(&mut r.open) {
        r.send(
            slot,
            Event::Disconnected("Gateway stopped responding".into()),
        );
    }
    let woken =
        r.c.handle_wake(wake::WakeSignal::PowerResume, Instant::now());
    assert_eq!(woken, wake::WakeAction::Reconnected);
    r.settle();
    assert_eq!(r.dials, 1, "the main connection at once");
    let mut waits = std::collections::BTreeSet::new();
    while let Some((id, wait)) = r.c.retry_timer() {
        assert!(wait <= Duration::from_millis(300) && waits.insert(wait));
        assert!(r.c.retry_due(id));
    }
    r.settle();
    assert_eq!((r.dials, r.open.len()), (13, 13));
}

#[test]
fn the_message_leaves_in_the_step_of_the_enter_key() {
    let mut r = Rig::new(0);
    r.c.draft = "hello".into();
    assert!(r.c.send_checked());
    let first = |r: &mut Rig| match r.root.try_recv() {
        Ok(Command::Rpc { id, method, .. }) => (id, method),
        _ => panic!("nothing left"),
    };
    let (id, method) = first(&mut r);
    assert_eq!(method, "session.create");
    let result = Ok(json!({"session_id": "s1", "stored_session_id": "s1", "messages": []}));
    r.send(0, Event::Result { id, result });
    // The new chat's own reads come after its message.
    assert_eq!(first(&mut r).1, "prompt.submit");
}

#[test]
fn going_through_the_agents_leaves_empty_chats_and_no_connections() {
    let mut r = Rig::new(10);
    for i in 0..10 {
        assert!(r.c.new_agent_tab(&name(i)));
        r.settle();
    }
    assert_eq!((r.c.tabs.len(), r.open.len()), (11, 11));
    r.pass(S);
    // The agent on screen keeps its own.
    assert_eq!((r.pass(S * 62), r.open.len()), (9, 2));
    r.dials = 0;
    r.c.select(4);
    assert_eq!(r.c.phase, Phase::Connecting, "showing one dials it");
    r.settle();
    assert_eq!((r.c.phase, r.dials, r.open.len()), (Phase::Online, 1, 3));
}

#[test]
fn an_empty_chat_in_another_window_keeps_its_connection() {
    let mut r = Rig::new(1);
    assert!(r.c.new_agent_tab(&name(0)));
    r.settle();
    r.c.select(0);
    for tick in 1..20 {
        // The other window's own check, then this one's.
        let now = r.t0 + S * 5 * tick;
        assert!(r.c.select_silent(1));
        r.c.read_when_shown(now);
        r.c.select_silent(0);
        r.c.read_when_shown(now);
        assert_eq!(r.c.rest_idle_agents(now), 0);
    }
    // That window was closed.
    assert_eq!(r.pass(S * 200), 1);
}

#[test]
fn a_voice_call_or_dictation_keeps_every_connection_until_it_ends() {
    let mut r = Rig::new(3);
    r.visit_all(3);
    r.c.note_voice(true);
    let slot = r.slot(0);
    assert_eq!(r.c.agent_need(slot), Some(Need::Voice));
    r.pass(S);
    assert_eq!((r.pass(S * 600), r.open.len()), (0, 4));
    r.c.note_voice(false);
    assert_eq!(r.pass(S * 620), 0, "half a minute after its end");
    assert_eq!((r.pass(S * 631), r.open.len()), (3, 1));
}

/// A chat of another machine: its connection follows the same rule, and says itself what runs.
fn far_chat(r: &mut Rig, id: &str) -> u64 {
    let key = crate::remote_owner::encode("idle-far", "default");
    let account = Connection {
        url: "http://127.0.0.1:18651".into(),
        token: "synthetic".into(),
        ..Default::default()
    };
    assert!(r.c.open_remote_session(&key, account, id));
    r.settle();
    r.c.slot
}

#[test]
fn another_machine_is_kept_while_a_closed_chat_still_runs_there() {
    let mut r = Rig::new(1);
    let slot = far_chat(&mut r, "far-1");
    assert!(slot != 0 && r.open.contains(&slot));
    r.c.chat.busy = true;
    r.c.close_confirmed(r.c.selected);
    assert_eq!(r.c.agent_need(slot), Some(Need::Work));
    assert!(r.c.parked.contains_key(&slot), "it still runs");
    // Its answer says that nothing runs any more.
    r.pass(S);
    r.pass(S * 2);
    assert!(!r.c.parked.contains_key(&slot) && !r.c.idle.seats.contains_key(&slot));
}

#[test]
fn a_call_that_waits_for_its_machine_needs_the_connection() {
    let mut r = Rig::new(1);
    let slot = far_chat(&mut r, "far-1");
    r.c.select(0);
    let (tx, _rx) = async_channel::bounded(1);
    let far = r.c.parked.get_mut(&slot).unwrap();
    far.remote_calls.push(("profiles.list", json!({}), tx));
    r.c.tabs.retain(|t| t.slot != slot);
    assert_eq!(r.c.agent_need(slot), Some(Need::Request));
    r.c.release_idle_remotes();
    assert!(r.c.parked.contains_key(&slot));
}

/// Going back to agents that rested asks only them, not every agent of the gateway.
#[test]
fn a_connection_made_again_asks_no_other_agent_what_it_does() {
    let mut r = Rig::new(10);
    r.visit_all(3);
    let pace = |now| elsewhere::Pace {
        now,
        gap: S,
        recheck: S * 60,
        round: S * 600,
    };
    let due = |c: &mut Client, after: Duration| {
        let (asked, round) = c.take_elsewhere_due(pace(Instant::now() + after), false);
        for agent in &asked {
            c.answer_elsewhere(agent, round, Some(&json!({"sessions": []})), 0);
        }
        asked.len()
    };
    assert_eq!(due(&mut r.c, S), 11, "each once");
    assert_eq!(r.pass(S * 40), 3);
    r.visit_all(3);
    assert_eq!(due(&mut r.c, S * 2), 0);
    r.c.open_agent_session_in_place(&name(1), "s1");
    r.settle();
    assert_eq!(due(&mut r.c, S * 4), 0, "also with that agent in front");
    // A new main connection may have missed something.
    r.c.open_agent_session_in_place("default", "s1");
    r.settle();
    r.drop_all();
    assert_eq!(due(&mut r.c, S * 6), 11);
}

/// What a chat's settings said stays when another agent's connection is made again.
#[test]
fn a_connection_made_again_forgets_only_its_own_answers() {
    let mut r = Rig::new(2);
    r.visit_all(2);
    r.c.chat.id = "s1".into();
    r.c.keep_control_now(kept_answers::KeptControl::Unsupported);
    assert_eq!(r.pass(S * 40), 2);
    let slot = r.slot(0);
    r.c.wake_agent(slot);
    r.settle();
    assert!(r.open.contains(&slot));
    assert!(r.c.kept_control().is_some());
}

/// A tab from the last run that nobody looked at keeps no connection open, and dials once.
#[test]
fn a_sleeping_tab_lets_its_agent_rest() {
    let mut r = Rig::new(1);
    r.visit_all(1);
    let slot = r.slot(0);
    let saved = saved_tabs::SavedTab {
        agent: name(0),
        chat: "s2".into(),
        ..Default::default()
    };
    let view = r.c.restore_tabs(&[saved])[0].unwrap();
    assert_eq!(r.pass(S * 40), 1);
    assert!(!r.open.contains(&slot) && r.c.can_close(view));
    r.dials = 0;
    let at = r.c.index_of(view).unwrap();
    r.c.select(at);
    r.settle();
    assert_eq!((r.dials, r.open.contains(&slot)), (1, true));
    assert!(r.asked.contains(&(slot, "session.resume".to_owned())));
}
