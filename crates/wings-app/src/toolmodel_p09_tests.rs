//! Mounted tests for parity13b Finding 9 (clicking an expired provider dispatches the one-shot
//! `wings.startProviderOAuth` hand-off; never starts without a click; rejects invalid/local slugs;
//! cancels on navigation away or hide both before and after `guest.ready`).

use std::time::Instant;

use gpui::BorrowAppContext;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::{ComposerAction as CA, ComposerMenu, PickerAction};
use wings_protocol::core::{Client, Phase};
use wings_shell::model::NavDestination;
use wings_webview::{
    RecordingWebView as Rec, SecondarySurface as SS, WebViewConfig, WebViewHost,
    backend::BrowserHost,
};

use super::super::handle_picker_action_in;
use super::{Pcg, open_window};
use crate::globals::WebViewHostGlobal;

fn count_event(rec: &Rec, event_name: &str) -> usize {
    rec.calls()
        .iter()
        .filter(|c| c.contains(event_name))
        .count()
}

#[gpui::test]
fn toolmodel_p09_reconnect_starts_oauth_only_on_click_and_cancels_on_leave(
    cx: &mut gpui::TestAppContext,
) {
    let dir = std::env::temp_dir().join(format!("wings-p09-{}", std::process::id()));
    let _ = (std::fs::remove_dir_all(&dir), std::fs::create_dir_all(&dir));
    std::fs::write(dir.join("index.html"), b"<!doctype html>").unwrap();

    let (win, mut vcx) = open_window(cx);
    let rec = win
        .update(&mut vcx, |ws, w, cx| {
            let (tx, _rx) = unbounded_channel();
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            cx.set_global(Pcg(client));
            ws.options.webapp_dir = Some(dir.clone());

            let bh = BrowserHost::recording(Default::default(), Default::default(), None);
            let rec = Rec::new(&WebViewConfig::default(), bh);
            let clone = rec.clone();
            let wid = w.window_handle().window_id();
            let hid = ws.secondary.host_id;
            ws.secondary.window_id = Some(wid);
            let handle = cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                let slot = g.slot_for_window_mut(wid);
                let h = slot
                    .host
                    .ensure_surface_with(SS::Settings, || Ok((Box::new(clone), None)))
                    .unwrap();
                slot.meta.owner_window = Some(wid);
                slot.meta.owner_host = Some(hid);
                h
            });
            ws.secondary.slot_handle = Some(handle);
            // Opening Settings without clicking an expired provider must NEVER emit startProviderOAuth.
            ws.open_settings_route("/settings?tab=providers&pview=accounts", w, cx);
            assert_eq!(
                count_event(&rec, WebViewHost::START_PROVIDER_OAUTH_EVENT),
                0
            );

            // While guest is still not ready, clicking "codex" queues the hand-off.
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            assert!(handle_picker_action_in(
                ws,
                CA::Picker(PickerAction::ReconnectProvider("codex".into())),
                Some(w),
                cx,
            ));
            assert_eq!(
                count_event(&rec, WebViewHost::START_PROVIDER_OAUTH_EVENT),
                0
            );
            // Navigating away before guest.ready drops the queued start event.
            ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                g.slot_for_window_mut(wid).host.mark_ready();
            });
            assert_eq!(
                count_event(&rec, WebViewHost::START_PROVIDER_OAUTH_EVENT),
                0,
                "canceled pre-ready hand-off must not fire after mark_ready"
            );

            // Invalid and local slugs open their route (when non-empty) without emitting startProviderOAuth.
            let local_slug = wings_protocol::core::local_models::LOCAL_PROVIDER;
            for bad in ["", "   ", "custom:a/b", "../evil", local_slug] {
                ws.workspace.composer.open_menu = ComposerMenu::Model;
                assert_eq!(
                    handle_picker_action_in(
                        ws,
                        CA::Picker(PickerAction::ReconnectProvider(bad.into())),
                        Some(w),
                        cx,
                    ),
                    !bad.trim().is_empty(),
                    "bad={bad:?}"
                );
            }
            assert_eq!(
                count_event(&rec, WebViewHost::START_PROVIDER_OAUTH_EVENT),
                0
            );

            // Clicking a valid expired provider while guest is ready dispatches startProviderOAuth
            // carrying the clicked picker's exact connectionId and profile.
            ws.workspace.connection_id = "remote-1".into();
            ws.workspace.active_profile = "agent-b".into();
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            assert!(handle_picker_action_in(
                ws,
                CA::Picker(PickerAction::ReconnectProvider("anthropic".into())),
                Some(w),
                cx,
            ));
            let calls = rec.calls();
            let starts: Vec<_> = calls
                .iter()
                .filter(|c| c.contains(WebViewHost::START_PROVIDER_OAUTH_EVENT))
                .collect();
            assert_eq!(starts.len(), 1, "calls={calls:?}");
            assert!(starts[0].contains("anthropic"), "start={}", starts[0]);
            assert!(starts[0].contains("remote-1"), "start={}", starts[0]);
            assert!(starts[0].contains("agent-b"), "start={}", starts[0]);
            assert_eq!(
                ws.secondary.status(cx).route.as_deref(),
                Some("/settings?tab=providers&pview=accounts")
            );

            // Navigating to another Settings tab while armed emits cancelProviderOAuth once.
            ws.open_settings_route("/settings?tab=general", w, cx);
            assert_eq!(
                count_event(&rec, WebViewHost::CANCEL_PROVIDER_OAUTH_EVENT),
                1
            );

            // Clicking again on "nous" under agent-a (matching both client tab profile and
            // workspace active_profile) sends agent-a's scope; returning to Chats cancels it.
            ws.workspace.active_profile = "agent-a".into();
            cx.update_global::<Pcg, _>(|g, _| {
                if let Some(tab) = g.0.tabs.first_mut() {
                    tab.profile = "agent-a".into();
                }
            });
            assert!(handle_picker_action_in(
                ws,
                CA::Picker(PickerAction::ReconnectProvider("nous".into())),
                Some(w),
                cx,
            ));
            let calls2 = rec.calls();
            let starts2: Vec<_> = calls2
                .iter()
                .filter(|c| c.contains(WebViewHost::START_PROVIDER_OAUTH_EVENT))
                .collect();
            assert_eq!(starts2.len(), 2, "calls={calls2:?}");
            assert!(starts2[1].contains("agent-a"), "start={}", starts2[1]);
            ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
            assert_eq!(
                count_event(&rec, WebViewHost::CANCEL_PROVIDER_OAUTH_EVENT),
                2
            );

            // Deferred windowless dispatch dropped if the workspace switches agents before running.
            ws.workspace.active_profile = "agent-b".into();
            cx.update_global::<Pcg, _>(|g, _| {
                if let Some(tab) = g.0.tabs.first_mut() {
                    tab.profile = "agent-b".into();
                }
            });
            assert!(handle_picker_action_in(
                ws,
                CA::Picker(PickerAction::ReconnectProvider("anthropic".into())),
                None,
                cx,
            ));
            ws.workspace.active_profile = "agent-a".into();
            cx.update_global::<Pcg, _>(|g, _| {
                if let Some(tab) = g.0.tabs.first_mut() {
                    tab.profile = "agent-a".into();
                }
            });
            rec
        })
        .unwrap();
    vcx.run_until_parked();
    assert_eq!(
        count_event(&rec, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        2,
        "deferred reconnect must drop when active profile switched before dispatch"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn int14_s4_provider_oauth_isolated_across_two_windows_and_closed_deferred_window(
    cx: &mut gpui::TestAppContext,
) {
    use crate::fixture_loader::LoadedWorkspace;
    use crate::secondary::bridge_push_glue::cancel_provider_oauth;
    use crate::workspace::{ConnectionMode, WingsWorkspace};

    crate::install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-p09-s4-{}", std::process::id()));
    let _ = (std::fs::remove_dir_all(&dir), std::fs::create_dir_all(&dir));
    std::fs::write(dir.join("index.html"), b"<!doctype html>").unwrap();

    let opts = crate::RuntimeOptions::default();
    cx.update(|cx| {
        crate::globals::register_globals(cx, opts.clone(), None);
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        cx.set_global(Pcg(client));
    });
    let mk_win = |cx: &mut gpui::TestAppContext| {
        cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Fixture,
                opts.clone(),
                cx,
            )
        })
    };
    let (w1, w2) = (mk_win(cx), mk_win(cx));
    let (wid1, wid2) = (w1.window_id(), w2.window_id());
    let mount = |win: gpui::WindowHandle<WingsWorkspace>, cx: &mut gpui::TestAppContext| {
        let dir = dir.clone();
        win.update(cx, |ws, w, cx| {
            ws.options.webapp_dir = Some(dir);
            let wid = w.window_handle().window_id();
            let hid = ws.secondary.host_id;
            ws.secondary.window_id = Some(wid);
            let bh = BrowserHost::recording(Default::default(), Default::default(), None);
            let rec = Rec::new(&WebViewConfig::default(), bh);
            let clone = rec.clone();
            let handle = cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                let slot = g.slot_for_window_mut(wid);
                let h = slot
                    .host
                    .ensure_surface_with(SS::Settings, || Ok((Box::new(clone), None)))
                    .unwrap();
                slot.meta.owner_window = Some(wid);
                slot.meta.owner_host = Some(hid);
                h
            });
            ws.secondary.slot_handle = Some(handle);
            ws.open_settings_route("/settings?tab=providers&pview=accounts", w, cx);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                g.slot_for_window_mut(wid).host.mark_ready();
            });
            rec
        })
        .unwrap()
    };
    let (rec1, rec2) = (mount(w1, cx), mount(w2, cx));

    // Clicking an expired provider in w1 starts OAuth ONLY in w1's host (never w2).
    w1.update(cx, |ws, w, cx| {
        ws.workspace.active_profile = "agent-a".into();
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        assert!(handle_picker_action_in(
            ws,
            CA::Picker(PickerAction::ReconnectProvider("anthropic".into())),
            Some(w),
            cx,
        ));
    })
    .unwrap();
    assert_eq!(
        count_event(&rec1, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        1
    );
    assert_eq!(
        count_event(&rec2, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        0
    );

    // Clicking in w2 starts OAuth ONLY in w2's host (never w1).
    w2.update(cx, |ws, w, cx| {
        ws.workspace.active_profile = "agent-a".into();
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        assert!(handle_picker_action_in(
            ws,
            CA::Picker(PickerAction::ReconnectProvider("codex".into())),
            Some(w),
            cx,
        ));
    })
    .unwrap();
    assert_eq!(
        count_event(&rec1, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        1
    );
    assert_eq!(
        count_event(&rec2, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        1
    );

    // Canceling in w1 (both direct cancel and navigating away) never cancels w2.
    cx.update(|cx| cancel_provider_oauth(wid1, cx));
    assert_eq!(
        count_event(&rec1, WebViewHost::CANCEL_PROVIDER_OAUTH_EVENT),
        1
    );
    assert_eq!(
        count_event(&rec2, WebViewHost::CANCEL_PROVIDER_OAUTH_EVENT),
        0
    );

    // Deferred windowless click in w1 followed by closing w1 gives up without touching w2.
    w1.update(cx, |ws, w, cx| {
        assert!(handle_picker_action_in(
            ws,
            CA::Picker(PickerAction::ReconnectProvider("nous".into())),
            None,
            cx,
        ));
        w.remove_window();
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        count_event(&rec1, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        1
    );
    assert_eq!(
        count_event(&rec2, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        1
    );
    assert_eq!(
        count_event(&rec2, WebViewHost::CANCEL_PROVIDER_OAUTH_EVENT),
        0
    );

    // Deferred windowless click in live w2 resolves w2 and dispatches ONLY to w2 (not w3).
    let w3 = mk_win(cx);
    let rec3 = mount(w3, cx);
    w2.update(cx, |ws, _, cx| {
        assert!(handle_picker_action_in(
            ws,
            CA::Picker(PickerAction::ReconnectProvider("anthropic".into())),
            None,
            cx,
        ));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        count_event(&rec2, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        2
    );
    assert_eq!(
        count_event(&rec3, WebViewHost::START_PROVIDER_OAUTH_EVENT),
        0
    );
    assert_eq!(
        count_event(&rec3, WebViewHost::CANCEL_PROVIDER_OAUTH_EVENT),
        0
    );

    // Canceling w2 does not touch w3.
    cx.update(|cx| cancel_provider_oauth(wid2, cx));
    assert_eq!(
        count_event(&rec3, WebViewHost::CANCEL_PROVIDER_OAUTH_EVENT),
        0
    );
    let _ = std::fs::remove_dir_all(&dir);
}
