use std::path::Path;
use std::time::Duration;

use gpui::TestAppContext;
use serde_json::{Value, json};
use wings_protocol::core::send_gate::SendGate;

use super::super::send::tests::{asked, enter, sent};
use super::super::store::tests::{Disk, record};
use super::super::store::{KNOWN_FILE, scan_in, write_json};
use super::super::tests::{DIRS, Live, starting};
use super::super::{PluginHost, get, review, with};
use super::{Report, SaveOrder, save};
use crate::globals::ProtocolClientGlobal as Pcg;

fn report(status: &str, file: &Path, decisions: Value) -> Report {
    Report {
        records: vec![record("workers", status, file)],
        decisions,
        ..Report::default()
    }
}

fn wanted(disk: &Disk) -> bool {
    scan_in(&disk.root, &disk.config, "").wanted()
}

/// Saves run on other threads, so any of them can be first.
#[test]
fn the_newest_report_wins_in_every_order_of_saving() {
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for (newest, on) in [("loaded", true), ("disabled", false)] {
        for order in orders {
            let disk = Disk::new();
            let file = disk.plugin("workers");
            let turns = SaveOrder::new();
            let reports = ["disabled", "error", newest].map(|status| {
                let report = report(status, &file, json!({}));
                (turns.turn(), report)
            });
            for at in order {
                let (turn, report) = &reports[at];
                save(&disk.config, &turns, *turn, report);
            }
            assert_eq!(wanted(&disk), on, "{newest} {order:?}");
        }
    }
}

#[test]
fn saves_from_many_threads_leave_the_newest() {
    let disk = Disk::new();
    let file = disk.plugin("workers");
    let turns = SaveOrder::new();
    std::thread::scope(|scope| {
        for at in 0..40 {
            let status = if at == 39 { "loaded" } else { "disabled" };
            let (turn, report) = (turns.turn(), report(status, &file, json!({})));
            let (turns, config) = (&turns, &disk.config);
            scope.spawn(move || save(config, turns, turn, &report));
        }
    });
    assert!(wanted(&disk));
}

