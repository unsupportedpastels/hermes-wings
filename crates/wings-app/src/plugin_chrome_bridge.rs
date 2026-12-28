//! Strict validation and [`ShellState`] projection for bounded plugin chrome
//! snapshots (`guest.pluginChromeSnapshot`) sent by the privileged primary
//! embedded Portal webview.

use gpui::Context;
use serde_json::{Map, Value};
use wings_icons::generated::Icon;
use wings_shell::model::ShellState;
use wings_shell::rail_order::NavPrefs;
use wings_shell::{
    MAX_PLUGIN_BADGE_CHARS, MAX_PLUGIN_CHROME_ITEMS, MAX_PLUGIN_ID_CHARS, MAX_PLUGIN_LABEL_CHARS,
    MAX_PLUGIN_TOOLTIP_CHARS, PluginNavItem, PluginStatusItem, PluginStatusSide,
    PluginTitlebarTool, sanitize_plugin_nav_items, sanitize_plugin_route,
    sanitize_plugin_status_items, sanitize_plugin_titlebar_tools,
};
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb};
use wings_webview::embed::bot_screen_page::is_valid_scope_id;
use wings_webview::embed::script::PORTAL_EMBED_BRIDGE_HANDLER;

use crate::live_bridge_helpers::{MAX_BRIDGE_PAYLOAD_BYTES, owned_host_op_target};
use crate::workspace::WingsWorkspace;

/// Maximum serialized byte size accepted for a `guest.pluginChromeSnapshot` message.
pub(crate) const MAX_PLUGIN_CHROME_PAYLOAD_BYTES: usize = 128 * 1024;
/// Maximum UTF-8 byte length accepted for a plugin icon identifier.
const MAX_PLUGIN_ICON_BYTES: usize = 128;
/// Rail rows one preference may name.
const MAX_NAV_PREF_IDS: usize = 64;
/// Wire message type tag for declarative plugin chrome snapshots.
const SNAPSHOT_MSG_TYPE: &str = "guest.pluginChromeSnapshot";

/// Validated, deduplicated, and bounded plugin chrome contribution buckets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SanitizedPluginChrome {
    pub(crate) nav_items: Vec<PluginNavItem>,
    pub(crate) titlebar_tools: Vec<PluginTitlebarTool>,
    pub(crate) status_items: Vec<PluginStatusItem>,
    pub(crate) nav_prefs: Vec<NavPrefs>,
}

fn is_trusted_handler(handler: &str) -> bool {
    handler == PORTAL_BRIDGE_HANDLER || handler == PORTAL_EMBED_BRIDGE_HANDLER
}

fn parse_scope_id(raw: Option<&Value>) -> Option<String> {
    let text = raw?.as_str()?;
    (is_valid_scope_id(text) && text.len() <= MAX_PLUGIN_ID_CHARS).then(|| text.to_owned())
}

fn parse_text(obj: &Map<String, Value>, key: &str, max_chars: usize) -> Option<String> {
    let raw = obj.get(key)?.as_str()?;
    let stripped: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    let bounded: String = stripped.trim().chars().take(max_chars).collect();
    let clean = bounded.trim_end();
    (!clean.is_empty()).then(|| clean.to_owned())
}

fn parse_icon(obj: &Map<String, Value>) -> Option<Icon> {
    let raw = obj.get("icon")?.as_str()?;
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PLUGIN_ICON_BYTES {
        return None;
    }
    Icon::from_name(trimmed)
}

fn parse_order(obj: &Map<String, Value>) -> i32 {
    obj.get("order").and_then(Value::as_i64).map_or(0, |n| {
        n.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    })
}

