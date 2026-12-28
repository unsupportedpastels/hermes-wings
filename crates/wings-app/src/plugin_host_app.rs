//! `host.settings`, `host.sessions` and `host.agents`: small doors onto state the app already has.
//! Nothing here downloads anything.

use gpui::Window;
use serde_json::{Map, Value, json};
use wings_sidebar::filter::order;
use wings_sidebar::model::SidebarAction;
use wings_sidebar::state::session_colors::SessionColor;

use super::calls::{log, text};
use crate::live_bridge::os_denied;
use crate::prefs::prefs_aux::prefs_shared::apply_guest_shared_and_status_prefs_at;
use crate::prefs::{SharedUiPrefs, load_shared_ui_prefs};
use crate::workspace::WingsWorkspace;
use crate::workspace::prefs_hydrate::{self, PINNED_ORDER_KEY, SESSION_ORDER_KEY};

type Cx<'a> = super::Cx<'a>;

/// What a plugin calls each setting, and where Desktop keeps it.
const SETTINGS: [(&str, &str); 7] = [
    ("backdrop.v1", "hermes.desktop.backdrop.v1"),
    ("chatTextScale", "hermes.desktop.chat-text-scale.v1"),
    (
        "composerPopout.gesturesEnabled",
        "hermes.desktop.composerPopout.gesturesEnabled",
    ),
    ("intro-splash.v1", "hermes.desktop.intro-splash.v1"),
    (
        "reasoning.collapsedByDefault",
        "hermes.desktop.reasoning.collapsedByDefault",
    ),
    ("sessionListDensity", "hermes.desktop.sessionListDensity"),
    ("tabStripDefault", "hermes.desktop.tabStripDefault"),
];
const MAX_VALUE_CHARS: usize = 32;
/// Keeps the saved order within one preference.
const MAX_ORDER: usize = 200;

/// The saved settings, read once when the document starts.
pub(super) fn saved_settings() -> SharedUiPrefs {
    if os_denied() {
        return SharedUiPrefs::new();
    }
    let mut all = load_shared_ui_prefs();
    all.retain(|key, _| SETTINGS.iter().any(|(_, known)| known == key));
    all
}

/// The settings as they are now, by the plugin's names. Unset ones are missing.
pub(super) fn settings(ws: &WingsWorkspace, saved: &SharedUiPrefs) -> Value {
    let mut all = saved.clone();
    ws.secondary.shared_prefs.apply_to_prefs(&mut all);
    let named = SETTINGS
        .iter()
        .filter_map(|(name, key)| Some(((*name).to_owned(), json!(all.get(*key)?))));
    Value::Object(named.collect())
}

/// Saves preferences and applies them, exactly like a change on the settings page.
fn write(ws: &mut WingsWorkspace, values: &Map<String, Value>, cx: &mut Cx<'_>) {
    apply_guest_shared_and_status_prefs_at(ws, values, None, cx);
    prefs_hydrate::apply_live_shared_pref_to_workspace(ws, values, cx);
    cx.notify();
}

pub(super) fn set_setting(
    ws: &mut WingsWorkspace,
    p: &Value,
    cx: &mut Cx<'_>,
) -> Result<Value, String> {
    let known = SETTINGS.iter().find(|(name, _)| *name == text(p, "key"));
    let (_, key) = known.ok_or("Unsupported desktop setting")?;
    let value = &p["value"];
    let short = |raw: &str| raw.chars().count() <= MAX_VALUE_CHARS;
    if !value.is_null() && !value.as_str().is_some_and(short) {
        return Err("Invalid value for desktop setting".to_owned());
    }
    write(
        ws,
        &Map::from_iter([((*key).to_owned(), value.clone())]),
        cx,
    );
    Ok(Value::Null)
}

/// The agents the app already lists, limited to the gateway this window uses.
pub(super) fn agents(ws: &WingsWorkspace) -> Value {
    let connection = &ws.workspace.connection_id;
    let here = |row: &Value| {
        let named = row["connectionId"].as_str().filter(|id| !id.is_empty());
        named.is_none_or(|id| id == connection)
    };
    let roster = ws.secondary.upstream().get_roster_snapshot();
    let mut roster = roster.unwrap_or_else(|| json!({ "agents": [], "sources": [] }));
    for part in ["agents", "sources"] {
        if let Some(rows) = roster[part].as_array_mut() {
            rows.retain(here);
        }
    }
    roster["primaryConnectionId"] = json!(connection);
    roster
}

fn ids(p: &Value) -> Vec<String> {
    let all = p["ids"].as_array().into_iter().flatten();
    let all = all.filter_map(Value::as_str).filter(|id| !id.is_empty());
    all.take(MAX_ORDER).map(str::to_owned).collect()
}

fn save_order(ws: &mut WingsWorkspace, key: &str, order: &[String], cx: &mut Cx<'_>) {
    let value = (!order.is_empty()).then(|| json!(order).to_string());
    write(ws, &Map::from_iter([(key.to_owned(), json!(value))]), cx);
}

/// Pins, colors and orders chats of the active gateway.
pub(super) fn session(ws: &mut WingsWorkspace, p: &Value, window: &mut Window, cx: &mut Cx<'_>) {
    let id = text(p, "sessionId").trim().to_owned();
    let what = text(p, "do");
    match what {
        "reorder" => return save_order(ws, SESSION_ORDER_KEY, &ids(p), cx),
        "reorderPinned" => {
            let sidebar = &ws.workspace.sidebar;
            let next = order::swap_pinned(&sidebar.pinned, &sidebar.filter.pinned_order, &ids(p));
            return save_order(ws, PINNED_ORDER_KEY, &next, cx);
        }
        _ if id.is_empty() => return,
        _ => {}
    }
    if what == "pin" {
        let pinned = p["pinned"].as_bool().unwrap_or(true);
        let (profile, _) = ws.resolve_move_target(&id, None);
        if pinned && let Some(index) = p["index"].as_u64() {
            let sidebar = &ws.workspace.sidebar;
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            let order = &sidebar.filter.pinned_order;
            let next = order::insert_pinned(&sidebar.pinned, order, &id, index);
            save_order(ws, PINNED_ORDER_KEY, &next, cx);
        }
        ws.set_pin(&profile, &id, pinned, window, cx);
    } else if what == "color" {
        let color = p["color"].as_str();
        let known = color.and_then(SessionColor::from_id);
        if color.is_some() && known.is_none() {
            return log("host.sessions.setColor takes only the app's own colors", cx);
        }
        let action = SidebarAction::SetSessionColor {
            session_id: id,
            color: known,
        };
        ws.handle_sidebar_action(action, window, cx);
    }
}

#[cfg(test)]
#[path = "plugin_host_app_tests.rs"]
mod tests;
