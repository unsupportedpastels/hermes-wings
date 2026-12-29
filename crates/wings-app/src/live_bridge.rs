//! Secondary-surface bridge pump and lazy link-preview fetchers for [`WingsWorkspace`].
#[cfg(test)]
use crate::globals::WebViewHostGlobal;
use crate::globals::{ProtocolClientGlobal, sync_window_appearance};
pub(crate) use crate::live_bridge_helpers::{
    HostOpReplyTarget, deliver_host_op_reply, parse_save_prompt_target,
};
use crate::live_bridge_helpers::{
    bridge_resp_removed_count, ensure_watch_event_pump, first_str, handle_clipboard_op,
    handle_signal_deep_link_ready, is_plugin_job_op, owned_host_op_target,
    parse_path_prompt_options, plugin_files_revoke_target, post_bridge_if_mounted,
    should_reveal_host_path, spawn_plugin_files_request, try_parse_host_op,
    try_parse_ui_bridge_call, validate_host_open_path,
};
#[cfg(test)]
pub(crate) use crate::live_bridge_helpers::{
    current_host_op_target, validate_host_open_path_against,
};
use crate::live_client::{gateway_bridge_mode, redact_display_url};
use crate::upstream::bridge_ops::{themes, try_spawn_blocking_bridge_call as try_spawn_blocking};
#[cfg(test)]
use crate::upstream::connection_store::now_epoch_ms;
use crate::upstream::{
    GatewayPortalUpstream as Up, connection_store::PendingConnectionApply as Pca,
    next_pending_apply_tag, with_pending_apply_tag,
};
use crate::workspace::{ConnectionMode, DEFAULT_GATEWAY_URL, WingsWorkspace};
use crate::{prefs::prefs_aux, runtime::sanitize_error_message};
#[path = "native_notify.rs"]
pub(crate) mod native_notify;
#[path = "plugin_chrome_bridge.rs"]
pub(crate) mod plugin_chrome_bridge;
#[path = "sidebar_style_glue.rs"]
pub(crate) mod sidebar_style_glue;
#[cfg(test)]
use gpui::App;
use gpui::{BackgroundExecutor as Bg, BorrowAppContext, Context, Window};
#[cfg(test)]
use std::collections::HashMap;
use std::{path::Path, path::PathBuf, sync::Arc, time::Instant};
#[cfg(test)]
use wings_protocol::link_previews::{GitHubPrPreview, LinearIssuePreview};
use wings_shell::model::{NavDestination, ToastTone};
#[cfg(test)]
use wings_transcript::{format_short_relative_time as rel_time, model::LinkHoverState};
use wings_ui::PortalAccent;
#[cfg(test)]
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::bridge::{PortalBridgeFromWeb, ToastKind};
use wings_webview::wipe;
use wings_webview::{
    BridgeContext, BridgeDispatchAction, DeferredBridgeOp as DefOp, PortalBridgeToWeb,
    bridge_ok_response, embed::validate_external_url, execute_deferred_bridge_op,
    guards::real_web_view_denied,
};
use {serde_json::Value, serde_json::json, wings_protocol::api::Connection};
#[cfg(test)]
const MAX_PREVIEW_CACHE: usize = 256;
type Ws = WingsWorkspace;
type WsCx<'a> = Context<'a, Ws>;
type Tgt = Option<HostOpReplyTarget>;
type Rx = async_channel::Receiver<Value>;
pub(crate) type DefWork = Result<gpui::Task<PortalBridgeToWeb>, (String, Rx)>;
fn writes_pending_apply(op: &DefOp) -> bool {
    const M: &str = "applyConnectionConfig|oauthLoginConnectionConfig|connections.setPrimary";
    matches!(op, DefOp::BridgeCall { method, .. } if M.split('|').any(|k| k == method))
}
#[cfg(test)]
pub(crate) fn start_deferred(op: DefOp, ctx: BridgeContext, up: Arc<Up>, bg: &Bg) -> DefWork {
    start_deferred_tagged(op, ctx, up, bg, next_pending_apply_tag())
}
pub(crate) fn spawn_blocking_thread<T: Send + 'static>(
    name: &'static str,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<async_channel::Receiver<T>> {
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name(name.into());
    b.spawn(move || _ = tx.send_blocking(work())).map(|_| rx)
}
pub(crate) async fn run_off_thread<T: Send + 'static>(
    name: &'static str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let rx = spawn_blocking_thread(name, work).ok()?;
    #[cfg(test)]
    let out = rx.recv_blocking().ok();
    #[cfg(not(test))]
    let out = rx.recv().await.ok();
    out
}
fn deferred_worker_err(op: &DefOp) -> PortalBridgeToWeb {
    let e = json!({"code": "bridge_worker_failed", "message": "Bridge worker failed."});
    let (k, id) = match op {
        DefOp::Api { id, .. } => ("host.apiResponse", id),
        DefOp::MintWsTicket { id, .. } | DefOp::BridgeCall { id, .. } => {
            ("host.bridgeResponse", id)
        }
    };
    let v = json!({"type": k, "payload": {"id": id, "ok": false, "error": e}});
    serde_json::from_value(v).unwrap_or_else(|_| bridge_ok_response(id, json!({"ok": false})))
}
fn start_deferred_tagged(op: DefOp, ctx: BridgeContext, up: Arc<Up>, bg: &Bg, tag: u64) -> DefWork {
    if let DefOp::BridgeCall {
        id, method, args, ..
    } = &op
        && let Some(rx) = with_pending_apply_tag(tag, || try_spawn_blocking(&up, method, args))
    {
        return Err((id.clone(), rx));
    }
    let fb = deferred_worker_err(&op);
    Ok(bg.spawn(async move {
        let f = move || {
            let mut op = op;
            let run = || execute_deferred_bridge_op(&op, &ctx, up.as_ref());
            let response = with_pending_apply_tag(tag, run);
            wipe::op(&mut op);
            response
        };
        run_off_thread("wings-bridge-op", f).await.unwrap_or(fb)
    }))
}
pub(crate) fn os_denied() -> bool {
    real_web_view_denied() || wings_platform::real_web_view_denied()
}
fn strip_ctrl(s: String) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}
impl WingsWorkspace {
    /// Drains inbound secondary-surface bridge messages on the UI thread into the host.
    pub(crate) fn ensure_bridge_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.secondary
            .window_id
            .get_or_insert(window.window_handle().window_id());
        if self.bridge_pump_started {
            return;
        }
        self.bridge_pump_started = true;
        sidebar_style_glue::hydrate_at(self, None);
        native_notify::attach_window(self, window, cx);
        crate::plugin_host::attach(self, window, cx);
        let rx = self.secondary.bridge_receiver();
        cx.spawn_in(window, async move |weak, cx| {
            while let Ok(mut msg) = rx.recv().await {
                let res = weak.update_in(cx, |this, window, cx| {
                    this.process_bridge_message(&msg.handler, &msg.payload, window, cx)
                });
                wipe::payload(&mut msg.payload);
                let res = res.map(|mut read| read.iter_mut().for_each(wipe::message));
                if res.is_err() {
                    break;
                }
            }
        })
        .detach();
        ensure_watch_event_pump(cx);
    }
    /// Synchronizes active workspace scope into [`SecondarySurfaceHost`].
    pub(crate) fn sync_secondary_context(&mut self) {
        let origin = self.gateway_url.as_deref().unwrap_or("");
        let prof = crate::remote_tabs::home_profile(self).to_owned();
        let cid = self.workspace.connection_id.clone();
        let mode = gateway_bridge_mode(self.gateway_url.as_deref());
        self.secondary.upstream().set_own_connection_id(&cid);
        self.secondary.set_bridge_context(origin, prof, cid, mode);
        self.secondary.skin = self.skin.clone();
        self.secondary.sidebar_style = self.workspace.sidebar.sidebar_style;
        self.secondary
            .shared_prefs
            .sync_status_bar(self.shell.status_bar_open, &self.shell.hidden_items);
    }
    /// Handles a single raw inbound bridge message, deferring blocking upstream calls off-thread.
    pub fn process_bridge_message(
        &mut self,
        handler: &str,
        payload: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PortalBridgeFromWeb> {
        self.sync_secondary_context();
        if let Some(host_op) = try_parse_host_op(handler, payload) {
            let target = owned_host_op_target(&self.secondary, cx)?;
            self.handle_bridge_host_op(&host_op, Some(target), window, cx);
            return Some(host_op);
        }
        if let Some(ui_call) = try_parse_ui_bridge_call(handler, payload) {
            let target = owned_host_op_target(&self.secondary, cx)?;
            if let PortalBridgeFromWeb::BridgeCall { id, method, args } = &ui_call {
                if method == "pluginFiles.request" {
                    spawn_plugin_files_request(self, id, args, Some(target), window, cx);
                } else {
                    handle_signal_deep_link_ready(&self.secondary, id, Some(target), cx);
                }
            }
            return Some(ui_call);
        }
        use crate::workspace_actions::browser_pane::{
            GuestOpenLinkOutcome, try_handle_guest_open_link,
        };
        match try_handle_guest_open_link(self, handler, payload, window, cx) {
            GuestOpenLinkOutcome::Handled(open) => return Some(open),
            GuestOpenLinkOutcome::Rejected => return None,
            GuestOpenLinkOutcome::NotOpenLink => {}
        }
        if let Some(res) = crate::workspace_actions::browser_pane::bot_screen::try_handle_bridge(
            self, handler, payload, window, cx,
        ) {
            return res;
        }
        crate::plugin_host::settings::follow(self, payload, window, cx);
        if let Some(res) = plugin_chrome_bridge::try_handle_bridge(self, handler, payload, cx)
            .or_else(|| crate::live_bridge_ext::try_handle(self, handler, payload, window, cx))
        {
            return res;
        }
        let (action, ctx) = self
            .secondary
            .begin_dispatch_bridge_payload(handler, payload, cx)?;
        let (parsed, was_immediate) = match action {
            BridgeDispatchAction::Immediate(msg) => (msg, true),
            BridgeDispatchAction::Defer {
                message,
                surface,
                surface_generation: sg,
                op,
            } => {
                let g = self.live.connection_generation;
                let (up, bg) = (self.secondary.upstream_arc(), cx.background_executor());
                let (tag, direct) = (next_pending_apply_tag(), writes_pending_apply(&op));
                let _ = direct.then(|| up.reserve_deferred_apply(tag));
                let revoke_pid = plugin_files_revoke_target(&op);
                let plugin_job = is_plugin_job_op(&op);
                let font = crate::text_prefs::font_in_save(self, &op, cx);
                let saved_cfg = crate::config_save::in_save(self, &op, cx);
                let work = start_deferred_tagged(op, ctx, up, bg, tag);
                cx.spawn_in(window, async move |weak, cx| {
                    let (resp, ok_rx) = match work {
                        Err((id, rx)) => {
                            let r = rx.recv().await;
                            let ok = r.is_ok();
                            let fb = || {
                                if plugin_job {
                                    json!({"ok": false, "error": "unavailable"})
                                } else {
                                    json!({"ok": false, "code": null, "state": null, "iss": null, "error": "OAuth callback waiter failed"})
                                }
                            };
                            (bridge_ok_response(&id, r.unwrap_or_else(|_| fb())), ok)
                        }
                        Ok(t) => (t.await, true),
                    };
                    let revoked = revoke_pid.filter(|_| bridge_resp_removed_count(&resp) > 0);
                    let _ = weak.update_in(cx, |this, w, cx| {
                        crate::text_prefs::font_saved(font, &resp, cx);
                        crate::config_save::saved(saved_cfg, &resp, cx);
                        let ok = this.secondary.deliver_bridge_response(surface, sg, resp, cx);
                        if ok && let Some(plugin_id) = revoked {
                            let msg = PortalBridgeToWeb::PluginFilesChanged { plugin_id };
                            post_bridge_if_mounted(cx, msg);
                        }
                        crate::default_agent::announce(cx);
                        crate::server_label::refresh_if_changed(this, cx);
                        let up = this.secondary.upstream();
                        let p = up.take_pending_connection_apply_for(tag, direct);
                        let live = ok_rx && ok && this.live.connection_generation == g;
                        if live && let Some(pending) = p {
                            this.finish_pending_bridge_reconnect(pending, w, cx);
                        }
                    });
                })
                .detach();
                (message, false)
            }
        };
        use PortalBridgeFromWeb as F;
        match &parsed {
            F::NavigateToChat {
                session_id,
                profile,
                ..
            } => {
                let prof = profile.as_deref().filter(|p| !p.trim().is_empty());
                if prof.is_some() || session_id.is_some() {
                    let _ = (self.cancel_voice(), self.flush_live_draft(cx));
                }
                let live = self.is_live_mode() && cx.has_global::<ProtocolClientGlobal>();
                match (prof, session_id.as_deref(), live) {
                    (Some(p), Some(id), true) => {
                        use crate::secondary::bridge_push_glue::open_page_chat;
                        if !open_page_chat(self, p, id, &parsed, cx) {
                            return Some(parsed);
                        }
                        self.sync_live_after(window, cx);
                    }
                    (Some(p), None, true) => {
                        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.new_agent_tab(p));
                        self.sync_live_after(window, cx);
                    }
                    (Some(p), _, false) => {
                        self.workspace.select_agent(p, Some(&mut self.shell));
                        if let Some(id) = session_id.as_deref() {
                            self.workspace
                                .select_session(Some(id), Some(&mut self.shell));
                        }
                    }
                    (None, Some(id), true) => {
                        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                            g.0.open_session_in_place(id)
                        });
                        self.sync_live_after(window, cx);
                    }
                    (None, Some(id), false) => {
                        self.workspace
                            .select_session(Some(id), Some(&mut self.shell));
                    }
                    (None, None, _) => {}
                }
                self.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
            }
            F::Escape {} => crate::page_focus::escape(self, window, cx),
            F::CloseRequested { .. } => {
                self.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
            }
            F::Toast {
                kind,
                title,
                message,
                ..
            } => {
                let tone = match kind {
                    ToastKind::Info => ToastTone::Neutral,
                    ToastKind::Success => ToastTone::Success,
                    ToastKind::Warning => ToastTone::Warning,
                    ToastKind::Error => ToastTone::Danger,
                };
                self.push_toast(
                    title.as_deref().unwrap_or("Portal"),
                    Some(message.clone()),
                    tone,
                );
                cx.notify();
            }
            F::BridgeCall { method, args, .. } if method == "uiPreferences.write" => {
                if self.apply_guest_ui_preferences(args, window, cx) {
                    cx.notify();
                }
            }
            F::BridgeCall { method, args, .. } if crate::text_prefs::on_call(method, args, cx) => {}
            F::BridgeCall { method, args, .. }
                if was_immediate && method == "pluginDecisions.write" =>
            {
                let _ = crate::plugin_decisions::handle_bridge(method, args);
            }
            F::OpenExternal { url, .. } => {
                let l = self.secondary.upstream().take_last_open_external_error();
                let err = validate_external_url(url).map_or_else(|e| Some(e.to_string()), |()| l);
                if let Some(err) = err {
                    self.push_open_external_failure(url, &err, cx);
                }
                cx.notify();
            }
            F::Ready { .. } => {
                if let Some(g) = self.secondary.reveal.note_ready() {
                    let delay = crate::secondary::reveal::READY_FALLBACK;
                    self.secondary.reveal.schedule(g, delay, window, cx);
                }
                cx.notify();
            }
            F::ThemeReported { .. } => {
                if let Some(g) = self.secondary.reveal.note_theme_reported() {
                    let delay = crate::secondary::reveal::REVEAL_SETTLE;
                    self.secondary.reveal.schedule(g, delay, window, cx);
                }
            }
            F::Dirty { .. } | F::ApiRequest { .. } => cx.notify(),
            _ => {}
        }
        Some(parsed)
    }
    /// Logs an external link that did not open and says so. The address itself only goes on screen.
    pub(crate) fn push_open_external_failure(&mut self, url: &str, err: &str, cx: &mut WsCx<'_>) {
        let (su, se) = self.format_open_external_failure(url, err, cx);
        eprintln!("hermes-wings: open_external failed for {su}: {se}");
        if validate_external_url(url).is_ok() {
            return crate::open_failed::show(self, url, false, cx);
        }
        if crate::open_failed::reveal_file(self, url, cx) {
            return;
        }
        self.push_toast("Blocked link", Some(se), ToastTone::Warning);
    }
    fn format_open_external_failure(&self, u: &str, e: &str, cx: &WsCx<'_>) -> (String, String) {
        let s = |r, f: &str| self.sanitize_toast_err(r, cx).unwrap_or_else(|| f.into());
        let (du, fb) = (redact_display_url(u), "Could not open external link.");
        (strip_ctrl(s(&du, "")), strip_ctrl(s(e, fb)))
    }
    #[cfg(test)]
    pub(crate) fn apply_pending_bridge_reconnect(&mut self, w: &mut Window, cx: &mut WsCx<'_>) {
        if let Some(p) = self.secondary.upstream().take_pending_connection_apply() {
            self.finish_pending_bridge_reconnect(p, w, cx);
        }
    }
    fn finish_pending_bridge_reconnect(&mut self, pending: Pca, w: &mut Window, cx: &mut WsCx<'_>) {
        let raw_url = pending.url.trim();
        let url = if pending.mode.eq_ignore_ascii_case("local") && raw_url.is_empty() {
            DEFAULT_GATEWAY_URL.to_owned()
        } else {
            raw_url.to_owned()
        };
        if url.is_empty() {
            return;
        }
        let display_url = crate::ssh_machine::shown(&url);
        let mut conn = Connection::default();
        (conn.url, conn.token) = (url, pending.token);
        (conn.oauth, conn.profile) = (pending.oauth, pending.profile);
        let (gi, ti) = (&self.gateway_input, &self.token_input);
        gi.update(cx, |i, c| i.set_text(display_url, c));
        ti.update(cx, |i, c| i.set_text(String::new(), c));
        let from_settings = self.shell.active_nav == NavDestination::Settings;
        self.connect_connection(conn, w, cx);
        if from_settings && self.connection_mode == ConnectionMode::Connecting {
            self.live.navigate_to_chats_on_online = true;
        }
        self.sync_secondary_context();
        self.secondary.notify_connection_changed(cx);
    }
    pub(crate) fn handle_bridge_host_op(
        &mut self,
        msg: &PortalBridgeFromWeb,
        target: Tgt,
        window: &mut Window,
        cx: &mut WsCx<'_>,
    ) {
        use PortalBridgeFromWeb as F;
        let reply = match msg {
            F::Clipboard { id, op, .. } if op == "saveImage" => {
                return themes::spawn_save_clipboard_image(self, id, target, window, cx);
            }
            F::Clipboard { id, op, text: t } => (id, handle_clipboard_op(op, t.as_deref(), cx)),
            F::Dialog { id, .. } if os_denied() => (id, json!({ "ok": false, "canceled": true })),
            F::Dialog { id, op, options } => match op.as_str() {
                "selectPaths" => return spawn_select_paths(id, options, target, window, cx),
                "selectSavePath" | "saveTextFileAs" => {
                    return spawn_save_path(
                        self,
                        id,
                        op == "saveTextFileAs",
                        options,
                        target,
                        window,
                        cx,
                    );
                }
                "saveGatewayFile" | "saveImageFromUrl" => {
                    return themes::spawn_save_remote(
                        self,
                        id,
                        op == "saveGatewayFile",
                        options,
                        target,
                        window,
                        cx,
                    );
                }
                "revealPath" | "openDir" => {
                    let is_dir = op == "openDir";
                    let raw = options.get("path").and_then(Value::as_str).unwrap_or("");
                    let r = match validate_host_open_path(raw, is_dir) {
                        Ok(p) => {
                            if should_reveal_host_path(op, Path::new(raw.trim()), &p) {
                                cx.reveal_path(&p)
                            } else {
                                cx.open_with_system(&p)
                            };
                            json!({ "ok": true })
                        }
                        Err(error) => json!({ "ok": false, "error": error }),
                    };
                    (id, r)
                }
                _ => (id, json!({ "ok": false, "unsupported": true })),
            },
            F::Notify { id, payload } => {
                let title = first_str(payload, &["title"]).unwrap_or("Portal");
                let body = first_str(payload, &["body", "message"]).map(str::to_owned);
                self.push_toast(title, body, ToastTone::Neutral);
                let ok = native_notify::dispatch_from_bridge(self, payload, window, cx);
                cx.notify();
                (id, json!({ "ok": ok }))
            }
            _ => return,
        };
        deliver_host_op_reply(&self.secondary, target, reply.0, reply.1, cx);
    }
    fn apply_theme_accent(&mut self, accent: PortalAccent, cx: &mut Context<Self>) -> bool {
        if self.theme.accent == accent {
            return false;
        }
        self.theme = self.theme.with_accent(accent);
        self.theme.set_global(cx);
        true
    }
    fn commit_guest_theme_change(&mut self, cx: &mut Context<Self>) {
        sync_window_appearance(self.theme, cx);
        self.secondary.sync_theme(self.theme, cx);
        crate::theme_glue::commit(self, cx);
    }
    fn apply_guest_ui_preferences(&mut self, a: &[Value], w: &Window, cx: &mut WsCx<'_>) -> bool {
        self.apply_guest_ui_preferences_at(a, w, cx, None)
    }
    pub(crate) fn apply_guest_ui_preferences_at(
        &mut self,
        a: &[Value],
        w: &Window,
        cx: &mut WsCx<'_>,
        pp: Option<&Path>,
    ) -> bool {
        use prefs_aux as pa;
        let Some(first) = a.first().and_then(Value::as_object) else {
            return false;
        };
        let values = first
            .get("values")
            .and_then(Value::as_object)
            .unwrap_or(first);
        if first.get("seed").and_then(Value::as_bool) == Some(true) {
            crate::theme_glue::seed_installed(self, values, pp, cx);
            return false;
        }
        let mut acc = None;
        let mut changed = crate::theme_glue::apply_prefs(self, values, pp, cx);
        let ap = values
            .get(pa::PORTAL_ACCENT_PREF_KEY)
            .and_then(pa::parse_portal_accent_value);
        if let Some((a, p)) = ap {
            acc = Some(p);
            changed |= self.apply_theme_accent(a, cx);
        }
        let auto = values
            .get(pa::COMPOSER_AUTOPREDICT_PREF_KEY)
            .and_then(pa::parse_composer_autopredict_write);
        let hide_tl = values
            .get(pa::HIDE_THREAD_TIMELINE_PREF_KEY)
            .and_then(pa::parse_hide_thread_timeline_write);
        let always_ext = values
            .get(pa::ALWAYS_EXTERNAL_LINKS_PREF_KEY)
            .and_then(pa::parse_always_external_links_write);
        let sidebar_style = values
            .get(pa::PORTAL_SIDEBAR_STYLE_PREF_KEY)
            .and_then(pa::parse_sidebar_style_write);
        if changed {
            self.commit_guest_theme_change(cx);
        }
        crate::prompt_suggestion_glue::apply_autopredict_pref(self, auto, cx);
        if let Some(hide) = hide_tl {
            crate::workspace::workspace_scroll::timeline_glue::apply_hide_pref(self, hide, cx);
        }
        if let Some(ext) = always_ext {
            crate::workspace_actions::browser_pane::apply_always_external_links_pref(self, ext, cx);
        }
        if let Some(style) = sidebar_style {
            sidebar_style_glue::apply_pref(self, style, cx);
        }
        if self.options.state_preset.is_none() {
            if let Some(p) = acc {
                pa::persist_portal_accent_at(pp, p);
            }
            if let Some(e) = auto {
                pa::persist_composer_autopredict_at(pp, e);
            }
            if let Some(h) = hide_tl {
                pa::persist_hide_thread_timeline_at(pp, h);
            }
            if let Some(ext) = always_ext {
                pa::persist_bool_at(pp, pa::ALWAYS_EXTERNAL_LINKS_KEY, ext);
            }
            if let Some(style) = sidebar_style {
                pa::persist_sidebar_style_at(pp, style);
            }
        }
        pa::prefs_shared::apply_guest_shared_and_status_prefs_at(self, values, pp, cx);
        let _ = native_notify::apply_guest_pref_at(self, values, pp, cx);
        let _ =
            crate::workspace::prefs_hydrate::apply_live_shared_pref_to_workspace(self, values, cx);
        crate::settings_windows::spread(values, pp, w, cx);
        changed
    }
    #[cfg(test)]
    fn preview_conn(&self, cx: &WsCx<'_>) -> Option<Connection> {
        let ok = self.connection_mode == ConnectionMode::Connected && !os_denied();
        ok.then(|| {
            cx.try_global::<ProtocolClientGlobal>()?
                .0
                .profile_rest_account()
        })
        .flatten()
    }
    #[cfg(test)]
    fn spawn_preview(
        &mut self,
        req: String,
        fut: impl Future<Output = PreviewReply> + 'static,
        cx: &mut WsCx<'_>,
    ) {
        let g = self.live.connection_generation;
        cx.spawn(async move |weak, cx| {
            let reply = fut.await;
            let _ = weak.update(cx, |this, cx| {
                let (same, stale) = (this.live.connection_generation == g, this.is_stale_conn(g));
                let (l, tr) = (&mut this.live, &mut this.workspace.transcript);
                match reply {
                    PreviewReply::Pr(res) => {
                        if same {
                            let _ = (l.in_flight_pr.remove(&req), tr.pr_loading.remove(&req));
                        }
                        if !stale && let Ok((c, mut p)) = res {
                            p.updated_at = fmt_rel(p.updated_at);
                            cache_preview(&mut tr.pr_previews, c, &req, p.clone());
                            if let LinkHoverState::GitHubPr(a, s) = &mut tr.active_hover
                                && *a == req
                            {
                                *s = Some(p);
                            }
                        }
                    }
                    PreviewReply::Linear(res) => {
                        if same {
                            let _ = (
                                l.in_flight_linear.remove(&req),
                                tr.linear_loading.remove(&req),
                            );
                        }
                        if !stale && let Ok((c, mut p)) = res {
                            p.updated_at = fmt_rel(p.updated_at);
                            cache_preview(&mut tr.linear_previews, c, &req, p.clone());
                            if let LinkHoverState::LinearIssue(a, s) = &mut tr.active_hover
                                && *a == req
                            {
                                *s = Some(p);
                            }
                        }
                    }
                }
                if same {
                    cx.notify();
                }
            });
        })
        .detach();
    }
    pub(crate) fn request_pr_preview(&mut self, key: &str, token: Option<u64>, cx: &mut WsCx<'_>) {
        crate::link_preview_glue::on_hover(
            self,
            wings_transcript::LinkKind::GitHubPr,
            key,
            token,
            cx,
        );
    }
    pub(crate) fn request_linear_preview(
        &mut self,
        key: &str,
        token: Option<u64>,
        cx: &mut WsCx<'_>,
    ) {
        let kind = wings_transcript::LinkKind::LinearIssue;
        crate::link_preview_glue::on_hover(self, kind, key, token, cx);
    }
}
#[cfg(test)]
fn fmt_rel(s: String) -> String {
    rel_time(&s, (now_epoch_ms() / 1_000) as i64).unwrap_or(s)
}
#[cfg(test)]
fn cache_preview<V: Clone>(map: &mut HashMap<String, V>, c: String, req: &str, val: V) {
    let add = usize::from(!map.contains_key(&c)) + usize::from(req != c && !map.contains_key(req));
    if map.len().saturating_add(add) > MAX_PREVIEW_CACHE {
        map.clear();
    }
    map.insert(c, val.clone());
    map.insert(req.to_owned(), val);
}
#[cfg(test)]
enum PreviewReply {
    Pr(Result<(String, GitHubPrPreview), String>),
    Linear(Result<(String, LinearIssuePreview), String>),
}
fn spawn_select_paths(id: &str, opts: &Value, t: Tgt, w: &mut Window, cx: &mut WsCx<'_>) {
    let (req_id, rx) = (
        id.to_owned(),
        cx.prompt_for_paths(parse_path_prompt_options(opts)),
    );
    cx.spawn_in(w, async move |weak, cx| {
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        let payload = match rx.await {
            Ok(Ok(Some(ps))) => {
                let paths: Vec<_> = ps.into_iter().map(s).collect();
                json!({ "ok": true, "canceled": paths.is_empty(), "paths": paths })
            }
            Ok(Err(_)) => json!({ "ok": false, "canceled": true, "paths": [] }),
            _ => json!({ "ok": true, "canceled": true, "paths": [] }),
        };
        let _ = weak.update_in(cx, |s, _, cx| {
            deliver_host_op_reply(&s.secondary, t, &req_id, payload, cx);
        });
    })
    .detach();
}
fn sanitize_save_error(raw: &str) -> String {
    let c = sanitize_error_message(raw, &[]);
    let fb = || "Could not save file.".into();
    if c.is_empty() { fb() } else { c }
}
const TOO_BIG_MSG: &str = "File exceeds the 25 MiB size limit.";
fn write_saved_text(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > themes::MAX_SAVE_BYTES {
        return Err(TOO_BIG_MSG.into());
    }
    themes::atomic_write_0600(path, bytes).map_err(|e| sanitize_save_error(&e.to_string()))
}
fn sanitize_save_reply(ws: &WingsWorkspace, err: &str, cx: &WsCx<'_>) -> Value {
    let fb = || "Could not save file.".into();
    save_text_err(&ws.sanitize_toast_err(err, cx).unwrap_or_else(fb))
}
fn save_text_err(error: &str) -> Value {
    json!({ "ok": false, "saved": false, "canceled": false, "error": error })
}
fn spawn_save_path(
    ws: &Ws,
    id: &str,
    st: bool,
    o: &Value,
    t: Tgt,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) {
    let content = if st {
        let text = o
            .get("content")
            .or_else(|| o.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if text.len() > themes::MAX_SAVE_BYTES {
            deliver_host_op_reply(&ws.secondary, t, id, save_text_err(TOO_BIG_MSG), cx);
            return;
        }
        Some(text.to_owned())
    } else {
        None
    };
    let (req_id, (dir, name)) = (id.to_owned(), parse_save_prompt_target(o));
    let rx = cx.prompt_for_new_path(&dir, name.as_deref());
    cx.spawn_in(w, async move |weak, cx| {
        let cancel = |ok| {
            let mut v = json!({ "ok": ok, "canceled": true, "path": null });
            if st {
                v["saved"] = json!(false);
            }
            v
        };
        let payload: Result<Value, String> = match rx.await {
            Ok(Ok(Some(p))) => match content {
                Some(text) => {
                    let (wp, ps) = (p.clone(), p.to_string_lossy().into_owned());
                    let r = run_off_thread("wings-save-text", move || {
                        write_saved_text(&wp, text.as_bytes())
                    })
                    .await;
                    let ok = r.unwrap_or_else(|| Err("Could not save file.".into()));
                    ok.map(|()| json!({ "ok": true, "saved": true, "canceled": false, "path": ps }))
                }
                None => Ok(json!({ "ok": true, "canceled": false, "path": p.to_string_lossy() })),
            },
            Ok(Err(_)) => Ok(cancel(false)),
            _ => Ok(cancel(true)),
        };
        let _ = weak.update_in(cx, |this, _, cx| {
            let reply = payload.unwrap_or_else(|e| sanitize_save_reply(this, &e, cx));
            deliver_host_op_reply(&this.secondary, t, &req_id, reply, cx);
        });
    })
    .detach();
}
#[cfg(test)]
mod audit_tests {
    use super::*;
    use crate::{RuntimeOptions, globals::register_globals, install_test_guards};
    use PortalBridgeToWeb as To;
    macro_rules! blk { ($($t:tt)*) => { $($t)* }; }
    #[gpui::test]
    fn audit_bridge_redaction_cache_and_guards(cx: &mut gpui::TestAppContext) {
        blk! {
            install_test_guards(); let (mut m, caller) = (HashMap::new(), std::thread::current().id()); for i in 0..MAX_PREVIEW_CACHE + 20 { cache_preview(&mut m, format!("c/{i}"), &format!("r/{i}"), i); assert!(m.len() <= MAX_PREVIEW_CACHE); } let (gtx, grx) = async_channel::bounded::<()>(1); let rx = spawn_blocking_thread("wings-bridge-op", move || { let _ = grx.recv_blocking(); let t = std::thread::current(); (t.id(), t.name().map(str::to_owned)) }).unwrap(); assert!(os_denied() && m.get("c/275") == Some(&(MAX_PREVIEW_CACHE + 19)) && rx.try_recv().is_err() && gtx.send_blocking(()).is_ok()); let (tid, name) = rx.recv_blocking().unwrap(); assert!(tid != caller && name.as_deref() == Some("wings-bridge-op"));
            let (mut opts, _) = (RuntimeOptions::default(), ()); opts.fixture_mode = true; cx.update(|cx| register_globals(cx, opts.clone(), None)); cx.add_window(|w, cx| Ws::new_for_options(opts, w, cx)).update(cx, |ws, _, cx| { let (t1, t2) = ("tok-card-77", "tok-conn-88"); ws.token_input.update(cx, |i, cx| i.set_text(t1, cx)); let mut c = Connection::default(); (c.url, c.token) = ("https://gw.test".into(), t2.into()); ws.secondary.upstream().set_connection(Some(c)); let (u, e) = ws.format_open_external_failure("https://u:pw@ex.test/tok-card-77/tok-conn-88/\x1b[31m\nX?t=1", "bad tok-card-77 tok-conn-88\x1b[0m\r\n", cx); assert!(["pw", t1, t2, "t=1", "\x1b", "\n", "\r"].iter().all(|s| !u.contains(s) && !e.contains(s))); let bad = sanitize_save_reply(ws, "denied /tmp/tok-card-77/tok-conn-88", cx); let s = bad["error"].as_str().unwrap_or(""); let em = sanitize_save_reply(ws, "   ", cx); ws.connection_mode = ConnectionMode::Connected; assert!(!s.contains(t1) && !s.contains(t2) && em["error"] == "Could not save file." && ws.preview_conn(cx).is_none()); }).unwrap(); let (api, bc, ws) = (DefOp::Api { id: "a".into(), request: json!({}) }, DefOp::BridgeCall { id: "b".into(), method: "getVersion".into(), args: vec![], fallback_origin: None }, DefOp::MintWsTicket { id: "w".into(), socket: "s".into(), connection_id: None, profile: None, plugin_id: None, path: None }); assert!(matches!(deferred_worker_err(&api), To::ApiResponse { ok: false, .. }) && matches!((deferred_worker_err(&bc), deferred_worker_err(&ws)), (To::BridgeResponse { ok: false, .. }, To::BridgeResponse { ok: false, .. }))); let t = cx.update(|c| start_deferred(bc, BridgeContext::default(), Arc::new(Up::offline()), c.background_executor())).unwrap(); let (rtx, rrx) = async_channel::bounded(1); cx.spawn(async move |_| { let _ = rtx.try_send(t.await); }).detach(); cx.run_until_parked(); assert!(matches!(rrx.try_recv().unwrap(), To::BridgeResponse { ok: true, .. }));
        }
    }
}
#[cfg(test)]
#[path = "live_bridge_tests.rs"]
mod tests;
