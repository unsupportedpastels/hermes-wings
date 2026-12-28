use super::*;

#[test]
fn guards_divide_by_zero_nan_negative_and_tps_overflow() {
    assert_eq!(ratio(0, 0), 0.);
    assert_eq!(ratio(5, 0), 0.);
    assert_eq!(ratio(1, 2), 50.);
    assert_eq!(cache_label(f64::NAN), "Cache cold");
    assert_eq!(cache_label(f64::NEG_INFINITY), "Cache cold");
    assert_eq!(cache_label(f64::INFINITY), "Cache cold");
    assert_eq!(cache_label(-5.0), "Cache cold");

    let mut st = Status::default();
    let m = Model::default();
    st.merge(
        &json!({"tokens_per_s": 1e308, "prompt_cache_warm_until": 0}),
        &m,
        true,
    );
    let neg = st.metrics(false, -10.0);
    assert_eq!(neg.prompt_cache_live, Some(false));
    assert_eq!(neg.prompt_cache_label, "Cache cold");
    assert!(!neg.tps_label.contains("inf"));
    assert_eq!(neg.now_ms, 0);

    st.warm = Some(100.0);
    st.cache_hit = Some(f64::NAN);
    st.tps = Some(f64::INFINITY);
    let nan = st.metrics(false, f64::NAN);
    assert_eq!(nan.prompt_cache_live, Some(false));
    assert_eq!(nan.prompt_cache_label, "Cache cold");
    assert!(nan.cache_hit_label.is_empty());
    assert!(nan.tps_label.is_empty());
    assert_eq!(nan.now_ms, 0);

    let mut out = StatusMetrics::default();
    Gauge {
        used: 5,
        max: 10,
        pct: f64::NAN,
        estimated: false,
        source: None,
    }
    .paint(&mut out);
    assert_eq!(out.context_percent, Some(0));
    assert_eq!(out.context_bar, "[░░░░░░░░░░] 0%");
    Gauge {
        used: 10,
        max: 10,
        pct: 999.0,
        estimated: false,
        source: None,
    }
    .paint(&mut out);
    assert_eq!(out.context_percent, Some(100));
    assert_eq!(out.context_bar, "[██████████] 100%");
}

#[test]
fn info_preserves_account_plan_and_catalog_across_reset_and_model_change() {
    let mut st = Status::default();
    let m = Model {
        provider: "nous".into(),
        model: "m1".into(),
    };
    st.catalog(&json!({
        "provider": "nous",
        "providers": [{
            "slug": "nous",
            "name": "Nous",
            "plan_usage": {
                "kind": "usage_window",
                "gauges": [{"label": "day", "left_fraction": 0.4, "resets_at_ms": 50_000}]
            }
        }]
    }));
    assert_eq!(
        st.metrics(false, 1.0).plan_label.as_deref(),
        Some("Today 60%")
    );
    assert!(st.metrics(false, 1.0).route_allowance.is_some());
    assert!(st.metrics(false, f64::NAN).plan_label.is_none());

    st.info(&json!({"operation": "model"}), true, &m);
    assert_eq!(
        st.metrics(false, 1.0).plan_label.as_deref(),
        Some("Today 60%")
    );
    st.info(&json!({"operation": "reset"}), false, &m);
    assert_eq!(
        st.metrics(false, 1.0).plan_label.as_deref(),
        Some("Today 60%")
    );
    assert!(st.metrics(false, 1.0).route_allowance.is_some());
}

#[test]
fn status_tick_and_metrics_guard_empty_tabs_and_oob_cursors() {
    for (clear, selected, routing) in [
        (false, 99, None),
        (false, 0, Some(42)),
        (false, 99, Some(42)),
        (true, 0, None),
        (true, 99, Some(42)),
    ] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.chat.id = "s1".into();
        let view = c.view_id;
        c.status_focus = Some((view, Instant::now(), true));
        if clear {
            c.tabs.clear();
        }
        c.selected = selected;
        c.routing = routing;
        c.status_tick(true);
        assert!(c.status_focus.is_none());
        assert!(rx.try_recv().is_err());
        let m = c.status_metrics();
        assert!(m.context_used.is_none() && m.session_timer.is_none());
        let f = c.status_metrics_for(view);
        assert!(
            !f.compact.busy
                && !f.compact.pending
                && f.compact.unavailable
                && f.compact.target.is_none()
        );
        assert!(f.session_timer.is_none());
    }
}

