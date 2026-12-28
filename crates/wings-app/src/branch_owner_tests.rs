//! Branch must keep the clicked agent from the menu to the child resume.
use super::*;
use crate::tab_menu_glue::owner_collisions::PinWriteHookGuard;
use crate::workspace::workspace_panes::on_composer_changed;
use crate::workspace_actions::session_actions::project_crud::sidebar_projects::tests::{
    Rx, click, sent, window,
};
use gpui::{
    Modifiers, MouseButton, MouseUpEvent, PlatformInput, TestAppContext, VisualTestContext,
    WindowHandle,
};
use std::sync::{Arc, Mutex};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Chat;
use wings_shell::model::ShellAction as Shell;
use wings_sidebar::model::{ChatRowModel, SessionMenuOwner, SidebarAction};

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    cx: VisualTestContext,
    home: Rx,
    ops: Rx,
}

fn row(id: &str, owner: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        profile: Some(owner.into()),
        pinned: true,
        ..Default::default()
    }
}

impl Rig {
    fn new(cx: &mut TestAppContext, other: &str) -> Self {
        crate::install_test_guards();
        let (win, mut cx, mut home) = window(cx);
        let mut ops = win
            .update(&mut cx, |ws, w, cx| {
                let ops = cx.update_global::<Pcg, _>(|g, _| {
                    let c = &mut g.0;
                    assert!(c.new_agent_tab("ops"));
                    let Command::Fork { slot, commands } = home.try_recv().unwrap() else {
                        panic!("expected second agent");
                    };
                    for e in [Event::Connecting(String::new()), Event::Connected] {
                        c.event(Event::Agent {
                            slot,
                            event: Box::new(e),
                        });
                    }
                    c.tabs[0].chat = snapshot("shared", 11);
                    c.tabs[1].chat = snapshot(other, 22);
                    c.select(0);
                    commands
                });
                ws.sync_live_after(w, cx);
                ops
            })
            .unwrap();
        cx.run_until_parked();
        sent(&mut home);
        sent(&mut ops);
        Self { win, cx, home, ops }
    }

    fn menu(&mut self, id: &str, listed: &[&str], owner: SessionMenuOwner) {
        self.win
            .update(&mut self.cx, |ws, w, cx| {
                ws.workspace.sidebar.pinned = listed.iter().map(|p| row(id, p)).collect();
                let open = owner.open_menu(id, true, gpui::Point::default());
                ws.handle_sidebar_action(open, w, cx);
                assert!(ws.workspace.sidebar.context_menu.is_some());
            })
            .unwrap();
        self.cx.run_until_parked();
        click(&mut self.cx, "sidebar-ctx-branch");
    }

