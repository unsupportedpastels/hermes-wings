use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::core::{Phase, Tab};

const S: Duration = Duration::from_secs(1);

struct Rig {
    c: Client,
    t0: Instant,
    round: u64,
}

fn rig(agents: &[&str]) -> Rig {
    let (tx, _) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.mail.pushes = true;
    c.agents = agents.iter().map(|a| (*a).to_owned()).collect();
    let t0 = Instant::now();
    Rig { c, t0, round: 0 }
}

impl Rig {
    /// The agents asked at `at` seconds.
    fn due(&mut self, at: u32) -> Vec<String> {
        let pace = Pace {
            now: self.t0 + S * at,
            gap: S * 5,
            recheck: S * 20,
            round: S * 60,
        };
        let (agents, round) = self.c.take_elsewhere_due(pace, true);
        self.round = round;
        agents
    }

    fn say(&mut self, agent: &str, rows: &[(&str, &str)], now: i64) -> bool {
        let reply = live(rows);
        self.c
            .answer_elsewhere(agent, self.round, Some(&reply), now)
    }

    fn change(&mut self, agent: &str, id: &str) {
        let change = json!({"profile": agent, "session_ids": [id], "seq": 1});
        let params = json!({"type": "sessions.changed",
            "payload": {"profiles": [agent], "changes": [change]}});
        self.c.mail_event("event", &params);
    }

    fn wants(&self, agent: &str) -> Option<Attention> {
        self.c.agent_attention().get(agent).map(|s| s.attention)
    }
}

fn live(rows: &[(&str, &str)]) -> Value {
    let rows = rows
        .iter()
        .map(|(id, status)| json!({"id": id, "session_key": id, "status": status, "title": "T"}));
    json!({"sessions": rows.collect::<Vec<_>>()})
}

#[test]
fn every_agent_is_asked_once_then_only_the_one_that_changed() {
    let mut r = rig(&["scout", "ops"]);
    assert_eq!(r.due(0), ["default", "ops", "scout"]);
    assert!(r.due(1).is_empty() && r.due(30).is_empty(), "no answer yet");
    r.say("default", &[], 0);
    r.say("ops", &[], 0);
    assert!(r.say("scout", &[("old", "waiting")], 1_000));
    assert_eq!(r.wants("scout"), Some(Attention::Input));
    // Only the agent with a live turn, at the pace of the recheck.
    assert_eq!(r.due(40), ["scout"]);
    r.say("scout", &[], 0);
    for at in [60, 600, 6_000] {
        assert!(r.due(at).is_empty(), "idle asks nothing");
    }
    r.change("ops", "o1");
    assert_eq!(r.due(6_001), ["ops"]);
    // A change during the answer is asked about once more, after the gap.
    r.change("ops", "o1");
    assert!(r.due(6_007).is_empty());
    r.say("ops", &[("o1", "working")], 0);
    assert_eq!(r.due(6_008), ["ops"]);
    r.c.agents.push("late".into());
    assert_eq!(r.due(6_009), ["late"], "an agent that came later");
}

#[test]
fn what_waits_survives_another_agent_and_a_reconnect() {
    let mut r = rig(&["scout"]);
    r.due(0);
    r.say("scout", &[("s1", "waiting")], 1_000);
    // The socket of another agent opens or reconnects: nothing is asked and nothing is lost.
    (r.c.slot, r.c.sidebar_epoch) = (7, uuid::Uuid::new_v4());
    assert!(r.due(1).is_empty());
    r.c.sidebar_epoch = uuid::Uuid::new_v4();
    assert!(r.due(1).is_empty());
    assert_eq!(r.wants("scout"), Some(Attention::Input));
    // A new main connection asks everyone. An answer of the lost one says nothing.
    let old = r.round;
    (r.c.slot, r.c.sidebar_epoch) = (0, uuid::Uuid::new_v4());
    assert_eq!(r.due(2), ["default", "scout"]);
    assert_eq!(r.wants("scout"), Some(Attention::Input), "until it answers");
    assert!(!r.c.answer_elsewhere("scout", old, Some(&live(&[])), 0));
    assert!(r.say("scout", &[], 0));
    assert_eq!(r.wants("scout"), None);
}

#[test]
fn a_gateway_that_pushes_nothing_is_asked_by_the_minute() {
    let mut r = rig(&[]);
    r.c.mail.pushes = false;
    assert_eq!(r.due(0), ["default"]);
    r.say("default", &[], 0);
    assert!(r.due(59).is_empty());
    assert_eq!(r.due(60), ["default"]);
}

#[test]
fn how_long_it_waits_is_exact_only_when_the_start_was_seen() {
    let mut r = rig(&["scout"]);
    r.due(0);
    r.say("scout", &[("old", "waiting"), ("new", "working")], 1_000);
    r.say("scout", &[("old", "waiting"), ("new", "waiting")], 1_060);
    let since = |r: &Rig, id: &str| {
        let all = r.c.signals();
        all.iter().find(|(_, s)| s.chat == id).unwrap().1.since
    };
    let (old, new) = (since(&r, "old").unwrap(), since(&r, "new").unwrap());
    assert_eq!(
        (old.at, old.exact, new.at, new.exact),
        (1_000, false, 1_060, true)
    );
    // The one that waits longest speaks for its agent.
    assert_eq!(r.c.agent_attention()["scout"].chat, "old");
    // Answered, and asked again: a new wait.
    r.say("scout", &[("new", "working")], 1_100);
    r.say("scout", &[("new", "waiting")], 1_200);
    assert_eq!(since(&r, "new").unwrap().at, 1_200);
}

