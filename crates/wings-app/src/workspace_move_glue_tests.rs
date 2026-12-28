use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Chat, Client, Tab};
use wings_protocol::sidebar_model::SidebarSession;

type Rx = UnboundedReceiver<Command>;
type Win = WindowHandle<WingsWorkspace>;

fn setup(cx: &mut TestAppContext) -> (Win, VisualTestContext, Rx) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gateway.invalid".into(),
        profile: "atlas".into(),
        ..Default::default()
    });
    while rx.try_recv().is_ok() {}
    c.phase = Phase::Online;
    c.tabs[0].profile = "atlas".into();
    c.chat = Chat::snapshot(&json!({
        "session_id": "run", "stored_session_id": "saved", "subscription_id": "sub",
        "revision": 3, "execution_generation": 7, "messages": [],
    }));
    c.chat.cwd = Some("/srv/old".into());
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(c));
    });
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        let mut ws = WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx);
        let row = |id: &str| SidebarSession {
            id: id.into(),
            cwd: Some("/srv/old".into()),
            git_branch: Some("old".into()),
            ..Default::default()
        };
        for profile in ["atlas", "birch"] {
            let key = (profile.to_owned(), "p".to_owned());
            ws.live
                .cached_project_sessions
                .insert(key, vec![row("run"), row("cold")]);
        }
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            // Opening a chat reads its goal, loop and heartbeat once.
            Command::Rpc { method, .. } if method == "session.control.read" => None,
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

/// Asserts exactly one session write is on the wire and returns it.
fn only(rx: &mut Rx, method: &str) -> (u64, Value) {
    let mut all = rpcs(rx);
    assert_eq!(all.len(), 1, "{all:?}");
    let (id, got, params) = all.remove(0);
    assert_eq!(got, method);
    (id, params)
}

fn deliver(vcx: &mut VisualTestContext, id: u64, result: Result<Value, String>) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
    });
    vcx.run_until_parked();
}

fn change(win: Win, vcx: &mut VisualTestContext, cwd: &str) -> bool {
    win.update(vcx, |ws, w, cx| {
        let view = cx.global::<Pcg>().0.view_id;
        ws.change_session_cwd(view, cwd, w, cx)
    })
    .unwrap()
}

fn move_row(win: Win, vcx: &mut VisualTestContext, sid: &str, cwd: &str) -> bool {
    win.update(vcx, |ws, _, cx| {
        ws.move_session_workspace("atlas", sid, cwd, cx)
    })
    .unwrap()
}

fn toasts(win: Win, vcx: &mut VisualTestContext) -> Vec<(String, Option<String>)> {
    win.update(vcx, |ws, _, _| {
        std::mem::take(&mut ws.shell.toasts)
            .into_iter()
            .map(|t| (t.title, t.message))
            .collect()
    })
    .unwrap()
}

fn row(win: Win, vcx: &mut VisualTestContext, profile: &str, i: usize) -> (String, Option<String>) {
    win.update(vcx, |ws, _, _| {
        let key = (profile.to_owned(), "p".to_owned());
        let r = &ws.live.cached_project_sessions[&key][i];
        (r.cwd.clone().unwrap(), r.git_branch.clone())
    })
    .unwrap()
}

fn receipt(session: &str, revision: u64) -> Value {
    json!({"session_id": session, "operation": "workspace", "cwd": "/srv/new", "branch": "main",
        "git_repo_root": "/srv/new", "revision": revision, "execution_generation": 8})
}