    fn refused_menu(&mut self, id: &str, listed: &[&str], owner: SessionMenuOwner) {
        let writes: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&writes);
        let _hook = PinWriteHookGuard::install(Arc::new(move |_, prof, sid, pinned| {
            seen.lock().unwrap().push(format!("{prof}:{sid}:{pinned}"));
            Ok(pinned)
        }));
        let anchor = gpui::Point::default();
        self.win
            .update(&mut self.cx, |ws, w, cx| {
                ws.workspace.sidebar.pinned = listed.iter().map(|p| row(id, p)).collect();
                ws.workspace.sidebar.row_actions.generation = ws.live.connection_generation;
                ws.handle_sidebar_action(owner.open_menu(id, true, anchor), w, cx);
                assert!(ws.workspace.sidebar.context_menu.is_none());
                assert!(crate::export_unopened_glue::take_branch(ws, id, cx).is_none());
            })
            .unwrap();
        self.cx.run_until_parked();
        assert!(self.cx.debug_bounds("sidebar-ctx-branch").is_none());
        // Bypassed BranchSession after refused capture must still emit nothing.
        self.win
            .update(&mut self.cx, |ws, w, cx| {
                ws.handle_sidebar_action(SidebarAction::BranchSession(id.into()), w, cx);
            })
            .unwrap();
        self.cx.run_until_parked();
        assert!(self.calls().is_empty());
        // If this is a pinned home twin, Unpin-only menu exposes Unpin without Branch.
        assert!(listed.len() >= 2);
        let prof = owner.profile.clone().unwrap_or_else(|| listed[0].into());
        {
            self.win
                .update(&mut self.cx, |ws, w, cx| {
                    let conn = wings_protocol::sidebar_model::normalize_pin_connection_id(
                        ws.workspace.sidebar.connection_id.as_deref(),
                    )
                    .to_owned();
                    let target = SessionMenuOwner {
                        profile: Some(prof),
                        connection_id: Some(conn),
                    };
                    let generation = ws.live.connection_generation;
                    ws.handle_sidebar_action(
                        SidebarAction::OpenUnpinContextMenu {
                            session_id: id.into(),
                            owner: target,
                            generation,
                            anchor,
                        },
                        w,
                        cx,
                    );
                    assert!(ws.workspace.sidebar.context_menu.is_some());
                })
                .unwrap();
            self.cx.run_until_parked();
            assert!(self.cx.debug_bounds("sidebar-ctx-pin").is_some());
            assert!(self.cx.debug_bounds("sidebar-ctx-branch").is_none());
            self.win
                .update(&mut self.cx, |ws, w, cx| {
                    ws.handle_sidebar_action(SidebarAction::BranchSession(id.into()), w, cx);
                    ws.dismiss_sidebar_menus();
                })
                .unwrap();
            self.cx.run_until_parked();
            assert!(self.calls().is_empty());
        }
        assert!(writes.lock().unwrap().is_empty(), "{writes:?}");
    }

    fn ops_reply(&mut self, id: u64, value: Value) {
        self.win
            .update(&mut self.cx, |_, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    let slot = g.0.workspace_slot("ops").unwrap();
                    g.0.event(Event::Agent {
                        slot,
                        event: Box::new(Event::Result {
                            id,
                            result: Ok(value),
                        }),
                    });
                });
            })
            .unwrap();
        self.cx.run_until_parked();
    }

    fn ops_branch_and_send(&mut self, child: &str, text: &str) {
        let (mutate_id, params) = self.only("mutate", "ops", "runtime-22");
        assert_eq!(params["operation"], "branch");
        assert_eq!(params["payload"]["through_message_id"], 22);
        self.ops_reply(
            mutate_id,
            json!({
                "operation": "branch",
                "session_id": "runtime-22",
                "revision": 3,
                "execution_generation": 2,
                "branched_session_id": child,
                "copied_messages": 1
            }),
        );
        self.win
            .update(&mut self.cx, |ws, w, cx| ws.sync_live_after(w, cx))
            .unwrap();
        self.cx.run_until_parked();
        let (resume_id, _) = self.only("resume", "ops", child);
        let runtime_child = format!("runtime-{child}");
        self.ops_reply(
            resume_id,
            json!({
                "session_id": runtime_child,
                "stored_session_id": child,
                "messages": [{"role": "assistant", "content": "answer", "row_id": 22}]
            }),
        );
        self.win
            .update(&mut self.cx, |ws, w, cx| ws.sync_live_after(w, cx))
            .unwrap();
        self.cx.run_until_parked();
        let _ = sent(&mut self.home);
        let _ = sent(&mut self.ops);
        self.win
            .update(&mut self.cx, |ws, _, cx| {
                on_composer_changed(ws, text, cx);
                ws.sync_composer_input(cx);
                cx.notify();
            })
            .unwrap();
        self.cx.run_until_parked();
        click(&mut self.cx, "composer-send");
        assert!(
            sent(&mut self.home).is_empty(),
            "default socket must stay idle"
        );
        let submits: Vec<_> = sent(&mut self.ops)
            .into_iter()
            .filter(|(_, m, _)| m == "prompt.submit")
            .collect();
        assert_eq!(submits.len(), 1, "{submits:?}");
        assert_eq!(submits[0].2["profile"], "ops");
        assert_eq!(submits[0].2["session_id"], format!("runtime-{child}"));
        assert_eq!(submits[0].2["text"], text);
    }

    fn shell(&mut self, action: Shell) {
        self.win
            .update(&mut self.cx, |ws, w, cx| {
                ws.handle_shell_action(action, w, cx)
            })
            .unwrap();
        self.cx.run_until_parked();
    }

    fn select(&mut self, index: usize) {
        self.shell(Shell::SelectTab(self.key(index)));
        // Finish the newly displayed chat's own status hydration before delivering a reply.
        self.win
            .update(&mut self.cx, |ws, w, cx| ws.sync_live_after(w, cx))
            .unwrap();
        let calls = self.calls();
        assert!(
            calls
                .iter()
                .all(|(_, m, _)| m.ends_with(".control.read") || m.ends_with(".context_breakdown")),
            "{calls:?}"
        );
    }

    fn key(&self, index: usize) -> String {
        self.win
            .read_with(&self.cx, |ws, _| ws.shell.tabs[index].id.clone())
            .unwrap()
    }

    // Drain both agent sockets; include all session reads as well as writes.
    fn calls(&mut self) -> Vec<(u64, String, Value)> {
        let mut out = Vec::new();
        for (socket, rx) in [("default", &mut self.home), ("ops", &mut self.ops)] {
            for (id, method, params) in sent(rx) {
                if method.starts_with("session.") {
                    out.push((id, format!("{socket}:{method}"), params));
                }
            }
        }
        out
    }

    fn only(&mut self, method: &str, profile: &str, session: &str) -> (u64, Value) {
        let calls = self.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let (id, actual, params) = calls.into_iter().next().unwrap();
        assert_eq!(actual, format!("{profile}:session.{method}"));
        assert_eq!(params["profile"], profile);
        assert_eq!(params["session_id"], session);
        (id, params)
    }

    fn ops_branch(&mut self) {
        let (_, params) = self.only("mutate", "ops", "runtime-22");
        assert_eq!(params["operation"], "branch");
        assert_eq!(params["payload"]["through_message_id"], 22);
    }

    fn reply(&mut self, id: u64, value: Value) {
        self.win
            .update(&mut self.cx, |_, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(Event::Result {
                        id,
                        result: Ok(value),
                    })
                });
            })
            .unwrap();
        self.cx.run_until_parked();
    }
}

