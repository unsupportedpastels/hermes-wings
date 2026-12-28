//! Companion menu-stay regression tests (other menus, archived/off-page views, reorder & focus).

use gpui::{BorrowAppContext, Focusable, Modifiers, TestAppContext, point, px};
use serde_json::json;
use wings_protocol::api::Event;
use wings_shell::model::ShellAction;
use wings_sidebar::group_chat_section::GroupChatRow;
use wings_sidebar::model::{ContextSubmenu, SidebarAction};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::scale::design;

use crate::globals::ProtocolClientGlobal;
use crate::workspace::ConnectionMode;

use super::LiveRig;

#[gpui::test]
fn agent_menu_survives_offpage_active_session_and_archived_view(cx: &mut TestAppContext) {
    let profiles = [("default", "Hermes"), ("research", "Research")];
    let mut rig = LiveRig::open(cx, &profiles, "sess-older-999");
    let mut failures: Vec<String> = Vec::new();

    rig.right_click_selector("portal-agent-chat-default");
    rig.notify_event("sess-older-999", "message.delta", json!({ "text": "hi" }));
    rig.redraw();
    let open = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.sidebar.gateway_menu.is_some()
        })
        .unwrap();
    if !open {
        failures.push("closed on streaming delta when active session is off-page".into());
    }

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.workspace.sidebar.filter.show_archived = true;
            ws.handle_sidebar_action(
                SidebarAction::OpenAgentMenu("default".into(), point(px(100.0), px(120.0))),
                w,
                cx,
            );
            ws.project_client_now(cx);
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    let open_arch = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.sidebar.gateway_menu.is_some()
        })
        .unwrap();
    if !open_arch {
        failures.push("closed on projection when show_archived=true".into());
    }

    // Also test archived-view metadata rebuild directly and unrelated remove_local_session.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.workspace.sidebar.filter.show_archived = true;
            ws.handle_sidebar_action(
                SidebarAction::OpenAgentMenu("default".into(), point(px(100.0), px(120.0))),
                w,
                cx,
            );
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                crate::live_project_rows::sidebar_filter::sync_sidebar_metadata(
                    &g.0,
                    &ws.live,
                    &mut ws.workspace,
                );
            });
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.sidebar.gateway_menu.is_some()
        })
        .unwrap()
    {
        failures.push("closed in sidebar_filter::sync_sidebar_metadata archived rebuild".into());
    }

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.workspace.sidebar.filter.show_archived = false;
            ws.handle_sidebar_action(
                SidebarAction::OpenAgentMenu("default".into(), point(px(100.0), px(120.0))),
                w,
                cx,
            );
            ws.apply_live_session_delete("default", "sess-2", cx);
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.sidebar.gateway_menu.is_some()
        })
        .unwrap()
    {
        failures.push("closed on remove_local_session for unrelated session".into());
    }

    // Minute rollover (`now_epoch_s.div_euclid(60)`) must keep the agent menu open.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            let (live, workspace, shell) = (&mut ws.live, &mut ws.workspace, &mut ws.shell);
            let client = &cx.global::<ProtocolClientGlobal>().0;
            crate::live_project::project_client_at(client, live, workspace, shell, 1_797_552_059);
            let before = live.project_cache.stats.sidebar_misses;
            crate::live_project::project_client_at(client, live, workspace, shell, 1_797_552_060);
            assert!(
                live.project_cache.stats.sidebar_misses > before,
                "minute rollover must rebuild sidebar"
            );
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.sidebar.gateway_menu.is_some()
        })
        .unwrap()
    {
        failures.push("closed on UTC minute rollover projection".into());
    }

    rig.shutdown();
    assert!(
        failures.is_empty(),
        "offpage/archived failures:\n{}",
        failures.join("\n")
    );
}

