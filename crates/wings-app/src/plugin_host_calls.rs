//! Messages from the plugin host document, and the native answers to them.

use std::path::PathBuf;
use std::time::Instant;

use gpui::{App, BorrowAppContext, ClipboardItem, Context, PathPromptOptions, Window};
use serde_json::{Value, json};
use wings_composer::model::ComposerAction;
use wings_i18n::generated::strings::CONNECTORS_PAGE_DIALOG_OPEN_PLUGINS;
use wings_protocol::core::Client;
use wings_shell::model::{NavDestination, ShellAction, ToastItem, ToastTone};
use wings_webview::embed::{PortalUpstream, validate_external_url};
use wings_webview::{DeferredBridgeOp, PortalBridgeToWeb, execute_deferred_bridge_op};

use super::{contrib, get, known, refresh_windows, send, store, with};
use crate::bridge_ops_plugin_files as plugin_files;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_bridge::{native_notify, os_denied, run_off_thread};
use crate::live_bridge_helpers::{parse_path_prompt_options, parse_save_prompt_target};
use crate::live_client::helpers::displayed_tab;
use crate::upstream::bridge_ops;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

type Cx<'a> = Context<'a, WingsWorkspace>;
type Answer = Result<Value, String>;

const MAX_MESSAGE_BYTES: usize = 6 * 1024 * 1024;
const MAX_EVENT_TYPES: usize = 256;
/// Every plugin off for this long ends the document.
const ALL_OFF: std::time::Duration = std::time::Duration::from_secs(5);
/// What the plugin loader and `ctx.files` need from the shell. Nothing else is reachable.
const BRIDGE_METHODS: &[&str] = &[
    "desktopPluginsRoot",
    "readDir",
    "readFileText",
    "readPluginSourceTicket",
    "reconcileDesktopPlugins",
    "watchDirectory",
    "watchPreviewFile",
    "stopPreviewFileWatch",
    "pluginFiles.grants",
    "pluginFiles.revoke",
    "pluginFiles.op",
    "spellcheckDictionary",
];

pub(super) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn owned(value: &Value, key: &str) -> Option<String> {
    Some(text(value, key).trim().to_owned()).filter(|s| !s.is_empty())
}

