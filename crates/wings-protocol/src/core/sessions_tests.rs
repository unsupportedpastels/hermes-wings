use super::*;

fn test_client() -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (Client::new(tx), rx)
}

#[test]
fn keeps_sidebar_row_rejects_internal_child_only_when_true() {
    let (mut c, _rx) = test_client();
    c.tabs[0].chat.id = "child-open".into();
    assert!(!c.keeps_sidebar_row(
        &json!({"source": "desktop", "message_count": 5, "is_internal_child": true}),
        "child-msg",
    ));
    assert!(!c.keeps_sidebar_row(
        &json!({"source": "desktop", "message_count": 0, "running": true, "is_internal_child": true}),
        "child-open",
    ));
    assert!(c.keeps_sidebar_row(
        &json!({"source": "desktop", "message_count": 1, "is_internal_child": false}),
        "norm-false",
    ));
    assert!(c.keeps_sidebar_row(
        &json!({"source": "desktop", "message_count": 1}),
        "norm-missing",
    ));
    assert!(c.keeps_sidebar_row(
        &json!({"source": "desktop", "message_count": 1, "is_internal_child": null}),
        "norm-null",
    ));
}

#[test]
fn models_catalog_caps_slug_model_count_bytes_and_unavailable() {
    let (mut c, _rx) = test_client();
    let mut models = vec!["x".repeat(MAX_MODEL_NAME_BYTES + 1)];
    models.extend((0..MAX_CATALOG_MODELS + 200).map(|i| format!("m-{i}")));
    let unavail: Vec<String> = (0..100).map(|i| format!("m-{}", i * 2)).collect();
    c.apply_models_catalog(&json!({"providers": [
        {"slug": "s".repeat(MAX_PROVIDER_SLUG_BYTES + 1), "models": vec!["a"; 2_000]},
        {"slug": "p", "name": "n".repeat(MAX_PROVIDER_NAME_BYTES + 1), "models": models, "unavailable_models": unavail},
    ]}));
    let p = &c.model_catalog[0];
    assert!(c.model_catalog.len() == 1 && c.models.len() == MAX_CATALOG_MODELS);
    assert!(p.name == "p" && p.models[0] == "m-1" && !p.models.iter().any(|m| m == "m-0"));
    let wide: Vec<_> = (0..4_000).map(|i| format!("{i:0512}")).collect();
    let slug = "a".repeat(MAX_PROVIDER_SLUG_BYTES);
    let p2 = json!({"providers": [{"slug": slug, "models": wide}]});
    c.apply_models_catalog(&p2);
    let p = &c.model_catalog[0];
    let per: usize = p.models.iter().map(|m| p.slug.len() + m.len() * 2).sum();
    assert!(!c.models.is_empty() && c.models.len() < 4_000);
    assert!(p.slug.len() + p.name.len() + per <= MAX_CATALOG_BYTES);
}

#[test]
fn install_snapshot_caps_and_reconciles_questions() {
    let (mut c, _rx) = test_client();
    let mk =
        |i| json!({"kind": "clarify", "prompt_id": format!("p-{i}"), "execution_generation": 2});
    c.chat = Chat::snapshot(&json!({"session_id": "s1", "execution_generation": 2}));
    c.chat.ask(json!("p-0"), Some(2), false, json!({}));
    let q0 = &mut c.chat.questions[0];
    (q0.answer, q0.answers) = ("draft".into(), json!({"k": "v"}));
    let n = MAX_QUESTIONS + 50;
    for i in 0..n {
        c.chat.ask(json!(format!("q-{i}")), None, false, json!({}));
    }
    let prompts: Vec<_> = (0..10).map(mk).collect();
    let open: Vec<_> = (1..n).map(|i| json!({"id": format!("q-{i}")})).collect();
    c.install_snapshot(&json!({"session_id": "s1", "execution_generation": 2, "prompts": prompts, "open_requests": open}), false);
    let (qs, q0) = (&c.chat.questions, &c.chat.questions[0]);
    assert!(qs.len() == MAX_QUESTIONS && q0.answer == "draft");
    assert!(q0.answers == json!({"k": "v"}) && qs[10].id == "q-1");
    assert!(!qs.iter().any(|q| q.id == "q-0"));
    let many: Vec<_> = (0..MAX_QUESTIONS + 5).map(mk).collect();
    let full = json!({"session_id": "s1", "execution_generation": 2, "prompts": many});
    c.install_snapshot(&full, false);
    assert!(c.chat.questions.len() == MAX_QUESTIONS && c.chat.questions[0].answer == "draft");
}

