use std::time::Duration;

use gpui::{BorrowAppContext, TestAppContext};
use serde_json::{Value, json};
use wings_protocol::api::Connection;
use wings_protocol::core::Phase;
use wings_protocol::core::send_gate::SendGate;
use wings_shell::model::{NavDestination, ShellAction};

use super::super::known::{Report, save_now};
use super::super::send::tests::{asked, enter, sent, with_middleware};
use super::super::settings::titled;
use super::super::store::{self, tests::Disk};
use super::super::tests::{DIRS, Live, live};
use super::super::{begin, get, review};
use crate::globals::ProtocolClientGlobal as Pcg;

fn inventory(rows: &[(&str, &str)], disk: &Disk) -> Value {
    let record = |(id, status): &(&str, &str)| {
        let file = disk.root.join(id).join("plugin.js");
        json!({ "id": id, "name": id, "status": status, "file": file })
    };
    let records: Vec<_> = rows.iter().map(record).collect();
    json!({ "op": "inventory", "records": records })
}

fn look(live: &mut Live) {
    live.edit(|_, window, cx| review(Duration::ZERO, window, cx));
}

fn gate(live: &mut Live) -> SendGate {
    live.edit(|_, _, cx| cx.global::<Pcg>().0.send_gate())
}

fn rows(live: &mut Live) -> Vec<String> {
    live.edit(|ws, _, _| {
        let own = ws.shell.commands.iter().map(|c| c.id.clone());
        own.filter(|id| id.starts_with("plugin:")).collect()
    })
}

/// Lets `disk` stand in for the plugin folder until the test ends.
struct Using;

impl Using {
    fn disk(disk: &Disk) -> Self {
        DIRS.set(Some((disk.root.clone(), disk.config.clone())));
        Self
    }
}

impl Drop for Using {
    fn drop(&mut self) {
        DIRS.set(None);
    }
}

#[gpui::test]
fn a_plugin_that_is_switched_off_takes_its_document_along(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    let disk = Disk::new();
    disk.plugin("bird");
    disk.plugin("spell");
    let _using = Using::disk(&disk);
    live.report(inventory(&[("bird", "loaded"), ("spell", "loaded")], &disk));
    enter(&mut live, "one");
    assert_eq!(asked(&live).len(), 1);

    disk.decide(json!({ "bird": false }));
    look(&mut live);
    assert_eq!(
        live.posted("decisions"),
        [json!({ "bird": false })],
        "off at once"
    );
    assert!(
        live.posted("leave").is_empty(),
        "a message is being looked at"
    );
    // Cancelled messages return to the composer, so none makes the chat busy here.
    let cancel = |live: &mut Live| {
        let seq = asked(live).last().expect("question")["seq"].clone();
        live.report(json!({ "op": "middleware", "seq": seq, "cancelled": true }));
    };
    cancel(&mut live);
    assert_eq!(live.posted("leave").len(), 1);

    // Another message on the way out: the page stays for it.
    enter(&mut live, "two");
    assert_eq!(asked(&live).len(), 2);
    live.report(json!({ "op": "left" }));
    assert!(live.is_running());
    cancel(&mut live);
    assert_eq!(live.posted("leave").len(), 2);

    let before = live.edit(|_, _, cx| get(cx).map(|h| h.next_id));
    live.report(json!({ "op": "left" }));
    assert_ne!(
        live.edit(|_, _, cx| get(cx).map(|h| h.next_id)),
        before,
        "a new document"
    );
    assert_eq!(gate(&mut live), SendGate::Wait, "messages wait for it");
    enter(&mut live, "three");
    assert!(sent(&mut live).is_empty());
    live.follow();
    live.report(json!({ "op": "contributions", "middleware": 1 }));
    live.report(json!({ "op": "ready" }));
    assert_eq!(gate(&mut live), SendGate::Ask);
    assert!(
        sent(&mut live).is_empty(),
        "the other plugin is asked first"
    );
}

/// A document whose only plugin adds a settings page.
fn quiet(live: &mut Live, disk: &Disk) {
    live.report(inventory(&[("workers", "loaded")], disk));
    let page = json!([{ "pluginId": "workers", "id": "page", "label": "Workers" }]);
    live.report(json!({ "op": "contributions", "settings": page }));
}

#[gpui::test]
fn settings_pages_need_no_document_until_they_are_opened(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let disk = Disk::new();
    disk.plugin("workers");
    let _using = Using::disk(&disk);
    quiet(&mut live, &disk);
    live.report(json!({ "op": "quiet", "fresh": true, "why": ["statusBar.right"] }));
    assert!(live.is_running(), "there is something to show");
    live.report(json!({ "op": "quiet", "fresh": true, "why": [] }));
    assert!(!live.is_running());
    assert_eq!(gate(&mut live), SendGate::Open);
    assert_eq!(
        rows(&mut live),
        ["plugin:settings:workers:page"],
        "still offered"
    );
    live.edit(|_, _, cx| assert!(get(cx).expect("host").answers_settings()));

    let open = |live: &mut Live| {
        let id = "plugin:settings:workers:page".to_owned();
        live.edit(|ws, w, cx| ws.handle_shell_action(ShellAction::RunCommand(id), w, cx));
        live.follow();
        quiet(live, &disk);
        live.report(json!({ "op": "ready" }));
        live.edit(|ws, _, cx| {
            assert!(get(cx).expect("host").page.is_some());
            assert_eq!(ws.shell.active_nav, NavDestination::Plugins);
        });
    };
    let close = |live: &mut Live| {
        live.edit(|ws, w, cx| {
            ws.navigate_to(NavDestination::Chats, std::time::Instant::now(), w, cx);
        });
        live.report(json!({ "op": "quiet", "fresh": false, "why": [] }));
    };
    open(&mut live);
    close(&mut live);
    assert!(!live.is_running(), "gone again");

    // A page that saved something may act on it at its next start, so that start happens now.
    open(&mut live);
    live.report(json!({ "op": "storage", "changes": { "hermes.plugin.workers.on": "1" } }));
    let before = live.edit(|_, _, cx| get(cx).map(|h| h.next_id));
    close(&mut live);
    assert!(live.is_running());
    assert_ne!(live.edit(|_, _, cx| get(cx).map(|h| h.next_id)), before);
    assert_eq!(gate(&mut live), SendGate::Wait);
    live.follow();
    live.report(json!({ "op": "contributions", "middleware": 1 }));
    live.report(json!({ "op": "ready" }));
    assert_eq!(
        gate(&mut live),
        SendGate::Ask,
        "and its handler sees every message"
    );
}

