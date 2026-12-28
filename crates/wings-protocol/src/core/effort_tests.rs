use super::*;

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn online() -> (Client, Rx) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    (c, rx)
}

fn mdl(p: &str, m: &str) -> Model {
    Model {
        provider: p.into(),
        model: m.into(),
    }
}

fn rpc(rx: &mut Rx) -> (u64, String, Value) {
    match rx.try_recv().unwrap() {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("expected Command::Rpc"),
    }
}

fn ok(c: &mut Client, id: u64, v: Value) {
    c.event(Event::Result { id, result: Ok(v) });
}

#[test]
fn profile_reads_reject_foreign_settings() {
    let (mut c, _rx) = online();
    let d = json!({"profile":"other","key":"reasoning","value":"high"});
    let m = json!({"profile":"other","model":"foreign","provider":"p"});
    c.receipt(1, Action::DefaultEffort, d);
    c.receipt(2, Action::Models, m);
    assert!(c.default_effort == "medium" && c.default_model.model.is_empty());
    c.chat.model = mdl("p", "m");
    c.accept_caps(
        0,
        c.chat.model.clone(),
        &json!({"profile":"other","providers":[{"slug":"p","capabilities":{"m":{"reasoning":false}}}]}),
    );
    assert!(c.effort_options(&c).is_some());
}

#[test]
fn session_catalog_is_not_shared_and_stale_bindings_cannot_overwrite_it() {
    let (mut c, mut rx) = online();
    let snap = json!({"session_id":"a","info":{"provider":"custom","model":"same"}});
    c.install_snapshot(&snap, false);
    assert!(c.idle());
    let (id, method, params) = rpc(&mut rx);
    assert!(method == "model.options" && params["session_id"] == "a");
    c.new_tab();
    c.chat.model = c.tabs[0].chat.model.clone();
    let caps = json!({"provider":"custom:q","model":"same","providers":[{"slug":"custom:q","capabilities":{"same":{"reasoning":false}}}]});
    ok(&mut c, id, caps.clone());
    assert!(c.effort_options(&c.tabs[0]).is_none() && c.effort_options(&c).is_some());
    c.accept_caps(99, c.chat.model.clone(), &caps);
    assert!(c.effort_options(&c).is_some());
    c.phase = Phase::Lost;
    assert!(c.effort_options(&c).is_none());
}

#[test]
fn scoped_effort_and_fenced_receipt() {
    let (mut c, mut rx) = online();
    c.receipt(
        0,
        Action::Models,
        json!({"provider":"p","model":"m","providers":[
            {"slug":"custom:p","aliases":["p"],"models":["m"],"capabilities":{"m":{"reasoning":true,"reasoning_efforts":["high","bogus","low"],"can_disable_reasoning":false}}},
            {"slug":"q","models":["m"],"capabilities":{"m":{"reasoning":false}}}]}),
    );
    c.draft = "first".into();
    let ch: Vec<_> = c.effort_options(&c).unwrap().choices().collect();
    assert_eq!(ch, ["low", "high"]);
    c.set_effort("none", 0);
    assert!(c.chat.effort.is_none());
    c.set_effort("low", 0);
    assert!(rx.try_recv().is_err());
    c.new_tab();
    c.model(mdl("q", "m"), None);
    assert!(c.effort_options(&c).is_none());
    c.draft = "second".into();
    c.select(0);
    c.send();
    let (_, method, params) = rpc(&mut rx);
    assert!(method == "session.create" && params["reasoning"] == "low");
    let (mut c, mut rx) = online();
    let sn = json!({"session_id":"runtime","revision":4,"execution_generation":2,"info":{"provider":"p","model":"m","reasoning_effort":"ultra","reasoning_effort_wire":"max"}});
    c.chat = Chat::snapshot(&sn);
    assert_eq!(c.effort_options(&c).unwrap().label(), "Ultra→Max");
    (c.binding, c.draft) = (7, "saved".into());
    c.set_effort("high", 6);
    assert!(rx.try_recv().is_err());
    c.set_effort("high", 7);
    c.set_effort("low", 7);
    let (id, method, params) = rpc(&mut rx);
    assert!(rx.try_recv().is_err() && method == "session.mutate");
    assert!(params["operation"] == "reasoning" && params["session_id"] == "runtime");
    assert!(params["expected_generation"] == 2 && params["expected_revision"] == 4);
    assert_eq!(params["payload"], json!({"effort":"high"}));
    c.new_tab();
    let r = json!({"session_id":"runtime","operation":"reasoning","revision":5,"execution_generation":3,"effort":"high"});
    ok(&mut c, id, r);
    assert!(c.chat.effort.is_none());
    c.select(0);
    assert!(c.chat.effort == Some("high") && c.chat.generation == 3 && c.chat.revision == 5);
    assert_eq!(c.draft, "saved");
    c.set_effort("low", 7);
    let (id, ..) = rpc(&mut rx);
    let err = Err("declined".into());
    c.event(Event::Result { id, result: err });
    assert!(c.chat.effort == Some("high") && c.error.contains("declined"));
}

