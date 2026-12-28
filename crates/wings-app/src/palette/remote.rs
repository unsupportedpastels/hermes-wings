//! Rows only the server knows: the agent's MCP servers, its plugins and its keys.
//!
//! They are read once something is typed, the only time they are listed, and at most once a
//! minute. Opening the palette alone asks for nothing.

use std::time::{Duration, Instant};

use gpui::{AppContext, Task};
use serde_json::{Value, json};
use wings_icons::generated::Icon;
use wings_protocol::http_proxy::HttpProxyClient;

use super::rows::{on_page, row};
use super::*;
use crate::live_client::sync::rest_client;
use crate::live_rest::{percent_encode, proxy_get};
use crate::workspace::ConnectionMode;
use crate::workspace_mutations::norm_profile;

/// Desktop's `staleTime` of the same lists.
const FRESH: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Remote {
    /// The agent and connection the lists belong to.
    scope: Option<(String, u64)>,
    read_at: Option<Instant>,
    lists: Lists,
    task: Option<Task<()>>,
    plugins: Vec<Plugin>,
    plugins_task: Option<Task<()>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Lists {
    servers: Vec<String>,
    keys: Vec<Key>,
}

/// A key's place in Settings. Its value is never kept.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    name: String,
    label: String,
    view: &'static str,
    description: String,
    words: Vec<String>,
}

/// A plugin of the agent, as the Plugins page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Plugin {
    name: String,
    /// What the page knows it by.
    key: String,
    description: String,
}

fn scope(ws: &Ws) -> (String, u64) {
    let agent = norm_profile(&ws.workspace.active_profile).to_owned();
    (agent, ws.live.connection_generation)
}

/// Reads the lists when a search could show them and they are not at hand.
pub(super) fn want(ws: &mut Ws, cx: &mut Cx<'_>) {
    let typed = !ws.shell.command_query.trim().is_empty();
    if typed && ws.connection_mode == ConnectionMode::Connected {
        want_with(ws, rest_client(ws), cx);
    }
}

fn want_with(ws: &mut Ws, http: Option<HttpProxyClient>, cx: &mut Cx<'_>) {
    let now = scope(ws);
    let remote = &mut ws.palette.remote;
    if remote.scope.as_ref() != Some(&now) {
        *remote = Remote {
            scope: Some(now.clone()),
            ..Remote::default()
        };
    }
    if remote.task.is_some() || remote.read_at.is_some_and(|at| at.elapsed() < FRESH) {
        return;
    }
    let Some(http) = http else { return };
    let agent = now.0.clone();
    want_plugins(ws, now.clone(), cx);
    let remote = &mut ws.palette.remote;
    let read = cx.background_spawn(async move { read(&http, &agent) });
    remote.task = Some(cx.spawn(async move |weak, cx| {
        let lists = read.await;
        let _ = weak.update(cx, |ws, cx| {
            if scope(ws) != now {
                return;
            }
            let remote = &mut ws.palette.remote;
            (remote.task, remote.read_at) = (None, Some(Instant::now()));
            // A failed read keeps what was known.
            let old = remote.lists.clone();
            let (servers, keys) = lists;
            remote.lists = Lists {
                servers: servers.unwrap_or(old.servers.clone()),
                keys: keys.unwrap_or(old.keys.clone()),
            };
            if remote.lists != old && ws.shell.command_palette_open {
                rebuild_in_place(ws, cx);
            }
        });
    }));
}

fn want_plugins(ws: &mut Ws, now: (String, u64), cx: &mut Cx<'_>) {
    if !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let reply = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let params = json!({"action": "list", "profile": now.0});
        g.0.agent_rpc(Some(&now.0), "plugins.manage", params)
    });
    ws.palette.remote.plugins_task = Some(cx.spawn(async move |weak, cx| {
        // A failed read keeps what was known.
        let Ok(Ok(value)) = reply.recv().await else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| {
            let plugins = parse_plugins(&value);
            if scope(ws) == now && ws.palette.remote.plugins != plugins {
                ws.palette.remote.plugins = plugins;
                if ws.shell.command_palette_open {
                    rebuild_in_place(ws, cx);
                }
            }
        });
    }));
}

/// `isDesktopRelevantPlugin`: what the user installed, and two that ship with Hermes.
fn parse_plugins(value: &Value) -> Vec<Plugin> {
    const OWN_PAGE: [&str; 3] = ["dashboard_auth/", "model-providers/", "platforms/"];
    const BUNDLED: [&str; 2] = ["disk-cleanup", "security-guidance"];
    let rows = value["plugins"].as_array().into_iter().flatten();
    rows.filter_map(|row| {
        let name = row["name"].as_str()?;
        let key = row["key"].as_str().unwrap_or(name);
        let listed = if row["source"] == "bundled" {
            BUNDLED.contains(&key)
        } else {
            !OWN_PAGE.iter().any(|start| key.starts_with(start))
        };
        listed.then(|| Plugin {
            name: name.to_owned(),
            key: key.to_owned(),
            description: row["description"].as_str().unwrap_or_default().to_owned(),
        })
    })
    .collect()
}

