//! Additional `fleet_roster` public-API unit tests (kept under `sidebar_model/`
//! so `crates/wings-protocol/src/fleet_roster.rs` remains <= 800 LOC). All test
//! names start with `fleet_roster_` so `cargo test -- fleet_roster` executes them.

use crate::fleet_roster::{
    CLOUD_MACHINE_TOOLTIP, CONNECT_ON_DEMAND, FleetRoster, FleetRosterSource, RosterProfileInput,
    RosterSourceInput, agent_handle, build_fleet_roster, is_cloud_machine_row, is_hermes_cloud_url,
    label_slug,
};

fn src(id: &str, kind: &str, label: &str, names: &str) -> RosterSourceInput {
    RosterSourceInput {
        connection_id: id.into(),
        connection_kind: kind.into(),
        connection_label: label.into(),
        reachable: true,
        profiles: names
            .split_whitespace()
            .map(RosterProfileInput::from_profile)
            .collect(),
        ..Default::default()
    }
}

fn wi(mut s: RosterSourceInput, id: &str) -> RosterSourceInput {
    s.install_id = Some(id.into());
    s
}

fn h(r: &FleetRoster) -> Vec<&str> {
    r.agents.iter().map(|a| a.handle.as_str()).collect()
}

fn w(s: &str) -> Vec<&str> {
    s.split_whitespace().collect()
}

#[test]
fn fleet_roster_empty_and_single_machine_passthrough() {
    let empty = build_fleet_roster(&[], "local");
    assert!(empty.agents.is_empty() && empty.sources.is_empty() && !empty.partial);
    let mut local = src("local", "local", "This device", "default atlas");
    local.profiles[0].display_name = Some("Hermes".into());
    local.profiles[0].title = Some("Primary".into());
    let r = build_fleet_roster(&[local], "local");
    assert!(!r.partial && r.sources.len() == 1 && h(&r) == w("default atlas"));
    assert_eq!(r.agents[0].target_profile, "default");
    let mut blank = src(" ", " ", " ", "");
    blank.profiles.push(RosterProfileInput::from_profile(" "));
    let b = build_fleet_roster(&[blank], "");
    assert_eq!(&b.sources[0].connection_id, "local");
    assert_eq!(&b.sources[0].kind, "local");
    assert_eq!(&b.sources[0].label, "This device");
    assert_eq!(&b.agents[0].profile, "default");
}

#[test]
fn fleet_roster_multi_machine_six_plus_three_union_and_primary_first() {
    let remote = wi(src("studio", "ssh", "Studio", "alpha beta gamma"), "j");
    let local = wi(src("local", "local", "Mac", "default a1 a2 a3 a4 a5"), "m");
    let r = build_fleet_roster(&[remote, local], "local");
    assert!(!r.partial && r.agents.len() == 9);
    assert_eq!(&r.sources[0].connection_id, "local");
    assert_eq!(&r.sources[1].connection_id, "studio");
    assert_eq!(h(&r), w("default a1 a2 a3 a4 a5 alpha beta gamma"));
    assert_eq!(&r.agents[6].connection_id, "studio");
}

#[test]
fn fleet_roster_install_id_dedup_primary_kind_priority_and_isolation() {
    let a = wi(src("local-box", "local", "Local Box", "default res"), "x");
    let b = wi(src("spark-ts", "remote", "Spark TS", "default res"), "x");
    let r = build_fleet_roster(&[a, b], "spark-ts");
    assert!(r.agents.len() == 2 && r.agents.iter().all(|e| e.connection_id == "spark-ts"));
    assert_eq!(h(&r), w("default res"));

    let mk = |id, kind| wi(src(id, kind, id, "default"), "aaa");
    let (cl, rm, tun) = (mk("cl", "cloud"), mk("rm", "remote"), mk("tun", "ssh"));
    let all = build_fleet_roster(
        &[cl.clone(), rm.clone(), tun.clone(), mk("loc", "local")],
        "other",
    );
    let no_loc = build_fleet_roster(&[cl, rm, tun], "other");
    let tie = build_fleet_roster(&[mk("r1", "remote"), mk("r2", "remote")], "");
    assert_eq!(&all.agents[0].connection_id, "loc");
    assert_eq!(&no_loc.agents[0].connection_id, "tun");
    assert_eq!(&tie.agents[0].connection_id, "r1");

    let s1 = wi(src("spark", "remote", "Spark", "default"), "aaa");
    let s2 = wi(src("ts", "remote", "Spark TS", "default"), "  ");
    let mixed = build_fleet_roster(&[s1, s2], "spark");
    assert!(mixed.agents.len() == 2 && mixed.sources[1].install_id.is_none());
}

