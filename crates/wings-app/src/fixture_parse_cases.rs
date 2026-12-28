use super::*;
use serde_json::json;

#[test]
fn sample_read_shows_the_requested_range_once() {
    crate::install_test_guards();
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden-state.json"
    );
    let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let rows = fixture["messages"]["chat-rich"].as_array().unwrap();
    let messages = convert_messages(rows, None, 0);
    let read = messages
        .iter()
        .flat_map(|m| &m.tool_calls)
        .find(|call| call.id == "call_rich_read_1")
        .unwrap();
    assert_eq!(read.title, "Read filter.rs L1-80");
    assert_eq!(read.subtitle, None);
    assert_eq!(read.status, ToolCallStatus::Done);
    assert_eq!(read.count_label, None);
    let args: Value = serde_json::from_str(read.args_json.as_deref().unwrap()).unwrap();
    let original: Value = serde_json::from_str(
        rows[1]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(args, original);
}

#[test]
fn read_results_keep_their_own_call_arguments() {
    crate::install_test_guards();
    let calls = json!({"role":"assistant", "tool_calls":[
        {"id":"a","function":{"name":"read_file","arguments":{"path":"src/d","limit":2}}},
        {"id":"b","function":{"name":"read_file","arguments":{"path":"src/plain.rs"}}},
        {"id":"c","function":{"name":"read_file","arguments":{"path":"dir/文.md","offset":17,"limit":4}}}
    ]});
    let result = |id: &str| {
        json!({"role":"tool","tool_call_id":id,"context":"other.rs",
        "args":{"path":"wrong.rs","offset":1},"content":r#"{"content":"51|\n52|"}"#})
    };
    let messages = convert_messages(&[calls, result("c"), result("b"), result("a")], None, 0);
    let tools = &messages[0].tool_calls;
    assert_eq!(tools[0].title, "Read d L51-52");
    assert_eq!(tools[1].title, "Read plain.rs");
    assert_eq!(tools[2].title, "Read 文.md L17-20");
    assert_eq!(tools[0].summary_lines, ["51|", "52|"]);
}
#[test]
fn repo_root_gates_branch() {
    let s = r#"[{"id":"a","git_branch":"m","git_repo_root":null},{"id":"b","git_branch":"m","git_repo_root":" "},{"id":"c","git_branch":"m","git_repo_root":"/r"}]"#;
    let m = build_session_records(&Value::Null, &serde_json::from_str::<Vec<_>>(s).unwrap(), 0);
    assert!(["a", "b", "c"].map(|k| m[k].git_branch.as_deref()) == [None, None, Some("m")]);
    let raw = r#"[{"timestamp":1797550200},{"timestamp":1797550242.5},{"timestamp":0}]"#;
    let ms = convert_messages(&serde_json::from_str::<Vec<_>>(raw).unwrap(), None, 0);
    let got = [Some(1_797_550_200_000), Some(1_797_550_242_500), None];
    assert!(ms.iter().map(|x| x.created_at_ms).eq(got));
}
#[gpui::test]
fn base_commands_match_desktop_order_and_live_handlers(cx: &mut gpui::TestAppContext) {
    macro_rules! b { ($($t:tt)*) => { $($t)* }; }
    b! {
        use {crate::RuntimeOptions as Opt, crate::fixture_loader::LoadedWorkspace as Lw, crate::globals::register_globals, crate::workspace::{ConnectionMode as Cm, WingsWorkspace as Ws}, gpui::VisualTestContext, std::collections::HashSet, wings_shell::model::{NavDestination as D, ShellAction::RunCommand}};
        crate::install_test_guards();
        let (cmds, want) = (base_commands(), "new-chat open-settings open-market open-library open-routines toggle-sidebar toggle-overview toggle-rail switch-skin toggle-theme");
        let ids: Vec<_> = cmds.iter().map(|c| c.id.as_str()).collect();
        assert!(ids == want.split(' ').collect::<Vec<_>>() && ids.iter().copied().collect::<HashSet<_>>().len() == ids.len() && cmds.iter().all(|c| !c.id.starts_with("cmd:") && !c.label.trim().is_empty()));
        assert_eq!(cmds.iter().map(|c| c.category.as_deref().unwrap()).collect::<Vec<_>>(), ["Go to", "Go to", "Go to", "Go to", "Go to", "Commands", "Commands", "Commands", "Appearance", "Appearance"]);
        assert_eq!(cmds.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), [s::COMMAND_CENTER_NAV_NEW_CHAT_TITLE, s::COMMAND_CENTER_NAV_SETTINGS_TITLE, D::Market.label(), s::SIMPLIFIED_AGENTS_LIBRARY, s::CRON_TITLE, s::KEYBINDS_ACTIONS_VIEW_TOGGLE_SIDEBAR, "Toggle Overview", s::KEYBINDS_ACTIONS_VIEW_TOGGLE_PROFILE_RAIL, s::COMMAND_CENTER_CHANGE_THEME, s::KEYBINDS_ACTIONS_APPEARANCE_TOGGLE_MODE]);
        assert_eq!(cmds.iter().map(|c| c.icon.unwrap()).collect::<Vec<_>>(), [Icon::Plus, Icon::SettingsAgent, Icon::Tools, Icon::Package, Icon::Clock, Icon::SidebarLeft, Icon::SidebarRight, Icon::Users, Icon::Sparkle, Icon::Sun]);
        assert_eq!(cmds.iter().map(|c| c.shortcut.join("+")).collect::<Vec<_>>(), ["N", ",", "", "", "", "B", "J", "", "", ""].map(|k| if k.is_empty() { String::new() } else { format!("{}+{k}", if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" }) }));
        cx.update(|cx| register_globals(cx, Opt::default(), None));
        let win = cx.add_window(|_, cx| Ws::from_loaded(Lw::empty(None), Cm::Fixture, Opt::default(), cx));
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, w, cx| {
            let (sb0, ov0, rl0, dk0, sk0) = (ws.shell.sidebar_open, ws.shell.overview_open, ws.shell.rail_collapsed, ws.theme.is_dark(), ws.skin.clone());
            for c in &cmds {
                ws.shell.toasts.clear();
                ws.handle_shell_action(RunCommand(c.id.clone()), w, cx);
                assert!(ws.shell.toasts.iter().all(|t| t.title != "Command"), "unhandled {}", c.id);
                let nav = [("open-settings", D::Settings), ("open-market", D::Market), ("open-library", D::Library), ("open-routines", D::Routines)];
                if let Some(&(_, d)) = nav.iter().find(|&&(k, _)| k == c.id) { assert_eq!(ws.shell.active_nav, d); }
            }
            assert!(ws.shell.sidebar_open != sb0 && ws.shell.overview_open != ov0 && ws.shell.rail_collapsed != rl0 && ws.theme.is_dark() != dk0 && ws.skin != sk0 && !ws.workspace.sessions.is_empty());
            ws.handle_shell_action(RunCommand("no-such-cmd".into()), w, cx);
            assert!(ws.shell.toasts.iter().any(|t| t.title == "Command"));
        }).expect("dispatch base commands");
    }
}