#[test]
fn session_list_caps_and_dedups_lineage_ids() {
    let (mut c, _rx) = test_client();
    let cap = MAX_LINEAGE_IDS;
    let mut dups = vec!["dup"; cap + 50];
    dups.push("after");
    let many: Vec<_> = (0..cap + 25).map(|i| format!("l-{i}")).collect();
    let rows = json!({"sessions":[{"id":"mix","_lineage_ids":["  a ","","  ",7,null,"b","a"," b","c"]},
        {"id":"dups","_lineage_ids":dups},{"id":"many","_lineage_ids":many},{"id":"none"}]});
    c.apply_session_list(0, false, &rows);
    let lin = |k| c.session_extras[k].lineage_ids.as_slice();
    assert!(lin("mix") == ["a", "b", "c"] && lin("dups") == ["dup", "after"]);
    let got = lin("many");
    assert!(got.len() == cap && got[0] == "l-0" && got[cap - 1] == format!("l-{}", cap - 1));
    assert!(lin("none").is_empty());
}

fn online_list_client() -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (mut c, rx) = test_client();
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        url: "http://127.0.0.1:18644".into(),
        profile: "default".into(),
        ..Default::default()
    });
    (c, rx)
}

#[test]
fn list_preserves_cursor_on_same_query_and_clears_on_query_change() {
    let (mut c, _rx) = online_list_client();
    c.cursor = "cur-1".into();
    c.list(false);
    assert_eq!(c.cursor, "cur-1");
    let (stored_id, live_id) = (c.sidebar_revision, c.next_id);
    c.reduce(Event::Result {
        id: stored_id,
        result: Ok(json!({"sessions": [], "next_cursor": "cur-2"})),
    });
    c.reduce(Event::Result {
        id: live_id,
        result: Ok(json!({"sessions": []})),
    });
    assert_eq!(c.cursor, "cur-2");

    c.search = "alpha".into();
    c.list(false);
    assert!(c.cursor.is_empty());
    assert_eq!(c.query, "alpha");
}

#[test]
fn stored_list_buffers_until_live_settles_and_flushes_on_live_failure_or_out_of_scope() {
    let seed = |c: &mut Client| {
        c.sessions = vec![Session {
            id: "prev".into(),
            title: "Prev".into(),
            detail: String::new(),
            active_at: 10.0,
            busy: true,
        }];
        c.session_extras
            .insert("prev".into(), SessionExtras::default());
        c.cursor = "prev-cur".into();
    };
    let ids = |c: &Client| -> Vec<String> { c.sessions.iter().map(|s| s.id.clone()).collect() };

    // Stored returns before live: existing sessions, extras, and cursor stay visible until live arrives.
    let (mut c, _rx) = online_list_client();
    seed(&mut c);
    c.list(false);
    let (stored_id, live_id) = (c.sidebar_revision, c.next_id);
    c.reduce(Event::Result {
        id: stored_id,
        result: Ok(json!({
            "sessions": [{"id": "s1", "title": "Stored", "message_count": 2, "last_active": 5.0}],
            "next_cursor": "next-1"
        })),
    });
    assert_eq!(ids(&c), vec!["prev"]);
    assert!(c.session_extras.contains_key("prev"));
    assert_eq!(c.cursor, "prev-cur");
    assert!(c.replace_list);

    c.reduce(Event::Result {
        id: live_id,
        result: Ok(json!({
            "sessions": [{"id": "l1", "title": "Live", "running": true, "last_active": 20.0}]
        })),
    });
    assert!(!c.replace_list);
    assert_eq!(ids(&c), vec!["l1", "s1"]);
    assert!(c.session_extras.contains_key("l1") && c.session_extras.contains_key("s1"));
    assert!(!c.session_extras.contains_key("prev"));
    assert_eq!(c.cursor, "next-1");

    // Live error flushes the buffered stored payload.
    let (mut c, _rx) = online_list_client();
    seed(&mut c);
    c.list(false);
    let (stored_id, live_id) = (c.sidebar_revision, c.next_id);
    c.reduce(Event::Result {
        id: stored_id,
        result: Ok(json!({"sessions": [{"id": "s2", "message_count": 1}], "next_cursor": "c2"})),
    });
    assert_eq!(ids(&c), vec!["prev"]);
    c.reduce(Event::Result {
        id: live_id,
        result: Err("live boom".into()),
    });
    assert!(!c.replace_list);
    assert_eq!(ids(&c), vec!["s2"]);
    assert_eq!(c.cursor, "c2");

    // Out-of-scope live reply also flushes the buffered stored payload instead of stranding it.
    let (mut c, _rx) = online_list_client();
    seed(&mut c);
    c.list(false);
    let (stored_id, live_id) = (c.sidebar_revision, c.next_id);
    c.reduce(Event::Result {
        id: stored_id,
        result: Ok(json!({"sessions": [{"id": "s3", "message_count": 1}], "next_cursor": "c3"})),
    });
    c.reduce(Event::Result {
        id: live_id,
        result: Ok(json!({"profile": "other", "sessions": [{"id": "wrong"}]})),
    });
    assert!(!c.replace_list);
    assert_eq!(ids(&c), vec!["s3"]);
    assert_eq!(c.cursor, "c3");

    // Disconnect evicts any buffered stored payload.
    let (mut c, _rx) = online_list_client();
    seed(&mut c);
    c.list(false);
    let (stored_id, ep, rev) = (c.sidebar_revision, c.sidebar_epoch, c.sidebar_revision);
    c.reduce(Event::Result {
        id: stored_id,
        result: Ok(json!({"sessions": [{"id": "s4", "message_count": 1}]})),
    });
    c.event(Event::Disconnected("closed".into()));
    assert!(deferred_slot(false, ep, rev, None).is_none());
}

