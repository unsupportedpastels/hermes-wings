use super::super::{on_model_picker_close, on_model_picker_open, sync_picker_lifecycle};
use super::*;
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::install_test_guards;
use crate::workspace::ConnectionMode;
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerMenu;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Client;

type Win = WindowHandle<WingsWorkspace>;

/// Ids of the `model.options` requests sent so far.
fn reads(rx: &mut UnboundedReceiver<Command>) -> Vec<u64> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, .. } if method == "model.options" => Some(id),
            _ => None,
        })
        .collect()
}

fn answer(win: Win, v: &mut VisualTestContext, id: u64, pending: bool) {
    answer_with(win, v, id, pending, false);
}

fn answer_with(win: Win, v: &mut VisualTestContext, id: u64, pending: bool, prices: bool) {
    win.update(v, |ws, _, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let row = json!({"slug": "p", "models": ["m"], "usage_pending": pending,
                "pricing_pending": prices});
            g.0.event(Event::Result {
                id,
                result: Ok(json!({"providers": [row]})),
            });
        });
        sync_picker_lifecycle(ws, cx);
    })
    .unwrap();
}

fn open(win: Win, v: &mut VisualTestContext) {
    win.update(v, |ws, _, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        on_model_picker_open(ws, cx);
        sync_picker_lifecycle(ws, cx);
    })
    .unwrap();
}

fn wait(v: &mut VisualTestContext, time: Duration) {
    v.executor().advance_clock(time);
    v.run_until_parked();
}

/// A window whose model list has one login without a reading.
fn start(cx: &mut TestAppContext) -> (Win, VisualTestContext, UnboundedReceiver<Command>) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.load_models();
        cx.set_global(ProtocolClientGlobal(client));
    });
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let mut v = VisualTestContext::from_window(win.into(), cx);
    let first = reads(&mut rx);
    assert_eq!(first.len(), 1);
    answer(win, &mut v, first[0], true);
    (win, v, rx)
}

#[gpui::test]
fn an_open_picker_reads_at_most_twice_more(cx: &mut TestAppContext) {
    let (win, mut v, mut rx) = start(cx);
    wait(&mut v, Duration::from_secs(60));
    assert!(reads(&mut rx).is_empty(), "a closed picker reads nothing");
    open(win, &mut v);
    for delay in DELAYS {
        assert!(reads(&mut rx).is_empty());
        wait(&mut v, delay);
        let sent = reads(&mut rx);
        assert_eq!(sent.len(), 1);
        answer(win, &mut v, sent[0], true);
    }
    wait(&mut v, Duration::from_secs(120));
    assert!(reads(&mut rx).is_empty(), "two extra reads are the limit");
}

#[gpui::test]
fn reads_stop_when_usage_arrives_or_the_picker_closes(cx: &mut TestAppContext) {
    let (win, mut v, mut rx) = start(cx);
    open(win, &mut v);
    win.update(&mut v, |ws, _, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::None;
        on_model_picker_close(ws, cx);
    })
    .unwrap();
    wait(&mut v, Duration::from_secs(60));
    assert!(reads(&mut rx).is_empty(), "closing drops the waiting read");
    open(win, &mut v);
    wait(&mut v, DELAYS[0]);
    let sent = reads(&mut rx);
    assert_eq!(sent.len(), 1);
    answer(win, &mut v, sent[0], false);
    wait(&mut v, Duration::from_secs(60));
    assert!(reads(&mut rx).is_empty(), "the reading is there");
}

#[gpui::test]
fn late_prices_and_missing_usage_share_the_two_reads(cx: &mut TestAppContext) {
    // What still misses after the first extra read, and whether that costs the second one.
    for (usage, prices) in [(true, true), (true, false), (false, true), (false, false)] {
        let (win, mut v, mut rx) = start(cx);
        win.update(&mut v, |ws, w, cx| {
            let on = [json!({"values": {"hermes.desktop.model-pricing.v1": "true"}})];
            ws.apply_guest_ui_preferences_at(&on, w, cx, None);
            assert!(ws.live.project_cache.picker.prefs.show_prices);
        })
        .unwrap();
        v.update(|_, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.model_catalog[0].pricing_pending = true;
            });
        });
        open(win, &mut v);
        let first = reads(&mut rx);
        assert_eq!(first.len(), 1, "one read asks for both");
        wait(&mut v, Duration::from_secs(60));
        assert!(
            reads(&mut rx).is_empty(),
            "nothing is asked twice at a time"
        );
        answer_with(win, &mut v, first[0], usage, prices);
        wait(&mut v, Duration::from_secs(60));
        let second = reads(&mut rx);
        assert_eq!(
            second.len(),
            usize::from(usage || prices),
            "{usage} {prices}"
        );
        if let Some(id) = second.first() {
            answer_with(win, &mut v, *id, true, true);
        }
        wait(&mut v, Duration::from_secs(120));
        assert!(reads(&mut rx).is_empty(), "two in total");
    }
}
