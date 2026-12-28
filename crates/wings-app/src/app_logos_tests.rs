use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::TestAppContext;
use wings_transcript::connection_card::{ConnectionCard, ConnectionTargetItem};
use wings_transcript::model::TranscriptMessage;

use super::*;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

const LOGO: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><path d=\"M0 0h9v9z\"/></svg>";

fn window(cx: &mut TestAppContext, rows: &[(&str, &str)]) -> gpui::Entity<Ws> {
    let targets = rows.iter().map(|(name, kind)| ConnectionTargetItem {
        name: (*name).into(),
        kind: (*kind).into(),
        ..ConnectionTargetItem::default()
    });
    let card = ConnectionCard {
        targets: targets.collect(),
        ..ConnectionCard::default()
    };
    let win = cx.add_window(|_, cx| {
        let empty = LoadedWorkspace::empty(None);
        let mode = ConnectionMode::Connected;
        let mut ws = Ws::from_loaded(empty, mode, RuntimeOptions::default(), cx);
        ws.workspace.transcript.messages = vec![TranscriptMessage {
            connections: vec![card],
            ..TranscriptMessage::default()
        }]
        .into();
        ws
    });
    win.root(cx).unwrap()
}

fn has(ws: &gpui::Entity<Ws>, app: &str, cx: &mut TestAppContext) -> bool {
    ws.read_with(cx, |ws, _| {
        ws.workspace
            .transcript
            .connection_ui
            .logos
            .contains_key(app)
    })
}

#[gpui::test]
fn each_logo_is_asked_for_once_for_every_window(cx: &mut TestAppContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    // A brand we ship and a server ask for nothing.
    let rows = [
        ("outlook", "connector"),
        ("acme", "connector"),
        ("github", "connector"),
        ("own-server", "mcp"),
    ];
    let (first, second) = (window(cx, &rows), window(cx, &rows));
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let fetch: Fetch = Arc::new(move |app| {
        count.fetch_add(1, Ordering::SeqCst);
        match app.as_str() {
            "outlook" => Some(LOGO.into()),
            // Whatever a host answers, only a plain drawing is shown.
            "acme" => Some(LOGO.replace("path", "script").into()),
            other => panic!("asked for {other}"),
        }
    });
    let sync = |ws: &gpui::Entity<Ws>, cx: &mut TestAppContext| {
        ws.update(cx, |ws, cx| sync_with(ws, &fetch, cx));
    };
    sync(&first, cx);
    sync(&second, cx);
    cx.run_until_parked();
    for ws in [&first, &second] {
        assert!(has(ws, "outlook", cx) && !has(ws, "acme", cx));
        sync(ws, cx);
    }
    cx.run_until_parked();
    let third = window(cx, &rows);
    sync(&third, cx);
    assert!(has(&third, "outlook", cx));
    cx.run_until_parked();
    assert_eq!(asked.load(Ordering::SeqCst), 2, "one request for each app");
}