#[test]
fn daybreak_toggle_sends_canonical_key() {
    let (mut c, mut rx) = online();
    c.binding = 3;
    c.set_model_option(OptionToggle::Daybreak(true), 2);
    assert!(!c.daybreak && rx.try_recv().is_err());
    for v in [true, false] {
        c.set_model_option(OptionToggle::Daybreak(v), 3);
        let (_, m, p) = rpc(&mut rx);
        assert!(c.daybreak == v && m == "config.set");
        assert_eq!(p, json!({"key":"daybreak","profile":"default","value":v}));
    }
    c.phase = Phase::Lost;
    c.set_model_option(OptionToggle::Daybreak(true), 3);
    assert!(!c.daybreak && rx.try_recv().is_err());
}

fn mk_opts(allowed: [bool; 8], current: &'static str, wire: Option<&'static str>) -> Options {
    Options {
        binding: 1,
        current,
        wire,
        default: "medium",
        allowed,
        pending: false,
    }
}

#[test]
fn checked_requires_wire_in_choices_and_not_none() {
    let a = [true, false, true, false, true, false, false, false];
    let f = |cur, w| mk_opts(a, cur, w).checked();
    assert!(f("medium", Some("low")) == "low" && f("medium", Some("xhigh")) == "medium");
    assert!(f("medium", Some("none")) == "medium" && f("high", Some("low")) == "high");
    assert_eq!(f("medium", None), "medium");
}

#[test]
fn checked_with_persistent_respects_offered_flag() {
    let a = [true, false, true, false, true, false, true, false];
    let p = PERSISTENT;
    let f = |cur, w, on| mk_opts(a, cur, w).checked_with_persistent(on);
    assert!(mk_opts(a, p, Some("max")).checked() == "max" && f(p, None, true) == p);
    assert!(f(p, Some("max"), true) == p && f(p, Some("max"), false) == "max");
    assert!(f(p, Some("xhigh"), false) == p && f(p, Some("none"), false) == p);
    assert!(f("medium", Some(p), true) == p && f("medium", Some(p), false) == "medium");
    assert_eq!(f("high", Some(p), true), "high");
}

#[test]
fn persistent_effort_is_strictly_gated_with_900k_fallback() {
    let all = ["none", "high", "ultra", PERSISTENT];
    assert!(offered_efforts(&all, false) == all[..3] && offered_efforts(&all, true) == all);
    let (mut c, mut rx) = online();
    let cat = json!({"provider":"codex","model":"model-a","providers":[{"slug":"codex",
    "models":["model-a","model-a-900k","model-b","model-b-900k","model-c","model-d"],
    "capabilities":{"model-a":{"reasoning":true,"persistent_reasoning":true},"model-b":{"reasoning":true,"persistent_reasoning":true},"model-b-900k":{"reasoning":true},
        "model-c":{"reasoning":true,"persistent_reasoning":true,"reasoning_efforts":["low","high"]},
        "model-d":{"reasoning":true,"persistent_reasoning":false,"reasoning_efforts":["low","persistent"]}}}]});
    c.receipt(1, Action::Models, cat);
    let check = |c: &mut Client, m: &str| {
        c.chat.model = mdl("codex", m);
        c.persistent_reasoning_offered(c)
    };
    assert!(check(&mut c, "model-a") && check(&mut c, "model-a-900k"));
    for m in ["model-b-900k", "model-c", "model-d", "unlisted-model"] {
        assert!(!check(&mut c, m), "{m}");
    }
    c.chat.model.model = "model-a".into();
    c.set_effort(PERSISTENT, 0);
    assert!(c.chat.effort.is_none());
    (c.chat.id, c.chat.revision, c.chat.generation) = ("s-live".into(), 2, 1);
    c.set_effort(PERSISTENT, 0);
    let (id, method, params) = rpc(&mut rx);
    assert!(method == "session.mutate" && params["operation"] == "reasoning");
    assert_eq!(params["payload"], json!({"effort": "persistent"}));
    let r = json!({"session_id":"s-live","operation":"reasoning","revision":3,"execution_generation":1,"effort":"persistent"});
    ok(&mut c, id, r);
    assert_eq!(c.effort_options(&c).unwrap().label(), "Persistent");
    c.chat.info(&json!({"reasoning_effort": null}));
    assert_eq!(c.chat.effort, Some(PERSISTENT));
    c.chat.info(&json!({"reasoning_effort_wire": "max"}));
    assert_eq!(c.effort_options(&c).unwrap().label(), "Persistent→Max");
    c.chat.info(&json!({"reasoning_effort": "persistent"}));
    assert_eq!(c.chat.effort_wire, Some("max"));
    c.chat.info(&json!({"reasoning_effort": "low"}));
    assert_eq!(c.chat.effort_wire, None);
    c.chat.model.model = "model-b-900k".into();
    c.set_effort(PERSISTENT, 0);
    assert!(rx.try_recv().is_err());
}

