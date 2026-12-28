use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn fixture(profile: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        profile: profile.into(),
        url: "https://fixture.invalid".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.install_snapshot(&json!({"session_id":"run", "stored_session_id":"saved", "subscription_id":"live", "info":{"provider":"a","model":"same","usage":{"calls":1,"total":900000,"output":800000,"cache_hit_pct":0}}}),false);
    (c, rx)
}
fn frame(c: &mut Client, seq: u64, kind: &str, p: Value) {
    c.event(Event::Notification{method:"event".into(),params:json!({"type":kind,"session_id":"run","subscription_id":"live","profile":c.profile(),"payload":p,"seq":seq})});
}
fn rpc(rx: &mut UnboundedReceiver<Command>, method: &str, profile: &str) -> u64 {
    while let Ok(Command::Rpc {
        id,
        method: m,
        params,
    }) = rx.try_recv()
    {
        if m == method {
            assert_eq!(params["profile"], profile);
            if method == "session.context_breakdown" {
                assert_eq!(params, json!({"profile":profile,"session_id":"run"}));
            }
            return id;
        }
    }
    panic!("missing {method}")
}
fn reply(c: &mut Client, id: u64, v: Value) {
    c.event(Event::Result { id, result: Ok(v) });
}
#[test]
fn restored_then_turn_and_compaction() {
    let (mut c, mut rx) = fixture("work");
    let before = c.status_metrics();
    assert_eq!(before.context_used, None);
    assert_eq!(before.cache_hit_label, "0%");
    c.status_tick(true);
    assert!(c.idle());
    let id = rpc(&mut rx, "session.context_breakdown", "work");
    reply(
        &mut c,
        id,
        json!({"context_used":4200,"context_max":10000,"context_percent":42,"context_estimated":true}),
    );
    assert_eq!(c.status_metrics().context_label, "~4.2k/10k");
    frame(&mut c, 1, "message.start", json!({"turn_id":"first"}));
    assert!(c.status_metrics().context_bar.is_empty());
    frame(
        &mut c,
        2,
        "session.usage",
        json!({"last_prompt_tokens":7000,"context_length":10000,"prompt_tokens":5000,"cache_read_tokens":4000,"tokens_per_s":41.5}),
    );
    assert_eq!(c.status_metrics().context_label, "7k/10k");
    c.status_tick(true);
    assert!(rx.try_recv().is_err());
    frame(
        &mut c,
        3,
        "message.complete",
        json!({"usage":{"context_used":8000,"context_max":10000,"compressions":0}}),
    );
    c.status_tick(true);
    let old = rpc(&mut rx, "session.context_breakdown", "work");
    frame(
        &mut c,
        4,
        "session.usage",
        json!({"compression_count":1,"context_source":"local_estimate","last_prompt_tokens":1001,"context_length":10000,"prompt_cache_warm_until":0}),
    );
    reply(
        &mut c,
        old,
        json!({"context_used":8000,"context_max":10000}),
    );
    let m = c.status_metrics();
    assert_eq!(
        (m.context_used, m.compressions, m.context_estimated),
        (Some(1001), Some(1), true)
    );
    assert_eq!(m.prompt_cache_label, "Cache cold");
    c.status_tick(true);
    rpc(&mut rx, "session.context_breakdown", "work");
}

