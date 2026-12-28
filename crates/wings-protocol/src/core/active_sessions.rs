//! `session.active_list`: asks the gateway whether a silent turn is still alive.
//!
//! Silence is not completion, since a long tool call emits nothing. Only a gateway
//! that reports the turn over lets the chat reload its authoritative snapshot;
//! an error, an unsupported method, or an unfamiliar status changes nothing.
use super::*;
use std::time::{Duration, Instant};

pub const SESSION_ACTIVE_LIST_METHOD: &str = "session.active_list";
/// How long a live turn may go without an event before it is checked.
pub const LIVE_TURN_SILENCE: Duration = Duration::from_secs(45);
/// Past this, the check counts as unanswered.
pub const LIVE_TURN_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveTurnVerdict {
    Running,
    Ended,
    Unknown,
}

/// What one `session.active_list` reply says about `session_id`'s turn. A session
/// missing from a well-formed list has been released, so its turn is over.
pub fn live_turn_verdict(reply: &Value, session_id: &str) -> LiveTurnVerdict {
    let Some(rows) = reply["sessions"].as_array() else {
        return LiveTurnVerdict::Unknown;
    };
    let row = rows.iter().find(|r| field(r, "id").trim() == session_id);
    match row.map(|r| field(r, "status")) {
        None | Some("idle") => LiveTurnVerdict::Ended,
        Some("starting" | "waiting" | "working") => LiveTurnVerdict::Running,
        Some(_) => LiveTurnVerdict::Unknown,
    }
}

/// Changes whenever the turn makes progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TurnMark {
    binding: u64,
    generation: u64,
    seq: u64,
    revision: u64,
}

/// One silent turn to check. Its mark fences a late answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveTurnProbe {
    view_id: u64,
    pub session_id: String,
    mark: TurnMark,
}

struct Quiet {
    mark: TurnMark,
    since: Instant,
    asked: bool,
}

/// Tracks how long each open live turn has been silent.
#[derive(Default)]
pub struct LiveTurnWatch {
    turns: HashMap<u64, Quiet>,
}

impl LiveTurnWatch {
    /// Notes progress on every live turn and returns the ones now due a check.
    pub fn observe(&mut self, client: &Client, now: Instant) -> Vec<LiveTurnProbe> {
        self.turns.retain(|&view, _| {
            client
                .index_of(view)
                .is_some_and(|i| client.live_turn_mark(&client.tabs[i]).is_some())
        });
        let mut due = Vec::new();
        for tab in &client.tabs {
            let Some(mark) = client.live_turn_mark(tab) else {
                continue;
            };
            let fresh = Quiet {
                mark,
                since: now,
                asked: false,
            };
            let quiet = self.turns.entry(tab.view_id).or_insert(fresh);
            if quiet.mark != mark {
                (quiet.mark, quiet.since, quiet.asked) = (mark, now, false);
            } else if !quiet.asked
                && now.saturating_duration_since(quiet.since) >= LIVE_TURN_SILENCE
            {
                quiet.asked = true;
                due.push(LiveTurnProbe {
                    view_id: tab.view_id,
                    session_id: tab.chat.id.clone(),
                    mark,
                });
            }
        }
        due
    }

    /// When the next unasked turn becomes due.
    pub fn next_due(&self) -> Option<Instant> {
        let waiting = self.turns.values().filter(|q| !q.asked);
        waiting.map(|q| q.since + LIVE_TURN_SILENCE).min()
    }

    /// Restarts the silence clock after a check, whatever the answer was.
    pub fn answered(&mut self, probe: &LiveTurnProbe, now: Instant) {
        if let Some(quiet) = self.turns.get_mut(&probe.view_id)
            && quiet.mark == probe.mark
        {
            (quiet.since, quiet.asked) = (now, false);
        }
    }
}

