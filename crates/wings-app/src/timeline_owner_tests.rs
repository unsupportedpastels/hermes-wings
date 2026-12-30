//! Ticks of several open chats: on one agent, on two agents and on two machines whose chats and
//! rows have the same ids.
use super::*;
use wings_protocol::{api::Command, remote_owner};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Peer {
    /// Another chat of the same agent.
    Chat,
    /// The same chat id at another agent of the same machine.
    Agent,
    /// The same chat id at an agent of the same name on another machine.
    Machine,
}

const OTHER: &str = "chat-other";

/// The same rows as [`turns`], but every text says that it is the peer's.
fn peer_turns() -> Vec<Value> {
    let mut chat = turns(16, 6);
    for row in &mut chat {
        let text = row["content"].as_str().unwrap().to_owned();
        row["content"] = text.replace("ask ", "peer ask ").into();
    }
    chat
}

/// A chat on a machine with two agents.
fn two_agents(cx: &mut TestAppContext) -> Rig {
    let agent = |name: &str, first: bool| {
        json!({"name":name,"is_default":first,"last_session":null,
            "canonical_session":null,"worker_session":null})
    };
    let agents = json!({"profiles":[agent(PROFILE, true), agent("second-agent", false)]});
    Rig::with_agents(cx, turns(16, 6), 20, Some(agents))
}

impl Rig {
    /// Opens a second chat with the same row ids in a new tab, in front.
    fn open_peer(&mut self, peer: Peer) {
        let session = if peer == Peer::Chat { OTHER } else { SID };
        let chat = peer_turns();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let machine = Connection {
            url: format!("http://{}", listener.local_addr().unwrap()),
            token: "synthetic-token".into(),
            profile: PROFILE.into(),
            ..Default::default()
        };
        drain_rpcs(&mut self.rx);
        self.client(|c| match peer {
            Peer::Chat => c.open_session(session),
            Peer::Agent => {
                assert!(c.open_session_in_new_tab("second-agent", session));
            }
            Peer::Machine => {
                let key = remote_owner::encode("elsewhere", PROFILE);
                assert!(c.open_remote_session(&key, machine, session));
            }
        });
        let mut fork = None;
        let mut resume = None;
        while let Ok(command) = self.rx.try_recv() {
            match command {
                Command::Fork { slot, commands } => fork = Some((slot, commands)),
                Command::Rpc { id, method, .. } if method == "session.resume" => resume = Some(id),
                _ => {}
            }
        }
        let owned = |slot: Option<u64>, event: Event| match slot {
            Some(slot) => Event::Agent {
                slot,
                event: Box::new(event),
            },
            None => event,
        };
        let slot = fork.as_ref().map(|f| f.0);
        if let Some((_, commands)) = &mut fork {
            let ready = json!({"type":"gateway.ready","payload":{
                "session_authority":true,"resumed_handshake":true}});
            for event in [
                Event::Connecting(String::new()),
                Event::Notification {
                    method: "event".into(),
                    params: ready,
                },
                Event::Connected,
            ] {
                self.client(|c| c.event(owned(slot, event)));
            }
            let asked = drain_rpcs(commands);
            resume = asked.iter().find(|r| r.1 == "session.resume").map(|r| r.0);
        }
        let profile = if peer == Peer::Agent {
            "second-agent"
        } else {
            PROFILE
        };
        let result = json!({"session_id":format!("rt:{session}"),"stored_session_id":session,
            "profile":profile,"subscription_id":"sub2","replay_epoch":"ep2","last_sequence":1,
            "revision":1,"execution_generation":1,"message_count":chat.len(),"messages":[],
            "messages_omitted":true,"running":false});
        let id = resume.expect("the peer resumes its chat");
        self.client(|c| {
            c.event(owned(
                slot,
                Event::Result {
                    id,
                    result: Ok(result),
                },
            ))
        });
        if peer == Peer::Machine {
            serve(listener, chat, self.answers.clone());
        } else {
            self.script(|s| s.peer = Some((session.into(), profile.into(), chat)));
        }
        self.show();
        for _ in 0..100 {
            self.idle(5);
            if self.ticks().0 > 1 {
                break;
            }
        }
        self.idle(20);
        assert_eq!(
            self.ticks().0 + self.ticks().1,
            16,
            "{peer:?}: {:?}",
            self.client(|c| {
                let t = &c.tabs[c.selected];
                (
                    c.selected,
                    t.chat.stored.clone(),
                    t.rows().len(),
                    t.history.has_older(),
                    t.profile.clone(),
                    c.tabs.len(),
                )
            })
        );
        self.kept.extend(fork.map(|f| f.1));
    }