#[gpui::test]
fn open_chat_moves_once_and_repaints_tab_status_bar_and_row(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    assert!(change(win, &mut vcx, "/srv/new"));
    // A second pick while the first is in flight sends nothing.
    assert!(!change(win, &mut vcx, "/srv/other"));
    let (id, p) = only(&mut rx, "session.mutate");
    assert_eq!(p["operation"], "workspace");
    assert_eq!(p["payload"], json!({"cwd": "/srv/new"}));
    assert_eq!(p["expected_revision"], 3);
    assert_eq!(p["expected_generation"], 7);
    deliver(&mut vcx, id, Ok(receipt("run", 4)));

    let after = rpcs(&mut rx);
    assert!(after.iter().any(|(_, m, _)| m == "projects.tree"));
    assert!(after.iter().all(|(_, m, _)| m != "session.mutate"));
    win.update(&mut vcx, |ws, _, cx| {
        let chat = &cx.global::<Pcg>().0.chat;
        assert_eq!(chat.cwd.as_deref(), Some("/srv/new"));
        assert_eq!(chat.branch.as_deref(), Some("main"));
        assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/srv/new"));
        assert_eq!(ws.shell.status_bar.branch.as_deref(), Some("main"));
    })
    .unwrap();
    let moved = ("/srv/new".to_owned(), Some("main".to_owned()));
    let old = ("/srv/old".to_owned(), Some("old".to_owned()));
    assert_eq!(row(win, &mut vcx, "atlas", 0), moved);
    assert_eq!(row(win, &mut vcx, "atlas", 1), old);
    assert_eq!(row(win, &mut vcx, "birch", 0), old);
    assert!(toasts(win, &mut vcx).is_empty());
    // The flight ended, so the next pick goes out on the new fence.
    assert!(change(win, &mut vcx, "/srv/next"));
    assert_eq!(only(&mut rx, "session.mutate").1["expected_revision"], 4);
}

#[gpui::test]
fn unopened_row_attaches_moves_and_detaches(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    assert!(move_row(win, &mut vcx, "cold", "/srv/new"));
    let (id, p) = only(&mut rx, "session.resume");
    assert_eq!(
        (&p["session_id"], &p["omit_messages"]),
        (&json!("cold"), &json!(true))
    );
    deliver(
        &mut vcx,
        id,
        Ok(
            json!({"session_id": "owner", "revision": 11, "execution_generation": 2,
            "subscription_id": "tmp"}),
        ),
    );
    let (id, p) = only(&mut rx, "session.mutate");
    assert_eq!(
        (&p["session_id"], &p["profile"]),
        (&json!("owner"), &json!("atlas"))
    );
    assert_eq!(p["expected_revision"], 11);
    assert_eq!(p["expected_generation"], 2);
    deliver(&mut vcx, id, Ok(receipt("owner", 12)));
    let after = rpcs(&mut rx);
    let detach = after.iter().find(|r| r.1 == "session.detach").unwrap();
    assert_eq!(detach.2["session_id"], "owner");
    assert_eq!(detach.2["subscription_id"], "tmp");
    assert_eq!(row(win, &mut vcx, "atlas", 1).0, "/srv/new");
    assert_eq!(row(win, &mut vcx, "atlas", 0).0, "/srv/old");
    vcx.update(|_, cx| {
        assert_eq!(cx.global::<Pcg>().0.chat.cwd.as_deref(), Some("/srv/old"));
    });
}

#[gpui::test]
fn refused_moves_detach_and_say_why(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    // A failed attach never reaches the mutation.
    assert!(move_row(win, &mut vcx, "cold", "/srv/new"));
    let (id, _) = only(&mut rx, "session.resume");
    deliver(&mut vcx, id, Err("not_found".into()));
    assert!(rpcs(&mut rx).is_empty());
    assert_eq!(toasts(win, &mut vcx)[0].0, s::SIDEBAR_PROJECTS_MOVE_FAILED);

    assert!(move_row(win, &mut vcx, "cold", "/srv/new"));
    let (id, _) = only(&mut rx, "session.resume");
    let fence = json!({"session_id": "cold", "revision": 1, "subscription_id": "tmp"});
    deliver(&mut vcx, id, Ok(fence));
    let (id, _) = only(&mut rx, "session.mutate");
    deliver(&mut vcx, id, Err("session_busy".into()));
    only(&mut rx, "session.detach");
    let busy = Some(s::SIDEBAR_PROJECTS_MOVE_BUSY.to_owned());
    assert_eq!(
        toasts(win, &mut vcx),
        [(s::SIDEBAR_PROJECTS_MOVE_FAILED.to_owned(), busy.clone())]
    );

    // A running open chat is refused locally, by either entry point.
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.chat.busy = true));
    assert!(!change(win, &mut vcx, "/srv/new"));
    assert!(!move_row(win, &mut vcx, "saved", "/srv/new"));
    let shown = toasts(win, &mut vcx);
    assert_eq!(
        shown[0],
        (s::DESKTOP_CWD_CHANGE_FAILED.to_owned(), busy.clone())
    );
    assert_eq!(shown[1], (s::SIDEBAR_PROJECTS_MOVE_FAILED.to_owned(), busy));
    assert!(rpcs(&mut rx).is_empty());
    assert_eq!(row(win, &mut vcx, "atlas", 0).0, "/srv/old");
}