impl Client {
    /// `None` unless the tab has an admitted turn that owes us events.
    fn live_turn_mark(&self, tab: &Tab) -> Option<TurnMark> {
        let chat = &tab.chat;
        // A prompt still being sent or uploaded is not the gateway's turn yet.
        let sending = self.pending_for(tab.slot).values().any(|p| {
            p.owner == Some(tab.view_id)
                && matches!(
                    p.action,
                    Action::Submit(..)
                        | Action::Attach(_)
                        | Action::Resend(_)
                        | Action::RewindInterrupt(_)
                )
        });
        let live = chat.busy
            && !chat.id.is_empty()
            && chat.questions.is_empty()
            && self.phase_for(tab) == Phase::Online
            && !tab.retry
            && !sending
            && !self.opening_tab(tab.view_id);
        live.then_some(TurnMark {
            binding: tab.binding,
            generation: chat.generation,
            seq: chat.seq,
            revision: chat.timeline_revision,
        })
    }

    /// The probed tab, only while its turn has made no progress since.
    fn silent_tab(&self, probe: &LiveTurnProbe) -> Option<usize> {
        self.index_of(probe.view_id).filter(|&i| {
            let tab = &self.tabs[i];
            tab.chat.id == probe.session_id && self.live_turn_mark(tab) == Some(probe.mark)
        })
    }

    /// Sends the check through the connection that owns the chat.
    pub fn probe_live_turn(
        &mut self,
        probe: &LiveTurnProbe,
    ) -> Option<async_channel::Receiver<Result<Value, String>>> {
        let index = self.silent_tab(probe)?;
        let mut reply = None;
        self.with_tab(index, |c| {
            let profile = c.profile().to_owned();
            reply = Some(c.agent_rpc(Some(&profile), SESSION_ACTIVE_LIST_METHOD, json!({})));
        });
        reply
    }

