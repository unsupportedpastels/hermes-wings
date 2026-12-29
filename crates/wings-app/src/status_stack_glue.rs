//! Helpers and unit tests connecting [`wings_composer::model::ComposerState`]
//! status-stack drawer/section state to [`wings_protocol::core::status_stack::StatusStack`].

#[path = "background_process_sync.rs"]
pub(crate) mod bg_sync;

use std::time::Instant;

use gpui::{BorrowAppContext, Context};
use wings_composer::SubagentStackState;
use wings_composer::model::{ComposerAction, ComposerState, QueuedMessageItem};
use wings_i18n::generated::strings;
use wings_protocol::core::status_stack::{PendingBackground, StatusStack};
use wings_protocol::core::{Client, Phase, Tab};

use crate::globals::ProtocolClientGlobal;
use crate::subagent_glue::{SubagentPollState, current_epoch_ms, sync_tab_subagents};
use crate::workspace::WingsWorkspace;

/// Returns `true` when `branch` names a real git branch (excluding `None`, blank
/// strings, and the `"No branch"` placeholder).
pub(crate) fn has_active_branch(branch: Option<&str>) -> bool {
    branch.map(str::trim).is_some_and(|b| {
        !b.is_empty() && !b.eq_ignore_ascii_case(strings::STATUS_STACK_CODING_NO_BRANCH)
    })
}

/// Returns `true` when `stack`, `bg_count`, or `subagent_count` contains at least one visible section/row.
#[cfg(test)]
pub(crate) fn status_stack_has_items(
    stack: &StatusStack,
    bg_count: usize,
    subagent_count: usize,
    busy: bool,
) -> bool {
    bg_sync::status_stack_has_items_for_mode(stack, bg_count, subagent_count, busy, false)
}

/// Returns `true` when `composer` wraps its surface in a stacked dock column
/// (status stack, queued messages, grip, pending reply bar, or edit banner).
pub(crate) fn has_dock(composer: &ComposerState) -> bool {
    composer.show_status_grip
        || composer.pending_reply.is_some()
        || composer.editing_message.is_some()
        || composer.queue_ui.editing_id.is_some()
        || !composer.queued_messages.is_empty()
        || bg_sync::status_stack_has_items_for_mode(
            &composer.status_stack,
            if composer.status_ui.simple && composer.status_ui.background_placeholder {
                0
            } else {
                composer.background_task_count
            },
            composer.subagents.count(),
            composer.busy,
            composer.status_ui.simple,
        )
}

/// Projects `tab.queue.entries` into compact [`QueuedMessageItem`] snapshots.
pub(crate) fn project_queued_messages(tab: &Tab) -> Vec<QueuedMessageItem> {
    crate::queue_glue::project_queued_messages(tab)
}

/// Clears projected status-stack state on `composer` when no tab is active or offline,
/// preserving the seam grip only when `keep_branch_grip` is true and a branch is active.
fn clear_status_stack(composer: &mut ComposerState, keep_branch_grip: bool) {
    if composer.status_stack != StatusStack::default() {
        composer.status_stack = StatusStack::default();
    }
    if composer.subagents != SubagentStackState::default() {
        composer.subagents = SubagentStackState::default();
    }
    if !composer.queued_messages.is_empty() {
        composer.queued_messages.clear();
    }
    composer.queue_ui = Default::default();
    composer.background_task_count = 0;
    composer.status_ui.background_placeholder = false;
    composer.show_status_grip =
        keep_branch_grip && has_active_branch(composer.branch_label.as_deref());
}

/// Copies `tab.chat.status_stack` and `tab.queue.entries` into `composer` and updates
/// `background_task_count` and `show_status_grip` without cloning unchanged snapshots.
#[cfg(test)]
pub(crate) fn sync_status_stack(tab: &Tab, composer: &mut ComposerState) {
    sync_status_stack_with_pending(tab, PendingBackground::None, composer);
}