#[gpui::test]
fn unknown_outcome_retries_with_the_same_request_id(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    // `saved` is the open chat's stored id: no temporary attach is needed.
    assert!(move_row(win, &mut vcx, "saved", "/srv/new"));
    let (id, first) = only(&mut rx, "session.mutate");
    let lost = "Gateway request timed out; outcome unknown";
    deliver(&mut vcx, id, Err(lost.into()));
    assert_eq!(toasts(win, &mut vcx)[0].1.as_deref(), Some(UNKNOWN));
    assert!(change(win, &mut vcx, "/srv/new"));
    let (id, again) = only(&mut rx, "session.mutate");
    assert_eq!(again, first);
    deliver(&mut vcx, id, Err("revision_conflict".into()));
    assert_eq!(toasts(win, &mut vcx)[0].1.as_deref(), Some(CHANGED));
    assert!(change(win, &mut vcx, "/srv/new"));
    let (id, fresh) = only(&mut rx, "session.mutate");
    assert_ne!(fresh["request_id"], first["request_id"]);
    // A receipt for another chat is never painted.
    deliver(&mut vcx, id, Ok(receipt("other", 9)));
    let shown = toasts(win, &mut vcx);
    assert_eq!(shown[0].1.as_deref(), Some(s::ERRORS_GENERIC_FAILURE));
    vcx.update(|_, cx| {
        assert_eq!(cx.global::<Pcg>().0.chat.cwd.as_deref(), Some("/srv/old"));
    });
}

#[gpui::test]
fn stale_offline_and_invalid_moves_do_nothing(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    assert!(!change(win, &mut vcx, "relative"));
    assert!(!move_row(win, &mut vcx, "a/b", "/srv/new"));
    assert!(!move_row(win, &mut vcx, "cold", "relative"));
    assert_eq!(toasts(win, &mut vcx).len(), 3);
    assert!(rpcs(&mut rx).is_empty());

    assert!(move_row(win, &mut vcx, "cold", "/srv/new"));
    let (id, _) = only(&mut rx, "session.resume");
    win.update(&mut vcx, |ws, _, _| ws.live.connection_generation += 1)
        .unwrap();
    let fence = json!({"session_id": "cold", "revision": 1, "subscription_id": "tmp"});
    deliver(&mut vcx, id, Ok(fence));
    assert!(rpcs(&mut rx).is_empty() && toasts(win, &mut vcx).is_empty());

    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost));
    assert!(!change(win, &mut vcx, "/srv/new"));
    assert!(!move_row(win, &mut vcx, "cold", "/srv/new"));
    assert!(rpcs(&mut rx).is_empty() && toasts(win, &mut vcx).is_empty());
}

fn snap_tab(view: u64, sid: &str, stored: &str, sub: &str, rev: u64) -> Tab {
    let mut t = Tab::new(view);
    t.profile = "atlas".into();
    t.chat = Chat::snapshot(&json!({
        "session_id": sid, "stored_session_id": stored, "subscription_id": sub,
        "revision": rev, "execution_generation": 5, "messages": [],
    }));
    t
}

