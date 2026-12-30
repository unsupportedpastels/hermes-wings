use std::path::PathBuf;

use gpui::{Keystroke, TestAppContext};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::saved_tabs::SavedTab;
use wings_shell::model::ShellAction as Act;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::secret_prompt_modal::close_tab;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

#[gpui::test]
fn a_pin_belongs_to_its_agent_when_chat_ids_match(cx: &mut TestAppContext) {
    let mut window = saved(&["same", "same"], 0, &[1]);
    window.tabs[1].agent = "ops".into();
    window.tabs[1].title = "Title twin".into();
    let rig = launch(cx, "split-pin", vec![window], true);
    assert_eq!(strip(cx, rig.main), ["twin", "*same"]);
    let file = cx.update(saved_now);
    let back = &file[GATEWAY][0];
    assert_eq!(back.tabs[back.pinned[0]].agent, "ops");
    assert_eq!(back.tabs[back.front.unwrap()].agent, "default");
    let ids = vec![tab_id(cx, rig.main, "same")];
    act(
        cx,
        rig.main,
        Act::DropTabs {
            ids,
            to: TabDrop::Here { before: None },
        },
    );
    let file = cx.update(saved_now);
    let back = &file[GATEWAY][0];
    assert_eq!(back.tabs[back.pinned[0]].agent, "ops");
}

#[path = "window_splits_tests.rs"]
mod split_restart;

const GATEWAY: &str = "https://qa.example.test";

struct Rig {
    main: WindowHandle<Ws>,
    wire: UnboundedReceiver<Command>,
    dir: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn saved(chats: &[&str], front: usize, pinned: &[usize]) -> SavedWindow {
    let tab = |chat: &&str| SavedTab {
        agent: "default".into(),
        chat: (*chat).into(),
        title: format!("Title {chat}"),
        draft: String::new(),
    };
    SavedWindow {
        front: Some(front),
        pinned: pinned.to_vec(),
        tabs: chats.iter().map(tab).collect(),
        ..SavedWindow::default()
    }
}

/// Starts the app over a file holding `windows`, online, with `resume` as the gateway's setting.
fn launch(cx: &mut TestAppContext, name: &str, windows: Vec<SavedWindow>, resume: bool) -> Rig {
    launch_with(cx, name, windows, resume, |_| {})
}

/// As `launch`, after `early` was done while the saved tabs were not back yet.
fn launch_with(
    cx: &mut TestAppContext,
    name: &str,
    windows: Vec<SavedWindow>,
    resume: bool,
    early: impl FnOnce(&mut Client),
) -> Rig {
    install_test_guards();
    let folder = format!("wings-tabs-{name}-{}", std::process::id());
    let dir = std::env::temp_dir().join(folder);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wings-tabs.json");
    let all = Gateways::from([(GATEWAY.to_owned(), windows)]);
    tabs_file::save(&path, &tabs_file::serialize(&all)).unwrap();

    let options = RuntimeOptions {
        fixture_mode: false,
        ..RuntimeOptions::default()
    };
    let (tx, mut wire) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: GATEWAY.into(),
        token: "synthetic-token".into(),
        profile: "default".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let roster = std::iter::from_fn(|| wire.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
        _ => None,
    });
    let agent = json!({"name": "default", "last_session": null, "canonical_session": null,
        "worker_session": null});
    let mut profiles = vec![agent];
    if all[GATEWAY]
        .iter()
        .flat_map(|w| &w.tabs)
        .any(|t| t.agent == "ops")
    {
        let mut other = profiles[0].clone();
        other["name"] = json!("ops");
        profiles.push(other);
    }
    client.event(Event::Result {
        id: roster.unwrap(),
        result: Ok(json!({ "profiles": profiles })),
    });
    client.resume_last_session = Some(resume);
    while wire.try_recv().is_ok() {}
    early(&mut client);
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        cx.set_global(Pcg(client));
        use_file(&path, cx);
    });
    let main = cx.add_window(|_, cx| {
        let empty = LoadedWorkspace::empty(None);
        Ws::from_loaded(empty, ConnectionMode::Connected, options, cx)
    });
    let rig = Rig { main, wire, dir };
    sync(cx, rig.main);
    rig
}

fn sync(cx: &mut TestAppContext, window: WindowHandle<Ws>) {
    let sync = |ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>| {
        ws.live.last_projection_key = None;
        crate::live_client::live_pump::sync_for_window(ws, w, cx, false);
    };
    window.update(cx, sync).unwrap();
    cx.run_until_parked();
}

