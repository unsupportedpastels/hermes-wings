use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use gpui::{TestAppContext, VisualTestContext as Vcx, WindowHandle};
use serde_json::{Value, json};
use wings_protocol::remote_rpc::stub;
use wings_sidebar::model::{ProfileMenuAction, ProfileMenuKind as K, SidebarAction};

use super::*;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace_actions::session_actions::archive_undo::tests as archive;
use fleet_machines::tests::source;

pub(crate) type Log = Arc<Mutex<Vec<(String, Value)>>>;

/// A machine whose agent `default` is in group `Lab`; it refuses changes once `broken` is set.
pub(crate) fn machine(broken: &Arc<Mutex<bool>>) -> (String, Log) {
    let log = Log::default();
    let (seen, broken) = (Arc::clone(&log), Arc::clone(broken));
    let mut bot = json!({"groups": ["Lab"], "color": "red"});
    let url = stub::serve(Box::new(move |method, params| {
        seen.lock()
            .unwrap()
            .push((method.to_owned(), params.clone()));
        if method == "profiles.configure" {
            if *broken.lock().unwrap() {
                return json!({"applied": {}});
            }
            bot = params["ui_meta"]["hermes-bots"].clone();
            return json!({"applied": {"ui_meta": true}});
        }
        json!({"profiles": [{"name": "default", "last_session": {"id": "s1"},
            "ui_meta": {"hermes-bots": bot}, "ui_meta_revisions": {"hermes-bots": 1}}]})
    }));
    (url, log)
}

thread_local! {
    static NEWS: RefCell<Option<wings_protocol::api::Rx>> = const { RefCell::new(None) };
}

/// Waits for `done`, handing the client what its connections said meanwhile, as the app does.
pub(crate) fn wait(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut Vcx,
    done: impl Fn(&WingsWorkspace) -> bool,
) {
    archive::wait_until(vcx, |vcx| {
        let news: Vec<_> = NEWS.with_borrow(|rx| rx.iter().flat_map(|rx| rx.try_iter()).collect());
        vcx.update_global::<Pcg, _>(|g, _| news.into_iter().for_each(|e| g.0.event(e)));
        vcx.run_until_parked();
        win.read_with(vcx, |ws, _| done(ws)).unwrap()
    });
}

/// The fleet tests' window, with a client whose connections are real.
pub(crate) fn window(
    cx: &mut TestAppContext,
    lab: &str,
    nas: &str,
) -> (WindowHandle<WingsWorkspace>, Vcx) {
    let out = fleet_machines::tests::window(cx, lab, nas);
    let (tx, rx) = wings_protocol::transport::start(|| {});
    NEWS.set(Some(rx));
    cx.set_global(Pcg(wings_protocol::core::Client::new(tx)));
    out
}

pub(crate) fn key() -> String {
    encode_fleet_agent_target("lab", "default")
}

pub(crate) fn tick_at(win: WindowHandle<WingsWorkspace>, vcx: &mut Vcx, now: Instant) {
    win.update(vcx, |ws, _, cx| tick(ws, now, cx)).unwrap();
    vcx.run_until_parked();
}

pub(crate) fn known(ws: &WingsWorkspace) -> bool {
    ws.workspace.sidebar.bots.facts.contains_key(&key())
}

fn settled(ws: &WingsWorkspace) -> bool {
    ws.live.agent_meta.remote.confirmed.is_empty()
}

fn choose(win: WindowHandle<WingsWorkspace>, vcx: &mut Vcx, kind: K) {
    let action = SidebarAction::ProfileMenu(ProfileMenuAction {
        connection_id: Some("lab".into()),
        profile: Some("default".into()),
        kind,
    });
    win.update(vcx, |ws, w, cx| ws.handle_sidebar_action(action, w, cx))
        .unwrap();
}

fn pinned(win: WindowHandle<WingsWorkspace>, vcx: &Vcx) -> bool {
    let of = |ws: &WingsWorkspace| ws.workspace.sidebar.bots.facts[&key()].pinned;
    win.read_with(vcx, |ws, _| of(ws)).unwrap()
}

fn count(log: &Log) -> usize {
    log.lock().unwrap().len()
}

