//! The folder dialog for another machine, against a gateway with real folders.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::Modifiers;

use super::*;
use crate::folder_picker;

type Answer = Rc<RefCell<Option<Option<PathBuf>>>>;

fn remote_window(cx: &mut TestAppContext, gateway: &Gateway, dir: &Dir) -> (Win, Vcx) {
    let (win, mut vcx) = files_window(cx, gateway, dir);
    act(&win, &mut vcx, |ws, _, _| {
        let id = ws.workspace.connection_id.clone();
        ws.workspace.sidebar.cloud_connections.insert(id);
    });
    (win, vcx)
}

/// Asks for a folder; the cell is filled once the dialog has answered.
fn ask(win: &Win, vcx: &mut Vcx, start: Option<String>) -> Answer {
    let answer = Answer::default();
    let out = Rc::clone(&answer);
    act(win, vcx, |ws, w, cx| {
        let profile = ws.workspace.active_profile.clone();
        let start = start.as_deref();
        let picked = folder_picker::pick(ws, "Pick", &profile, start, Some(w), cx);
        cx.spawn(async move |_, _| {
            let path = picked.await.and_then(|p| p.into_iter().next());
            *out.borrow_mut() = Some(path);
        })
        .detach();
    });
    listed(win, vcx);
    answer
}

fn listed(win: &Win, vcx: &mut Vcx) {
    wait(win, vcx, "the folders", |ws| {
        let picker = ws.live.folder_picker.as_ref();
        picker.is_none_or(folder_picker::FolderPicker::is_ready)
    });
    vcx.run_until_parked();
}

fn click(vcx: &mut Vcx, what: &'static str) {
    let at = vcx.debug_bounds(what).expect(what).center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

#[gpui::test]
fn a_folder_of_another_machine_is_made_and_chosen(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("src/a.txt", "a");
    let (win, mut vcx) = remote_window(cx, &gateway, &dir);
    let answer = ask(&win, &mut vcx, Some(dir.str()));

    // One name only, never a way out of the folder on screen.
    click(&mut vcx, "folder-picker-new");
    vcx.simulate_input("../out");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(gateway.seen("/api/files/mkdir").is_empty());
    // Escape gives the name up and keeps the dialog.
    vcx.simulate_keystrokes("escape");
    assert!(act(&win, &mut vcx, |ws, _, _| ws
        .live
        .folder_picker
        .is_some()));

    click(&mut vcx, "folder-picker-new");
    vcx.simulate_input("new one");
    vcx.simulate_keystrokes("enter");
    listed(&win, &mut vcx);
    assert!(dir.0.join("new one").is_dir());
    assert_eq!(*answer.borrow(), None);
    click(&mut vcx, "folder-picker-select");
    assert_eq!(*answer.borrow(), Some(Some(dir.0.join("new one"))));
    assert!(act(&win, &mut vcx, |ws, _, _| ws
        .live
        .folder_picker
        .is_none()));
}

#[gpui::test]
fn a_refused_folder_says_why_and_the_name_stays(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = remote_window(cx, &gateway, &dir);
    ask(&win, &mut vcx, Some(dir.str()));
    gateway.answer(|r| {
        let no = serde_json::json!({ "detail": "Directory is not writable" });
        (r.path == "/api/files/mkdir").then_some((403, no))
    });
    click(&mut vcx, "folder-picker-new");
    vcx.simulate_input("x");
    vcx.simulate_keystrokes("enter");
    listed(&win, &mut vcx);
    let said = act(&win, &mut vcx, |ws, _, cx| {
        ws.live
            .folder_picker
            .as_ref()
            .and_then(|p| p.naming_state(cx))
    });
    let (name, error) = said.expect("still naming");
    assert_eq!(name, "x");
    assert!(error.expect("a reason").contains("not writable"));
}

#[gpui::test]
fn it_starts_where_chats_start_and_leaving_answers_nothing(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = remote_window(cx, &gateway, &dir);
    let start = dir.str();
    gateway.answer(move |r| {
        let cwd = serde_json::json!({ "cwd": start, "branch": "" });
        (r.path == "/api/fs/default-cwd").then_some((200, cwd))
    });
    let first = ask(&win, &mut vcx, None);
    let listed_dirs = gateway.seen("/api/fs/list");
    assert_eq!(
        listed_dirs.last().expect("a listing").query["path"],
        dir.str()
    );
    // A second question ends the first one.
    let second = ask(&win, &mut vcx, None);
    assert_eq!(
        (first.borrow().clone(), second.borrow().clone()),
        (Some(None), None)
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(*second.borrow(), Some(None));

    // A machine that was left has no say in the new one.
    let third = ask(&win, &mut vcx, None);
    act(&win, &mut vcx, |ws, _, _| {
        ws.live.connection_generation += 1
    });
    click(&mut vcx, "folder-picker-select");
    assert_eq!(*third.borrow(), Some(None));
}
