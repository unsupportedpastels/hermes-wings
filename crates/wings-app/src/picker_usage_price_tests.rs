//! Model prices in the picker: the setting, live and in another window, and how often prices are read.

use gpui::{BorrowAppContext, TestAppContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::Command;
use wings_protocol::core::{CatalogProvider, Client, Model, ModelPricing, Phase};

use super::{PickerPrefs, on_model_picker_close, on_model_picker_open, project_models_catalog};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::prefs::{PREFS_FILE_NAME, load_shared_ui_prefs_from};
use crate::workspace::{ConnectionMode as CM, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

const KEY: &str = "hermes.desktop.model-pricing.v1";

fn catalog(pending: bool) -> Vec<CatalogProvider> {
    let mut p = CatalogProvider {
        slug: "nous".into(),
        name: "Nous".into(),
        models: vec!["m".into()],
        pricing_pending: pending,
        ..Default::default()
    };
    let price = ModelPricing {
        input: "$3".into(),
        output: "$15".into(),
        ..Default::default()
    };
    p.pricing.insert("m".into(), price);
    vec![p]
}

fn client(pending: bool) -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.model_catalog = catalog(pending);
    (client, rx)
}

fn window(cx: &mut TestAppContext) -> WindowHandle<Ws> {
    install_test_guards();
    let options = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, options.clone(), None));
    cx.add_window(|_, cx| Ws::from_loaded(LoadedWorkspace::empty(None), CM::Connected, options, cx))
}

fn price(ws: &mut Ws) -> Option<String> {
    let (client, _rx) = client(false);
    let (live, loaded) = (&mut ws.live, &mut ws.workspace);
    project_models_catalog(&client, &Model::default(), live, loaded, 0);
    let meta = loaded.composer.model_picker.row_meta.get("nous::m")?;
    meta.price.as_ref().map(|price| price.input.clone())
}

#[gpui::test]
fn prices_follow_the_setting(cx: &mut TestAppContext) {
    let win = window(cx);
    let dir = std::env::temp_dir().join(format!("wings-prices-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(PREFS_FILE_NAME);
    win.update(cx, |ws, w, cx| {
        assert_eq!(price(ws), None, "off unless turned on");
        for (value, want) in [
            (json!("true"), Some("$3")),
            (json!("false"), None),
            (json!("yes"), None),
            (json!("true"), Some("$3")),
            (json!(null), None),
            (json!("true"), Some("$3")),
        ] {
            let write = [json!({ "values": { KEY: value } })];
            ws.apply_guest_ui_preferences_at(&write, w, cx, Some(&path));
            assert_eq!(price(ws).as_deref(), want, "{value}");
        }
    })
    .expect("window");
    let saved = PickerPrefs::from_shared(&load_shared_ui_prefs_from(&path));
    assert!(saved.show_prices, "restart and other windows");
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn late_prices_are_read_once_per_opening(cx: &mut TestAppContext) {
    let win = window(cx);
    let reads = |rx: &mut UnboundedReceiver<Command>| {
        let mut count = 0;
        while let Ok(command) = rx.try_recv() {
            if let Command::Rpc { method, params, .. } = command {
                let usage = params.get("picker_usage") == Some(&Value::Bool(true));
                count += usize::from(method == "model.options" && !usage);
            }
        }
        count
    };
    win.update(cx, |ws, _, cx| {
        for (show, pending, want) in [(true, true, 1), (true, false, 0), (false, true, 0)] {
            let (client, mut rx) = client(pending);
            cx.set_global(Pcg(client));
            let prefs = PickerPrefs {
                show_prices: show,
                ..Default::default()
            };
            ws.live.project_cache.picker.set_prefs_for_test(prefs);
            on_model_picker_open(ws, cx);
            assert_eq!(reads(&mut rx), want, "{show} {pending}");
            // Still waiting: opening again does not ask twice, and nothing asks while it is open.
            on_model_picker_close(ws, cx);
            on_model_picker_open(ws, cx);
            super::sync_picker_lifecycle(ws, cx);
            assert_eq!(reads(&mut rx), 0);
            on_model_picker_close(ws, cx);
            cx.update_global::<Pcg, _>(|g, _| g.0.model_catalog.clear());
        }
    })
    .expect("window");
}
