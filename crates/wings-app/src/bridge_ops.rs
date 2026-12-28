//! Host-side `window.hermesDesktop.*` bridge handlers for [`super::GatewayPortalUpstream`].
//! Shapes match `519585b`; every error string is sanitized with `sanitize_error_message`.
#[path = "bridge_ops_logs.rs"]
mod bridge_ops_logs;
pub(crate) use bridge_ops_logs::handle_get_recent_logs;
#[path = "bridge_ops_oauth.rs"]
pub(super) mod bridge_ops_oauth;
#[path = "bridge_ops_plugin_jobs.rs"]
mod bridge_ops_plugin_jobs;
#[path = "bridge_ops_cloud.rs"]
pub(crate) mod cloud;
#[path = "bridge_ops_plugins.rs"]
pub mod plugins;
#[path = "bridge_ops_settings.rs"]
pub(crate) mod settings;
#[path = "bridge_ops_ssh.rs"]
mod ssh;
#[path = "bridge_ops_themes.rs"]
pub mod themes;
use super::{
    GatewayPortalUpstream, connection_store::opt_str as obj_str, connection_store::*,
    current_pending_apply_tag as cur_tag, with_pending_apply_tag as with_tag,
};
use crate::live_project::live_project_glue::version_status as vs;
use crate::runtime::{gateway_bridge_mode, sanitize_error_message};
use crate::{default_agent, default_folder, prefs::load_default_project_dir};
use bridge_ops_oauth::secret::{probe_secure_token_storage as secure_storage, spawn_set};
use bridge_ops_oauth::{oauth_denied as os_denied, ready_rx};
#[cfg(test)]
pub(crate) use bridge_ops_oauth::{test_has_mcp_listener, test_lock_mcp, test_open_mcp_listener};
pub(crate) use plugins::{default_project_dir_json, set_default_project_dir_with};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use wings_protocol::remote_probe::{self as rp, ProbeResult};
use wings_protocol::{credentials::normalize_base_url, remote_registry::ssh_config, signin};
type Rx = async_channel::Receiver<Value>;
type Up = GatewayPortalUpstream;
const MAX_OAUTH_LOGINS: usize = 8;
static MANAGED_UPD_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_OAUTH_LOGINS: AtomicUsize = AtomicUsize::new(0);
struct LoginSlot;
impl Drop for LoginSlot {
    fn drop(&mut self) {
        ACTIVE_OAUTH_LOGINS.fetch_sub(1, Ordering::AcqRel);
    }
}
/// Spawns blocking OAuth, secret-storage, version, or plugin calls on a bounded
/// OS thread so callers can `.await` without occupying GPUI's `background_executor`.
pub fn try_spawn_blocking_bridge_call(up: &Arc<Up>, method: &str, args: &[Value]) -> Option<Rx> {
    match method {
        "mcpOauth.wait" => Some(bridge_ops_oauth::spawn_wait(args)),
        "oauthLoginConnectionConfig" => Some(spawn_oauth_login(up, args)),
        "setSecretStorageEncryption" => Some(spawn_set(store_dir(up), args)),
        "getVersion" => vs::spawn_get_version(up, args, os_denied()),
        "probePluginRepo" | "installDesktopPlugin" => {
            Some(bridge_ops_plugin_jobs::spawn(method, args))
        }
        "testConnectionConfig" | "connections.test" => Some(settings::spawn_call(up, method, args)),
        m if wings_webview::is_settings_async_method(m) => {
            Some(settings::spawn_call(up, method, args))
        }
        _ => crate::bridge_ops_worker_sidecar::try_spawn(up, method, args),
    }
}
fn spawn_oauth_login(up: &Arc<Up>, args: &[Value]) -> Rx {
    let raw = arg_str(args, 0).unwrap_or("");
    let bad_id = |o| opt_id_field(o, "connectionId").is_err();
    let skip = os_denied() || signin::normalize_gateway_url(raw).is_none();
    if skip || args.get(1).and_then(Value::as_object).is_some_and(bad_id) {
        return ready_rx(handle_oauth_login(up, args));
    }
    let bump = |n| (n < MAX_OAUTH_LOGINS).then_some(n + 1);
    let slot = ACTIVE_OAUTH_LOGINS.try_update(Ordering::AcqRel, Ordering::Acquire, bump);
    if slot.is_err() {
        let m = "Too many browser sign-in attempts are already pending.";
        return ready_rx(oauth_err(raw, false, m));
    }
    let (tx, rx) = async_channel::bounded(1);
    let (up, args, raw) = (Arc::clone(up), args.to_vec(), raw.to_owned());
    let (tx_err, tag) = (tx.clone(), cur_tag());
    let b = std::thread::Builder::new().name("oauth-login".into());
    let ok = b.spawn(move || {
        let slot = LoginSlot;
        let val = with_tag(tag, || handle_oauth_login(&up, &args));
        drop(slot);
        let _ = tx.send_blocking(val);
    });
    if ok.is_err() {
        ACTIVE_OAUTH_LOGINS.fetch_sub(1, Ordering::AcqRel);
        let msg = "Cannot start browser sign-in worker.";
        let _ = tx_err.try_send(oauth_err(&raw, false, msg));
    }
    rx
}
/// Dispatches a `window.hermesDesktop.*` bridge call; returns `None` for fallback methods.
pub fn handle_bridge_call(up: &Up, method: &str, args: &[Value]) -> Option<Value> {
    let val = match method {
        "probeConnectionConfig" => handle_probe(args),
        "testConnectionConfig" => handle_test(up, args),
        "getConnectionConfig" => handle_get_config(up, args),
        "saveConnectionConfig" => handle_save_or_apply(up, args, false),
        "applyConnectionConfig" => handle_save_or_apply(up, args, true),
        "oauthLoginConnectionConfig" => handle_oauth_login(up, args),
        "oauthLogoutConnectionConfig" => handle_oauth_logout(up, args),
        "connections.list" => render_registry(up),
        "connections.save" => handle_conn_save(up, args),
        "connections.remove" => handle_conn_remove(up, args),
        "connections.setPrimary" => handle_conn_set_primary(up, args),
        "connections.setLastUsed" => handle_conn_set_last_used(up, args),
        "connections.updateManaged" => handle_conn_update_managed(up, args),
        "connections.test" => handle_conn_test(up, args),
        "getVersion" => vs::build_scoped_get_version(up, args, os_denied()),
        "getRecentLogs" => bridge_ops_logs::handle_get_recent_logs(args),
        "revealLogs" => bridge_ops_logs::handle_reveal_logs(),
        "getAgentRoster" => return up.get_roster_snapshot(),
        "profile.getDefault" | "profile.setDefault" => return default_agent::handle(method, args),
        "getProfileRoutes" => crate::secondary::bridge_push_glue::build_profile_routes(up, args),
        "sshConfigHosts" => json!({ "hosts": ssh_config::list_ssh_config_hosts() }),
        "sshResolveHost" => handle_ssh_resolve(args),
        "settings.getDefaultProjectDir" => default_project_dir_json(load_default_project_dir()),
        "settings.setDefaultProjectDir" => default_folder::set_from_settings(args),
        "themes.searchMarketplace" | "themes.fetchMarketplace" => themes::handle(method, args),
        "pluginFiles.grants" | "pluginFiles.revoke" | "pluginFiles.op" => {
            bridge_ops_plugin_jobs::handle_plugin_files(store_dir(up), method, args)
        }
        "probePluginRepo" | "installDesktopPlugin" => {
            bridge_ops_plugin_jobs::handle_sync(method, args)
        }
        _ => {
            return plugins::try_handle(method, args)
                .or_else(|| cloud::handle(up, method, args))
                .or_else(|| settings::handle(up, method, args))
                .or_else(|| crate::plugin_decisions::handle_bridge(method, args))
                .or_else(|| crate::bridge_ops_spellcheck::try_handle(method, args))
                .or_else(|| bridge_ops_oauth::try_handle_window(up, method, args))
                .or_else(|| crate::bridge_ops_ext::try_handle(up, method, args));
        }
    };
    Some(val)
}
fn handle_ssh_resolve(args: &[Value]) -> Value {
    let e = ssh_config::resolve_ssh_host(arg_str(args, 0).unwrap_or(""));
    json!({ "hostname": e.hostname, "identityFile": e.identity_file, "port": e.port, "user": e.user })
}
fn handle_probe(args: &[Value]) -> Value {
    let raw = arg_str(args, 0).unwrap_or("");
    let mut r = match probe_target(raw) {
        Ok(t) => rp::probe_remote_auth(&t, &[]),
        Err(e) => {
            let mut p = ProbeResult::default();
            (p.base_url, p.error) = (safe_url(raw), Some(e));
            p
        }
    };
    r.base_url = safe_url(&r.base_url);
    r.error = r.error.as_deref().map(|e| sanitize_error_message(e, &[]));
    r.to_desktop_json()
}
fn handle_test(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    let Some(obj) = args.first().and_then(Value::as_object) else {
        return test_err("", "Connection configuration payload is required.", &[]);
    };
    let mode = obj_str(obj, "mode").unwrap_or("remote");
    if mode.eq_ignore_ascii_case("ssh") {
        return ssh::test_form(obj);
    }
    let id = obj_str2(obj, "connectionId", "id");
    let profile = obj_str(obj, "profile").unwrap_or("");
    let raw_url = obj_str2(obj, "remoteUrl", "url").unwrap_or("");
    let raw_auth = obj_str2(obj, "remoteAuthMode", "authMode");
    let supplied = obj_str2(obj, "remoteToken", "token").unwrap_or("");
    let dir = store_dir(up);
    let saved = up.with_store(|s| match id {
        Some(i) => s.get(i),
        None => find_config(s.list(), profile),
    });
    if mode.eq_ignore_ascii_case("local") && raw_url.is_empty() {
        return test_local(up, "Enter a remote gateway URL to test.");
    }
    let url = if !raw_url.is_empty() {
        raw_url.to_owned()
    } else if let Some(e) = saved.as_ref().filter(|e| !e.url.is_empty()) {
        e.url.clone()
    } else {
        let fb = "Enter a valid http(s) gateway URL.";
        return test_err("", id.map_or(fb, |_| "Connection not found."), &[supplied]);
    };
    let target = match normalize_remote_url(&url) {
        Ok(u) => u,
        Err(e) => return test_err(&url, &e, &[supplied]),
    };
    let norm_a = raw_auth.map(|m| normalize_auth_mode(mode, Some(m)));
    let auth = norm_a.or_else(|| saved.as_ref().map(|e| e.auth_mode.clone()));
    let auth = auth.unwrap_or_else(|| "token".into());
    let oauth = auth == "oauth";
    let sup = (!supplied.is_empty()).then(|| supplied.to_owned());
    let load = || load_token_in(dir.as_deref(), &target, oauth);
    let token = sup.or_else(load).unwrap_or_default();
    run_test(&target, oauth, &token)
}
fn test_local(up: &GatewayPortalUpstream, msg: &str) -> Value {
    match up.active_connection() {
        Some(c) if !c.url.is_empty() => run_test(&c.url, c.oauth, &c.token),
        _ => test_err("", msg, &[]),
    }
}
fn run_test(url: &str, oauth: bool, token: &str) -> Value {
    let target = match probe_target(url) {
        Ok(u) => u,
        Err(e) => return test_err(url, &e, &[token]),
    };
    match rp::test_remote_connection(&target, oauth, token, &[]) {
        Ok(mut r) => {
            r.base_url = safe_url(&r.base_url);
            r.to_desktop_json()
        }
        Err(e) => test_err(url, &e, &[token]),
    }
}
fn test_err(url: &str, msg: &str, secrets: &[&str]) -> Value {
    json!({ "ok": false, "reachable": false, "baseUrl": safe_url(url), "version": null, "error": sanitize_error_message(msg, secrets) })
}
fn handle_get_config(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    let profile = arg_str(args, 0);
    let dir = store_dir(up);
    let (saved, ext) = up.with_store(|s| {
        let e = find_config(s.list(), profile.unwrap_or(""));
        let x = e.as_ref().map(|c| s.extras_for(&c.id)).unwrap_or_default();
        (e, x)
    });
    build_config(Some(up), dir.as_deref(), saved.as_ref(), &ext, profile)
}
fn handle_save_or_apply(up: &GatewayPortalUpstream, args: &[Value], apply: bool) -> Value {
    let Some(obj) = args.first().and_then(Value::as_object) else {
        return err_json("Connection configuration payload is required.", &[]);
    };
    let mode = normalize_kind(obj_str(obj, "mode").unwrap_or("local"));
    let profile = obj_str(obj, "profile");
    let key = profile.unwrap_or("");
    let raw_tok = obj_str(obj, "remoteToken").unwrap_or("");
    let dir = store_dir(up);
    if mode == "local" {
        let res = up.with_store(|s| {
            let mut list = s.list().to_vec();
            if key.is_empty() {
                list.iter_mut().for_each(|e| e.is_primary = false);
            } else {
                list.retain(|e| e.profile != key);
            }
            s.save_all(list)
        });
        if let Err(e) = res {
            return err_json(&e.to_string(), &[raw_tok]);
        }
        if apply {
            queue_local_apply(up, dir.as_deref(), key, key.is_empty());
        }
        let ext = ConnectionExtras::default();
        return build_config(None, dir.as_deref(), None, &ext, profile);
    }
    let field = ["remoteUrl", "sshHost"][usize::from(mode == "ssh")];
    let url = match validate_target(&mode, obj_str(obj, field).unwrap_or("")) {
        Ok(u) => u,
        Err(e) => return err_json(&e, &[raw_tok]),
    };
    let auth = normalize_auth_mode(&mode, obj_str(obj, "remoteAuthMode"));
    if mode != "ssh"
        && !raw_tok.is_empty()
        && let Err(e) = store_token_in(dir.as_deref(), &url, auth == "oauth", raw_tok)
    {
        return err_json(&e, &[raw_tok]);
    }
    let label = crate::server_label::parse_bridge_label(obj, Some("cloudName"), &url, &mode);
    let mut row = SavedConnection::default();
    (row.label, row.kind, row.url) = (label, mode, url);
    (row.auth_mode, row.profile, row.is_primary) = (auth, key.into(), apply || key.is_empty());
    let (saved, ext) = match upsert(up, row, false, false, Some((obj, false))) {
        Ok(e) => e,
        Err(e) => return err_json(&e, &[raw_tok]),
    };
    if apply {
        let ov = (!raw_tok.is_empty()).then_some(raw_tok);
        queue_entry_apply(up, dir.as_deref(), &saved, ov, key.is_empty());
    }
    // `519585b` (`global.d.ts`, `main.ts:14552,14645`, `gateway-settings.tsx:289,528`): flat `DesktopConnectionConfig`.
    build_config(None, dir.as_deref(), Some(&saved), &ext, profile)
}
pub(crate) fn resolve_oauth_nous(origin: &str, provider: Option<&str>) -> bool {
    match provider {
        Some(p) => p.eq_ignore_ascii_case("nous"),
        None => rp::probe_remote_auth(origin, &[])
            .providers
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case("nous") && !p.supports_password),
    }
}
fn handle_oauth_login(up: &Up, args: &[Value]) -> Value {
    let raw = arg_str(args, 0).unwrap_or("");
    let opts = args.get(1).and_then(Value::as_object);
    let opt = |k| opts.and_then(|o| obj_str(o, k));
    let ok_k = |k: &String| matches!(k.as_str(), "remote" | "cloud");
    let kind = opt("kind")
        .map(normalize_kind)
        .filter(ok_k)
        .unwrap_or_default();
    let Some(origin) = signin::normalize_gateway_url(raw) else {
        let m = "Enter a valid HTTPS gateway URL for browser sign-in.";
        return oauth_err(raw, false, m);
    };
    let fail = |c, m: &str| oauth_err(&origin, c, m);
    let opt_id = match opts.map_or(Ok(""), |o| opt_id_field(o, "connectionId")) {
        Ok(LOCAL_CONNECTION_ID) | Ok("") => "",
        Ok(id) => id,
        Err(m) => return fail(false, m),
    };
    if os_denied() {
        let m = "Browser sign-in is disabled while OS keychain is unavailable.";
        return fail(false, m);
    }
    let stop = up.begin_oauth_attempt();
    let nous = resolve_oauth_nous(&origin, opt("provider"));
    let result = if stop.load(Ordering::Acquire) {
        Err("Sign-in canceled.".into())
    } else {
        signin::sign_in(&origin, nous, &stop)
    };
    let stopped = stop.load(Ordering::Acquire);
    up.finish_oauth_attempt(&stop);
    if stopped {
        return fail(true, "Sign-in canceled.");
    }
    let accounts = match result {
        Ok(list) => list,
        Err(e) => {
            let eq = |s| e.eq_ignore_ascii_case(s);
            let c = eq("sign-in canceled.") || eq("browser sign-in was canceled.");
            return fail(c, &sanitize_error_message(&e, &[]));
        }
    };
    let found = accounts
        .into_iter()
        .find(|(_, c)| normalize_base_url(&c.url) == origin);
    let Some((_, conn)) = found else {
        let m = "Sign-in did not return a credential for this gateway.";
        return fail(false, m);
    };
    let dir = store_dir(up);
    if let Err(e) = store_token_in(dir.as_deref(), &origin, true, &conn.token) {
        return fail(false, &sanitize_error_message(&e, &[&conn.token]));
    }
    let label = opt("label").map_or_else(|| host_label(&origin, &kind), str::to_owned);
    let make_primary = up.with_store(|s| s.primary().is_none());
    let mut row = SavedConnection::default();
    (row.id, row.label, row.kind, row.url) = (opt_id.into(), label, kind, origin.clone());
    (row.auth_mode, row.oauth_connected, row.is_primary) = ("oauth".into(), true, make_primary);
    let (saved, _) = match upsert(up, row, false, true, None) {
        Ok(e) => e,
        Err(e) => return fail(false, &sanitize_error_message(&e, &[&conn.token])),
    };
    let g = saved.profile.is_empty();
    let stay = opts.is_some_and(|o| o.contains_key("stay"));
    (!stay).then(|| queue_entry_apply(up, dir.as_deref(), &saved, Some(&conn.token), g));
    json!({ "ok": true, "connected": true, "baseUrl": origin, "connectionId": saved.id })
}
fn oauth_err(url: &str, cancelled: bool, msg: &str) -> Value {
    if cancelled {
        json!({ "ok": false, "connected": false, "cancelled": true, "baseUrl": safe_url(url), "error": msg })
    } else {
        json!({ "ok": false, "connected": false, "baseUrl": safe_url(url), "error": msg })
    }
}
fn handle_oauth_logout(up: &Up, args: &[Value]) -> Value {
    up.cancel_oauth_login();
    let req = arg_str(args, 0).map(normalize_base_url).unwrap_or_default();
    let (dir, target) = up.with_store(|s| {
        let url = if req.is_empty() {
            s.primary().map_or_else(String::new, |c| c.url)
        } else {
            req
        };
        if !url.is_empty() {
            let (norm, mut list, mut dirty) = (normalize_base_url(&url), s.list().to_vec(), false);
            for e in list.iter_mut() {
                if normalize_base_url(&e.url) == norm && e.oauth_connected {
                    (e.oauth_connected, dirty) = (false, true);
                }
            }
            if dirty {
                let _ = s.save_all(list);
            }
        }
        (s.dir().map(PathBuf::from), url)
    });
    if !target.is_empty() {
        wings_protocol::credentials::revoke_native_login(&target);
        delete_token_in(dir.as_deref(), &target, true);
        crate::unsent_glue::signed_out(&target);
    }
    crate::live_rest::clear_link_preview_cache();
    // The gateway is asked to end the sign-in too, but its answer is not waited for.
    json!({ "ok": true, "connected": false, "remoteConfirmed": false, "replaced": false })
}
fn handle_conn_save(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    let Some(obj) = args.first().and_then(Value::as_object) else {
        return err_json("Connection payload is required.", &[]);
    };
    let raw_id = match opt_id_field(obj, "id") {
        Ok(id) => id,
        Err(m) => return err_json(m, &[]),
    };
    if raw_id == LOCAL_CONNECTION_ID {
        return err_json("The local connection cannot be overwritten.", &[]);
    }
    let def_kind = ["local", "remote"][usize::from(obj_str(obj, "url").is_some())];
    let kind = normalize_kind(obj_str(obj, "kind").unwrap_or(def_kind));
    let tok = obj_str(obj, "token").unwrap_or("");
    let raw_target = obj_str2(obj, "url", "host").unwrap_or("");
    let url = match validate_target(&kind, raw_target) {
        Ok(u) => u,
        Err(e) => return err_json(&e, &[tok]),
    };
    let auth = normalize_auth_mode(&kind, obj_str(obj, "authMode"));
    let dir = store_dir(up);
    if kind != "ssh"
        && !tok.is_empty()
        && let Err(e) = store_token_in(dir.as_deref(), &url, auth == "oauth", tok)
    {
        return err_json(&e, &[tok]);
    }
    let label = crate::server_label::parse_bridge_label(obj, None, &url, &kind);
    let profile = obj_str2(obj, "remoteProfile", "profile").unwrap_or_default();
    let mut row = SavedConnection::default();
    (row.id, row.label, row.kind, row.url) = (raw_id.into(), label, kind, url);
    (row.auth_mode, row.profile) = (auth, profile.into());
    match upsert(up, row, true, false, Some((obj, true))) {
        Ok((e, ext)) => {
            json!({ "ok": true, "connection": render_entry(&e, &ext, dir.as_deref()), "registry": render_registry(up) })
        }
        Err(e) => err_json(&e, &[tok]),
    }
}
fn handle_conn_remove(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    let Some(id) = extract_id(args) else {
        return reg_err(up, "Connection id is required.");
    };
    if id == LOCAL_CONNECTION_ID {
        return reg_err(up, "The local connection cannot be removed.");
    }
    let dir = store_dir(up);
    let res = up.with_store(|s| -> Result<Option<String>, String> {
        let mut list = s.list().to_vec();
        s.load_error().map_or(Ok(()), |e| Err(e.to_owned()))?;
        let Some(pos) = list.iter().position(|c| c.id == id) else {
            return Err("Connection not found.".into());
        };
        let removed = list.remove(pos);
        let norm = normalize_base_url(&removed.url);
        let same = |c: &SavedConnection| c.kind != "ssh" && normalize_base_url(&c.url) == norm;
        let shared = !norm.is_empty() && list.iter().any(same);
        s.save_all(list).map_err(|e| e.to_string())?;
        let drop_tok = removed.kind != "ssh" && !shared && !removed.url.is_empty();
        Ok(drop_tok.then_some(removed.url))
    });
    if let Ok(opt_u) = &res {
        super::library_index::forget_removed_connection(up, id, opt_u.as_deref(), dir.as_deref());
    }
    res.map_or_else(|e| reg_err(up, &e), |_| reg_ok(up))
}
fn handle_conn_set_primary(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    let Some(id) = extract_id(args) else {
        return reg_err(up, "Connection id is required.");
    };
    let dir = store_dir(up);
    let res = up.with_store(|s| -> Result<Option<SavedConnection>, String> {
        let mut list = s.list().to_vec();
        s.load_error().map_or(Ok(()), |e| Err(e.to_owned()))?;
        if id != LOCAL_CONNECTION_ID && !list.iter().any(|c| c.id == id) {
            return Err("Connection not found.".into());
        }
        list.iter_mut().for_each(|e| e.is_primary = e.id == id);
        let chosen = list.iter().find(|e| e.is_primary).cloned();
        s.save_all(list).map_err(|e| e.to_string())?;
        Ok(chosen)
    });
    match res {
        Ok(Some(e)) => queue_entry_apply(up, dir.as_deref(), &e, None, true),
        Ok(None) => queue_local_apply(up, dir.as_deref(), "", true),
        Err(e) => return reg_err(up, &e),
    }
    reg_ok(up)
}
fn handle_conn_set_last_used(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    let r = extract_id(args)
        .ok_or_else(|| "Connection id is required.".into())
        .and_then(|id| up.with_store(|s| s.set_last_used(id, now_epoch_ms())));
    r.map_or_else(|e| reg_err(up, &e), |()| reg_ok(up))
}
fn handle_conn_update_managed(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    let id = extract_id(args).unwrap_or("");
    let non_ssh = "Only registered Desktop-managed SSH connections can use this update lifecycle.";
    let up_s = "Managed SSH updates are not yet supported on this host.";
    let m = non_ssh;
    let (msg, skip) = match id {
        "" => ("Connection id is required.", None),
        LOCAL_CONNECTION_ID => (m, None),
        _ => match up.with_store(|s| s.get(id)) {
            None => ("Connection not found.", None),
            Some(e) if e.kind != "ssh" => (m, None),
            Some(_) => (up_s, Some("unsupported-platform")),
        },
    };
    let seq = MANAGED_UPD_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut out = json!({ "connectionId": id, "correlationId": format!("wings-upd-{seq}"),
        "ok": false, "updateOk": false, "restoreOk": true, "outcome": "refused",
        "exitCode": null, "receipt": null, "scopes": [], "error": msg, "message": msg });
    if let (Some(m), Some(r)) = (out.as_object_mut(), skip) {
        m.insert("skipReason".into(), r.into());
    }
    out
}
fn handle_conn_test(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    if let Some(o) = args.first().and_then(Value::as_object)
        && obj_str2(o, "url", "remoteUrl").is_some()
    {
        return handle_test(up, args);
    }
    let Some(id) = extract_id(args) else {
        return test_err("", "Connection id is required.", &[]);
    };
    if id == LOCAL_CONNECTION_ID {
        return test_local(up, "No active local gateway connection.");
    }
    let dir = store_dir(up);
    let Some(e) = up.with_store(|s| s.get(id)) else {
        return test_err("", "Connection not found.", &[]);
    };
    if e.kind == "ssh" {
        return ssh::test_saved(&e.url, &up.with_store(|s| s.extras_for(&e.id)));
    }
    let oauth = e.auth_mode == "oauth";
    let tok = load_token_in(dir.as_deref(), &e.url, oauth).unwrap_or_default();
    run_test(&e.url, oauth, &tok)
}
fn probe_target(raw: &str) -> Result<String, String> {
    let t = normalize_remote_url(raw)?;
    if os_denied() && !t.starts_with("http://") {
        return Err("Remote connection probes are disabled in isolated mode.".into());
    }
    Ok(t)
}
fn normalize_remote_url(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    let https = t
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"));
    if https {
        signin::normalize_gateway_url(t).ok_or_else(|| "Enter a valid HTTPS gateway URL.".into())
    } else if t.contains('%') || t.split('/').any(|s| matches!(s, "." | "..")) {
        Err("Enter a valid http(s) gateway URL.".into())
    } else {
        rp::validate_probe_url(t)
    }
}
fn bad_ssh(s: &str) -> bool {
    s.starts_with('-') || s.chars().any(|c| c.is_control() || c.is_whitespace())
}
fn validate_target(kind: &str, raw: &str) -> Result<String, String> {
    match kind {
        "remote" | "cloud" => normalize_remote_url(raw),
        "ssh" if raw.is_empty() => Err("SSH host is required.".into()),
        "ssh" if bad_ssh(raw) => Err("SSH host contains invalid characters.".into()),
        "ssh" => Ok(raw.to_owned()),
        _ => Err("The local connection cannot be added twice.".into()),
    }
}
fn queue_local_apply(up: &Up, dir: Option<&Path>, profile: &str, sync: bool) {
    if sync {
        sync_active_session(dir, None);
    }
    let mut a = PendingConnectionApply::default();
    (a.mode, a.profile) = ("local".into(), profile.into());
    up.queue_connection_apply(a);
}
fn queue_entry_apply(up: &Up, dir: Option<&Path>, e: &Sc, ov: OptStr<'_>, global: bool) {
    if e.kind == "ssh" {
        return crate::ssh_machine::queue_apply(up, e);
    }
    let oauth = e.auth_mode == "oauth";
    let load = || load_token_in(dir, &e.url, oauth).unwrap_or_default();
    let token = ov.map_or_else(load, str::to_owned);
    if global && matches!(e.kind.as_str(), "remote" | "cloud") {
        sync_active_session(dir, Some((&e.id, &e.url, oauth)));
    }
    let (url, mode, profile) = (e.url.clone(), e.kind.clone(), e.profile.clone());
    let mut a = PendingConnectionApply::default();
    (a.url, a.token, a.oauth, a.mode, a.profile) = (url, token, oauth, mode, profile);
    up.queue_connection_apply(a);
}
type OptStr<'a> = Option<&'a str>;
type OptP<'a> = Option<&'a Path>;
type Ext = ConnectionExtras;
fn build_config(up: Option<&Up>, d: OptP<'_>, s: Option<&Sc>, e: &Ext, p: OptStr<'_>) -> Value {
    build_config_with(up, d, s, e, p, os_denied())
}
fn build_config_with(
    up: Option<&Up>,
    d: OptP<'_>,
    s: Option<&Sc>,
    e: &Ext,
    p: OptStr<'_>,
    denied: bool,
) -> Value {
    let (mut mode, mut url, mut auth) = ("local".into(), String::new(), "token".into());
    let (mut flag, mut ssh) = (false, String::new());
    if let Some(c) = s {
        (mode, auth, flag) = (c.kind.clone(), c.auth_mode.clone(), c.oauth_connected);
        if c.kind == "ssh" {
            ssh = c.url.clone();
        } else {
            url = c.url.clone();
        }
    } else if p.is_none()
        && let Some(c) = up.and_then(Up::active_connection)
        && gateway_bridge_mode(Some(&c.url)) == "remote"
    {
        let a = if c.oauth { "oauth" } else { "token" };
        (mode, url) = ("remote".into(), safe_url(&c.url));
        (auth, flag) = (a.into(), c.oauth && !c.token.is_empty());
    }
    let (tok_set, prev, oauth_ok) = token_state(d, &url, auth == "oauth", flag);
    json!({ "envOverride": false, "mode": mode, "profile": p, "remoteAuthMode": auth,
        "remoteOauthConnected": oauth_ok, "remoteTokenPreview": prev, "remoteTokenSet": tok_set,
        "secureTokenStorage": secure_storage(d, denied), "remoteTokenPlainText": false,
        "remoteUrl": url, "cloudOrg": e.cloud_org.as_deref().unwrap_or(""), "sshHost": ssh,
        "sshUser": e.ssh_user.as_deref().unwrap_or(""), "sshPort": e.ssh_port,
        "sshKeyPath": e.ssh_key_path.as_deref().unwrap_or(""),
        "sshRemoteHermesPath": e.ssh_remote_hermes_path.as_deref().unwrap_or(""),
        "sshRemoteProfile": "", "launcher": null })
}
fn token_state(dir: OptP<'_>, url: &str, oauth: bool, flag: bool) -> (bool, Option<String>, bool) {
    if url.is_empty() {
        (false, None, false)
    } else if oauth {
        (false, None, flag || load_token_in(dir, url, true).is_some())
    } else {
        let tok = load_token_in(dir, url, false);
        (tok.is_some(), token_preview(tok.as_deref()), false)
    }
}
fn render_registry(up: &Up) -> Value {
    render_registry_with(up, os_denied())
}
fn render_registry_with(up: &Up, denied: bool) -> Value {
    let dir = store_dir(up);
    let (primary, launch_primary, last_used, list, extras) = up.with_store(|s| {
        let l = s.list().to_vec();
        let p = l.iter().find(|c| c.is_primary);
        let p = p.map_or_else(|| LOCAL_CONNECTION_ID.into(), |c| c.id.clone());
        let last = s.last_used_id().map(str::to_owned);
        (p, s.launch_primary(), last, l, s.all_extras())
    });
    let def = ConnectionExtras::default();
    let mut rows = vec![json!({ "id": LOCAL_CONNECTION_ID, "kind": "local",
        "label": LOCAL_CONNECTION_LABEL, "tokenSet": false, "tokenPreview": null, "headerNames": [] })];
    let row = |e: &Sc| render_entry(e, extras.get(&e.id).unwrap_or(&def), dir.as_deref());
    rows.extend(list.iter().map(row));
    let mode = ["last-used", "primary"][usize::from(launch_primary)];
    let mut out = json!({ "version": 2, "primary": primary, "launchMode": mode,
        "secureTokenStorage": secure_storage(dir.as_deref(), denied), "connections": rows });
    if let (Some(m), Some(lu)) = (out.as_object_mut(), last_used) {
        m.insert("lastUsed".into(), lu.into());
    }
    out
}
fn render_entry(e: &SavedConnection, ext: &ConnectionExtras, dir: Option<&Path>) -> Value {
    let oauth = e.auth_mode == "oauth";
    let (tok_set, prev, oauth_ok) = if matches!(e.kind.as_str(), "remote" | "cloud") {
        token_state(dir, &e.url, oauth, e.oauth_connected)
    } else {
        (false, None, false)
    };
    let mut val = e.to_desktop_json(ext);
    if let Some(m) = val.as_object_mut() {
        let set = if oauth { oauth_ok } else { tok_set };
        m.insert("tokenSet".into(), set.into());
        m.insert("tokenPreview".into(), prev.into());
    }
    val
}
type Sc = SavedConnection;
fn find_upsert_pos(l: &[Sc], r: &Sc, norm: &str, by_id: bool, mo: bool) -> Option<usize> {
    let find = |f: &dyn Fn(&Sc) -> bool| l.iter().position(f);
    if !r.id.is_empty()
        && let Some(i) = find(&|c| c.id == r.id)
    {
        return Some(i);
    }
    if by_id {
        return None;
    }
    if !r.profile.is_empty() {
        return find(&|c| c.profile == r.profile);
    }
    let by_url = find(&|c| c.profile.is_empty() && normalize_base_url(&c.url) == norm);
    let pri = |c: &Sc| c.is_primary && c.profile.is_empty();
    by_url.or_else(|| (!mo).then(|| find(&pri)).flatten())
}
type Patch<'a> = Option<(&'a Map<String, Value>, bool)>;
type UpRes = Result<(Sc, Ext), String>;
pub(super) fn upsert(up: &Up, mut row: Sc, by_id: bool, mark_oauth: bool, p: Patch<'_>) -> UpRes {
    up.with_store(|s| {
        let (mut list, mut extras) = (s.list().to_vec(), s.all_extras());
        let last_used = s.last_used_id().map(str::to_owned);
        let norm = normalize_base_url(&row.url);
        let pos = find_upsert_pos(&list, &row, &norm, by_id, mark_oauth);
        if mark_oauth && let Some(i) = pos {
            row.profile = list[i].profile.clone();
        }
        if row.kind.is_empty() {
            let cloud = mark_oauth && pos.is_some_and(|i| list[i].kind == "cloud");
            row.kind = ["remote", "cloud"][usize::from(cloud)].into();
        }
        let set_primary = row.is_primary && row.profile.is_empty();
        if set_primary {
            list.iter_mut().for_each(|e| e.is_primary = false);
        }
        let next_ext = if let Some(i) = pos {
            let (prev, same_kind) = (&list[i], list[i].kind == row.kind);
            let same = normalize_base_url(&prev.url) == norm;
            row.id = prev.id.clone();
            let keep = same || (same_kind && crate::server_label::is_custom_saved(prev));
            if mark_oauth || (row.label.is_empty() && keep) {
                row.label = prev.label.clone();
            } else if row.label.is_empty() {
                row.label = host_label(&row.url, &row.kind);
            }
            row.oauth_connected =
                mark_oauth || (same && prev.oauth_connected && row.auth_mode == "oauth");
            row.is_primary = set_primary || prev.is_primary;
            let pe = extras.get(&row.id);
            let ext = merge_saved_extras(p, pe, same_kind, same);
            list[i] = row.clone();
            ext
        } else {
            if row.label.is_empty() {
                row.label = host_label(&row.url, &row.kind);
            }
            let seed = [&row.profile, &row.label][usize::from(row.profile.is_empty())];
            if row.id.is_empty() {
                row.id = unique_connection_id(seed, &list);
            }
            (row.oauth_connected, row.is_primary) = (mark_oauth, set_primary);
            let ext = p.map_or_else(Ext::default, |(o, rk)| merge_extras(o, None, false, rk));
            list.push(row.clone());
            ext
        };
        if next_ext.is_empty() {
            extras.remove(&row.id);
        } else {
            extras.insert(row.id.clone(), next_ext.clone());
        }
        s.save_all_with_extras(list, extras, last_used)
            .map_err(|e| e.to_string())?;
        Ok((row, next_ext))
    })
}
pub(crate) fn store_dir(up: &GatewayPortalUpstream) -> Option<PathBuf> {
    up.with_store(|s| s.dir().map(PathBuf::from))
}
fn arg_str(args: &[Value], idx: usize) -> Option<&str> {
    let s = args.get(idx)?.as_str()?.trim();
    (!s.is_empty()).then_some(s)
}
fn obj_str2<'a>(obj: &'a Map<String, Value>, a: &str, b: &str) -> Option<&'a str> {
    obj_str(obj, a).or_else(|| obj_str(obj, b))
}
fn extract_id(args: &[Value]) -> Option<&str> {
    arg_str(args, 0).or_else(|| obj_str2(args.first()?.as_object()?, "id", "connectionId"))
}
fn err_json(msg: &str, secrets: &[&str]) -> Value {
    json!({ "ok": false, "error": sanitize_error_message(msg, secrets) })
}
fn reg_ok(up: &GatewayPortalUpstream) -> Value {
    json!({ "ok": true, "registry": render_registry(up) })
}
fn opt_id_field<'a>(o: &'a Map<String, Value>, k: &str) -> Result<&'a str, &'static str> {
    let has_ctrl = |s: &str| s.chars().any(char::is_control);
    if o.get(k).and_then(Value::as_str).is_some_and(has_ctrl) {
        return Err("Connection id contains invalid characters.");
    }
    Ok(obj_str(o, k).unwrap_or(""))
}
fn reg_err(up: &Up, msg: &str) -> Value {
    json!({ "ok": false, "error": sanitize_error_message(msg, &[]), "registry": render_registry(up) })
}
#[cfg(test)]
#[path = "bridge_ops_val_tests.rs"]
mod val_tests;
