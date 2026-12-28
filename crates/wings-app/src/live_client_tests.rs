//! Tests for `live_client::WingsWorkspace::receive_live_events` phase transitions
//! collapsed into a single drained batch.

use super::*;
use wings_protocol::api::Connection;
use wings_protocol::core::Phase;

fn projects_tree_profiles(cmds: &[Command]) -> Vec<String> {
    cmds.iter()
        .filter_map(|cmd| match cmd {
            Command::Rpc { method, params, .. } if method == "projects.tree" => {
                params["profile"].as_str().map(str::to_owned)
            }
            _ => None,
        })
        .collect()
}

fn change_notification(kind: &str) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({ "type": kind, "payload": {} }),
    }
}

#[gpui::test]
fn single_batch_online_connecting_online_runs_online_hooks(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (h, mut wire_rx, events_tx, _wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));

    let res = window.update(cx, |ws, window, cx| {
        let conn = Connection {
            url: "http://127.0.0.1:18644".into(),
            token: "synthetic-local-token".into(),
            ..Default::default()
        };
        ws.connect_connection(conn, window, cx);
        let _ = drain_commands(&mut wire_rx);

        events_tx.send(Event::Connecting("dialing".into())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        ws.receive_live_events(window, cx);
        assert_eq!(ws.live.last_phase, Some(Phase::Online));
        assert_eq!(ws.connection_mode, ConnectionMode::Connected);
        assert_eq!(ws.workspace.active_profile, "default");

        let profiles_id = drain_commands(&mut wire_rx)
            .into_iter()
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
                _ => None,
            })
            .expect("profiles.list RPC on initial online");

        // Seed caches and persist-online sentinel; verify a steady-state batch leaves them alone.
        let retry_at = Instant::now() + Duration::from_secs(60);
        ws.connect_card_expanded = true;
        ws.live.fetched_profiles.insert("stale".into());
        ws.live
            .cached_project_sessions
            .insert(("default".into(), "p1".into()), Vec::new());
        ws.live
            .fetched_project_sessions
            .insert(("default".into(), "p1".into()));
        ws.live.server_version_retry_at = Some(retry_at);

        // Steady-state batch keeps active voice capture/transcription untouched.
        ws.workspace.composer.voice_active = true;
        ws.workspace.composer.transcribing = true;
        events_tx
            .send(change_notification("session.title"))
            .unwrap();
        ws.receive_live_events(window, cx);
        assert!(ws.connect_card_expanded);
        assert!(ws.workspace.composer.voice_active);
        assert!(ws.workspace.composer.transcribing);
        assert!(ws.live.fetched_profiles.contains("default"));
        assert!(ws.live.fetched_profiles.contains("stale"));
        assert_eq!(ws.live.cached_project_sessions.len(), 1);
        assert_eq!(ws.live.fetched_project_sessions.len(), 1);
        assert_eq!(ws.live.server_version_retry_at, Some(retry_at));
        assert!(projects_tree_profiles(&drain_commands(&mut wire_rx)).is_empty());

        // Collapse Online -> Connecting (adopt "research") -> Online (+ dirty event) into 1 batch.
        let adopted = json!({
            "profiles": [{
                "name": "research",
                "display_name": "Research",
                "last_session": null,
                "canonical_session": null,
                "worker_session": null
            }]
        });
        events_tx
            .send(Event::Result {
                id: profiles_id,
                result: Ok(adopted),
            })
            .unwrap();
        events_tx
            .send(Event::Connecting("redialing".into()))
            .unwrap();
        events_tx.send(Event::Connected).unwrap();
        events_tx
            .send(change_notification("projects.changed"))
            .unwrap();
        ws.receive_live_events(window, cx);

        let cmds = drain_commands(&mut wire_rx);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, Command::Connect(cn) if cn.profile == "research")),
            "expected redial Command::Connect for adopted profile"
        );
        assert_eq!(projects_tree_profiles(&cmds), vec!["research"]);
        assert_eq!(ws.live.last_phase, Some(Phase::Online));
        assert_eq!(ws.connection_mode, ConnectionMode::Connected);
        assert_eq!(ws.workspace.active_profile, "research");
        assert_eq!(
            ws.secondary
                .upstream()
                .active_connection()
                .map(|c| c.profile),
            Some("research".into())
        );
        assert!(!ws.connect_card_expanded);
        assert!(!ws.live.fetched_profiles.contains("default"));
        assert!(!ws.live.fetched_profiles.contains("stale"));
        assert!(ws.live.fetched_profiles.contains("research"));
        assert!(!ws.live.cached_project_sessions.is_empty());
        assert!(ws.live.fetched_project_sessions.is_empty());
        assert!(ws.live.server_version_retry_at.is_none());

        // A subsequent steady-state batch must not repeat online hooks or sidecar fetches.
        ws.connect_card_expanded = true;
        events_tx
            .send(change_notification("session.title"))
            .unwrap();
        ws.receive_live_events(window, cx);
        assert!(ws.connect_card_expanded);
        assert!(projects_tree_profiles(&drain_commands(&mut wire_rx)).is_empty());

        crate::live_client::sync::clear_shared(cx);
        // Arm sidecar debounce on "research", then run same-profile redial -> Connecting -> Online.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.mail.projects_dirty = true);
        ws.receive_live_events(window, cx);
        assert_eq!(
            projects_tree_profiles(&drain_commands(&mut wire_rx)),
            vec!["research"]
        );
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.mail.projects_dirty = true);
        ws.receive_live_events(window, cx);
        assert!(projects_tree_profiles(&drain_commands(&mut wire_rx)).is_empty());

        let moved = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.redial_moved_profile(
                "research",
                "http://127.0.0.1:18645".into(),
                "synthetic-local-token-2".into(),
                false,
            )
        });
        assert!(moved);
        let _ = drain_commands(&mut wire_rx);
        ws.connect_card_expanded = true;
        ws.workspace.composer.voice_active = true;
        ws.workspace.composer.transcribing = true;
        ws.live.cached_avatar_assets.insert("missing".into(), None);
        ws.live.media_thumbs.mark_failed("thumb-fail".into());
        ws.live
            .fetched_project_sessions
            .insert(("research".into(), "p2".into()));
        events_tx.send(Event::Connecting("moved".into())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        ws.receive_live_events(window, cx);

        let moved_cmds = drain_commands(&mut wire_rx);
        assert_eq!(projects_tree_profiles(&moved_cmds), vec!["research"]);
        let active = ws
            .secondary
            .upstream()
            .active_connection()
            .expect("upstream connected after same-profile reconnect");
        assert_eq!(active.url, "http://127.0.0.1:18645");
        assert_eq!(active.token, "synthetic-local-token-2");
        assert_eq!(active.profile, "research");
        assert!(!ws.connect_card_expanded);
        assert!(!ws.workspace.composer.voice_active);
        assert!(!ws.workspace.composer.transcribing);
        // Connecting-only drop skips Setup/Lost-only cache teardown, but media thumbnails
        // are scoped per connection/identity so moving to a new URL/token clears them.
        assert!(ws.live.cached_avatar_assets.contains_key("missing"));
        assert!(!ws.live.media_thumbs.is_pending_or_known("thumb-fail"));
        assert!(ws.live.cached_project_sessions.is_empty());
        assert!(ws.live.fetched_project_sessions.is_empty());

        crate::live_client::sync::clear_shared(cx);
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.mail.projects_dirty = true);
        ws.receive_live_events(window, cx);
        assert_eq!(
            projects_tree_profiles(&drain_commands(&mut wire_rx)),
            vec!["research"]
        );

        // Ending a batch in Lost still runs disconnect teardown.
        events_tx
            .send(Event::Disconnected("closed".into()))
            .unwrap();
        ws.receive_live_events(window, cx);
        assert_eq!(ws.live.last_phase, Some(Phase::Lost));
        assert!(!ws.secondary.upstream().is_connected());

        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    });
    assert!(res.is_ok());
}