#[test]
fn desktop_reference_meters() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("desktop.json")).unwrap();
    for case in cases {
        let mut chat = Chat::default();
        chat.receive(&json!({"type":"session.usage","payload":case["payload"]}));
        let m = chat.metrics.metrics(false, 0.);
        assert_eq!(
            json!([
                m.context_bar,
                m.context_label,
                m.cache_hit_label,
                m.tps_label
            ]),
            case["meters"],
            "{case}"
        );
    }
}
#[test]
fn independent_streams_and_reconnect() {
    // Stock owns one profile per client. Deliberately collide every other ID.
    let (mut a, mut ar) = fixture("red");
    let (mut b, _br) = fixture("blue");
    for c in [&mut a, &mut b] {
        frame(c, 1, "message.start", json!({"turn_id":"turn"}));
        frame(
            c,
            2,
            "message.delta",
            json!({"turn_id":"turn","text":"part"}),
        );
        assert!(c.chat.stream.is_some());
    }
    frame(
        &mut a,
        3,
        "session.usage",
        json!({"provider":"a","model":"same","usage":{"context_used":900,"context_max":1000,"avg_tps":12}}),
    );
    frame(
        &mut b,
        3,
        "session.usage",
        json!({"last_prompt_tokens":1200,"context_length":99000,"tokens_per_s":73}),
    );
    for (profile, sub) in [("red", "live"), ("blue", "retired")] {
        b.event(Event::Notification{method:"event".into(),params:json!({"profile":profile,"type":"session.usage","seq":4,"subscription_id":sub,"session_id":"run","payload":{"last_prompt_tokens":999,"context_length":1000}})});
    }
    assert_eq!(a.status_metrics().context_label, "900/1k");
    assert_eq!(b.status_metrics().context_label, "1.2k/99k");
    while ar.try_recv().is_ok() {}
    a.event(Event::Disconnected("Gateway stopped responding".into()));
    assert!(a.status_metrics().context_label.is_empty());
    a.reconnect();
    a.event(Event::Connecting(String::new()));
    a.event(Event::Connected);

    assert!(matches!(ar.try_recv(), Ok(Command::Connect(_))));
    let id = rpc(&mut ar, "session.resume", "red");
    reply(
        &mut a,
        id,
        json!({"session_id":"run","stored_session_id":"saved","subscription_id":"new","running":true,"info":{"model":"same","provider":"a","usage":{"context_used":505,"context_max":8000}}}),
    );
    assert_eq!(a.status_metrics().context_label, "505/8k");
    assert_eq!(a.status_metrics().tps_label, "");
    assert_eq!(b.status_metrics().tps_label, "73 t/s");
}
#[test]
fn focus_and_same_name_provider_switch() {
    let (mut c, mut rx) = fixture("work");
    c.status_tick(true);
    let id = rpc(&mut rx, "session.context_breakdown", "work");
    frame(
        &mut c,
        1,
        "session.updated",
        json!({"operation":"model","model":"same","provider":"b","revision":4}),
    );
    reply(
        &mut c,
        id,
        json!({"model":"same","context_used":123,"context_max":777}),
    );
    frame(
        &mut c,
        2,
        "session.usage",
        json!({"model":"same","provider":"a","usage":{"context_used":4,"context_max":999}}),
    );
    assert!(c.status_metrics().context_label.is_empty());
    frame(
        &mut c,
        3,
        "session.usage",
        json!({"usage":{"context_used":0,"context_max":123456,"avg_tps":17.6}}),
    );
    let view = c.view_id;
    c.new_tab();
    assert!(c.status_metrics().context_label.is_empty());
    c.install_snapshot(&json!({"session_id":"two","running":true,"info":{"model":"same","provider":"b","usage":{"context_used":15,"context_max":99}}}),false);
    frame(&mut c, 4, "message.start", json!({"turn_id":"x"}));
    frame(
        &mut c,
        5,
        "session.usage",
        json!({"usage":{"avg_tps":41.5}}),
    );
    assert_eq!(c.status_metrics().context_label, "15/99");
    assert_eq!(c.status_metrics_for(view).context_label, "0/123.5k");
    assert_eq!(c.status_metrics_for(view).tps_label, "42 t/s");
    frame(&mut c, 6, "session.updated", json!({"operation":"reset"}));
    assert!(c.status_metrics_for(view).context_label.is_empty());
    assert!(c.status_metrics_for(view).tps_label.is_empty());
}
#[test]
fn bounded_idle_retry_and_agentless_categories() {
    let (mut c, mut rx) = fixture("work");
    c.status_tick(false);
    rpc(&mut rx, "model.options", "work");
    rpc(&mut rx, "config.get", "work");
    assert!(rx.try_recv().is_err());
    c.status_tick(true);
    for seconds in [1, 4, 12, 0] {
        let id = rpc(&mut rx, "session.context_breakdown", "work");
        if seconds == 4 {
            c.event(Event::Result {
                id,
                result: Err("not ready".into()),
            });
        } else {
            reply(&mut c, id, json!({"context_max":0,"categories":[]}));
        }
        assert!(c.error.is_empty());
        if seconds > 0 {
            let due = c.chat.metrics.idle.retry.unwrap();
            assert!(due <= Instant::now() + Duration::from_secs(seconds));
            c.tick_at(true, due - Duration::from_millis(1));
            assert!(rx.try_recv().is_err());
            c.tick_at(true, due);
        }
    }
    c.tick_at(true, Instant::now() + Duration::from_secs(30));
    assert!(!c.status_metrics().loading);
    assert!(rx.try_recv().is_err());
    frame(
        &mut c,
        10,
        "session.updated",
        json!({"operation":"compress","usage":{"context_used":412,"context_max":1024}}),
    );
    c.status_tick(true);
    let id = rpc(&mut rx, "session.context_breakdown", "work");
    reply(
        &mut c,
        id,
        json!({"context_max":0,"context_used":0,"categories":[{"id":"tools","label":"Tools","color":"red","tokens":97}]}),
    );
    assert_eq!(c.status_metrics().context_used, Some(412));
    assert_eq!(c.status_metrics().categories[0].tokens, 97);
}
#[test]
fn prompt_cache_and_window_plan() {
    let mut s = Status::default();
    let m = Model::default();
    s.catalog(&json!({"providers":[{"slug":"nous","plan_usage":{"kind":"usage_window","gauges":[{"label":"day","left_fraction":0.6},{"label":"month","left_fraction":0.0,"resets_at_ms":9999}]}}]}));
    assert_eq!(
        s.metrics(false, 1.).plan_label.as_deref(),
        Some("Month 100%")
    );
    s.merge(
        &json!({"usage":{"plan_gauge":{"id":"day","used_bp":38},"cache_warm_until":3901}}),
        &m,
        true,
    );
    s.merge(&json!({"active_subagents":1}), &m, true);
    let v = s.metrics(false, 1.);
    assert_eq!(v.prompt_cache_label, "Cache live · 1h 5m");
    assert_eq!(v.plan_label.as_deref(), Some("Today <1%"));
    s.merge(&json!({"usage":{"calls":3}}), &m, true);
    assert!(s.metrics(false, 11.).plan_label.is_none());
    assert_eq!(s.metrics(false, 11.).cache_warm_until, None);
    assert_eq!(elapsed(3701), "1:01:41");
}

