//! Two windows share Home's sidebar even when one shows a chat on another machine.
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::refetch_tests::harness::{drain_rpcs, synth_runtime};
use crate::workspace_actions::session_actions::project_crud::sidebar_projects::tests::{
    click, open_menu,
};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::remote_owner;

type Win = WindowHandle<WingsWorkspace>;
type Wire = UnboundedReceiver<Command>;

struct Pair {
    writer: Win,
    joiner: Win,
    home: Wire,
    peer: Wire,
}

fn open_peer(
    client: &mut wings_protocol::core::Client,
    home: &mut Wire,
    key: &str,
    url: &str,
) -> (u64, Wire) {
    assert!(client.open_remote_session(
        key,
        Connection {
            url: url.into(),
            ..Default::default()
        },
        "far"
    ));
    let (slot, mut peer) = std::iter::from_fn(|| home.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .unwrap();
    for event in [Event::Connecting(String::new()), Event::Connected] {
        client.event(Event::Agent {
            slot,
            event: Box::new(event),
        });
    }
    for (id, method, _) in drain_rpcs(&mut peer) {
        assert!(!method.starts_with("projects."));
        client.event(Event::Agent {
            slot,
            event: Box::new(Event::Result {
                id,
                result: Err("not available".into()),
            }),
        });
    }
    (slot, peer)
}

fn open(cx: &mut TestAppContext) -> Pair {
    install_test_guards();
    let (runtime, mut home, _events, _) = synth_runtime();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    let mut peer = cx.update(|cx| {
        register_globals(cx, opts.clone(), Some(runtime));
        let client = &mut cx.global_mut::<Pcg>().0;
        client.connect(Connection {
            url: "http://127.0.0.1:0".into(),
            ..Default::default()
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        let key = remote_owner::encode("tree-join", "default");
        open_peer(client, &mut home, &key, "http://localhost:0").1
    });
    let [writer, joiner] = [0, 1].map(|_| {
        cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts.clone(),
                cx,
            )
        })
    });
    for (tab, win) in [writer, joiner].into_iter().enumerate() {
        win.update(cx, |ws, w, cx| {
            assert!(cx.global_mut::<Pcg>().0.select_silent(tab));
            ws.shell.sidebar_open = true;
            ws.sync_from_client(w, cx);
            ws.live.multi_window_pinned = true;
        })
        .unwrap();
    }
    cx.run_until_parked();
    assert!(
        drain_rpcs(&mut peer)
            .iter()
            .all(|(_, m, _)| !m.starts_with("projects."))
    );
    Pair {
        writer,
        joiner,
        home,
        peer,
    }
}

fn tree(home: &mut Wire) -> u64 {
    let calls: Vec<_> = drain_rpcs(home)
        .into_iter()
        .filter(|(_, m, _)| m.starts_with("projects."))
        .collect();
    let [(id, method, params)] = calls.as_slice() else {
        panic!("expected one project read: {calls:?}")
    };
    assert_eq!(method, "projects.tree");
    assert_eq!(params, &json!({"profile":"default"}));
    *id
}

fn deliver(cx: &mut TestAppContext, id: u64, result: Result<Value, String>) {
    cx.update(|cx| cx.global_mut::<Pcg>().0.event(Event::Result { id, result }));
    cx.run_until_parked();
}

fn answer(cx: &mut TestAppContext, id: u64, active: &str) {
    let rows =
        ["river", "hill"].map(|key| json!({"id":key,"label":key,"isAuto":false,"sessionCount":2}));
    deliver(cx, id, Ok(json!({"projects":rows,"active_id":active})));
}

fn shown(win: Win, cx: &TestAppContext, active: &str) {
    win.read_with(cx, |ws, _| {
        let sidebar = &ws.workspace.sidebar;
        let rows: Vec<_> = sidebar.projects.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(rows, ["river", "hill"]);
        assert_eq!(
            sidebar.active_projects.get("default").map(String::as_str),
            Some(active)
        );
        assert_eq!(ws.active_project_id("default"), Some(active));
    })
    .unwrap();
}

#[gpui::test]
fn a_shared_tree_carries_selection_even_when_only_the_selection_changes(cx: &mut TestAppContext) {
    let mut pair = open(cx);
    let refresh = |cx: &mut TestAppContext| {
        pair.writer
            .update(cx, |ws, w, cx| {
                refresh_projects_tree(ws, "default", true, w, cx)
            })
            .unwrap();
    };
    answer(cx, tree(&mut pair.home), "hill");
    for win in [pair.writer, pair.joiner] {
        shown(win, cx, "hill");
    }
    refresh(cx);
    answer(cx, tree(&mut pair.home), "river");
    for win in [pair.writer, pair.joiner] {
        shown(win, cx, "river");
    }
    // The next explicit click in the joiner wins over a read already on the wire.
    refresh(cx);
    let held = tree(&mut pair.home);
    let mut view = VisualTestContext::from_window(pair.joiner.into(), cx);
    open_menu(&mut view, "sidebar-project-row-river");
    click(&mut view, "sidebar-project-ctx-clear-active");
    let calls = drain_rpcs(&mut pair.home);
    let [(id, method, params)] = calls.as_slice() else {
        panic!("expected one Home write: {calls:?}")
    };
    assert_eq!(method, "projects.set_active");
    assert_eq!(params, &json!({"profile":"default"}));
    deliver(cx, *id, Ok(json!({"active_id":null})));
    answer(cx, held, "hill");
    shown(pair.writer, cx, "hill");
    pair.joiner
        .read_with(cx, |ws, _| {
            assert!(!ws.workspace.sidebar.active_projects.contains_key("default"))
        })
        .unwrap();
    assert!(pair.home.is_empty() && pair.peer.is_empty());
}