#[test]
fn merge_left_phase_ranks_setup_above_lost_above_connecting() {
    use crate::live_client::merge_left_phase;
    let fold = |seq: &[Phase]| seq.iter().copied().fold(None, merge_left_phase);
    assert_eq!(fold(&[Phase::Online, Phase::Online]), None);
    assert_eq!(
        fold(&[Phase::Online, Phase::Connecting, Phase::Online]),
        Some(Phase::Connecting)
    );
    assert_eq!(
        fold(&[
            Phase::Online,
            Phase::Connecting,
            Phase::Lost,
            Phase::Connecting
        ]),
        Some(Phase::Lost)
    );
    assert_eq!(
        fold(&[Phase::Online, Phase::Lost, Phase::Setup, Phase::Lost]),
        Some(Phase::Setup)
    );
    assert_eq!(
        fold(&[Phase::Setup, Phase::Connecting, Phase::Online]),
        Some(Phase::Setup)
    );
}

#[gpui::test]
fn collapsed_setup_or_lost_reentry_runs_teardown_and_cancels_voice(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (h, mut wire_rx, events_tx, _wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));

    let res = window.update(cx, |ws, window, cx| {
        let conn = Connection {
            url: "http://127.0.0.1:18646".into(),
            token: "synthetic-local-token".into(),
            ..Default::default()
        };
        ws.connect_connection(conn, window, cx);
        let _ = drain_commands(&mut wire_rx);
        events_tx.send(Event::Connecting("dialing".into())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        ws.receive_live_events(window, cx);
        let _ = drain_commands(&mut wire_rx);

        for left in [Phase::Lost, Phase::Setup] {
            ws.shell.active_nav = NavDestination::Settings;
            ws.live.navigate_to_chats_on_online = true;
            ws.live.cached_avatar_assets.insert("none".into(), None);
            ws.live
                .cached_avatar_assets
                .insert("ok".into(), Some("data:image/png;base64,AA==".into()));
            ws.live.media_thumbs.mark_failed("thumb-x".into());
            ws.workspace.composer.voice_active = true;
            ws.workspace.composer.transcribing = true;
            ws.connect_card_expanded = true;
            let k = ("default".into(), "p1".into());
            let l = &mut ws.live;
            l.cached_project_sessions.insert(k.clone(), Vec::new());
            l.fetched_project_sessions.insert(k);

            ws.record_collapsed_drop(left, true);
            assert_eq!(ws.live.last_phase, Some(left));
            assert_eq!(ws.connection_mode, ConnectionMode::Disconnected);
            ws.sync_from_client(window, cx);

            assert_eq!(ws.live.last_phase, Some(Phase::Online));
            assert_eq!(ws.connection_mode, ConnectionMode::Connected);
            assert!(!ws.workspace.composer.voice_active);
            assert!(!ws.workspace.composer.transcribing);
            assert!(!ws.live.navigate_to_chats_on_online);
            assert_eq!(ws.shell.active_nav, NavDestination::Settings);
            assert!(!ws.live.cached_avatar_assets.contains_key("none"));
            assert!(ws.live.cached_avatar_assets.contains_key("ok"));
            assert!(!ws.live.media_thumbs.is_pending_or_known("thumb-x"));
            assert!(!ws.connect_card_expanded);
            let l = &ws.live;
            let cleared = l.cached_project_sessions.is_empty();
            assert!(cleared == (left == Phase::Setup) && l.fetched_project_sessions.is_empty());
        }

        // Passing through Lost from Connecting still tears down; repeating Lost does not.
        ws.live.last_phase = Some(Phase::Connecting);
        ws.live.navigate_to_chats_on_online = true;
        ws.live.cached_avatar_assets.insert("none".into(), None);
        ws.record_collapsed_drop(Phase::Lost, true);
        assert!(!ws.live.navigate_to_chats_on_online);
        assert!(!ws.live.cached_avatar_assets.contains_key("none"));

        ws.live.last_phase = Some(Phase::Lost);
        ws.live.navigate_to_chats_on_online = true;
        ws.record_collapsed_drop(Phase::Lost, true);
        assert!(ws.live.navigate_to_chats_on_online);

        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    });
    assert!(res.is_ok());
}

