//! Tests for initial agent adoption, monotonic roster gating, and profile-state resets.
use super::*;
use tokio::sync::mpsc::UnboundedReceiver;

fn row(name: &str, is_default: bool) -> Value {
    json!({
        "name": name,
        "is_default": is_default,
        "canonical_session": null,
        "worker_session": null,
        "last_session": null,
    })
}

fn roster_payload(rows: &[(&str, bool)]) -> Value {
    json!({ "profiles": rows.iter().map(|&(n, d)| row(n, d)).collect::<Vec<_>>() })
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn take_roster_id(rx: &mut UnboundedReceiver<Command>) -> u64 {
    drain_rpcs(rx)
        .into_iter()
        .find_map(|(id, method, _)| (method == "profiles.list").then_some(id))
        .unwrap()
}

fn boot_with_rpcs(
    profile: &str,
) -> (
    Client,
    UnboundedReceiver<Command>,
    Vec<(u64, String, Value)>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    let cn = Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        profile: profile.into(),
        ..Default::default()
    };
    c.connect(cn);
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let rpcs = drain_rpcs(&mut rx);
    (c, rx, rpcs)
}

fn boot(profile: &str) -> (Client, UnboundedReceiver<Command>, u64) {
    let (c, rx, rpcs) = boot_with_rpcs(profile);
    let id = rpcs
        .into_iter()
        .find_map(|(id, method, _)| (method == "profiles.list").then_some(id))
        .unwrap();
    (c, rx, id)
}

fn deliver_roster(c: &mut Client, id: u64, payload: Value) {
    c.event(Event::Result {
        id,
        result: Ok(payload),
    });
}

fn sample_dir() -> ProjectDirectory {
    ProjectDirectory {
        gateway: "http://127.0.0.1:1".into(),
        profile: "default".into(),
        path: "/tmp/proj".into(),
    }
}

#[test]
fn first_roster_adopts_served_default_for_fresh_tab_only() {
    let list = roster_payload(&[("atlas", false), ("hermes", true), ("scout", false)]);
    let (mut c, mut rx, id) = boot("default");
    deliver_roster(&mut c, id, list.clone());
    assert_eq!(c.profile(), "hermes");
    assert_eq!(c.tabs[0].profile, "hermes");
    assert_eq!(c.phase, Phase::Connecting);
    assert!(c.tabs.len() == 1 && c.tabs[0].error.is_empty() && c.parked.is_empty());
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(cn)) if cn.profile == "hermes"));

    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert!(c.idle() && c.agent_profiles() == ["atlas", "hermes", "scout"]);

    let id_rm = take_roster_id(&mut rx);
    c.tabs[0].chat.id = "live-1".into();
    deliver_roster(
        &mut c,
        id_rm,
        roster_payload(&[("atlas", false), ("scout", false)]),
    );
    assert_eq!(c.profile(), "hermes");
    assert_eq!(c.tabs[0].profile, "hermes");
    assert!(c.tabs[0].error.contains("unavailable") && rx.try_recv().is_err());

    let (mut c2, mut rx2, id2) = boot("default");
    deliver_roster(
        &mut c2,
        id2,
        roster_payload(&[("atlas", false), ("hermes", false), ("scout", false)]),
    );
    assert_eq!(c2.profile(), "atlas");
    assert!(matches!(rx2.try_recv(), Ok(Command::Connect(cn)) if cn.profile == "atlas"));

    let (mut s, mut rxs, ids) = boot("default");
    deliver_roster(
        &mut s,
        ids,
        roster_payload(&[("default", false), ("hermes", true)]),
    );
    assert_eq!(s.profile(), "default");
    assert!(s.tabs[0].error.is_empty() && rxs.try_recv().is_err());

    s.refresh_agents();
    let ids2 = take_roster_id(&mut rxs);
    deliver_roster(&mut s, ids2, list.clone());
    assert_eq!(s.profile(), "default");
    assert!(s.tabs[0].error.contains("unavailable") && rxs.try_recv().is_err());

    for (prof, sid, draft) in [
        ("default", "s-1", ""),
        ("default", "", "unsent"),
        ("removed", "", ""),
    ] {
        let (mut t, mut rxt, idt) = boot(prof);
        t.tabs[0].chat.id = sid.into();
        t.tabs[0].draft = draft.into();
        deliver_roster(&mut t, idt, list.clone());
        assert_eq!(t.profile(), prof);
        assert!(t.tabs[0].error.contains("unavailable") && rxt.try_recv().is_err());
    }
}

