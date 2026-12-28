//! Live workspace glue wiring `wings_protocol::core::compact` (`compact_action`
//! and `confirm_compact`) to `wings_shell::context_compact_control`.
//!
//! Preserves one-use, owner-bound [`CompactTarget`] semantics: confirmation only
//! dispatches the exact render-time target captured when the user requested
//! compaction, and any target drift, disconnect, or tab switch cancels it.

use gpui::{BorrowAppContext, Context};
use wings_protocol::core::compact::{CompactAction, CompactTarget};
use wings_protocol::core::{Client, Phase};
use wings_shell::context_compact_control::{
    COMPACT_CMD_CANCEL, COMPACT_CMD_CONFIRM, COMPACT_CMD_PREFIX, COMPACT_CMD_REQUEST,
    begin_confirm, cancel_confirm, clear_confirming as clear_shell_confirming,
    sync_compact_control, take_confirm_target,
};
use wings_shell::model::ToastTone;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

/// Synchronizes `wings-shell`'s compact control with `client.compact_action()`.
pub(crate) fn sync_from_client(client: &Client, connected: bool) {
    if !connected {
        sync_compact_control(None);
        return;
    }
    let action = client.compact_action();
    sync_compact_control(Some(&action));
}

/// Synchronizes `wings-shell`'s compact control from already-projected
/// [`wings_protocol::core::status::StatusMetrics::compact`], clearing any
/// pending inline confirmation whenever the popover is closed.
pub(crate) fn sync_from_metrics(action: &CompactAction, panel_open: bool) {
    if !panel_open {
        clear_shell_confirming();
    }
    sync_compact_control(Some(action));
}

/// Clears any pending inline compaction confirmation.
pub(crate) fn clear_confirming() {
    clear_shell_confirming();
}

/// Consumes `target` against `client.confirm_compact` and refreshes the synced
/// control snapshot immediately.
pub(crate) fn confirm_on_client(client: &mut Client, target: &CompactTarget) -> bool {
    let sent = client.confirm_compact(target);
    sync_from_client(client, client.phase == Phase::Online);
    sent
}

/// Dispatches a `context-usage:compact:*` shell command emitted by the popover.
///
/// Returns `true` when `cmd_id` belongs to the compact command family and was
/// handled (including safe no-op handling when offline or stale).
pub(crate) fn handle_command(
    ws: &mut WingsWorkspace,
    cmd_id: &str,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !cmd_id.starts_with(COMPACT_CMD_PREFIX) {
        return false;
    }
    match cmd_id {
        COMPACT_CMD_REQUEST => {
            if ws.is_live_mode() && cx.has_global::<Pcg>() {
                let connected = ws.is_live_online(cx);
                let action = connected.then(|| cx.global::<Pcg>().0.compact_action());
                sync_compact_control(action.as_ref());
                let _ = begin_confirm();
            } else {
                clear_shell_confirming();
            }
            cx.notify();
            true
        }
        COMPACT_CMD_CANCEL => {
            let _ = cancel_confirm();
            cx.notify();
            true
        }
        COMPACT_CMD_CONFIRM => {
            let target = take_confirm_target();
            let sent = if let Some(target) = target
                && ws.is_live_mode()
                && cx.has_global::<Pcg>()
            {
                let ok = cx.update_global::<Pcg, _>(|g, _| confirm_on_client(&mut g.0, &target));
                ws.sync_status_bar(cx);
                ok
            } else {
                false
            };
            if !sent && ws.is_live_mode() {
                ws.push_toast(
                    "Compaction unavailable",
                    Some("The chat changed. Reopen the context panel and try again.".to_owned()),
                    ToastTone::Neutral,
                );
            }
            cx.notify();
            true
        }
        _ => false,
    }
}

