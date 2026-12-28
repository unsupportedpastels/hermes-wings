//! Remote-setup sub-flow behind one button: find out how the machine wants to be signed in to,
//! sign in, check the connection over HTTP and WebSocket, save it and open it.
//!
//! The probe mirrors `apps/desktop/src/components/remote-setup/use-remote-probe.ts`. Unlike
//! Hermes Desktop, the check is not a step of its own: nothing is saved or opened without it,
//! and nobody has to ask for it.

use super::{
    FirstRunScreen, PersistPaths, ProbeStatus, RemoteAuthMode, RemotePayloadKey, copy,
    is_effectively_open, local, spawn_bg, ssh,
};
use crate::connect_card::{clean_url, persist_connection_to, sync_connection_store};
use crate::runtime::{open_credential_store, sanitize_error_message};
use crate::upstream::connection_store::ConnectionStore;
use crate::workspace::WingsWorkspace;
use gpui::{Context, Focusable, Window};
use std::sync::Arc;
use std::time::Duration;
use wings_i18n::generated::strings;
use wings_protocol::api::Connection;
use wings_protocol::credentials::CredentialStore;
use wings_protocol::local_gateway::clear_local_gateway;
use wings_protocol::remote_probe::{AuthProvider, DetectedAuth, ProbeResult, credentials_rejected};
use wings_protocol::signin;

type WsCx<'a> = Context<'a, WingsWorkspace>;
const PROBE_DEBOUNCE: Duration = Duration::from_millis(500);

/// Mirrors `apps/desktop/src/lib/remote-url.ts` `coerceRemoteUrlScheme`.
pub fn coerce_remote_url_scheme(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((scheme, _)) = trimmed.split_once("://") {
        let mut chars = scheme.chars();
        let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
        if valid {
            return trimmed.to_owned();
        }
    }
    format!("http://{trimmed}")
}

