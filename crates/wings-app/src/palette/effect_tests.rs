//! Each command of the palette and the empty-space menus does what it says, online.

use std::path::PathBuf;

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{Command, Connection, Event};

use super::*;
use crate::globals::register_globals;
use crate::live_client::refetch_tests::harness::{
    CountingProxy, MockGateway, drain_rpcs, reply_rpcs, synth_runtime, wait_until,
};
use crate::{RuntimeOptions, install_test_guards};

type Rpc = (u64, String, Value);

struct Rig {
    _gateway: MockGateway,
    _runtime: Box<dyn std::any::Any>,
    proxy: CountingProxy,
    conn: Connection,
    win: WindowHandle<Ws>,
    commands: UnboundedReceiver<Command>,
}

/// A window online on a gateway of this computer.
fn online(cx: &mut TestAppContext) -> (Rig, VisualTestContext) {
    install_test_guards();
    cx.executor().allow_parking();
    let gateway = MockGateway::spawn_with(4, 2);
    let proxy = CountingProxy::start(gateway.port);
    let conn = Connection {
        url: proxy.base_url.clone(),
        token: gateway.token.clone(),
        profile: "agent-alpha".into(),
        ..Default::default()
    };
    let (handle, commands, events, wake) = synth_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
    let win = cx.add_window(|w, cx| Ws::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let mut rig = Rig {
        _gateway: gateway,
        _runtime: Box::new((events, wake)),
        proxy,
        conn: conn.clone(),
        win,
        commands,
    };
    win.update(&mut vcx, |ws, w, cx| {
        ws.connect_connection(conn, w, cx);
        let _ = drain_rpcs(&mut rig.commands);
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.event(Event::Connecting("d".into()));
            let ready = json!({"type": "gateway.ready", "payload": {"change_events": true}});
            g.0.event(Event::Notification {
                method: "event".into(),
                params: ready,
            });
            g.0.event(Event::Connected);
        });
    })
    .unwrap();
    for _ in 0..4 {
        rig.answer(&mut vcx);
    }
    (rig, vcx)
}

impl Rig {
    /// Answers what the window asked, and returns it.
    fn answer(&mut self, vcx: &mut VisualTestContext) -> Vec<Rpc> {
        let sync = |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| ws.sync_from_client(w, cx);
        self.win.update(vcx, sync).unwrap();
        vcx.run_until_parked();
        let rpcs = drain_rpcs(&mut self.commands);
        vcx.update(|_, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| reply_rpcs(&mut g.0, &rpcs, false));
        });
        self.win.update(vcx, sync).unwrap();
        vcx.run_until_parked();
        rpcs
    }

    /// Runs `row` as the palette does, and returns what the gateway was asked.
    fn run(&mut self, vcx: &mut VisualTestContext, row: &Row) -> Vec<Rpc> {
        let id = row.id();
        let ran = self.win.update(vcx, |ws, w, cx| run(ws, &id, w, cx));
        assert!(ran.unwrap(), "{id}");
        vcx.run_until_parked();
        drain_rpcs(&mut self.commands)
    }
}

fn asked<'a>(rpcs: &'a [Rpc], method: &str) -> Option<&'a Value> {
    let found = rpcs.iter().find(|(_, m, _)| m == method);
    found.map(|(_, _, params)| params)
}

