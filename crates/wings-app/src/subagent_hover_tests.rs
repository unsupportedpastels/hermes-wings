//! Regression tests proving sidebar subagent and transcript hover cards never stick.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{Modifiers, MouseExitEvent, VisualTestContext, point, px};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::subagents::{LiveWorkEntry, RosterTask, SubagentStatus};
use wings_protocol::core::{Client, Phase};
use wings_protocol::sidebar_model::SessionDotState as Dot;
use wings_sidebar::model::{ChatRowModel, SidebarAction, SidebarSection};
use wings_sidebar::subagent_popover::{SubagentHoverEvent, SubagentHoverSource};
use wings_transcript::model::{LinkHoverState, TranscriptAction};

use super::{
    dismiss_all_hovers, hover_hide_grace, hover_open_delay, mouse_exit_guard, sync_hover_for_render,
};
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};

pub(super) fn enter(sid: &str, source: SubagentHoverSource) -> SidebarAction {
    SidebarAction::HoverSubagentRow(SubagentHoverEvent::Enter {
        session_id: sid.into(),
        anchor_y: px(120.0),
        source,
    })
}

pub(super) fn leave(sid: &str, source: SubagentHoverSource) -> SidebarAction {
    SidebarAction::HoverSubagentRow(SubagentHoverEvent::Leave {
        session_id: sid.into(),
        source,
    })
}

fn drift(sid: &str) -> SidebarAction {
    SidebarAction::HoverSubagentRow(SubagentHoverEvent::Drift {
        session_id: sid.into(),
    })
}

pub(super) fn make_row(id: &str, dot: Dot) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: format!("Chat {id}"),
        dot_state: dot,
        pinned: true,
        ..Default::default()
    }
}

pub(super) fn roster_entry(n: usize, tick: usize) -> LiveWorkEntry {
    let tasks = (0..n)
        .map(|i| RosterTask {
            id: format!("t-{i}"),
            goal: format!("task {i} step {tick}"),
            status: SubagentStatus::Running,
            started_at_ms: 1_000 + tick as i64,
        })
        .collect();
    LiveWorkEntry {
        subagents: n,
        background: 0,
        tasks,
    }
}

#[test]
fn work_that_waits_is_told_apart_from_work_that_runs() {
    let mut entry = roster_entry(3, 0);
    entry.tasks[1].status = SubagentStatus::Queued;
    entry.tasks[2].status = SubagentStatus::Completed;
    let (active, tasks) = super::tasks_from_roster(&entry).expect("tasks");
    let seen: Vec<_> = tasks
        .iter()
        .map(|t| (t.id.as_str(), t.running, t.queued, t.done))
        .collect();
    assert_eq!(active, 3);
    // Work that has started comes before work that waits (`session-subagent-summary.ts`).
    let want = [
        ("t-0", true, false, false),
        ("t-2", false, false, true),
        ("t-1", true, true, false),
    ];
    assert_eq!(seen, want);
}