fn is_http_or_https(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Mirrors `apps/desktop/src/lib/desktop-remote-auth.ts` `deriveRemoteAuthProviderShape`.
pub(crate) fn derive_provider_shape(providers: &[AuthProvider]) -> (bool, String) {
    if providers.is_empty() {
        return (false, strings::BOOT_FAILURE_IDENTITY_PROVIDER.to_owned());
    }
    let is_password = providers.iter().all(|p| p.supports_password);
    let label = providers
        .iter()
        .map(|p| {
            let d = p.display_name.trim();
            if d.is_empty() { p.name.trim() } else { d }
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    let label = if label.is_empty() {
        strings::BOOT_FAILURE_IDENTITY_PROVIDER.to_owned()
    } else {
        label
    };
    (is_password, label)
}

pub(crate) fn open_remote(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    super::bind_inputs(ws, win, cx);
    ws.first_run.screen = FirstRunScreen::Remote;
    ws.first_run.local_waiting = false;
    ws.first_run.local_error = None;
    let h = ws.first_run.url_input.read(cx).focus_handle(cx);
    win.focus(&h, cx);
    cx.notify();
}

pub(crate) fn go_back(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    ws.first_run.invalidate_target();
    ws.live.login.cancel();
    ws.first_run.screen = FirstRunScreen::Choice;
    ws.first_run.local_error = None;
    let focus = ws.first_run.focus.clone();
    win.focus(&focus, cx);
    cx.notify();
}

/// Stops the sign-in or check that runs. The form stays as it is.
pub(crate) fn cancel(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    if !ws.first_run.busy() {
        return;
    }
    ws.live.login.cancel();
    ws.first_run.login_seq = ws.first_run.login_seq.wrapping_add(1);
    ws.first_run.signing_in = false;
    ws.first_run.invalidate_test();
    // The button that had the focus is gone; Enter on the panel starts again.
    let panel = ws.first_run.focus.clone();
    win.focus(&panel, cx);
    cx.notify();
}

/// The one button, and Enter: does whatever is still missing to open the machine.
pub(crate) fn submit(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    if !is_effectively_open(ws) || ws.first_run.busy() {
        return;
    }
    ws.first_run.error = None;
    let url = ws.first_run.current_url(cx);
    if url.is_empty() {
        ws.first_run.error = Some(strings::INSTALL_ENTER_URL_FIRST.to_owned());
        let field = ws.first_run.url_input.read(cx).focus_handle(cx);
        win.focus(&field, cx);
        cx.notify();
    } else if ssh::address(&url).is_some() {
        ssh::check(ws, win, cx);
    } else if ws.first_run.auth_resolved {
        proceed(ws, win, cx);
    } else {
        ask_then_proceed(ws, win, cx);
    }
}

/// Continues once it is known how the machine wants to be signed in to.
fn proceed(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    match ws.first_run.auth_mode {
        RemoteAuthMode::OAuth if !ws.first_run.oauth_connected => sign_in(ws, win, cx),
        RemoteAuthMode::Token if ws.first_run.current_token(cx).is_empty() => {
            ws.first_run.error = Some(copy::TOKEN_NEEDED.to_owned());
            let field = ws.first_run.token_input.read(cx).focus_handle(cx);
            win.focus(&field, cx);
            cx.notify();
        }
        _ => check(ws, win, cx),
    }
}

/// Marks the form as being checked. The returned ticket tells whether an answer still counts.
pub(super) fn begin(ws: &mut WingsWorkspace, cx: &mut WsCx<'_>) -> Ticket {
    ws.first_run.invalidate_test();
    ws.first_run.testing = true;
    cx.notify();
    Ticket {
        target: ws.first_run.target_seq,
        test: ws.first_run.test_seq,
        key: ws.first_run.payload_key(cx),
    }
}

/// One running check and the form it runs for.
pub(super) struct Ticket {
    target: u64,
    test: u64,
    pub(super) key: RemotePayloadKey,
}

impl Ticket {
    /// Ends the check. `false`: it was cancelled, the form changed, or the window connected
    /// elsewhere meanwhile, so the answer must be dropped.
    pub(super) fn finish(&self, ws: &mut WingsWorkspace, cx: &WsCx<'_>) -> bool {
        let st = &ws.first_run;
        if st.target_seq != self.target || st.test_seq != self.test {
            return false;
        }
        ws.first_run.testing = false;
        ws.first_run.payload_key(cx) == self.key && is_effectively_open(ws)
    }
}

pub(crate) fn on_url_changed(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    ws.live.login.cancel();
    ws.first_run.invalidate_target();
    let url = ws.first_run.current_url(cx);
    if !is_http_or_https(&url) {
        cx.notify();
        return;
    }
    ws.first_run.probe_status = ProbeStatus::Probing;
    let seq = ws.first_run.target_seq;
    let backend = Arc::clone(&ws.first_run.backend);
    cx.spawn_in(win, async move |weak, cx| {
        cx.background_executor().timer(PROBE_DEBOUNCE).await;
        let _ = weak.update_in(cx, |ws, w, cx| {
            if !ws.first_run.open || ws.first_run.target_seq != seq {
                return;
            }
            let probe_url = url.clone();
            let b = Arc::clone(&backend);
            spawn_bg(
                "wings-first-run-probe",
                w,
                cx,
                move || b.probe_remote(&probe_url),
                move |ws, out, _w, cx| {
                    if ws.first_run.target_seq != seq {
                        return;
                    }
                    if let Some(res) = out {
                        accept_probe(ws, res, cx);
                    } else {
                        ws.first_run.probe_status = ProbeStatus::Error;
                        cx.notify();
                    }
                },
            );
        });
    })
    .detach();
    cx.notify();
}

pub(crate) fn accept_probe(ws: &mut WingsWorkspace, result: ProbeResult, cx: &mut WsCx<'_>) {
    ws.first_run.invalidate_test();
    ws.first_run.probe_providers = result.providers;
    if !result.reachable {
        ws.first_run.probe_status = ProbeStatus::Error;
        ws.first_run.auth_resolved = false;
        cx.notify();
        return;
    }
    ws.first_run.probe_status = ProbeStatus::Done;
    match result.auth_mode {
        DetectedAuth::OAuth => {
            ws.first_run.auth_mode = RemoteAuthMode::OAuth;
            ws.first_run.auth_resolved = true;
        }
        DetectedAuth::Token => {
            ws.first_run.auth_mode = RemoteAuthMode::Token;
            ws.first_run.auth_resolved = true;
            ws.first_run.oauth_connected = false;
            ws.first_run.oauth_connection = None;
        }
        DetectedAuth::Unknown => {
            ws.first_run.auth_resolved = false;
        }
    }
    cx.notify();
}

/// Asks the machine how to sign in right away, then continues without another press.
fn ask_then_proceed(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    // Replaces the probe that waits for a pause in typing, or still runs.
    ws.first_run.target_seq = ws.first_run.target_seq.wrapping_add(1);
    ws.first_run.probe_status = ProbeStatus::Idle;
    let ticket = begin(ws, cx);
    let (backend, url) = (Arc::clone(&ws.first_run.backend), ticket.key.url.clone());
    spawn_bg(
        "wings-first-run-reprobe",
        win,
        cx,
        move || backend.probe_remote(&url),
        move |ws, out, w, cx| {
            if !ticket.finish(ws, cx) {
                return;
            }
            let res = out.unwrap_or_default();
            let reason = res.error.clone();
            accept_probe(ws, res, cx);
            if ws.first_run.auth_resolved {
                return proceed(ws, w, cx);
            }
            let msg = reason.unwrap_or_else(|| strings::SETTINGS_GATEWAY_PROBE_ERROR.to_owned());
            let msg = sanitize_error_message(&msg, &[]);
            ws.first_run.error = Some(copy::probe_failure(&msg));
        },
    );
}

/// Signs in with the browser. Coming back starts the check by itself.
fn sign_in(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    let url = ws.first_run.current_url(cx);
    let Some(origin) = signin::normalize_gateway_url(&url) else {
        ws.first_run.error = Some(copy::SIGN_IN_NEEDS_HTTPS.to_owned());
        return cx.notify();
    };
    ws.live.login.cancel();
    let Some(attempt) = ws.live.login.begin(&origin) else {
        ws.first_run.error = Some(sanitize_error_message(&ws.live.login.error, &[]));
        return cx.notify();
    };
    ws.first_run.invalidate_test();
    ws.first_run.signing_in = true;
    ws.first_run.login_seq = ws.first_run.login_seq.wrapping_add(1);
    let (target, seq) = (ws.first_run.target_seq, ws.first_run.login_seq);
    let attempt = Arc::new(attempt);
    let (worker, backend) = (Arc::clone(&attempt), Arc::clone(&ws.first_run.backend));
    spawn_bg(
        "wings-first-run-oauth",
        win,
        cx,
        move || backend.sign_in(&worker),
        move |ws, out, w, cx| {
            let res = out.unwrap_or_else(|| Err(String::new()));
            let conn = ws.live.login.finish(&attempt, res);
            if ws.first_run.target_seq != target || ws.first_run.login_seq != seq {
                return;
            }
            ws.first_run.signing_in = false;
            if let Some(c) = conn {
                ws.first_run.oauth_connected = true;
                ws.first_run.oauth_connection = Some(c);
                return check(ws, w, cx);
            }
            if !ws.live.login.error.is_empty() {
                ws.first_run.error = Some(sanitize_error_message(&ws.live.login.error, &[]));
            }
            cx.notify();
        },
    );
    cx.notify();
}

/// Checks the form over the same path a connection takes, then saves and opens it.
fn check(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    let ticket = begin(ws, cx);
    let (url, oauth) = (
        ticket.key.url.clone(),
        ticket.key.auth_mode == RemoteAuthMode::OAuth,
    );
    let conn = Connection {
        url: clean_url(&url),
        oauth,
        profile: "default".to_owned(),
        token: if oauth {
            let signed_in = ws.first_run.oauth_connection.as_ref();
            signed_in.map(|c| c.token.clone()).unwrap_or_default()
        } else {
            ticket.key.token.clone()
        },
    };
    let (backend, token) = (Arc::clone(&ws.first_run.backend), conn.token.clone());
    spawn_bg(
        "wings-first-run-test",
        win,
        cx,
        move || backend.test_remote(&url, oauth, &token),
        move |ws, out, w, cx| {
            if !ticket.finish(ws, cx) {
                return;
            }
            let failed = || Err(strings::SETTINGS_GATEWAY_TEST_FAILED.to_owned());
            match out.unwrap_or_else(failed) {
                Ok(_) => save_and_open(ws, conn, w, cx),
                Err(err) => {
                    if oauth && credentials_rejected(&err) {
                        // The same button signs in again.
                        ws.first_run.oauth_connected = false;
                        ws.first_run.oauth_connection = None;
                    }
                    ws.first_run.error = Some(sanitize_error_message(&err, &[&conn.token]));
                }
            }
            cx.notify();
        },
    );
}

pub(crate) fn persist_remote_to_paths(
    paths: &PersistPaths,
    conn: &Connection,
    store: &mut CredentialStore,
) -> Result<(), String> {
    if persist_connection_to(store, Some(&paths.last_path), conn).is_none() {
        return Err(strings::SETTINGS_GATEWAY_APPLY_FAILED.to_owned());
    }
    let mut cs = ConnectionStore::with_dir(paths.conn_dir.clone());
    sync_connection_store(&mut cs, conn);
    local::clear_local_mode_at(&paths.setup_mode_path);
    Ok(())
}

fn open_persist_store(paths: &PersistPaths) -> CredentialStore {
    if let Some(kc) = &paths.keychain {
        CredentialStore::with_keychain(paths.cred_dir.clone(), Arc::clone(kc))
    } else {
        open_credential_store(Some(paths.cred_dir.clone()))
    }
}

/// Saves a connection that passed its check and opens the workspace with it.
pub(super) fn save_and_open(
    ws: &mut WingsWorkspace,
    conn: Connection,
    win: &mut Window,
    cx: &mut WsCx<'_>,
) {
    if let Some(paths) = ws.first_run.active_persist_paths() {
        let mut store = open_persist_store(&paths);
        if let Err(err) = persist_remote_to_paths(&paths, &conn, &mut store) {
            ws.first_run.error = Some(sanitize_error_message(&err, &[&conn.token]));
            return;
        }
    }
    open(ws, conn, win, cx);
}

pub(super) fn open(ws: &mut WingsWorkspace, conn: Connection, win: &mut Window, cx: &mut WsCx<'_>) {
    clear_local_gateway();
    ws.first_run.token_input.update(cx, |i, cx| i.clear(cx));
    ws.connect_connection(conn, win, cx);
}
