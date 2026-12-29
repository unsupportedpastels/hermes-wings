use wings_protocol::core::elsewhere::{Attention, Signal};

use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatLiveState, GroupChatRow};
use wings_sidebar::model::SessionDotState;

use super::*;
use crate::live_client::attention::tick_at as attention_tick;

const OWNERS: &str = "/api/profiles/sessions";

fn tick_in(win: WindowHandle<WingsWorkspace>, r: &Rig, vcx: &mut VisualTestContext, at: u64) {
    let now = r.t0 + Duration::from_secs(at);
    win.update(vcx, |ws, w, cx| {
        attention_tick(ws, true, now, Some(&r.http), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

fn tick(r: &Rig, vcx: &mut VisualTestContext, at: u64) {
    tick_in(r.win, r, vcx, at);
}

fn change(r: &Rig, vcx: &mut VisualTestContext, profile: &str, seq: u64, id: &str) {
    r.win
        .update(vcx, |_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(scoped_sessions_changed(profile, seq, &[id], &[]));
            });
        })
        .unwrap();
}

fn signal(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> Option<Signal> {
    let of = |ws: &WingsWorkspace| ws.workspace.sidebar.attention_chats.get("work").cloned();
    win.read_with(vcx, |ws, _| of(ws)).unwrap()
}

fn wants(r: &Rig, vcx: &VisualTestContext) -> Option<Attention> {
    signal(r.win, vcx).map(|s| s.attention)
}

/// The gateway lists the agents `default` and `work`.
fn know_work(r: &mut Rig, vcx: &mut VisualTestContext) {
    let row = |name: &str| {
        json!({"name": name, "is_default": name == "default", "canonical_session": null,
            "worker_session": null, "last_session": null})
    };
    let list = json!({"profiles": [row("default"), row("work")]});
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.refresh_agents()));
    let calls = drain_rpcs(&mut r.rx);
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            for (id, _, _) in calls.into_iter().filter(|c| c.1 == "profiles.list") {
                let result = Ok(list.clone());
                g.0.event(Event::Result { id, result });
            }
            assert!(g.0.agent_available("work"));
        });
    });
    vcx.run_until_parked();
}

/// What each agent was asked since the last look, answered with `rows` for agent `work`.
fn answer(r: &mut Rig, vcx: &mut VisualTestContext, rows: &Value) -> Vec<String> {
    let mut asked = Vec::new();
    let calls = drain_rpcs(&mut r.rx);
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            for (id, method, params) in calls {
                if method != "session.active_list" {
                    continue;
                }
                let agent = params["profile"].as_str().unwrap_or("default").to_owned();
                let rows = if agent == "work" {
                    rows.clone()
                } else {
                    json!([])
                };
                let result = Ok(json!({"sessions": rows}));
                g.0.event(Event::Result { id, result });
                asked.push(agent);
            }
        });
    });
    vcx.run_until_parked();
    asked.sort();
    asked
}

fn row(id: &str, status: &str) -> Value {
    json!({"id": id, "session_key": id, "status": status, "title": "Deploy"})
}

#[gpui::test]
fn a_question_that_already_waits_at_start_is_found_with_one_small_question(
    cx: &mut TestAppContext,
) {
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    tick(&r, &mut vcx, 1);
    let waiting = json!([row("ancient", "waiting")]);
    assert_eq!(answer(&mut r, &mut vcx, &waiting), ["default", "work"]);
    let said = signal(r.win, &vcx).unwrap();
    assert_eq!(
        (said.attention, said.chat.as_str()),
        (Attention::Input, "ancient")
    );
    assert!(
        !said.since.unwrap().exact,
        "it was there before anyone looked"
    );
    assert!(r.stub.hits(OWNERS).is_empty(), "the answer names its agent");
}