#[test]
fn fast_and_ultrafast_send_config_set_fast() {
    let (mut c, mut rx) = online();
    c.chat.id = "s-fast".into();
    for (toggle, expected, tier) in [
        (OptionToggle::Fast(true), "fast", "priority"),
        (OptionToggle::Ultrafast(true), "ultrafast", "ultrafast"),
        (OptionToggle::Ultrafast(false), "normal", "normal"),
        (OptionToggle::Fast(false), "normal", "normal"),
    ] {
        c.set_model_option(toggle, 0);
        let (id, m, p) = rpc(&mut rx);
        let w = json!({"key":"fast","profile":"default","session_id":"s-fast","value":expected});
        assert!(c.chat.service_tier == tier && m == "config.set" && p == w);
        ok(&mut c, id, json!({"key": "fast", "value": expected}));
        assert!(c.error.is_empty() && c.default_effort == "medium");
    }
}

#[test]
fn effort_900k_fallback_whitespace_and_extended_context_edges() {
    let (mut c, mut rx) = online();
    let cat = json!({"provider":"codex","model":"","providers":[{"slug":"codex","models":["m","m-900k","m-fast"],"capabilities":{
        "":{"reasoning":true,"persistent_reasoning":true},"no-r":{"reasoning":false,"persistent_reasoning":true},
        "narrow":{"reasoning":true,"persistent_reasoning":true,"reasoning_efforts":["low","high"]}}}]});
    c.receipt(1, Action::Models, cat);
    let set_m = |c: &mut Client, m: &str| c.chat.model = mdl("codex", m);
    for blank in ["", "   "] {
        set_m(&mut c, blank);
        assert!(c.effort_options(&c).is_none() && !c.persistent_reasoning_offered(&c));
        c.set_model_option(OptionToggle::ExtendedContext(true), 0);
        assert_eq!(c.chat.model.model, blank);
    }
    for denied in ["-900k", "no-r-900k", "narrow-900k"] {
        set_m(&mut c, denied);
        assert!(!c.persistent_reasoning_offered(&c), "{denied}");
    }
    set_m(&mut c, "m-900k-900k");
    let ext = c.model_toggles(&c).extended_context;
    assert_eq!(ext, Some((true, "900k context")));
    let flips = [
        ("m-900k-900k", "m-900k"),
        ("m-900K", "m"),
        ("-900k", "-900k"),
    ];
    for (start, want) in flips {
        c.chat.model.model = start.into();
        c.set_model_option(OptionToggle::ExtendedContext(false), 0);
        assert_eq!(c.chat.model.model, want);
    }
    (c.chat.model.model, c.retry) = ("m".into(), true);
    c.set_model_option(OptionToggle::ExtendedContext(true), 0);
    assert!(c.chat.model.model == "m" && rx.try_recv().is_err());
    (c.retry, c.chat.id) = (false, "ro".into());
    let row = json!({"session_id":"ro","job_name":"D","delivered_at":1,"preview":"p","unread":false,"running":true});
    c.mail_page(1, Ok(json!({"items":[row],"unread_count":0})));
    assert!(c.open_mail(1, "ro") && c.model_toggles(&c) == ModelToggles::default());
    c.set_model_option(OptionToggle::Fast(true), c.binding);
    c.set_model_option(OptionToggle::ExtendedContext(true), c.binding);
    assert!(!c.chat.fast_mode && c.chat.model.model == "m" && rx.try_recv().is_err());
}

