//! Deterministic request-count and byte-volume tests proving `RELOAD-RULES.md`
//! Rules 1–10 and conditional-GET cache / cross-window sharing invariants.

#[path = "refetch_test_harness.rs"]
pub(crate) mod harness;
#[path = "refetch_repair_tests.rs"]
mod repair_tests;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, VisualTestContext};
use serde_json::json;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::mail::SessionsDelta;
use wings_protocol::core::subagents::{SubagentProgress, SubagentStatus};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest, WINGS_USER_AGENT};
use wings_webview::embed::PortalUpstream;

use super::sync;
use super::sync::flight::{FlightSlot, backoff_with_jitter};
use super::sync::rest::{
    apply_sessions_delta_with_http, drain_network_dirty_at, refresh_session_meta_with_http,
};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_project::live_project_glue::drain_dirty_changes_at;
use crate::subagent_glue::{on_sync, on_window_focus_at, tick_polls_at};
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};
use harness::{
    CountingProxy, MockGateway, drain_rpcs, reply_rpcs, scoped_sessions_changed, synth_runtime,
    wait_answered, wait_until,
};

#[gpui::test]
fn refetch_rules_and_1760_chat_metrics(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let gw = MockGateway::spawn_1760();
    let proxy = CountingProxy::start(gw.port);
    let conn = Connection {
        url: proxy.base_url.clone(),
        token: gw.token.clone(),
        profile: "agent-alpha".into(),
        ..Default::default()
    };
    let http = HttpProxyClient::new(conn.clone()).unwrap();
    let (h, mut wrx, _etx, _wake) = synth_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let w1 = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts.clone(), w, cx));
    let mut vcx = VisualTestContext::from_window(w1.into(), cx);
    let t0 = Instant::now();

    w1.update(&mut vcx, |ws, w, cx| {
        ws.connect_connection(conn.clone(), w, cx);
        let _ = drain_rpcs(&mut wrx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting("d".into()));
            g.0.event(Event::Notification {
                method: "event".into(),
                params: json!({"type": "gateway.ready", "payload": {"change_events": true}}),
            });
            g.0.event(Event::Connected);
        });
        ws.sync_from_client(w, cx);
        let init = drain_rpcs(&mut wrx);
        cx.update_global::<Pcg, _>(|g, _| reply_rpcs(&mut g.0, &init, false));
        ws.sync_from_client(w, cx);
        let _ = drain_rpcs(&mut wrx);
    })
    .unwrap();
    vcx.run_until_parked();

    // Rule 3: 200 then 304 on /api/sessions leaves sidebar_misses untouched & sends User-Agent.
    wait_until(&mut vcx, |vcx| !vcx.update(|_, cx| sync::is_reading(cx)));
    proxy.reset();
    let misses_before = w1
        .update(&mut vcx, |ws, w, cx| {
            refresh_session_meta_with_http(ws, &http, "agent-alpha", true, w, cx);
            ws.live.project_cache.stats.sidebar_misses
        })
        .unwrap();
    wait_answered(&mut vcx, &proxy, 1);
    let misses_after_200 = w1
        .read_with(&vcx, |ws, _| ws.live.project_cache.stats.sidebar_misses)
        .unwrap();
    assert!(misses_after_200 >= misses_before);
    w1.update(&mut vcx, |ws, w, cx| {
        refresh_session_meta_with_http(ws, &http, "agent-alpha", true, w, cx);
    })
    .unwrap();
    wait_answered(&mut vcx, &proxy, 2);
    let m304 = proxy.snapshot();
    assert_eq!(m304.statuses.get(&200).copied(), Some(1));
    assert_eq!(m304.statuses.get(&304).copied(), Some(1));
    assert_eq!(m304.saw_if_none_match, 1);
    assert_eq!(m304.user_agents[0], WINGS_USER_AGENT);
    let misses_after_304 = w1
        .read_with(&vcx, |ws, _| ws.live.project_cache.stats.sidebar_misses)
        .unwrap();
    assert_eq!(
        misses_after_304, misses_after_200,
        "304 must not rebuild sidebar"
    );

    // Rule 3: unchanged session.list RPC reply must also leave sidebar_misses untouched.
    w1.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.list(false));
        let rpcs = drain_rpcs(&mut wrx);
        cx.update_global::<Pcg, _>(|g, _| reply_rpcs(&mut g.0, &rpcs, false));
        ws.sync_from_client(w, cx);
    })
    .unwrap();
    assert_eq!(
        w1.read_with(&vcx, |ws, _| ws.live.project_cache.stats.sidebar_misses)
            .unwrap(),
        misses_after_304
    );

    // Rule 4: Idle 60s steady-state -> 0 roster/list/HTTP requests.
    proxy.reset();
    let mut idle_rpcs = 0usize;
    w1.update(&mut vcx, |ws, _, cx| {
        for sec in 1..=60 {
            let t = t0 + Duration::from_secs(sec);
            let _ = tick_polls_at(ws, true, t, sec as i64 * 1000, cx);
            let r = drain_rpcs(&mut wrx);
            idle_rpcs += r.len();
            cx.update_global::<Pcg, _>(|g, _| reply_rpcs(&mut g.0, &r, false));
        }
    })
    .unwrap();
    assert_eq!(idle_rpcs, 0, "idle 60s with push enabled must send 0 RPCs");
    assert_eq!(proxy.snapshot().total_reqs(), 0);

    // Rule 5: 10 focus events in 2s -> 0 RPCs; tab switch to idle chat -> 0 RPCs.
    w1.update(&mut vcx, |ws, w, cx| {
        for i in 0..10 {
            on_window_focus_at(
                ws,
                t0 + Duration::from_secs(70) + Duration::from_millis(i * 200),
                cx,
            );
        }
        assert!(drain_rpcs(&mut wrx).is_empty(), "focus must emit 0 RPCs");
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(tab) = g.0.tabs.first_mut() {
                tab.chat.id = "synth-chat-1752".into();
                tab.chat.stored = "synth-chat-1752".into();
                tab.chat.busy = false;
            }
        });
        on_sync(ws, w, cx);
        assert!(
            drain_rpcs(&mut wrx).is_empty(),
            "switching to idle chat must emit 0 subagent.list RPCs"
        );
    })
    .unwrap();

    // Rule 1 & 4: Hidden window queues dirty changes with 0 RPCs/HTTP until visible.
    proxy.reset();
    w1.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(scoped_sessions_changed(
                "agent-alpha",
                1,
                &["synth-chat-1746"],
                &[],
            ));
            g.0.event(Event::Notification {
                method: "event".into(),
                params: json!({"type": "projects.changed", "payload": {}}),
            });
        });
        drain_network_dirty_at(
            ws,
            false,
            false,
            t0 + Duration::from_secs(80),
            Some(&http),
            w,
            cx,
        );
        assert!(
            drain_rpcs(&mut wrx).is_empty(),
            "hidden window must emit 0 RPCs"
        );
        assert!(cx.global::<Pcg>().0.mail.dirty && cx.global::<Pcg>().0.mail.projects_dirty);
        cx.update_global::<Pcg, _>(|g, _| {
            let _ = g.0.take_projects_dirty();
        });
        drain_network_dirty_at(
            ws,
            false,
            true,
            t0 + Duration::from_secs(81),
            Some(&http),
            w,
            cx,
        );
        assert!(
            drain_rpcs(&mut wrx).is_empty(),
            "scoped push must emit 0 session.list RPCs"
        );
    })
    .unwrap();
    wait_answered(&mut vcx, &proxy, 1);
    let m_push = proxy.snapshot();
    assert_eq!(
        m_push.counts.get("/api/sessions/synth-chat-1746").copied(),
        Some(1)
    );
    assert_eq!(m_push.counts.get("/api/sessions").copied(), None);
    assert!(
        w1.read_with(&vcx, |_, cx| cx
            .global::<Pcg>()
            .0
            .has_session("synth-chat-1746"))
            .unwrap()
    );

    // The first frame that shows a chat reads its goal, loop, heartbeat, and background tasks, once.
    let first: Vec<_> = drain_rpcs(&mut wrx).into_iter().map(|r| r.1).collect();
    assert_eq!(first, ["session.control.read", "process.list"]);

    // Rule 1: deleted_ids removes row with 0 RPCs and 0 HTTP requests.
    proxy.reset();
    w1.update(&mut vcx, |ws, w, cx| {
        apply_sessions_delta_with_http(
            ws,
            "agent-alpha",
            SessionsDelta {
                deleted_ids: vec!["synth-chat-1746".into()],
                ..Default::default()
            },
            Some(http.clone()),
            w,
            cx,
        );
        assert!(drain_rpcs(&mut wrx).is_empty());
    })
    .unwrap();
    assert_eq!(proxy.snapshot().total_reqs(), 0);
    assert!(
        !w1.read_with(&vcx, |_, cx| cx
            .global::<Pcg>()
            .0
            .has_session("synth-chat-1746"))
            .unwrap()
    );

    // Rule 1: cron.changed triggers 0 projects.tree RPCs.
    w1.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Notification {
                method: "event".into(),
                params: json!({"type": "cron.changed", "payload": {}}),
            });
        });
        drain_dirty_changes_at(ws, false, t0 + Duration::from_secs(100), w, cx);
        assert!(drain_rpcs(&mut wrx).is_empty());
    })
    .unwrap();

    // Rule 1 & 5: 60s streaming turn (30 sessions.changed for active busy tab) -> 0 list RPCs, 0 HTTP!
    proxy.reset();
    let mut stream_rpcs = BTreeMap::<String, usize>::new();
    w1.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(tab) = g.0.tabs.first_mut() {
                tab.chat.id = "synth-chat-1758".into();
                tab.chat.stored = "synth-chat-1758".into();
                tab.chat.busy = true;
            }
        });
        for sec in (2..=60).step_by(2) {
            let t = t0 + Duration::from_secs(120 + sec);
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(scoped_sessions_changed(
                    "agent-alpha",
                    1 + sec / 2,
                    &["synth-chat-1758"],
                    &[],
                ));
            });
            drain_network_dirty_at(ws, false, true, t, Some(&http), w, cx);
            let r = drain_rpcs(&mut wrx);
            for (_, m, _) in &r {
                *stream_rpcs.entry(m.clone()).or_default() += 1;
            }
            cx.update_global::<Pcg, _>(|g, _| reply_rpcs(&mut g.0, &r, false));
        }
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(stream_rpcs.is_empty(), "got {stream_rpcs:?}");
    assert_eq!(proxy.snapshot().total_reqs(), 0);

    // Rule 7: backstop revalidation is deferred while the active chat is busy.
    w1.update(&mut vcx, |ws, w, cx| {
        assert!(!sync::revalidate_if_due_at(
            ws,
            true,
            t0 + Duration::from_secs(1000),
            Some(&http),
            w,
            cx
        ));
    })
    .unwrap();

    // Rule 4: 20 active subagents for 60s (expanded tail open) with push enabled + 30 child-ID events.
    proxy.reset();
    let mut sub_rpcs = BTreeMap::<String, usize>::new();
    w1.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(tab) = g.0.tabs.first_mut() {
                tab.chat.subagents = (0..20)
                    .map(|i| SubagentProgress {
                        id: format!("sa-{i:02}"),
                        parent_id: None,
                        goal: format!("g {i}"),
                        session_id: Some(format!("synth-sub-{i:02}")),
                        delegation_id: None,
                        model: None,
                        status: SubagentStatus::Running,
                        task_count: 20,
                        task_index: i,
                        started_at_ms: 1000,
                        updated_at_ms: 2000,
                        duration_ms: None,
                        summary: None,
                        current_tool: None,
                        stream: vec![],
                    })
                    .collect();
            }
        });
        ws.workspace.composer.status_drawer_open = true;
        ws.workspace.composer.subagents.expanded = true;
        ws.workspace.composer.subagents.selected_id = Some("sa-00".into());
        for sec in 1..=60 {
            let t = t0 + Duration::from_secs(200 + sec);
            if sec % 2 == 0 {
                let cid = format!("synth-sub-{:02}", (sec / 2) % 20);
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(scoped_sessions_changed(
                        "agent-alpha",
                        31 + sec / 2,
                        &[cid.as_str()],
                        &[],
                    ));
                });
                drain_network_dirty_at(ws, false, true, t, Some(&http), w, cx);
            }
            let _ = tick_polls_at(ws, true, t, (200 + sec) as i64 * 1000, cx);
            let r = drain_rpcs(&mut wrx);
            for (_, m, _) in &r {
                *sub_rpcs.entry(m.clone()).or_default() += 1;
            }
            cx.update_global::<Pcg, _>(|g, _| reply_rpcs(&mut g.0, &r, true));
        }
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(proxy.snapshot().total_reqs(), 0);
    assert_eq!(sub_rpcs.get("session.list").copied().unwrap_or(0), 0);
    assert!(sub_rpcs.get("subagent.roster").copied().unwrap_or(0) <= 2);
    assert!(sub_rpcs.get("subagent.list").copied().unwrap_or(0) <= 2);
    assert!(sub_rpcs.get("subagent.tail").copied().unwrap_or(0) <= 13);

    // Rule 2 & 6: two windows on same connection share reconnect sidecars (1 projects.tree, 1 roster).
    let w2 = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx2 = VisualTestContext::from_window(w2.into(), cx);
    w2.update(&mut vcx2, |ws, w, cx| {
        ws.connect_connection(conn.clone(), w, cx)
    })
    .unwrap();
    let _ = drain_rpcs(&mut wrx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting("re".into()));
            g.0.event(Event::Notification {
                method: "event".into(),
                params: json!({"type": "gateway.ready", "payload": {"change_events": true}}),
            });
            g.0.event(Event::Connected);
        });
    });
    w1.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    w2.update(&mut vcx2, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    let recon = drain_rpcs(&mut wrx);
    let tree_cnt = recon
        .iter()
        .filter(|(_, m, _)| m == "projects.tree")
        .count();
    let roster_cnt = recon
        .iter()
        .filter(|(_, m, _)| m == "subagent.roster")
        .count();
    assert_eq!(tree_cnt, 1);
    assert_eq!(roster_cnt, 1);

    // Rule 2: burst of 5 forced refresh calls -> 1 in-flight + 1 trailing (not 5).
    w1.update(&mut vcx, |ws, w, cx| {
        for _ in 0..5 {
            ws.refresh_profile_sidecars("agent-alpha", w, cx);
        }
    })
    .unwrap();
    assert!(drain_rpcs(&mut wrx).is_empty());
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| reply_rpcs(&mut g.0, &recon, false)));
    vcx.run_until_parked();
    let trailing = drain_rpcs(&mut wrx);
    assert_eq!(
        trailing
            .iter()
            .filter(|(_, m, _)| m == "projects.tree")
            .count(),
        1
    );
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| reply_rpcs(&mut g.0, &trailing, false)));
    vcx.run_until_parked();
    assert!(drain_rpcs(&mut wrx).is_empty());

    // Rule 8: backstop revalidation sends conditional GET (304 when unchanged, repairs when changed).
    proxy.reset();
    let t_seed = t0 + Duration::from_secs(500);
    w1.update(&mut vcx, |ws, w, cx| {
        assert!(!sync::revalidate_if_due_at(
            ws,
            true,
            t_seed,
            Some(&http),
            w,
            cx
        ));
        assert!(sync::revalidate_if_due_at(
            ws,
            true,
            t_seed + sync::SESSIONS_BACKSTOP_PUSH,
            Some(&http),
            w,
            cx
        ));
    })
    .unwrap();
    wait_answered(&mut vcx, &proxy, 1);
    assert_eq!(proxy.snapshot().statuses.get(&304).copied(), Some(1));
    assert_eq!(proxy.snapshot().total_bytes(), 0);

    // Mutate title on mock gateway without pushing WS event; next backstop gets 200 and repairs list.
    let mut patch = ProxyRequest {
        method: "PATCH".into(),
        path: "/api/sessions/synth-chat-1752".into(),
        query: Some("profile=agent-alpha".into()),
        content_type: Some("application/json".into()),
        body: br#"{"title":"Repaired From Other Device"}"#.to_vec(),
        ..Default::default()
    };
    let _ = http.forward(&patch);
    patch.method = "GET".into();
    proxy.reset();
    w1.update(&mut vcx, |ws, w, cx| {
        assert!(sync::revalidate_if_due_at(
            ws,
            true,
            t_seed + sync::SESSIONS_BACKSTOP_PUSH * 2,
            Some(&http),
            w,
            cx
        ));
    })
    .unwrap();
    wait_answered(&mut vcx, &proxy, 1);
    let repaired = drain_rpcs(&mut wrx);
    assert!(repaired.iter().any(|(_, m, _)| m == "session.list"));

    // Upstream set_connection clears cache on sign-out; webview passthrough sees raw 304.
    proxy.reset();
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(conn));
    let wv = up
        .api_request(
            "GET",
            "/api/sessions",
            Some("limit=100&profile=agent-alpha"),
            &[],
            &[],
        )
        .unwrap();
    assert_eq!(wv.status, 200);
    let etag = wv
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
        .unwrap()
        .1
        .clone();
    let wv304 = up
        .api_request(
            "GET",
            "/api/sessions",
            Some("limit=100&profile=agent-alpha"),
            &[("If-None-Match".into(), etag)],
            &[],
        )
        .unwrap();
    assert_eq!(wv304.status, 304);
    assert!(wv304.body.is_empty());
    wait_until(&mut vcx, |_| proxy.snapshot().total_reqs() >= 2);
    up.set_connection(None);
    proxy.reset();
    let _ = http.forward(&ProxyRequest {
        method: "GET".into(),
        path: "/api/sessions".into(),
        query: Some("limit=100&profile=agent-alpha".into()),
        ..Default::default()
    });
    wait_until(&mut vcx, |_| proxy.snapshot().total_reqs() >= 1);
    assert_eq!(
        proxy.snapshot().saw_if_none_match,
        0,
        "sign-out must clear conditional cache"
    );

    eprintln!(
        "AFTER_METRICS_1760: idle_rpcs={idle_rpcs} stream_rpcs={stream_rpcs:?} sub_rpcs={sub_rpcs:?} push_row_bytes={} recon_tree={tree_cnt} recon_roster={roster_cnt}",
        m_push.total_bytes()
    );
}