#[gpui::test]
fn context_usage_panel_clears_on_disconnect_reconnect_profile_switch_and_notif(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let (h, mut wire_rx, events_tx, _wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let anchor = Some((120.0, 800.0));

    let res = window.update(cx, |ws, window, cx| {
        let conn = Connection {
            url: "http://127.0.0.1:18647".into(),
            token: "synthetic-local-token".into(),
            ..Default::default()
        };
        // Explicit connect/reconnect clears panel before dialing.
        ws.shell.context_usage_panel = anchor;
        ws.connect_connection(conn.clone(), window, cx);
        assert_eq!(ws.shell.context_usage_panel, None);
        let _ = drain_commands(&mut wire_rx);

        events_tx.send(Event::Connecting("dialing".into())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        ws.receive_live_events(window, cx);
        let _ = drain_commands(&mut wire_rx);

        // Make context-usage displayable so steady-state sync keeps the popover open.
        ws.shell.status_bar_open = true;
        ws.shell.hidden_items.remove("context-usage");
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            (chat.id, chat.stored) = ("s-panel".into(), "s-panel".into());
            chat.info(&json!({"usage": {"context_used": 1000, "context_max": 10_000}}));
        });
        ws.sync_from_client(window, cx);
        ws.shell.context_usage_panel = anchor;
        events_tx
            .send(change_notification("session.title"))
            .unwrap();
        ws.receive_live_events(window, cx);
        assert_eq!(ws.shell.context_usage_panel, anchor);

        // Opening notifications popover dismisses context_usage_panel.
        ws.open_notifications_with_prefs(None, cx);
        assert!(ws.shell.notifications_open);
        assert_eq!(ws.shell.context_usage_panel, None);
        ws.shell.notifications_open = false;

        // Profile switch while staying Online clears context_usage_panel.
        ws.shell.context_usage_panel = anchor;
        ws.workspace.active_profile = "other".into();
        ws.sync_from_client(window, cx);
        assert_eq!(ws.shell.context_usage_panel, None);

        // Collapsed Online -> Connecting -> Online reconnect clears context_usage_panel.
        let moved = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.redial_moved_profile(
                "default",
                "http://127.0.0.1:18648".into(),
                "synthetic-local-token-2".into(),
                false,
            )
        });
        assert!(moved);
        let _ = drain_commands(&mut wire_rx);
        ws.shell.context_usage_panel = anchor;
        events_tx.send(Event::Connecting("redial".into())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        ws.receive_live_events(window, cx);
        assert_eq!(ws.shell.context_usage_panel, None);

        // Direct collapsed-drop helpers clear context_usage_panel immediately.
        for left in [Phase::Connecting, Phase::Lost] {
            ws.live.last_phase = Some(Phase::Online);
            ws.shell.context_usage_panel = anchor;
            ws.record_collapsed_drop(left, true);
            assert_eq!(ws.shell.context_usage_panel, None);
        }
        ws.live.last_phase = Some(Phase::Online);
        ws.connection_mode = ConnectionMode::Connected;

        // Disconnect (Event::Disconnected -> Phase::Lost) clears context_usage_panel.
        ws.shell.context_usage_panel = anchor;
        events_tx
            .send(Event::Disconnected("closed".into()))
            .unwrap();
        ws.receive_live_events(window, cx);
        assert_eq!(ws.live.last_phase, Some(Phase::Lost));
        assert_eq!(ws.shell.context_usage_panel, None);

        // cancel_connect (finish_offline(false)) and disconnect (finish_offline(true)) clear it.
        ws.shell.context_usage_panel = anchor;
        ws.cancel_connect(cx);
        assert_eq!(ws.shell.context_usage_panel, None);

        ws.shell.context_usage_panel = anchor;
        ws.disconnect(cx);
        assert_eq!(ws.shell.context_usage_panel, None);

        // Also clear in Fixture mode where finish_offline(false) skips project_client_now.
        ws.connection_mode = ConnectionMode::Fixture;
        ws.shell.context_usage_panel = anchor;
        ws.cancel_connect(cx);
        assert_eq!(ws.shell.context_usage_panel, None);

        // Re-dialing from Disconnected clears it as well.
        ws.connection_mode = ConnectionMode::Disconnected;
        ws.shell.context_usage_panel = anchor;
        ws.connect_connection(conn, window, cx);
        assert_eq!(ws.shell.context_usage_panel, None);

        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    });
    assert!(res.is_ok());
}

