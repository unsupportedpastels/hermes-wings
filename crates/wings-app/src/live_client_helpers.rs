//! Pure helper functions split out of [`super`] (`live_client`).
use gpui::{App, BorrowAppContext, Context, EntityId, Window};
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::sidebar_model::PortalProject;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

#[path = "presence_glue.rs"]
pub(crate) mod presence_glue;

pub(super) fn active_project(ps: &[PortalProject], id: &str) -> bool {
    let want = id.trim();
    ps.iter()
        .any(|x| x.is_explicit() && !x.archived && x.id.trim() == want)
}

pub(crate) fn direct_conn(url: String, token: String) -> Connection {
    Connection {
        url,
        token,
        ..Default::default()
    }
}

pub(super) fn selected_status_view(c: &Client) -> Option<(u64, u64)> {
    c.tabs.get(c.selected).map(|t| (t.view_id, t.binding))
}

pub(super) fn history_snapshot(c: &Client) -> Vec<(u64, u64, Option<&'static str>)> {
    let f = |t: &wings_protocol::core::Tab| (t.view_id, t.chat.timeline_revision, t.history.error);
    c.tabs.iter().map(f).collect()
}

pub(crate) fn format_history_log(err: &str) -> String {
    format!("[gateway] history: {err}")
}

pub(crate) fn merge_left_phase(left: Option<Phase>, phase: Phase) -> Option<Phase> {
    match (left, phase) {
        (_, Phase::Online) | (Some(Phase::Setup), _) => left,
        (Some(Phase::Lost), Phase::Connecting) => left,
        _ => Some(phase),
    }
}

pub(crate) fn should_log_phase_disconnected(rt: bool, p: Phase, prev: Option<Phase>) -> bool {
    (p == Phase::Setup && prev.is_some()) || (!rt && p == Phase::Lost)
}

/// Switches `client`'s active index to `index`, keeping slot activation aligned
/// without clearing `unread`/`snoozed` or acknowledging a visit on cross-slot hops.
/// Returns `true` when `index` is now active.
pub(crate) fn select_preserving_slot(client: &mut Client, index: usize) -> bool {
    let Some(tab) = client.tabs.get(index) else {
        return false;
    };
    if crate::workspace_mutations::norm_profile(&tab.profile)
        == crate::workspace_mutations::norm_profile(client.profile())
    {
        client.selected = index;
        true
    } else {
        client.select_silent(index)
    }
}

/// Resolves `view_id` via `Client::index_of`, switching `client` to it if needed
/// and returning `(target_index, previous_view_id_to_restore)`.
///
/// Returns `None` without modifying `client` when `view_id` has been closed or
/// its owning slot cannot be activated.
pub(crate) fn focus_view_guard(client: &mut Client, view_id: u64) -> Option<(usize, Option<u64>)> {
    let target = client.index_of(view_id)?;
    if target == client.selected {
        return Some((target, None));
    }
    let prev = client.tabs.get(client.selected).map(|t| t.view_id);
    if !select_preserving_slot(client, target) {
        return None;
    }
    Some((target, prev))
}

/// Focuses `displayed` when bound (or `client.selected` before a view is bound),
/// returning `None` without modifying `client` if a bound view has been closed.
pub(crate) fn focus_displayed_view_guard(
    client: &mut Client,
    displayed: Option<u64>,
) -> Option<(usize, Option<u64>)> {
    match displayed {
        Some(vid) => focus_view_guard(client, vid),
        None => (client.selected < client.tabs.len()).then_some((client.selected, None)),
    }
}

/// Returns the tab for `displayed` when bound (or `client.selected` before binding),
/// returning `None` if a bound view has been closed.
pub(crate) fn displayed_tab(client: &Client, displayed: Option<u64>) -> Option<&Tab> {
    match displayed {
        Some(vid) => client.tabs.iter().find(|t| t.view_id == vid),
        None => client.tabs.get(client.selected),
    }
}

