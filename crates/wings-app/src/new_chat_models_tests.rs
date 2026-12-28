use super::*;
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::install_test_guards;
use crate::live_project::live_project_glue::picker_usage_glue::sync_picker_lifecycle;
use crate::workspace::ConnectionMode;
use gpui::{TestAppContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};

type Win = WindowHandle<WingsWorkspace>;

const HOME: &str = "https://home.example.test";
const WORK: &str = "https://work.example.test";

fn mdl(name: &str) -> Model {
    Model {
        provider: "p".into(),
        model: name.into(),
    }
}

/// Starts the app fresh on `url` as `agent`, whose list offers `models`. The connection lasts as
/// long as the returned receiver.
fn launch(
    win: Win,
    cx: &mut TestAppContext,
    url: &str,
    agent: &str,
    models: &[&str],
    path: &Path,
) -> UnboundedReceiver<Command> {
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: url.into(),
        profile: agent.into(),
        ..Default::default()
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    client.default_model = mdl("default");
    client.model_catalog = vec![wings_protocol::core::CatalogProvider {
        slug: "p".into(),
        models: models.iter().map(|m| (*m).to_owned()).collect(),
        ..Default::default()
    }];
    cx.update(|cx| {
        cx.set_global(SavedPicks::open(Some(path.to_owned())));
        cx.set_global(ProtocolClientGlobal(client));
    });
    sync_now(win, cx);
    rx
}

fn sync_now(win: Win, cx: &mut TestAppContext) {
    win.update(cx, |ws, _, cx| sync_picker_lifecycle(ws, cx))
        .unwrap();
}

/// The model the open new chat starts with.
fn starts_with(cx: &mut TestAppContext) -> String {
    cx.update(|cx| {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        client.default_for(&client.tabs[0]).model.clone()
    })
}

#[gpui::test]
fn a_pick_is_kept_per_machine_and_agent_after_a_restart(cx: &mut TestAppContext) {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-new-chat-models-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wings-prefs.json");
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let both = ["default", "picked"];

    let _rx = launch(win, cx, HOME, "a", &both, &path);
    assert_eq!(starts_with(cx), "default");
    cx.update(|cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let view = g.0.tabs[0].view_id;
            g.0.select_model_for_view(view, mdl("picked"), None);
        });
    });
    sync_now(win, cx);

    let _rx = launch(win, cx, HOME, "a", &both, &path);
    assert_eq!(starts_with(cx), "picked", "after a restart");
    let _rx = launch(win, cx, HOME, "b", &both, &path);
    assert_eq!(starts_with(cx), "default", "another agent");
    let _rx = launch(win, cx, WORK, "a", &both, &path);
    assert_eq!(starts_with(cx), "default", "another machine");

    let _rx = launch(win, cx, HOME, "a", &["default"], &path);
    assert_eq!(starts_with(cx), "default", "the model is gone");
    let _rx = launch(win, cx, HOME, "a", &both, &path);
    assert_eq!(starts_with(cx), "picked", "the model is back");

    cx.update(|cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let view = g.0.tabs[0].view_id;
            assert!(g.0.follow_default_model_for(view));
        });
    });
    sync_now(win, cx);
    let _rx = launch(win, cx, HOME, "a", &both, &path);
    assert_eq!(starts_with(cx), "default", "following the default again");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rebuilding_the_prefs_file_keeps_the_picks() {
    let mut picks = Picks::new();
    let owner = ("m".to_owned(), "a".to_owned());
    apply(&mut picks, &owner, &ModelChoice::Picked(mdl("x")));
    let (mut prev, mut out) = (Map::new(), Map::new());
    write(&mut prev, &picks);
    crate::prefs::prefs_aux::preserve_aux_keys(&prev, &mut out);
    assert_eq!(parse(&out), picks);
    apply(&mut picks, &owner, &ModelChoice::Refused(mdl("older")));
    assert_eq!(picks.len(), 1, "only the refused pick itself is dropped");
    apply(&mut picks, &owner, &ModelChoice::Refused(mdl("x")));
    assert!(picks.is_empty());
}