fn snapshot(sid: &str, last: u64) -> Chat {
    Chat::snapshot(&json!({
        "session_id": format!("runtime-{last}"), "stored_session_id": sid,
        "messages": [{"role":"assistant", "content":"answer", "row_id":last}]
    }))
}

#[gpui::test]
fn sidebar_uses_clicked_owner_despite_other_open_tab(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "shared");
    let owner = SessionMenuOwner::from_row(&row("shared", "ops"));
    rig.menu("shared", &[], owner.clone());
    rig.ops_branch();
    rig.menu("shared", &["ops"], SessionMenuOwner::default());
    rig.ops_branch();
    rig.refused_menu("shared", &["default", "ops"], owner);
    assert_eq!(rig.calls(), vec![]);
    rig.menu("shared", &[], SessionMenuOwner::default());
    assert_eq!(rig.calls(), vec![]);
}

#[gpui::test]
fn sidebar_unique_id_and_ambiguous_listing(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "unique");
    rig.menu("unique", &["ops"], SessionMenuOwner::default());
    rig.ops_branch();
    rig.refused_menu("shared", &["default", "ops"], SessionMenuOwner::default());
    assert_eq!(rig.calls(), vec![]);
    // The ops parent isn't loaded. In particular, don't borrow the loaded default runtime.
    let owner = SessionMenuOwner::from_row(&row("shared", "ops"));
    rig.menu("shared", &["ops"], owner);
    assert_eq!(rig.calls(), vec![]);
}

#[gpui::test]
fn sidebar_does_not_route_a_foreign_connection_locally(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "shared");
    let mut owner = SessionMenuOwner::from_row(&row("shared", "ops"));
    owner.connection_id = Some("another-machine".into());
    rig.menu("shared", &[], owner);
    assert_eq!(rig.calls(), vec![]);
}

#[gpui::test]
fn tab_command_branches_the_clicked_view(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "shared");
    let key = rig.key(1);
    rig.shell(Shell::OpenTabMenu(key.clone(), None));
    rig.shell(Shell::RunCommand(format!("tab:branch:{key}")));
    rig.ops_branch();
}

#[gpui::test]
fn closed_tab_cannot_branch_the_view_that_inherits_its_key(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "shared");
    let key = rig.key(0);
    rig.shell(Shell::OpenTabMenu(key.clone(), None));
    rig.win
        .update(&mut rig.cx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.close(0));
            ws.sync_live_after(w, cx);
        })
        .unwrap();
    assert_eq!(rig.key(0), key);
    rig.calls();
    rig.shell(Shell::RunCommand(format!("tab:branch:{key}")));
    assert_eq!(rig.calls(), vec![]);
}