fn init_atlas(cx: &mut TestAppContext, token: &str) -> Rx {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://gateway.invalid".into(),
            token: token.into(),
            profile: "atlas".into(),
            ..Default::default()
        });
        while rx.try_recv().is_ok() {}
        c.phase = Phase::Online;
        c.tabs[0].profile = "atlas".into();
        cx.set_global(Pcg(c));
    });
    rx
}

fn send_res(cx: &mut TestAppContext, id: u64, result: Result<Value, String>) {
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result })));
    cx.run_until_parked();
}

fn add_win(cx: &mut TestAppContext) -> Win {
    let opts = RuntimeOptions::default();
    cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        let mut ws = WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx);
        let row = |id: &str| SidebarSession {
            id: id.into(),
            cwd: Some("/srv/old".into()),
            git_branch: Some("old".into()),
            ..Default::default()
        };
        let key = ("atlas".into(), "p".into());
        ws.live
            .cached_project_sessions
            .insert(key, vec![row("run"), row("cold")]);
        ws
    })
}

fn fork_birch(cx: &mut TestAppContext, rx_a: &mut Rx, phase: Phase) -> (u64, usize, Rx) {
    let list_id = cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.refresh_agents());
        rpcs(rx_a)
            .into_iter()
            .find(|(_, m, _)| m == "profiles.list")
            .unwrap()
            .0
    });
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let entry = |name: &str| {
                json!({"name": name, "canonical_session": null, "worker_session": null, "last_session": null})
            };
            let profiles = json!({"profiles": [entry("atlas"), entry("birch")]});
            g.0.event(Event::Result {
                id: list_id,
                result: Ok(profiles),
            });
            assert!(g.0.new_agent_tab("birch"));
            g.0.phase = phase;
        });
    });
    let mut rx_b = std::iter::from_fn(|| rx_a.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { commands, .. } => Some(commands),
            _ => None,
        })
        .unwrap();
    while rx_b.try_recv().is_ok() {}
    let state = cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        (c.agent_slot(), c.selected)
    });
    (state.0, state.1, rx_b)
}

#[gpui::test]
fn pinned_window_stays_on_its_own_view_when_move_repaints(cx: &mut TestAppContext) {
    let mut rx = init_atlas(cx, "");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let (mut a, mut b) = (
                snap_tab(10, "sess-a", "sess-a", "sub-a", 2),
                snap_tab(20, "sess-b", "sess-b", "sub-b", 2),
            );
            (a.draft, a.chat.cwd) = ("draft-a".into(), Some("/workspace-A".into()));
            (b.draft, b.chat.cwd) = ("draft-b".into(), Some("/workspace-B".into()));
            g.0.tabs = vec![a, b];
            g.0.selected = 1;
        });
    });
    let win_b = cx.add_window(|w, cx| {
        let loaded = LoadedWorkspace::empty(None);
        let opts = RuntimeOptions::default();
        let mut ws = WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx);
        ws.sync_live_after(w, cx);
        ws.live.multi_window_pinned = true;
        ws
    });
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0));
    while rx.try_recv().is_ok() {}
    let sent = win_b
        .update(cx, |ws, w, cx| {
            ws.change_session_cwd(20, "/workspace-B-new", w, cx)
        })
        .unwrap();
    assert!(sent);
    let (id, _) = only(&mut rx, "session.mutate");
    assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 0);
    let mut done = receipt("sess-b", 3);
    done["cwd"] = json!("/workspace-B-new");
    send_res(cx, id, Ok(done));
    win_b
        .update(cx, |ws, _, cx| {
            ws.sync_live_draft(cx);
            assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(20));
            assert_eq!(displayed_view_id(ws), Some(20));
            assert_eq!(ws.workspace.composer.text, "draft-b");
            assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/workspace-B-new"));
        })
        .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].chat.cwd.as_deref(), Some("/workspace-A"));
        assert_eq!(c.tabs[1].chat.cwd.as_deref(), Some("/workspace-B-new"));
    });
}