fn parse_bool(obj: &Map<String, Value>, key: &str) -> bool {
    obj.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn parse_ids(obj: &Map<String, Value>) -> Option<(String, String)> {
    let id = parse_scope_id(obj.get("id"))?;
    let plugin_raw = obj.get("pluginId").or_else(|| obj.get("plugin_id"));
    let plugin_id = parse_scope_id(plugin_raw)?;
    Some((id, plugin_id))
}

fn parse_nav_item(raw: &Value) -> Option<PluginNavItem> {
    let obj = raw.as_object()?;
    let (id, plugin_id) = parse_ids(obj)?;
    let label = parse_text(obj, "label", MAX_PLUGIN_LABEL_CHARS)?;
    let route = sanitize_plugin_route(obj.get("route")?.as_str()?)?;
    Some(PluginNavItem {
        id,
        plugin_id,
        label,
        icon: parse_icon(obj),
        route,
        order: parse_order(obj),
        badge: parse_text(obj, "badge", MAX_PLUGIN_BADGE_CHARS),
    })
}

fn parse_titlebar_tool(raw: &Value) -> Option<PluginTitlebarTool> {
    let obj = raw.as_object()?;
    let (id, plugin_id) = parse_ids(obj)?;
    let label = parse_text(obj, "label", MAX_PLUGIN_LABEL_CHARS)?;
    Some(PluginTitlebarTool {
        id,
        plugin_id,
        label,
        tooltip: parse_text(obj, "tooltip", MAX_PLUGIN_TOOLTIP_CHARS),
        icon: parse_icon(obj),
        order: parse_order(obj),
        active: parse_bool(obj, "active"),
    })
}

fn parse_status_side(obj: &Map<String, Value>) -> PluginStatusSide {
    match obj
        .get("side")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("left") => PluginStatusSide::Left,
        _ => PluginStatusSide::Right,
    }
}

fn parse_status_item(raw: &Value) -> Option<PluginStatusItem> {
    let obj = raw.as_object()?;
    let (id, plugin_id) = parse_ids(obj)?;
    let text = parse_text(obj, "text", MAX_PLUGIN_LABEL_CHARS)?;
    Some(PluginStatusItem {
        id,
        plugin_id,
        side: parse_status_side(obj),
        text,
        tooltip: parse_text(obj, "tooltip", MAX_PLUGIN_TOOLTIP_CHARS),
        icon: parse_icon(obj),
        order: parse_order(obj),
        clickable: parse_bool(obj, "clickable"),
    })
}

/// Parses, strictly validates, deduplicates, sorts, and caps all three plugin
/// chrome contribution buckets at [`wings_shell::MAX_PLUGIN_CHROME_ITEMS`].
pub(crate) fn sanitize_snapshot(
    nav_items: &[Value],
    titlebar_tools: &[Value],
    status_items: &[Value],
) -> SanitizedPluginChrome {
    let nav: Vec<_> = nav_items.iter().filter_map(parse_nav_item).collect();
    let tools: Vec<_> = titlebar_tools
        .iter()
        .filter_map(parse_titlebar_tool)
        .collect();
    let status: Vec<_> = status_items.iter().filter_map(parse_status_item).collect();
    SanitizedPluginChrome {
        nav_items: sanitize_plugin_nav_items(&nav),
        titlebar_tools: sanitize_plugin_titlebar_tools(&tools),
        status_items: sanitize_plugin_status_items(&status),
        nav_prefs: Vec::new(),
    }
}

/// Reads what plugins ask of the rail's order, in the order the page lists them.
pub(crate) fn nav_prefs(raw: &[Value]) -> Vec<NavPrefs> {
    let ids = |v: &Value| {
        let ids = v.as_array().into_iter().flatten().filter_map(Value::as_str);
        ids.filter(|id| id.len() <= 2 * MAX_PLUGIN_ID_CHARS)
            .take(MAX_NAV_PREF_IDS)
            .map(str::to_owned)
            .collect()
    };
    let prefs = raw.iter().map(|v| NavPrefs {
        hide: ids(&v["hide"]),
        order: ids(&v["first"]),
    });
    prefs.take(MAX_PLUGIN_CHROME_ITEMS).collect()
}