#[gpui::test]
fn delayed_child_keeps_parent_profile_after_tab_switch(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "elsewhere");
    for (before_resume, stale) in [(false, false), (true, false), (false, true)] {
        rig.select(0);
        rig.win
            .update(&mut rig.cx, |ws, w, cx| {
                for _ in 0..2 {
                    start_branch_unopened(ws, "default".into(), "parent".into(), w, cx);
                }
            })
            .unwrap();
        let (resume, params) = rig.only("resume", "default", "parent");
        assert_eq!(params["omit_messages"], true);
        if before_resume {
            rig.select(1);
        }
        rig.reply(
            resume,
            json!({"session_id":"runtime-parent","revision":2,"subscription_id":"sub"}),
        );
        let (mutation, _) = rig.only("mutate", "default", "runtime-parent");
        if !before_resume {
            rig.select(1);
        }
        rig.win
            .update(&mut rig.cx, |ws, _, _| {
                assert_eq!(ws.workspace.active_profile, "ops");
                if stale {
                    ws.live.connection_generation += 1;
                }
            })
            .unwrap();
        let child = if before_resume { "second" } else { "child" };
        rig.reply(mutation, json!({"branched_session_id":child}));
        let calls = rig.calls();
        if stale {
            assert_eq!(calls, vec![]);
            continue;
        }
        let routes: Vec<_> = calls
            .iter()
            .map(|(_, m, p)| {
                (
                    m.as_str(),
                    p["profile"].as_str().unwrap(),
                    p["session_id"].as_str().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            routes,
            [
                ("default:session.detach", "default", "runtime-parent"),
                ("default:session.resume", "default", child)
            ],
            "{calls:?}"
        );
        assert_eq!(calls[0].2["subscription_id"], "sub");
        rig.win
            .read_with(&rig.cx, |ws, cx| {
                assert_eq!(ws.workspace.active_profile, "ops");
                let c = &cx.global::<Pcg>().0;
                assert_eq!(c.profile(), "ops");
                assert!(
                    c.tabs
                        .iter()
                        .any(|t| t.chat.stored == child && t.profile == "default")
                );
            })
            .unwrap();
    }
}

#[gpui::test]
fn search_twins_at_capture_cannot_become_actionable(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "shared");
    for owner in ["ops", "default"] {
        rig.search_menu_retired(owner, &["ops", "default"], &[owner], false);
        assert_eq!(rig.calls(), vec![]);
    }
}

#[gpui::test]
fn search_twin_arriving_under_an_open_menu_vetoes_branch(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "shared");
    rig.search_menu_retired("ops", &["ops"], &["default", "ops"], true);
    assert_eq!(rig.calls(), vec![]);
    // Even replacing the result outright must not retarget a pending action.
    rig.search_menu_retired("ops", &["ops"], &["default"], true);
    assert_eq!(rig.calls(), vec![]);
    // Keep the original cross-tab control: ops branches while default is selected.
    rig.search_menu("ops", &["ops"], &["ops"]);
    rig.ops_branch();
}

#[gpui::test]
fn a_fresh_branch_after_a_twin_routes_the_next_send_to_its_child(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, "shared");
    rig.search_menu_retired("ops", &["ops", "default"], &["ops"], false);
    rig.select(1);
    rig.search_menu("ops", &["ops"], &["ops"]);
    rig.ops_branch_and_send("child-after-twin", "follow-up on ops");
}

impl Rig {
    fn search_menu(&mut self, owner: &str, before: &[&str], after: &[&str]) {
        let hit = |profile| ChatRowModel {
            pinned: false,
            ..row("shared", profile)
        };
        self.win
            .update(&mut self.cx, |ws, w, cx| {
                let sb = &mut ws.workspace.sidebar;
                sb.search_query = "needle".into();
                sb.chat_list.search.rows = before.iter().map(|p| hit(p)).collect();
                let open = SessionMenuOwner::from_row(&hit(owner)).open_menu(
                    "shared",
                    false,
                    gpui::Point::default(),
                );
                ws.handle_sidebar_action(open, w, cx);
                ws.workspace.sidebar.chat_list.search.rows = after.iter().map(|p| hit(p)).collect();
            })
            .unwrap();
        self.cx.run_until_parked();
        click(&mut self.cx, "sidebar-ctx-branch");
    }

