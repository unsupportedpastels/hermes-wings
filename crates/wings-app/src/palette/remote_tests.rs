use gpui::TestAppContext;
use serde_json::json;

use super::*;
use crate::live_client::refetch_tests::harness::wait_until;
use crate::palette::stub_server::StubServer;
use crate::palette::tests::{open, shown};

fn server() -> StubServer {
    StubServer::start(vec![
        (
            "/api/mcp/servers",
            json!({"servers": [{"name": "weather"}, {"name": "atlas"}]}),
        ),
        (
            "/api/env",
            json!({
                "FIRECRAWL_API_KEY": {"category": "tool", "description": "Reads pages", "tools": ["web"],
                    "redacted_value": "synthetic-preview"},
                "MY_THING": {"category": "custom", "description": ""},
                "OPENAI_API_KEY": {"category": "provider", "description": ""},
                "SLACK_BOT_TOKEN": {"category": "messaging", "channel_managed": true},
            }),
        ),
    ])
}

#[test]
fn keys_are_named_as_in_settings_and_values_are_dropped() {
    let keys = parse_keys(&json!({
        "FIRECRAWL_API_KEY": {"category": "tool", "redacted_value": "synthetic-preview"},
        "MY_X_TOKEN": {"category": "custom"},
        "OPENAI_API_KEY": {"category": "provider"},
        "SLACK_BOT_TOKEN": {"category": "messaging", "channel_managed": true},
        "HERMES_LOG_LEVEL": {"category": "setting"},
    }));
    let named: Vec<_> = keys.iter().map(|k| (k.label.as_str(), k.view)).collect();
    let want = [
        ("Firecrawl", "tools"),
        ("Hermes Log Level", "settings"),
        ("MY_X_TOKEN", "custom"),
    ];
    assert_eq!(named, want);
    assert!(!format!("{keys:?}").contains("synthetic-preview"));
}

#[gpui::test]
fn servers_and_keys_are_read_once_and_only_for_a_search(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (win, mut vcx) = open(cx);
    let server = server();
    win.update(&mut vcx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        want(ws, cx);
        assert!(
            ws.palette.remote.task.is_none(),
            "an open palette asks nothing"
        );
        for typed in ["a", "at", "atl"] {
            ws.shell.command_query = typed.into();
            want_with(ws, Some(server.http.clone()), cx);
        }
    })
    .unwrap();
    wait_until(&mut vcx, |vcx| {
        win.read_with(vcx, |ws, _| ws.palette.remote.read_at.is_some())
            .unwrap()
    });
    win.update(&mut vcx, |ws, _, cx| {
        want_with(ws, Some(server.http.clone()), cx);
        assert_eq!(shown(ws)[0].label, "atlas");
        let id = shown(ws)[0].id.clone();
        let route = "/connections?tab=connectors&server=atlas";
        assert_eq!(parse(&id), Some(Row::Route(route.into())));

        ws.shell.command_query = "firecrawl".into();
        let id = shown(ws)[0].id.clone();
        let route = "/settings?tab=keys&kview=tools&key=FIRECRAWL_API_KEY";
        assert_eq!(parse(&id), Some(Row::Route(route.into())));
        ws.shell.open_palette_page(Some(PalettePage::Settings));
        ws.shell.command_query = "firecrawl".into();
        assert_eq!(shown(ws).len(), 1, "Settings lists keys too");
        ws.shell.command_query = "atlas".into();
        assert!(shown(ws).is_empty(), "but not servers");
    })
    .unwrap();
    let mut asked = server.asked();
    asked.sort();
    let want = [
        "GET /api/env?profile=default",
        "GET /api/mcp/servers?profile=default",
    ];
    assert_eq!(asked, want);
}

#[gpui::test]
fn another_agents_lists_are_not_shown(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.palette.remote.scope = Some(scope(ws));
        ws.palette.remote.lists.servers = vec!["atlas".into()];
        ws.shell.command_query = "atlas".into();
        rebuild(ws, cx);
        assert_eq!(shown(ws).len(), 1);
        ws.workspace.active_profile = "ops".into();
        rebuild(ws, cx);
        assert!(shown(ws).is_empty());
    })
    .unwrap();
}

#[test]
fn only_plugins_with_a_row_on_their_page_are_listed() {
    let plugins = parse_plugins(&json!({"plugins": [
        {"name": "Garden", "key": "garden", "source": "user", "description": "Waters"},
        {"name": "Old one"},
        {"name": "Cleanup", "key": "disk-cleanup", "source": "bundled"},
        {"name": "Search", "key": "web/search", "source": "bundled"},
        {"name": "Chat app", "key": "platforms/chat"},
    ]}));
    let keys: Vec<_> = plugins.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(keys, ["garden", "Old one", "disk-cleanup"]);
}

#[gpui::test]
fn an_agent_plugin_opens_its_row_on_the_plugins_page(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.palette.remote.scope = Some(scope(ws));
        let list = json!({"plugins": [{"name": "Garden", "key": "my garden"}]});
        ws.palette.remote.plugins = parse_plugins(&list);
        ws.shell.command_query = "garden".into();
        rebuild(ws, cx);
        let row = shown(ws)[0];
        assert_eq!(row.detail.as_deref(), Some("Agent plugins"));
        let route = "/capabilities?tab=plugins&plugin=my%20garden";
        assert_eq!(parse(&row.id), Some(Row::Route(route.into())));
    })
    .unwrap();
}
