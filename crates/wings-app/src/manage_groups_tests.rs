use std::sync::{Arc, Mutex};
use std::time::Instant;

use gpui::{Modifiers, TestAppContext, VisualTestContext as Vcx, WindowHandle};
use wings_sidebar::model::{ProfileMenuAction, ProfileMenuKind, SidebarAction};

use super::*;
use crate::agent_meta_glue::remote::tests::{key, known, machine, tick_at, wait, window};
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines::tests::{
    list, source,
};

const LAB: &str = "manage-groups-row-Lab";

fn click(vcx: &mut Vcx, selector: &'static str) {
    vcx.run_until_parked();
    let at = vcx.debug_bounds(selector).expect(selector).center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
}

fn dialog(cx: &mut TestAppContext, lab: &str) -> (WindowHandle<WingsWorkspace>, Vcx) {
    let (win, mut vcx) = window(cx, lab, "http://127.0.0.1:9");
    tick_at(win, &mut vcx, Instant::now());
    wait(win, &mut vcx, known);
    let action = SidebarAction::ProfileMenu(ProfileMenuAction {
        connection_id: Some("lab".into()),
        profile: Some("default".into()),
        kind: ProfileMenuKind::ManageGroups,
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(action, w, cx)
    })
    .unwrap();
    vcx.run_until_parked();
    (win, vcx)
}

fn groups(win: WindowHandle<WingsWorkspace>, vcx: &Vcx) -> Vec<String> {
    win.read_with(vcx, |ws, _| groups_of(ws, &key())).unwrap()
}

#[gpui::test]
fn a_tick_joins_and_leaves_and_a_group_nobody_names_is_gone(cx: &mut TestAppContext) {
    let (lab, log) = machine(&Arc::new(Mutex::new(false)));
    let (win, mut vcx) = dialog(cx, &lab);
    assert_eq!(groups(win, &vcx), ["Lab"]);
    // Another agent names a second group, which is then on offer.
    win.update(&mut vcx, |ws, _, cx| {
        let facts = wings_sidebar::agents::agent_sections::AgentFacts {
            groups: vec!["Ops".into()],
            ..Default::default()
        };
        ws.workspace.sidebar.bots.facts.insert("ada".into(), facts);
        cx.notify();
    })
    .unwrap();
    click(&mut vcx, "manage-groups-row-Ops");
    assert_eq!(groups(win, &vcx), ["Lab", "Ops"]);
    click(&mut vcx, "manage-groups-leave");
    assert_eq!(groups(win, &vcx), Vec::<String>::new());
    let last = |log: &crate::agent_meta_glue::remote::tests::Log| {
        let calls = log.lock().unwrap();
        calls
            .last()
            .map(|c| c.1["ui_meta"]["hermes-bots"]["groups"].clone())
    };
    wait(win, &mut vcx, |_| last(&log) == Some(serde_json::json!([])));
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(LAB).is_none());
}

#[gpui::test]
fn an_agent_whose_machine_is_away_is_locked_and_says_why(cx: &mut TestAppContext) {
    let (lab, log) = machine(&Arc::new(Mutex::new(false)));
    let (win, mut vcx) = dialog(cx, &lab);
    let before = log.lock().unwrap().len();
    win.update(&mut vcx, |ws, _, cx| {
        list(ws, &[source("home", true), source("lab", false)]);
        cx.notify();
    })
    .unwrap();
    click(&mut vcx, LAB);
    assert!(vcx.debug_bounds("manage-groups-locked").is_some());
    click(&mut vcx, "manage-groups-leave");
    assert_eq!(groups(win, &vcx), ["Lab"]);
    assert_eq!(log.lock().unwrap().len(), before);
}

#[gpui::test]
fn a_new_name_opens_new_group_chat_with_a_local_agent_chosen(cx: &mut TestAppContext) {
    let (lab, _) = machine(&Arc::new(Mutex::new(false)));
    let (win, mut vcx) = dialog(cx, &lab);
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.sidebar.agents = vec![wings_sidebar::model::AgentCardModel {
            profile: "ada".into(),
            ..Default::default()
        }];
        open(ws, "ada", w, cx);
    })
    .unwrap();
    click(&mut vcx, "manage-groups-create");
    let is_open = |vcx: &Vcx| win.read_with(vcx, |ws, _| ws.live.agent_meta.groups.is_some());
    assert!(is_open(&vcx).unwrap(), "no name yet");
    win.update(&mut vcx, |ws, _, cx| {
        let name = ws.live.agent_meta.groups.as_ref().unwrap().name.clone();
        name.update(cx, |input, cx| input.set_text("Night shift", cx));
    })
    .unwrap();
    click(&mut vcx, "manage-groups-create");
    assert!(!is_open(&vcx).unwrap());
    let name = win.read_with(&vcx, |ws, cx| {
        assert!(ws.group_chats.create.as_ref().unwrap().is_selected("ada"));
        ws.group_chats.name_input.read(cx).text().to_owned()
    });
    assert_eq!(name.unwrap(), "Night shift");
}