#[gpui::test]
fn every_other_menu_survives_live_sidebar_rebuild(cx: &mut TestAppContext) {
    let profiles = [("default", "Hermes"), ("research", "Research")];
    let mut rig = LiveRig::open(cx, &profiles, "sess-1");
    let mut failures: Vec<String> = Vec::new();
    let at = point(px(120.0), px(200.0));

    for (round, sub_kind) in [
        (1u64, ContextSubmenu::MoveToProject),
        (2, ContextSubmenu::Appearance),
    ] {
        rig.win
            .update(&mut rig.vcx, |ws, w, cx| {
                ws.handle_sidebar_action(
                    SidebarAction::OpenContextMenu {
                        session_id: "sess-1".into(),
                        pinned: false,
                        anchor: at,
                    },
                    w,
                    cx,
                );
                ws.workspace.sidebar.active_submenu = Some(sub_kind);
                cx.notify();
            })
            .unwrap();
        rig.redraw();
        rig.emit_busy_wave(&profiles, "sess-1", round);
        let (ctx, sub) = rig
            .win
            .read_with(&rig.vcx, |ws, _| {
                (
                    ws.workspace.sidebar.context_menu.is_some(),
                    ws.workspace.sidebar.active_submenu,
                )
            })
            .unwrap();
        if !ctx || sub != Some(sub_kind) {
            failures.push(format!("chat row menu+{sub_kind:?}: ctx={ctx} sub={sub:?}"));
        }
    }

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::OpenProjectMenu("proj-1".into()), w, cx);
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    rig.emit_busy_wave(&profiles, "sess-1", 3);
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.sidebar.project_menu.is_some()
        })
        .unwrap()
    {
        failures.push("project menu closed on rebuild".into());
    }

    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.apply(SidebarAction::OpenGatewayMenu {
                connection_id: None,
                anchor: at,
            });
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    rig.emit_busy_wave(&profiles, "sess-1", 4);
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace
                .sidebar
                .gateway_menu
                .as_ref()
                .is_some_and(|m| format!("{m:?}").contains("agent_key: None"))
        })
        .unwrap()
    {
        failures.push("machine menu closed on rebuild".into());
    }

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::ToggleFilterMenu, w, cx);
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    rig.emit_busy_wave(&profiles, "sess-1", 5);
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| ws.workspace.sidebar.filter.menu_open)
        .unwrap()
    {
        failures.push("filter menu closed on rebuild".into());
    }

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::DismissContextMenu, w, cx);
            ws.workspace.sidebar.close_filter_menu();
            ws.group_chats.sidebar.bot_mode_loaded = true;
            ws.group_chats.sidebar.rooms = vec![GroupChatRow {
                room_id: "room-1".into(),
                key: "local::room-1".into(),
                name: "Ops".into(),
                member_count: 2,
                relative_time: "now".into(),
                updated_at_bits: 0,
                live_state: Default::default(),
                is_canonical: true,
            }];
            ws.group_chats.sidebar.menu_room_id = Some("room-1".into());
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    rig.emit_busy_wave(&profiles, "sess-1", 6);
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.group_chats.sidebar.menu_room_id.as_deref() == Some("room-1")
        })
        .unwrap()
    {
        failures.push("group chat menu closed on rebuild".into());
    }

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.group_chats.sidebar.dismiss_menu();
            ws.shell.show_tab_bar = true;
            if let Some(id) = ws.shell.tabs.first().map(|t| t.id.clone()) {
                ws.handle_shell_action(ShellAction::OpenTabMenu(id, Some((100.0, 40.0))), w, cx);
            }
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    rig.emit_busy_wave(&profiles, "sess-1", 7);
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| ws.shell.tab_context_menu.is_some())
        .unwrap()
    {
        failures.push("tab context menu closed on rebuild".into());
    }

    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.tab_context_menu = None;
            ws.shell.tab_menu_open = true;
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    rig.emit_busy_wave(&profiles, "sess-1", 8);
    if !rig
        .win
        .read_with(&rig.vcx, |ws, _| ws.shell.tab_menu_open)
        .unwrap()
    {
        failures.push("tab overflow menu closed on rebuild".into());
    }

    // Message context menu (transcript selection context menu)
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.tab_menu_open = false;
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: "m-msg-menu".into(),
                role: MessageRole::Assistant,
                content: "Selectable message".into(),
                ..Default::default()
            });
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    let msg_pos = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, t, _)| t.contains("Selectable message"))
                .map(|(_, _, b)| point(b.origin.x + px(4.0), b.origin.y + b.size.height * 0.5))
        })
        .unwrap();
    if let Some(p) = msg_pos {
        rig.right_click_at(p);
        let before = rig
            .win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace.transcript.selection.has_context_menu()
            })
            .unwrap();
        assert!(before, "message context menu must open on right-click");
        rig.emit_busy_wave(&profiles, "sess-1", 9);
        let after = rig
            .win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace.transcript.selection.has_context_menu()
            })
            .unwrap();
        if !after {
            failures.push("message context menu closed on rebuild".into());
        }
    } else {
        failures.push("message context menu target block not found".into());
    }

    rig.shutdown();
    assert!(
        failures.is_empty(),
        "other menu failures:\n{}",
        failures.join("\n")
    );
}

