//! Counts what the panel asks the gateway for: while nothing happens, during a turn, and when
//! something changes. Nothing may be asked for on a short timer, or while the panel is hidden.

use std::time::Duration;

use gpui::{BorrowAppContext, TestAppContext};
use serde_json::{Value, json};

use super::freshness::{READ_GAP, RETURN_GAP, SLOW_CHECK};
use super::test_gateway::{Dir, Gateway, open_window, settle};
use super::{Cx, Tool, Ws, files, open, review, state, toggle_panel};
use crate::globals::ProtocolClientGlobal;
use crate::workspace::ConnectionMode;

type Win = gpui::WindowHandle<Ws>;
type Vcx = gpui::VisualTestContext;

/// Lets running requests finish, then a moment more for this computer's own notifications.
fn quiet(win: &Win, vcx: &mut Vcx, gateway: &Gateway) {
    let (mut last, mut calm) = (usize::MAX, 0);
    while calm < 8 {
        settle(win, vcx);
        std::thread::sleep(Duration::from_millis(4));
        let now = gateway.all().len();
        calm = if now == last { calm + 1 } else { 0 };
        last = now;
    }
}

/// Lets `seconds` go by. Requests run in real time, so each read finishes before the clock moves on.
fn pass(win: &Win, vcx: &mut Vcx, gateway: &Gateway, seconds: u64) {
    for _ in 0..seconds {
        let before = gateway.all().len();
        vcx.background_executor
            .advance_clock(Duration::from_secs(1));
        vcx.run_until_parked();
        let reading = act(win, vcx, |ws, _, _| {
            files::is_reading(ws) || review::is_reading(ws)
        });
        if reading || gateway.all().len() != before {
            quiet(win, vcx, gateway);
        }
    }
    quiet(win, vcx, gateway);
}

fn act<R>(
    win: &Win,
    vcx: &mut Vcx,
    f: impl FnOnce(&mut Ws, &mut gpui::Window, &mut Cx<'_>) -> R,
) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

fn event(win: &Win, vcx: &mut Vcx, kind: &str, payload: Value) {
    act(win, vcx, |_, _, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.tabs[0]
                .chat
                .receive(&json!({ "type": kind, "payload": payload }));
        });
        cx.notify();
    });
}

fn busy(win: &Win, vcx: &mut Vcx, on: bool) {
    act(win, vcx, |ws, _, cx| {
        ws.workspace.composer.busy = on;
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.tabs[0].chat.busy = on);
        cx.notify();
    });
}

/// Where the workspace is: folders on another machine cannot be watched from here.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    Local,
    Remote,
}

/// A project with three folders open, shown in `tool`.
fn project(
    cx: &mut TestAppContext,
    gateway: &Gateway,
    dir: &Dir,
    tool: Tool,
    place: Place,
) -> (Win, Vcx) {
    dir.write(".gitignore", "target/\n");
    for name in ["a", "b", "c", "closed"] {
        dir.write(&format!("{name}/one.txt"), "1\n");
    }
    dir.commit_all();
    dir.write("a/two.txt", "2\n");
    if place == Place::Local {
        pass_git_second();
    }
    let (win, mut vcx) = open_window(cx, gateway, &dir.str());
    act(&win, &mut vcx, |ws, _, cx| {
        if place == Place::Remote {
            ws.workspace.connection_id = "far".into();
            ws.workspace.sidebar.cloud_connections.insert("far".into());
        }
        cx.notify();
    });
    act(&win, &mut vcx, |ws, w, cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            (chat.id, chat.stored) = ("rt1".into(), "s1".into());
            chat.cwd = Some(dir.str());
        });
        open(ws, tool, w, cx);
    });
    quiet(&win, &mut vcx, gateway);
    if tool == Tool::Files {
        for name in ["a", "b", "c"] {
            act(&win, &mut vcx, |ws, _, cx| {
                files::set_open(ws, &dir.path(name), true, cx)
            });
            quiet(&win, &mut vcx, gateway);
        }
    }
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(state(ws).front(), Some(tool));
        assert_eq!(super::is_local(ws), place == Place::Local);
    });
    if place == Place::Local {
        watching(&win, &mut vcx);
    }
    // What a test changes next happens after everything read so far.
    pass(&win, &mut vcx, gateway, 1);
    gateway.forget();
    (win, vcx)
}

