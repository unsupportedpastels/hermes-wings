//! Publish write-slot changes independently of client refreshes and window focus.
use super::*;
use crate::live_client::sync::{ConnKey, conn_key};
use wings_protocol::sidebar_model::normalize_pin_connection_id;

fn visit(cx: &mut App, mut apply: impl FnMut(&mut WingsWorkspace, &mut C<'_>)) {
    for handle in cx.windows() {
        if let Some(win) = handle.downcast::<WingsWorkspace>() {
            let _ = win.update(cx, |ws, _, cx| apply(ws, cx));
        }
    }
}

fn same_machine(ws: &WingsWorkspace, owner: &PinOwner) -> bool {
    let ids = &ws.workspace.sidebar.row_actions.connection_install_ids;
    let home = normalize_pin_connection_id(Some(&ws.workspace.connection_id));
    let route = normalize_pin_connection_id(owner.connection_id.as_deref());
    home == route || ids.get(home).is_some_and(|id| ids.get(route) == Some(id))
}

pub(super) fn started(ws: &WingsWorkspace, write: &Write, cx: &mut C<'_>) -> Option<ConnKey> {
    let scope = conn_key(ws, cx);
    let source = scope.clone();
    let (key, owner) = (write.key.clone(), write.owner.clone());
    // The source window may still be borrowed by the action or projection.
    cx.defer(move |cx| {
        if !cx.global::<PinSync>().in_flight.contains(&key) {
            return;
        }
        visit(cx, |ws, cx| {
            if ws.connection_mode != ConnectionMode::Connected
                || !same_machine(ws, &owner)
                || conn_key(ws, cx) != source
            {
                return;
            }
            let keys = &mut ws.workspace.sidebar.row_actions.pending_pin_keys;
            if keys.insert(key.clone()) {
                cx.notify();
            }
        });
    });
    scope
}

pub(super) fn finished(
    origin: EntityId,
    scope: Option<&ConnKey>,
    write: &Write,
    value: Option<bool>,
    cx: &mut App,
) {
    visit(cx, |ws, cx| {
        // Release a previously mirrored slot even after a route change or origin close.
        let keys = &mut ws.workspace.sidebar.row_actions.pending_pin_keys;
        if keys.remove(&write.key) {
            cx.notify();
        }
        let Some(value) = value else { return };
        let profile = &write.owner.profile;
        if cx.entity_id() == origin
            || ws.connection_mode != ConnectionMode::Connected
            || !same_machine(ws, &write.owner)
            || conn_key(ws, cx).as_ref() != scope
            || lp::cached_pinned_for(&ws.live.cached_pinned, profile)
                .is_none_or(|pins| pins.contains(&write.id) == value)
        {
            return;
        }
        let act = &ws.workspace.active_profile;
        lp::apply_cached_pin_value(&mut ws.live, act, profile, &write.id, value);
        project_client_guarded(ws, cx);
        cx.notify();
    });
}