fn sync_status_stack_with_pending(
    tab: &Tab,
    pending: PendingBackground,
    composer: &mut ComposerState,
) {
    let (running, placeholder) =
        bg_sync::sync_composer_stack(&tab.chat.status_stack, pending, composer);
    let queued = project_queued_messages(tab);
    if composer.queued_messages != queued {
        composer.queued_messages = queued;
    }
    composer.background_task_count = running;
    composer.status_ui.background_placeholder = placeholder;
    let visible_bg = if placeholder && composer.status_ui.simple {
        0
    } else {
        running
    };
    composer.show_status_grip = has_active_branch(composer.branch_label.as_deref())
        || !composer.queued_messages.is_empty()
        || bg_sync::status_stack_has_items_for_mode(
            &composer.status_stack,
            visible_bg,
            composer.subagents.count(),
            composer.busy,
            composer.status_ui.simple,
        );
}

/// Projects `client`'s selected tab status stack and subagents into `composer`, clearing
/// stale rows when no tab is active or the tab's connection is `Lost`/`Connecting`
/// (`Phase::Setup` keeps tab data for offline projection tests; `Client::disconnect` resets `tabs`).
pub(crate) fn sync_client_status_stack(
    client: &Client,
    polls: &mut SubagentPollState,
    composer: &mut ComposerState,
    now_ms: i64,
) {
    let Some(tab) = client.tabs.get(client.selected) else {
        polls.clear_active();
        clear_status_stack(composer, false);
        return;
    };
    if matches!(client.phase_for(tab), Phase::Lost | Phase::Connecting) {
        polls.clear_active();
        clear_status_stack(composer, true);
        // Keep ghost-action visibility flags offline so Steer/Queue stay mounted disabled
        // without shifting layout (`portal-actions.tsx:94,109`, `busy-submit-state.ts:51-52`).
        composer.queue_ui.can_steer_draft = crate::queue_glue::can_steer_ui(client, tab);
        composer.queue_ui.card_waiting = tab.secret_waiting || !tab.chat.questions.is_empty();
        return;
    }
    sync_tab_subagents(client, tab, polls, &mut composer.subagents, now_ms);
    if client.opening_tab(tab.view_id) {
        composer.subagents.has_runtime = false;
    }
    crate::queue_glue::sync_queue_projection(client, tab, polls, composer);
    let pending = client.pending_background_for_tab(tab, Instant::now());
    sync_status_stack_with_pending(tab, pending, composer);
}

/// Toggles the inner status-stack section disclosure, syncing `StatusStack` from
/// the active live tab and requesting `process.list` when expanding online with a
/// bound session. Clears `process_refresh_needed` only after the RPC is actually sent.
pub(crate) fn toggle_stack(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !ws
        .workspace
        .composer
        .apply_action(ComposerAction::ToggleStatusStack)
    {
        return;
    }
    if ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
        let expanded = ws.workspace.composer.status_stack_expanded;
        let (composer, polls) = (&mut ws.workspace.composer, &mut ws.live.subagent_polls);
        let now_ms = current_epoch_ms();
        cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
            let client = &mut global.0;
            sync_client_status_stack(client, polls, composer, now_ms);
            if !expanded {
                return;
            }
            let Some((view_id, can_send)) = client.tabs.get(client.selected).map(|t| {
                (
                    t.view_id,
                    client.phase_for(t) == Phase::Online && !t.chat.id.is_empty(),
                )
            }) else {
                return;
            };
            if can_send {
                let _ = client.try_refresh_background_processes(view_id);
            }
        });
    }
    cx.notify();
}