/// A one-minute turn that writes ten files and also reads ten.
fn turn(win: &Win, vcx: &mut Vcx, gateway: &Gateway, dir: &Dir) {
    busy(win, vcx, true);
    quiet(win, vcx, gateway);
    for n in 0..10 {
        dir.write(&format!("a/new{n}.txt"), "x\n");
        // This computer's own notification arrives before the tool says it is done.
        std::thread::sleep(Duration::from_millis(20));
        vcx.run_until_parked();
        let path = dir.path(&format!("a/new{n}.txt"));
        let id = format!("w{n}");
        event(
            win,
            vcx,
            "tool.start",
            json!({ "tool_id": id, "name": "write_file" }),
        );
        event(
            win,
            vcx,
            "tool.complete",
            json!({
                "tool_id": id, "name": "write_file", "args": { "path": path },
            }),
        );
        event(
            win,
            vcx,
            "tool.complete",
            json!({ "tool_id": format!("r{n}"), "name": "read_file" }),
        );
        pass(win, vcx, gateway, 6);
    }
    busy(win, vcx, false);
    pass(win, vcx, gateway, 5);
}

/// Until the second of a commit is over, every status makes git update its index again, which is
/// reported as a change. The app reads at most once a second, but this clock is faster than git's.
fn pass_git_second() {
    std::thread::sleep(Duration::from_millis(1_100));
}

