use std::rc::Rc;

use super::*;

fn row(kind: &str, action: &str, state: &str) -> ConnectionTargetItem {
    ConnectionTargetItem {
        name: "gmail".into(),
        kind: kind.into(),
        action: action.into(),
        state: state.into(),
        ..ConnectionTargetItem::default()
    }
}

#[test]
fn only_plain_https_links_open() {
    assert!(safe_link("https://auth.example.com/x?y=1").is_some());
    for bad in [
        "",
        "http://auth.example.com",
        "https://user:pw@example.com/",
        "https://good.com@evil.example/",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "hermes://plugin/install",
    ] {
        assert_eq!(safe_link(bad), None, "{bad}");
    }
}

#[test]
fn each_state_offers_its_one_verb() {
    use ConnectionVerb as V;
    let n = || "gmail".to_owned();
    let linked = |mut t: ConnectionTargetItem| {
        t.connect_url = "https://auth.example.com/x".into();
        t
    };
    let hostile = |mut t: ConnectionTargetItem| {
        t.connect_url = "javascript:alert(1)".into();
        t
    };
    let secret = |mut t: ConnectionTargetItem| {
        t.needs_setup = true;
        t
    };
    let card = ConnectionCard::default();
    for (target, verb) in [
        (row("connector", "connect", "pending"), None),
        (
            linked(row("connector", "connect", "pending")),
            Some(V::OpenLink(n())),
        ),
        (hostile(row("connector", "connect", "initiated")), None),
        (row("connector", "connect", "failed"), Some(V::Reissue(n()))),
        (
            row("connector", "connect", "expired"),
            Some(V::Reissue(n())),
        ),
        (row("connector", "connect", "connected"), None),
        (row("connector", "connect", "skipped"), None),
        (row("mcp", "install", "pending"), Some(V::Approve(n()))),
        (
            secret(row("mcp", "install", "pending")),
            Some(V::Setup(n())),
        ),
        (row("mcp", "install", "initiated"), None),
        (row("plugin", "install", "pending"), Some(V::Approve(n()))),
        (row("skill", "install", "failed"), Some(V::Approve(n()))),
        (row("plugin", "install", "initiated"), None),
        (row("plugin", "install", "connected"), None),
    ] {
        assert_eq!(card.verb(&target), verb, "{target:?}");
        let settled = ConnectionCard {
            settled: true,
            ..ConnectionCard::default()
        };
        assert_eq!(settled.verb(&target), None);
        let sending = ConnectionTargetItem {
            sending: true,
            ..target
        };
        assert_eq!(card.verb(&sending), None);
    }
}

#[test]
fn not_now_never_declines_an_install_that_runs() {
    let named = |name: &str, state: &str| ConnectionTargetItem {
        name: name.into(),
        ..row("plugin", "install", state)
    };
    let card = ConnectionCard {
        targets: vec![
            named("a", "pending"),
            named("b", "initiated"),
            named("c", "connected"),
            named("d", "failed"),
        ],
        ..ConnectionCard::default()
    };
    assert_eq!(card.skippable(), ["a"]);
}

#[test]
fn app_names_read_well() {
    for (slug, name) in [
        ("googlecalendar", "Google Calendar"),
        ("my_mcp-server", "My MCP Server"),
        ("gmail", "Gmail"),
        ("", ""),
    ] {
        assert_eq!(app_title(slug), name);
    }
}

#[test]
fn every_state_draws_in_both_themes() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let ui = ConnectionUi {
        opened: [row_key("op", "gmail")].into(),
        ..ConnectionUi::default()
    };
    for theme in [Theme::dark(), Theme::light()] {
        for kind in ["connector", "mcp", "plugin", "skill", "unknown"] {
            for state in [
                "pending",
                "initiated",
                "connected",
                "failed",
                "expired",
                "skipped",
                "odd",
            ] {
                for settled in [false, true] {
                    let card = ConnectionCard {
                        op_id: "op".into(),
                        settled,
                        targets: vec![row(kind, "install", state)],
                        ..ConnectionCard::default()
                    };
                    let _ = render(&card, &ui, &theme, &handler);
                }
            }
        }
        let offer = ConnectionCard {
            display: Some(vec!["gmail".into()]),
            ..ConnectionCard::default()
        };
        let _ = render(&offer, &ui, &theme, &handler);
    }
}