#[gpui::test]
fn stored_move_stays_on_origin_slot_across_online_and_lost_agent_switch(cx: &mut TestAppContext) {
    let mut rx_a = init_atlas(cx, "tok");
    let win = add_win(cx);
    let move_cold = |cx: &mut TestAppContext, cwd: &str| {
        win.update(cx, |ws, _, cx| {
            ws.move_session_workspace("atlas", "cold", cwd, cx)
        })
        .unwrap()
    };
    let cursor = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let c = &cx.global::<Pcg>().0;
            (c.agent_slot(), c.selected)
        })
    };

    assert!(move_cold(cx, "/srv/new"));
    let (resume_id, _) = only(&mut rx_a, "session.resume");
    let (slot_b, sel_b, mut rx_b) = fork_birch(cx, &mut rx_a, Phase::Online);
    send_res(
        cx,
        resume_id,
        Ok(json!({"session_id": "cold", "revision": 1, "subscription_id": "tmp"})),
    );
    let (mutate_id, _) = only(&mut rx_a, "session.mutate");
    assert!(rpcs(&mut rx_b).is_empty() && cursor(cx) == (slot_b, sel_b));
    send_res(cx, mutate_id, Ok(receipt("cold", 2)));
    let after_a = rpcs(&mut rx_a);
    assert!(
        after_a
            .iter()
            .any(|(_, m, p)| m == "session.detach" && p["subscription_id"] == "tmp")
    );
    assert!(rpcs(&mut rx_b).is_empty() && cursor(cx) == (slot_b, sel_b));
    win.update(cx, |ws, _, _| {
        let key = ("atlas".to_owned(), "p".to_owned());
        assert_eq!(
            ws.live.cached_project_sessions[&key][1].cwd.as_deref(),
            Some("/srv/new")
        );
    })
    .unwrap();

    // Switching to disconnected agent B must not drop A's mutate or detach.
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(0))));
    assert!(move_cold(cx, "/srv/two"));
    let (resume_id, _) = only(&mut rx_a, "session.resume");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.select_silent(sel_b));
            g.0.phase = Phase::Lost;
        });
    });
    win.update(cx, |ws, _, _| {
        ws.connection_mode = ConnectionMode::Disconnected
    })
    .unwrap();
    send_res(
        cx,
        resume_id,
        Ok(json!({"session_id": "cold", "revision": 2, "subscription_id": "tmp2"})),
    );
    let (mutate_id, _) = only(&mut rx_a, "session.mutate");
    assert!(rpcs(&mut rx_b).is_empty());
    send_res(cx, mutate_id, Err("session_busy".into()));
    let (_, detach_p) = only(&mut rx_a, "session.detach");
    assert_eq!(detach_p["subscription_id"], "tmp2");
    assert!(rpcs(&mut rx_b).is_empty() && cursor(cx) == (slot_b, sel_b));
}

#[gpui::test]
fn detached_and_other_subscription_tabs_still_detach_temporary_attach(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    let reclaimed =
        json!({"type": "session.reclaimed", "session_id": "run", "subscription_id": "sub"});
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Notification {
                method: "event".into(),
                params: reclaimed,
            });
        });
    });
    let _ = rpcs(&mut rx);
    assert!(move_row(win, &mut vcx, "saved", "/srv/new"));
    let (id, _) = only(&mut rx, "session.resume");
    deliver(
        &mut vcx,
        id,
        Ok(json!({"session_id": "saved", "revision": 4, "subscription_id": "tmp-reclaimed"})),
    );
    let (id, _) = only(&mut rx, "session.mutate");
    deliver(&mut vcx, id, Err("session_busy".into()));
    assert_eq!(
        only(&mut rx, "session.detach").1["subscription_id"],
        "tmp-reclaimed"
    );

    // Different live subscription still detaches "tmp-other"; matching one suppresses detach.
    for (view, tmp_sub, tab_sub, expect_detach) in [
        (99, "tmp-other", "tab-sub", true),
        (100, "shared-sub", "shared-sub", false),
    ] {
        assert!(move_row(win, &mut vcx, "cold", "/srv/new"));
        let (id, _) = only(&mut rx, "session.resume");
        deliver(
            &mut vcx,
            id,
            Ok(json!({"session_id": "cold", "revision": 1, "subscription_id": tmp_sub})),
        );
        let (id, _) = only(&mut rx, "session.mutate");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs.push(snap_tab(view, "cold", "cold", tab_sub, 1))
            });
        });
        deliver(&mut vcx, id, Err("session_busy".into()));
        if expect_detach {
            assert_eq!(
                only(&mut rx, "session.detach").1["subscription_id"],
                tmp_sub
            );
        } else {
            assert!(rpcs(&mut rx).is_empty());
        }
        vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.tabs.pop()));
    }
}