#[gpui::test]
fn yolo_targets_the_displayed_chat_not_the_selected_one(cx: &mut TestAppContext) {
    use crate::workspace::ConnectionMode;
    use wings_protocol::core::{Client, Phase, Tab};
    install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        profile: "default".into(),
        ..Default::default()
    });
    client.phase = Phase::Online;
    client.chat =
        wings_protocol::core::Chat::snapshot(&json!({"session_id":"main","info":{"yolo":true}}));
    client.approval_mode = Some("Off");
    let mut side = Tab::new(42);
    side.chat.id = "side".into();
    side.chat.stored = "stored-side".into();
    client.tabs.push(side);
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|_, cx| {
        Ws::from_loaded(
            crate::fixture_loader::LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    win.update(cx, |ws, w, cx| {
        ws.live_draft = Some((ws.live.connection_generation, 42, String::new()));
        ws.shell.status_bar.approvals_off = true;
        ws.toggle_command_palette(w, cx);
        ws.shell.command_query = "yolo".into();
        assert_eq!(highlighted(ws), Some(Row::Yolo.id()));
        let _ = drain_rpcs(&mut rx);
        for (value, detail) in [("1", text::ON), ("0", text::OFF)] {
            if value == "1" {
                key(ws, &gpui::Keystroke::parse("enter").unwrap(), w, cx);
            } else {
                ws.handle_shell_action(ShellAction::RunCommand(Row::Yolo.id()), w, cx);
            }
            let rpcs = drain_rpcs(&mut rx);
            assert_eq!(
                asked(&rpcs, "config.set"),
                Some(&json!({"key":"yolo","session_id":"side","value":value,"profile":"default"}))
            );
            assert_eq!(rpcs.len(), 1);
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.event(Event::Result {
                    id: rpcs[0].0,
                    result: Ok(json!({"key":"yolo","scope":"session","value":value})),
                });
                assert_eq!(g.0.selected, 0);
                assert!(g.0.yolo_target(0).unwrap().active());
                assert_eq!(g.0.approval_mode, Some("Off"));
            });
            let _ = attach_input(ws, wings_shell::frame::ShellFrame::new(), cx);
            assert!(ws.shell.command_palette_open);
            assert_eq!(ws.shell.command_query, "yolo");
            assert_eq!(highlighted(ws), Some(Row::Yolo.id()));
            assert_eq!(super::tests::shown(ws)[0].detail.as_deref(), Some(detail));
        }
        ws.live.connection_generation += 1;
        toggle_yolo(ws, cx);
        ws.live.connection_generation -= 1;
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.tabs[1].binding += 1);
        toggle_yolo(ws, cx);
        // No fallback to the selected tab when our view goes away or changes.
        for view in [Some(0), Some(777), None] {
            ws.live_draft = view.map(|v| (ws.live.connection_generation, v, String::new()));
            ws.live.last_timeline_rev = None;
            toggle_yolo(ws, cx);
        }
        assert!(drain_rpcs(&mut rx).is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn a_typed_folder_becomes_a_project(cx: &mut TestAppContext) {
    let (mut rig, mut vcx) = online(cx);
    rig.win
        .update(&mut vcx, |ws, w, cx| w.focus(&ws.focus.clone(), cx))
        .unwrap();
    vcx.run_until_parked();
    let offers = vcx.update(|w, cx| w.is_action_available(&crate::menu_bar::OpenFolder, cx));
    let listed = rig.win.update(&mut vcx, |ws, _, cx| {
        rebuild(ws, cx);
        let id = Row::Action("workspace.openFolder").id();
        ws.shell.commands.iter().any(|c| c.id == id)
    });
    assert!(offers && listed.unwrap(), "Open folder");
    let rpcs = rig.run(&mut vcx, &Row::Folder("/work/garden".into()));
    let params = asked(&rpcs, "projects.create").unwrap_or_else(|| panic!("{rpcs:?}"));
    assert!(params.to_string().contains("/work/garden"), "{params}");
}

#[gpui::test]
fn reload_reads_the_chat_and_the_list_again(cx: &mut TestAppContext) {
    let (mut rig, mut vcx) = online(cx);
    rig.win
        .update(&mut vcx, |ws, w, cx| {
            let open = SidebarAction::SelectSession("synth-chat-1752".into());
            ws.handle_sidebar_action(open, w, cx);
        })
        .unwrap();
    for _ in 0..3 {
        rig.answer(&mut vcx);
    }
    rig.proxy.reset();
    let rpcs = rig.run(&mut vcx, &Row::ReloadChat);
    let reads = rig.proxy.snapshot().total_reqs();
    let about = |rpc: &Rpc| rpc.2.to_string().contains("synth-chat-1752");
    assert!(reads > 0 || rpcs.iter().any(about), "{rpcs:?}");

    rig.proxy.reset();
    // The command takes the window's own client, which tests are not given.
    let http = HttpProxyClient::new(rig.conn.clone()).unwrap();
    let reload = |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| reload_list(ws, &http, w, cx);
    rig.win.update(&mut vcx, reload).unwrap();
    let proxy = &rig.proxy;
    wait_until(&mut vcx, |_| {
        let counts = proxy.snapshot().counts;
        counts.keys().any(|path| path.starts_with("/api/sessions"))
    });
}

#[gpui::test]
fn agent_commands_reach_the_open_agent(cx: &mut TestAppContext) {
    let (mut rig, mut vcx) = online(cx);
    let _ = rig.run(&mut vcx, &Row::ExportAgent);
    assert!(vcx.did_prompt_for_new_path(), "Export asks where to save");
    vcx.simulate_new_path_selection(|_: &std::path::Path| None::<PathBuf>);

    let _ = rig.run(&mut vcx, &Row::OpenScreen);
    let mode = rig.win.read_with(&vcx, |ws, _| ws.browser_pane.mode);
    use crate::workspace_actions::browser_pane::RightPaneMode;
    assert_eq!(mode.unwrap(), RightPaneMode::BotScreen);

    let _ = rig.run(&mut vcx, &Row::NewAgent);
    let nav = rig.win.read_with(&vcx, |ws, _| ws.shell.active_nav);
    assert_eq!(nav.unwrap(), NavDestination::Agents);
}

#[gpui::test]
fn reload_plugins_looks_at_the_disk_again(cx: &mut TestAppContext) {
    let (mut rig, mut vcx) = online(cx);
    let looks = crate::plugin_host::tests::scans;
    let before = looks();
    let _ = rig.run(&mut vcx, &Row::ReloadPlugins);
    wait_until(&mut vcx, |vcx| {
        vcx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        looks() > before
    });
}