/// Replaces projected plugin chrome slices on `shell`, returning `true` when
/// any bucket changed.
pub(crate) fn apply_snapshot(shell: &mut ShellState, next: SanitizedPluginChrome) -> bool {
    let changed = shell.plugin_nav_items != next.nav_items
        || shell.plugin_titlebar_tools != next.titlebar_tools
        || shell.status_bar.plugin_status_items != next.status_items
        || shell.nav_prefs != next.nav_prefs;
    if changed {
        shell.plugin_nav_items = next.nav_items;
        shell.plugin_titlebar_tools = next.titlebar_tools;
        shell.status_bar.plugin_status_items = next.status_items;
        shell.nav_prefs = next.nav_prefs;
    }
    changed
}

/// Clears all projected plugin chrome items (on disconnect or connection switch).
pub(crate) fn clear(shell: &mut ShellState) {
    shell.plugin_nav_items.clear();
    shell.nav_prefs.clear();
    shell.plugin_titlebar_tools.clear();
    shell.status_bar.plugin_status_items.clear();
}

/// Intercepts `guest.pluginChromeSnapshot` before generic bridge dispatch.
///
/// Returns `None` for unrelated messages or untrusted handlers (letting the
/// caller's existing dispatch reject them). Returns `Some(None)` when a
/// snapshot is blocked (oversized, not from the live owned primary Portal
/// webview slot, or suppressed under a `state_preset`), and `Some(Some(msg))`
/// when accepted and projected onto `ws.shell`.
pub(crate) fn try_handle_bridge(
    ws: &mut WingsWorkspace,
    handler: &str,
    payload: &str,
    cx: &mut Context<WingsWorkspace>,
) -> Option<Option<PortalBridgeFromWeb>> {
    if is_trusted_handler(handler)
        && let Some(answered) = crate::plugin_host::answer_settings_loader(ws, payload, cx)
    {
        return Some(Some(answered));
    }
    if !is_trusted_handler(handler)
        || !payload.contains(SNAPSHOT_MSG_TYPE)
        || payload.len() > MAX_BRIDGE_PAYLOAD_BYTES
    {
        return None;
    }
    let msg: PortalBridgeFromWeb = serde_json::from_str(payload).ok()?;
    let PortalBridgeFromWeb::PluginChromeSnapshot {
        nav_items,
        titlebar_tools,
        status_items,
    } = &msg
    else {
        return None;
    };
    if payload.len() > MAX_PLUGIN_CHROME_PAYLOAD_BYTES
        || owned_host_op_target(&ws.secondary, cx).is_none()
        || ws.options.state_preset.is_some()
        || crate::plugin_host::get(cx).is_some_and(|h| h.answers_settings())
    {
        return Some(None);
    }
    let next = sanitize_snapshot(nav_items, titlebar_tools, status_items);
    if apply_snapshot(&mut ws.shell, next) {
        cx.notify();
    }
    Some(Some(msg))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{App, BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
    use serde_json::{Value, json};
    use tokio::sync::mpsc::unbounded_channel;
    use wings_icons::generated::Icon;
    use wings_protocol::core::{Client, Phase};
    use wings_shell::{MAX_PLUGIN_CHROME_ITEMS, PluginStatusSide};
    use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb};
    use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

    use super::{MAX_PLUGIN_CHROME_PAYLOAD_BYTES, SNAPSHOT_MSG_TYPE, sanitize_snapshot};
    use crate::globals::{ProtocolClientGlobal, WebViewHostGlobal, register_globals};
    use crate::live_client::direct_conn;
    use crate::workspace::WingsWorkspace;
    use crate::{RuntimeOptions, install_test_guards};

    fn fixture_win(cx: &mut TestAppContext, preset: Option<&str>) -> WindowHandle<WingsWorkspace> {
        install_test_guards();
        let opts = RuntimeOptions {
            fixture_mode: true,
            state_preset: preset.map(str::to_owned),
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx))
    }

    fn mount_primary(ws: &mut WingsWorkspace, surface: SecondarySurface, cx: &mut App) {
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        let handle = cx
            .update_global::<WebViewHostGlobal, _>(|g, _| {
                g.test_host_mut()
                    .ensure_surface_with(surface, || Ok((Box::new(rec), None)))
            })
            .unwrap();
        ws.secondary.slot_handle = Some(handle);
    }

    fn snapshot_payload(payload: Value) -> String {
        json!({ "v": 1, "kind": "evt", "type": SNAPSHOT_MSG_TYPE, "payload": payload }).to_string()
    }

    #[test]
    fn sanitize_caps_at_32_dedups_and_rejects_unsafe_entries() {
        let mut nav: Vec<Value> = (0..45)
            .map(|i| {
                json!({
                    "id": format!("item-{i:02}"),
                    "pluginId": "kanban",
                    "label": format!("Row {i}"),
                    "route": format!("/plugins/kanban/{i}"),
                    "order": i,
                })
            })
            .collect();
        nav.extend([
            json!({ "id": "item-00", "pluginId": "kanban", "label": "Dup", "route": "/dup", "order": 0 }),
            json!({ "id": "item-00", "pluginId": "other", "label": "Other", "route": "/other", "order": -5 }),
            json!({ "id": "js", "pluginId": "kanban", "label": "JS", "route": "javascript:alert(1)" }),
            json!({ "id": "http", "pluginId": "kanban", "label": "HTTP", "route": "http://example.test/x" }),
            json!({ "id": "proto", "pluginId": "kanban", "label": "P", "route": "//evil.com/x" }),
            json!({ "id": "trav", "pluginId": "kanban", "label": "T", "route": "/../x" }),
            json!({ "id": "pct", "pluginId": "kanban", "label": "E", "route": "/plugins/%2e%2e/x" }),
            json!({ "id": "ctrl-r", "pluginId": "kanban", "label": "C", "route": "/ok\n" }),
            json!({ "id": "bad:id", "pluginId": "kanban", "label": "B", "route": "/ok" }),
            json!({ "id": "bad\nid", "pluginId": "kanban", "label": "B", "route": "/ok" }),
            json!({ "id": "ok", "pluginId": "../p", "label": "B", "route": "/ok" }),
            json!({ "id": "a".repeat(65), "pluginId": "kanban", "label": "B", "route": "/ok" }),
            json!({ "id": "empty-lbl", "pluginId": "kanban", "label": "\x00\x1b\n ", "route": "/ok" }),
            json!({ "id": "ctrl-lbl", "pluginId": "kanban", "label": "K\x07an\nban", "route": "/plugins/kanban?tab=1", "icon": "blocks", "badge": "9\x00", "order": -10 }),
        ]);

        let tools = vec![
            json!({ "id": "t1", "pluginId": "radio", "label": "Pl\x07ay", "tooltip": "Tip\n1", "icon": "headphone", "order": 1, "active": true }),
            json!({ "id": "t1", "pluginId": "radio", "label": "Dup", "order": 1 }),
            json!({ "id": "t2", "pluginId": "radio", "label": "UnknownIcon", "icon": "no-such-icon" }),
            json!({ "id": "t3", "pluginId": "bad/plugin", "label": "Drop" }),
        ];
        let statuses = vec![
            json!({ "id": "s1", "plugin_id": "radio", "side": "left", "text": "Li\x1bve", "tooltip": "Now", "icon": "headphone", "order": 3, "clickable": true }),
            json!({ "id": "s1", "pluginId": "radio", "side": "right", "text": "Dup", "order": 3 }),
            json!({ "id": "s2", "pluginId": "radio", "text": "DefaultRight" }),
            json!({ "id": "s3", "pluginId": "radio", "text": 42 }),
        ];

        let out = sanitize_snapshot(&nav, &tools, &statuses);
        assert_eq!(out.nav_items.len(), MAX_PLUGIN_CHROME_ITEMS);
        assert_eq!(out.nav_items[0].id, "ctrl-lbl");
        assert_eq!(out.nav_items[0].label, "Kanban");
        assert_eq!(out.nav_items[0].icon, Some(Icon::Blocks));
        assert_eq!(out.nav_items[0].badge.as_deref(), Some("9"));
        assert_eq!(out.nav_items[1].plugin_id, "other");
        assert_eq!(
            out.nav_items
                .iter()
                .filter(|i| i.plugin_id == "kanban" && i.id == "item-00")
                .count(),
            1
        );
        assert!(out.nav_items.iter().all(|i| i.route.starts_with('/')
            && !i.route.contains("..")
            && !i.route.contains("//")
            && !i.label.chars().any(char::is_control)));

        assert_eq!(out.titlebar_tools.len(), 2);
        assert_eq!(out.titlebar_tools[0].id, "t2");
        assert_eq!(out.titlebar_tools[0].icon, None);
        assert_eq!(out.titlebar_tools[1].label, "Play");
        assert_eq!(out.titlebar_tools[1].tooltip.as_deref(), Some("Tip1"));
        assert_eq!(out.titlebar_tools[1].icon, Some(Icon::Headphone));
        assert!(out.titlebar_tools[1].active);

        assert_eq!(out.status_items.len(), 2);
        assert_eq!(out.status_items[0].id, "s2");
        assert_eq!(out.status_items[0].side, PluginStatusSide::Right);
        assert_eq!(out.status_items[1].id, "s1");
        assert_eq!(out.status_items[1].side, PluginStatusSide::Left);
        assert_eq!(out.status_items[1].text, "Live");
        assert!(out.status_items[1].clickable);
    }

    #[gpui::test]
    fn bridge_projects_into_shell_notifies_and_enforces_sender_and_preset(cx: &mut TestAppContext) {
        let win = fixture_win(cx, None);
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let notifies = Rc::new(Cell::new(0usize));
        let n_cb = Rc::clone(&notifies);
        let _sub = win
            .update(&mut vcx, |_, _, cx| {
                let entity = cx.entity();
                cx.observe(&entity, move |_, _, _| n_cb.set(n_cb.get() + 1))
            })
            .unwrap();

        let raw = snapshot_payload(json!({
            "navItems": [{ "id": "board", "pluginId": "kanban", "label": "Board", "route": "/kanban", "icon": "blocks" }],
            "titlebarTools": [{ "id": "play", "pluginId": "radio", "label": "Radio", "active": true }],
            "statusItems": [{ "id": "now", "pluginId": "radio", "text": "On air", "side": "left", "clickable": true }]
        }));

        win.update(&mut vcx, |ws, w, cx| {
            // Rejected before the primary Portal webview slot is mounted.
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx)
                    .is_none()
            );
            assert!(ws.shell.plugin_nav_items.is_empty());

            // Rejected from an untrusted handler even after mounting.
            mount_primary(ws, SecondarySurface::Plugins, cx);
            assert!(ws.process_bridge_message("evilBridge", &raw, w, cx).is_none());
            assert!(ws.shell.plugin_nav_items.is_empty());

            // Rejected when a stale slot generation does not match current_handle().
            let stale = ws.secondary.slot_handle;
            mount_primary(ws, SecondarySurface::Settings, cx);
            let live = ws.secondary.slot_handle;
            ws.secondary.slot_handle = stale;
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx)
                    .is_none()
            );
            ws.secondary.slot_handle = live;

            // Oversized snapshot rejected.
            let huge = snapshot_payload(json!({
                "navItems": [{ "id": "x", "pluginId": "p", "label": "a".repeat(MAX_PLUGIN_CHROME_PAYLOAD_BYTES), "route": "/x" }]
            }));
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &huge, w, cx)
                    .is_none()
            );

            // Non-snapshot message containing the type tag is still delivered normally.
            let note = json!({
                "type": "guest.notify",
                "payload": { "id": "n-1", "title": SNAPSHOT_MSG_TYPE, "body": "ok" }
            })
            .to_string();
            assert!(matches!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &note, w, cx),
                Some(PortalBridgeFromWeb::Notify { .. })
            ));

            // Accepted from live owned primary slot and notifies once.
            notifies.set(0);
            assert!(matches!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx),
                Some(PortalBridgeFromWeb::PluginChromeSnapshot { .. })
            ));
            assert_eq!(ws.shell.plugin_nav_items.len(), 1);
            assert_eq!(ws.shell.plugin_titlebar_tools.len(), 1);
            assert_eq!(ws.shell.status_bar.plugin_status_items.len(), 1);
        })
        .unwrap();
        assert_eq!(notifies.get(), 1);

        // Identical snapshot does not trigger a redundant notify.
        win.update(&mut vcx, |ws, w, cx| {
            assert!(matches!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx),
                Some(PortalBridgeFromWeb::PluginChromeSnapshot { .. })
            ));
        })
        .unwrap();
        assert_eq!(notifies.get(), 1);

        // Skipped under an active state_preset.
        let preset_win = fixture_win(cx, Some("shell-idle-dark-1440"));
        preset_win
            .update(cx, |ws, w, cx| {
                mount_primary(ws, SecondarySurface::Plugins, cx);
                assert!(
                    ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx)
                        .is_none()
                );
                assert!(ws.shell.plugin_nav_items.is_empty());
                assert!(ws.shell.plugin_titlebar_tools.is_empty());
                assert!(ws.shell.status_bar.plugin_status_items.is_empty());
            })
            .unwrap();
    }

    #[gpui::test]
    fn live_client_preserves_across_sync_and_clears_on_disconnect_and_switch(
        cx: &mut TestAppContext,
    ) {
        install_test_guards();
        let ((tx, _rx), opts) = (unbounded_channel(), RuntimeOptions::default());
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            cx.set_global(ProtocolClientGlobal(client));
        });
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let raw = snapshot_payload(json!({
            "navItems": [{ "id": "board", "pluginId": "kanban", "label": "Board", "route": "/kanban" }],
            "titlebarTools": [{ "id": "play", "pluginId": "radio", "label": "Radio" }],
            "statusItems": [{ "id": "now", "pluginId": "radio", "text": "On air" }]
        }));

        win.update(cx, |ws, w, cx| {
            mount_primary(ws, SecondarySurface::Plugins, cx);
            ws.live.last_phase = Some(Phase::Online);
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx)
                    .is_some()
            );
            // Preserved across live status-bar seeding and sync while online.
            let bar = ws.seed_live_status_bar(&cx.global::<ProtocolClientGlobal>().0);
            assert_eq!(bar.plugin_status_items.len(), 1);
            ws.sync_from_client(w, cx);
            assert_eq!(ws.shell.plugin_nav_items.len(), 1);
            assert_eq!(ws.shell.plugin_titlebar_tools.len(), 1);
            assert_eq!(ws.shell.status_bar.plugin_status_items.len(), 1);

            // Cleared on disconnect transition (Online -> Lost).
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Lost);
            ws.sync_from_client(w, cx);
            assert!(ws.shell.plugin_nav_items.is_empty());
            assert!(ws.shell.plugin_titlebar_tools.is_empty());
            assert!(ws.shell.status_bar.plugin_status_items.is_empty());

            // Re-populate, then verify cleared on connection switch.
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx)
                    .is_some()
            );
            assert_eq!(ws.shell.plugin_nav_items.len(), 1);
            ws.connect_connection(
                direct_conn("http://127.0.0.1:8788".into(), String::new()),
                w,
                cx,
            );
            assert!(ws.shell.plugin_nav_items.is_empty());
            assert!(ws.shell.plugin_titlebar_tools.is_empty());
            assert!(ws.shell.status_bar.plugin_status_items.is_empty());
        })
        .unwrap();
    }
}