#[gpui::test]
fn closing_origin_window_detaches_refreshes_survivor_and_releases_lock(cx: &mut TestAppContext) {
    let mut rx = init_atlas(cx, "");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs = vec![snap_tab(1, "run", "saved", "sub", 3)];
            g.0.tabs[0].chat.cwd = Some("/srv/old".into());
        });
    });
    let close = |win: Win, cx: &mut TestAppContext| {
        win.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
    };
    let try_row = |win: Win, cx: &mut TestAppContext, cwd: &str| {
        win.update(cx, |ws, _, cx| {
            ws.move_session_workspace("atlas", "cold", cwd, cx)
        })
        .unwrap()
    };

    // Stored move: close origin while mutate is in flight.
    let (win1, win2) = (add_win(cx), add_win(cx));
    win2.update(cx, |ws, _, cx| ws.project_client_now(cx))
        .unwrap();
    assert!(try_row(win1, cx, "/srv/new"));
    let (res_id, _) = only(&mut rx, "session.resume");
    send_res(
        cx,
        res_id,
        Ok(json!({"session_id": "cold", "revision": 1, "subscription_id": "tmp"})),
    );
    let (mut_id, _) = only(&mut rx, "session.mutate");
    close(win1, cx);
    assert!(!try_row(win2, cx, "/srv/new"));
    send_res(cx, mut_id, Ok(receipt("cold", 2)));
    let after = rpcs(&mut rx);
    assert!(
        after
            .iter()
            .any(|(_, m, p)| m == "session.detach" && p["subscription_id"] == "tmp")
    );
    win2.update(cx, |ws, _, _| {
        let key = ("atlas".to_owned(), "p".to_owned());
        assert_eq!(
            ws.live.cached_project_sessions[&key][1].cwd.as_deref(),
            Some("/srv/new")
        );
    })
    .unwrap();

    // Stored move: close origin while resume is in flight; error releases lock, success completes.
    assert!(try_row(win2, cx, "/srv/next"));
    let (res_id2, _) = only(&mut rx, "session.resume");
    let win3 = add_win(cx);
    close(win2, cx);
    send_res(cx, res_id2, Err("not_found".into()));
    assert!(try_row(win3, cx, "/srv/again"));
    let (res_id3, _) = only(&mut rx, "session.resume");
    let win_ok = add_win(cx);
    close(win3, cx);
    send_res(
        cx,
        res_id3,
        Ok(json!({"session_id": "cold", "revision": 2, "subscription_id": "tmp3"})),
    );
    let (mut_id3, _) = only(&mut rx, "session.mutate");
    send_res(cx, mut_id3, Ok(receipt("cold", 3)));
    assert!(
        rpcs(&mut rx)
            .iter()
            .any(|(_, m, p)| m == "session.detach" && p["subscription_id"] == "tmp3")
    );
    assert!(try_row(win_ok, cx, "/srv/final"));
    let _ = only(&mut rx, "session.resume");
    let win3 = win_ok;

    // Open move: close origin while mutate is in flight; survivor repaints and lock releases.
    let win4 = add_win(cx);
    win4.update(cx, |ws, _, cx| ws.project_client_now(cx))
        .unwrap();
    let sent = win3
        .update(cx, |ws, w, cx| {
            ws.change_session_cwd(1, "/srv/open-new", w, cx)
        })
        .unwrap();
    assert!(sent);
    let (open_id, _) = only(&mut rx, "session.mutate");
    close(win3, cx);
    let mut done = receipt("run", 4);
    done["cwd"] = json!("/srv/open-new");
    send_res(cx, open_id, Ok(done));
    let _ = rpcs(&mut rx);
    win4.update(cx, |ws, _, _| {
        assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/srv/open-new"));
    })
    .unwrap();
    let retry = win4
        .update(cx, |ws, w, cx| {
            ws.change_session_cwd(1, "/srv/open-next", w, cx)
        })
        .unwrap();
    assert!(retry);
    let _ = only(&mut rx, "session.mutate");
}