impl WingsWorkspace {
    /// Handles a `context-usage:compact:*` command emitted by the context usage popover.
    pub fn handle_compact_command(&mut self, cmd_id: &str, cx: &mut Context<Self>) -> bool {
        handle_command(self, cmd_id, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::ConnectionMode;
    use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};
    use serde_json::json;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_protocol::api::{Command, Connection};
    use wings_protocol::core::Chat;
    use wings_shell::context_compact_control::{
        CompactControlView, clear_compact_control, current_compact_view,
    };

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            clear_compact_control();
        }
    }

    fn online_client(title: &str) -> (Client, UnboundedReceiver<Command>) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1:8642".into(),
            profile: "atlas".into(),
            ..Default::default()
        });
        while rx.try_recv().is_ok() {}
        c.phase = Phase::Online;
        c.chat = Chat::snapshot(&json!({
            "session_id": "run-1",
            "stored_session_id": "saved-1",
            "subscription_id": "sub-1",
            "revision": 3,
            "execution_generation": 7,
            "title": title,
            "messages": [{"role": "user", "content": "hello"}],
            "info": {"usage": {"context_used": 6_000, "context_max": 10_000}}
        }));
        (c, rx)
    }

    #[gpui::test]
    fn compact_command_lifecycle_confirms_once_and_sends_compress_rpc(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let _guard = Reset;
        let (client, mut rx) = online_client("Sprint plan");
        cx.update(|cx| cx.set_global(Pcg(client)));
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });

        win.update(cx, |ws, _, cx| {
            assert!(!ws.handle_compact_command("unrelated:cmd", cx));
            assert!(!ws.handle_compact_command("context-usage:compact:unknown", cx));
            assert!(ws.handle_compact_command(COMPACT_CMD_REQUEST, cx));
            assert_eq!(
                current_compact_view(),
                Some(CompactControlView::Confirm {
                    question: "Compress “Sprint plan” into a summary?".into(),
                    confirm_label: "Compact",
                    cancel_label: "Cancel",
                })
            );

            // Cancel returns to idle without emitting an RPC.
            assert!(ws.handle_compact_command(COMPACT_CMD_CANCEL, cx));
            assert!(rx.try_recv().is_err());
            assert!(matches!(
                current_compact_view(),
                Some(CompactControlView::Idle { enabled: true, .. })
            ));

            // Re-request and confirm sends exactly one `session.mutate` compress RPC.
            assert!(ws.handle_compact_command(COMPACT_CMD_REQUEST, cx));
            assert!(ws.handle_compact_command(COMPACT_CMD_CONFIRM, cx));
            assert!(matches!(
                current_compact_view(),
                Some(CompactControlView::Idle {
                    label: "Compacting…",
                    enabled: false,
                    pending: true,
                    ..
                })
            ));

            // Duplicate confirm is rejected and posts a neutral toast.
            let toasts_before = ws.shell.toasts.len();
            assert!(ws.handle_compact_command(COMPACT_CMD_CONFIRM, cx));
            assert_eq!(ws.shell.toasts.len(), toasts_before + 1);
            assert_eq!(
                ws.shell.toasts.last().map(|t| t.title.as_str()),
                Some("Compaction unavailable")
            );
        })
        .expect("window update");

        let Command::Rpc { method, params, .. } = rx.try_recv().expect("compress rpc") else {
            panic!("expected rpc command");
        };
        assert_eq!(method, "session.mutate");
        assert_eq!(params["operation"], "compress");
        assert_eq!(params["session_id"], "run-1");
        assert_eq!(params["expected_revision"], 3);
        assert_eq!(params["expected_generation"], 7);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn sync_from_client_and_metrics_clear_stale_confirm_on_drift_or_disconnect() {
        let _guard = Reset;
        let (mut c, mut rx) = online_client("");
        sync_from_client(&c, true);
        assert!(begin_confirm());
        assert_eq!(
            current_compact_view(),
            Some(CompactControlView::Confirm {
                question: "Compress this chat into a summary?".into(),
                confirm_label: "Compact",
                cancel_label: "Cancel",
            })
        );

        // Same target while panel remains open keeps inline confirmation active.
        sync_from_metrics(&c.compact_action(), true);
        assert!(matches!(
            current_compact_view(),
            Some(CompactControlView::Confirm { .. })
        ));

        // Closing the panel dismisses inline confirmation.
        sync_from_metrics(&c.compact_action(), false);
        assert!(matches!(
            current_compact_view(),
            Some(CompactControlView::Idle { enabled: true, .. })
        ));

        // Switching to a new tab retires the old target and blocks stale confirm.
        assert!(begin_confirm());
        let stale = take_confirm_target().expect("captured");
        c.new_tab();
        c.select(0);
        assert!(!confirm_on_client(&mut c, &stale));
        assert!(rx.try_recv().is_err());

        // Disconnect clears the control completely.
        sync_from_client(&c, false);
        assert_eq!(current_compact_view(), None);
    }

    #[gpui::test]
    fn shell_action_run_command_dispatches_all_three_compact_ids_before_fallback(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::globals::register_globals;
        use wings_shell::model::ShellAction;

        install_test_guards();
        let _guard = Reset;
        let (client, mut rx) = online_client("Release notes");
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });

        win.update(cx, |ws, w, cx| {
            let run = |ws: &mut WingsWorkspace, id: &str, w: &mut gpui::Window, cx: &mut _| {
                ws.handle_shell_action(ShellAction::RunCommand(id.to_owned()), w, cx);
            };
            let has_unknown_toast = |ws: &WingsWorkspace| {
                ws.shell.toasts.iter().any(|t| {
                    t.title.contains("Unknown command")
                        || t.message
                            .as_deref()
                            .is_some_and(|m| m.contains("Unknown command"))
                })
            };

            let before = ws.shell.toasts.len();
            run(ws, COMPACT_CMD_REQUEST, w, cx);
            assert_eq!(ws.shell.toasts.len(), before);
            assert!(matches!(
                current_compact_view(),
                Some(CompactControlView::Confirm { .. })
            ));
            assert!(rx.try_recv().is_err());

            run(ws, COMPACT_CMD_CANCEL, w, cx);
            assert_eq!(ws.shell.toasts.len(), before);
            assert!(matches!(
                current_compact_view(),
                Some(CompactControlView::Idle { enabled: true, .. })
            ));
            assert!(rx.try_recv().is_err());

            run(ws, COMPACT_CMD_REQUEST, w, cx);
            run(ws, COMPACT_CMD_CONFIRM, w, cx);
            assert_eq!(ws.shell.toasts.len(), before);
            assert!(!has_unknown_toast(ws));
            assert!(matches!(
                current_compact_view(),
                Some(CompactControlView::Idle {
                    enabled: false,
                    pending: true,
                    ..
                })
            ));

            // Second confirm does not hit unknown-command fallback or send another RPC.
            run(ws, COMPACT_CMD_CONFIRM, w, cx);
            assert!(!has_unknown_toast(ws));
            assert_eq!(ws.shell.toasts.len(), before + 1);

            // Unknown suffix under the compact prefix still falls through to unknown command.
            run(ws, "context-usage:compact:bogus", w, cx);
            assert!(has_unknown_toast(ws));
        })
        .unwrap();

        let Command::Rpc { method, params, .. } = rx.try_recv().unwrap() else {
            panic!("expected compress rpc");
        };
        assert_eq!(method, "session.mutate");
        assert_eq!(params["operation"], "compress");
        assert_eq!(params["session_id"], "run-1");
        assert!(rx.try_recv().is_err());
    }
}