#[test]
fn catalog_read_caps_amplification_and_dedups() {
    let (nl, ml) = (MAX_PROVIDER_NAME_BYTES, MAX_MODEL_ID_BYTES);
    let (ok_n, bad_n) = ("z".repeat(nl), "z".repeat(nl + 1));
    let (ok_m, bad_m) = ("y".repeat(ml), "y".repeat(ml + 1));
    let mut aliases = vec!["p".into(), bad_n.clone(), ok_n.clone()];
    aliases.extend((0..100).map(|i| format!("a{i}")));
    aliases.insert(3, "a0".into());
    let mut caps = serde_json::Map::new();
    caps.insert(String::new(), json!({"reasoning": true}));
    caps.insert("m0".into(), json!({"reasoning": true, "fast": true}));
    caps.insert(ok_m.clone(), json!({"reasoning": false}));
    caps.insert(bad_m.clone(), json!({"reasoning": false}));
    let p2 = json!({"slug":"p","models":["other"],"capabilities":{"m0":{"reasoning":false,"fast":false}}});
    let p1 = json!({"slug":"p","name":"p","aliases":aliases,"models":["","m0","m0","m1",&ok_m,bad_m],"capabilities":caps});
    let read = |ps: Value| Catalog::read(&json!({"providers": ps}));
    let c = read(json!([p1, p2]));
    let (la, lm) = (MAX_ALIASES_PER_PROVIDER, MAX_TOTAL_ALIAS_MODELS);
    let le = MAX_TOTAL_EFFORT_ENTRIES;
    assert!(c.models.len() == la && c.models.contains_key(&ok_n));
    assert!(!c.models.contains_key(&bad_n) && c.models["p"] == ["m0", "m1", &ok_m]);
    assert!(c.efforts.len() == la * 2 && c.extras.len() == la * 2);
    assert!(c.extras[&("p".into(), "m0".into())].fast);
    assert!(c.lookup("a0", &ok_m).unwrap()[1..].iter().all(|b| !b));
    let a80: Vec<_> = (0..80).map(|i| format!("a{i}")).collect();
    let ms: Vec<_> = (0..1_100).map(|i| format!("m{i}")).collect();
    let sum = |m: &Catalog| m.models.values().map(Vec::len).sum::<usize>();
    let cm = read(json!([{"slug":"s","aliases":a80,"models":ms}]));
    assert!(cm.models.len() <= la && sum(&cm) == lm);
    type Obj = serde_json::Map<String, Value>;
    let cs: Obj = ms.into_iter().map(|k| (k, json!({"fast": true}))).collect();
    let ce = read(json!([{"slug":"s","aliases":a80,"capabilities":cs}]));
    assert!(ce.efforts.len() == le && ce.extras.len() == le);
    let pad = |i| format!("{i:04}{}", "x".repeat(ml - 4));
    let bm: Vec<_> = (0..600).map(pad).collect();
    let cbm = read(json!([{"slug":"s","aliases":a80,"models":bm}]));
    let (mut b_bm, ss) = (0usize, size_of::<String>());
    for (k, v) in &cbm.models {
        b_bm += k.len() + MODEL_KEY_OVERHEAD + v.iter().map(|s| s.len() + ss).sum::<usize>();
    }
    assert!(sum(&cbm) > 0 && sum(&cbm) < lm && b_bm <= MAX_CATALOG_BYTES);
    let bc: Obj = (0..400).map(|i| (pad(i), json!({"fast": true}))).collect();
    let cbe = read(json!([{"slug":"s","aliases":a80,"capabilities":bc}]));
    let mut b_be = 0usize;
    for (k, m) in cbe.efforts.keys() {
        b_be += 2 * (k.len() + m.len()) + CAP_ENTRY_OVERHEAD;
    }
    assert!(!cbe.efforts.is_empty() && cbe.efforts.len() < le && b_be <= MAX_CATALOG_BYTES);
}