#[test]
fn route_allowance_live_stale_unavailable_and_exclusions() {
    use allowance::*;
    let now_ms: u64 = 1_750_000_000_000;

    // 1. Nous usage_window live gauges (expired gauge dropped).
    let nous = json!({
        "provider": "nous",
        "providers": [{
            "slug": "nous",
            "name": "Nous",
            "is_current": true,
            "plan_usage": {
                "kind": "usage_window",
                "gauges": [
                    {"label": "day", "left_fraction": 0.38, "resets_at_ms": now_ms + 4 * 3_600_000},
                    {"label": "week", "left_fraction": 0.995, "resets_at_ms": now_ms + 3 * 86_400_000 + 2 * 3_600_000},
                    {"label": "month", "left_fraction": 0.2, "resets_at_ms": now_ms - 1000}
                ]
            }
        }]
    });
    let a = parse_route_allowance(&nous, now_ms).expect("nous allowance");
    assert_eq!(a.provider, "Nous");
    match a.state {
        RouteAllowanceState::Live { windows } => {
            assert_eq!(windows.len(), 2);
            assert_eq!(
                gauge_title(&windows[0].id, windows[0].title.as_deref()),
                "Today"
            );
            assert_eq!(format_percent_used(windows[0].used_fraction), "62%");
            assert_eq!(
                format_resets_in(windows[0].resets_at_ms, now_ms).as_deref(),
                Some("4h")
            );
            assert_eq!(
                gauge_title(&windows[1].id, windows[1].title.as_deref()),
                "Week"
            );
            assert_eq!(format_percent_used(windows[1].used_fraction), "<1%");
            assert_eq!(
                format_resets_in(windows[1].resets_at_ms, now_ms).as_deref(),
                Some("3d 2h")
            );
        }
        other => panic!("expected Live, got {other:?}"),
    }

    // 2. Provider usage.unavailable.
    let unavail = json!({
        "provider": "anthropic",
        "providers": [{
            "slug": "anthropic",
            "name": "Anthropic",
            "usage": { "unavailable": true }
        }]
    });
    let a = parse_route_allowance(&unavail, now_ms).expect("unavailable allowance");
    assert_eq!(a.state, RouteAllowanceState::Unavailable);

    // 3. Provider usage.last_known (stale throttled).
    let stale_throttled = json!({
        "provider": "openai-codex",
        "providers": [{
            "slug": "openai-codex",
            "name": "OpenAI Codex",
            "usage": {
                "windows": [],
                "last_known": {
                    "as_of": "2025-06-15T17:15:00Z",
                    "expires_at": "2025-06-15T18:30:00Z",
                    "retry_at": "2025-06-15T17:25:00Z",
                    "reason": "throttled",
                    "windows": [
                        {"label": "5-hour", "used_percent": 47.0, "resets_at": "2025-06-15T20:20:00Z"}
                    ]
                }
            }
        }]
    });
    let stale_now_ms = time::OffsetDateTime::parse(
        "2025-06-15T17:20:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap()
    .unix_timestamp_nanos() as u64
        / 1_000_000;
    let a = parse_route_allowance(&stale_throttled, stale_now_ms).expect("stale allowance");
    match a.state {
        RouteAllowanceState::Stale {
            windows,
            as_of_ms,
            retry_at_ms,
            reason,
            ..
        } => {
            assert_eq!(windows.len(), 1);
            assert_eq!(reason, StaleReason::Throttled);
            let note = stale_allowance_note(as_of_ms, retry_at_ms, reason, stale_now_ms);
            assert_eq!(
                note,
                "Last read 5 min. ago, not live. Usage reads are rate limited (next try in 5 min.)"
            );
        }
        other => panic!("expected Stale, got {other:?}"),
    }

    // 4. Multi-account pool and user-defined providers return None.
    let pool = json!({
        "provider": "anthropic",
        "providers": [{
            "slug": "anthropic",
            "usage": { "accounts": [{"id": "a"}], "windows": [{"label": "day", "used_percent": 50}] }
        }]
    });
    assert!(parse_route_allowance(&pool, now_ms).is_none());
    let custom = json!({
        "provider": "custom",
        "providers": [{
            "slug": "custom",
            "is_user_defined": true,
            "usage": { "windows": [{"label": "day", "used_percent": 50}] }
        }]
    });
    assert!(parse_route_allowance(&custom, now_ms).is_none());

    // 5. Missing options.provider selects the unique `is_current: true` provider (lib/route-allowance.ts:43),
    //    never falling back to the tab's model provider.
    let no_provider = json!({
        "providers": [
            {
                "slug": "nous",
                "name": "Nous",
                "is_current": false,
                "plan_usage": {
                    "kind": "usage_window",
                    "gauges": [{"label": "day", "left_fraction": 0.5}]
                }
            },
            {
                "slug": "anthropic",
                "name": "Anthropic",
                "is_current": true,
                "usage": {
                    "windows": [{"label": "5-hour", "used_percent": 25.0}]
                }
            }
        ]
    });
    let a = parse_route_allowance(&no_provider, now_ms).expect("is_current allowance");
    assert_eq!(a.provider, "Anthropic");
    // Even if a tab has model.provider = "nous", Status::metrics picks `is_current: true` ("Anthropic").
    let mut st = Status::default();
    st.catalog(&no_provider);
    let m = st.metrics(false, (now_ms / 1000) as f64);
    assert_eq!(m.route_allowance.unwrap().provider, "Anthropic");
}

#[test]
fn status_active_subagents_decrements_and_clears_on_full_snapshot() {
    let (mut c, _rx) = fixture("default");
    let m = Model {
        provider: "a".into(),
        model: "same".into(),
    };
    c.chat.metrics.merge(
        &json!({"usage": {"calls": 1, "active_subagents": 2}}),
        &m,
        true,
    );
    // Without tracked subagent entries, falls back to usage counter.
    assert_eq!(c.status_metrics().active_subagents, Some(2));
    // Partial tick without `calls` preserves `active_subagents`.
    c.chat
        .metrics
        .merge(&json!({"prompt_cache_warm_until": 0.0}), &m, true);
    assert_eq!(c.status_metrics().active_subagents, Some(2));

    let sub1 = json!({"subagent_id": "sub-1", "goal": "one", "status": "running"});
    let sub2 = json!({"subagent_id": "sub-2", "goal": "two", "status": "running"});
    {
        let chat = &mut c.tabs[c.selected].chat;
        crate::core::subagents::upsert_subagent(
            &mut chat.subagents,
            &chat.retired_subagents,
            &sub1,
            true,
            "subagent.start",
        );
        crate::core::subagents::upsert_subagent(
            &mut chat.subagents,
            &chat.retired_subagents,
            &sub2,
            true,
            "subagent.start",
        );
    }
    assert_eq!(c.status_metrics().active_subagents, Some(2));

    let done1 = json!({"subagent_id": "sub-1", "status": "completed"});
    {
        let chat = &mut c.tabs[c.selected].chat;
        crate::core::subagents::upsert_subagent(
            &mut chat.subagents,
            &chat.retired_subagents,
            &done1,
            false,
            "subagent.complete",
        );
    }
    assert_eq!(c.status_metrics().active_subagents, Some(1));

    let done2 = json!({"subagent_id": "sub-2", "status": "completed"});
    {
        let chat = &mut c.tabs[c.selected].chat;
        crate::core::subagents::upsert_subagent(
            &mut chat.subagents,
            &chat.retired_subagents,
            &done2,
            false,
            "subagent.complete",
        );
    }
    assert_eq!(c.status_metrics().active_subagents, Some(0));

    {
        let chat = &mut c.tabs[c.selected].chat;
        crate::core::subagents::prune_finished_subagents(
            &mut chat.subagents,
            &mut chat.retired_subagents,
        );
    }
    assert_eq!(c.status_metrics().active_subagents, Some(0));

    // Full snapshot omitting `active_subagents` (e.g. stored stats) clears stale counter.
    let mut st = Status::default();
    st.merge(
        &json!({"usage": {"calls": 1, "active_subagents": 3}}),
        &m,
        false,
    );
    assert_eq!(st.metrics(false, 100.0).active_subagents, Some(3));
    st.merge(&json!({"usage": {"calls": 2}}), &m, false);
    assert_eq!(st.metrics(false, 100.0).active_subagents, None);
}

#[test]
fn compressor_snapshot_retires_stale_occupancy_and_counters_only_keeps_gauge() {
    for kind in ["session.usage", "message.complete"] {
        let (mut c, mut rx) = fixture("work");
        if kind == "message.complete" {
            frame(&mut c, 1, "message.start", json!({"turn_id": "t1"}));
        }
        frame(
            &mut c,
            2,
            "session.usage",
            json!({"usage": {
                "calls": 3,
                "compressions": 1,
                "context_used": 150_000,
                "context_max": 200_000,
                "context_percent": 75,
                "cache_hit_pct": 86,
                "avg_tps": 63,
                "total": 40_000
            }}),
        );
        if kind == "session.usage" {
            c.status_tick(true);
            let id = rpc(&mut rx, "session.context_breakdown", "work");
            reply(
                &mut c,
                id,
                json!({
                    "context_used": 150_000,
                    "context_max": 200_000,
                    "context_percent": 75,
                    "estimated_total": 148_000
                }),
            );
        }
        // Counters-only tick without `compressions` keeps the gauge.
        frame(&mut c, 3, "session.usage", json!({"api_calls": 4}));
        assert_eq!(c.status_metrics().context_label, "150k/200k", "{kind}");

        // Same `compressions` with `calls` and no `context_used` retires occupancy only.
        let usage =
            json!({"calls": 4, "compressions": 1, "input": 1300, "output": 400, "total": 42_500});
        frame(
            &mut c,
            4,
            kind,
            json!({"turn_id": "t1", "text": "done", "usage": usage}),
        );
        let retired = c.status_metrics();
        assert_eq!(
            (
                retired.context_bar.as_str(),
                retired.context_label.as_str(),
                retired.context_used,
                retired.context_max,
                retired.context_percent,
                retired.cache_hit_label.as_str(),
                retired.tps_label.as_str(),
                retired.total,
                retired.compressions,
            ),
            (
                "",
                "",
                None,
                None,
                None,
                "86%",
                "63 t/s",
                Some(42_500),
                Some(1)
            ),
            "{kind}"
        );
        assert!(retired.estimated_total.is_none(), "{kind}");
        assert!(retired.context_used.is_none(), "{kind}");
        assert!(retired.context_label.is_empty(), "{kind}");

        // Fresh reading restores occupancy.
        frame(
            &mut c,
            5,
            "session.usage",
            json!({"usage": {
                "calls": 5,
                "compressions": 1,
                "context_used": 10_000,
                "context_max": 200_000,
                "context_percent": 5,
                "total": 52_500
            }}),
        );
        let fresh = c.status_metrics();
        assert_eq!(fresh.context_label, "10k/200k", "{kind}");
        assert_eq!(
            (fresh.context_used, fresh.context_max, fresh.context_percent),
            (Some(10_000), Some(200_000), Some(5)),
            "{kind}"
        );
    }

    // `compressions: 0` on a tab with prior `None` still retires stale occupancy.
    let (mut c, _rx) = fixture("work");
    frame(
        &mut c,
        1,
        "session.usage",
        json!({"last_prompt_tokens": 5_000, "context_length": 10_000}),
    );
    assert_eq!(c.status_metrics().context_label, "5k/10k");
    frame(
        &mut c,
        2,
        "session.usage",
        json!({"usage": {"calls": 1, "compressions": 0, "total": 9_000}}),
    );
    assert!(c.status_metrics().context_label.is_empty());
    assert_eq!(c.status_metrics().context_used, None);
    assert_eq!(c.status_metrics().compressions, Some(0));
}

#[test]
fn lifetime_total_never_populates_meter_and_agentless_estimate_shows_without_pct() {
    let (mut c, mut rx) = fixture("work");
    // Fixture snapshot carries `total: 900000` with no `context_used`.
    let before = c.status_metrics();
    assert_eq!(before.total, Some(900_000));
    assert!(before.context_label.is_empty());
    assert!(before.context_bar.is_empty());
    assert_eq!(
        (
            before.context_used,
            before.context_max,
            before.context_percent
        ),
        (None, None, None)
    );

    frame(
        &mut c,
        1,
        "session.usage",
        json!({"output_tokens": 100_000, "total_tokens": 2_000_000}),
    );
    let after_total = c.status_metrics();
    assert_eq!(after_total.total, Some(2_000_000));
    assert!(after_total.context_label.is_empty());

    // Agentless breakdown with empty categories and positive `estimated_total` is accepted.
    c.status_tick(true);
    let id = rpc(&mut rx, "session.context_breakdown", "work");
    reply(
        &mut c,
        id,
        json!({"categories": [], "context_used": 0, "context_max": 0, "estimated_total": 3_200}),
    );
    let est = c.status_metrics();
    assert_eq!(est.context_used, Some(3_200));
    assert_eq!(est.context_max, None);
    assert_eq!(est.context_percent, None);
    assert!(est.context_estimated);
    assert_eq!(est.context_label, "~3.2k tok");
    assert!(est.context_bar.is_empty());
    assert_eq!(est.total, Some(2_000_000));
}

#[test]
fn the_cache_miss_count_follows_the_latest_complete_report() {
    let (mut s, m) = (Status::default(), Model::default());
    let last = json!({
        "at": 12.5, "kind": "surprise", "cause": "tools_changed", "confidence": "likely",
        "read_tokens": 3, "write_tokens": null, "prompt_tokens": 90, "diverged_at": "tools"
    });
    let count = json!({
        "scope": "main", "observed": "miss", "requests": 4, "expected": 1, "surprises": 2,
        "recached_tokens": 80, "written_tokens": 70, "writes_unknown": 1, "last": last,
        "children": {"expected": 0, "surprises": 5, "written_tokens": 9, "last": null},
        "a_later_field": true
    });
    let seen = |s: &Status| s.metrics(false, 1.).cache_miss;
    s.merge(
        &json!({"usage": {"calls": 4, "cache_miss": count}}),
        &m,
        false,
    );
    let miss = seen(&s).unwrap();
    assert_eq!((miss.surprises, miss.writes_unknown), (2, 1));
    let why = miss.last.as_ref().unwrap();
    assert_eq!((&*why.cause, why.read_tokens), ("tools_changed", 3));
    assert_eq!(why.write_tokens, None);
    assert_eq!(miss.children.as_ref().unwrap().surprises, 5);

    // A partial report says nothing about it; a complete one without it ends it.
    s.merge(
        &json!({"tokens_per_s": 5, "prompt_cache_miss": null}),
        &m,
        true,
    );
    assert!(seen(&s).is_some());
    s.merge(&json!({"api_calls": 5}), &m, true);
    assert_eq!(seen(&s), None);

    // The oldest shape has fewer counts, and a shape we cannot read is no count.
    let tick = |v: Value| json!({"prompt_cache_miss": v});
    s.merge(&tick(json!({"observed": "first", "requests": 1})), &m, true);
    assert_eq!(seen(&s).unwrap().requests, 1);
    for odd in [json!({"observed": 7}), json!({}), json!("miss")] {
        s.merge(&tick(odd), &m, true);
        assert_eq!(seen(&s), None);
    }
}
