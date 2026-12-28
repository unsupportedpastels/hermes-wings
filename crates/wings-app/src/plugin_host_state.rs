//! What plugins can read about the app: `host.state`, and the theme.

use gpui::App;
use serde_json::{Map, Value, json};
use wings_protocol::core::Phase;
use wings_tokens::generated::colors;
use wings_ui::PortalAccent;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::secondary_fallback::{emitted_skin, format_rgba_hex, resolve_theme_with_skin};
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_mutations::norm_profile;

fn gateway(phase: Phase) -> &'static str {
    match phase {
        Phase::Setup => "idle",
        Phase::Connecting => "connecting",
        Phase::Online => "open",
        Phase::Lost => "closed",
    }
}

fn id(raw: &str) -> Value {
    if raw.is_empty() {
        Value::Null
    } else {
        json!(raw)
    }
}

/// The current values of every `host.state` atom Wings can fill.
pub(super) fn snapshot(ws: &WingsWorkspace, cx: &App) -> Value {
    let connection = &ws.workspace.connection_id;
    let profile = norm_profile(&ws.workspace.active_profile);
    let mut state = json!({
        "connectionId": id(connection),
        "profile": profile,
        "gatewayProfile": profile,
        "overviewOpen": ws.shell.overview_open,
        "gateway": "idle",
        "mode": crate::live_client::gateway_bridge_mode(ws.gateway_url.as_deref()),
    });
    if let Some(host) = super::get(cx) {
        state["settings"] = super::app::settings(ws, &host.settings);
    }
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return state;
    };
    let mut busy = Map::new();
    for tab in client.tabs.iter().filter(|t| !t.chat.id.is_empty()) {
        busy.insert(tab.chat.id.clone(), json!(tab.chat.busy));
    }
    state["busyBySession"] = Value::Object(busy);
    let Some(tab) = displayed_tab(client, displayed_view_id(ws)) else {
        return state;
    };
    let chat = &tab.chat;
    state["gateway"] = json!(gateway(client.phase_for(tab)));
    state["activeSessionId"] = id(&chat.id);
    state["focusedSessionId"] = id(&chat.id);
    state["focusedStoredSessionId"] = id(&chat.stored);
    state["busy"] = json!(chat.busy);
    // Busy, and nothing of the reply has arrived yet.
    state["awaitingResponse"] = json!(chat.busy && chat.stream.is_none());
    state["cwd"] = json!(chat.cwd.as_deref().unwrap_or_default());
    state["model"] = json!(chat.model.model);
    state["focusedUsage"] = json!(client.usage_for(tab.view_id));
    state
}

/// What the document needs to paint like the app: mode, skin, and an accent the user chose.
pub(super) fn theme(ws: &WingsWorkspace) -> Value {
    let theme = resolve_theme_with_skin(ws.theme, &ws.skin);
    let brand = theme.accent_rgba("portal-surface-brand", colors::PORTAL_SURFACE_BRAND);
    let chosen = theme.accent != PortalAccent::Blue;
    json!({
        "resolvedMode": if theme.mode.is_dark() { "dark" } else { "light" },
        "skin": emitted_skin(theme, &ws.skin),
        "accentColor": chosen.then(|| format_rgba_hex(brand)),
    })
}