#[gpui::test]
fn agent_menu_dismiss_removal_reorder_and_composer_focus(cx: &mut TestAppContext) {
    let profiles = [("default", "Hermes"), ("research", "Research")];
    let mut rig = LiveRig::open(cx, &profiles, "sess-1");

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_text("keep my draft", cx));
            ws.workspace.composer.text = "keep my draft".into();
            ws.focus_composer(w, cx);
            cx.notify();
        })
        .unwrap();
    rig.redraw();
    assert!(
        rig.win
            .update(&mut rig.vcx, |ws, w, cx| ws
                .composer_input
                .focus_handle(cx)
                .is_focused(w))
            .unwrap()
    );

    rig.right_click_selector("portal-agent-chat-default");
    assert!(rig.vcx.debug_bounds("sidebar-agent-menu").is_some());
    rig.vcx.simulate_keystrokes("escape");
    rig.vcx.run_until_parked();
    rig.redraw();
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .gateway_menu
                .is_none())
            .unwrap()
    );
    let (draft, focused) = rig
        .win
        .update(&mut rig.vcx, |ws, w, cx| {
            (
                ws.composer_input.read(cx).text().to_owned(),
                ws.composer_input.focus_handle(cx).is_focused(w),
            )
        })
        .unwrap();
    assert_eq!(draft, "keep my draft");
    assert!(focused, "Escape should return focus to composer");

    rig.right_click_selector("portal-agent-chat-default");
    let mb = rig
        .vcx
        .debug_bounds("sidebar-agent-menu")
        .expect("agent menu bounds");
    rig.vcx.simulate_click(
        // Click well below the tab-bar drag region so macOS `drag_region()` does not call
        // `TestWindow::start_window_move()` (`unimplemented!()` in gpui 0.3.0).
        point(px(design(mb.right()) + 200.0), px(200.0)),
        Modifiers::none(),
    );
    rig.vcx.run_until_parked();
    rig.redraw();
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .gateway_menu
                .is_none())
            .unwrap()
    );
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, cx| ws
                .composer_input
                .read(cx)
                .text()
                .to_owned())
            .unwrap(),
        "keep my draft"
    );

    // Reorder agents under open menu; choosing Hide acts on "research".
    rig.right_click_selector("portal-agent-chat-research");
    assert!(rig.vcx.debug_bounds("sidebar-agent-menu").is_some());
    let reordered = [("research", "Research"), ("default", "Hermes")];
    rig.win
        .update(&mut rig.vcx, |_, _, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.refresh_agents())
        })
        .unwrap();
    rig.answer_rpcs(
        &reordered,
        &LiveRig::default_sessions(),
        "sess-1",
        "cursor-2",
    );
    rig.vcx.run_until_parked();
    rig.redraw();
    assert!(
        rig.vcx.debug_bounds("sidebar-agent-menu").is_some(),
        "menu must stay open on reorder"
    );
    let hide = rig
        .vcx
        .debug_bounds("sidebar-agent-ctx-toggle-hidden")
        .expect("hide entry")
        .center();
    rig.vcx.simulate_click(hide, Modifiers::none());
    rig.vcx.run_until_parked();
    rig.redraw();
    let (closed, hidden) = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            (
                ws.workspace.sidebar.gateway_menu.is_none(),
                ws.workspace.sidebar.hidden_agents.clone(),
            )
        })
        .unwrap();
    assert!(closed, "choosing an entry closes menu");
    assert!(
        hidden.iter().any(|k| k == "research") && !hidden.iter().any(|k| k == "default"),
        "got {hidden:?}"
    );

    // Unhide research, open menu, remove from roster -> closes.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::SetAgentHidden("research".into(), false),
                w,
                cx,
            )
        })
        .unwrap();
    rig.redraw();
    rig.right_click_selector("portal-agent-chat-research");
    assert!(rig.vcx.debug_bounds("sidebar-agent-menu").is_some());
    let only_default = [("default", "Hermes")];
    rig.win
        .update(&mut rig.vcx, |_, _, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.refresh_agents())
        })
        .unwrap();
    rig.answer_rpcs(
        &only_default,
        &LiveRig::default_sessions(),
        "sess-1",
        "cursor-2",
    );
    rig.vcx.run_until_parked();
    rig.redraw();
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .gateway_menu
                .is_none())
            .unwrap(),
        "menu must close when agent disappears"
    );

    // Reconnect while open must not steal focus back to composer.
    rig.right_click_selector("portal-agent-chat-default");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.connection_mode)
            .unwrap(),
        ConnectionMode::Connected
    );
    rig.send(Event::Disconnected("drop".into()));
    rig.vcx.run_until_parked();
    rig.connect(&only_default, "sess-1", true);
    rig.answer_rpcs(
        &only_default,
        &LiveRig::default_sessions(),
        "sess-1",
        "cursor-2",
    );
    rig.vcx.run_until_parked();
    rig.redraw();
    assert!(rig.vcx.debug_bounds("sidebar-agent-menu").is_some());
    assert!(
        !rig.win
            .update(&mut rig.vcx, |ws, w, cx| ws
                .composer_input
                .focus_handle(cx)
                .is_focused(w))
            .unwrap()
    );

    // Negative controls: explicit user SelectSession still dismisses open menus, and deleting the
    // exact session whose chat-row context menu is open still closes it.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.filter.menu_open = true;
            ws.workspace
                .sidebar
                .apply(SidebarAction::SelectSession("sess-2".into()));
            assert!(ws.workspace.sidebar.gateway_menu.is_none());
            assert!(!ws.workspace.sidebar.filter.menu_open);
            ws.workspace.sidebar.apply(SidebarAction::OpenContextMenu {
                session_id: "sess-1".into(),
                pinned: false,
                anchor: point(px(120.0), px(200.0)),
            });
            assert!(ws.workspace.sidebar.context_menu.is_some());
            ws.apply_live_session_delete("default", "sess-1", cx);
            assert!(ws.workspace.sidebar.context_menu.is_none());
            // Fleet agent pruning respects deferred machines and `prune_fleet`.
            let fleet_key = wings_sidebar::model::encode_fleet_agent_target("lab", "ops");
            wings_sidebar::agents::agents_extra::open_agent_menu(
                &mut ws.workspace.sidebar,
                &fleet_key,
                point(px(100.0), px(100.0)),
            );
            assert!(!ws.workspace.sidebar.prune_missing_agent_menu(false));
            ws.workspace.sidebar.fleet_groups = vec![wings_sidebar::model::FleetMachineGroup {
                connection_id: "lab".into(),
                deferred: true,
                ..Default::default()
            }];
            assert!(!ws.workspace.sidebar.prune_missing_agent_menu(true));
            ws.workspace.sidebar.fleet_groups[0].deferred = false;
            assert!(ws.workspace.sidebar.prune_missing_agent_menu(true));
            assert!(ws.workspace.sidebar.gateway_menu.is_none());
        })
        .unwrap();

    rig.shutdown();
}