#[test]
fn fast_variant_without_fast_param_selects_sibling_instead_of_config_set() {
    let (mut c, mut rx) = online();
    c.receipt(
        1,
        Action::Models,
        json!({
            "provider": "nous",
            "model": "m",
            "providers": [{
                "slug": "nous",
                "models": ["m", "m-fast", "p", "p-fast"],
                "capabilities": {
                    "m": {"reasoning": true, "fast": false},
                    "p": {"reasoning": true, "fast": true}
                }
            }]
        }),
    );

    // Draft tab: m -> m-fast -> m without sending config.set or mutating fast_mode.
    c.chat.model = mdl("nous", "m");
    c.set_model_option(OptionToggle::Fast(false), 0);
    assert_eq!(c.chat.model.model, "m");
    assert!(!c.chat.fast_mode && rx.try_recv().is_err());

    c.set_model_option(OptionToggle::Fast(true), 0);
    assert_eq!(c.chat.model.model, "m-fast");
    assert!(!c.chat.fast_mode && rx.try_recv().is_err());

    c.set_model_option(OptionToggle::Fast(true), 0);
    assert_eq!(c.chat.model.model, "m-fast");
    assert!(rx.try_recv().is_err());

    c.set_model_option(OptionToggle::Fast(false), 0);
    assert_eq!(c.chat.model.model, "m");
    assert!(rx.try_recv().is_err());

    // Live session: selects m-fast via session.mutate, never config.set fast.
    c.chat.id = "s-var".into();
    c.set_model_option(OptionToggle::Fast(true), 0);
    let (_, method, params) = rpc(&mut rx);
    assert_eq!(method, "session.mutate");
    assert_eq!(params["operation"], "model");
    assert_eq!(
        params["payload"],
        json!({"provider": "nous", "model": "m-fast"})
    );
    assert!(!c.chat.fast_mode && rx.try_recv().is_err());

    // Model with explicit fast parameter still sends config.set fast.
    c.chat.model = mdl("nous", "p");
    c.set_model_option(OptionToggle::Fast(true), 0);
    let (_, method, params) = rpc(&mut rx);
    assert_eq!(method, "config.set");
    assert_eq!(params["key"], "fast");
    assert_eq!(params["value"], "fast");
}

#[test]
fn view_scoped_picker_helpers_target_origin_tab_and_record_outcomes() {
    let (mut c, mut rx) = online();
    let view_a = c.tabs[0].view_id;
    c.tabs[0].binding = 7;
    c.tabs[0].chat.model = mdl("nous", "A");
    c.new_tab();
    let view_b = c.tabs[1].view_id;
    c.tabs[1].binding = 8;
    c.tabs[1].chat.model = mdl("nous", "B");
    assert_eq!(c.selected, 1);

    // follow_default_model_for clears A while B stays selected and pinned.
    assert!(c.follow_default_model_for(view_a));
    assert_eq!(c.selected, 1);
    assert_eq!(c.tabs[0].chat.model.model, "");
    assert_eq!(c.tabs[1].chat.model.model, "B");
    assert!(!c.follow_default_model_for(999));

    // View-scoped model and effort writes target A without flipping selected to A.
    c.tabs[0].chat.id = "sess-a".into();
    assert_eq!(
        c.select_model_for_view_with_binding(view_a, 99, mdl("nous", "x"), None),
        ModelWriteOutcome::Ignored
    );
    let ModelWriteOutcome::PendingRpc { rpc_id, binding } =
        c.select_model_for_view_with_binding(view_a, 7, mdl("nous", "custom"), None)
    else {
        panic!("expected pending model RPC");
    };
    assert_eq!((binding, c.selected), (7, 1));
    assert!(c.has_pending_rpc_for_view(view_a, rpc_id));
    let (sent_id, method, params) = rpc(&mut rx);
    assert_eq!((sent_id, method.as_str()), (rpc_id, "session.mutate"));
    assert_eq!(params["session_id"], "sess-a");
    assert_eq!(params["payload"]["model"], "custom");

    // Settled outcome hook enforces binding match and drains cleanly.
    c.with_tab(0, |cl| {
        cl.record_model_pick_outcome(rpc_id, 99, &mdl("nous", "custom"), true);
        cl.record_model_pick_outcome(rpc_id, 7, &mdl("nous", "custom"), false);
    });
    let outcomes = c.take_model_pick_outcomes();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].rpc_id, rpc_id);
    assert_eq!(outcomes[0].view_id, view_a);
    assert_eq!(outcomes[0].binding, 7);
    assert!(!outcomes[0].accepted);
    assert!(c.take_model_pick_outcomes().is_empty());

    // View-scoped effort write targets A while B stays selected.
    c.event(Event::Result {
        id: rpc_id,
        result: Ok(json!({"session_id": "sess-a", "provider": "nous", "model": "custom"})),
    });
    let _ = rx.try_recv(); // capabilities refresh
    assert!(!c.has_pending_rpc_for_view(view_a, rpc_id));
    let EffortWriteOutcome::PendingRpc(eff_id) = c.set_effort_for_view(view_a, "high", 7) else {
        panic!("expected pending effort RPC");
    };
    assert!(c.has_pending_rpc_for_view(view_a, eff_id));
    assert_eq!(c.selected, 1);
    let (sent_eff, eff_method, eff_params) = rpc(&mut rx);
    assert_eq!((sent_eff, eff_method.as_str()), (eff_id, "session.mutate"));
    assert_eq!(eff_params["session_id"], "sess-a");
    assert_eq!(eff_params["payload"], json!({"effort": "high"}));

    // Draft select_model_for_view applies synchronously and returns AppliedDraft.
    assert_eq!(
        c.select_model_for_view(view_b, mdl("nous", "B2"), None),
        ModelWriteOutcome::AppliedDraft { binding: 8 }
    );
    assert_eq!(c.tabs[1].chat.model.model, "B2");
}