#[test]
fn fleet_roster_duplicate_default_disambiguation_and_collision_suffix() {
    let mac = wi(src("local", "local", "Mac", "default local-only"), "m1");
    let studio = wi(src("studio", "ssh", "Studio", "default remote-only"), "j1");
    let r = build_fleet_roster(&[mac, studio], "local");
    assert_eq!(
        h(&r),
        w("default-mac local-only default-studio remote-only")
    );

    let c1 = src("c1", "remote", "Mac Mini", "default");
    let c2 = src("c2", "remote", "Mac-Mini", "default");
    let c3 = src("c3", "remote", "mac mini!", "default");
    let c = build_fleet_roster(&[c1, c2, c3], "c1");
    assert_eq!(
        h(&c),
        w("default-mac-mini default-mac-mini-2 default-mac-mini-3")
    );

    let d1 = src("local", "local", "Mac", "default research default");
    let d2 = src("local", "local", "Mac", "research");
    assert_eq!(
        h(&build_fleet_roster(&[d1, d2], "local")),
        w("default research")
    );
}

#[test]
fn fleet_roster_cloud_and_redaction_edge_cases() {
    assert_eq!(CLOUD_MACHINE_TOOLTIP, "Hermes Cloud Machine");
    assert!(is_hermes_cloud_url("https://demo.agents.nousresearch.com"));
    assert!(is_hermes_cloud_url(
        "https://DEMO.agents.staging-nousresearch.com:443/"
    ));
    assert!(!is_hermes_cloud_url("https://agents.nousresearch.com"));
    assert!(!is_hermes_cloud_url("https://evil-nousresearch.com"));
    assert!(is_cloud_machine_row("cloud", None, None, None));
    assert!(is_cloud_machine_row(
        "remote",
        Some("https://a.agents.nousresearch.com"),
        None,
        None
    ));
    assert!(is_cloud_machine_row(
        "remote",
        None,
        Some("acct"),
        Some("mach")
    ));
    assert!(!is_cloud_machine_row("remote", None, Some("acct"), None));
    let mut s = FleetRosterSource {
        kind: "cloud".into(),
        reachable: true,
        ..Default::default()
    };
    assert!(s.is_cloud() && s.is_searchable());
    s.needs_sign_in = true;
    assert!(!s.is_searchable());
    // Trailing dash/slug and handle collision between existing profile and disambiguated handle.
    let m1 = src("local", "local", "Mac", "default default-studio");
    let m2 = src("studio", "remote", "Studio", "default");
    assert_eq!(
        h(&build_fleet_roster(&[m1, m2], "local")),
        w("default-mac default-studio default-studio-2")
    );
}

#[test]
fn fleet_roster_token_prose_preserved_while_secrets_redacted() {
    let clean = |msg: &str| {
        let mut s = src("r", "remote", "Remote", "");
        s.error = Some(msg.into());
        build_fleet_roster(&[s], "local").sources[0]
            .error
            .clone()
            .unwrap()
    };
    for prose in [
        "token expired",
        "token expired.",
        "token invalid",
        "missing token",
        "invalid token for user",
        "error: token revoked (401)",
        "invalid token. Retry",
        "invalid token, Retry",
        "token \"expired\"",
    ] {
        assert_eq!(clean(prose), prose, "over-redacted prose: {prose:?}");
    }
    for (input, want) in [
        (
            "Authorization: Token secret_abc123",
            "Authorization: Token [redacted]",
        ),
        (
            "Authorization: Token plain",
            "Authorization: Token [redacted]",
        ),
        (
            "Proxy-Authorization: Token plain",
            "Proxy-Authorization: Token [redacted]",
        ),
        (
            "Authorization:Token plain",
            "Authorization:Token [redacted]",
        ),
        ("Token sk-12345", "Token [redacted]"),
        ("token tok_99", "token [redacted]"),
        ("token AbcDef", "token [redacted]"),
        ("token hdr.payload.sig", "token [redacted]"),
        ("token abcdefghijkl", "token [redacted]"),
        ("Token \"sk-12345\"", "Token \"[redacted]\""),
        ("token=plain", "token=[redacted]"),
        ("token: plain", "token: [redacted]"),
        ("Bearer plain", "Bearer [redacted]"),
        ("Basic plain", "Basic [redacted]"),
    ] {
        assert_eq!(clean(input), want, "input: {input:?}");
    }
}

