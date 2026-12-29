use gpui::{Modifiers, TestAppContext, Window};
use serde_json::{Value, json};
use wings_composer::model::StatusAction;
use wings_protocol::sidebar_model::PortalProject;

use super::super::git::tests::Rig;
use super::super::{Cx, Ws};
use super::*;

const BASES: &str = "GET /api/git/base-branches?path=%2Fsrv%2Fwings&profile=default";
const BRANCHES: &str = "GET /api/git/branches?path=%2Fsrv%2Fwings&profile=default";

fn click(rig: &mut Rig, selector: &'static str) {
    let _ = rig.vcx.refresh();
    rig.vcx.run_until_parked();
    let bounds = rig.vcx.debug_bounds(selector);
    let at = bounds.unwrap_or_else(|| panic!("{selector} is not on screen"));
    rig.vcx.simulate_click(at.center(), Modifiers::none());
    rig.wait();
}

fn check_picker(rig: &mut Rig) {
    let win = rig.win;
    crate::chat_search::input::tests::search_chords(&mut rig.vcx, |v| {
        win.read_with(v, |ws, cx| {
            let place = ws
                .status_card
                .dialogs
                .values()
                .next()
                .unwrap()
                .place
                .as_ref()
                .unwrap();
            place
                .picker
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .text()
                .to_owned()
        })
        .unwrap()
    });
}

fn shows(rig: &mut Rig, selector: &'static str) -> bool {
    let _ = rig.vcx.refresh();
    rig.vcx.run_until_parked();
    rig.vcx.debug_bounds(selector).is_some()
}

fn keys(rig: &mut Rig, keys: &str) {
    rig.vcx.simulate_keystrokes(keys);
    rig.wait();
}

fn open(cx: &mut TestAppContext) -> Rig {
    let mut rig = Rig::new(cx);
    rig.seen();
    rig.act(StatusAction::NewWorktree { base: None });
    rig.wait();
    rig
}

/// The bodies of the worktree requests, without what every one carries.
fn added(rig: &mut Rig) -> Vec<Value> {
    let seen = rig.seen();
    let sent = seen
        .iter()
        .filter_map(|line| line.rsplit_once("add?profile=default "));
    sent.map(|(_, body)| serde_json::from_str(body).unwrap())
        .collect()
}

#[gpui::test]
fn the_new_branch_starts_from_the_picked_base(cx: &mut TestAppContext) {
    let mut rig = open(cx);
    assert_eq!(rig.seen(), [BASES], "read once, on opening");
    keys(&mut rig, "m y space i d e a");
    // The picker opens on the chat's own branch; typing narrows it.
    click(&mut rig, "worktree-base");
    assert!(shows(&mut rig, "worktree-picker"));
    check_picker(&mut rig);
    keys(&mut rig, "n e x t enter");
    assert!(!shows(&mut rig, "worktree-picker"));
    keys(&mut rig, "enter");
    let want = json!({ "path": "/srv/wings", "branch": "my-idea", "name": "my-idea",
        "base": "origin/next" });
    assert_eq!(added(&mut rig), [want]);
}

#[gpui::test]
fn the_default_branch_is_the_base_and_escape_closes_only_the_picker(cx: &mut TestAppContext) {
    let mut rig = open(cx);
    rig.seen();
    click(&mut rig, "worktree-base");
    keys(&mut rig, "escape");
    assert!(!shows(&mut rig, "worktree-picker"));
    keys(&mut rig, "x enter");
    assert_eq!(added(&mut rig)[0]["base"], "main");
}

#[gpui::test]
fn another_project_brings_its_own_branches(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.act(StatusAction::NewWorktree { base: None });
    assert!(
        !shows(&mut rig, "worktree-project"),
        "nothing to choose between"
    );
    let known = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
        let profile = cx.global::<Pcg>().0.profile().to_owned();
        let project = |name: &str| PortalProject {
            id: name.into(),
            name: name.into(),
            primary_path: Some(format!("/srv/{name}")),
            ..Default::default()
        };
        let projects = vec![project("wings"), project("site")];
        ws.live.cached_projects.insert(profile, projects);
        cx.notify();
    };
    rig.win.update(&mut rig.vcx, known).unwrap();
    rig.seen();
    keys(&mut rig, "x");
    click(&mut rig, "worktree-project");
    check_picker(&mut rig);
    click(&mut rig, "worktree-row-site");
    let site = "GET /api/git/base-branches?path=%2Fsrv%2Fsite&profile=default";
    assert_eq!(rig.seen(), [site]);
    keys(&mut rig, "enter");
    let sent = added(&mut rig);
    assert_eq!(
        (&sent[0]["path"], &sent[0]["branch"]),
        (&json!("/srv/site"), &json!("x"))
    );
}

#[gpui::test]
fn a_branch_is_converted_and_the_typed_name_survives_the_way_back(cx: &mut TestAppContext) {
    let mut rig = open(cx);
    rig.seen();
    keys(&mut rig, "k e e p");
    click(&mut rig, "status-dialog-convert");
    assert_eq!(rig.seen(), [BRANCHES]);
    click(&mut rig, "status-dialog-back");
    click(&mut rig, "status-dialog-convert");
    assert!(rig.seen().is_empty(), "the lists are kept");
    keys(&mut rig, "o l d enter");
    let want = json!({ "path": "/srv/wings", "existingBranch": "old-idea" });
    assert_eq!(added(&mut rig), [want]);

    let mut rig = open(cx);
    keys(&mut rig, "k e e p");
    click(&mut rig, "status-dialog-convert");
    click(&mut rig, "status-dialog-back");
    keys(&mut rig, "enter");
    assert_eq!(added(&mut rig)[0]["branch"], "keep");
}

#[gpui::test]
fn a_nearly_full_disk_asks_before_it_goes_on(cx: &mut TestAppContext) {
    let mut rig = open(cx);
    keys(&mut rig, "f u l l enter");
    assert!(shows(&mut rig, "worktree-low-disk"));
    assert_eq!(added(&mut rig).len(), 1);
    // Cancel goes back to the dialog, with the name still there.
    click(&mut rig, "status-dialog-cancel");
    assert!(!shows(&mut rig, "worktree-low-disk"));
    keys(&mut rig, "enter");
    assert_eq!(added(&mut rig).len(), 1);
    click(&mut rig, "status-dialog-accept");
    let sent = added(&mut rig);
    let want = (&json!(true), &json!("full"));
    assert_eq!((&sent[0]["ignoreDiskSpace"], &sent[0]["branch"]), want);
}

#[test]
fn names_become_what_git_accepts() {
    assert_eq!(git_ref("my  new idea!"), "my-new-idea");
    assert_eq!(git_ref("/a//b..c"), "a/b.c");
    assert_eq!(git_ref("fix-"), "fix-");
}