#[test]
fn speed_option_write_outcomes_revert_last_confirmed_and_ignore_stale() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    let mut a = Tab::new(10);
    a.binding = 7;
    a.chat.id = "sess-a".into();
    a.chat.model = mdl("nous", "fast-m");
    a.chat.service_tier = "normal".into();
    let mut b = Tab::new(20);
    b.binding = 8;
    b.chat.id = "sess-b".into();
    b.chat.service_tier = "normal".into();
    c.tabs = vec![a, b];
    c.selected = 0;

    // 1. Rejected speed write on A reverts A even after switching selection to B.
    let EffortWriteOutcome::PendingRpc(r1) =
        c.set_model_option_for_view(10, OptionToggle::Fast(true), 7)
    else {
        panic!("expected r1 pending");
    };
    let _ = rpc(&mut rx);
    assert_eq!(c.tabs[0].chat.service_tier, "priority");
    c.select(1);
    c.event(Event::Result {
        id: r1,
        result: Err("denied".into()),
    });
    c.record_option_write_outcome(r1, false);
    assert_eq!(c.tabs[0].chat.service_tier, "normal");
    assert!(!c.tabs[0].chat.fast_mode);
    assert_eq!(c.tabs[1].chat.service_tier, "normal");
    let out = c.take_option_write_outcomes();
    assert_eq!(
        out,
        vec![picker_usage::ModelOptionOutcome {
            rpc_id: r1,
            view_id: 10,
            binding: 7,
            accepted: false,
        }]
    );

    // 2. Overlapping speed writes: r2 (priority) confirms, updating baseline for r3 (ultrafast).
    let EffortWriteOutcome::PendingRpc(r2) =
        c.set_model_option_for_view(10, OptionToggle::Fast(true), 7)
    else {
        panic!("expected r2 pending");
    };
    let EffortWriteOutcome::PendingRpc(r3) =
        c.set_model_option_for_view(10, OptionToggle::Ultrafast(true), 7)
    else {
        panic!("expected r3 pending");
    };
    c.record_option_write_outcome(r2, true);
    c.record_option_write_outcome(r3, false);
    assert_eq!(c.tabs[0].chat.service_tier, "priority");
    assert!(c.tabs[0].chat.fast_mode);
    let _ = c.take_option_write_outcomes();

    // 3. Stale out-of-order rejection must not overwrite a newer accepted speed write.
    let EffortWriteOutcome::PendingRpc(r4) =
        c.set_model_option_for_view(10, OptionToggle::Fast(false), 7)
    else {
        panic!("expected r4 pending");
    };
    let EffortWriteOutcome::PendingRpc(r5) =
        c.set_model_option_for_view(10, OptionToggle::Ultrafast(true), 7)
    else {
        panic!("expected r5 pending");
    };
    c.record_option_write_outcome(r5, true);
    c.record_option_write_outcome(r4, false);
    assert_eq!(c.tabs[0].chat.service_tier, "ultrafast");

    // 4. Rebound tab is untouched and untracked RPCs emit no outcomes.
    let EffortWriteOutcome::PendingRpc(r6) =
        c.set_model_option_for_view(10, OptionToggle::Fast(false), 7)
    else {
        panic!("expected r6 pending");
    };
    let _ = c.take_option_write_outcomes();
    c.tabs[0].binding = 99;
    c.record_option_write_outcome(r6, false);
    c.record_option_write_outcome(99_999, true);
    assert_eq!(c.tabs[0].chat.service_tier, "normal");
    assert!(c.take_option_write_outcomes().is_empty());

    // 5. Selective drains leave other windows' outcomes intact for option and model picks.
    c.tabs[0].binding = 7;
    let EffortWriteOutcome::PendingRpc(r7) =
        c.set_model_option_for_view(10, OptionToggle::Fast(true), 7)
    else {
        panic!("expected r7 pending");
    };
    c.record_option_write_outcome(r7, true);
    let other: std::collections::HashSet<_> = [(99, 1, 1)].into_iter().collect();
    assert!(c.take_matching_option_write_outcomes(&other).is_empty());
    let owner: std::collections::HashSet<_> = [(10, 7, r7)].into_iter().collect();
    let got = c.take_matching_option_write_outcomes(&owner);
    assert_eq!(got.len(), 1);
    assert!(got[0].accepted);
    assert!(c.take_option_write_outcomes().is_empty());

    c.select(0);
    c.record_model_pick_outcome(41, 7, &mdl("openai", "gpt-test"), true);
    assert!(c.take_matching_model_pick_outcomes(&other).is_empty());
    let m_owner: std::collections::HashSet<_> = [(10, 7, 41)].into_iter().collect();
    assert_eq!(c.take_matching_model_pick_outcomes(&m_owner).len(), 1);
    assert!(c.take_model_pick_outcomes().is_empty());
}

