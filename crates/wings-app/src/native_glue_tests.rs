use gpui::TestAppContext;
use serde_json::json;
use wings_platform::keep_awake::{KeepAwake, Mode, PowerBlocker};
use wings_protocol::core::Client;
use wings_shell::model::ShellAction;

use super::{KEEP_AWAKE_TOAST, offer_after_sleep, seed_page, sync_keep_awake};
use crate::globals::{KeepAwakeGlobal, ProtocolClientGlobal, register_globals};
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};

struct Blocker;

impl PowerBlocker for Blocker {
    fn start(&mut self) -> bool {
        true
    }
    fn stop(&mut self) {}
}

#[gpui::test]
fn a_running_turn_holds_the_computer_awake_and_a_mid_turn_sleep_makes_the_offer(
    cx: &mut TestAppContext,
) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    cx.update(|cx| {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(crate::live_client::direct_conn(
            "http://127.0.0.1:9".into(),
            "tok".into(),
        ));
        client.phase = wings_protocol::core::Phase::Online;
        client.new_tab();
        cx.set_global(ProtocolClientGlobal(client));
        let keep = |mode| KeepAwake::with_blocker(mode, false, Some(Box::new(Blocker)), None);
        cx.set_global(KeepAwakeGlobal(keep(Mode::WhileWorking)));
        sync_keep_awake(cx);
        assert!(!cx.global::<KeepAwakeGlobal>().0.held());
        cx.global_mut::<ProtocolClientGlobal>().0.tabs[0].chat.busy = true;
        sync_keep_awake(cx);
        assert!(cx.global::<KeepAwakeGlobal>().0.held());

        cx.set_global(KeepAwakeGlobal(keep(Mode::Off)));
        sync_keep_awake(cx);
        offer_after_sleep(Some(2.0), cx);
        assert!(
            win.read(cx).unwrap().shell.toasts.is_empty(),
            "the lid was closed"
        );
        offer_after_sleep(Some(90.0), cx);
    });
    win.update(cx, |ws, window, cx| {
        let toast = ws.shell.toasts.iter().find(|t| t.id == KEEP_AWAKE_TOAST);
        let command = toast.and_then(|t| t.action_command.clone()).expect("offer");
        ws.handle_shell_action(ShellAction::RunCommand(command), window, cx);
        assert!(ws.shell.toasts.iter().all(|t| t.id != KEEP_AWAKE_TOAST));
        assert_eq!(cx.global::<KeepAwakeGlobal>().0.mode(), Mode::WhileWorking);
        // The next Settings page starts from the accepted choice.
        let mut snapshot = json!({ "values": {} });
        seed_page(&mut snapshot, cx);
        assert_eq!(
            snapshot["values"]["hermes.desktop.keepAwakeMode.v1"],
            "while-working"
        );
    })
    .unwrap();
}

#[gpui::test]
fn the_page_gets_the_held_agent_list_and_an_old_one_starts_a_single_read(cx: &mut TestAppContext) {
    use wings_protocol::api::{Command, Event};
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let conn = crate::live_client::direct_conn("http://127.0.0.1:9".into(), "tok".into());
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(conn.clone());
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let base = crate::fixture_loader::LoadedWorkspace::empty(None);
    let mode = crate::workspace::ConnectionMode::Connected;
    let win = cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, mode, opts, cx));
    let mut reads = |cx: &mut TestAppContext| {
        let _ = &cx;
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
                _ => None,
            })
            .collect::<Vec<u64>>()
    };
    let ask = |cx: &mut TestAppContext| win.update(cx, |ws, _, cx| ws.roster_snapshot(cx)).unwrap();
    assert!(
        ask(cx)["result"].is_null(),
        "the page is not on this gateway"
    );
    win.update(cx, |ws, _, _| {
        ws.secondary.upstream().set_connection(Some(conn))
    })
    .unwrap();
    assert!(ask(cx)["result"].is_null());
    ask(cx);
    let pending = reads(cx);
    assert_eq!(pending.len(), 1, "one read for any number of askers");
    let list = json!({ "install_id": "i", "profiles": [{ "name": "a" }] });
    cx.update(|cx| {
        let reply = Event::Result {
            id: pending[0],
            result: Ok(list.clone()),
        };
        cx.global_mut::<ProtocolClientGlobal>().0.event(reply);
    });
    assert_eq!(ask(cx)["result"], list);
    assert!(reads(cx).is_empty(), "a fresh list is not read again");
}