#[test]
fn catalog_shares_compact_arc_and_matches_parse_across_expiry() {
    use allowance::{RouteAllowanceState as S, parse_route_allowance as parse};
    let (t1, t2) = ("2025-06-15T18:00:00Z", "2025-06-15T19:00:00Z");
    let (t3, t4, b) = (
        "2025-06-15T20:00:00Z",
        "2025-06-15T21:00:00Z",
        1_750_010_400u64,
    );
    let v = json!({"provider":"openai-codex","blob":"x".repeat(65_536),"providers":[
        {"slug":"nous","models":["big"],"plan_usage":{"kind":"usage_window","gauges":[{"label":"day","left_fraction":0.2}]}},
        {"slug":"openai-codex","name":"Codex","usage":{
            "windows":[{"label":"short","used_percent":20.0,"resets_at":t1},{"label":"long","used_percent":50.0,"resets_at":t2}],
            "last_known":{"as_of":"2025-06-15T17:00:00Z","expires_at":t4,"retry_at":"2025-06-15T19:10:00Z","reason":"throttled",
                "windows":[{"label":"old","used_percent":10.0,"resets_at":t1},{"label":"keep","used_percent":75.0,"resets_at":t3}]}}}]});
    assert!(CatalogMeta::parse(&json!({"blob":"x".repeat(4096),"providers":[]})).is_none());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    for _ in 0..2 {
        c.new_tab();
    }
    c.tabs[2].slot = 99;
    c.select(0);
    c.apply_models_catalog(&v);
    fn cat(c: &Client, i: usize) -> &Arc<CatalogMeta> {
        c.tabs[i].chat.metrics.catalog.as_ref().unwrap()
    }
    let ra =
        |c: &Client, i: usize, s: f64| c.tabs[i].chat.metrics.metrics(false, s).route_allowance;
    assert!(Arc::ptr_eq(cat(&c, 0), cat(&c, 1)) && Arc::strong_count(cat(&c, 0)) == 2);
    assert!(c.tabs[2].chat.metrics.catalog.is_none());
    assert_eq!(
        c.tabs[0]
            .chat
            .metrics
            .metrics(false, 1.0)
            .plan_label
            .as_deref(),
        Some("Today 80%")
    );
    let (mut live, mut stale, mut none) = (false, false, false);
    let ts = [0, b - 1, b, b + 3599, b + 3600, b + 7200, b + 10800];
    for s in ts {
        let got = ra(&c, 0, s as f64);
        assert_eq!(got, parse(&v, s * 1000), "s={s}");
        live |= matches!(&got, Some(r) if matches!(r.state, S::Live { .. }));
        stale |= matches!(&got, Some(r) if matches!(r.state, S::Stale { .. }));
        none |= got.is_none();
    }
    assert!(live && stale && none && ra(&c, 0, f64::NAN) == parse(&v, 0));
    c.select(1);
    let ua = json!({"provider":"anthropic","model":"m","providers":[{"slug":"anthropic","usage":{"unavailable":true}}]});
    c.chat.model = Model::read(&ua);
    c.accept_caps(c.binding, c.chat.model.clone(), &ua);
    assert!(!Arc::ptr_eq(cat(&c, 0), cat(&c, 1)) && Arc::strong_count(cat(&c, 0)) == 1);
    assert_eq!(ra(&c, 1, 1.0), parse(&ua, 1_000));
    c.tabs[0].chat.metrics.catalog(&json!({}));
    assert!(c.tabs[0].chat.metrics.catalog.is_none());
}
