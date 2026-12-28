//! Decides when a chat is likely enough to be opened next to read it ahead: the pointer rests on
//! its row, or the user is stepping through the list towards it.
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;
use gpui::{Context, Task, Window};
use std::time::Duration;

/// A pointer on its way across the list does not stay this long on a row.
const POINTER_REST: Duration = Duration::from_millis(250);
/// After a step to a neighbor: long enough to have looked at it.
const STEP_REST: Duration = Duration::from_millis(1_500);

/// The chat waited for; dropping it calls the read off.
#[derive(Default)]
pub(crate) struct ReadAhead(Option<Task<()>>);

/// The chat after `to` when going on from `from`, if the two are neighbors in `order`.
fn next_likely<'a>(order: &'a [String], from: &str, to: &str) -> Option<&'a str> {
    let at = |id: &str| order.iter().position(|x| x == id);
    let (from, to) = (at(from)?, at(to)?);
    let next = match to.checked_sub(from) {
        Some(1) => to + 1,
        None if from - to == 1 => to.checked_sub(1)?,
        _ => return None,
    };
    order.get(next).map(String::as_str)
}

fn stop(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    ws.read_ahead.0 = None;
    if cx.has_global::<Pcg>() {
        cx.global_mut::<Pcg>().0.stop_read_ahead();
    }
}

fn after(
    ws: &mut WingsWorkspace,
    rest: Duration,
    id: String,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) {
    ws.read_ahead.0 = Some(cx.spawn_in(window, async move |weak, cx| {
        cx.background_executor().timer(rest).await;
        let _ = weak.update_in(cx, |_, window, cx| {
            if window.is_visible()
                && window.is_window_active()
                && cx.has_global::<Pcg>()
                && let Some(wake) = WingsWorkspace::runtime_wake(cx)
            {
                let client = &mut cx.global_mut::<Pcg>().0;
                client.read_ahead(&id, move || wake.signal());
            }
        });
    }));
}

/// The pointer came to rest on a chat's row, or left it.
pub(crate) fn point_at(
    ws: &mut WingsWorkspace,
    id: Option<String>,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) {
    stop(ws, cx);
    if let Some(id) = id {
        after(ws, POINTER_REST, id, window, cx);
    }
}

/// Another chat is being opened.
pub(crate) fn opening(
    ws: &mut WingsWorkspace,
    id: &str,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) {
    stop(ws, cx);
    let order = crate::workspace_keys_extra::session_order(&ws.workspace.sidebar);
    let from = ws.workspace.active_session_id.as_deref();
    if let Some(next) = next_likely(&order, from.unwrap_or_default(), id) {
        after(ws, STEP_REST, next.to_owned(), window, cx);
    }
}

#[cfg(test)]
#[path = "read_ahead_tests.rs"]
mod tests;