#[test]
fn plain_keeps_reset_from_and_internal_child_contract() {
    let (mut c, _rx) = test_client();
    let payload = json!({
        "sessions": [
            {"id": "hidden", "message_count": 3, "is_internal_child": true},
            {
                "id": "reset-row",
                "message_count": 2,
                "parent_session_id": "pre-reset",
                "_reset_from": "  pre-reset  "
            },
            {
                "id": "blank-reset",
                "message_count": 2,
                "parent_session_id": "real-parent",
                "_reset_from": "   "
            },
            {
                "id": "plain",
                "message_count": 1,
                "is_internal_child": false
            }
        ]
    });
    c.apply_session_list(0, false, &payload);
    assert!(!c.session_extras.contains_key("hidden"));
    assert!(!c.sessions.iter().any(|s| s.id == "hidden"));
    let reset = &c.session_extras["reset-row"];
    assert_eq!(reset.reset_from.as_deref(), Some("pre-reset"));
    assert_eq!(reset.parent_session_id, None);
    let blank = &c.session_extras["blank-reset"];
    assert_eq!(blank.reset_from, None);
    assert_eq!(blank.parent_session_id.as_deref(), Some("real-parent"));
    let plain = &c.session_extras["plain"];
    assert_eq!(plain.reset_from, None);
    assert!(!plain.is_internal_child);
}

#[test]
fn apply_models_catalog_keeps_reauth_required_without_models() {
    let (mut c, _rx) = test_client();
    let payload = json!({
        "providers": [
            {"slug": "empty-ok", "name": "Empty", "models": []},
            {"slug": "unavail-ok", "models": ["m1"], "unavailable_models": ["m1"]},
            {"slug": "reauth-empty", "name": "Expired A", "models": [], "reauth_required": true},
            {
                "slug": "reauth-unavail",
                "name": "Expired B",
                "models": ["m1"],
                "unavailable_models": ["m1"],
                "reauth_required": true
            },
            {"slug": "reauth-false", "models": [], "reauth_required": false},
            {"slug": "active", "name": "Active", "models": ["gpt-x"]}
        ]
    });
    c.apply_models_catalog(&payload);
    let slugs: Vec<&str> = c.model_catalog.iter().map(|p| p.slug.as_str()).collect();
    assert_eq!(slugs, vec!["reauth-empty", "reauth-unavail", "active"]);
    assert!(c.model_catalog[0].reauth_required && c.model_catalog[0].models.is_empty());
    assert!(c.model_catalog[1].reauth_required && c.model_catalog[1].models.is_empty());
    assert_eq!(c.models.len(), 1);
    assert_eq!(c.models[0].provider, "active");
}

#[test]
fn failed_strips_runtime_draining_after_admitted_nothing() {
    use crate::api::ADMITTED_NOTHING;
    use crate::transport::REASON_RUNTIME_DRAINING;

    let (mut c, _rx) = test_client();
    let raw = format!("server busy{REASON_RUNTIME_DRAINING}{ADMITTED_NOTHING}");
    let (tx, rx) = async_channel::bounded(1);
    c.failed(Action::RpcResult(tx), &raw);
    assert_eq!(rx.try_recv().unwrap(), Err("server busy".to_owned()));

    let (gtx, grx) = async_channel::bounded(1);
    c.failed(Action::Group("g1".into(), gtx), &raw);
    assert_eq!(
        grx.try_recv().unwrap(),
        json!({"error": {"message": "server busy", "admitted": false}})
    );

    let draining_only = format!("draining{REASON_RUNTIME_DRAINING}");
    c.failed(Action::Create, &draining_only);
    assert_eq!(c.create_failures, vec!["draining"]);
}