fn act(cx: &mut TestAppContext, window: WindowHandle<Ws>, action: Act) {
    let run = |ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>| {
        ws.handle_shell_action(action, w, cx);
    };
    window.update(cx, run).unwrap();
    cx.run_until_parked();
}

/// The titles in a window's strip, the front one marked.
fn strip(cx: &mut TestAppContext, window: WindowHandle<Ws>) -> Vec<String> {
    let read = window.update(cx, |ws, _, _| {
        let tabs = ws.shell.visual_tabs().into_iter();
        let name = |t: &wings_shell::model::TabItem| {
            let title = t.title.strip_prefix("Title ").unwrap_or("new");
            format!("{}{title}", if t.active { "*" } else { "" })
        };
        tabs.map(name).collect()
    });
    read.unwrap()
}

fn tab_id(cx: &mut TestAppContext, window: WindowHandle<Ws>, chat: &str) -> String {
    let title = format!("Title {chat}");
    let find = |ws: &mut Ws, _: &mut Window, _: &mut Context<Ws>| {
        let tab = ws.shell.tabs.iter().find(|t| t.title == title);
        tab.unwrap_or_else(|| panic!("no tab {chat}")).id.clone()
    };
    window.update(cx, find).unwrap()
}

fn others(cx: &mut TestAppContext, main: WindowHandle<Ws>) -> Vec<WindowHandle<Ws>> {
    let all = cx.update(|cx| handles(cx)).into_iter();
    all.filter(|w| w.window_id() != main.window_id()).collect()
}

fn busy(cx: &mut TestAppContext, chats: &[&str]) {
    cx.update_global::<Pcg, _>(|g, _| {
        for tab in &mut g.0.tabs {
            if chats.contains(&tab.chat.stored.as_str()) {
                tab.chat.busy = true;
            }
        }
    });
}

/// The chats the gateway was asked to open.
fn asked(rig: &mut Rig) -> Vec<String> {
    let mut chats = Vec::new();
    while let Ok(command) = rig.wire.try_recv() {
        if let Command::Rpc { method, params, .. } = command
            && method == "session.resume"
        {
            chats.push(params["session_id"].as_str().unwrap_or_default().to_owned());
        }
    }
    chats
}

fn questions(cx: &mut TestAppContext, window: WindowHandle<Ws>) -> usize {
    let read = window.update(cx, |ws, _, _| close_tab::asked(ws).len());
    read.unwrap()
}

fn press(cx: &mut TestAppContext, window: WindowHandle<Ws>, keys: &'static str) {
    for key in keys.split(' ') {
        cx.dispatch_keystroke(window.into(), Keystroke::parse(key).unwrap());
    }
    cx.run_until_parked();
}

#[gpui::test]
fn tabs_come_back_and_only_the_front_one_is_asked_for(cx: &mut TestAppContext) {
    let mut rig = launch(cx, "back", vec![saved(&["a", "b", "c"], 1, &[2])], true);
    // The pinned tab leads, as it did before.
    assert_eq!(strip(cx, rig.main), ["c", "a", "*b"]);
    assert_eq!(asked(&mut rig), ["b"]);
    sync(cx, rig.main);
    assert!(asked(&mut rig).is_empty());

    let id = tab_id(cx, rig.main, "a");
    act(cx, rig.main, Act::SelectTab(id));
    assert_eq!(asked(&mut rig), ["a"]);

    // What is open now is what comes back next time.
    let file = cx.update(saved_now);
    let back = &file[GATEWAY][0];
    let chats: Vec<&str> = back.tabs.iter().map(|t| t.chat.as_str()).collect();
    assert_eq!(chats, ["c", "a", "b"]);
    assert_eq!((back.front, &back.pinned[..]), (Some(1), &[0][..]));
}

#[gpui::test]
fn without_resuming_a_new_chat_is_in_front(cx: &mut TestAppContext) {
    let mut rig = launch(cx, "fresh", vec![saved(&["a", "b"], 1, &[])], false);
    assert_eq!(strip(cx, rig.main), ["a", "b", "*new"]);
    assert!(asked(&mut rig).is_empty());
}