/// Handles one raw message from document `host`.
pub(super) fn handle(
    ws: &mut WingsWorkspace,
    host: u64,
    raw: &str,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    if raw.len() > MAX_MESSAGE_BYTES {
        return;
    }
    let Ok(message) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    if text(&message, "type") != "guest.pluginHost" {
        return;
    }
    let p = &message["payload"];
    let id = text(p, "id").to_owned();
    super::log::progress(p, cx);
    let answer = match text(p, "op") {
        "ready" => {
            super::log::ready(cx);
            learned(ws, true, window, cx);
            send::pump(cx);
            // By now an agent may have asked for this computer here: its card stays in sight.
            if let Some(page) = with(cx, |h| h.open_next.take())
                && !crate::device_consent::is_shown(ws, cx)
            {
                super::page::open_settings(ws, page, window, cx);
            }
            return super::rest::try_renew(cx);
        }
        "contributions" => return contributions(ws, p, window, cx),
        "inventory" => return inventory(ws, p, window, cx),
        "storage" => {
            let storage = with(cx, |h| {
                store::change_storage(&mut h.storage, &p["changes"]);
                h.storage.clone()
            });
            return store::save_storage(storage, cx);
        }
        "events" => {
            let types = p["types"].as_array().into_iter().flatten();
            let types = types.filter_map(Value::as_str).take(MAX_EVENT_TYPES);
            let types = types.map(str::to_owned).collect();
            return with(cx, |h| h.events = types);
        }
        "middleware" => return send::answered(p, cx),
        "quiet" => return super::rest::told(ws, p, window, cx),
        "left" => return super::rest::left(window, cx),
        "log" => {
            // What plugins print can hold anything, so it never goes into the app log.
            let line: String = text(p, "text").chars().take(2_000).collect();
            eprintln!("hermes-wings: plugin: {line}");
            return;
        }
        "unsupported" => return log(&format!("{} is not supported", text(p, "what")), cx),
        "toast" => return toast(ws, p, cx),
        "nativeNotify" => {
            let note = json!({ "title": text(p, "title"), "body": text(p, "body") });
            native_notify::dispatch_from_bridge(ws, &note, window, cx);
            return;
        }
        "navigate" => return navigate(ws, text(p, "path"), window, cx),
        "closePage" => return super::page::close(ws, window, cx),
        "openSession" => open_session(ws, p, window, cx),
        "newChat" => new_chat(ws, owned(p, "profile"), window, cx),
        "composer" => Ok(composer(ws, p, window, cx)),
        "writeClipboard" => {
            cx.write_to_clipboard(ClipboardItem::new_string(text(p, "text").to_owned()));
            Ok(json!({ "ok": true }))
        }
        "openExternal" => {
            let url = text(p, "url");
            if let Err(err) = validate_external_url(url) {
                return with(cx, |h| h.reply(host, &id, Err(err.to_string())));
            }
            let url = url.to_owned();
            let upstream = ws.secondary.upstream_arc();
            return crate::open_failed::launch_in(
                ws,
                cx,
                move || upstream.open_external(&url),
                move |_, result, cx| {
                    let answer = match result {
                        Some(Ok(())) => Ok(json!({ "ok": true })),
                        Some(Err(err)) => Err(err.to_string()),
                        None => Err("Request failed".to_owned()),
                    };
                    with(cx, |h| h.reply(host, &id, answer));
                },
            );
        }
        "rpc" => return rpc(host, id, p, window, cx),
        "selectPaths" => return select_paths(host, id, &p["options"], window, cx),
        "selectSavePath" => return select_save_path(host, id, &p["options"], window, cx),
        "bridge" if text(p, "method") == "pluginFiles.request" => {
            return request_folder(ws, host, id, p, window, cx);
        }
        "setSetting" => super::app::set_setting(ws, p, cx),
        "agents" => Ok(super::app::agents(ws)),
        "session" => return super::app::session(ws, p, window, cx),
        "connections" => {
            let op = DeferredBridgeOp::BridgeCall {
                id: id.clone(),
                method: "connections.list".to_owned(),
                args: Vec::new(),
                fallback_origin: None,
            };
            return run_deferred(ws, host, id, op, window, cx);
        }
        "api" | "bridge" | "pluginSocket" => match deferred(&id, p) {
            Some(_) if !on_active_gateway(ws, p) => {
                Err("Plugins can only reach the active gateway".to_owned())
            }
            Some(op) => return run_deferred(ws, host, id, op, window, cx),
            None => Err("This request is not available to plugins".to_owned()),
        },
        _ => return,
    };
    with(cx, |h| h.reply(host, &id, answer));
}

fn contributions(ws: &mut WingsWorkspace, p: &Value, window: &mut Window, cx: &mut Cx<'_>) {
    let next = contrib::Contributions::parse(p);
    let themes = get(cx).map(|h| h.contributions.slots.themes.clone());
    let missing = next.unsupported.clone();
    let (changed, handlers) = with(cx, |h| {
        let changed = h.contributions != next;
        let handlers = h.contributions.middleware_by != next.middleware_by;
        h.contributions = next;
        (changed, handlers)
    });
    for area in missing {
        log(&format!("the {area} area is not shown in Hermes Wings"), cx);
    }
    if handlers {
        learned(ws, false, window, cx);
    }
    send::pump(cx);
    super::slots::drop_theme(ws, &themes.unwrap_or_default(), cx);
    super::slots::send_views(ws, cx);
    if changed {
        refresh_windows(cx);
    }
}

fn inventory(ws: &mut WingsWorkspace, p: &Value, window: &mut Window, cx: &mut Cx<'_>) {
    let records = p["records"].as_array().into_iter().flatten();
    let records: Vec<_> = records.filter_map(store::Record::parse).collect();
    if with(cx, |h| {
        std::mem::replace(&mut h.inventory, records.clone()) != records
    }) {
        refresh_windows(cx);
    }
    learned(ws, true, window, cx);
    send::pump(cx);
}