#[test]
fn an_old_gateway_lists_all_chats_and_is_believed_only_with_an_owner() {
    let mut r = rig(&["scout"]);
    r.due(0);
    let all = json!({"sessions": [
        {"id": "run-1", "session_key": "old", "status": "waiting"},
        {"id": "run-2", "session_key": "gone", "status": "waiting"}]});
    r.c.answer_elsewhere("default", r.round, Some(&all), 0);
    r.c.answer_elsewhere("scout", r.round, Some(&all), 0);
    assert!(r.c.agent_attention().is_empty(), "never credited by guess");
    let mut asked = r.c.unowned_live();
    asked.sort();
    assert_eq!(asked, ["gone", "old"]);
    let list =
        json!({"sessions": [{"id": "old", "profile": "scout"}, {"id": "x", "profile": "y"}]});
    assert!(r.c.learn_owners(&asked, &list) && r.c.unowned_live().is_empty());
    assert_eq!(r.wants("scout"), Some(Attention::Input));
    assert_eq!(r.c.agent_attention().len(), 1);
}

#[test]
fn open_chats_speak_for_themselves_and_the_most_urgent_wins() {
    let mut r = rig(&["scout"]);
    r.due(0);
    let tab = |id: &str, view: u64| {
        let mut tab = Tab::new(view);
        (tab.profile, tab.chat.stored) = ("scout".into(), id.into());
        tab
    };
    let (mut busy, mut asks) = (tab("a", 10), tab("b", 20));
    busy.chat.busy = true;
    asks.unread = true;
    (busy.chat.id, asks.chat.id) = ("run-a".into(), "run-b".into());
    r.c.tabs = vec![Tab::new(1), busy, asks];
    r.c.selected = 0;
    // Its own events are newer than the list's word.
    r.say("scout", &[("a", "waiting")], 0);
    assert_eq!(r.wants("scout"), Some(Attention::Running));
    r.c.tabs[1].chat.busy = false;
    assert_eq!(r.wants("scout"), Some(Attention::Unread));
    r.c.tabs[2].secret_waiting = true;
    assert_eq!(r.wants("scout"), Some(Attention::Input));
}

#[test]
fn a_question_in_an_open_tab_has_a_time_too() {
    let mut r = rig(&[]);
    r.c.tabs = vec![Tab::new(1), Tab::new(2)];
    r.c.tabs[1].chat.stored = "b".into();
    r.c.tabs[1].secret_waiting = true;
    assert!(r.c.note_open_waits(100) && !r.c.note_open_waits(160));
    let since = |r: &Rig| r.c.signals()[0].1.since.map(|s| (s.at, s.exact));
    assert_eq!(since(&r), Some((100, false)), "it opened with the question");
    r.c.tabs[1].secret_waiting = false;
    assert!(r.c.note_open_waits(200));
    r.c.tabs[1].secret_waiting = true;
    assert!(r.c.note_open_waits(300));
    assert_eq!(since(&r), Some((300, true)));
}

#[test]
fn an_agent_that_owes_an_answer_is_not_asked_in_a_hurry() {
    let mut r = rig(&["scout"]);
    r.due(0);
    r.change("scout", "s1");
    let pace = Pace {
        now: r.t0,
        gap: S * 5,
        recheck: S * 20,
        round: S * 60,
    };
    assert_eq!(r.c.elsewhere.rest(pace), S * 5);
}

#[test]
fn a_tab_that_is_not_attached_does_not_hide_its_question() {
    let mut r = rig(&[]);
    r.due(0);
    r.say("default", &[("b", "waiting")], 100);
    r.c.tabs = vec![Tab::new(1)];
    r.c.tabs[0].chat.stored = "b".into();
    assert_eq!(r.wants("default"), Some(Attention::Input));
    assert!(r.c.waits_elsewhere("b") && r.c.waiting_elsewhere().len() == 1);
    // Attached, the tab knows that it was answered before any list does.
    r.c.tabs[0].chat.id = "run".into();
    assert_eq!(r.wants("default"), None);
    assert!(!r.c.waits_elsewhere("b") && r.c.waiting_elsewhere().is_empty());
}

/// Two machines can have a chat with the same id: each tab speaks only for its own.
#[test]
fn a_tab_speaks_only_for_the_chat_of_its_own_machine() {
    let mut r = rig(&[]);
    let key = crate::remote_owner::encode("lab", "default");
    r.due(0);
    r.say("default", &[("b", "waiting")], 100);
    r.c.tabs = vec![Tab::new(1)];
    let tab = &mut r.c.tabs[0];
    (tab.chat.stored, tab.chat.id) = ("b".into(), "run".into());
    tab.profile.clone_from(&key);
    assert_eq!(r.wants("default"), Some(Attention::Input));
    assert!(r.c.is_told_by_tab_of(&key, "b") && !r.c.is_told_by_tab_of(&key, "c"));
    r.c.tabs[0].profile = "default".into();
    assert_eq!(r.wants("default"), None);
    assert!(!r.c.is_told_by_tab_of(&key, "b"));
}
#[test]
fn a_change_cannot_expand_the_home_roster_or_keep_a_later_join_in_flight() {
    let mut r = rig(&["default"]);
    assert_eq!(r.due(0), ["default"]);
    r.say("default", &[], 0);
    r.change("unlisted", "s1");
    r.change(&crate::remote_owner::encode("lab", "other"), "s2");
    assert!(r.due(6).is_empty());
    r.c.agents.push("unlisted".into());
    assert_eq!(r.due(7), ["unlisted"]);
}