#[gpui::test]
fn sixty_second_and_one_second_cadence_paths_keep_menu_open(cx: &mut TestAppContext) {
    let profiles = [("default", "Hermes"), ("research", "Research")];
    let mut rig = LiveRig::open(cx, &profiles, "sess-1");
    rig.right_click_selector("portal-agent-chat-default");

    let run_at = |rig: &mut LiveRig, epoch_s: i64| -> usize {
        rig.win
            .update(&mut rig.vcx, |ws, _, cx| {
                let (live, workspace, shell) = (&mut ws.live, &mut ws.workspace, &mut ws.shell);
                let client = &cx.global::<ProtocolClientGlobal>().0;
                let before = live.project_cache.stats.sidebar_misses;
                crate::live_project::project_client_at(client, live, workspace, shell, epoch_s);
                live.project_cache.stats.sidebar_misses - before
            })
            .unwrap()
    };
    let still_open = |rig: &mut LiveRig| {
        rig.win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace.sidebar.gateway_menu.is_some()
            })
            .unwrap()
    };

    // Baseline within the same minute: prime cache at :58, then :59 must be a cache hit.
    let _ = run_at(&mut rig, 1_797_552_058);
    assert_eq!(
        run_at(&mut rig, 1_797_552_059),
        0,
        "same minute must hit cache"
    );
    assert!(still_open(&mut rig));

    // 60-second clock path (`now_epoch_s.div_euclid(60)` at `live_project_cache.rs:371`):
    // crosses :59 -> :00, rebuilding sidebar without dismissing the menu.
    assert_eq!(
        run_at(&mut rig, 1_797_552_060),
        1,
        "minute rollover must rebuild"
    );
    assert!(
        still_open(&mut rig),
        "60s minute rollover must keep menu open"
    );

    // Frequent (~1s / per-event) paths within the exact same minute (:01..:04):
    // 1. Session active_at / title change (`hash_session`).
    rig.win
        .update(&mut rig.vcx, |_, _, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                if let Some(s) = g.0.sessions.iter_mut().find(|s| s.id == "sess-2") {
                    s.active_at += 1.0;
                }
            });
        })
        .unwrap();
    assert_eq!(
        run_at(&mut rig, 1_797_552_061),
        1,
        "session active_at must rebuild"
    );
    assert!(still_open(&mut rig));

    // 2. Session extras token usage / subagent metadata change (`hash_session_extras`).
    rig.win
        .update(&mut rig.vcx, |_, _, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.session_extras
                    .entry("sess-1".into())
                    .or_default()
                    .tokens += 42;
            });
        })
        .unwrap();
    assert_eq!(
        run_at(&mut rig, 1_797_552_062),
        1,
        "session_extras tokens must rebuild"
    );
    assert!(still_open(&mut rig));

    // 3. Live work roster subagent count change (`hash_live_work`).
    rig.win
        .update(&mut rig.vcx, |_, _, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.live_work_roster
                    .entry("sess-1".into())
                    .or_default()
                    .subagents = 3;
            });
        })
        .unwrap();
    assert_eq!(
        run_at(&mut rig, 1_797_552_063),
        1,
        "live_work_roster must rebuild"
    );
    assert!(still_open(&mut rig));

    // 4. Active tab busy transition (`hash_tab`, e.g. finished turn).
    rig.win
        .update(&mut rig.vcx, |_, _, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                let idx = g.0.selected;
                g.0.tabs[idx].chat.busy = true;
            });
        })
        .unwrap();
    assert_eq!(
        run_at(&mut rig, 1_797_552_064),
        1,
        "tab busy toggle must rebuild"
    );
    assert!(still_open(&mut rig));

    // 5. Same 60s rollover keeps the three-dot menu open too.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::OpenAgentActions("default".into(), point(px(200.0), px(120.0))),
                w,
                cx,
            );
        })
        .unwrap();
    assert_eq!(
        run_at(&mut rig, 1_797_552_120),
        1,
        "second minute rollover must rebuild"
    );
    assert!(still_open(&mut rig), "3-dot menu must survive 60s rollover");

    rig.shutdown();
}