const COPIED_NOTICE: &str = "plugin-host:copied";

/// Says once which plugins run only because their files are there.
fn announce(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    let new = with(cx, |h| {
        let new = known::unannounced(h);
        h.noticed
            .extend(new.iter().map(|(folder, _)| folder.clone()));
        new
    });
    if new.is_empty() {
        return;
    }
    let names: Vec<_> = new.into_iter().map(|(_, name)| name).collect();
    let title = format!("Running plugins: {}", names.join(", "));
    let note = "Their files were copied in by hand, so they are on, even if you switched them off in another Hermes app.";
    let mut toast = ToastItem::new(COPIED_NOTICE, title, ToastTone::Neutral)
        .with_action(CONNECTORS_PAGE_DIALOG_OPEN_PLUGINS, contrib::MANAGE_COMMAND);
    toast.message = Some(note.to_owned());
    with(cx, |h| h.held_notice = Some(toast));
    place_notice(ws, cx);
}

/// Shows the notice about copied plugins, except beside a question to the user: there it waits, or
/// steps aside, until that is answered.
pub(crate) fn place_notice(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    let shown = ws.shell.toasts.iter().position(|t| t.id == COPIED_NOTICE);
    let Some(host) = get(cx) else { return };
    if (shown.is_none() && host.held_notice.is_none()) || !host.owned_by(cx) {
        return;
    }
    let asks = ws.live.secret_prompts.is_open()
        || crate::device_consent::is_shown(ws, cx)
        || crate::approval_glue::is_asking(ws);
    match (asks, shown) {
        (true, Some(at)) => {
            let notice = ws.shell.toasts.remove(at);
            with(cx, |h| h.held_notice = Some(notice));
        }
        (false, None) => {
            let notice = with(cx, |h| h.held_notice.take());
            notice.into_iter().for_each(|n| ws.shell.push_toast(n));
        }
        _ => return,
    }
    cx.notify();
}

/// Draws conclusions from what the document reported, once it finished loading its plugins.
fn learned(ws: &mut WingsWorkspace, complete: bool, window: &mut Window, cx: &mut Cx<'_>) {
    if get(cx).is_none_or(|h| h.running.as_ref().is_none_or(|r| !r.ready)) {
        return;
    }
    if complete {
        announce(ws, cx);
    }
    let (report, missing) = with(cx, |h| {
        known::settle(h, complete);
        let missing = known::missing_guard(h).map(str::to_owned);
        let news = missing.clone().filter(|_| missing != h.told_missing);
        h.told_missing.clone_from(&missing);
        let report = known::Report {
            records: h.inventory.clone(),
            decisions: h.sent_decisions.clone(),
            handlers: h.guards.values().cloned().collect(),
            quiet: None,
            noticed: h.noticed.clone(),
        };
        (report, (missing.is_some(), news))
    });
    let records = report.records.clone();
    let off = |r: &store::Record| r.status == "disabled" && report.decisions[&r.id] != true;
    let none_on = !records.is_empty() && records.iter().all(off) && !missing.0;
    store::save_known(report, cx);
    super::log::inventory_soon(cx);
    if let Some(plugin) = missing.1 {
        let title = format!("The plugin {plugin} is not running");
        let note = "It handles your messages, so they wait. Repair it, or switch it off on the Plugins page.";
        ws.toast(&title, Some(note.to_owned()), ToastTone::Warning, cx);
    }
    if !none_on {
        return;
    }
    let timer = cx.background_executor().timer(ALL_OFF);
    cx.spawn_in(window, async move |weak, cx| {
        timer.await;
        let _ = weak.update(cx, |_, cx| {
            if get(cx).is_some_and(|h| h.is_running() && h.inventory == records) {
                super::log::write("the plugin page closed: no plugin is on", cx);
                super::stop(cx);
            }
        });
    })
    .detach();
}