#[test]
fn monotonic_roster_guard_does_not_rearm_after_empty_or_reconnect() {
    let hermes = roster_payload(&[("hermes", true)]);
    let default_only = roster_payload(&[("default", true)]);
    let empty = roster_payload(&[]);

    // ["default"] -> [] -> ["hermes"] via Event::Result must not re-arm adoption.
    let (mut c, mut rx, id1) = boot("default");
    deliver_roster(&mut c, id1, default_only.clone());
    assert_eq!(c.profile(), "default");
    c.refresh_agents();
    let id2 = take_roster_id(&mut rx);
    deliver_roster(&mut c, id2, empty.clone());
    assert!(c.agent_profiles().is_empty() && c.tabs[0].error.contains("unavailable"));
    c.tabs[0].error.clear();
    c.refresh_agents();
    let id3 = take_roster_id(&mut rx);
    deliver_roster(&mut c, id3, hermes.clone());
    assert_eq!(c.profile(), "default");
    assert_eq!(c.tabs[0].profile, "default");
    assert!(c.tabs[0].error.contains("unavailable") && rx.try_recv().is_err());

    // Direct roster() calls without Event::Result are also monotonic.
    let (mut d, mut rxd, _) = boot("default");
    d.roster(&default_only);
    d.roster(&empty);
    d.tabs[0].error.clear();
    d.roster(&hermes);
    assert_eq!(d.profile(), "default");
    assert!(d.tabs[0].error.contains("unavailable") && rxd.try_recv().is_err());

    // Initial valid empty roster [] still marks roster_seen, so a later ["hermes"] does not adopt.
    let (mut e, mut rxe, ide1) = boot("default");
    deliver_roster(&mut e, ide1, empty);
    assert!(e.tabs[0].error.contains("unavailable"));
    e.refresh_agents();
    let ide2 = take_roster_id(&mut rxe);
    deliver_roster(&mut e, ide2, hermes.clone());
    assert_eq!(e.profile(), "default");
    assert!(rxe.try_recv().is_err());

    // A malformed payload without a "profiles" array does not apply or arm roster_seen.
    let (mut m, mut rxm, idm1) = boot("default");
    deliver_roster(&mut m, idm1, json!({}));
    m.refresh_agents();
    let idm2 = take_roster_id(&mut rxm);
    deliver_roster(&mut m, idm2, hermes.clone());
    assert_eq!(m.profile(), "hermes");
    assert!(matches!(rxm.try_recv(), Ok(Command::Connect(cn)) if cn.profile == "hermes"));

    // Reconnect and retarget after seeing a roster stay disarmed.
    let (mut r, mut rxr, idr1) = boot("default");
    deliver_roster(&mut r, idr1, default_only);
    r.event(Event::Disconnected("Gateway stopped responding".into()));
    r.reconnect();
    assert!(matches!(rxr.try_recv(), Ok(Command::Connect(cn)) if cn.profile == "default"));
    r.event(Event::Connecting(String::new()));
    r.event(Event::Connected);
    let idr2 = take_roster_id(&mut rxr);
    deliver_roster(&mut r, idr2, hermes.clone());
    assert_eq!(r.profile(), "default");
    assert!(rxr.try_recv().is_err());

    assert!(
        r.retarget("http://127.0.0.1:2".into(), "tok2".into(), false)
            .is_some()
    );
    assert!(matches!(rxr.try_recv(), Ok(Command::Connect(cn)) if cn.profile == "default"));
    r.event(Event::Connecting(String::new()));
    r.event(Event::Connected);
    let idr3 = take_roster_id(&mut rxr);
    deliver_roster(&mut r, idr3, hermes.clone());
    assert_eq!(r.profile(), "default");
    assert!(rxr.try_recv().is_err());

    // Disconnect before any roster arrives leaves adoption armed for the reconnect.
    let (mut pre, mut rxp, _) = boot("default");
    pre.event(Event::Disconnected("Gateway stopped responding".into()));
    pre.reconnect();
    let _ = rxp.try_recv();
    pre.event(Event::Connecting(String::new()));
    pre.event(Event::Connected);
    let idp = take_roster_id(&mut rxp);
    deliver_roster(&mut pre, idp, hermes.clone());
    assert_eq!(pre.profile(), "hermes");

    // A brand-new connection after disconnect() resets roster_seen and adopts again.
    r.disconnect();
    let cn = Connection {
        url: "http://127.0.0.1:3".into(),
        token: "tok3".into(),
        profile: "default".into(),
        ..Default::default()
    };
    r.connect(cn);
    let _ = drain_rpcs(&mut rxr);
    r.event(Event::Connecting(String::new()));
    r.event(Event::Connected);
    let idr4 = take_roster_id(&mut rxr);
    deliver_roster(&mut r, idr4, hermes);
    assert_eq!(r.profile(), "hermes");
}

