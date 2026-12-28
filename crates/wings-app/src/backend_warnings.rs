//! Problems a gateway only writes to its own console, and chats that ran out of credits unseen
//! (`store/config-issues-warning.ts`, `store/terminal-backend-warning.ts`, `surfaceBillingBlock`).
//!
//! The gateway is asked twice, once per agent and start of the app, after the chats have loaded.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{Context, Window};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_protocol::core::billing::BillingBlock;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_shell::model::{ToastItem, ToastTone as Tone};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_bridge::run_off_thread;
use crate::live_client::helpers::displayed_tab;
use crate::live_project::live_project_glue::version_status::can_fetch_url;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::stage_pill::agent_page_route;
use crate::workspace_actions::browser_pane;

type Cx<'a> = Context<'a, WingsWorkspace>;

pub(crate) const COMMAND_PREFIX: &str = "warning:";
const CONFIG: &str = "warning:config";
const TERMINAL: &str = "warning:terminal";
const BILLING: &str = "warning:billing:";
const MAINTENANCE_ROUTE: &str = "/command-center?section=maintenance";
const SAFETY_ROUTE: &str = "/settings?tab=config:safety";
const BILLING_ROUTE: &str = "/settings?tab=billing";
/// The chats come first.
const DELAY: Duration = Duration::from_secs(4);

/// The gateway's address and the agent.
type Owner = (String, String);

#[derive(Default)]
pub(crate) struct Warnings {
    /// What each agent asked about so far has to say.
    found: HashMap<Owner, Vec<ToastItem>>,
    shown_for: Option<Owner>,
    /// Chats whose empty account was seen or told.
    told: HashSet<u64>,
}

fn request(method: &str, path: &str, profile: &str) -> ProxyRequest {
    ProxyRequest {
        method: method.into(),
        path: path.into(),
        profile: Some(profile.to_owned()),
        ..ProxyRequest::default()
    }
}

/// `Null` when the gateway is too old for the question or does not answer.
async fn ask(client: &HttpProxyClient, path: &str, profile: &str) -> Value {
    let reply = client.forward_async(&request("GET", path, profile)).await;
    let ok = reply.ok().filter(|r| (200..=299).contains(&r.status));
    ok.and_then(|r| serde_json::from_slice(&r.body).ok())
        .unwrap_or_default()
}

fn config_warning(reply: &Value) -> Option<ToastItem> {
    let issues = reply["issues"].as_array().filter(|list| !list.is_empty())?;
    let text = |issue: &Value, key: &str| issue[key].as_str().unwrap_or_default().trim().to_owned();
    let failed = issues.iter().any(|issue| issue["severity"] == "error");
    let tone = if failed { Tone::Danger } else { Tone::Warning };
    let mut lines: Vec<String> = Vec::new();
    lines.extend(issues.iter().map(|i| format!("• {}", text(i, "message"))));
    let hints = issues.iter().map(|i| text(i, "hint"));
    lines.extend(hints.filter(|h| !h.is_empty()).map(|h| format!("→ {h}")));
    let mut toast = ToastItem::new(CONFIG, s::NOTIFICATIONS_CONFIG_ISSUES_TITLE, tone)
        .staying()
        .with_detail(lines.join("\n"))
        .with_action(
            s::NOTIFICATIONS_ACTIONS_OPEN_MAINTENANCE,
            format!("{COMMAND_PREFIX}maintenance"),
        );
    toast.message = Some(wings_i18n::format_config_issues(issues.len()));
    Some(toast)
}