#[gpui::test]
fn every_window_gets_its_own_tabs_back(cx: &mut TestAppContext) {
    let windows = vec![saved(&["a", "b"], 0, &[]), saved(&["c", "d"], 1, &[0])];
    let mut rig = launch(cx, "windows", windows, true);
    let second = others(cx, rig.main);
    assert_eq!(second.len(), 1);
    assert_eq!(strip(cx, rig.main), ["*a", "b"]);
    assert_eq!(strip(cx, second[0]), ["c", "*d"]);
    let mut chats = asked(&mut rig);
    chats.sort();
    assert_eq!(chats, ["a", "d"], "one chat for each window");
}

/// The chat used last opens first, in the main window, whichever window it was in.
#[gpui::test]
fn the_chat_opened_early_goes_back_to_its_own_window(cx: &mut TestAppContext) {
    for (name, second, back) in [
        ("early-alone", saved(&["c"], 0, &[]), &["*c"][..]),
        ("early-more", saved(&["c", "d"], 0, &[1]), &["d", "*c"][..]),
    ] {
        let windows = vec![saved(&["a", "b"], 1, &[]), second];
        let mut rig = launch_with(cx, name, windows, true, |c| {
            c.open_session_in_place("c");
            c.chat.title = "Title c".into();
            c.draft = "typed at once".into();
        });
        let other = others(cx, rig.main);
        assert_eq!(other.len(), 1, "{name}");
        assert_eq!(strip(cx, rig.main), ["a", "*b"], "{name}");
        assert_eq!(strip(cx, other[0]), back, "{name}");
        let mut chats = asked(&mut rig);
        chats.sort();
        assert_eq!(chats, ["b", "c"], "{name}: each is opened once");
        cx.read_global::<Pcg, _>(|g, _| {
            let tab = g.0.tabs.iter().find(|t| t.chat.stored == "c").unwrap();
            assert_eq!(tab.draft, "typed at once", "{name}");
        });
        cx.update(|cx| handles(cx)).into_iter().for_each(|w| {
            let _ = w.update(cx, |_, w, _| w.remove_window());
        });
        cx.run_until_parked();
        cx.update(|cx| cx.set_global(WindowTabs::default()));
    }
}

/// The main window opens where the window used last was. That one then takes the place left free.
#[test]
fn two_windows_do_not_come_back_on_the_same_place() {
    let at = |x: f32| SavedWindowBounds {
        mode: crate::window_bounds::WindowMode::Windowed,
        x,
        y: 35.0,
        width: 1280.0,
        height: 789.0,
    };
    let window = |x: f32| SavedWindow {
        bounds: Some(at(x)),
        ..saved(&["a"], 0, &[])
    };
    let places = |main: f32, now: f32, others: &[f32]| {
        let mut others: Vec<SavedWindow> = others.iter().map(|x| window(*x)).collect();
        saved_early::keep_apart(Some(at(now)), Some(at(main)), &mut others);
        let x = |w: &SavedWindow| w.bounds.unwrap().x;
        others.iter().map(x).collect::<Vec<_>>()
    };
    assert_eq!(places(80.0, 104.0, &[104.0]), [80.0]);
    assert_eq!(places(80.0, 104.0, &[300.0, 104.0]), [300.0, 80.0]);
    assert_eq!(places(80.0, 80.0, &[104.0]), [104.0]);
    // Both were in one place already, as two maximized windows are.
    assert_eq!(places(104.0, 104.0, &[104.0]), [104.0]);
}

#[gpui::test]
fn tabs_move_between_windows(cx: &mut TestAppContext) {
    let rig = launch(cx, "move", vec![saved(&["a", "b", "c"], 0, &[])], true);
    let ids = vec![tab_id(cx, rig.main, "b")];
    let to = TabDrop::Outside(Some((400.0, 300.0)));
    act(cx, rig.main, Act::DropTabs { ids, to });
    assert_eq!(strip(cx, rig.main), ["*a", "c"]);
    let second = others(cx, rig.main)[0];
    assert_eq!(strip(cx, second), ["*b"]);

    // The front tab goes to the other window, before the one there.
    let ids = vec![tab_id(cx, rig.main, "a")];
    let to = TabDrop::Window {
        window: second.window_id(),
        before: Some(tab_id(cx, second, "b")),
    };
    act(cx, rig.main, Act::DropTabs { ids, to });
    sync(cx, rig.main);
    assert_eq!(strip(cx, rig.main), ["*c"]);
    assert_eq!(strip(cx, second), ["*a", "b"]);

    // Both back: the empty window goes away.
    let ids = vec![tab_id(cx, second, "a"), tab_id(cx, second, "b")];
    let to = TabDrop::Window {
        window: rig.main.window_id(),
        before: None,
    };
    act(cx, second, Act::DropTabs { ids, to });
    assert!(others(cx, rig.main).is_empty());
    sync(cx, rig.main);
    assert_eq!(strip(cx, rig.main), ["c", "*a", "b"]);
}