    fn search_menu_retired(
        &mut self,
        owner: &str,
        before: &[&str],
        after: &[&str],
        open_expected: bool,
    ) {
        let hit = |profile| ChatRowModel {
            pinned: false,
            ..row("shared", profile)
        };
        let writes: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&writes);
        let _hook = PinWriteHookGuard::install(Arc::new(move |_, prof, sid, pinned| {
            seen.lock().unwrap().push(format!("{prof}:{sid}:{pinned}"));
            Ok(pinned)
        }));
        let open_with = |ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>| {
            let sb = &mut ws.workspace.sidebar;
            sb.search_query = "needle".into();
            sb.chat_list.search.rows = before.iter().map(|p| hit(p)).collect();
            let open = SessionMenuOwner::from_row(&hit(owner)).open_menu(
                "shared",
                false,
                gpui::Point::default(),
            );
            ws.handle_sidebar_action(open, w, cx);
        };
        if open_expected {
            // Exercise a no-redraw retained-frame click on sidebar-ctx-branch after the swap.
            self.win
                .update(&mut self.cx, |ws, w, cx| {
                    open_with(ws, w, cx);
                    assert!(ws.workspace.sidebar.context_menu.is_some());
                })
                .unwrap();
            self.cx.run_until_parked();
            let pt = self
                .cx
                .debug_bounds("sidebar-ctx-branch")
                .expect("sidebar-ctx-branch visible while unique")
                .center();
            self.cx
                .simulate_mouse_down(pt, MouseButton::Left, Modifiers::none());
            self.cx.update(|w, cx| {
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .update(cx, |ws, _| {
                        ws.workspace.sidebar.chat_list.search.rows =
                            after.iter().map(|p| hit(p)).collect();
                    });
                w.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: pt,
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    }),
                    cx,
                );
            });
            self.cx.run_until_parked();
            assert!(self.calls().is_empty());
        }
        // Now verify capture refusal / repaint retirement plus bypassed BranchSession.
        self.win
            .update(&mut self.cx, |ws, w, cx| {
                open_with(ws, w, cx);
                assert_eq!(ws.workspace.sidebar.context_menu.is_some(), open_expected);
                ws.workspace.sidebar.chat_list.search.rows = after.iter().map(|p| hit(p)).collect();
            })
            .unwrap();
        self.cx.run_until_parked();
        assert!(self.cx.debug_bounds("sidebar-ctx-branch").is_none());
        self.win
            .update(&mut self.cx, |ws, w, cx| {
                assert!(ws.workspace.sidebar.context_menu.is_none());
                assert!(crate::export_unopened_glue::take_branch(ws, "shared", cx).is_none());
                ws.handle_sidebar_action(SidebarAction::BranchSession("shared".into()), w, cx);
                ws.dismiss_sidebar_menus();
            })
            .unwrap();
        self.cx.run_until_parked();
        assert!(self.calls().is_empty());
        assert!(writes.lock().unwrap().is_empty(), "{writes:?}");
    }
}

#[gpui::test]
fn only_eligible_search_owners_can_veto_a_listed_chat(cx: &mut TestAppContext) {
    use crate::export_unopened_glue::{resolve_session_owner, session_title_for_owner};
    use wings_sidebar::filter::SidebarStatusBucket;
    let mut rig = Rig::new(cx, "ops-chat");
    rig.win
        .update(&mut rig.cx, |ws, w, cx| {
            let pin = row("stored", "ops");
            let mut hit = row("stored", "default");
            hit.title = "Search title".into();
            hit.pinned = false;
            ws.workspace.sidebar.pinned = vec![pin.clone()];
            ws.workspace.sidebar.chat_list.search.rows = vec![hit];
            let menu =
                SessionMenuOwner::from_row(&pin).open_menu("stored", true, gpui::Point::default());
            let allowed = |ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>| {
                ws.handle_sidebar_action(menu.clone(), w, cx);
                let target = crate::export_unopened_glue::take_branch(ws, "stored", cx);
                ws.dismiss_sidebar_menus();
                target.map(|t| t.profile)
            };
            let ops = Some("ops".to_owned());
            assert_eq!(allowed(ws, w, cx), ops); // no active query
            ws.workspace.sidebar.search_query = "needle".into();
            assert_eq!(allowed(ws, w, cx), None);
            // Export/Reload still consider only loaded listings, not search hits.
            let owner = resolve_session_owner(ws, "stored", None, cx).unwrap();
            assert_eq!(owner.profile, "ops");
            let other = crate::export_unopened_glue::ResolvedSessionOwner {
                profile: "default".into(),
                connection_id: None,
            };
            assert!(session_title_for_owner(ws, "stored", &other).is_empty());
            ws.workspace.sidebar.filter.status_filter = vec![SidebarStatusBucket::Working];
            assert_eq!(allowed(ws, w, cx), ops);
            ws.workspace.sidebar.filter.status_filter.clear();
            ws.workspace.sidebar.filter.show_archived = true;
            assert_eq!(allowed(ws, w, cx), ops);
            ws.workspace.sidebar.chat_list.search.rows[0].archived = true;
            assert_eq!(allowed(ws, w, cx), None);
        })
        .unwrap();
    assert!(rig.calls().is_empty());
}

#[path = "held_owner_tests.rs"]
mod held_owner_tests;

#[path = "branch_route_tests.rs"]
mod branch_route_tests;
