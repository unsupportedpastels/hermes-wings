use std::collections::BTreeMap;

use gpui::Modifiers;
use serde_json::json;

use super::{Contributions, combo, find, is_native, rebound};
use crate::plugin_host::PluginHost;

fn keys(m: &str) -> Modifiers {
    Modifiers {
        control: m.contains('c'),
        platform: m.contains('p'),
        alt: m.contains('a'),
        shift: m.contains('s'),
        function: m.contains('f'),
    }
}

#[test]
fn combinations_match_desktop_and_never_take_typing() {
    for (m, key, mac, want) in [
        ("cs", "Y", false, Some("mod+shift+y")),
        ("ps", "y", true, Some("mod+shift+y")),
        ("c", "g", true, Some("ctrl+g")),
        ("a", "g", false, Some("alt+g")),
        ("", "f5", false, Some("f5")),
        ("", "g", false, None),
        ("s", "g", false, None),
        ("f", "left", true, None),
    ] {
        assert_eq!(combo(keys(m), key, mac).as_deref(), want, "{m} {key}");
    }
    for taken in [
        "mod+k",
        "mod+n",
        "mod+shift+t",
        "mod+1",
        "mod+,",
        "mod+c",
        "ctrl+tab",
    ] {
        assert!(is_native(taken), "{taken}");
    }
    assert!(!is_native("mod+shift+y") && !is_native("alt+g"));
}

fn host() -> PluginHost {
    let mut host = PluginHost::default();
    let key = |plugin: &str, id: &str, combo: &str| {
        json!({ "pluginId": plugin, "id": id, "action": format!("{plugin}.{id}"), "label": id,
            "defaults": [combo] })
    };
    host.contributions = Contributions::parse(&json!({
        "keybinds": [key("a", "one", "mod+shift+y"), key("b", "two", "mod+shift+y"), key("b", "bad/id", "alt+x")],
    }));
    host
}

#[test]
fn rebinding_wins_and_the_first_plugin_keeps_a_shared_combination() {
    let host = host();
    let run = |pressed: &str, own: &str| {
        let own = rebound(Some(&own.to_owned()));
        find(&host, pressed, &own).map(|t| format!("{}.{}", t.plugin, t.id))
    };
    assert_eq!(run("mod+shift+y", "{}").as_deref(), Some("a.one"));
    assert_eq!(run("alt+x", "{}"), None, "an invalid id is dropped");
    let moved = r#"{"a.one":["alt+j"]}"#;
    assert_eq!(run("alt+j", moved).as_deref(), Some("a.one"));
    assert_eq!(run("mod+shift+y", moved).as_deref(), Some("b.two"));
    assert_eq!(
        run("mod+shift+y", r#"{"a.one":[],"b.two":[]}"#),
        None,
        "cleared"
    );
    assert_eq!(run("mod+shift+y", "not json").as_deref(), Some("a.one"));
    assert_eq!(rebound(None), BTreeMap::new());
}

#[test]
fn reports_are_bounded_and_checked() {
    let many: Vec<_> = (0..1000)
        .map(|i| json!({ "pluginId": "p", "id": format!("c{i}"), "label": "x".repeat(500) }))
        .collect();
    let parsed = Contributions::parse(&json!({
        "palette": many,
        "routes": [{ "path": "/ok" }, { "path": "https://evil.test" }, { "path": "/../x" }],
        "titlebar": [{ "pluginId": "p", "id": "same", "text": "T", "area": "titleBar.left" }],
        "status": [{ "pluginId": "p", "id": "same", "text": "S", "side": "left", "clickable": true }],
        "middleware": 1,
    }));
    assert_eq!(parsed.commands.len(), super::MAX_COMMANDS);
    assert_eq!(
        parsed.commands[0].label.chars().count(),
        super::MAX_TEXT_CHARS
    );
    assert!(parsed.draws("/ok?tab=1#x") && !parsed.draws("/ok/deeper") && !parsed.draws("/x"));
    assert_eq!(parsed.chrome.titlebar_tools[0].label, "T");
    assert_eq!(parsed.chrome.status_items[0].id, "same--status");
    assert_eq!(parsed.middleware, 1);
    assert_eq!(Contributions::parse(&json!(null)), Contributions::default());
}

#[test]
fn a_plugin_reorders_and_hides_rail_rows() {
    let parsed = Contributions::parse(&json!({
        "nav": [{ "pluginId": "kb", "id": "board", "label": "Board", "route": "/board" }],
        "navPrefs": [{ "pluginId": "tidy", "id": "p", "order": 0,
            "hide": ["artifacts", 4], "first": ["kb:board", "cron"] }],
    }));
    let mut shell = wings_shell::model::ShellState::default();
    super::apply_snapshot(&mut shell, parsed.chrome.clone());
    assert_eq!(shell.nav_prefs.len(), 1);
    assert_eq!(shell.nav_prefs[0].hide, ["artifacts"]);
    assert_eq!(shell.nav_prefs[0].order, ["kb:board", "cron"]);
    // Nothing new: no repaint. The plugin gone: the rows are back.
    assert!(!super::apply_snapshot(&mut shell, parsed.chrome));
    let gone = Contributions::parse(&json!({}));
    assert!(super::apply_snapshot(&mut shell, gone.chrome));
    assert!(shell.nav_prefs.is_empty());
}