/// Waits until this computer's folders are being watched.
fn watching(win: &Win, vcx: &mut Vcx) {
    for _ in 0..1_000 {
        if act(win, vcx, |ws, _, _| state(ws).fresh.is_watching()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the folders are not watched");
}

/// Runs the app until `done` holds, letting real notifications arrive.
fn until(
    win: &Win,
    vcx: &mut Vcx,
    gateway: &Gateway,
    what: &str,
    mut done: impl FnMut(&mut Ws) -> bool,
) {
    for _ in 0..1_000 {
        vcx.background_executor
            .advance_clock(Duration::from_millis(20));
        if act(win, vcx, |ws, _, _| done(ws)) {
            return;
        }
        // As in `pass`: a slow read must not look like many seconds, which allow another one.
        let reading = act(win, vcx, |ws, _, _| {
            files::is_reading(ws) || review::is_reading(ws)
        });
        if reading {
            quiet(win, vcx, gateway);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

fn hide(win: &Win, vcx: &mut Vcx, gateway: &Gateway) {
    act(win, vcx, |ws, _, cx| toggle_panel(ws, cx));
    assert!(act(win, vcx, |ws, _, _| state(ws).front().is_none()));
    quiet(win, vcx, gateway);
    gateway.forget();
}

fn report(gateway: &Gateway, what: &str) -> usize {
    let all = gateway.all();
    let mut kinds: Vec<(String, usize)> = Vec::new();
    for r in &all {
        match kinds.iter_mut().find(|(p, _)| *p == r.path) {
            Some((_, n)) => *n += 1,
            None => kinds.push((r.path.clone(), 1)),
        }
    }
    println!(
        "TRAFFIC {what}: {} requests, {} bytes {kinds:?}",
        all.len(),
        gateway.sent()
    );
    gateway.forget();
    all.len()
}

#[gpui::test]
fn nothing_is_asked_for_while_idle_or_hidden(cx: &mut TestAppContext) {
    for tool in [Tool::Files, Tool::Review] {
        for place in [Place::Local, Place::Remote] {
            let (gateway, dir) = (Gateway::start(), Dir::new());
            let (win, mut vcx) = project(cx, &gateway, &dir, tool, place);
            pass(&win, &mut vcx, &gateway, 300);
            let lists = gateway.seen("/api/fs/list").len();
            let idle = report(&gateway, &format!("{tool:?} {place:?} visible idle 5 min"));
            match (place, tool) {
                (Place::Local, _) => assert_eq!(idle, 0),
                // One check a minute: the four open folders, the ignore rules, and the status.
                (Place::Remote, Tool::Files) => assert_eq!((idle, lists), (30, 20)),
                // One list a minute, and nothing that makes the gateway ask others.
                (Place::Remote, _) => assert_eq!(idle, 5),
            }
            turn(&win, &mut vcx, &gateway, &dir);
            let during = report(&gateway, &format!("{tool:?} {place:?} visible turn"));
            assert!(during > 0 && during <= 40, "{during}");
            hide(&win, &mut vcx, &gateway);
            pass(&win, &mut vcx, &gateway, 300);
            let what = format!("{tool:?} {place:?} hidden idle 5 min");
            assert_eq!(report(&gateway, &what), 0);
            turn(&win, &mut vcx, &gateway, &dir);
            let what = format!("{tool:?} {place:?} hidden turn");
            assert_eq!(report(&gateway, &what), 0);
            // Shown again, it reads what it missed once.
            act(&win, &mut vcx, |ws, _, cx| toggle_panel(ws, cx));
            pass(&win, &mut vcx, &gateway, 5);
            let again = report(&gateway, &format!("{tool:?} {place:?} shown again"));
            assert!((1..=6).contains(&again), "{again}");
        }
    }
}

#[gpui::test]
fn a_write_reads_only_its_folder(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = project(cx, &gateway, &dir, Tool::Files, Place::Remote);
    pass(&win, &mut vcx, &gateway, 2);
    dir.write("b/new.txt", "x");
    let write = |path: String| json!({ "name": "write_file", "args": { "path": path } });
    event(
        &win,
        &mut vcx,
        "tool.complete",
        write(dir.path("b/new.txt")),
    );
    pass(&win, &mut vcx, &gateway, 3);
    let lists = gateway.seen("/api/fs/list");
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].query["path"], dir.path("b"));
    assert_eq!(gateway.all().len(), 2, "the folder and the status");
    assert!(act(&win, &mut vcx, |ws, _, _| {
        state(ws).files.names().contains(&"new.txt".to_owned())
    }));
    gateway.forget();
    // Outside the workspace, and by a tool that only reads: nothing.
    event(
        &win,
        &mut vcx,
        "tool.complete",
        write("/elsewhere/x".into()),
    );
    let read = json!({ "name": "read_file", "args": { "path": dir.path("a/one.txt") } });
    event(&win, &mut vcx, "tool.complete", read);
    for n in 0..20 {
        let tick = json!({ "subagent_id": format!("s{n}"), "goal": "g", "tool_name": "x" });
        event(&win, &mut vcx, "subagent.progress", tick);
    }
    pass(&win, &mut vcx, &gateway, 3);
    assert_eq!(gateway.all().len(), 0);
    // A closed folder waits until it is opened, then shows what changed.
    act(&win, &mut vcx, |ws, _, cx| {
        files::set_open(ws, &dir.path("c"), false, cx)
    });
    dir.write("c/late.txt", "x");
    event(
        &win,
        &mut vcx,
        "tool.complete",
        write(dir.path("c/late.txt")),
    );
    pass(&win, &mut vcx, &gateway, 3);
    assert!(gateway.seen("/api/fs/list").is_empty());
    act(&win, &mut vcx, |ws, _, cx| {
        files::set_open(ws, &dir.path("c"), true, cx)
    });
    until(&win, &mut vcx, &gateway, "the late file", |ws| {
        state(ws).files.names().contains(&"late.txt".to_owned())
    });
}

/// A linked folder, like a short Windows name, is spelled otherwise than its repository.
#[cfg(unix)]
#[gpui::test]
fn a_write_under_a_second_name_of_the_folder_reads_review_again(cx: &mut TestAppContext) {
    let (gateway, dir, place) = (Gateway::start(), Dir::new(), Dir::new());
    let (win, mut vcx) = project(cx, &gateway, &dir, Tool::Review, Place::Remote);
    let short = place.path("SHORT~1");
    std::os::unix::fs::symlink(&dir.0, &short).unwrap();
    // The gateway resolves the folder before it looks for the repository.
    let root = dir.str();
    gateway.answer(move |r| (r.path == "/api/fs/git-root").then(|| (200, json!({ "root": root }))));
    act(&win, &mut vcx, |ws, _, cx| {
        ws.shell.status_bar.cwd = Some(short.clone());
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.tabs[0].chat.cwd = Some(short.clone());
        });
        cx.notify();
    });
    pass(&win, &mut vcx, &gateway, 3);
    gateway.forget();
    dir.write("b/new.txt", "x");
    let write = |path: String| json!({ "name": "write_file", "args": { "path": path } });
    let path = format!("{short}/b/new.txt");
    event(&win, &mut vcx, "tool.complete", write(path));
    pass(&win, &mut vcx, &gateway, 3);
    assert_eq!(gateway.seen("/api/git/review/list").len(), 1);
    gateway.forget();
    event(
        &win,
        &mut vcx,
        "tool.complete",
        write("/elsewhere/x".into()),
    );
    pass(&win, &mut vcx, &gateway, 3);
    assert_eq!(gateway.all().len(), 0);
}

#[gpui::test]
fn a_burst_becomes_one_read_and_one_after_it(cx: &mut TestAppContext) {
    for tool in [Tool::Files, Tool::Review] {
        let (gateway, dir) = (Gateway::start(), Dir::new());
        let (win, mut vcx) = project(cx, &gateway, &dir, tool, Place::Remote);
        pass(&win, &mut vcx, &gateway, 2);
        gateway.forget();
        for _ in 0..50 {
            event(
                &win,
                &mut vcx,
                "tool.complete",
                json!({ "name": "terminal" }),
            );
        }
        quiet(&win, &mut vcx, &gateway);
        vcx.background_executor.advance_clock(READ_GAP);
        pass(&win, &mut vcx, &gateway, 5);
        let route = match tool {
            Tool::Files => "/api/git/status",
            _ => "/api/git/review/list",
        };
        assert_eq!(gateway.seen(route).len(), 2, "{tool:?}");
    }
}

#[gpui::test]
fn changes_by_other_programs_arrive(cx: &mut TestAppContext) {
    // Here: at once, from the file system's own notification.
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = project(cx, &gateway, &dir, Tool::Files, Place::Local);
    dir.write("a/outside.txt", "x");
    until(&win, &mut vcx, &gateway, "the outside file", |ws| {
        state(ws).files.names().contains(&"outside.txt".to_owned())
    });
    quiet(&win, &mut vcx, &gateway);
    // A commit changes no folder on screen, only how files are marked.
    gateway.forget();
    dir.git(&["add", "-A"]);
    dir.git(&["commit", "-q", "-m", "more"]);
    pass_git_second();
    until(&win, &mut vcx, &gateway, "the clean marks", |ws| {
        state(ws).files.changed_count() == 0
    });
    // Asking for the status can make git update its own index, which is reported as well. That
    // settles after another read; it must not go on.
    for _ in 0..4 {
        pass(&win, &mut vcx, &gateway, 5);
        std::thread::sleep(Duration::from_millis(50));
    }
    let reads = gateway.all().len();
    let paths: Vec<_> = gateway.all().into_iter().map(|r| r.path).collect();
    assert!(reads <= 5, "{paths:?}");
    gateway.forget();
    pass(&win, &mut vcx, &gateway, 60);
    assert_eq!(gateway.all().len(), 0);

    // Elsewhere: by the slow check.
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = project(cx, &gateway, &dir, Tool::Files, Place::Remote);
    dir.write("a/outside.txt", "x");
    let shows = |ws: &mut Ws| state(ws).files.names().contains(&"outside.txt".to_owned());
    pass(&win, &mut vcx, &gateway, SLOW_CHECK.as_secs() / 2);
    assert!(!act(&win, &mut vcx, |ws, _, _| shows(ws)));
    pass(&win, &mut vcx, &gateway, SLOW_CHECK.as_secs());
    assert!(act(&win, &mut vcx, |ws, _, _| shows(ws)));
}

#[gpui::test]
fn returning_to_the_window_reads_once(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = project(cx, &gateway, &dir, Tool::Review, Place::Remote);
    let lists = |g: &Gateway| g.seen("/api/git/review/list").len();
    vcx.deactivate_window();
    vcx.run_until_parked();
    act(&win, &mut vcx, |_, w, _| w.activate_window());
    pass(&win, &mut vcx, &gateway, 2);
    assert_eq!(lists(&gateway), 0, "it was read moments ago");
    vcx.deactivate_window();
    pass(&win, &mut vcx, &gateway, RETURN_GAP.as_secs());
    act(&win, &mut vcx, |_, w, _| w.activate_window());
    pass(&win, &mut vcx, &gateway, 3);
    assert_eq!(lists(&gateway), 1);
}

#[gpui::test]
fn offline_waits_and_reconnecting_reads_once(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = project(cx, &gateway, &dir, Tool::Files, Place::Remote);
    act(&win, &mut vcx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Connecting;
        cx.notify();
    });
    event(
        &win,
        &mut vcx,
        "tool.complete",
        json!({ "name": "terminal" }),
    );
    pass(&win, &mut vcx, &gateway, 120);
    assert_eq!(gateway.all().len(), 0);
    act(&win, &mut vcx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.connection_generation += 1;
        cx.notify();
    });
    pass(&win, &mut vcx, &gateway, 5);
    assert_eq!(gateway.seen("/api/git/status").len(), 1);
}