#[gpui::test]
fn reordering_lasts(cx: &mut TestAppContext) {
    let rig = launch(cx, "order", vec![saved(&["a", "b", "c"], 0, &[])], true);
    let ids = vec![tab_id(cx, rig.main, "a")];
    let to = TabDrop::Here { before: None };
    act(cx, rig.main, Act::DropTabs { ids, to });
    sync(cx, rig.main);
    assert_eq!(strip(cx, rig.main), ["b", "c", "*a"]);
}

#[gpui::test]
fn a_working_tab_asks_before_it_closes(cx: &mut TestAppContext) {
    let rig = launch(cx, "ask", vec![saved(&["a", "b"], 0, &[])], true);
    busy(cx, &["a"]);
    let id = tab_id(cx, rig.main, "a");
    act(cx, rig.main, Act::CloseTab(id.clone()));
    assert_eq!(questions(cx, rig.main), 1);
    assert_eq!(strip(cx, rig.main), ["*a", "b"]);

    // Escape and a stray Enter keep it.
    press(cx, rig.main, "escape");
    act(cx, rig.main, Act::CloseTab(id.clone()));
    press(cx, rig.main, "enter");
    assert_eq!(questions(cx, rig.main), 0);
    assert_eq!(strip(cx, rig.main), ["*a", "b"]);

    act(cx, rig.main, Act::CloseTab(id));
    press(cx, rig.main, "tab enter");
    assert_eq!(strip(cx, rig.main), ["*b"]);

    // A quiet one goes at once.
    let id = tab_id(cx, rig.main, "b");
    act(cx, rig.main, Act::CloseTab(id));
    assert_eq!(questions(cx, rig.main), 0);
    assert_eq!(strip(cx, rig.main), ["*new"]);
}

#[gpui::test]
fn closing_several_asks_for_each_working_one(cx: &mut TestAppContext) {
    let tabs = saved(&["a", "b", "c", "d"], 0, &[]);
    let rig = launch(cx, "many", vec![tabs], true);
    for chat in ["b", "d"] {
        let id = tab_id(cx, rig.main, chat);
        act(cx, rig.main, Act::SelectTab(id));
    }
    busy(cx, &["b", "d"]);
    let id = tab_id(cx, rig.main, "a");
    act(cx, rig.main, Act::CloseOtherTabs(id));
    assert_eq!(strip(cx, rig.main), ["a", "b", "*d"], "c was quiet");
    assert_eq!(questions(cx, rig.main), 2);
    press(cx, rig.main, "escape");
    assert_eq!(questions(cx, rig.main), 1);
    press(cx, rig.main, "tab enter");
    assert_eq!(questions(cx, rig.main), 0);
    assert_eq!(strip(cx, rig.main), ["a", "*b"]);
}

#[gpui::test]
fn a_closed_window_hands_over_its_working_chats(cx: &mut TestAppContext) {
    let windows = vec![saved(&["a"], 0, &[]), saved(&["b", "c"], 0, &[])];
    let rig = launch(cx, "close", windows, true);
    let second = others(cx, rig.main)[0];
    busy(cx, &["b"]);
    let close = |_: &mut Ws, w: &mut Window, cx: &mut Context<Ws>| {
        w.defer(cx, crate::window_bounds::close_window);
    };
    second.update(cx, close).unwrap();
    cx.run_until_parked();
    assert!(others(cx, rig.main).is_empty());
    sync(cx, rig.main);
    assert_eq!(strip(cx, rig.main), ["*a", "b"]);
}

/// Build 14 saved a closed window as a copy of one that stayed.
#[gpui::test]
fn a_copy_of_another_window_is_not_opened(cx: &mut TestAppContext) {
    let windows = vec![
        saved(&["a", "b"], 0, &[]),
        saved(&["b"], 0, &[]),
        saved(&["b", "c"], 1, &[]),
    ];
    let rig = launch(cx, "copy", windows, true);
    let rest = others(cx, rig.main);
    assert_eq!(rest.len(), 1);
    assert_eq!(strip(cx, rig.main), ["*a", "b"]);
    assert_eq!(strip(cx, rest[0]), ["*c"]);
}