#[test]
fn only_a_choice_or_its_own_default_keeps_a_plugin_off() {
    let disk = Disk::new();
    let file = disk.plugin("workers");
    let learn = |status: &str, decisions: Value| {
        let turns = SaveOrder::new();
        let report = report(status, &file, decisions);
        save(&disk.config, &turns, turns.turn(), &report);
    };
    // What the last version could write during a mere start.
    let stamp = super::state_of(file.parent().expect("folder"));
    let old = json!({ "workers": { "id": "workers", "stamp": stamp, "on": false } });
    write_json(&disk.config, KNOWN_FILE, &old, 1024);
    assert!(wanted(&disk), "looked at again");

    learn("loaded", json!({}));
    learn("error", json!({}));
    assert!(wanted(&disk), "a failed load");
    // The user's choice is not the plugin's own default, and it wins over any record.
    learn("disabled", json!({ "workers": false }));
    disk.decide(json!({ "workers": false }));
    assert!(!wanted(&disk));
    disk.decide(json!({}));
    assert!(wanted(&disk));
    learn("disabled", json!({}));
    assert!(!wanted(&disk), "off by its own default");
    disk.decide(json!({ "workers": true }));
    assert!(wanted(&disk), "the record contradicts the choice");
    // An installer's mark was what kept it off.
    disk.decide(json!({}));
    let marker = file.with_file_name(".hermes-package.json");
    std::fs::write(&marker, r#"{ "package": "workers", "source": "/x" }"#).expect("marker");
    learn("disabled", json!({}));
    assert!(!wanted(&disk));
    std::fs::remove_file(marker).expect("marker");
    assert!(wanted(&disk));
}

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

fn show(live: &mut Live, disk: &Disk, status: &str, handler: bool) {
    let file = disk.root.join("workers").join("plugin.js");
    let by: &[&str] = if handler { &["workers"] } else { &[] };
    let middleware = json!({ "op": "contributions", "middleware": by.len(), "middlewareBy": by });
    live.report(middleware);
    let row = json!({ "id": "workers", "name": "Workers", "status": status, "file": file });
    live.report(json!({ "op": "inventory", "records": [row] }));
}

fn gate(live: &mut Live) -> SendGate {
    live.edit(|_, _, cx| cx.global::<Pcg>().0.send_gate())
}

fn saved(disk: &Disk) -> Option<String> {
    std::fs::read_to_string(disk.config.join(KNOWN_FILE)).ok()
}

/// The bug: a start was saved as "off" before the plugin ran.
#[gpui::test(iterations = 10)]
fn quitting_while_plugins_start_changes_no_record(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let file = disk.plugin("workers");
    let turns = SaveOrder::new();
    let before = report("loaded", &file, json!({}));
    save(&disk.config, &turns, turns.turn(), &before);
    let before = saved(&disk);
    let mut live = starting(cx);
    let _using = Using::disk(&disk);
    show(&mut live, &disk, "disabled", false);
    live.edit(|_, _, cx| super::super::stop(cx));
    assert_eq!(saved(&disk), before);
    assert!(wanted(&disk));
}

#[gpui::test(iterations = 10)]
fn a_start_and_a_crash_save_what_really_runs(cx: &mut TestAppContext) {
    let disk = Disk::new();
    disk.plugin("workers");
    let mut live = starting(cx);
    let _using = Using::disk(&disk);
    show(&mut live, &disk, "disabled", false);
    show(&mut live, &disk, "loaded", true);
    live.report(json!({ "op": "ready" }));
    let after = saved(&disk);
    assert!(wanted(&disk) && after.is_some());
    live.edit(|_, window, cx| super::super::restart(window, cx));
    assert_eq!(saved(&disk), after);
    assert_eq!(gate(&mut live), SendGate::Wait);
}

#[gpui::test(iterations = 10)]
fn closing_the_first_window_during_a_start_changes_no_record(cx: &mut TestAppContext) {
    let disk = Disk::new();
    disk.plugin("workers");
    let mut live = starting(cx);
    let _using = Using::disk(&disk);
    let second = live.second_window();
    show(&mut live, &disk, "disabled", false);
    live.edit(|_, window, _| window.remove_window());
    assert_eq!(saved(&disk), None);
    let runs = second.update(&mut live.cx, |_, _, cx| {
        let host = get(cx).expect("host");
        assert!(host.is_running(), "the other window took over");
        host.running.as_ref().is_some_and(|r| r.ready)
    });
    assert!(!runs.expect("window"), "and messages wait for it");
    assert!(wanted(&disk));
}

#[gpui::test]
fn messages_wait_for_a_handler_whose_plugin_fails(cx: &mut TestAppContext) {
    let disk = Disk::new();
    disk.plugin("workers");
    let mut live = starting(cx);
    let _using = Using::disk(&disk);
    show(&mut live, &disk, "loaded", true);
    live.report(json!({ "op": "ready" }));
    assert_eq!(gate(&mut live), SendGate::Ask);

    // The next start: the file is there, but it does not load.
    let found = scan_in(&disk.root, &disk.config, "");
    assert_eq!(
        found.guards.get("workers").map(String::as_str),
        Some("workers")
    );
    show(&mut live, &disk, "error", false);
    assert_eq!(gate(&mut live), SendGate::Wait);
    let found = scan_in(&disk.root, &disk.config, "");
    assert_eq!(found.guards.len(), 1, "also after another restart");
    enter(&mut live, "secret");
    assert!(sent(&mut live).is_empty());
    let told = live.edit(|ws, _, _| {
        let title = |t: &&wings_shell::model::ToastItem| t.title.contains("workers");
        ws.shell.toasts.iter().filter(title).count()
    });
    assert_eq!(told, 1);
    show(&mut live, &disk, "loaded", true);
    assert_eq!(
        asked(&live).len(),
        1,
        "repaired: it sees the message that waited"
    );

    show(&mut live, &disk, "error", false);
    disk.decide(json!({ "workers": false }));
    live.edit(|_, window, cx| review(Duration::ZERO, window, cx));
    assert_eq!(gate(&mut live), SendGate::Open, "switched off by the user");
}

#[gpui::test]
fn no_message_leaves_when_the_page_of_a_handler_cannot_run(cx: &mut TestAppContext) {
    let mut live = starting(cx);
    live.edit(|_, _, cx| {
        super::super::stop(cx);
        with(cx, |host: &mut PluginHost| {
            host.guards.insert("workers".into(), "workers".into());
            host.unavailable = true;
        });
        super::super::send::pump(cx);
    });
    assert_eq!(gate(&mut live), SendGate::Shut);
    live.edit(|_, _, cx| with(cx, |host| host.guards.clear()));
    live.edit(|_, _, cx| super::super::send::pump(cx));
    assert_eq!(gate(&mut live), SendGate::Open, "nobody is skipped");
}