    fn show(&mut self) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                ws.project_client_now(cx);
                live_pump::sync_for_window(ws, w, cx, false);
                cx.notify();
            })
            .unwrap();
        self.idle(5);
    }

    /// Clicks prompt `turn` of the front chat, whose texts start with `whose`.
    #[track_caller]
    fn click_of(&mut self, whose: &str, turn: usize) {
        self.win
            .update(&mut self.v, |ws, _, cx| {
                super::super::super::super::super::hold::scroll_to_bottom(ws);
                cx.notify();
            })
            .unwrap();
        self.idle(10);
        self.click(turn, 16);
        self.idle(60);
        let place = self.place(&format!("{whose}ask {turn}"));
        let toast = self.toast();
        assert!(
            there(place) && toast.is_none(),
            "{whose}{turn}: {place:?} {toast:?}"
        );
    }
}

#[gpui::test]
fn first_click_after_switching_reaches_the_chat_in_front(cx: &mut TestAppContext) {
    for peer in [Peer::Chat, Peer::Agent, Peer::Machine] {
        let mut rig = two_agents(cx);
        rig.idle(20);
        rig.open_peer(peer);
        rig.click_of("peer ", 5);
        for (tab, whose, turn) in [(0, "", 5), (1, "peer ", 9), (0, "", 14)] {
            rig.client(|c| c.select(tab));
            rig.show();
            rig.click_of(whose, turn);
        }
        rig.close();
    }
}

#[gpui::test]
fn a_window_whose_agent_is_parked_reads_from_its_own_machine(cx: &mut TestAppContext) {
    for peer in [Peer::Agent, Peer::Machine] {
        let mut rig = two_agents(cx);
        rig.open_peer(peer);
        rig.client(|c| c.select(0));
        rig.show();
        rig.idle(40);
        rig.win
            .update(&mut rig.v, |ws, _, _| ws.live.multi_window_pinned = true)
            .unwrap();
        // Another window brings the peer to the front; this one keeps its chat.
        assert!(rig.client(|c| c.select_silent(1)));
        rig.idle(5);
        rig.click_of("", 5);
        rig.close();
    }
}

#[gpui::test]
fn switching_away_during_the_read_leaves_the_other_chat_alone(cx: &mut TestAppContext) {
    for peer in [Peer::Chat, Peer::Agent, Peer::Machine] {
        let mut rig = two_agents(cx);
        rig.open_peer(peer);
        rig.script(|s| s.slow = Duration::from_millis(80));
        rig.click(5, 16);
        rig.client(|c| c.select(0));
        rig.show();
        rig.idle(80);
        let (_, end, following) = rig.place("ask 15");
        assert!(end && following, "{peer:?}");
        assert_eq!((rig.loading(), rig.toast()), (None, None), "{peer:?}");
        rig.close();
    }
}