#[gpui::test]
fn moving_out_of_git_clears_status_bar_branch_for_moved_chat_only(cx: &mut TestAppContext) {
    let mut rx = init_atlas(cx, "");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let (mut t0, mut t1) = (
                snap_tab(10, "run", "saved", "sub-0", 3),
                snap_tab(20, "other", "other", "sub-1", 1),
            );
            (t0.chat.cwd, t0.chat.branch) = (Some("/srv/old".into()), Some("main".into()));
            (t1.chat.cwd, t1.chat.branch) = (Some("/srv/other".into()), Some("feat-other".into()));
            g.0.tabs = vec![t0, t1];
            g.0.selected = 0;
        });
    });
    let win_moved = add_win(cx);
    win_moved
        .update(cx, |ws, _, cx| {
            ws.live.cached_project_sessions.insert(
                ("atlas".into(), "p".into()),
                vec![SidebarSession {
                    id: "saved".into(),
                    cwd: Some("/srv/old".into()),
                    git_branch: Some("main".into()),
                    ..Default::default()
                }],
            );
            ws.project_client_now(cx);
            ws.live.multi_window_pinned = true;
        })
        .unwrap();
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.selected = 1));
    let win_other = add_win(cx);
    win_other
        .update(cx, |ws, _, cx| {
            ws.project_client_now(cx);
            ws.live.multi_window_pinned = true;
        })
        .unwrap();
    // Transiently clear t1's branch so win_other relies on the prev_branch fallback.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[1].chat.branch = None;
            g.0.selected = 0;
        });
    });
    let before = |win: Win, cx: &mut TestAppContext| {
        win.update(cx, |ws, _, _| ws.shell.status_bar.branch.clone())
            .unwrap()
    };
    assert_eq!(before(win_moved, cx).as_deref(), Some("main"));
    assert_eq!(before(win_other, cx).as_deref(), Some("feat-other"));
    let sent = win_moved
        .update(cx, |ws, w, cx| {
            ws.change_session_cwd(10, "/srv/nogit", w, cx)
        })
        .unwrap();
    assert!(sent);
    let (id, _) = only(&mut rx, "session.mutate");
    let mut done = receipt("run", 4);
    (done["cwd"], done["branch"]) = (json!("/srv/nogit"), Value::Null);
    send_res(cx, id, Ok(done));
    win_moved
        .update(cx, |ws, _, cx| {
            let key = ("atlas".to_owned(), "p".to_owned());
            assert_eq!(ws.shell.status_bar.cwd.as_deref(), Some("/srv/nogit"));
            assert_eq!(ws.shell.status_bar.branch, None);
            assert_eq!(ws.workspace.composer.branch_label, None);
            assert_eq!(ws.live.cached_project_sessions[&key][0].git_branch, None);
            ws.sync_status_bar(cx);
            ws.project_client_now(cx);
            assert_eq!(ws.shell.status_bar.branch, None);
        })
        .unwrap();
    let other_branch = win_other
        .update(cx, |ws, _, _| ws.shell.status_bar.branch.clone())
        .unwrap();
    assert_eq!(other_branch.as_deref(), Some("feat-other"));
}