/// Only a stored `false` turns "Resume last session" off, and nothing is known before the answer.
#[test]
fn resume_last_session_follows_the_gateway_setting() {
    let (mut c, mut rx) = online();
    assert_eq!(c.resume_last_session, None);
    for (display, want) in [
        (json!({"resume_last_session": false}), false),
        (json!({"resume_last_session": true}), true),
        (json!({"resume_last_session": "false"}), true),
        (json!({}), true),
    ] {
        c.refresh_display_prefs();
        let (id, _, _) = rpc(&mut rx);
        let result = Ok(json!({"config": {"display": display}}));
        c.event(Event::Result { id, result });
        assert_eq!(c.resume_last_session, Some(want), "{display}");
    }
}

/// The default project folder is sent as a default, and a chat's own folder replaces it.
#[test]
fn new_chat_starts_in_the_default_folder() {
    let create = |own: bool, folder: Option<&str>| {
        let (mut c, mut rx) = online();
        c.connection = Some(Connection {
            url: "https://away.example".into(),
            ..Default::default()
        });
        c.share_default_directory(std::sync::Arc::new(std::sync::RwLock::new(
            folder.map(str::to_owned),
        )));
        c.new_tab();
        if own {
            let (gateway, profile) = ("https://away.example".into(), c.profile().to_owned());
            c.draft_directory = Some(ProjectDirectory {
                gateway,
                profile,
                path: "/srv/own".into(),
            });
        }
        let shown = c.tab_folder(&c.tabs[c.selected]);
        c.draft = "hi".into();
        c.send();
        let (_, method, params) = rpc(&mut rx);
        assert_eq!(method, "session.create");
        assert_eq!(shown.as_deref(), params["cwd"].as_str());
        (params["cwd"].clone(), params["cwd_explicit"].clone())
    };
    let default = Some("/srv/default");
    assert_eq!(
        create(false, default),
        (json!("/srv/default"), json!(false))
    );
    assert_eq!(create(true, default), (json!("/srv/own"), json!(true)));
    assert_eq!(create(false, None), (Value::Null, Value::Null));
}