/// The system closes a window a moment after it asked, and the window may draw once more.
#[gpui::test]
fn a_closed_window_stays_closed_after_a_restart(cx: &mut TestAppContext) {
    for first in [false, true] {
        let windows = vec![saved(&["a"], 0, &[]), saved(&["b", "c"], 0, &[])];
        let rig = launch(cx, "gone", windows, true);
        let second = others(cx, rig.main)[0];
        let (goes, stays) = if first {
            (rig.main, second)
        } else {
            (second, rig.main)
        };
        let kept = strip(cx, stays);
        goes.update(cx, |_, w, cx| w.defer(cx, window_closing))
            .unwrap();
        cx.run_until_parked();
        sync(cx, goes);
        sync(cx, stays);
        goes.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
        sync(cx, stays);

        assert_eq!(strip(cx, stays), kept);
        let saved = cx.update(saved_now).remove(GATEWAY).unwrap();
        let chats = |w: &SavedWindow| w.tabs.iter().map(|t| t.chat.clone()).collect::<Vec<_>>();
        let want: &[&str] = if first { &["b", "c"] } else { &["a"] };
        assert_eq!(saved.iter().map(chats).collect::<Vec<_>>(), [want]);
        stays.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
        cx.update(|cx| drop(cx.remove_global::<WindowTabs>()));
    }
}

#[gpui::test]
fn a_closed_tab_returns_to_its_place_with_its_draft(cx: &mut TestAppContext) {
    let rig = launch(cx, "reopen", vec![saved(&["a", "b", "c"], 1, &[])], true);
    cx.update_global::<Pcg, _>(|g, _| {
        // The chat has loaded, so its draft belongs to it.
        let at = g.0.selected;
        g.0.tabs[at].chat.id = "b".into();
        g.0.draft = "half a thought".into();
    });
    sync(cx, rig.main);
    let id = tab_id(cx, rig.main, "b");
    act(cx, rig.main, Act::CloseTab(id));
    if questions(cx, rig.main) > 0 {
        press(cx, rig.main, "tab enter");
    }
    assert_eq!(strip(cx, rig.main), ["a", "*c"]);
    act(cx, rig.main, Act::ReopenClosedTab);
    let read = cx.read_global::<Pcg, _>(|g, _| {
        let at = |t: &wings_protocol::core::Tab| t.view_id == g.0.view_id;
        let place = g.0.tabs.iter().position(at);
        (place, g.0.chat.stored.clone(), g.0.draft.clone())
    });
    assert_eq!(read, (Some(1), "b".into(), "half a thought".into()));
}

#[gpui::test]
fn a_new_chat_keeps_one_key_of_its_own(cx: &mut TestAppContext) {
    let rig = launch(cx, "key", vec![], true);
    let write = |cx: &mut TestAppContext, text: &str| {
        cx.update_global::<Pcg, _>(|g, _| g.0.draft = text.into());
        sync(cx, rig.main);
    };
    let kept = |cx: &mut TestAppContext| -> Vec<SavedTab> {
        let file = cx.update(saved_now);
        let main = file.get(GATEWAY).and_then(|windows| windows.first());
        main.map_or_else(Vec::new, |w| w.tabs.clone())
    };
    assert!(kept(cx).is_empty(), "an empty new chat is not kept");
    write(cx, "half a thought");
    let first = kept(cx);
    let id = first[0].draft.strip_prefix("default:__new__:").unwrap();
    assert_eq!(id.len(), 36, "{id}");
    write(cx, "half a thought, and more");
    assert_eq!(kept(cx), first, "typing on keeps the key");

    act(cx, rig.main, Act::NewTab);
    write(cx, "another");
    let both = kept(cx);
    assert_eq!(both.len(), 2);
    assert_ne!(both[0].draft, both[1].draft);
    assert!(both.contains(&first[0]));
}