fn read(http: &HttpProxyClient, agent: &str) -> (Option<Vec<String>>, Option<Vec<Key>>) {
    let query = || Some(format!("profile={}", percent_encode(agent)));
    let servers = proxy_get(http, "/api/mcp/servers", query(), "MCP servers");
    let keys = proxy_get(http, "/api/env", query(), "keys");
    (
        servers.ok().map(|v| parse_servers(&v)),
        keys.ok().map(|v| parse_keys(&v)),
    )
}

fn parse_servers(value: &Value) -> Vec<String> {
    let servers = value["servers"].as_array().into_iter().flatten();
    let mut names: Vec<String> = servers
        .filter_map(|s| s["name"].as_str().map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// `credentialSettingsView`: keys other pages own have no row.
fn key_view(info: &Value) -> Option<&'static str> {
    if info["channel_managed"] == true {
        return None;
    }
    match info["category"].as_str()? {
        "tool" => Some("tools"),
        "setting" | "messaging" => Some("settings"),
        "custom" => Some("custom"),
        _ => None,
    }
}

/// `credentialRowLabel`: a custom key is only known by its name.
fn key_label(name: &str, view: &str) -> String {
    if view == "custom" {
        return name.to_owned();
    }
    let base = ["_API_KEY", "_TOKEN", "_KEY"]
        .iter()
        .find_map(|end| name.strip_suffix(end))
        .unwrap_or(name);
    let words = base.split('_').filter(|w| !w.is_empty()).map(|word| {
        let mut letters = word.chars();
        let first = letters.next().map(|c| c.to_ascii_uppercase());
        first
            .into_iter()
            .chain(letters.map(|c| c.to_ascii_lowercase()))
            .collect::<String>()
    });
    words.collect::<Vec<_>>().join(" ")
}

fn parse_keys(value: &Value) -> Vec<Key> {
    let mut keys: Vec<Key> = value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, info)| {
            let view = key_view(info)?;
            let tools = info["tools"].as_array().into_iter().flatten();
            let words = tools.chain(info.get("url")).filter_map(Value::as_str);
            Some(Key {
                name: name.clone(),
                label: key_label(name, view),
                view,
                description: info["description"].as_str().unwrap_or_default().to_owned(),
                words: words.map(str::to_owned).collect(),
            })
        })
        .collect();
    keys.sort_by(|a, b| a.name.cmp(&b.name));
    keys
}

/// The rows of the lists at hand, on `page` or in the first list.
pub(super) fn rows(ws: &Ws, page: Option<PalettePage>, out: &mut Vec<CommandItem>) {
    let remote = &ws.palette.remote;
    if remote.scope.as_ref() != Some(&scope(ws)) {
        return;
    }
    for key in &remote.lists.keys {
        let (icon, context) = match key.view {
            "tools" => (Icon::Tools, s::SETTINGS_NAV_KEYS_TOOLS),
            "settings" => (Icon::Settings, s::SETTINGS_NAV_KEYS_SETTINGS),
            _ => (Icon::SlidersHorizontal, s::SETTINGS_NAV_KEYS_CUSTOM),
        };
        let what = Row::Route(format!(
            "/settings?tab=keys&kview={}&key={}",
            key.view,
            percent_encode(&key.name)
        ));
        let words = [key.name.as_str(), context, &key.description];
        let label = key.label.as_str();
        let mut item = row(s::SETTINGS_NAV_API_KEYS, &what, label, icon, &words);
        item.keywords.extend(key.words.iter().cloned());
        item.detail = Some(context.to_owned());
        item.typed_only = true;
        out.push(on_page(item, page));
    }
    // Neither is a setting, so the Settings page leaves them out.
    if page.is_some() {
        return;
    }
    for plugin in &remote.plugins {
        let id = percent_encode(&plugin.key);
        let what = Row::Route(format!("/capabilities?tab=plugins&plugin={id}"));
        let words = [
            "plugin",
            "extension",
            "agent",
            &plugin.key,
            &plugin.description,
        ];
        let label = plugin.name.as_str();
        let mut item = row(s::SKILLS_TAB_PLUGINS, &what, label, Icon::Package, &words);
        item.detail = Some(s::SKILLS_PLUGINS_AGENT_TITLE.to_owned());
        item.typed_only = true;
        // Both kinds can have a plugin of the same name.
        item.id = format!("{}{ON_PAGE}agent", item.id);
        out.push(item);
    }
    for name in &remote.lists.servers {
        let server = percent_encode(name);
        let what = Row::Route(format!("/connections?tab=connectors&server={server}"));
        let words = ["mcp", "server", "tool"];
        let group = s::COMMAND_CENTER_MCP_SERVERS;
        let mut item = row(group, &what, name.as_str(), Icon::Tools, &words);
        item.typed_only = true;
        out.push(item);
    }
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
