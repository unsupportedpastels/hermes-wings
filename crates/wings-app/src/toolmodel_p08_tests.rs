//! Mounted tests for parity13b Finding 8 (model picker loading skeleton & sanitized error state).

use gpui::{px, size};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::ComposerMenu;
use wings_protocol::api::Event;
use wings_protocol::core::{Client, Phase};

use super::{Pcg, drain_rpcs, open_window};

#[gpui::test]
fn toolmodel_p08_loading_skeleton_and_error_states(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_window(cx);
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
    vcx.run_until_parked();

    let (tx, mut rx) = unbounded_channel();
    win.update(&mut vcx, |ws, window, cx| {
        let mut client = Client::new(tx);
        client.connect(wings_protocol::api::Connection {
            url: "http://127.0.0.1:8787".into(),
            token: "sk-supersecret-token".into(),
            profile: "default".into(),
            oauth: false,
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        let _ = drain_rpcs(&mut rx);
        client.load_models_refresh(true);
        assert!(client.models_loading());
        cx.set_global(Pcg(client));
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        super::on_model_picker_open(ws, cx);
        ws.sync_live_after(window, cx);
        cx.notify();
    })
    .unwrap();
    vcx.refresh().unwrap();
    vcx.run_until_parked();

    // 1. Initial load (pending, no cached catalog): 4 skeleton rows, no "No models found".
    assert!(
        vcx.debug_bounds("composer-model-loading").is_some(),
        "expected composer-model-loading group while initial model.options is pending"
    );
    for sel in [
        "composer-model-skeleton-0",
        "composer-model-skeleton-1",
        "composer-model-skeleton-2",
        "composer-model-skeleton-3",
    ] {
        let b = vcx
            .debug_bounds(sel)
            .unwrap_or_else(|| panic!("missing {sel}"));
        assert!(b.size.width > px(0.0));
        assert!(
            (b.size.height - px(16.0)).abs() <= px(1.0),
            "{sel} h={:?}",
            b.size.height
        );
    }

    // 2. Failed load: sanitized single-line error shown (no secret leak, no newline).
    let rpc_id = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "model.options")
        .map(|(id, _, _)| id)
        .expect("expected model.options RPC");
    win.update(&mut vcx, |ws, window, cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: rpc_id,
            result: Err("Gateway down: sk-supersecret-token\ninjected-line\t\x07ok".into()),
        });
        ws.sync_live_after(window, cx);
        cx.notify();
    })
    .unwrap();
    vcx.refresh().unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("composer-model-loading").is_none());
    assert!(
        vcx.debug_bounds("composer-model-error").is_some(),
        "expected composer-model-error row after model.options failure"
    );
    let err_text = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.composer.model_picker.error.clone()
        })
        .unwrap()
        .expect("model_picker.error must be populated");
    assert!(err_text.contains("Gateway down:"), "err={err_text:?}");
    assert!(
        !err_text.contains("sk-supersecret-token"),
        "secret leaked: {err_text:?}"
    );
    assert!(!err_text.contains('\n') && !err_text.contains('\t') && !err_text.contains('\x07'));

    // Stale error for another profile must not overwrite the current profile's error.
    win.update(&mut vcx, |ws, window, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let stale_id = 99_999u64;
        c.load_models_refresh(true);
        let _ = drain_rpcs(&mut rx);
        c.event(Event::Result {
            id: stale_id,
            result: Err("wrong-rpc".into()),
        });
        assert!(
            c.models_error().is_none(),
            "refresh must clear stale error while loading"
        );
        ws.sync_live_after(window, cx);
        cx.notify();
    })
    .unwrap();
    vcx.refresh().unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("composer-model-loading").is_some());

    // 3. Recovery: retrying via ComposerAction::RefreshModels (the footer refresh row) sends a
    //    fresh `model.options` with `refresh: true`, and a successful response clears error & skeletons.
    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_composer_action(super::CA::RefreshModels, cx);
        ws.sync_live_after(window, cx);
        cx.notify();
    })
    .unwrap();
    let retry_id = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "model.options")
        .map(|(id, _, _)| id)
        .expect("expected retry model.options RPC");
    win.update(&mut vcx, |ws, window, cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: retry_id,
            result: Ok(json!({
                "providers": [{
                    "slug": "nous",
                    "name": "Nous",
                    "models": ["hermes-4"]
                }]
            })),
        });
        ws.sync_live_after(window, cx);
        cx.notify();
    })
    .unwrap();
    vcx.refresh().unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("composer-model-loading").is_none());
    assert!(vcx.debug_bounds("composer-model-error").is_none());

    // 4. Refresh while models are ALREADY loaded must NOT flash skeletons (Desktop `isPending && !data`).
    win.update(&mut vcx, |ws, window, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.phase = Phase::Online;
        c.load_models_refresh(true);
        assert!(c.models_loading());
        ws.sync_live_after(window, cx);
        cx.notify();
    })
    .unwrap();
    vcx.refresh().unwrap();
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("composer-model-loading").is_none(),
        "background refresh with cached models must not replace list with skeletons"
    );
}