#[gpui::test]
fn a_question_of_another_agent_shows_and_asks_little(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    tick(&r, &mut vcx, 1);
    answer(&mut r, &mut vcx, &json!([]));
    for at in [10, 60, 600] {
        tick(&r, &mut vcx, at);
    }
    let none: [&str; 0] = [];
    assert_eq!(
        answer(&mut r, &mut vcx, &json!([])),
        none,
        "idle asks nothing"
    );

    change(&r, &mut vcx, "work", 1, "w1");
    tick(&r, &mut vcx, 700);
    let working = json!([row("w1", "working")]);
    assert_eq!(answer(&mut r, &mut vcx, &working), ["work"]);
    assert_eq!(wants(&r, &vcx), Some(Attention::Running));
    // A burst of changes is one read, after the gap.
    for seq in 2..20 {
        change(&r, &mut vcx, "work", seq, "w1");
        tick(&r, &mut vcx, 701);
    }
    assert_eq!(answer(&mut r, &mut vcx, &working), none);
    tick(&r, &mut vcx, 706);
    let waiting = json!([row("w1", "waiting")]);
    assert_eq!(answer(&mut r, &mut vcx, &waiting), ["work"]);
    let said = signal(r.win, &vcx).unwrap();
    assert_eq!(
        (said.attention, said.chat.as_str()),
        (Attention::Input, "w1")
    );
    assert!(said.since.unwrap().exact, "it was seen working before");
    // No event tells that it was answered elsewhere; the recheck does, and then rests.
    tick(&r, &mut vcx, 710);
    assert_eq!(answer(&mut r, &mut vcx, &waiting), none);
    tick(&r, &mut vcx, 706 + REMOTE_BUSY_RECHECK.as_secs());
    assert_eq!(answer(&mut r, &mut vcx, &json!([])), ["work"]);
    assert_eq!(wants(&r, &vcx), None);
    tick(&r, &mut vcx, 2000);
    assert_eq!(answer(&mut r, &mut vcx, &json!([])), none);
}

#[gpui::test]
fn an_older_gateway_that_names_no_agent_is_looked_up_once(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let list = json!({"sessions": [{"id": "w1", "profile": "work"}]});
    r.stub.route(OWNERS, 200, &list, None, false);
    know_work(&mut r, &mut vcx);
    let old = |id: &str| json!({"id": format!("run-{id}"), "session_key": id, "status": "waiting"});
    let waiting = json!([old("w1"), old("lost")]);
    tick(&r, &mut vcx, 1);
    answer(&mut r, &mut vcx, &waiting);
    for n in 1..5 {
        tick(&r, &mut vcx, 1 + n * REMOTE_BUSY_RECHECK.as_secs());
        answer(&mut r, &mut vcx, &waiting);
    }
    wait_until(&mut vcx, |vcx| wants(&r, vcx) == Some(Attention::Input));
    assert_eq!(r.stub.hits(OWNERS).len(), 1);
}

#[gpui::test]
fn a_second_window_shows_it_too_and_asks_nothing(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    let w2 = cx.add_window(|w, cx| WingsWorkspace::new_for_options(r.opts.clone(), w, cx));
    let mut vcx2 = VisualTestContext::from_window(w2.into(), cx);
    let conn = r.conn.clone();
    w2.update(&mut vcx2, |ws, w, cx| {
        ws.connect_connection(conn, w, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting("re".into()));
            g.0.event(Event::Connected);
        });
        ws.sync_from_client(w, cx);
    })
    .unwrap();
    know_work(&mut r, &mut vcx);
    r.win
        .update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    answer(&mut r, &mut vcx, &json!([]));
    tick(&r, &mut vcx, 100);
    tick_in(w2, &r, &mut vcx2, 100);
    let waiting = json!([row("w1", "waiting")]);
    let asked = answer(&mut r, &mut vcx, &waiting);
    assert_eq!(asked, ["default", "work"], "asked once for both windows");
    let chat = |win, vcx: &VisualTestContext| signal(win, vcx).map(|s| s.chat);
    assert_eq!(chat(r.win, &vcx).as_deref(), Some("w1"));
    assert_eq!(chat(w2, &vcx2).as_deref(), Some("w1"));
}