#[test]
fn adopt_clears_cached_per_profile_state() {
    let (mut c, mut rx, rpcs) = boot_with_rpcs("default");
    let find = |method: &str, key: Option<&str>| {
        rpcs.iter()
            .find(|(_, m, p)| m == method && key.is_none_or(|k| p["key"] == k))
            .unwrap()
            .0
    };
    let models_id = find("model.options", None);
    let effort_id = find("config.get", Some("reasoning"));
    let list_id = rpcs
        .iter()
        .find(|(_, m, p)| m == "session.list" && p["scope"] == "stored")
        .unwrap()
        .0;
    let roster_id = find("profiles.list", None);

    c.event(Event::Result {
        id: models_id,
        result: Ok(json!({
            "provider": "p",
            "model": "m",
            "providers": [{
                "slug": "p",
                "models": ["m"],
                "capabilities": { "m": { "reasoning": false, "context_window": 128000 } }
            }]
        })),
    });
    c.event(Event::Result {
        id: effort_id,
        result: Ok(json!({ "key": "reasoning", "value": "high" })),
    });
    c.event(Event::Result {
        id: list_id,
        result: Err("database disk image is corrupt".into()),
    });
    c.replace_list = true;
    c.next_directory = Some(sample_dir());
    c.tabs[0].chat.effort_caps = Some([false; 9]);

    assert_eq!(c.default_effort, "high");
    assert_eq!(c.storage_corrupt.as_deref(), Some("default"));
    assert!(c.effort_options(&c.tabs[0]).is_none());

    deliver_roster(&mut c, roster_id, roster_payload(&[("hermes", true)]));
    assert_eq!(c.profile(), "hermes");
    assert_eq!(c.tabs[0].profile, "hermes");
    assert_eq!(c.phase, Phase::Connecting);
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(cn)) if cn.profile == "hermes"));

    assert_eq!(c.default_effort, "medium");
    assert!(c.next_directory.is_none());
    assert!(c.storage_corrupt.is_none());
    assert!(!c.replace_list);
    assert!(c.tabs[0].chat.effort_caps.is_none());
    assert!(c.tabs[0].error.is_empty());
    assert!(c.models.is_empty() && c.model_catalog.is_empty());
    assert!(c.default_model == Model::default());
    assert!(c.sessions.is_empty() && c.session_extras.is_empty() && c.cursor.is_empty());
    assert!(!c.list_settled && !c.list_failed && c.list_requested);
    assert!(!c.refresh_pending && c.approval_mode.is_none());

    // Confirm effort_catalog's `reasoning: false` entry did not survive onto target.
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let _ = drain_rpcs(&mut rx);
    c.default_model = Model {
        provider: "p".into(),
        model: "m".into(),
    };
    let opts = c.effort_options(&c.tabs[0]);
    assert!(opts.is_some_and(|o| o.checked() == "medium"));
}