/// Restores the `previous_view_id` returned by [`focus_view_guard`] if still open.
pub(crate) fn restore_view_guard(client: &mut Client, prev: Option<u64>) {
    if let Some(idx) = prev.and_then(|vid| client.index_of(vid)) {
        let _ = select_preserving_slot(client, idx);
    }
}

/// Cancels a pending confirmation on `ws`'s displayed view, projecting the updated
/// tab before restoring `client.selected`. Returns `false` if none was pending or
/// the bound view has been closed.
pub(crate) fn cancel_pending_confirmation(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return false;
    }
    let displayed = displayed_view_id(ws);
    let Some(prev) = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let (_, prev) = focus_displayed_view_guard(c, displayed)?;
        if c.cancel_pending_confirmation() {
            Some(prev)
        } else {
            restore_view_guard(c, prev);
            None
        }
    }) else {
        return false;
    };
    ws.project_client_now(cx);
    if prev.is_some() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
    true
}

/// Result of opening or focusing a session window.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenWindow {
    Opened,
    Focused,
    Failed,
}

impl OpenWindow {
    pub(crate) fn opened(self) -> bool {
        self == Self::Opened
    }
}

/// Focuses an existing secondary window holding `(profile, sid)` in live mode; otherwise opens a
/// new window, marking an already-open view to be shared instead of stolen.
pub(crate) fn open_or_focus(
    ws: &mut WingsWorkspace,
    sid: String,
    profile: String,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> OpenWindow {
    let live_view = (ws.is_live_mode() && ws.is_live_online(cx))
        .then(|| crate::live_project_rows::subagent_delegate_sync::sanitize_session_id(&sid))
        .flatten()
        .and_then(|clean| {
            let norm = crate::workspace_mutations::norm_profile;
            cx.try_global::<Pcg>()?.0.tabs.iter().find_map(|t| {
                (norm(&t.profile) == norm(&profile) && t.owns_session(clean)).then_some(t.view_id)
            })
        });
    if let Some(view) = live_view
        && ws.live.multi_window_pinned
        && focus_secondary(ws, view, window, cx)
    {
        ws.dismiss_sidebar_menus();
        cx.notify();
        return OpenWindow::Focused;
    }
    let own = cx.entity_id();
    let mark = live_view.filter(|_| crate::chat_search::opening_owner(ws, &sid).is_none());
    crate::window_tabs::set_pending_share(own, mark, true, cx);
    if crate::bootstrap::open_session_from_workspace(ws, sid, profile, cx) {
        OpenWindow::Opened
    } else {
        if mark.is_some() {
            crate::window_tabs::set_pending_share(own, mark, false, cx);
        }
        OpenWindow::Failed
    }
}

/// Redraws the strips of other windows (or all windows when `skip` is `None`). When `recover` is
/// set, windows whose displayed view vanished or is no longer held switch to a held tab or a blank
/// new tab without stealing another window's active tab.
pub(crate) fn redraw_windows(skip: Option<EntityId>, recover: bool, cx: &mut App) {
    cx.defer(move |cx| {
        for handle in crate::window_tabs::handles(cx) {
            let _ = handle.update(cx, |ws, window, cx| {
                let id = cx.entity_id();
                if skip != Some(id) {
                    ws.live.multi_window_pinned = true;
                    ws.live.last_projection_key = None;
                    if recover && needs_recovery(ws, id, cx) {
                        recover_removed(ws, id, window, cx);
                    } else {
                        super::live_pump::sync_for_window(ws, window, cx, false);
                    }
                }
            });
        }
    });
}

fn needs_recovery(ws: &WingsWorkspace, id: EntityId, cx: &App) -> bool {
    let cur = displayed_view_id(ws).or_else(|| ws.live.last_timeline_rev.map(|(v, _, _)| v));
    cur.is_some_and(|v| {
        cx.try_global::<Pcg>()
            .is_none_or(|g| g.0.index_of(v).is_none())
            || !crate::window_tabs::view_held(id, v, false, cx)
    })
}

fn recover_removed(
    ws: &mut WingsWorkspace,
    id: EntityId,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let open: Vec<u64> = cx
        .try_global::<Pcg>()
        .map_or_else(Vec::new, |g| g.0.tabs.iter().map(|t| t.view_id).collect());
    if let Some(v) = open
        .into_iter()
        .find(|v| crate::window_tabs::view_held(id, *v, false, cx))
    {
        crate::window_tabs::show_moved(ws, Some(v), window, cx);
        return;
    }
    let (prev, nv) = cx.update_global::<Pcg, _>(|g, _| {
        let p = g.0.tabs.get(g.0.selected).map(|t| t.view_id);
        g.0.new_tab();
        (p, g.0.tabs.get(g.0.selected).map(|t| t.view_id))
    });
    if let Some(v) = nv.filter(|v| Some(*v) != prev) {
        crate::window_tabs::insert_secondary_view(id, v, cx);
        crate::window_tabs::show_apart(ws, prev, window, cx);
    }
}

fn show_and_focus(
    ws: &mut WingsWorkspace,
    view: u64,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if displayed_view_id(ws) != Some(view) {
        crate::window_tabs::show_moved(ws, Some(view), w, cx);
    }
    w.activate_window();
}

fn focus_secondary(
    ws: &mut WingsWorkspace,
    view: u64,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let (own, cur) = (cx.entity_id(), w.window_handle().window_id());
    for target in crate::window_tabs::secondary_holders(view, cx) {
        if target == own {
            show_and_focus(ws, view, w, cx);
            return true;
        }
        if let Some(h) = crate::window_tabs::handles(cx)
            .into_iter()
            .find(|h| h.window_id() != cur && h.entity(cx).is_ok_and(|e| e.entity_id() == target))
        {
            cx.defer(move |cx| _ = h.update(cx, |ws, w, cx| show_and_focus(ws, view, w, cx)));
            return true;
        }
    }
    false
}

/// Opens `(profile, sid)` in a newly attached live `WingsWorkspace`, seeding its
/// `live_draft` binding and restoring the previous `selected` tab on [`Pcg`]. An empty `sid`
/// starts a new chat with `profile` instead.
pub(crate) fn open_window_live_session(
    ws: &mut WingsWorkspace,
    profile: &str,
    sid: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    crate::bootstrap::perf_log::begin_session_switch(sid);
    let (prev_view, target, was_open) = cx.update_global::<Pcg, _>(|g, _| {
        let prev = g.0.tabs.get(g.0.selected).map(|t| t.view_id);
        let before_ids: Vec<u64> = g.0.tabs.iter().map(|t| t.view_id).collect();
        if sid.is_empty() {
            let _ = g.0.new_agent_tab(profile);
        } else if !g.0.open_session_in_new_tab(profile, sid)
            && !wings_protocol::remote_owner::is_remote(profile)
        {
            g.0.open_session(sid);
        }
        let target =
            g.0.tabs
                .get(g.0.selected)
                .map(|t| (t.view_id, t.draft.clone()));
        let was_open = !sid.is_empty()
            && target
                .as_ref()
                .is_some_and(|(view, _)| before_ids.contains(view));
        (prev, target, was_open)
    });
    if let Some((view, _)) = &target {
        crate::window_tabs::attach_new_window(*view, was_open, cx);
    }
    ws.sync_live_after(window, cx);
    if let Some((b_view_id, b_draft)) = target {
        let gen_id = ws.live.connection_generation;
        let bound = ws
            .live_draft
            .as_ref()
            .is_some_and(|(pg, pv, _)| *pg == gen_id && *pv == b_view_id);
        if !bound {
            ws.live_draft = Some((gen_id, b_view_id, b_draft));
        }
        if prev_view.is_some() {
            ws.live.multi_window_pinned = true;
        }
        if prev_view.is_some_and(|pv| pv != b_view_id) {
            cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev_view));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{RuntimeOptions, install_test_guards};
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::Client;
    use wings_shell::{PluginStatusItem, PluginStatusSide};

    #[gpui::test]
    fn seed_live_status_bar_preserves_plugin_status_items(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let loaded = LoadedWorkspace::empty(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
        });
        let client = Client::new(unbounded_channel().0);
        let item = PluginStatusItem {
            id: "sync".into(),
            plugin_id: "notes".into(),
            side: PluginStatusSide::Right,
            text: "Synced".into(),
            tooltip: Some("Notes".into()),
            icon: None,
            order: 2,
            clickable: true,
        };
        win.update(cx, |ws, _, _| {
            ws.shell.status_bar.plugin_status_items = vec![item.clone()];
            let seeded = ws.seed_live_status_bar(&client);
            assert_eq!(seeded.plugin_status_items, vec![item]);
        })
        .expect("update workspace");
    }

    #[gpui::test]
    fn open_second_live_window_preserves_selected_and_isolates_drafts(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{Pcg, Phase, focus_view_guard, restore_view_guard};
        use gpui::BorrowAppContext;
        use wings_protocol::core::Tab;

        install_test_guards();
        let opts = RuntimeOptions {
            fixture_mode: false,
            ..RuntimeOptions::default()
        };
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut a = Tab::new(10);
        a.chat.stored = "sess-a".into();
        a.chat.id = "sess-a".into();
        a.draft = "draft-a".into();
        let mut b = Tab::new(20);
        b.chat.stored = "sess-b".into();
        b.chat.id = "sess-b".into();
        b.draft = "draft-b".into();
        client.tabs = vec![a, b];
        client.selected = 0;

        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });

        let w1 = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            );
            ws.sync_live_after(w, cx);
            ws
        });

        // Open existing session B in a second live window via bootstrap entry point.
        w1.update(cx, |ws, _, cx| {
            assert!(crate::bootstrap::open_session_from_workspace(
                ws,
                "sess-b".into(),
                "default".into(),
                cx,
            ));
        })
        .unwrap();
        cx.run_until_parked();

        // Global selection stays on window 1's tab A (index 0).
        assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 0);
        let w2 = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .filter_map(|h| h.downcast::<WingsWorkspace>())
                .next_back()
                .expect("second live window")
        });

        // Window 2 is bound to view 20 with B's draft and stays pinned across sync_live_draft.
        w2.update(cx, |ws, _, cx| {
            ws.sync_live_draft(cx);
            assert_eq!(
                crate::workspace::draft_store::displayed_view_id(ws),
                Some(20)
            );
            assert_eq!(ws.workspace.composer.text, "draft-b");
            ws.workspace.composer.text = "edited-in-w2".into();
            ws.flush_live_draft(cx);
        })
        .unwrap();

        // Typing in window 1 updates only A; B keeps window 2's edit.
        w1.update(cx, |ws, _, cx| {
            crate::workspace::workspace_panes::on_composer_changed(ws, "edited-in-w1", cx);
        })
        .unwrap();

        cx.update(|cx| {
            let tabs = &cx.global::<Pcg>().0.tabs;
            assert_eq!(tabs[0].draft, "edited-in-w1");
            assert_eq!(tabs[1].draft, "edited-in-w2");
        });

        // focus_view_guard refuses a closed view without modifying client.selected.
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                assert_eq!(focus_view_guard(&mut g.0, 999), None);
                assert_eq!(g.0.selected, 0);
                let (idx, prev) = focus_view_guard(&mut g.0, 20).expect("view 20 open");
                assert_eq!((idx, prev, g.0.selected), (1, Some(10), 1));
                restore_view_guard(&mut g.0, prev);
                assert_eq!(g.0.selected, 0);
            });
        });
    }
}

#[cfg(test)]
#[path = "multi_window_residual_tests.rs"]
mod residual_tests;
