//! What a machine's menu knows and does: address, whether a model answers, restart and sign-in.

use std::time::Duration;

use gpui::{BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use wings_i18n::generated::{format_plural, strings as s};
use wings_protocol::core::Phase;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::ToastTone as Tone;
use wings_sidebar::fleet_state::Inference;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_rest_ext::RestTarget;
use crate::right_panel::confirm::{self, Action, Restart};
use crate::workspace::WingsWorkspace;

type C<'a> = Context<'a, WingsWorkspace>;

/// How long and how often a restart is asked whether it is done, as main asks.
const RESTART_POLLS: u32 = 18;
const RESTART_POLL_EVERY: Duration = Duration::from_millis(1200);

/// The host of `url`, never its path or credentials.
fn host(url: &str) -> String {
    crate::upstream::connection_store::host_label(&crate::ssh_machine::shown(url), "remote")
}

/// Fills in what the menu of machine `other`, or of the connected one, shows.
pub(crate) fn describe(ws: &mut WingsWorkspace, other: Option<&str>, cx: &mut C<'_>) {
    if let Some(id) = other {
        let (entry, _) = crate::ssh_machine::saved(ws.secondary.upstream(), id);
        if let Some(entry) = entry {
            let address = host(&entry.url);
            let known = &mut ws.workspace.sidebar.fleet.addresses;
            known.insert(id.to_owned(), address);
        }
        return;
    }
    ws.workspace.sidebar.fleet.own.address =
        ws.gateway_url.as_deref().map_or_else(String::new, host);
    check_inference(ws, cx);
}

/// Asks once per connection whether a model can answer. A "not ready" is asked again, because the
/// user may have fixed it since.
fn check_inference(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let generation = ws.live.connection_generation;
    let own = &mut ws.workspace.sidebar.fleet.own;
    let known = ws.live.projects_rpc.inference_of == Some(generation);
    if !known {
        own.inference = None;
    }
    if own.inference.as_ref().is_some_and(|i| i.ready) || !cx.has_global::<Pcg>() {
        return;
    }
    if known && own.inference.is_none() {
        return;
    }
    let calls = cx.update_global::<Pcg, _>(|g, _| {
        let home = g.0.home_profile().to_owned();
        (g.0.home_phase() == Phase::Online).then(|| {
            let mut ask = |method| g.0.owned_rpc(&home, method, json!({}));
            (ask("setup.status"), ask("setup.runtime_check"))
        })
    });
    let Some((setup, runtime)) = calls else {
        return;
    };
    ws.live.projects_rpc.inference_of = Some(generation);
    cx.spawn(async move |weak, cx| {
        let setup = setup.recv().await.unwrap_or_else(|_| Err(String::new()));
        let runtime = runtime.recv().await.unwrap_or_else(|_| Err(String::new()));
        let _ = weak.update(cx, |ws, cx| {
            if ws.live.connection_generation != generation {
                return;
            }
            let read = readiness(&setup, &runtime).map(|mut read| {
                let reason = read.reason.take();
                read.reason = reason.and_then(|r| ws.sanitize_toast_err(&r, cx));
                read
            });
            if read.is_none() {
                ws.live.projects_rpc.inference_of = None;
            }
            ws.workspace.sidebar.fleet.own.inference = read;
            cx.notify();
        });
    })
    .detach();
}

/// Reads the two answers as main's `interpretRuntimeReadiness` does; `None` when neither says.
fn readiness(setup: &Result<Value, String>, runtime: &Result<Value, String>) -> Option<Inference> {
    let configured = setup
        .as_ref()
        .ok()
        .and_then(|v| v["provider_configured"].as_bool());
    let ok = runtime.as_ref().ok().and_then(|v| v["ok"].as_bool());
    let said = |v: &Value| {
        let text = v["error"].as_str()?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    };
    let failure = match runtime {
        Ok(v) => said(v),
        Err(e) => Some(e.trim().to_owned()).filter(|e| !e.is_empty()),
    };
    let ready = ok.or(configured)?;
    // With nothing set up, the check's own sentence only repeats that in command-line terms.
    let reason = failure.filter(|_| !ready && configured != Some(false));
    Some(Inference { ready, reason })
}

/// Signs in to machine `id` in the browser without leaving the current one. Asked again, it stops.
pub(crate) fn sign_in(ws: &mut WingsWorkspace, id: &str, w: &mut Window, cx: &mut C<'_>) {
    let up = ws.secondary.upstream_arc();
    if ws.workspace.sidebar.fleet.signing_in.contains(id) {
        up.cancel_active_oauth_login();
        return;
    }
    let (Some(entry), _) = crate::ssh_machine::saved(&up, id) else {
        return ws.toast(s::ERRORS_GENERIC_FAILURE, None, Tone::Warning, cx);
    };
    let kind = entry.kind.trim();
    if kind != "cloud" && entry.auth_mode.trim() != "oauth" {
        // It wants a token: its own connection card asks for one.
        ws.open_gateway_settings_page(w, cx);
        return;
    }
    let kind = if kind == "cloud" { "cloud" } else { "remote" };
    let args = [
        Value::String(entry.url.clone()),
        // `stay` leaves this window on its own machine.
        json!({ "connectionId": id, "kind": kind, "label": entry.label, "stay": true }),
    ];
    let method = "oauthLoginConnectionConfig";
    let Some(rx) = crate::upstream::bridge_ops::try_spawn_blocking_bridge_call(&up, method, &args)
    else {
        return;
    };
    ws.workspace.sidebar.fleet.signing_in.insert(id.to_owned());
    cx.notify();
    let id = id.to_owned();
    cx.spawn_in(w, async move |weak, cx| {
        let reply = rx.recv().await.unwrap_or_default();
        let _ = weak.update_in(cx, |ws, w, cx| {
            ws.workspace.sidebar.fleet.signing_in.remove(&id);
            signed_in(ws, &reply, w, cx);
            cx.notify();
        });
    })
    .detach();
}

fn signed_in(ws: &mut WingsWorkspace, reply: &Value, w: &mut Window, cx: &mut C<'_>) {
    if reply["ok"] == true {
        crate::live_client::fleet_roster_fetch::refresh_fleet_roster_if_stale(ws, w, cx, true);
        return;
    }
    if reply["cancelled"] == true {
        return;
    }
    let why = reply["error"]
        .as_str()
        .or_else(|| reply["message"].as_str());
    let why = why.and_then(|e| ws.sanitize_toast_err(e, cx));
    ws.toast(s::ERRORS_GENERIC_FAILURE, why, Tone::Warning, cx);
}

/// Asks whether to restart the connected machine, naming every agent that would reconnect.
pub(crate) fn ask_restart(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>) {
    let Some(http) = ws.secondary.upstream().http_client() else {
        let why = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.to_owned());
        let title = s::COMMAND_CENTER_GATEWAY_RESTART_FAILED;
        return ws.toast(title, why, Tone::Warning, cx);
    };
    let generation = ws.live.connection_generation;
    let ask = Restart {
        connection_id: ws.workspace.connection_id.clone(),
        machine: ws.workspace.sidebar.host_label.clone().unwrap_or_default(),
        shared: Vec::new(),
    };
    let (tx, rx) = async_channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("wings-restart-ask".into())
        .spawn(move || {
            // Without an answer the plain question is asked.
            let status = crate::live_rest::proxy_get(&http, "/api/status", None, "status");
            tx.send_blocking(status.map_or_else(|_| Vec::new(), |v| shared(&v)))
        });
    cx.spawn_in(w, async move |weak, cx| {
        let shared = rx.recv().await.unwrap_or_default();
        let _ = weak.update_in(cx, |ws, w, cx| {
            if ws.live.connection_generation == generation {
                confirm::ask(ws, Action::Restart(Restart { shared, ..ask }), w, cx);
            }
        });
    })
    .detach();
}