/// Handles queue-section [`ComposerAction`] variants against the active tab queue
/// (`Client::{delete_queued,steer_queued_now,send_queued_now}`). Returns `true`
/// when `action` is a queue action.
pub(crate) fn handle_queue_action(
    ws: &mut WingsWorkspace,
    action: ComposerAction,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    use ComposerAction as CA;
    type Pcg = ProtocolClientGlobal;
    let live = ws.is_live_mode() && cx.has_global::<Pcg>();
    match action {
        CA::ToggleQueueSection => {
            if ws.workspace.composer.apply_action(CA::ToggleQueueSection) {
                crate::queue_glue::record_queue_expanded(ws, cx);
                cx.notify();
            }
        }
        CA::SendWithoutPlugins(view, id) if live => {
            let ui = &ws.workspace.composer.queue_ui;
            if ui.plugin_delay.as_ref().is_some_and(|(v, _)| *v == view) && ui.waiting.contains(&id)
            {
                cx.update_global::<Pcg, _>(|g, _| g.0.send_without_plugins(view, &id));
                ws.project_client_now(cx);
                cx.notify();
            }
        }
        CA::RemoveQueuedMessage(id) if live => {
            if crate::queue_glue::resolve_unknown_queued(ws, &id, cx) {
                return true;
            }
            let outcome = cx.update_global::<Pcg, _>(|g, _| {
                let c = &mut g.0;
                let tab = c.tabs.get(c.selected)?;
                let hidden = matches!(c.phase_for(tab), Phase::Lost | Phase::Connecting);
                let waiting = tab.queue.held.sends.iter().any(|h| h.id == id);
                if (hidden && !waiting) || !tab.queue.contains_entry(&id) {
                    return None;
                }
                let (vid, editing) = (tab.view_id, tab.queue.editing_id() == Some(id.as_str()));
                c.delete_queued(&id);
                let draft = editing
                    .then(|| c.tabs.get(c.selected).map(|t| t.draft.clone()))
                    .flatten();
                Some((vid, draft))
            });
            if let Some((vid, draft)) = outcome {
                let was_editing = draft.is_some();
                if let Some(draft) = draft {
                    ws.set_live_draft_snapshot(Some(vid), draft, cx);
                }
                ws.project_client_now(cx);
                if was_editing {
                    let reply = cx
                        .try_global::<Pcg>()
                        .and_then(|g| g.0.tabs.get(g.0.selected))
                        .and_then(|t| t.pending_reply().cloned());
                    ws.workspace.composer.pending_reply = reply;
                    crate::workspace_actions::reply_glue::sync_active(ws, cx);
                }
                cx.notify();
            }
        }
        CA::RemoveQueuedMessage(id) => {
            if ws
                .workspace
                .composer
                .apply_action(CA::RemoveQueuedMessage(id))
            {
                cx.notify();
            }
        }
        CA::SendQueuedNow(ref id) | CA::SteerQueuedMessage(ref id) => {
            if live {
                crate::queue_glue::run_queued_now(
                    ws,
                    id,
                    matches!(action, CA::SteerQueuedMessage(_)),
                    cx,
                );
            }
        }
        _ => return crate::queue_glue::handle_extended_queue_action(ws, action, cx),
    }
    true
}

impl WingsWorkspace {
    /// Applies a queued-message [`ComposerAction`] against the active tab queue.
    pub fn handle_queue_action(&mut self, action: ComposerAction, cx: &mut Context<Self>) -> bool {
        handle_queue_action(self, action, cx)
    }
}

#[cfg(test)]
#[path = "status_stack_glue_tests.rs"]
mod queue_tests;

#[cfg(test)]
mod tests {
    use gpui::{IntoElement, Styled, px};
    use tokio::sync::mpsc::unbounded_channel;
    use wings_composer::model::{ComposerAction, ComposerState};
    use wings_composer::view::render_composer;
    use wings_protocol::api::Command;
    use wings_protocol::core::status_stack::{
        BackgroundProcess, BackgroundState, PreviewArtifact, SessionControlGoal,
        SessionControlHeartbeat, SessionControlLoop, SessionControlSnapshot, SessionControlState,
        StatusStack, TodoItem, TodoStatus,
    };
    use wings_protocol::core::{Client, Phase};
    use wings_tokens::generated::radius;
    use wings_ui::Theme;