#[gpui::test]
fn the_bell_and_the_rail_name_who_waits_and_a_click_opens_that_chat(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    let look = |r: &Rig, vcx: &mut VisualTestContext| {
        r.win
            .update(vcx, |ws, _, _| {
                ws.sync_notifications(None);
                let rows = ws.shell.notification_items.iter();
                let rows = rows.filter(|row| row.id.starts_with("waiting-"));
                let ids: Vec<_> = rows.map(|row| (row.id.clone(), row.unseen)).collect();
                (ws.shell.agents_waiting, ids)
            })
            .unwrap()
    };
    assert_eq!(look(&r, &mut vcx), (0, vec![]));
    tick(&r, &mut vcx, 1);
    answer(&mut r, &mut vcx, &json!([row("w:1", "waiting")]));
    let id = "waiting-local-work-w_3a1".to_owned();
    assert_eq!(look(&r, &mut vcx), (1, vec![(id.clone(), true)]));
    // Reading it in the bell does not make the question go away on the rail.
    r.win
        .update(&mut vcx, |ws, _, _| ws.mark_notifications_read(None, None))
        .unwrap();
    assert_eq!(look(&r, &mut vcx), (1, vec![(id.clone(), false)]));
    r.win
        .update(&mut vcx, |ws, w, cx| {
            ws.shell.active_nav = NavDestination::Library;
            assert!(ws.handle_notification_command(&format!("notif:activate:{id}"), w, cx));
            assert_eq!(ws.shell.active_nav, NavDestination::Chats, "from any page");
            let c = &cx.global::<Pcg>().0;
            assert!(
                c.tabs
                    .iter()
                    .any(|t| t.profile == "work" && t.owns_session("w:1"))
            );
        })
        .unwrap();
}

#[gpui::test]
fn a_question_asked_later_is_announced_and_one_from_before_is_not(cx: &mut TestAppContext) {
    use crate::workspace::sounds_glue::{PromptTracker, SEED_QUIET_MS, snapshot_live_client};
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    let (mut tracker, t0) = (PromptTracker::default(), r.t0);
    let mut said = |vcx: &VisualTestContext, at: u64| {
        let snap =
            vcx.read(|cx| snapshot_live_client(&cx.global::<Pcg>().0, true, &Default::default()));
        let now = t0 + Duration::from_millis(at);
        let new = tracker.observe_at(1, true, &snap.online_owners, snap.prompts, now);
        new.into_iter()
            .filter_map(|p| p.focus_session_id)
            .collect::<Vec<_>>()
    };
    let none: [String; 0] = [];
    assert_eq!(said(&vcx, 0), none);
    let late = 60_000 + SEED_QUIET_MS;
    tick(&r, &mut vcx, 1);
    answer(&mut r, &mut vcx, &json!([row("old", "waiting")]));
    assert_eq!(said(&vcx, 60_000), none, "it was there before");
    change(&r, &mut vcx, "work", 1, "new");
    tick(&r, &mut vcx, 30);
    let both = json!([row("old", "waiting"), row("new", "waiting")]);
    answer(&mut r, &mut vcx, &both);
    assert_eq!(said(&vcx, late), ["new"]);
    assert_eq!(said(&vcx, late + 1), none, "once");
}

#[gpui::test]
fn the_chat_list_and_a_tab_show_it_also_while_subagents_work(cx: &mut TestAppContext) {
    use crate::live_client::fleet_roster_fetch::hydrate::tab_owner_unread_dot;
    use crate::live_project::live_sidebar_hydrate::build_dot_map;
    use wings_protocol::core::subagents::LiveWorkEntry;
    use wings_protocol::core::types::Session;
    use wings_protocol::core::workspace::Tab;
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    let look = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let c = &mut g.0;
                c.sessions = vec![Session {
                    id: "p1".into(),
                    title: "Deploy".into(),
                    detail: String::new(),
                    active_at: 0.0,
                    busy: false,
                }];
                let entry = LiveWorkEntry {
                    subagents: 20,
                    ..Default::default()
                };
                let roster = c.profile_rosters.entry("default".into()).or_default();
                roster.entries.insert("p1".into(), entry);
                let dots = build_dot_map(c);
                let mut tab = Tab::new(9);
                tab.chat.stored = "p1".into();
                c.tabs.push(tab);
                let tab = c.tabs.last().unwrap();
                let dot = tab_owner_unread_dot(c, "local", tab, &dots, &mut None, false);
                c.tabs.pop();
                (dots["p1"], dot)
            })
        })
    };
    assert_eq!(look(&mut vcx).0, SessionDotState::Delegating);
    tick(&r, &mut vcx, 1);
    answer(&mut r, &mut vcx, &json!([row("p1", "waiting")]));
    let needs = SessionDotState::NeedsInput;
    assert_eq!(look(&mut vcx), (needs, needs));
}