#[gpui::test]
fn subagent_popover_dismisses_on_rebuild_drift_list_change_escape_scroll_blur_and_exit(
    cx: &mut gpui::TestAppContext,
) {
    crate::install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client
        .live_work_roster
        .insert("s-1".into(), roster_entry(2, 0));
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.is_online = true;
        loaded.sidebar.pinned.push(make_row("s-1", Dot::Delegating));
        loaded.session_dots = HashMap::from([("s-1".into(), Dot::Delegating)]);
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts.clone(), cx)
    });

    // 1. Leaving before the 280 ms open delay never flashes the popover open.
    win.update(cx, |ws, w, cx| {
        ws.handle_sidebar_or_hover(enter("s-1", SubagentHoverSource::Row), w, cx);
        assert!(!ws.subagent_hover.is_active());
    })
    .unwrap();
    cx.background_executor
        .advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    win.update(cx, |ws, w, cx| {
        ws.handle_sidebar_or_hover(leave("s-1", SubagentHoverSource::Row), w, cx);
    })
    .unwrap();
    cx.background_executor
        .advance_clock(hover_open_delay() + hover_hide_grace());
    cx.run_until_parked();
    win.update(cx, |ws, _, _| assert!(!ws.subagent_hover.is_active()))
        .unwrap();

    // Helper: hover and open after 280 ms delay.
    let open = |cx: &mut gpui::TestAppContext, sid: &str| {
        win.update(cx, |ws, w, cx| {
            ws.handle_sidebar_or_hover(enter(sid, SubagentHoverSource::Row), w, cx);
        })
        .unwrap();
        cx.background_executor
            .advance_clock(hover_open_delay() + Duration::from_millis(20));
        cx.run_until_parked();
        win.update(cx, |ws, _, _| {
            assert_eq!(
                ws.subagent_hover.active().map(|h| h.session_id.as_str()),
                Some(sid)
            );
        })
        .unwrap();
    };

    // 2. Pointer leaves while row is rebuilt without emitting Leave -> Drift closes after 160 ms,
    // and repeated Drift events (e.g. 20 subagents updating) do not reset the grace timer.
    open(cx, "s-1");
    for tick in 1..=20 {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.live_work_roster
                .insert("s-1".into(), roster_entry(20, tick));
        });
        win.update(cx, |ws, w, cx| {
            ws.handle_sidebar_or_hover(drift("s-1"), w, cx);
        })
        .unwrap();
        cx.background_executor
            .advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
    }
    win.update(cx, |ws, _, _| assert!(!ws.subagent_hover.is_active()))
        .unwrap();

    // 3. 20 subagents updating while pointer remains on row keeps the popover open.
    open(cx, "s-1");
    for tick in 1..=20 {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.live_work_roster
                .insert("s-1".into(), roster_entry(20, tick));
        });
        win.update(cx, |ws, w, cx| {
            ws.handle_sidebar_or_hover(enter("s-1", SubagentHoverSource::Row), w, cx);
            let client = cx.try_global::<Pcg>().map(|g| &g.0);
            sync_hover_for_render(ws, client);
        })
        .unwrap();
    }
    win.update(cx, |ws, _, _| assert!(ws.subagent_hover.is_active()))
        .unwrap();

    // 4. Escape dismisses the popover immediately.
    win.update(cx, |ws, _, cx| {
        assert!(ws.dismiss_transient_overlays(cx));
        assert!(!ws.subagent_hover.is_active());
    })
    .unwrap();

    // 5. Scroll / click-outside action (DismissSubagentHover) closes immediately.
    open(cx, "s-1");
    win.update(cx, |ws, w, cx| {
        ws.handle_sidebar_or_hover(SidebarAction::DismissSubagentHover, w, cx);
        assert!(!ws.subagent_hover.is_active());
    })
    .unwrap();

    // 6. One card at a time: PR hover closes subagent popover, and subagent open closes PR hover.
    open(cx, "s-1");
    win.update(cx, |ws, w, cx| {
        ws.handle_transcript_action_in(TranscriptAction::HoverPr("o/r#1".into()), w, cx);
        assert!(!ws.subagent_hover.is_active());
        assert!(matches!(
            ws.workspace.transcript.active_hover,
            LinkHoverState::GitHubPr(_, _)
        ));
    })
    .unwrap();
    open(cx, "s-1");
    win.update(cx, |ws, _, _| {
        assert_eq!(ws.workspace.transcript.active_hover, LinkHoverState::None);
    })
    .unwrap();

    // 7. Window deactivation (dismiss_all_hovers) clears both hover cards.
    win.update(cx, |ws, _, cx| {
        ws.workspace.transcript.active_hover = LinkHoverState::GitHubPr("o/r#2".into(), None);
        dismiss_all_hovers(ws, cx);
        assert!(!ws.subagent_hover.is_active());
        assert_eq!(ws.workspace.transcript.active_hover, LinkHoverState::None);
    })
    .unwrap();

    // 8. List changes under the pointer: row collapsed or removed or becomes idle clears immediately.
    open(cx, "s-1");
    win.update(cx, |ws, _, cx| {
        ws.workspace
            .sidebar
            .collapsed_sections
            .insert(SidebarSection::Pinned);
        let client = cx.try_global::<Pcg>().map(|g| &g.0);
        sync_hover_for_render(ws, client);
        assert!(!ws.subagent_hover.is_active());
        ws.workspace
            .sidebar
            .collapsed_sections
            .remove(&SidebarSection::Pinned);
    })
    .unwrap();

    open(cx, "s-1");
    win.update(cx, |ws, _, cx| {
        ws.workspace.sidebar.pinned[0].dot_state = Dot::Idle;
        ws.workspace.session_dots.insert("s-1".into(), Dot::Idle);
        let client = cx.try_global::<Pcg>().map(|g| &g.0);
        sync_hover_for_render(ws, client);
        assert!(!ws.subagent_hover.is_active());
        ws.workspace.sidebar.pinned[0].dot_state = Dot::Delegating;
        ws.workspace
            .session_dots
            .insert("s-1".into(), Dot::Delegating);
    })
    .unwrap();

    // 9. Pointer leaving the window clears both hover cards; guard is None while idle.
    win.update(cx, |ws, _, cx| {
        assert!(mouse_exit_guard(ws, cx).is_none());
    })
    .unwrap();
    open(cx, "s-1");
    win.update(cx, |ws, _, cx| {
        assert!(mouse_exit_guard(ws, cx).is_some());
    })
    .unwrap();
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.refresh().unwrap();
    vcx.simulate_event(MouseExitEvent {
        position: point(px(-10.0), px(-10.0)),
        pressed_button: None,
        modifiers: Modifiers::none(),
    });
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, _| {
        assert!(!ws.subagent_hover.is_active());
    })
    .unwrap();
}