#[test]
fn adopt_bails_on_explicit_interactive_state() {
    let hermes = roster_payload(&[("hermes", true)]);
    type Mutate = fn(&mut Client);
    let cases: [(&str, Mutate); 7] = [
        ("search", |c| c.search = "invoice".into()),
        ("query", |c| c.query = "invoice".into()),
        ("draft_directory", |c| {
            c.tabs[0].draft_directory = Some(sample_dir())
        }),
        ("chat.model", |c| {
            c.tabs[0].chat.model = Model {
                provider: "openai".into(),
                model: "gpt-5".into(),
            };
        }),
        ("chat.effort", |c| c.tabs[0].chat.effort = Some("high")),
        ("chat.effort_wire", |c| {
            c.tabs[0].chat.effort_wire = Some("max")
        }),
        ("workspace_mode", |c| {
            c.tabs[0].workspace_mode = WorkspaceMode::Bots
        }),
    ];
    for (label, mutate) in cases {
        let (mut c, mut rx, id) = boot("default");
        mutate(&mut c);
        deliver_roster(&mut c, id, hermes.clone());
        assert_eq!(c.profile(), "default", "case {label} must not adopt");
        assert_eq!(c.tabs[0].profile, "default", "case {label} tab profile");
        assert!(
            c.tabs[0].error.contains("unavailable"),
            "case {label} error"
        );
        assert!(rx.try_recv().is_err(), "case {label} must not redial");
    }
}

#[test]
fn duplicate_is_default_row_does_not_mask_later_unique_default() {
    let (mut c, mut rx, id) = boot("default");
    deliver_roster(
        &mut c,
        id,
        roster_payload(&[
            ("dup", true),
            ("dup", false),
            ("atlas", false),
            ("hermes", true),
        ]),
    );
    assert_eq!(c.agent_profiles(), ["atlas", "hermes"]);
    assert_eq!(c.profile(), "hermes");
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(cn)) if cn.profile == "hermes"));

    let (mut c2, mut rx2, id2) = boot("default");
    deliver_roster(
        &mut c2,
        id2,
        roster_payload(&[("dup", true), ("dup", true), ("atlas", false)]),
    );
    assert_eq!(c2.agent_profiles(), ["atlas"]);
    assert_eq!(c2.profile(), "atlas");
    assert!(matches!(rx2.try_recv(), Ok(Command::Connect(cn)) if cn.profile == "atlas"));
}

#[test]
fn daybreak_is_isolated_per_profile_slot_and_reset_on_adoption() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.tools_test_owner(0, "alpha");
    c.daybreak = true;
    let (tx_b, _rx_b) = tokio::sync::mpsc::unbounded_channel();
    let mut beta = Client::new(tx_b);
    beta.tools_test_owner(1, "beta");
    c.parked.insert(1, Parked::from(beta));
    let mut tab_b = Tab::new(20);
    tab_b.slot = 1;
    tab_b.profile = "beta".into();
    c.tabs.push(tab_b);

    assert!(c.daybreak_for(&c.tabs[0]));
    assert!(!c.daybreak_for(&c.tabs[1]));
    assert!(c.activate(1));
    assert!(!c.daybreak);
    assert!(c.daybreak_for(&c.tabs[0]));
    assert!(!c.daybreak_for(&c.tabs[1]));
    assert!(c.activate(0));
    assert!(c.daybreak);

    // Adopting a different initial profile resets daybreak to false.
    let (mut c3, _rx3, id3) = boot("default");
    c3.daybreak = true;
    deliver_roster(&mut c3, id3, roster_payload(&[("atlas", true)]));
    assert!(!c3.daybreak);
}
