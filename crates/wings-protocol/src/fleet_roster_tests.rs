use super::*;
fn src(id: &str, kind: &str, label: &str, names: &str) -> RosterSourceInput {
    let profiles = names
        .split_whitespace()
        .map(RosterProfileInput::from_profile)
        .collect();
    RosterSourceInput {
        connection_id: id.into(),
        connection_kind: kind.into(),
        connection_label: label.into(),
        reachable: true,
        profiles,
        ..Default::default()
    }
}
// Slug/union/dedup/disambiguation/deferred/cloud/redaction tests live in
// `sidebar_model::fleet_tests` (prefixed `fleet_roster_`) to keep this module <= 800 LOC.
#[test]
fn to_desktop_json_matches_exact_contract_and_sanitizes_credentials() {
    let mut local = src("local", "local", "This device", "default plain");
    local.install_id = Some(" inst-1 ".into());
    let o = |s: &str| Some(s.into());
    let p0 = &mut local.profiles[0];
    (p0.profile, p0.target_profile, p0.display_name, p0.title) =
        (" default ".into(), o("  "), o("  Hermes  "), o("Primary"));
    (p0.has_avatar, p0.color, p0.shape, p0.image_kind) =
        (true, o("#8b5cf6"), o("blobatar::sun"), o("shape"));
    let p1 = &mut local.profiles[1];
    (p1.target_profile, p1.display_name, p1.title, p1.shape) =
        (o("backend-plain"), o("   "), o(""), o(" "));
    let remote = RosterSourceInput {
        connection_id: "vps".into(),
        connection_kind: "remote".into(),
        connection_label: "https://alice:pw123@gw.example.test:8642/api?token=tok_val#f".into(),
        install_id: Some(" ".into()),
        needs_sign_in: true,
        error: Some("GET https://bob:pw456@gw.example.test/api?api_key=k99 failed; Authorization: Bearer my-secret-token token=abc123\nretry".into()),
        ..Default::default()
    };
    let mut ssh = src("ssh-box", "ssh", "Studio: Home", "");
    (ssh.reachable, ssh.deferred) = (false, true);
    let (a_js, s_js) = build_fleet_roster(&[local, remote, ssh], "local").to_desktop_json();
    assert_eq!(
        a_js,
        json!([
            { "connectionId": "local", "connectionKind": "local", "connectionLabel": "This device",
              "profile": "default", "targetProfile": "default", "handle": "default", "reachable": true,
              "profileMetadata": { "display_name": "Hermes", "title": "Primary", "has_avatar": true,
                "ui_meta": { "hermes-bots": { "color": "#8b5cf6", "shape": "blobatar::sun", "imageKind": "shape" } } } },
            { "connectionId": "local", "connectionKind": "local", "connectionLabel": "This device",
              "profile": "plain", "targetProfile": "backend-plain", "handle": "plain", "reachable": true }
        ])
    );
    assert_eq!(
        s_js,
        json!([
            { "connectionId": "local", "label": "This device", "kind": "local", "reachable": true, "installId": "inst-1" },
            { "connectionId": "vps", "label": "https://gw.example.test:8642/api", "kind": "remote",
              "reachable": false, "needsSignIn": true,
              "error": "GET https://gw.example.test/api failed; Authorization: Bearer [redacted] token=[redacted] retry" },
            { "connectionId": "ssh-box", "label": "Studio: Home", "kind": "ssh", "reachable": false, "error": "connect-on-demand" }
        ])
    );
    let raw = s_js.to_string();
    for bad in "alice pw123 tok_val bob pw456 k99 my-secret-token abc123 deferred".split(' ') {
        assert!(!raw.contains(bad), "unexpected substring: {bad}");
    }
    assert_eq!(sanitize_error(Some(&"x".repeat(900))).unwrap().len(), 800);
}
#[test]
fn enforces_caps_linear_handles_cloud_url_hygiene_and_backslash_redaction() {
    let h = "demo.agents.nousresearch.com";
    let bad_urls = format!(
        "https://{h}\\@e.invalid|https://demo\t.agents.nousresearch.com|\
        https://demo.agents\r\n.nousresearch.com|https://{h}/a\x01b|\
        https://{h}/a\x7fb|https://..agents.nousresearch.com|\
        javascript://{h}/%0a1|file://{h}/x"
    );
    assert!(bad_urls.split('|').all(|u| !is_hermes_cloud_url(u)));
    assert!(is_hermes_cloud_url(&format!("wss://{h}/ws")));
    let u = "synthU";
    let raw = format!("https://{u}:9876\\@e.invalid/p?k=q X-Hermes-Gateway-Ticket: gwTkt");
    let bs = sanitize_text(&raw);
    assert!(!bs.contains(u) && !bs.contains("9876") && !bs.contains("gwTkt"));
    assert_eq!(
        bs,
        "https://e.invalid/p X-Hermes-Gateway-Ticket: [redacted]"
    );
    let (mut used, mut next) = (HashSet::new(), HashMap::new());
    assert_eq!(unique_handle("a-2".into(), &mut used, &mut next), "a-2");
    let mut uh = || unique_handle("a".into(), &mut used, &mut next);
    assert_eq!([uh(), uh(), uh(), uh()], ["a", "a-3", "a-4", "a-5"]);
    for i in 6..=10_000 {
        assert_eq!(uh(), format!("a-{i}"));
    }
    let mk_p = |n| {
        (0..n)
            .map(|i| RosterProfileInput::from_profile(format!("p{i}")))
            .collect()
    };
    let ms: Vec<_> = (0..MAX_ROSTER_SOURCES + 5)
        .map(|i| src(&format!("s{i}"), "remote", "Mac", "default"))
        .collect();
    let r = build_fleet_roster(&ms, "s0");
    assert_eq!(
        (r.sources.len(), r.agents.len(), r.partial),
        (256, 256, false)
    );
    let mut wide = src("s0", "remote", "Mac", "");
    wide.profiles = mk_p(MAX_PROFILES_PER_SOURCE + 5);
    assert_eq!(build_fleet_roster(&[wide], "s0").agents.len(), 256);
    let dense: Vec<_> = (0..20)
        .map(|s| RosterSourceInput {
            profiles: mk_p(256),
            ..src(&format!("s{s}"), "remote", "M", "")
        })
        .collect();
    assert_eq!(
        build_fleet_roster(&dense, "s0").agents.len(),
        MAX_ROSTER_AGENTS
    );
}