#[test]
fn flight_slot_enforces_single_inflight_one_trailing_and_jittered_backoff() {
    let mut slot = FlightSlot::default();
    let mut seq = 0;
    let t0 = Instant::now();
    let tok1 = slot.begin(&mut seq, true, t0).expect("first");
    assert!(slot.begin(&mut seq, true, t0).is_none());
    assert!(slot.begin(&mut seq, true, t0).is_none());
    let f1 = slot.finish(tok1, true, t0);
    assert!(f1.current && f1.rerun);
    let tok2 = slot.begin(&mut seq, true, t0).expect("trailing");
    let f2 = slot.finish(tok2, true, t0);
    assert!(f2.current && !f2.rerun);
    let mut err_slot = FlightSlot::default();
    let tok3 = err_slot.begin(&mut seq, false, t0).expect("first err");
    let _ = err_slot.begin(&mut seq, true, t0);
    let f3 = err_slot.finish(tok3, false, t0);
    assert!(f3.current && !f3.rerun);
    assert!(err_slot.begin(&mut seq, false, t0).is_none());
    assert!(
        err_slot
            .begin(&mut seq, false, t0 + Duration::from_secs(5))
            .is_some()
    );
    let d0 = backoff_with_jitter(0, Duration::from_secs(10), Duration::from_secs(300), 1);
    let d1 = backoff_with_jitter(0, Duration::from_secs(10), Duration::from_secs(300), 99);
    assert!((Duration::from_secs(8)..=Duration::from_secs(12)).contains(&d0));
    assert!((Duration::from_secs(8)..=Duration::from_secs(12)).contains(&d1));
    assert_ne!(d0, d1);
}
