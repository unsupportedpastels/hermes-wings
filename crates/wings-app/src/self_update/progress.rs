//! Timer, visibility, cancellation, and status-bar synchronization helpers for the update view.

use std::sync::atomic::Ordering;

use gpui::App;

use super::super::step;
use super::{State, View};
use crate::workspace::WingsWorkspace;

pub(super) fn has_status_note(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("not changed")
        || lower.contains("nothing was changed")
        || lower.contains("unchanged")
        || lower.contains("restored")
        || lower.contains("kept both copies")
}

pub(super) fn unchanged_note(error: String) -> String {
    let trimmed = error.trim();
    if has_status_note(trimmed) {
        trimmed.to_owned()
    } else {
        let dot = if trimmed.ends_with(['.', '!', '?']) {
            ""
        } else {
            "."
        };
        format!("{trimmed}{dot} Your installed Hermes Wings was not changed.")
    }
}

pub(super) fn recovery_note(error: String) -> String {
    let trimmed = error.trim();
    if has_status_note(trimmed) {
        trimmed.to_owned()
    } else {
        "The update could not be installed. Your installed Hermes Wings was not changed or was restored. Choose Open log for details.".to_owned()
    }
}

pub(super) fn refresh_view(cx: &mut App) {
    for window in cx.windows() {
        if let Some(view) = window.downcast::<View>()
            && view
                .update(cx, |_, w, cx| {
                    w.refresh();
                    cx.notify();
                })
                .is_err()
        {
            cx.defer(move |cx| {
                let _ = view.update(cx, |_, w, cx| {
                    w.refresh();
                    cx.notify();
                });
            });
        }
    }
}

fn view_is_visible(cx: &mut App) -> bool {
    cx.windows()
        .into_iter()
        .find_map(|w| w.downcast::<View>())
        .is_some_and(|v| v.update(cx, |_, w, _| w.is_visible()).unwrap_or(false))
}

pub(super) fn stop_elapsed_timer(state: &mut State) {
    state.build_started = None;
    state.elapsed_min = 0;
    state.elapsed_gen = state.elapsed_gen.wrapping_add(1);
    state.elapsed_task = None;
}

pub(super) fn sync_elapsed_timer(visible_override: Option<bool>, cx: &mut App) {
    let Some(started) = cx
        .try_global::<State>()
        .filter(|s| s.actively_building())
        .and_then(|s| s.build_started)
    else {
        if cx.has_global::<State>() {
            stop_elapsed_timer(cx.global_mut::<State>());
        }
        return;
    };
    let visible = visible_override.unwrap_or_else(|| view_is_visible(cx));
    let now = cx.background_executor().now();
    let mins = step::elapsed_minutes(started, now);
    let state = cx.global_mut::<State>();
    state.elapsed_min = mins;
    state.elapsed_gen = state.elapsed_gen.wrapping_add(1);
    if !visible {
        state.elapsed_task = None;
        return;
    }
    let generation = state.elapsed_gen;
    let delay = step::next_minute_delay(started, now);
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|cx| {
            if cx
                .try_global::<State>()
                .is_some_and(|s| s.elapsed_gen == generation && s.actively_building())
            {
                sync_elapsed_timer(None, cx);
                refresh_view(cx);
            }
        });
    });
    cx.global_mut::<State>().elapsed_task = Some(task);
}

pub(super) fn sync_bar_state(force_project: bool, cx: &mut App) {
    let next = cx
        .try_global::<State>()
        .map_or(wings_shell::model::ClientUpdateState::Idle, |s| {
            step::desired_bar_state(
                s.actively_building(),
                s.seal.is_some() && !s.restarting,
                s.view_window.is_some(),
            )
        });
    if !super::super::set_bar_state(next) && !force_project {
        return;
    }
    for window in cx.windows() {
        if let Some(view) = window.downcast::<WingsWorkspace>()
            && project_workspace(view, cx).is_err()
        {
            cx.defer(move |cx| {
                let _ = project_workspace(view, cx);
            });
        }
    }
}

fn project_workspace(view: gpui::WindowHandle<WingsWorkspace>, cx: &mut App) -> gpui::Result<()> {
    view.update(cx, |ws, _, cx| {
        let prev = ws.shell.status_bar.clone();
        let scope = ws.shell.status_bar_scope;
        super::super::project(&mut ws.shell.status_bar);
        crate::workspace::cached_panes::notify_status_bar_if_changed(ws, &prev, scope, cx);
    })
}

pub(super) fn ensure_close_watch(cx: &mut App) {
    if cx.global::<State>().close_watch.is_some() {
        return;
    }
    let sub = cx.on_window_closed(|cx, closed_id| {
        if cx
            .try_global::<State>()
            .is_some_and(|s| s.view_window == Some(closed_id))
        {
            cx.global_mut::<State>().view_window = None;
            sync_elapsed_timer(Some(false), cx);
            sync_bar_state(false, cx);
        }
    });
    cx.global_mut::<State>().close_watch = Some(sub);
}

pub(super) fn cancel_build(cx: &mut App) {
    let Some(cancel) = cx.global::<State>().cancel.clone() else {
        return;
    };
    cancel.store(true, Ordering::Release);
    stop_elapsed_timer(cx.global_mut::<State>());
    sync_bar_state(false, cx);
    refresh_view(cx);
}