#[gpui::test]
fn another_profile_wakes_sleeping_plugins_before_a_message_leaves(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let disk = Disk::new();
    disk.plugin("workers");
    let _using = Using::disk(&disk);
    quiet(&mut live, &disk);
    live.report(json!({ "op": "quiet", "fresh": true, "why": [] }));
    assert!(!live.is_running());
    live.edit(|_, _, cx| cx.notify());
    assert!(!live.is_running(), "a repaint is no reason");
    live.edit(|ws, _, cx| {
        ws.workspace.active_profile = "work".into();
        cx.notify();
    });
    assert!(live.is_running());
    assert_eq!(gate(&mut live), SendGate::Wait);
}

#[gpui::test]
fn a_launch_starts_no_document_for_quiet_plugins(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.edit(|_, _, cx| super::stop(cx));
    let disk = Disk::new();
    let file = disk.plugin("workers");
    let _using = Using::disk(&disk);
    let context = live.edit(|ws, _, cx| super::context(ws, cx));
    let found = super::Quiet {
        key: store::quiet_key(&context, &Default::default()),
        pages: vec![titled("workers", "Workers")],
    };
    let record = store::Record {
        id: "workers".into(),
        name: "Workers".into(),
        status: "loaded".into(),
        file: Some(file.to_string_lossy().into_owned()),
        ..store::Record::default()
    };
    let report = Report {
        records: vec![record],
        quiet: Some(found),
        ..Report::default()
    };
    save_now(&disk.config, &report);
    look(&mut live);
    assert!(!live.is_running());
    assert_eq!(rows(&mut live), ["plugin:settings:workers:page"]);
    assert_eq!(gate(&mut live), SendGate::Open);

    // Together with a plugin nobody has looked at yet, both run.
    disk.plugin("new");
    look(&mut live);
    assert!(live.is_running());
    assert_eq!(gate(&mut live), SendGate::Wait);

    std::fs::remove_dir_all(disk.root.join("new")).expect("remove");
    live.edit(|_, _, cx| super::stop(cx));
    look(&mut live);
    assert!(!live.is_running());
    disk.decide(json!({ "workers": false }));
    look(&mut live);
    assert!(rows(&mut live).is_empty(), "off means gone");
    live.edit(|_, _, cx| assert!(!get(cx).expect("host").answers_settings()));
}

#[gpui::test]
fn the_first_document_waits_for_the_chat_but_not_for_long(cx: &mut TestAppContext) {
    let disk = Disk::new();
    disk.plugin("spell");
    let _using = Using::disk(&disk);
    // As at launch: nothing ran yet, and messages wait until the plugins were looked at.
    let launch = |cx: &mut TestAppContext| {
        let mut live = live(cx);
        live.edit(|_, window, cx| {
            super::stop(cx);
            super::with(cx, |host| (host.next_id, host.checking) = (1, true));
            super::super::send::pump(cx);
            // No chat is open yet.
            cx.update_global::<Pcg, _>(|g, _| g.0.chat.stored.clear());
            begin(window, cx);
        });
        assert!(!live.is_running(), "the chat comes first");
        assert_eq!(gate(&mut live), SendGate::Wait);
        live
    };
    let mut live = launch(cx);
    live.wait(Duration::from_millis(500));
    assert!(!live.is_running());
    live.wait(Duration::from_secs(2));
    assert!(live.is_running(), "without a connection it starts anyway");

    let mut live = launch(cx);
    enter(&mut live, "hello");
    live.wait(Duration::from_millis(60));
    assert!(live.is_running(), "a message needs it now");
    assert!(sent(&mut live).is_empty(), "and still waits for it");

    // The display sleeps: the chat is there, but no frame ever shows it.
    let mut live = launch(cx);
    let frames = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = std::rc::Rc::clone(&frames);
    live.edit(|ws, window, cx| {
        window.on_next_frame(move |_, _| seen.set(1));
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Setup;
            g.0.connect(Connection {
                url: "https://offline.example.test".into(),
                ..Default::default()
            });
            g.0.phase = Phase::Online;
            (g.0.list_settled, g.0.resume_last_session) = (true, Some(false));
        });
        crate::resume_last::on_sync(ws, window, cx);
        assert!(crate::bootstrap::start_marks::ready(cx));
    });
    live.wait(Duration::from_millis(60));
    assert!(live.is_running(), "it does not wait to be drawn");
    assert_eq!(frames.get(), 0);
}