#[gpui::test]
fn a_new_chat_without_its_text_opens_empty_and_quiet(cx: &mut TestAppContext) {
    let mut window = saved(&["a", ""], 1, &[]);
    let key = "default:__new__:7d0f0a52-6a43-4c0e-9d0e-0d5f7c1f2b11";
    (window.tabs[1].draft, window.tabs[1].title) = (key.into(), String::new());
    let mut rig = launch(cx, "textless", vec![window], true);
    assert_eq!(strip(cx, rig.main), ["a", "*new"]);
    assert!(asked(&mut rig).is_empty());
    let quiet = |ws: &mut Ws, _: &mut Window, cx: &mut Context<Ws>| {
        let client = &cx.global::<Pcg>().0;
        assert_eq!((client.draft.as_str(), client.error.as_str()), ("", ""));
        assert!(client.chat.stored.is_empty() && ws.shell.toasts.is_empty());
        assert!(ws.workspace.composer.text.is_empty());
        assert!(ws.workspace.transcript.error_banner.is_none());
    };
    rig.main.update(cx, quiet).unwrap();
    // Written again, it is saved under the same key.
    cx.update_global::<Pcg, _>(|g, _| g.0.draft = "anew".into());
    sync(cx, rig.main);
    let file = cx.update(saved_now);
    assert_eq!(file[GATEWAY][0].tabs[1].draft, key);
}

/// Two windows on different chats of one agent keep their own entries, so nothing is written
/// while nothing changes.
#[gpui::test]
fn windows_that_only_redraw_write_nothing(cx: &mut TestAppContext) {
    let windows = vec![saved(&["a", "b"], 0, &[]), saved(&["c"], 0, &[])];
    let rig = launch(cx, "quiet", windows, true);
    let other = others(cx, rig.main)[0];
    let round = |cx: &mut TestAppContext| {
        sync(cx, rig.main);
        sync(cx, other);
    };
    round(cx);
    let saves = |cx: &mut TestAppContext| cx.update(|cx| global(cx).save_seq);
    let before = saves(cx);
    for _ in 0..5 {
        round(cx);
    }
    assert_eq!(saves(cx), before);
}

/// The saved tabs belong to this machine, also while a chat of another one is in front.
#[gpui::test]
fn another_machines_chat_in_front_restores_nothing_again(cx: &mut TestAppContext) {
    let rig = launch(cx, "far", vec![saved(&["a", "b"], 0, &[])], true);
    let key = wings_protocol::remote_owner::encode("tabs-far", "default");
    cx.update_global::<Pcg, _>(|g, _| {
        let account = Connection {
            url: "https://far.example.test".into(),
            ..Connection::default()
        };
        assert!(g.0.open_remote_session(&key, account, "far"));
    });
    sync(cx, rig.main);
    sync(cx, rig.main);
    assert_eq!(strip(cx, rig.main).len(), 3);
    let kept = cx.update(saved_now);
    let chats: Vec<&str> = kept[GATEWAY][0]
        .tabs
        .iter()
        .map(|t| t.chat.as_str())
        .collect();
    assert_eq!((kept.len(), chats), (1, vec!["a", "b"]));
}

/// The last chat opened while Wings was still connecting takes its old place and pin, and goes
/// when the gateway does not want it back.
#[gpui::test]
fn the_chat_opened_early_takes_its_place_among_the_tabs(cx: &mut TestAppContext) {
    let window = saved(&["a", "b", "c"], 1, &[1]);
    let rig = launch(cx, "early", vec![], true);
    let run = |resume: bool| {
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.resume_last_session = Some(resume);
                while g.0.tabs.len() > 1 {
                    g.0.close_confirmed(1);
                }
                g.0.drop_early_chat();
                g.0.open_session_in_place("b");
                assert_eq!((g.0.tabs.len(), g.0.chat.stored.as_str()), (1, "b"));
            });
            let pins = restore(&window, Some("b"), true, cx).pins;
            let client = &cx.global::<Pcg>().0;
            let chats = client.tabs.iter().map(|t| t.chat.stored.clone());
            (
                pins.len(),
                chats.collect::<Vec<_>>(),
                client.chat.stored.clone(),
            )
        })
    };
    let all = |chats: [&str; 3]| chats.map(str::to_owned).to_vec();
    assert_eq!(run(true), (1, all(["a", "b", "c"]), "b".into()));
    let (pins, chats, front) = run(false);
    assert_eq!((pins, front.as_str()), (1, ""));
    assert_eq!(chats, ["a", "b", "c", ""]);
    drop(rig);
}

#[cfg(test)]
#[path = "window_tabs_close_tests.rs"]
mod close_tests;

#[cfg(test)]
#[path = "window_tabs_front_tests.rs"]
mod front_tests;