#[gpui::test]
fn a_preview_is_read_again_only_when_its_file_changed(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = project(cx, &gateway, &dir, Tool::Files, Place::Remote);
    let (path, text) = (dir.path("a/one.txt"), "/api/fs/read-text");
    act(&win, &mut vcx, |ws, _, cx| {
        let entry = files::api::Entry {
            name: "one.txt".into(),
            path,
            is_dir: false,
        };
        files::open_preview(ws, entry, cx);
    });
    let settle = |vcx: &mut Vcx| {
        event(&win, vcx, "tool.complete", json!({ "name": "terminal" }));
        pass(&win, vcx, &gateway, 3);
    };
    pass(&win, &mut vcx, &gateway, 2);
    settle(&mut vcx);
    gateway.forget();
    settle(&mut vcx);
    settle(&mut vcx);
    assert_eq!(gateway.seen("/api/fs/stat").len(), 2);
    assert_eq!(
        gateway.all().len(),
        2,
        "neither the text nor the covered tree"
    );
    dir.write("a/one.txt", "changed");
    settle(&mut vcx);
    assert_eq!(gateway.seen(text).len(), 1);
    // The tree catches up when it is visible again.
    gateway.forget();
    act(&win, &mut vcx, |ws, _, cx| files::close_preview(ws, cx));
    pass(&win, &mut vcx, &gateway, 3);
    assert_eq!(gateway.seen("/api/git/status").len(), 1);
}

