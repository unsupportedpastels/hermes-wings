//! Settings pages of plugins.
//!
//! The settings page lists them, but only the document draws them: a plugin runs once, so whatever
//! it does on its page also counts for messages. Opening one leads to the full page, and leaving
//! that leads back to the settings.

use gpui::{Context, Window};
use serde_json::{Value, json};
use wings_webview::bridge::PortalBridgeFromWeb;

use super::{get, page, with};
use crate::live_bridge_helpers::owned_host_op_target;
use crate::workspace::WingsWorkspace;

const LIST_ROUTE: &str = "/settings?tab=plugins&plugin=";
const LIST_PATH: &str = "/settings";
/// In the address of the button that opens a page again after coming back from it.
const AGAIN: &str = "again";

/// A settings page as its plugin registered it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SettingsPage {
    pub(super) plugin: String,
    id: String,
    pub(super) title: String,
    icon: Option<String>,
    order: i64,
    /// Id and title of each page below it.
    children: Vec<(String, String)>,
}

impl SettingsPage {
    pub(super) fn parse(raw: &Value) -> Option<Self> {
        let text = |v: &Value, key: &str| v[key].as_str().map(str::to_owned);
        let child = |v: &Value| Some((text(v, "id")?, text(v, "title")?));
        let children = raw["children"].as_array().into_iter().flatten();
        Some(Self {
            plugin: text(raw, "pluginId")?,
            id: text(raw, "id")?,
            title: text(raw, "label")?,
            icon: text(raw, "icon"),
            order: raw["order"].as_f64().unwrap_or(0.0) as i64,
            children: children.filter_map(child).collect(),
        })
    }

    pub(super) fn to_json(&self) -> Value {
        let child = |(id, title): &(String, String)| json!({ "id": id, "title": title });
        json!({
            "pluginId": self.plugin,
            "id": self.id,
            "label": self.title,
            "icon": self.icon,
            "order": self.order,
            "children": self.children.iter().map(child).collect::<Vec<_>>(),
        })
    }

    /// Names the page among those of every plugin, as in the address of the settings page.
    pub(super) fn key(&self) -> String {
        format!("{}:{}", self.plugin, self.id)
    }
}

/// Code for a stand-in that lists `pages`. What it draws is only seen after coming back.
pub(super) fn stand_in(pages: &[&SettingsPage]) -> String {
    let rows: Vec<_> = pages.iter().map(|p| p.to_json()).collect();
    format!(
        "for (const p of {}) {{ \
           const draw = child => () => createElement('button', {{ \
             className: 'm-6 rounded border border-(--ui-stroke-tertiary) px-3 py-1.5 text-sm', type: 'button', \
             onClick() {{ \
               const q = new URLSearchParams({{ tab: 'plugins', plugin: p.pluginId + ':' + p.id, ...(child ? {{ ppage: child.id }} : {{}}), {AGAIN}: Date.now() }}); \
               location.hash = '#{LIST_PATH}?' + q \
             }} }}, 'Open ' + (child ? child.title : p.label)); \
           ctx.registerSettingsPage?.({{ id: p.id, title: p.label, icon: p.icon ?? undefined, order: p.order, render: draw(), \
             children: p.children.map(c => ({{ ...c, render: draw(c) }})) }}) }}",
        Value::from(rows)
    )
}

/// Writes `raw` the way browsers write it into an address.
fn encode(raw: &str) -> String {
    let byte = |b: u8| match b {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
            char::from(b).to_string()
        }
        b' ' => "+".to_owned(),
        _ => format!("%{b:02X}"),
    };
    raw.bytes().map(byte).collect()
}

/// Follows the settings page to a plugin's own page.
pub(crate) fn follow(
    ws: &WingsWorkspace,
    payload: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !payload.contains("guest.routeChanged") || !get(cx).is_some_and(|h| h.answers_settings()) {
        return;
    }
    let Ok(PortalBridgeFromWeb::RouteChanged { path, search, .. }) = serde_json::from_str(payload)
    else {
        return;
    };
    if owned_host_op_target(&ws.secondary, cx).is_none() {
        return;
    }
    let back_from = with(cx, |host| host.back_from.take());
    let query: Vec<_> = search
        .trim_start_matches('?')
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .collect();
    let value = |name: &str| query.iter().find(|(key, _)| *key == name).map(|(_, v)| *v);
    let (LIST_PATH, Some("plugins"), Some(plugin)) = (path.as_str(), value("tab"), value("plugin"))
    else {
        return;
    };
    let pages = get(cx).into_iter().flat_map(|h| &h.contributions.settings);
    let named = |p: &&SettingsPage| encode(&p.key()) == plugin || encode(&p.plugin) == plugin;
    let Some(page) = pages.into_iter().find(named).cloned() else {
        return;
    };
    let key = page.key();
    if back_from.as_ref() == Some(&key) && value(AGAIN).is_none() {
        return;
    }
    let child = page
        .children
        .iter()
        .find(|(id, _)| Some(encode(id).as_str()) == value("ppage"))
        .map(|(id, _)| id.clone());
    // The settings page still handles this message, so leave it afterwards.
    cx.defer_in(window, move |ws, window, cx| {
        let open = page::Settings {
            key,
            child,
            listed: true,
        };
        page::open_settings(ws, open, window, cx);
    });
}

/// Returns to the settings page a plugin's page was opened from.
pub(super) fn back(
    ws: &mut WingsWorkspace,
    key: String,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let route = format!("{LIST_ROUTE}{}", encode(&key));
    with(cx, |host| host.back_from = Some(key));
    ws.open_settings_route(&route, window, cx);
}

#[cfg(test)]
pub(super) fn titled(plugin: &str, title: &str) -> SettingsPage {
    let raw = json!({ "pluginId": plugin, "id": "page", "label": title, "order": 2, "icon": "cloud",
        "children": [{ "id": "more", "title": "More" }] });
    SettingsPage::parse(&raw).expect("page")
}

#[cfg(test)]
#[path = "plugin_host_settings_tests.rs"]
pub(super) mod tests;