    /// Reloads a chat whose turn the gateway reports over. Returns `false` when
    /// the verdict proves nothing or the turn moved on while we asked.
    pub fn settle_live_turn(&mut self, probe: &LiveTurnProbe, verdict: LiveTurnVerdict) -> bool {
        if verdict != LiveTurnVerdict::Ended {
            return false;
        }
        let Some(index) = self.silent_tab(probe) else {
            return false;
        };
        self.with_tab(index, |c| {
            if c.chat.stored.is_empty() {
                c.chat.finish();
                c.maybe_auto_drain();
            } else {
                c.refresh_chat();
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    fn busy() -> (Client, UnboundedReceiver<Command>) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1:1".into(),
            profile: "qa".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        c.chat.id = "s1".into();
        c.chat.stored = "s1".into();
        c.chat.busy = true;
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    fn next_rpc(rx: &mut UnboundedReceiver<Command>) -> (u64, String, Value) {
        match rx.try_recv().expect("rpc") {
            Command::Rpc { id, method, params } => (id, method, params),
            _ => panic!("expected rpc"),
        }
    }

    #[test]
    fn verdict_reads_status_and_absence() {
        let read = |v: Value| live_turn_verdict(&v, "s1");
        let row = |status: &str| json!({"sessions": [{"id": "x"}, {"id": "s1", "status": status}]});
        for live in ["starting", "waiting", "working"] {
            assert_eq!(read(row(live)), LiveTurnVerdict::Running, "{live}");
        }
        assert_eq!(read(row("idle")), LiveTurnVerdict::Ended);
        assert_eq!(read(json!({"sessions": []})), LiveTurnVerdict::Ended);
        assert_eq!(read(row("resuming")), LiveTurnVerdict::Unknown);
        assert_eq!(read(json!({})), LiveTurnVerdict::Unknown);
    }

    #[test]
    fn watch_asks_once_per_silence_window_and_resets_on_progress() {
        let (mut c, _rx) = busy();
        let (mut watch, t0) = (LiveTurnWatch::default(), Instant::now());
        assert!(watch.observe(&c, t0).is_empty());
        assert_eq!(watch.next_due(), Some(t0 + LIVE_TURN_SILENCE));
        let t1 = t0 + Duration::from_secs(44);
        assert!(watch.observe(&c, t1).is_empty());
        c.chat.seq += 1;
        assert!(watch.observe(&c, t1).is_empty());
        assert!(watch.observe(&c, t0 + LIVE_TURN_SILENCE).is_empty());

        let t2 = t1 + LIVE_TURN_SILENCE;
        let due = watch.observe(&c, t2);
        assert_eq!(due.len(), 1);
        assert!(watch.observe(&c, t2).is_empty() && watch.next_due().is_none());
        watch.answered(&due[0], t2);
        assert_eq!(watch.next_due(), Some(t2 + LIVE_TURN_SILENCE));

        // An answer for an older mark must not restart the newer clock.
        c.chat.seq += 1;
        watch.observe(&c, t2);
        watch.answered(&due[0], t2 + LIVE_TURN_SILENCE);
        assert_eq!(watch.next_due(), Some(t2 + LIVE_TURN_SILENCE));
        c.chat.busy = false;
        assert!(watch.observe(&c, t2 + LIVE_TURN_SILENCE).is_empty());
        assert!(watch.next_due().is_none());
    }

    #[test]
    fn watch_skips_turns_that_owe_no_events() {
        for case in ["idle", "question", "offline", "retry", "sending", "new"] {
            let (mut c, _rx) = busy();
            match case {
                "idle" => c.chat.busy = false,
                "question" => c.chat.ask(json!("q"), Some(1), true, json!({})),
                "offline" => c.phase = Phase::Lost,
                "retry" => c.retry = true,
                "sending" => c.rpc(
                    Action::Submit("sub".into(), None),
                    "prompt.submit",
                    json!({}),
                ),
                _ => c.chat.id.clear(),
            }
            let mut watch = LiveTurnWatch::default();
            watch.observe(&c, Instant::now());
            assert!(watch.next_due().is_none(), "{case}");
        }
    }

    #[test]
    fn only_an_ended_verdict_for_the_same_silence_reloads() {
        let (mut c, mut rx) = busy();
        let (mut watch, t0) = (LiveTurnWatch::default(), Instant::now());
        watch.observe(&c, t0);
        let probe = watch.observe(&c, t0 + LIVE_TURN_SILENCE).remove(0);
        c.new_tab();
        while rx.try_recv().is_ok() {}

        let reply = c.probe_live_turn(&probe).expect("still silent");
        let (id, method, params) = next_rpc(&mut rx);
        assert_eq!(method, "session.active_list");
        assert_eq!(params, json!({"profile": "qa"}));
        c.event(Event::Result {
            id,
            result: Err("-32601 method not found".into()),
        });
        assert!(reply.try_recv().unwrap().is_err());

        for keep in [LiveTurnVerdict::Running, LiveTurnVerdict::Unknown] {
            assert!(!c.settle_live_turn(&probe, keep));
        }
        assert!(rx.try_recv().is_err() && c.tabs[0].chat.busy);
        assert!(c.settle_live_turn(&probe, LiveTurnVerdict::Ended));
        let (id, method, params) = next_rpc(&mut rx);
        assert_eq!(
            (method.as_str(), &params["session_id"]),
            ("session.resume", &json!("s1"))
        );
        c.event(Event::Result {
            id,
            result: Ok(json!({"session_id": "s1", "stored_session_id": "s1", "messages": []})),
        });
        assert!(!c.tabs[0].chat.busy);
    }

    #[test]
    fn a_turn_that_moved_on_is_left_alone() {
        let (mut c, mut rx) = busy();
        let (mut watch, t0) = (LiveTurnWatch::default(), Instant::now());
        watch.observe(&c, t0);
        let probe = watch.observe(&c, t0 + LIVE_TURN_SILENCE).remove(0);
        c.chat.seq += 1;
        assert!(c.probe_live_turn(&probe).is_none());
        assert!(!c.settle_live_turn(&probe, LiveTurnVerdict::Ended));
        assert!(c.chat.busy && rx.try_recv().is_err());

        // A chat with no stored id has nothing to reload, so it settles locally.
        c.chat.seq -= 1;
        c.chat.stored.clear();
        assert!(c.settle_live_turn(&probe, LiveTurnVerdict::Ended));
        assert!(!c.chat.busy && rx.try_recv().is_err());
    }
}