#[gpui::test]
fn twenty_subagents_do_not_make_it_ask_more(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    tick(&r, &mut vcx, 1);
    let parent = json!([row("p1", "working")]);
    answer(&mut r, &mut vcx, &parent);
    let mut asked = Vec::new();
    for at in 0..60 {
        for child in 0..20 {
            let seq = 1 + at * 20 + child;
            change(&r, &mut vcx, "work", seq, &format!("child-{child}"));
        }
        tick(&r, &mut vcx, 10 + at);
        asked.extend(answer(&mut r, &mut vcx, &parent));
    }
    assert_eq!(asked.iter().filter(|a| *a == "work").count(), 12);
    assert!(asked.len() <= 12 + 3, "{asked:?}");
}

/// Answers what was asked about group chats, and returns the rooms.
fn answer_rooms(r: &mut Rig, vcx: &mut VisualTestContext, actions: &Value) -> Vec<String> {
    let calls = drain_rpcs(&mut r.rx).into_iter();
    let mut out = Vec::new();
    for (id, _, params) in calls.filter(|c| c.1 == "groups.state") {
        let room = params["room_id"].as_str().unwrap().to_owned();
        let result = json!({"room": {"room_id": room, "name": "Launch", "members": [],
            "authority_epoch": 1, "latest_seq": 0},
            "driver_status": {"running": true, "pending_actions": actions}});
        vcx.update(|_, cx| {
            let result = Ok(result);
            cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
        });
        out.push(room);
    }
    vcx.run_until_parked();
    out
}

#[gpui::test]
fn a_closed_group_chat_that_needs_the_user_is_shown_counted_and_opened(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let list = ["r1", "r2"].map(|id| GroupChatRow {
        key: format!("canonical:local:default:{id}"),
        room_id: id.into(),
        name: "Launch".into(),
        is_canonical: true,
        ..Default::default()
    });
    let put = list.to_vec();
    r.win
        .update(&mut vcx, |ws, _, _| ws.group_chats.sidebar.rooms = put)
        .unwrap();
    let state = |r: &Rig, vcx: &mut VisualTestContext| {
        r.win
            .update(vcx, |ws, _, _| {
                ws.sync_notifications(None);
                let rows = ws.group_chats.sidebar.rooms.iter();
                let needs = rows.filter(|r| r.live_state == GroupChatLiveState::NeedsYou);
                (needs.count(), ws.shell.agents_waiting)
            })
            .unwrap()
    };
    tick(&r, &mut vcx, 1);
    assert_eq!(answer_rooms(&mut r, &mut vcx, &json!([])), ["r1", "r2"]);
    tick(&r, &mut vcx, 600);
    assert!(
        answer_rooms(&mut r, &mut vcx, &json!([])).is_empty(),
        "idle asks nothing"
    );
    assert_eq!(state(&r, &mut vcx), (0, 0));
    vcx.update(|_, cx| {
        let params = json!({"type": "groups.changed", "payload": {"room_ids": ["r1"]}});
        let method = "event".to_owned();
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Notification { method, params }));
    });
    tick(&r, &mut vcx, 610);
    let retry =
        json!([{"kind": "retry", "member_id": "m", "task_id": "t", "execution_generation": 1}]);
    assert_eq!(answer_rooms(&mut r, &mut vcx, &retry), ["r1"]);
    tick(&r, &mut vcx, 611);
    assert_eq!(state(&r, &mut vcx), (1, 1));
    vcx.read(|cx| {
        use crate::workspace::sounds_glue::snapshot_live_client;
        let snap = snapshot_live_client(&cx.global::<Pcg>().0, true, &Default::default());
        let said = snap
            .prompts
            .iter()
            .filter_map(|p| p.focus_session_id.as_deref());
        assert_eq!(said.collect::<Vec<_>>(), ["group-chat:r1"]);
    });
    r.win
        .update(&mut vcx, |ws, w, cx| {
            ws.shell.active_nav = NavDestination::Library;
            let row = &ws.shell.notification_items[0];
            let command = format!("notif:activate:{}", row.id);
            assert!(ws.handle_notification_command(&command, w, cx));
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
            let open = ws.group_chats.active_room.as_ref().unwrap();
            assert_eq!(open.room_id, "r1");
        })
        .unwrap();
    assert_eq!(state(&r, &mut vcx).1, 0, "it is on screen");
}