fn terminal_warning(reply: &Value) -> Option<ToastItem> {
    let row = reply["backends"].as_array()?;
    let row = row.iter().find(|row| row["active"] == true)?;
    let (name, label) = (row["name"].as_str()?, row["label"].as_str()?);
    if name == "local" || row["status"] == "ready" {
        return None;
    }
    let title = s::SETTINGS_TOOLSETS_TERMINAL_BACKEND_UNAVAILABLE_TITLE;
    let mut toast = ToastItem::new(TERMINAL, title, Tone::Warning)
        .staying()
        .with_action(
            s::SETTINGS_TOOLSETS_TERMINAL_BACKEND_OPEN_BACKEND_SETTINGS,
            format!("{COMMAND_PREFIX}terminal"),
        )
        .with_second_action(
            s::SETTINGS_TOOLSETS_TERMINAL_BACKEND_USE_LOCAL,
            format!("{COMMAND_PREFIX}local"),
        );
    toast.message = Some(wings_i18n::format_terminal_unavailable(label));
    if let Some(detail) = row["detail"].as_str().filter(|d| !d.trim().is_empty()) {
        toast = toast.with_detail(detail);
    }
    Some(toast)
}

/// Shows what is known about the agent in front, and asks when it is a new one.
pub(crate) fn sync(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    sync_billing(ws, cx);
    let Some(profile) = cx.try_global::<Pcg>().map(|g| g.0.profile().to_owned()) else {
        return;
    };
    let client = ws.secondary.upstream().http_client();
    let denied = wings_webview::real_web_view_denied();
    let Some(client) = client.filter(|c| can_fetch_url(&c.connection().url, denied)) else {
        return;
    };
    let owner = (client.connection().url.clone(), profile);
    if ws.warnings.shown_for.as_ref() == Some(&owner) {
        return;
    }
    ws.warnings.shown_for = Some(owner.clone());
    show(ws, cx);
    if ws.warnings.found.contains_key(&owner) {
        return;
    }
    let timer = cx.background_executor().timer(DELAY);
    cx.spawn(async move |weak, cx| {
        timer.await;
        let asked = weak.update(cx, |ws, _| ws.warnings.shown_for.as_ref() == Some(&owner));
        if asked.ok() != Some(true) {
            // The user went on to another agent: ask when they come back.
            return;
        }
        let profile = owner.1.clone();
        let found = run_off_thread("warnings", move || look(&client, &profile)).await;
        let Some(found) = found else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| {
            ws.warnings.found.insert(owner, found);
            show(ws, cx);
        });
    })
    .detach();
}

/// Asks both questions. Runs off the main thread.
fn look(client: &HttpProxyClient, profile: &str) -> Vec<ToastItem> {
    let Some(runtime) = crate::live_rest::shared_runtime() else {
        return Vec::new();
    };
    let (config, terminal) = runtime.block_on(async {
        (
            ask(client, "/api/config/issues", profile).await,
            ask(client, "/api/tools/terminal/backends", profile).await,
        )
    });
    let found = [config_warning(&config), terminal_warning(&terminal)];
    found.into_iter().flatten().collect()
}

fn show(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    for id in [CONFIG, TERMINAL] {
        ws.shell.dismiss_toast(id);
    }
    let found = ws.warnings.shown_for.as_ref();
    let found = found.and_then(|owner| ws.warnings.found.get(owner));
    for toast in found.cloned().unwrap_or_default() {
        ws.shell.push_toast(toast);
    }
    cx.notify();
}

fn billing_toast(block: &BillingBlock) -> ToastItem {
    let title = if block.is_nous {
        s::BILLING_BLOCK_TITLE_NOUS.to_owned()
    } else {
        wings_i18n::format_out_of_credits(&block.provider_label)
    };
    let label = if block.is_nous {
        s::BILLING_BLOCK_OPEN_BILLING
    } else {
        s::BILLING_BLOCK_ADD_CREDITS
    };
    let id = format!("{BILLING}{}", block.provider);
    let mut toast = ToastItem::new(id.clone(), title, Tone::Warning)
        .staying()
        .with_action(label, id);
    let first = block.message.lines().next().unwrap_or_default().trim();
    let text = if first.is_empty() {
        s::BILLING_BLOCK_FALLBACK_MESSAGE
    } else {
        first
    };
    toast.message = Some(text.to_owned());
    toast
}