fn find_rpc_id(cmds: &[Command], want_method: &str, key: &str, want_val: &str) -> u64 {
    let found = cmds.iter().find_map(|cmd| match cmd {
        Command::Rpc { id, method, params }
            if method == want_method && params[key].as_str() == Some(want_val) =>
        {
            Some(*id)
        }
        _ => None,
    });
    let Some(id) = found else {
        panic!("missing RPC {want_method} with {key}={want_val}");
    };
    id
}

#[gpui::test]
fn fresh_project_list_prunes_removed_caches_without_resetting_seq_and_blocks_stale_inserts(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let (h, mut wire_rx, events_tx, _wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));

    let k = |prof: &str, pid: &str| (prof.to_owned(), pid.to_owned());
    let proj = |id: &str, archived: bool| json!({"id": id, "name": id, "archived": archived});
    let send_ok = |id: u64, result: Value| {
        assert!(
            events_tx
                .send(Event::Result {
                    id,
                    result: Ok(result)
                })
                .is_ok()
        );
    };

    let seq1 = window
        .update(cx, |ws, window, cx| {
            let conn = Connection {
                url: "http://127.0.0.1:18649".into(),
                token: "synthetic-local-token".into(),
                ..Default::default()
            };
            ws.connect_connection(conn, window, cx);
            let _ = drain_commands(&mut wire_rx);
            assert!(events_tx.send(Event::Connecting("dialing".into())).is_ok());
            assert!(events_tx.send(Event::Connected).is_ok());
            ws.receive_live_events(window, cx);
            let seq = ws
                .live
                .projects_fetch_seq
                .get("default")
                .copied()
                .unwrap_or(0);
            assert!(seq >= 1);
            seq
        })
        .unwrap();

    let tree1 = find_rpc_id(
        &drain_commands(&mut wire_rx),
        "projects.tree",
        "profile",
        "default",
    );
    send_ok(
        tree1,
        json!({"projects": [proj("p-keep", false), proj("p-drop", false), proj("p-readd", false)]}),
    );
    window
        .update(cx, |ws, w, cx| ws.receive_live_events(w, cx))
        .unwrap();
    cx.run_until_parked();

    window
        .update(cx, |ws, w, cx| {
            for id in ["p-keep", "p-drop", "p-readd"] {
                ws.fetch_project_sessions("default", id, w, cx);
            }
        })
        .unwrap();
    let cmds1 = drain_commands(&mut wire_rx);
    let keep_rpc = find_rpc_id(&cmds1, "projects.project_sessions", "project_id", "p-keep");
    let stale_drop_rpc = find_rpc_id(&cmds1, "projects.project_sessions", "project_id", "p-drop");
    let stale_readd_rpc = find_rpc_id(&cmds1, "projects.project_sessions", "project_id", "p-readd");

    send_ok(
        keep_rpc,
        json!({"sessions": [{"id": "s-keep", "title": "Keep"}]}),
    );
    let (seq2, old_readd_req) = window
        .update(cx, |ws, window, cx| {
            ws.receive_live_events(window, cx);
            for (prof, pid, req) in [
                ("default", "p-gone", 9),
                ("default", "p-arch", 10),
                ("other", "p-drop", 11),
            ] {
                ws.live
                    .cached_project_sessions
                    .insert(k(prof, pid), Vec::new());
                ws.live.fetched_project_sessions.insert(k(prof, pid));
                ws.live.project_session_req.insert(k(prof, pid), req);
            }
            let old_req = ws.live.project_session_req[&k("default", "p-readd")];
            ws.refresh_profile_sidecars("default", window, cx);
            let next = ws
                .live
                .projects_fetch_seq
                .get("default")
                .copied()
                .unwrap_or(0);
            assert_eq!(next, seq1 + 1);
            (next, old_req)
        })
        .unwrap();
    cx.run_until_parked();

    let tree2 = find_rpc_id(
        &drain_commands(&mut wire_rx),
        "projects.tree",
        "profile",
        "default",
    );
    send_ok(
        tree2,
        json!({"projects": [proj("p-keep", false), proj("p-arch", true)]}),
    );
    window
        .update(cx, |ws, w, cx| ws.receive_live_events(w, cx))
        .unwrap();
    cx.run_until_parked();

    window
        .update(cx, |ws, _, _| {
            assert_eq!(ws.live.projects_fetch_seq.get("default"), Some(&seq2));
            assert!(
                ws.live
                    .cached_project_sessions
                    .contains_key(&k("default", "p-keep"))
            );
            assert!(
                ws.live
                    .fetched_project_sessions
                    .contains(&k("default", "p-keep"))
            );
            assert!(
                ws.live
                    .project_session_req
                    .contains_key(&k("default", "p-keep"))
            );
            for dead in ["p-drop", "p-readd", "p-gone", "p-arch"] {
                let dk = k("default", dead);
                assert!(!ws.live.cached_project_sessions.contains_key(&dk), "{dead}");
                assert!(!ws.live.fetched_project_sessions.contains(&dk), "{dead}");
                assert!(!ws.live.project_session_req.contains_key(&dk), "{dead}");
            }
            assert!(
                ws.live
                    .cached_project_sessions
                    .contains_key(&k("other", "p-drop"))
            );
            assert!(
                ws.live
                    .fetched_project_sessions
                    .contains(&k("other", "p-drop"))
            );
            assert_eq!(
                ws.live.project_session_req.get(&k("other", "p-drop")),
                Some(&11)
            );
        })
        .unwrap();

    // Stale reply for a removed project must not insert into `cached_project_sessions`.
    send_ok(
        stale_drop_rpc,
        json!({"sessions": [{"id": "s-stale-drop", "title": "Stale"}]}),
    );
    window
        .update(cx, |ws, w, cx| ws.receive_live_events(w, cx))
        .unwrap();
    cx.run_until_parked();
    window
        .read_with(cx, |ws, _| {
            assert!(
                !ws.live
                    .cached_project_sessions
                    .contains_key(&k("default", "p-drop"))
            );
        })
        .unwrap();

    // Re-adding `p-readd` issues a new fetch; the older in-flight reply must be ignored.
    window
        .update(cx, |ws, w, cx| {
            ws.refresh_profile_sidecars("default", w, cx)
        })
        .unwrap();
    let tree3 = find_rpc_id(
        &drain_commands(&mut wire_rx),
        "projects.tree",
        "profile",
        "default",
    );
    send_ok(
        tree3,
        json!({"projects": [proj("p-keep", false), proj("p-readd", false)]}),
    );
    window
        .update(cx, |ws, w, cx| ws.receive_live_events(w, cx))
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |ws, w, cx| {
            ws.fetch_project_sessions("default", "p-readd", w, cx)
        })
        .unwrap();
    let fresh_readd_rpc = find_rpc_id(
        &drain_commands(&mut wire_rx),
        "projects.project_sessions",
        "project_id",
        "p-readd",
    );

    send_ok(
        stale_readd_rpc,
        json!({"sessions": [{"id": "s-old", "title": "Old"}]}),
    );
    window
        .update(cx, |ws, w, cx| ws.receive_live_events(w, cx))
        .unwrap();
    cx.run_until_parked();
    window
        .read_with(cx, |ws, _| {
            assert!(ws.live.project_session_req[&k("default", "p-readd")] > old_readd_req);
            assert!(
                !ws.live
                    .cached_project_sessions
                    .contains_key(&k("default", "p-readd"))
            );
        })
        .unwrap();

    send_ok(
        fresh_readd_rpc,
        json!({"sessions": [{"id": "s-new", "title": "New"}]}),
    );
    window
        .update(cx, |ws, w, cx| ws.receive_live_events(w, cx))
        .unwrap();
    cx.run_until_parked();
    window
        .read_with(cx, |ws, _| {
            let rows = &ws.live.cached_project_sessions[&k("default", "p-readd")];
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, "s-new");
            assert_eq!(ws.live.projects_fetch_seq.get("default"), Some(&(seq2 + 1)));
        })
        .unwrap();

    // Bumping connection_generation blocks an in-flight `fetch_project_sessions` insert.
    window
        .update(cx, |ws, w, cx| {
            ws.live.cached_projects.insert(
                "default".into(),
                vec![serde_json::from_value(proj("p-gen", false)).unwrap()],
            );
            ws.fetch_project_sessions("default", "p-gen", w, cx);
            ws.live.connection_generation = ws.live.connection_generation.wrapping_add(1);
        })
        .unwrap();
    let stale_gen_rpc = find_rpc_id(
        &drain_commands(&mut wire_rx),
        "projects.project_sessions",
        "project_id",
        "p-gen",
    );
    send_ok(
        stale_gen_rpc,
        json!({"sessions": [{"id": "s-gen", "title": "Gen"}]}),
    );
    window
        .update(cx, |ws, w, cx| ws.receive_live_events(w, cx))
        .unwrap();
    cx.run_until_parked();
    window
        .read_with(cx, |ws, _| {
            assert!(
                !ws.live
                    .cached_project_sessions
                    .contains_key(&k("default", "p-gen"))
            );
        })
        .unwrap();

    cx.update(|cx| cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown()));
}

#[path = "live_client_allowance_tests.rs"]
mod allowance;