/// Writes something plugins cannot use here to the app log, once.
pub(super) fn log(message: &str, cx: &mut App) {
    let line: String = message.chars().take(2_000).collect();
    let fresh = with(cx, |h| {
        if h.logged.len() >= 512 {
            h.logged.clear();
        }
        h.logged.insert(line.clone())
    });
    if fresh {
        super::log::write(&line, cx);
    }
}

fn toast(ws: &mut WingsWorkspace, p: &Value, cx: &mut Cx<'_>) {
    let tone = match text(p, "kind") {
        "success" => ToastTone::Success,
        "warning" => ToastTone::Warning,
        "error" => ToastTone::Danger,
        _ => ToastTone::Neutral,
    };
    let message = owned(p, "message");
    match owned(p, "title") {
        Some(title) => ws.toast(&title, message, tone, cx),
        None => ws.toast(&message.unwrap_or_default(), None, tone, cx),
    }
}

fn navigate(ws: &mut WingsWorkspace, path: &str, window: &mut Window, cx: &mut Cx<'_>) {
    if path.is_empty() || path == "/" {
        ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    } else {
        ws.handle_shell_action(ShellAction::OpenPluginRoute(path.to_owned()), window, cx);
    }
}

fn on_client<R>(cx: &mut Cx<'_>, f: impl FnOnce(&mut Client) -> R) -> Result<R, String> {
    if cx.has_global::<Pcg>() {
        Ok(cx.update_global::<Pcg, _>(|g, _| f(&mut g.0)))
    } else {
        Err("Hermes gateway unavailable".to_owned())
    }
}

fn open_session(
    ws: &mut WingsWorkspace,
    p: &Value,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> Answer {
    let session = owned(p, "sessionId").ok_or("A session id is required")?;
    ws.flush_live_draft(cx);
    let opened = on_client(cx, |client| match owned(p, "profile") {
        Some(profile) => client.open_agent_session_in_place(&profile, &session),
        None => {
            client.open_session_in_place(&session);
            true
        }
    })?;
    ws.sync_live_after(window, cx);
    ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    Ok(json!({ "ok": opened }))
}

fn new_chat(
    ws: &mut WingsWorkspace,
    profile: Option<String>,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> Answer {
    let Some(profile) = profile else {
        ws.start_new_chat(window, cx);
        ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
        return Ok(json!({ "ok": true }));
    };
    ws.flush_live_draft(cx);
    let opened = on_client(cx, |client| client.new_agent_tab(&profile))?;
    ws.sync_live_after(window, cx);
    ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    Ok(json!({ "ok": opened }))
}

/// `host.composer`, for the chat this window shows. Other chats answer "not here".
fn write(ws: &mut WingsWorkspace, text: String, cx: &mut Cx<'_>) {
    ws.workspace.composer.text = text;
    ws.sync_composer_input(cx);
    ws.flush_live_draft(cx);
    cx.notify();
}

/// Adds `new` to the end of the draft, one space apart.
fn insert(ws: &mut WingsWorkspace, new: &str, cx: &mut Cx<'_>) {
    let current = ws.composer_input.read(cx).text().to_owned();
    let gap = !(current.is_empty() || current.ends_with(char::is_whitespace));
    let gap = if gap { " " } else { "" };
    write(ws, format!("{current}{gap}{new}"), cx);
}

fn composer(ws: &mut WingsWorkspace, p: &Value, window: &mut Window, cx: &mut Cx<'_>) -> Value {
    let wanted = text(p, "sessionId");
    if wanted.is_empty() && text(p, "composerOp") == "insertText" {
        // From an Attach menu row: into the window where it was clicked.
        let from = with(cx, |host| host.insert_into.clone());
        if let Some(other) = from.filter(|from| *from != cx.weak_entity()) {
            let ok = other.update(cx, |ws, cx| insert(ws, text(p, "text"), cx));
            return json!({ "ok": ok.is_ok() });
        }
    }
    let shown = cx.try_global::<Pcg>().is_some_and(|g| {
        displayed_tab(&g.0, displayed_view_id(ws))
            .is_some_and(|t| t.chat.id == wanted || t.chat.stored == wanted)
    });
    if !(wanted.is_empty() || shown) {
        return json!({ "ok": false, "text": null });
    }
    let new = text(p, "text");
    let current = ws.composer_input.read(cx).text().to_owned();
    match text(p, "composerOp") {
        "getDraft" => return json!({ "ok": true, "text": current }),
        "setDraft" => write(ws, new.to_owned(), cx),
        "insertText" => insert(ws, new, cx),
        // Sends only from an empty composer, so nothing the user typed goes along.
        "submit" if current.trim().is_empty() && !new.trim().is_empty() => {
            write(ws, new.to_owned(), cx);
            ws.handle_composer_action_in(ComposerAction::Submit, window, cx);
        }
        "focus" => ws.focus_composer(window, cx),
        _ => return json!({ "ok": false }),
    }
    json!({ "ok": true })
}

/// Sends `answer` to the document that asked, whenever it is ready.
fn reply_later(
    host: u64,
    id: String,
    answer: impl Future<Output = Answer> + 'static,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    cx.spawn_in(window, async move |weak, cx| {
        let answer = answer.await;
        let _ = weak.update(cx, |_, cx| with(cx, |h| h.reply(host, &id, answer)));
    })
    .detach();
}