/// A chat on screen says it itself. One that is not gets a message, once.
fn sync_billing(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    let front = displayed_tab(client, displayed_view_id(ws)).map(|t| t.view_id);
    let mut fresh = Vec::new();
    let mut empty = HashSet::new();
    for tab in &client.tabs {
        let Some(block) = &tab.chat.billing_block else {
            ws.warnings.told.remove(&tab.view_id);
            continue;
        };
        empty.insert(format!("{BILLING}{}", block.provider));
        if ws.warnings.told.insert(tab.view_id) && Some(tab.view_id) != front {
            fresh.push(billing_toast(block));
        }
    }
    let before = ws.shell.toasts.len();
    let over = ws.shell.toasts.iter().map(|t| t.id.clone());
    let over: Vec<String> = over
        .filter(|id| id.starts_with(BILLING) && !empty.contains(id))
        .collect();
    for id in over {
        ws.shell.dismiss_toast(&id);
    }
    if !fresh.is_empty() || ws.shell.toasts.len() != before {
        cx.notify();
    }
    for toast in fresh {
        ws.shell.push_toast(toast);
    }
}

/// What the user closed does not come back with the agent.
pub(crate) fn dismissed(ws: &mut WingsWorkspace, id: &str) {
    if let Some(owner) = &ws.warnings.shown_for
        && let Some(found) = ws.warnings.found.get_mut(owner)
    {
        found.retain(|t| t.id != id);
    }
}

pub(crate) fn run(ws: &mut WingsWorkspace, verb: &str, window: &mut Window, cx: &mut Cx<'_>) {
    let agent = ws.warnings.shown_for.as_ref().map(|o| o.1.clone());
    let agent = agent.unwrap_or_default();
    match verb {
        "maintenance" => ws.open_settings_route(MAINTENANCE_ROUTE, window, cx),
        "terminal" => {
            let page = agent_page_route(&agent, None);
            let route = format!("{page}&panel=capabilities&tab=toolsets");
            ws.open_settings_route(&route, window, cx);
        }
        "local" => use_local(ws, agent, cx),
        "safety" => ws.open_settings_route(SAFETY_ROUTE, window, cx),
        _ => {
            let provider = verb.strip_prefix("billing:").unwrap_or_default();
            let block = cx.try_global::<Pcg>().and_then(|g| {
                let mut blocks =
                    g.0.tabs
                        .iter()
                        .filter_map(|t| t.chat.billing_block.as_ref());
                blocks.find(|b| b.provider == provider).cloned()
            });
            ws.shell.dismiss_toast(&format!("{COMMAND_PREFIX}{verb}"));
            match block.filter(|b| !b.is_nous).and_then(|b| b.billing_url) {
                Some(url) => browser_pane::open_external(ws, &url, cx),
                None => ws.open_settings_route(BILLING_ROUTE, window, cx),
            }
        }
    }
}

/// Has the agent run its commands on the gateway's own machine.
fn use_local(ws: &mut WingsWorkspace, profile: String, cx: &mut Cx<'_>) {
    let Some(client) = ws.secondary.upstream().http_client() else {
        return;
    };
    dismissed(ws, TERMINAL);
    ws.shell.dismiss_toast(TERMINAL);
    let request = ProxyRequest {
        content_type: Some("application/json".into()),
        body: json!({ "backend": "local" }).to_string().into_bytes(),
        ..request("PUT", "/api/tools/terminal/backend", &profile)
    };
    let ask = move || {
        let runtime = crate::live_rest::shared_runtime()?;
        match runtime.block_on(client.forward_async(&request)) {
            Ok(r) if (200..=299).contains(&r.status) => None,
            Ok(r) => Some(format!("HTTP {}", r.status)),
            Err(err) => Some(err.to_string()),
        }
    };
    cx.spawn(async move |weak, cx| {
        let Some(why) = run_off_thread("use-local", ask).await else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| match why {
            None => {
                let done = s::SETTINGS_TOOLSETS_TERMINAL_BACKEND_SWITCHED_TO_LOCAL;
                ws.toast(done, None, Tone::Success, cx);
            }
            Some(why) => {
                let why = ws.sanitize_toast_err(&why, cx);
                let title = s::SETTINGS_TOOLSETS_TERMINAL_BACKEND_UNAVAILABLE_TITLE;
                ws.toast(title, why, Tone::Danger, cx);
            }
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "backend_warnings_tests.rs"]
mod tests;