#[gpui::test]
fn a_remote_pinned_survivor_repairs_the_abandoned_home_tree(cx: &mut TestAppContext) {
    let mut pair = open(cx);
    let held = tree(&mut pair.home);
    pair.writer.update(cx, |_, w, _| w.remove_window()).unwrap();
    answer(cx, held, "hill");
    let tick = |cx: &mut TestAppContext, visible| {
        pair.joiner
            .update(cx, |ws, w, cx| {
                assert!(remote_owner::is_remote(cx.global::<Pcg>().0.profile()));
                repair::tick_at(
                    ws,
                    visible,
                    Instant::now() + Duration::from_secs(10),
                    None,
                    w,
                    cx,
                );
            })
            .unwrap();
    };
    tick(cx, false);
    assert!(pair.home.is_empty());
    tick(cx, true);
    let retry = tree(&mut pair.home);
    deliver(cx, retry, Err("request timed out".into()));
    tick(cx, true);
    answer(cx, tree(&mut pair.home), "river");
    shown(pair.joiner, cx, "river");
    tick(cx, true);
    assert!(pair.home.is_empty() && pair.peer.is_empty());
}

#[gpui::test]
fn a_reopened_machine_does_not_inherit_the_previous_slots_reply(cx: &mut TestAppContext) {
    let mut pair = open(cx);
    answer(cx, tree(&mut pair.home), "hill");
    // Use a separate binding with no outstanding startup requests: a socket
    // still waiting for a roster cannot retire when its last tab closes.
    let key = remote_owner::encode("tree-reopen", "default");
    let (slot, mut peer) = cx.update(|cx| {
        open_peer(
            &mut cx.global_mut::<Pcg>().0,
            &mut pair.home,
            &key,
            "http://localhost:0",
        )
    });
    let remote_reply = |slot, id, active| Event::Agent {
        slot,
        event: Box::new(Event::Result {
            id,
            result: Ok(json!({"projects":[{"id":active,"label":active}],"active_id":active})),
        }),
    };
    let (new_slot, mut replacement) = pair
        .joiner
        .update(cx, |ws, w, cx| {
            refresh_projects_tree(ws, &key, true, w, cx);
            let old = tree(&mut peer);
            // Change the binding before the queued success reaches its reader.
            let fork = cx.update_global::<Pcg, _>(|g, _| {
                let c = &mut g.0;
                assert_eq!(c.workspace_slot(&key), Some(slot));
                c.event(remote_reply(slot, old, "retired"));
                c.close_confirmed(c.selected);
                assert!(c.workspace_slot(&key).is_none());
                let next = open_peer(c, &mut pair.home, &key, "http://127.0.0.1:1");
                assert_ne!(slot, next.0);
                next
            });
            refresh_projects_tree(ws, &key, true, w, cx);
            fork
        })
        .unwrap();
    cx.run_until_parked();
    let current = tree(&mut replacement);
    for win in [pair.writer, pair.joiner] {
        win.read_with(cx, |ws, _| {
            assert_eq!(ws.active_project_id(&key), None);
            assert!(!ws.live.cached_projects.contains_key(&key));
        })
        .unwrap();
    }
    cx.update(|cx| {
        cx.global_mut::<Pcg>()
            .0
            .event(remote_reply(new_slot, current, "replacement"))
    });
    cx.run_until_parked();
    for win in [pair.writer, pair.joiner] {
        win.read_with(cx, |ws, _| {
            assert_eq!(ws.active_project_id(&key), Some("replacement"))
        })
        .unwrap();
        shown(win, cx, "hill");
    }
}

#[gpui::test]
fn the_joiners_first_read_for_another_agent_is_not_a_home_edit(cx: &mut TestAppContext) {
    let mut pair = open(cx);
    let other = remote_owner::encode("tree-join", "default");
    pair.joiner
        .update(cx, |ws, w, cx| {
            refresh_projects_tree(ws, &other, true, w, cx)
        })
        .unwrap();
    let id = tree(&mut pair.peer);
    answer(cx, tree(&mut pair.home), "hill");
    shown(pair.writer, cx, "hill");
    shown(pair.joiner, cx, "hill");
    cx.update(|cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        client.event(Event::Agent {
            slot: client.workspace_slot(&other).unwrap(),
            event: Box::new(Event::Result {
                id,
                result: Ok(json!({"projects":[],"active_id":null})),
            }),
        });
    });
    cx.run_until_parked();
    shown(pair.joiner, cx, "hill");
    assert!(pair.home.is_empty() && pair.peer.is_empty());
}