fn rpc(host: u64, id: String, p: &Value, window: &mut Window, cx: &mut Cx<'_>) {
    let (method, profile) = (text(p, "method").to_owned(), owned(p, "profile"));
    let params = p.get("params").cloned().unwrap_or_else(|| json!({}));
    let asked = on_client(cx, |client| {
        client.plugin_request(profile.as_deref(), &method, params)
    });
    let answer = async move {
        let waiting = asked?.ok_or("Hermes gateway unavailable")?;
        let closed = |_| Err("The connection closed before a reply".to_owned());
        waiting.recv().await.unwrap_or_else(closed)
    };
    reply_later(host, id, answer, window, cx);
}

/// A request names no gateway, or the one this window uses.
fn on_active_gateway(ws: &WingsWorkspace, p: &Value) -> bool {
    ["request", "target"].iter().all(|part| {
        let named = owned(&p[part], "connectionId");
        named.is_none_or(|id| id == ws.workspace.connection_id)
    })
}

/// The background operation for a message, if plugins may ask for it.
fn deferred(id: &str, p: &Value) -> Option<DeferredBridgeOp> {
    let id = id.to_owned();
    match text(p, "op") {
        "api" => Some(DeferredBridgeOp::Api {
            id,
            request: p.get("request")?.clone(),
        }),
        "pluginSocket" => {
            let target = p.get("target")?;
            Some(DeferredBridgeOp::MintWsTicket {
                id,
                socket: "plugin".to_owned(),
                connection_id: owned(target, "connectionId"),
                profile: owned(target, "profile"),
                plugin_id: Some(owned(target, "pluginId")?),
                path: owned(target, "path"),
            })
        }
        _ => {
            let method = text(p, "method");
            let args = p.get("args").and_then(Value::as_array)?.clone();
            BRIDGE_METHODS
                .contains(&method)
                .then(|| DeferredBridgeOp::BridgeCall {
                    id,
                    method: method.to_owned(),
                    args,
                    fallback_origin: None,
                })
        }
    }
}

fn answer_of(response: PortalBridgeToWeb) -> Answer {
    let (ok, value, error) = match response {
        PortalBridgeToWeb::ApiResponse {
            ok, body, error, ..
        } => (ok, body, error),
        PortalBridgeToWeb::BridgeResponse {
            ok, payload, error, ..
        } => (ok, payload, error),
        _ => (false, None, None),
    };
    if ok {
        Ok(value.unwrap_or(Value::Null))
    } else {
        Err(error.map_or_else(|| "Request failed".to_owned(), |e| e.message))
    }
}