#[gpui::test]
fn ticks_work_beside_an_open_side_panel(cx: &mut TestAppContext) {
    use crate::right_panel::{self, Tool};
    for tool in [Tool::Files, Tool::Terminal] {
        let mut rig = Rig::new(cx, turns(16, 6));
        rig.idle(20);
        let alone = rig.tick(5);
        rig.win
            .update(&mut rig.v, |ws, w, cx| right_panel::open(ws, tool, w, cx))
            .unwrap();
        rig.idle(30);
        assert!(
            rig.tick(5).x < alone.x - px(100.),
            "the panel takes its room"
        );
        for turn in [5, 0, 12, 15] {
            rig.click_of("", turn);
        }
        rig.close();
    }
}

#[gpui::test]
fn jump_notice_clears_on_click_arrival_and_chat_change_only(cx: &mut TestAppContext) {
    use wings_shell::model::{ToastItem, ToastTone};
    let mut rig = two_agents(cx);
    let ids = |rig: &mut Rig| -> Vec<String> {
        rig.win
            .read_with(&rig.v, |ws, _| {
                ws.shell.toasts.iter().map(|t| t.id.clone()).collect()
            })
            .unwrap()
    };
    rig.win
        .update(&mut rig.v, |ws, _, _| {
            ws.shell.push_toast(ToastItem::new(
                "keep-me",
                "Other warning",
                ToastTone::Warning,
            ));
        })
        .unwrap();

    // A refused jump shows the warning toast; matching the pin (defaultDuration('warning') = 0),
    // advancing the clock alone leaves both warning toasts on screen.
    rig.script(|s| s.refuse = Some(500));
    rig.click(5, 16);
    rig.idle(60);
    assert_eq!(ids(&mut rig), ["keep-me", "timeline-jump"]);
    rig.v.executor().advance_clock(Duration::from_secs(60));
    rig.idle(3);
    assert_eq!(ids(&mut rig), ["keep-me", "timeline-jump"]);

    // 1. A new click on a marker removes `timeline-jump` right away while keeping `keep-me`.
    rig.script(|s| {
        s.refuse = None;
        s.slow = Duration::from_millis(400);
    });
    rig.click(3, 16);
    assert!(rig.loading().is_some(), "jump 3 should still be in flight");
    assert_eq!(ids(&mut rig), ["keep-me"], "cleared on new marker click");

    // 2. When a jump arrives, any `timeline-jump` notice present is cleared (keeping `keep-me`).
    rig.win
        .update(&mut rig.v, |ws, _, cx| {
            let mut t = ToastItem::new(
                "timeline-jump",
                "Couldn't go to that message",
                ToastTone::Warning,
            );
            t.message = Some("stale".into());
            ws.shell.push_toast(t);
            cx.notify();
        })
        .unwrap();
    for _ in 0..120 {
        rig.idle(2);
        if rig.loading().is_none() && there(rig.place("ask 3")) {
            break;
        }
    }
    assert!(there(rig.place("ask 3")), "{:?}", rig.place("ask 3"));
    assert_eq!(ids(&mut rig), ["keep-me"], "cleared on jump arrival");

    // 3. Changing chats (and agents with the same session id) removes `timeline-jump` only,
    // while a reconnect in the same chat keeps it.
    rig.script(|s| s.slow = Duration::ZERO);
    rig.win
        .update(&mut rig.v, |ws, _, cx| {
            navigation::latest(ws);
            navigation::wanted::gone(ws, cx);
            ws.live.connection_generation += 1;
        })
        .unwrap();
    rig.show();
    assert_eq!(ids(&mut rig), ["keep-me", "timeline-jump"]);
    rig.open_peer(Peer::Chat);
    rig.show();
    assert_eq!(ids(&mut rig), ["keep-me"], "cleared on chat change");

    rig.win
        .update(&mut rig.v, |ws, _, cx| {
            navigation::wanted::gone(ws, cx);
        })
        .unwrap();
    assert_eq!(ids(&mut rig), ["keep-me", "timeline-jump"]);
    rig.open_peer(Peer::Agent);
    rig.show();
    assert_eq!(ids(&mut rig), ["keep-me"], "cleared on agent change");
    rig.close();
}