/// The agents one gateway serves, `default` first; empty when it serves one.
fn shared(status: &Value) -> Vec<String> {
    let list = status["gateway_shared_with"].as_array();
    let names = list.into_iter().flatten().filter_map(Value::as_str);
    let mut names: Vec<String> = names
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .collect();
    names.sort_by(|a, b| (a != "default", a).cmp(&(b != "default", b)));
    names.dedup();
    if names.len() < 2 { Vec::new() } else { names }
}

/// Restarts the machine the user was asked about, if this window is still on it.
pub(crate) fn restart(ws: &mut WingsWorkspace, asked: &Restart, cx: &mut C<'_>) {
    let http = ws.secondary.upstream().http_client();
    let own = &mut ws.workspace.sidebar.fleet.own;
    if asked.connection_id != ws.workspace.connection_id || own.restarting {
        return;
    }
    let Some(http) = http else {
        return ws.toast(
            s::COMMAND_CENTER_GATEWAY_RESTART_FAILED,
            None,
            Tone::Warning,
            cx,
        );
    };
    own.restarting = true;
    cx.notify();
    let count = asked.shared.len();
    let (tx, rx) = async_channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("wings-restart".into())
        .spawn(move || tx.send_blocking(run_restart(http, RESTART_POLL_EVERY)));
    cx.spawn(async move |weak, cx| {
        let done = rx.recv().await.unwrap_or_else(|_| Err(String::new()));
        let _ = weak.update(cx, |ws, cx| {
            ws.workspace.sidebar.fleet.own.restarting = false;
            match done {
                Ok(()) if count > 1 => {
                    let said = format_plural("commandCenter.sharedGatewayRestarted", count);
                    ws.toast(&said.unwrap_or_default(), None, Tone::Success, cx);
                }
                Ok(()) => cx.notify(),
                Err(why) => {
                    let why = ws.sanitize_toast_err(&why, cx);
                    let title = s::COMMAND_CENTER_GATEWAY_RESTART_FAILED;
                    ws.toast(title, why, Tone::Warning, cx);
                }
            }
            // The restart took this window's connection down with it.
            cx.update_global::<Pcg, _>(|g, _| {
                let front = g.0.focus_home();
                g.0.reconnect();
                g.0.focus_slot(front);
            });
        });
    })
    .detach();
}

/// Sends the restart and waits for it. Refused requests are part of a restart; only an answer that
/// it failed, or none at all, is a failure.
fn run_restart(http: HttpProxyClient, every: Duration) -> Result<(), String> {
    let t = RestTarget::new(http.clone(), None, None, 0).map_err(|e| e.to_string())?;
    let started = crate::live_rest_ext::restart_gateway(&t).map_err(|e| e.to_string())?;
    let name = started["name"].as_str().unwrap_or("gateway-restart");
    let status = format!(
        "/api/actions/{}/status",
        crate::live_rest::percent_encode(name)
    );
    let mut last = None;
    for _ in 0..RESTART_POLLS {
        std::thread::sleep(every);
        match crate::live_rest::proxy_get(&http, &status, Some("lines=1".into()), "restart") {
            Ok(status) => {
                last = Some(Ok(()));
                if status["running"] == true {
                    continue;
                }
                match status["exit_code"].as_i64() {
                    Some(0) => return Ok(()),
                    Some(_) => return Err(String::new()),
                    // A fresh process that never saw this restart.
                    None => {}
                }
            }
            Err(e) if last.is_none() => last = Some(Err(e)),
            Err(_) => {}
        }
    }
    last.unwrap_or_else(|| Err(String::new()))
}

#[cfg(test)]
#[path = "machine_menu_tests.rs"]
mod tests;