/// With a chat of another machine in front, this machine's agents are still asked, and here.
#[gpui::test]
fn a_question_here_shows_while_another_machines_chat_is_in_front(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    let key = wings_protocol::remote_owner::encode("attention-far", "default");
    let account = Connection {
        url: "https://far.invalid".into(),
        ..Connection::default()
    };
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.open_remote_session(&key, account, "far"));
            assert_eq!(g.0.profile(), key);
        });
    });
    tick(&r, &mut vcx, 1);
    let waiting = json!([row("near", "waiting")]);
    assert_eq!(answer(&mut r, &mut vcx, &waiting), ["default", "work"]);
    assert_eq!(wants(&r, &vcx), Some(Attention::Input));
    vcx.update(|_, cx| assert_eq!(cx.global::<Pcg>().0.profile(), key, "still in front"));
}

/// A question in another machine's chat that is open here is told by its tab, not twice.
#[gpui::test]
fn an_open_chat_of_another_machine_is_counted_once(cx: &mut TestAppContext) {
    let (r, mut vcx) = rig(cx);
    let key = wings_protocol::remote_owner::encode("attention-once", "default");
    let asks = |chat: &str| {
        let signal = Signal {
            attention: Attention::Input,
            chat: chat.into(),
            title: "Deploy".into(),
            since: None,
        };
        ("default".to_owned(), signal)
    };
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let account = Connection {
                url: "https://far.invalid".into(),
                ..Connection::default()
            };
            assert!(g.0.open_remote_session(&key, account, "far"));
            let tab = g.0.selected;
            g.0.tabs[tab].chat.id = "run".into();
            assert!(g.0.hear_machine("attention-once", Some(vec![asks("far"), asks("other")])));
        });
    });
    let told = |ws: &mut WingsWorkspace,
                w: &mut gpui::Window,
                cx: &mut gpui::Context<'_, WingsWorkspace>| {
        ws.sync_from_client(w, cx);
        let all = ws.workspace.sidebar.waiting_chats.iter();
        let far = all.filter(|(agent, _)| *agent == key);
        far.map(|(_, s)| s.chat.clone()).collect::<Vec<_>>()
    };
    assert_eq!(r.win.update(&mut vcx, told).unwrap(), ["other"]);
}

#[gpui::test]
fn notification_tray_keeps_equal_chat_ids_on_distinct_agents_separate(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    know_work(&mut r, &mut vcx);
    let rows = r
        .win
        .update(&mut vcx, |ws, w, cx| {
            let signal = Signal {
                attention: Attention::Input,
                chat: "twin".into(),
                title: "Question".into(),
                since: None,
            };
            ws.workspace.sidebar.waiting_chats =
                vec![("default".into(), signal.clone()), ("work".into(), signal)];
            ws.shell.active_nav = NavDestination::Library;
            ws.open_notifications(Instant::now(), w, cx);
            ws.shell
                .notification_items
                .iter()
                .filter(|row| row.id.starts_with("waiting-"))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].id, rows[1].id);
    r.win
        .update(&mut vcx, |ws, _, _| {
            ws.mark_notifications_read(Some(&rows[0].id), None);
            assert!(
                ws.shell
                    .notification_items
                    .iter()
                    .any(|row| row.id == rows[1].id && row.unseen)
            );
            ws.shell.active_nav = NavDestination::Chats;
            ws.workspace.active_session_id = Some("twin".into());
            ws.sync_notifications(None);
            assert_eq!(ws.shell.agents_waiting, 1);
            ws.workspace.active_session_id = None;
            ws.shell.active_nav = NavDestination::Library;
            ws.sync_notifications(None);
        })
        .unwrap();
    vcx.run_until_parked();
    let work = rows
        .iter()
        .find(|row| row.title.eq_ignore_ascii_case("work"))
        .unwrap();
    let selector = format!("portal-notif-activate-{}", work.id);
    let button = vcx.debug_bounds(selector.leak()).expect("Open chat");
    vcx.simulate_click(button.center(), Default::default());
    vcx.run_until_parked();
    r.win
        .update(&mut vcx, |ws, _, cx| {
            let c = &cx.global::<Pcg>().0;
            assert!(
                c.tabs
                    .iter()
                    .any(|t| t.profile == "work" && t.owns_session("twin"))
            );
            assert!(
                !c.tabs
                    .iter()
                    .any(|t| t.profile == "default" && t.owns_session("twin"))
            );
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        })
        .unwrap();
}
