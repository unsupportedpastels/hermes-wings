//! The sign-in notice appears from a push, refreshes on request and stays closed once dismissed.
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::json;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_shell::model::ShellAction;

fn push(c: &mut Client, at: u32) {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "provider.auth.changed", "payload": {
            "provider": "nous", "provider_label": "Nous", "status": "stale",
            "cli_command": "", "checked_at": at,
        }}),
    });
}

#[gpui::test]
fn notice_offers_sign_in_and_refresh_and_honors_a_close(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:1".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        push(&mut client, 1);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, window, cx| {
        let shown = |ws: &WingsWorkspace| {
            let mut all = ws.shell.toasts.iter();
            all.find(|t| t.id == "notice:default:nous").cloned()
        };
        sync_notices(ws, cx);
        let toast = shown(ws).expect("notice");
        assert_eq!(toast.title, "Nous sign-in expired");
        let (label, command) = toast.second_action.clone().expect("refresh");
        assert_eq!(label, s::COMMON_REFRESH);

        while rx.try_recv().is_ok() {}
        ws.handle_shell_action(ShellAction::RunCommand(command), window, cx);
        let mut sent = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { method, .. } = cmd {
                sent.push(method);
            }
        }
        let refreshes = sent.iter().filter(|m| *m == "provider.auth.refresh");
        assert_eq!(refreshes.count(), 1);
        let (label, _) = shown(ws).and_then(|t| t.second_action).expect("refreshing");
        assert_eq!(label, s::INBOX_REFRESHING);

        ws.handle_shell_action(ShellAction::DismissToast(toast.id), window, cx);
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| push(&mut g.0, 2));
        sync_notices(ws, cx);
        assert!(shown(ws).is_none(), "the same failure stays closed");
    })
    .unwrap();
}

#[gpui::test]
fn a_plugin_review_opens_the_plugins_page_of_its_own_agent(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    win.update(cx, |ws, _, _| {
        let review = "startup-warning.1:plugins:work";
        for (id, want) in [(review, Some("notice:plugins:work:")), ("disk.low", None)] {
            ws.shell
                .push_toast(ToastItem::new(id, "T", ToastTone::Warning));
            link_plugin_review(ws, id, id);
            let toast = ws.shell.toasts.last().unwrap();
            assert_eq!(toast.action_command.as_deref(), want);
        }
    })
    .unwrap();
    assert_eq!(
        plugins_route("work"),
        "/settings?agentProfile=work&panel=capabilities&tab=plugins"
    );
}

#[gpui::test]
fn oversized_error_text_becomes_one_sentence(cx: &mut TestAppContext) {
    use wings_protocol::error_size::MAX_ERROR_TEXT_BYTES;
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    win.update(cx, |ws, _, cx| {
        let at_limit = "x ".repeat(MAX_ERROR_TEXT_BYTES / 2);
        let shown = ws.sanitize_toast_err(&at_limit, cx);
        assert_eq!(shown.as_deref(), Some(at_limit.trim()));
        let shown = ws.sanitize_toast_err(&format!("{at_limit}x"), cx);
        assert_eq!(shown.as_deref(), Some(s::NOTIFICATIONS_ERRORS_TOO_LARGE));
    })
    .unwrap();
}