#[gpui::test]
fn a_change_goes_to_the_agents_own_machine_and_is_taken_back_when_refused(cx: &mut TestAppContext) {
    let broken = Arc::new(Mutex::new(false));
    let (lab, log) = machine(&broken);
    let (nas, other) = machine(&broken);
    let (win, mut vcx) = window(cx, &lab, &nas);
    tick_at(win, &mut vcx, Instant::now());
    wait(win, &mut vcx, known);
    wait(win, &mut vcx, |ws| {
        ws.live.agent_meta.remote.reading.is_empty()
    });
    let nas_calls = count(&other);
    assert_eq!((count(&log), nas_calls), (1, 1), "one read each");

    choose(win, &mut vcx, K::SetPinned(true));
    assert!(pinned(win, &vcx), "before any reply");
    wait(win, &mut vcx, settled);
    let calls = log.lock().unwrap().split_off(1);
    let names: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(names, ["profiles.list", "profiles.configure"]);
    assert_eq!(calls[1].1["name"], "default");
    assert_eq!(
        calls[1].1["ui_meta"]["hermes-bots"],
        json!({"groups": ["Lab"], "color": "red", "pinned": true})
    );

    *broken.lock().unwrap() = true;
    choose(win, &mut vcx, K::SetPinned(false));
    assert!(!pinned(win, &vcx));
    wait(win, &mut vcx, settled);
    assert!(pinned(win, &vcx), "not kept there, so not shown here");
    assert_eq!(count(&other), nas_calls, "the other machine is left alone");
}

#[gpui::test]
fn machines_are_read_once_and_never_while_folded_or_offline(cx: &mut TestAppContext) {
    let broken = Arc::new(Mutex::new(false));
    let (lab, log) = machine(&broken);
    let (nas, other) = machine(&broken);
    let (win, mut vcx) = window(cx, &lab, &nas);
    let t0 = Instant::now();
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.sidebar.fleet.closed.insert("nas".into());
    })
    .unwrap();
    for second in 0..50 {
        tick_at(win, &mut vcx, t0 + Duration::from_secs(second));
    }
    wait(win, &mut vcx, known);
    // Nothing was listed anew, so an hour changes nothing.
    tick_at(win, &mut vcx, t0 + Duration::from_secs(3600));
    assert_eq!((count(&log), count(&other)), (1, 0));
    // Listed anew after five minutes: one more read, and only once.
    win.update(&mut vcx, |ws, _, _| {
        ws.live.fleet_roster_fetched_at = Some(t0 + Duration::from_secs(400));
    })
    .unwrap();
    for second in [401, 402, 403] {
        tick_at(win, &mut vcx, t0 + Duration::from_secs(second));
    }
    wait(win, &mut vcx, |ws| {
        ws.live.agent_meta.remote.reading.is_empty()
    });
    assert_eq!((count(&log), count(&other)), (2, 0));
    // An offline machine keeps what is known and is not asked.
    win.update(&mut vcx, |ws, _, _| {
        let sources = [source("home", true), source("lab", false)];
        fleet_machines::tests::list(ws, &sources);
        ws.live.fleet_roster_fetched_at = Some(t0 + Duration::from_secs(9000));
    })
    .unwrap();
    tick_at(win, &mut vcx, t0 + Duration::from_secs(9001));
    assert_eq!(count(&log), 2);
}

#[gpui::test]
fn two_changes_at_once_share_the_machines_connection_and_both_arrive(cx: &mut TestAppContext) {
    let broken = Arc::new(Mutex::new(false));
    let (lab, log) = machine(&broken);
    let (win, mut vcx) = window(cx, &lab, "http://127.0.0.1:9");
    tick_at(win, &mut vcx, Instant::now());
    wait(win, &mut vcx, known);
    let other = encode_fleet_agent_target("lab", "ops");
    win.update(&mut vcx, |ws, _, cx| {
        ws.live
            .agent_meta
            .remote
            .shown
            .insert(other.clone(), BotMeta::default());
        for agent in [&key(), &other] {
            let patch = BotMetaPatch {
                pinned: Some(true),
                ..BotMetaPatch::default()
            };
            save(ws, agent, patch, cx);
        }
    })
    .unwrap();
    wait(win, &mut vcx, settled);
    assert!(
        pinned(win, &vcx),
        "the first is not cut off by the end of the second"
    );
    let kept = log.lock().unwrap();
    assert!(kept.iter().any(|(m, _)| m == "profiles.configure"));
}
