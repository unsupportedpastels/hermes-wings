//! Cold ordinary agent on the home gateway while another machine is in front.
use super::*;
use wings_protocol::api::Connection;
use wings_protocol::core::Client;
use wings_protocol::remote_owner;

const HOME: &str = "https://gw.example.invalid";
const FLEET: &str = "https://fleet.example.invalid";

fn fork(root: &mut Rx, url: &str, profile: &str) -> (u64, Rx) {
    let Command::Fork { slot, mut commands } = root.try_recv().expect("one new socket") else {
        panic!("expected fork");
    };
    let Command::Connect(c) = commands.try_recv().expect("one connect") else {
        panic!("expected connect");
    };
    assert_eq!((c.url.as_str(), c.profile.as_str()), (url, profile));
    assert!(commands.is_empty());
    (slot, commands)
}

fn connected(client: &mut Client, slot: u64) {
    for event in [Event::Connecting(String::new()), Event::Connected] {
        client.event(Event::Agent {
            slot,
            event: Box::new(event),
        });
    }
}

fn rpc(rx: &mut Rx, expected: &str, session: &str) -> (u64, Value) {
    let Command::Rpc { id, method, params } = rx.try_recv().expect("one session RPC") else {
        panic!("expected RPC");
    };
    assert_eq!(method, expected);
    assert_eq!(params["profile"], "ops");
    assert_eq!(params["session_id"], session);
    (id, params)
}

#[derive(PartialEq)]
enum Outcome {
    Open,
    Removed,
    Stale,
}

fn delayed(cx: &mut TestAppContext, outcome: Outcome) {
    crate::install_test_guards();
    let (win, mut cx, mut home) = window(cx);
    win.update(&mut cx, |ws, w, cx| {
        let pin = row("parent", "ops");
        let open =
            SessionMenuOwner::from_row(&pin).open_menu("parent", true, gpui::Point::default());
        ws.workspace.sidebar.pinned = vec![pin];
        ws.handle_sidebar_action(open, w, cx);
        // The isolated UI refuses unopened sessions. Pass the real captured target
        // to the production async entry point without disabling either OS guard.
        let target = crate::export_unopened_glue::take_branch(ws, "parent", cx).unwrap();
        assert_eq!(target.view, None);
        ws.dismiss_sidebar_menus();
        start_branch_unopened(ws, target.profile, target.session, w, cx);
    })
    .unwrap();
    let (id, params) = rpc(&mut home, "session.resume", "parent");
    assert_eq!(params["omit_messages"], true);
    let result = |id, value| Event::Result {
        id,
        result: Ok(value),
    };
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(result(
                id,
                json!({"session_id":"runtime-parent","subscription_id":"sub","revision":2}),
            ));
        })
    });
    cx.run_until_parked();
    let (id, params) = rpc(&mut home, "session.mutate", "runtime-parent");
    assert_eq!(params["operation"], "branch");
    let key = remote_owner::encode("branch-lab", "default");
    let (slot, view, mut fleet) = win
        .update(&mut cx, |ws, w, cx| {
            let front = cx.update_global::<Pcg, _>(|g, _| {
                let c = &mut g.0;
                if outcome == Outcome::Removed {
                    c.refresh_agents();
                    let Command::Rpc { id, method, .. } = home.try_recv().unwrap() else {
                        panic!("roster")
                    };
                    assert_eq!(method, "profiles.list");
                    c.event(result(id, json!({"profiles":[]})));
                    assert!(!c.agent_available("ops"));
                }
                let account = Connection {
                    url: FLEET.into(),
                    token: "fixture".into(),
                    ..Default::default()
                };
                assert!(c.open_remote_session(&key, account, "elsewhere"));
                let (slot, mut fleet) = fork(&mut home, FLEET, "default");
                connected(c, slot);
                let calls = sent(&mut fleet);
                assert_eq!(
                    calls
                        .iter()
                        .filter(|(_, m, _)| m == "session.resume")
                        .count(),
                    1
                );
                (slot, c.tabs[c.selected].view_id, fleet)
            });
            ws.sync_live_after(w, cx);
            assert_eq!(ws.workspace.active_profile, key);
            if outcome == Outcome::Stale {
                ws.live.connection_generation += 1;
            }
            front
        })
        .unwrap();
    cx.run_until_parked();
    for line in [&mut home, &mut fleet] {
        while let Ok(command) = line.try_recv() {
            let Command::Rpc { method, .. } = command else {
                panic!("unexpected socket change")
            };
            assert!(
                matches!(
                    method.as_str(),
                    "subagent.roster" | "projects.tree" | "inbox.list"
                ),
                "{method}"
            );
        }
    }
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(result(id, json!({"branched_session_id":"child"})));
        })
    });
    cx.run_until_parked();
    if outcome != Outcome::Stale {
        let (_, detach) = rpc(&mut home, "session.detach", "runtime-parent");
        assert_eq!(detach["subscription_id"], "sub");
    }
    if outcome == Outcome::Open {
        let (ops_slot, mut ops) = fork(&mut home, HOME, "ops");
        cx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| connected(&mut g.0, ops_slot)));
        cx.run_until_parked();
        let (id, _) = rpc(&mut ops, "session.resume", "child");
        assert!(ops.is_empty());
        let child =
            json!({"session_id":"runtime-child", "stored_session_id":"child", "messages":[]});
        cx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Agent {
                    slot: ops_slot,
                    event: Box::new(result(id, child)),
                });
            })
        });
        cx.run_until_parked();
        while let Ok(command) = ops.try_recv() {
            let Command::Rpc { method, .. } = command else {
                panic!("unexpected socket change")
            };
            assert!(
                !matches!(
                    method.as_str(),
                    "session.resume" | "session.list" | "session.mutate"
                ),
                "{method}"
            );
        }
    }
    assert!(home.is_empty() && fleet.is_empty());
    win.read_with(&cx, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.agent_slot(), slot);
        assert_eq!(c.profile(), key);
        assert_eq!(c.tabs[c.selected].view_id, view);
        assert_eq!(ws.workspace.active_profile, key);
        assert_eq!(draft_store::displayed_view_id(ws), Some(view));
        let children: Vec<_> = c
            .tabs
            .iter()
            .filter(|t| t.chat.stored == "child")
            .map(|t| (t.profile.as_str(), t.chat.id.as_str()))
            .collect();
        match outcome {
            Outcome::Open => assert_eq!(children, [("ops", "runtime-child")]),
            Outcome::Removed | Outcome::Stale => assert!(children.is_empty()),
        }
        if outcome == Outcome::Removed {
            assert_eq!(ws.shell.toasts.last().unwrap().title, "Branch failed");
        }
    })
    .unwrap();
}

#[gpui::test]
fn cold_child_dials_and_resumes_only_on_home(cx: &mut TestAppContext) {
    delayed(cx, Outcome::Open);
}

#[gpui::test]
fn unavailable_child_restores_the_fleet_slot(cx: &mut TestAppContext) {
    delayed(cx, Outcome::Removed);
}

#[gpui::test]
fn stale_mutation_leaves_both_machines_alone(cx: &mut TestAppContext) {
    delayed(cx, Outcome::Stale);
}