#[test]
fn fleet_roster_label_slug_and_agent_handle_match_upstream() {
    assert_eq!(label_slug("This device"), "this-device");
    assert_eq!(label_slug("Work Laptop"), "work-laptop");
    assert_eq!(label_slug("  Mac__Mini (2)!  "), "mac-mini-2");
    assert_eq!(label_slug(""), "connection");
    assert_eq!(label_slug("   ---!!!   "), "connection");
    assert_eq!(label_slug(&"a".repeat(60)).len(), 48);
    assert_eq!(agent_handle("research", "Homelab", false), "research");
    let h1 = agent_handle("research", "Homelab", true);
    let h2 = agent_handle("research", "Work Laptop", true);
    assert_eq!((&*h1, &*h2), ("research-homelab", "research-work-laptop"));
    assert_eq!(agent_handle("", "Homelab", false), "default");
    assert_eq!(agent_handle("   ", "Mac", true), "default-mac");
}

#[test]
fn fleet_roster_deferred_connect_on_demand_vs_unreachable_partial() {
    let local = src("local", "local", "This device", "default");
    let mut ssh_def = src("ssh-1", "ssh", "Studio", "");
    (ssh_def.reachable, ssh_def.deferred) = (false, true);
    let mut cloud_def = src("cloud-1", "cloud", "Cloud", "default");
    (cloud_def.reachable, cloud_def.error) = (false, Some("  connect-on-demand  ".into()));
    let ok = build_fleet_roster(&[local.clone(), ssh_def, cloud_def], "local");
    let cod = Some(CONNECT_ON_DEMAND);
    assert!(!ok.partial);
    assert!(ok.sources[1].deferred && ok.sources[1].error.as_deref() == cod);
    assert!(ok.sources[2].deferred && ok.sources[2].error.as_deref() == cod);

    let mut down = src("dead", "remote", "Dead Box", "");
    (down.reachable, down.error) = (false, Some("connection refused".into()));
    assert!(build_fleet_roster(&[local.clone(), down], "local").partial);

    let mut flaky = src("flaky", "remote", "Flaky", "");
    flaky.error = Some("timeout".into());
    assert!(build_fleet_roster(&[local.clone(), flaky], "local").partial);

    let mut blank = src("clean", "remote", "Clean", "");
    blank.error = Some("  \n\t ".into());
    let clean = build_fleet_roster(&[local, blank], "local");
    assert!(!clean.partial && clean.sources[1].error.is_none());
}

#[test]
fn fleet_roster_redacts_relative_query_nested_kv_header_after_token_and_auth_schemes() {
    let clean = |msg: &str| {
        let mut s = src("r", "remote", "Remote", "");
        s.error = Some(msg.into());
        build_fleet_roster(&[s], "local").sources[0]
            .error
            .clone()
            .unwrap()
    };
    for (input, want) in [
        (
            "missing token Authorization: secVal1",
            "missing token Authorization: [redacted]",
        ),
        (
            "invalid token X-Api-Key: secVal2",
            "invalid token X-Api-Key: [redacted]",
        ),
        ("token Cookie: sidVal3", "token Cookie: [redacted]"),
        (
            "GET /api/ws?token=wsTok4 failed",
            "GET /api/ws?token=[redacted] failed",
        ),
        (
            "GET /cb#access_token=fragTok5&ok=1",
            "GET /cb#access_token=[redacted]&ok=1",
        ),
        (
            "GET /api/ws?ticket=tktVal6",
            "GET /api/ws?ticket=[redacted]",
        ),
        ("error:token=nestTok7", "error:token=[redacted]"),
        (
            r#"{"msg":"token=jsonNest9"}"#,
            r#"{"msg":"token=[redacted]"}"#,
        ),
        (
            "error:Authorization:ApiKey nestK0",
            "error:Authorization:ApiKey [redacted]",
        ),
        ("caf\u{00e9}:token=utfTok8", "caf\u{00e9}:token=[redacted]"),
        (
            "Authorization: ApiKey keyVal9",
            "Authorization: ApiKey [redacted]",
        ),
        (
            "Authorization: DPoP proofVal0",
            "Authorization: DPoP [redacted]",
        ),
        (
            "Authorization:ApiKey compactKey1",
            "Authorization:ApiKey [redacted]",
        ),
        ("password: digest", "password: [redacted]"),
        ("password=digest", "password=[redacted]"),
        ("oauth expired", "oauth expired"),
        ("digest mismatch", "digest mismatch"),
        (
            "CF-Access-Client-Secret: cfSec2 api-key=akDash3 ws-ticket=wtDash4",
            "CF-Access-Client-Secret: [redacted] api-key=[redacted] ws-ticket=[redacted]",
        ),
        ("token tok:colon9", "token [redacted]"),
    ] {
        assert_eq!(clean(input), want, "input: {input:?}");
    }
}