#[gpui::test]
fn a_change_while_the_watched_folders_change_is_not_lost(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = project(cx, &gateway, &dir, Tool::Files, Place::Local);
    pass(&win, &mut vcx, &gateway, 2);
    dir.write("a/during.txt", "x");
    std::thread::sleep(Duration::from_millis(20));
    vcx.run_until_parked();
    // Closing a folder replaces the watch before the change above was looked at.
    act(&win, &mut vcx, |ws, _, cx| {
        files::set_open(ws, &dir.path("c"), false, cx)
    });
    until(&win, &mut vcx, &gateway, "the file", |ws| {
        state(ws).files.names().contains(&"during.txt".to_owned())
    });
}

#[gpui::test]
fn a_short_look_away_misses_nothing(cx: &mut TestAppContext) {
    for tool in [Tool::Files, Tool::Review] {
        let (gateway, dir) = (Gateway::start(), Dir::new());
        let (win, mut vcx) = project(cx, &gateway, &dir, tool, Place::Local);
        hide(&win, &mut vcx, &gateway);
        dir.write("a/unseen.txt", "x");
        pass(&win, &mut vcx, &gateway, 2);
        act(&win, &mut vcx, |ws, _, cx| toggle_panel(ws, cx));
        until(&win, &mut vcx, &gateway, "the file", |ws| {
            let listed = state(ws).files.names().contains(&"unseen.txt".to_owned());
            listed
                || state(ws)
                    .review
                    .names()
                    .contains(&"a/unseen.txt".to_owned())
        });
    }
}