    use super::{has_active_branch, status_stack_has_items, sync_status_stack};
    use crate::globals::ProtocolClientGlobal;
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};

    fn rich_status_stack() -> StatusStack {
        StatusStack {
            todos: vec![
                TodoItem {
                    id: "t1".into(),
                    content: "Build crate".into(),
                    parent: None,
                    status: TodoStatus::Completed,
                },
                TodoItem {
                    id: "t2".into(),
                    content: "Run tests".into(),
                    parent: None,
                    status: TodoStatus::InProgress,
                },
                TodoItem {
                    id: "t3".into(),
                    content: "Nested check".into(),
                    parent: Some("t2".into()),
                    status: TodoStatus::Pending,
                },
                TodoItem {
                    id: "t4".into(),
                    content: "Skipped item".into(),
                    parent: None,
                    status: TodoStatus::Cancelled,
                },
            ],
            retained_todos: Vec::new(),
            todo_revision: Some(2),
            background: vec![
                BackgroundProcess {
                    id: "bg1".into(),
                    title: "cargo watch".into(),
                    state: BackgroundState::Running,
                    exit_code: None,
                    output: None,
                },
                BackgroundProcess {
                    id: "bg2".into(),
                    title: "npm run build".into(),
                    state: BackgroundState::Done,
                    exit_code: Some(0),
                    output: None,
                },
                BackgroundProcess {
                    id: "bg3".into(),
                    title: String::new(),
                    state: BackgroundState::Failed,
                    exit_code: Some(137),
                    output: None,
                },
            ],
            dismissed_background: Default::default(),
            control: SessionControlState::showing(Some(SessionControlSnapshot {
                goal: Some(SessionControlGoal {
                    title: "Ship fix".into(),
                    status: "active".into(),
                    turns_used: 2,
                    max_turns: 5,
                    ..SessionControlGoal::default()
                }),
                loop_ctl: Some(SessionControlLoop {
                    prompt: "Check CI".into(),
                    status: "paused".into(),
                    mode: "interval".into(),
                    interval_seconds: 60,
                    ticks_fired: 1,
                    times: 3,
                    ..SessionControlLoop::default()
                }),
                heartbeat: Some(SessionControlHeartbeat {
                    prompt: String::new(),
                    status: "active".into(),
                    interval_seconds: 300,
                    fire_count: 1,
                    ..SessionControlHeartbeat::default()
                }),
            })),
            previews: vec![
                PreviewArtifact {
                    id: "pv1".into(),
                    label: "Dev server".into(),
                    target: "http://127.0.0.1:3000".into(),
                    cwd: "/tmp".into(),
                },
                PreviewArtifact {
                    id: "pv2".into(),
                    label: String::new(),
                    target: "report.html".into(),
                    cwd: "/tmp".into(),
                },
            ],
            dismissed_previews: Default::default(),
        }
    }

    #[test]
    fn empty_stack_hidden_and_no_branch_hides_grip() {
        install_test_guards();
        let (tx, _rx) = unbounded_channel();
        let client = Client::new(tx);
        let mut state = ComposerState {
            branch_label: Some("No branch".into()),
            ..ComposerState::default()
        };
        assert!(!has_active_branch(state.branch_label.as_deref()));
        assert!(!status_stack_has_items(&state.status_stack, 0, 0, false));
        sync_status_stack(&client.tabs[0], &mut state);
        assert!(!state.show_status_grip);
        assert_eq!(state.background_task_count, 0);
        assert!(state.status_drawer_open);
        assert!(!state.status_stack_expanded);

        let card_r = Some(px(radius::PORTAL_RADIUS_COMPOSER).into());
        for theme in [Theme::dark(), Theme::light()] {
            let mut el = render_composer(&state, &theme, |_, _, _| {});
            assert_eq!(el.style().background, Some(theme.composer_fill().into()));
            assert_eq!(el.style().corner_radii.top_left, card_r);
            let _ = el.into_any_element();
        }
    }

    #[test]
    fn drawer_toggle_and_section_toggle_stay_independent_and_render_rows() {
        install_test_guards();
        let mut state = ComposerState {
            branch_label: Some("main".into()),
            background_task_count: 1,
            show_status_grip: true,
            status_stack: rich_status_stack(),
            ..ComposerState::default()
        };
        assert!(status_stack_has_items(&state.status_stack, 1, 0, false));
        assert!(state.status_drawer_open);
        assert!(!state.status_stack_expanded);

        // Expand section disclosure while drawer is open.
        assert!(state.apply_action(ComposerAction::ToggleStatusStack));
        assert!(state.status_stack_expanded);
        assert!(state.status_drawer_open);

        // Collapsing outer drawer via grip keeps section disclosure intact.
        assert!(state.apply_action(ComposerAction::ToggleStatusDrawer));
        assert!(!state.status_drawer_open);
        assert!(state.status_stack_expanded);

        // Reopening outer drawer restores expanded section disclosure.
        assert!(state.apply_action(ComposerAction::ToggleStatusDrawer));
        assert!(state.status_drawer_open);
        assert!(state.status_stack_expanded);

        for theme in [Theme::dark(), Theme::light()] {
            for (drawer_open, expanded) in [(true, false), (true, true), (false, true)] {
                state.status_drawer_open = drawer_open;
                state.status_stack_expanded = expanded;
                let mut dock = render_composer(&state, &theme, |_, _, _| {});
                assert_eq!(dock.style().background, None);
                let _ = dock.into_any_element();
            }

            // Count-only fallback and retained todos while idle render without panicking.
            let mut retained = ComposerState {
                background_task_count: 2,
                show_status_grip: true,
                status_stack_expanded: true,
                status_stack: StatusStack {
                    retained_todos: rich_status_stack().todos,
                    ..StatusStack::default()
                },
                ..ComposerState::default()
            };
            assert!(status_stack_has_items(&retained.status_stack, 0, 0, false));
            assert!(!status_stack_has_items(&retained.status_stack, 0, 0, true));
            let _ = render_composer(&retained, &theme, |_, _, _| {}).into_any_element();
            retained.status_drawer_open = false;
            let _ = render_composer(&retained, &theme, |_, _, _| {}).into_any_element();
        }
    }

    #[gpui::test]
    fn toggle_stack_syncs_live_tab_and_requests_process_list(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-bg".into();
        client.tabs[0].chat.process_refresh_needed = true;
        client.tabs[0].chat.status_stack = rich_status_stack();
        cx.update(|cx| cx.set_global(ProtocolClientGlobal(client)));

        let window = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            ws
        });
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        let res = window.update(&mut vcx, |ws, _w, cx| {
            ws.handle_composer_action(ComposerAction::ToggleStatusStack, cx);
            assert!(ws.workspace.composer.status_stack_expanded);
            assert!(ws.workspace.composer.status_drawer_open);
            assert_eq!(ws.workspace.composer.background_task_count, 1);
            assert_eq!(ws.workspace.composer.status_stack.background.len(), 3);
            assert!(ws.workspace.composer.show_status_grip);

            ws.handle_composer_action(ComposerAction::ToggleStatusDrawer, cx);
            assert!(!ws.workspace.composer.status_drawer_open);
            assert!(ws.workspace.composer.status_stack_expanded);

            ws.handle_composer_action(ComposerAction::ToggleStatusDrawer, cx);
            assert!(ws.workspace.composer.status_drawer_open);
        });
        assert!(res.is_ok());

        // Refresh window with expanded status stack mounted to exercise GPUI layout/paint.
        vcx.run_until_parked();
        assert!(vcx.refresh().is_ok());
        vcx.run_until_parked();

        let refresh_cleared = cx.update(|cx| {
            !cx.global::<ProtocolClientGlobal>().0.tabs[0]
                .chat
                .process_refresh_needed
        });
        assert!(refresh_cleared);

        let mut sent_process_list = false;
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { method, params, .. } = cmd
                && method == "process.list"
            {
                assert_eq!(
                    params.get("session_id").and_then(|v| v.as_str()),
                    Some("sess-bg")
                );
                sent_process_list = true;
            }
        }
        assert!(sent_process_list);

        // Collapsing while dirty must not emit process.list or clear the dirty flag.
        cx.update(|cx| {
            cx.global_mut::<ProtocolClientGlobal>().0.tabs[0]
                .chat
                .process_refresh_needed = true;
        });
        assert!(
            window
                .update(&mut vcx, |ws, _w, cx| {
                    ws.handle_composer_action(ComposerAction::ToggleStatusStack, cx);
                    assert!(!ws.workspace.composer.status_stack_expanded);
                })
                .is_ok()
        );
        assert!(rx.try_recv().is_err());
        assert!(cx.update(|cx| {
            cx.global::<ProtocolClientGlobal>().0.tabs[0]
                .chat
                .process_refresh_needed
        }));
    }

    #[gpui::test]
    fn toggle_stack_keeps_dirty_flag_offline_without_chat_id_or_closed_tx(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Lost;
        client.tabs[0].chat.id = "sess-1".into();
        client.tabs[0].chat.process_refresh_needed = true;
        client.tabs[0].chat.status_stack = rich_status_stack();
        cx.update(|cx| cx.set_global(ProtocolClientGlobal(client)));

        let window = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Disconnected;
            ws
        });
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);

        // 1. Offline (Phase::Lost): must not send RPC or clear dirty flag, and stays cleared.
        assert!(
            window
                .update(&mut vcx, |ws, _w, cx| {
                    ws.handle_composer_action(ComposerAction::ToggleStatusStack, cx);
                    assert!(ws.workspace.composer.status_stack_expanded);
                    assert!(ws.workspace.composer.status_stack.background.is_empty());
                })
                .is_ok()
        );
        assert!(rx.try_recv().is_err());
        assert!(cx.update(|cx| {
            cx.global::<ProtocolClientGlobal>().0.tabs[0]
                .chat
                .process_refresh_needed
        }));

        // 2. Online with empty chat.id: must not send RPC or clear dirty flag.
        cx.update(|cx| {
            let c = &mut cx.global_mut::<ProtocolClientGlobal>().0;
            c.phase = Phase::Online;
            c.tabs[0].chat.id.clear();
        });
        assert!(
            window
                .update(&mut vcx, |ws, _w, cx| {
                    ws.connection_mode = ConnectionMode::Connected;
                    ws.workspace.composer.status_stack_expanded = false;
                    ws.handle_composer_action(ComposerAction::ToggleStatusStack, cx);
                })
                .is_ok()
        );
        assert!(rx.try_recv().is_err());
        assert!(cx.update(|cx| {
            cx.global::<ProtocolClientGlobal>().0.tabs[0]
                .chat
                .process_refresh_needed
        }));

        // 3. Online with chat.id but closed command channel: transitions Lost, keeps dirty flag.
        cx.update(|cx| {
            let c = &mut cx.global_mut::<ProtocolClientGlobal>().0;
            c.phase = Phase::Setup;
            c.connect(wings_protocol::api::Connection {
                url: "http://127.0.0.1:18643".into(),
                ..Default::default()
            });
            assert!(c.gateway_url().is_some());
            c.phase = Phase::Online;
            c.tabs[0].chat.id = "sess-1".into();
            c.tabs[0].chat.process_refresh_needed = true;
        });
        while rx.try_recv().is_ok() {}
        drop(rx);
        assert!(
            window
                .update(&mut vcx, |ws, _w, cx| {
                    ws.workspace.composer.status_stack_expanded = false;
                    ws.handle_composer_action(ComposerAction::ToggleStatusStack, cx);
                })
                .is_ok()
        );
        let (phase, dirty) = cx.update(|cx| {
            let c = &cx.global::<ProtocolClientGlobal>().0;
            (c.phase, c.tabs[0].chat.process_refresh_needed)
        });
        assert_eq!(phase, Phase::Lost);
        assert!(dirty);
    }

    #[test]
    fn project_client_clears_status_stack_on_tab_switch_offline_and_no_tab() {
        use crate::fixture_loader::LoadedWorkspace;
        use crate::live_client::LiveState;
        use crate::live_project::project_client;
        use crate::upstream::GatewayPortalUpstream;
        use wings_protocol::core::Tab;
        use wings_shell::model::ShellState;

        install_test_guards();
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.status_stack = rich_status_stack();
        client.tabs.push(Tab::new(2));

        let up = GatewayPortalUpstream::offline();
        let mut live = LiveState::new(up.shared_client());
        let (mut ws, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());

        project_client(&client, &mut live, &mut ws, &mut sh);
        assert_eq!(ws.composer.status_stack.background.len(), 3);
        assert_eq!(ws.composer.background_task_count, 1);
        assert!(ws.composer.show_status_grip);

        // Switching to empty tab 1 clears tab 0's status stack.
        client.selected = 1;
        project_client(&client, &mut live, &mut ws, &mut sh);
        assert_eq!(ws.composer.status_stack, StatusStack::default());
        assert_eq!(ws.composer.background_task_count, 0);
        assert!(!ws.composer.show_status_grip);

        // Switching back restores tab 0's stack; Lost/Connecting clears it.
        client.selected = 0;
        project_client(&client, &mut live, &mut ws, &mut sh);
        assert_eq!(ws.composer.status_stack.background.len(), 3);
        for offline in [Phase::Lost, Phase::Connecting] {
            client.phase = offline;
            project_client(&client, &mut live, &mut ws, &mut sh);
            assert_eq!(ws.composer.status_stack, StatusStack::default());
            assert_eq!(ws.composer.background_task_count, 0);
            assert!(!ws.composer.show_status_grip);
            client.phase = Phase::Online;
            project_client(&client, &mut live, &mut ws, &mut sh);
            assert_eq!(ws.composer.status_stack.background.len(), 3);
        }

        // Clearing all tabs resets status stack and hides grip.
        client.tabs.clear();
        project_client(&client, &mut live, &mut ws, &mut sh);
        assert_eq!(ws.composer.status_stack, StatusStack::default());
        assert_eq!(ws.composer.background_task_count, 0);
        assert!(!ws.composer.show_status_grip);
    }

    #[test]
    fn non_running_items_render_dock_when_bg_count_zero_and_grip_false() {
        let rich = rich_status_stack();
        let cases = [
            StatusStack {
                todos: vec![rich.todos[0].clone()],
                ..StatusStack::default()
            },
            StatusStack {
                retained_todos: vec![rich.todos[0].clone()],
                ..StatusStack::default()
            },
            StatusStack {
                control: rich.control.clone(),
                ..StatusStack::default()
            },
            StatusStack {
                previews: vec![rich.previews[0].clone()],
                ..StatusStack::default()
            },
            StatusStack {
                background: vec![rich.background[1].clone()],
                ..StatusStack::default()
            },
            StatusStack {
                background: vec![rich.background[2].clone()],
                ..StatusStack::default()
            },
        ];
        for theme in [Theme::dark(), Theme::light()] {
            for stack in &cases {
                let mut state = ComposerState {
                    background_task_count: 0,
                    show_status_grip: false,
                    status_stack: stack.clone(),
                    ..ComposerState::default()
                };
                assert!(super::has_dock(&state));
                let mut dock = render_composer(&state, &theme, |_, _, _| {});
                assert_eq!(dock.style().background, None);
                let _ = dock.into_any_element();

                // Closed drawer keeps dock wrapper mounted so the grip can reopen it.
                state.status_drawer_open = false;
                let mut closed = render_composer(&state, &theme, |_, _, _| {});
                assert_eq!(closed.style().background, None);
                let _ = closed.into_any_element();
            }

            // Dismissed-only background & retained todos while busy stay bare (no dock).
            let mut dismissed = StatusStack {
                background: vec![rich.background[1].clone()],
                ..StatusStack::default()
            };
            dismissed
                .dismissed_background
                .insert(rich.background[1].id.clone());
            let bare_dismissed = ComposerState {
                status_stack: dismissed,
                ..ComposerState::default()
            };
            assert!(!super::has_dock(&bare_dismissed));
            let mut el = render_composer(&bare_dismissed, &theme, |_, _, _| {});
            assert_eq!(el.style().background, Some(theme.composer_fill().into()));
            let _ = el.into_any_element();

            let bare_busy = ComposerState {
                busy: true,
                status_stack: StatusStack {
                    retained_todos: vec![rich.todos[0].clone()],
                    ..StatusStack::default()
                },
                ..ComposerState::default()
            };
            assert!(!super::has_dock(&bare_busy));
            let mut el2 = render_composer(&bare_busy, &theme, |_, _, _| {});
            assert_eq!(el2.style().background, Some(theme.composer_fill().into()));
            let _ = el2.into_any_element();
        }
    }
}