fn run_deferred(
    ws: &WingsWorkspace,
    host: u64,
    id: String,
    op: DeferredBridgeOp,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    let origin = get(cx)
        .and_then(|h| h.running.as_ref())
        .map(|r| r.origin.clone());
    let (context, upstream) = (
        ws.secondary.bridge_context(origin.as_deref()),
        ws.secondary.upstream_arc(),
    );
    let revoked = match &op {
        DeferredBridgeOp::BridgeCall { method, args, .. } if method == "pluginFiles.revoke" => {
            args.first().and_then(Value::as_str).map(str::to_owned)
        }
        _ => None,
    };
    let work = move || answer_of(execute_deferred_bridge_op(&op, &context, upstream.as_ref()));
    cx.spawn_in(window, async move |weak, cx| {
        let done = run_off_thread("wings-plugin-op", work).await;
        let answer = done.unwrap_or_else(|| Err("Request failed".to_owned()));
        let _ = weak.update(cx, |_, cx| {
            with(cx, |h| {
                h.reply(host, &id, answer);
                if let Some(plugin) = revoked {
                    h.post("pluginFilesChanged", &json!({ "pluginId": plugin }));
                }
            });
        });
    })
    .detach();
}

fn lossy(path: PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

fn select_paths(host: u64, id: String, options: &Value, window: &mut Window, cx: &mut Cx<'_>) {
    if os_denied() {
        return with(cx, |h| h.reply(host, &id, Ok(json!([]))));
    }
    let picked = cx.prompt_for_paths(parse_path_prompt_options(options));
    let answer = async move {
        let paths = picked.await.ok().and_then(Result::ok).flatten();
        let paths: Vec<_> = paths.into_iter().flatten().map(lossy).collect();
        Ok(json!(paths))
    };
    reply_later(host, id, answer, window, cx);
}

fn select_save_path(host: u64, id: String, options: &Value, window: &mut Window, cx: &mut Cx<'_>) {
    if os_denied() {
        return with(cx, |h| h.reply(host, &id, Ok(Value::Null)));
    }
    let (folder, name) = parse_save_prompt_target(options);
    let picked = cx.prompt_for_new_path(&folder, name.as_deref());
    let answer = async move {
        let path = picked.await.ok().and_then(Result::ok).flatten();
        Ok(json!(path.map(lossy)))
    };
    reply_later(host, id, answer, window, cx);
}

/// `ctx.files.request`: the user picks the folder, and only that folder is granted.
fn request_folder(
    ws: &WingsWorkspace,
    host: u64,
    id: String,
    p: &Value,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    let args = p.get("args").and_then(Value::as_array);
    let prompt = plugin_files::prepare_plugin_files_request(args.map_or(&[], Vec::as_slice));
    let prompt = match prompt {
        Ok(prompt) => prompt,
        Err(error) => return with(cx, |h| h.reply(host, &id, Ok(error.to_json()))),
    };
    let dir = bridge_ops::store_dir(ws.secondary.upstream());
    let grants = (!os_denied())
        .then(|| plugin_files::PluginFileGrantsStore::open_or_default(dir))
        .flatten();
    let Some(grants) = grants else {
        let answer = json!({ "ok": false, "error": "unavailable" });
        return with(cx, |h| h.reply(host, &id, Ok(answer)));
    };
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(prompt.title.into()),
    });
    let plugin = prompt.plugin_id;
    cx.spawn_in(window, async move |weak, cx| {
        let folder = picked.await.ok().and_then(Result::ok).flatten();
        let folder = folder.and_then(|paths| paths.into_iter().next());
        let owner = plugin.clone();
        let finish =
            move || plugin_files::finish_plugin_files_request(&grants, &owner, folder.as_deref());
        let done = run_off_thread("wings-plugin-files", finish).await;
        let answer = done.unwrap_or_else(|| json!({ "ok": false, "error": "unavailable" }));
        let _ = weak.update(cx, |_, cx| {
            with(cx, |h| {
                let granted = answer.get("folder").is_some_and(|f| !f.is_null());
                h.reply(host, &id, Ok(answer));
                if granted {
                    h.post("pluginFilesChanged", &json!({ "pluginId": plugin }));
                }
            });
        });
    })
    .detach();
}
