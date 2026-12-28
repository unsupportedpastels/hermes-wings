//! Interactive Connect / Sign-In card for disconnected or dialing workspaces.
use crate::bootstrap::{resolve_default_fixture_path, resolve_webapp_dir};
use crate::globals::ProtocolClientGlobal;
use crate::live_client::{
    direct_conn, extract_loopback_addr, gateway_bridge_mode, redact_display_url,
};
use crate::live_project::live_project_glue as glue;
pub(crate) use crate::runtime::{open_credential_store, sanitize_error_message};
use crate::upstream::bridge_ops::themes::{is_real_dir, open_regular_readonly};
use crate::upstream::connection_store::{self, ConnectionStore, SavedConnection};
use crate::workspace::{ConnectionMode, DEFAULT_GATEWAY_URL, WingsWorkspace as Ws};
use gpui::{
    BorrowAppContext, Context, Div, Entity, Focusable, Hsla, InteractiveElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
};
use serde_json::{Value, json};
use std::fmt::{Debug, Formatter, Result as FmtRes};
use std::{io, io::Read, path::Path, path::PathBuf};
use std::{sync::Arc, time::Instant};
use wings_protocol::credentials::{
    CredentialStore, account_key, normalize_base_url, os_keychain_denied,
};
use wings_protocol::remote_probe::{DetectedAuth, ProbeResult, probe_remote_auth};
use wings_protocol::{api::Connection, core::Phase, signin, transport::gateway_failure_kind};
use wings_shell::model::NavDestination;
use wings_tokens::generated::{font_size as fs_t, line_height_px as lh_t, radius, spacing};
use wings_ui::controls::{BadgeStyle, BadgeTone, ButtonSize, ButtonVariant, badge, button};
use wings_ui::scale::px;
use wings_ui::{Theme, icon::icon, icon::icon_sized, icon::spinner};
use wings_webview::guards::real_web_view_denied;
use {wings_composer::ComposerInput, wings_icons::generated::Icon, wings_platform::app_log};
pub(crate) const LAST_CONNECTION_FILE: &str = "wings-last-connection.json";
const MAX_LAST_BYTES: u64 = 4 * 1024;
pub(crate) const LOG_CONNECTING: &str = "[gateway] connecting: Connecting to Hermes gateway";
pub(crate) const LOG_CONNECTED: &str = "[gateway] connected";
const R_CTRL: f32 = radius::PORTAL_RADIUS_CONTROL;
const CAP_LH: f32 = lh_t::CONVERSATION_CAPTION_LINE_HEIGHT;
type WsCx<'a> = Context<'a, Ws>;
type Cx<'a> = Context<'a, Ws>;
type Win = Window;
type WsFn = fn(&mut Ws, &mut Window, &mut WsCx<'_>);
type Ci = Entity<ComposerInput>;
type Cs = CredentialStore;
type Lc = LastConnection;
type Pd = ProbeDispatch;
type OptP = Option<ProbeResult>;
type LoginAtt = wings_protocol::login::Attempt;
type LoginRec = Option<Result<Connection, String>>;
use ConnectionMode as Cm;
/// Non-secret metadata for the last online gateway (URL + OAuth flag only).
#[derive(Clone, Default, Eq, PartialEq)]
pub(crate) struct LastConnection {
    pub(crate) url: String,
    pub(crate) oauth: bool,
}
impl Debug for LastConnection {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtRes {
        let (u, o) = (redact_display_url(&self.url), self.oauth);
        write!(f, "LastConnection {{ url: {u:?}, oauth: {o} }}")
    }
}
/// Action derived from a completed [`ProbeResult`].
#[derive(Clone, Eq, PartialEq)]
pub(crate) enum ProbeDispatch {
    StartOAuth(String),
    NeedsToken(String),
    ConnectDirect(String),
    Error(String),
}
impl Debug for ProbeDispatch {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtRes {
        let s = |m: &str| sanitize_error_message(m, &[]);
        let (k, v) = match self {
            Self::StartOAuth(m) => ("StartOAuth", s(m)),
            Self::NeedsToken(m) => ("NeedsToken", s(m)),
            Self::ConnectDirect(u) => ("ConnectDirect", redact_display_url(u)),
            Self::Error(m) => ("Error", s(m)),
        };
        f.debug_tuple(k).field(&v).finish()
    }
}
fn isolated() -> bool {
    webviews_denied() || os_keychain_denied()
}
fn webviews_denied() -> bool {
    wings_platform::real_web_view_denied() || real_web_view_denied()
}
pub(crate) const fn wants_gateway_settings_connect(
    l: bool,
    m: Cm,
    w: bool,
    d: bool,
    e: bool,
) -> bool {
    l && matches!(m, Cm::Disconnected) && w && !d && e
}
pub(crate) const fn use_slim_connect_card(embedded: bool, expanded: bool, login: bool) -> bool {
    embedded && !expanded && !login
}
pub(crate) fn clean_url(raw: &str) -> String {
    normalize_base_url(&redact_display_url(raw))
}
pub(crate) fn log_connection_event(line: &str) {
    if let Some(dir) = (!isolated()).then(app_log::config_dir).flatten() {
        let _ = app_log::append_connection_line_in(&dir, line);
    }
}
pub(crate) fn log_disconnected(reason: Option<&str>) {
    let r = reason.map(str::trim).filter(|r| !r.is_empty());
    let r = r.unwrap_or("Disconnected");
    log_connection_event(&format!("[gateway] disconnected: {r}"));
}
/// Normalizes a gateway URL (scheme inference + strips root trailing `/`).
pub(crate) fn normalize_gateway_url(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() || (!t.contains("://") && t.chars().any(char::is_whitespace)) {
        return t.to_owned();
    }
    let lc = t.to_ascii_lowercase();
    let local = matches!(lc.as_str(), "localhost" | "127.0.0.1" | "[::1]");
    let with_scheme = if t.contains("://") {
        t.to_owned()
    } else if let Some(addr) = extract_loopback_addr(t) {
        format!("http://{addr}")
    } else if local {
        format!("http://{t}")
    } else if t.contains('.') {
        format!("https://{t}")
    } else {
        return t.to_owned();
    };
    let Some((scheme, rest)) = with_scheme.split_once("://") else {
        return with_scheme;
    };
    let idx = rest.find(['?', '#']).unwrap_or(rest.len());
    let (b, suffix) = rest.split_at(idx);
    let t = b.trim_end_matches('/');
    format!("{scheme}://{}{suffix}", if t.contains('/') { b } else { t })
}
pub(crate) fn resolve_card_url(raw: &str) -> String {
    let (n, d) = (normalize_gateway_url(raw), DEFAULT_GATEWAY_URL);
    if n.is_empty() { d.into() } else { n }
}
pub(crate) fn is_remote_https_url(url: &str) -> bool {
    url.starts_with("https://") && gateway_bridge_mode(Some(url)) == "remote"
}
pub(crate) fn classify_probe_result(p: &ProbeResult, fb: &str, secrets: &[&str]) -> ProbeDispatch {
    if !p.reachable {
        let def = "Could not reach the gateway.";
        let c = sanitize_error_message(p.error.as_deref().unwrap_or(def), secrets);
        return Pd::Error(if c.is_empty() { def.into() } else { c });
    }
    match p.auth_mode {
        DetectedAuth::OAuth => {
            let raw = sanitize_error_message(&p.provider_shape().1, secrets);
            let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
            let t = clean.trim();
            let p = if t.is_empty() { "your provider" } else { t };
            let m = format!("Requires sign-in via {p} — click Sign in with browser");
            Pd::StartOAuth(m)
        }
        DetectedAuth::Token => Pd::NeedsToken("This server requires an access token.".into()),
        DetectedAuth::Unknown => {
            let u = p.base_url.as_str();
            Pd::ConnectDirect((if u.trim().is_empty() { fb } else { u }).into())
        }
    }
}
pub(crate) fn last_connection_path() -> Option<PathBuf> {
    let d = (!isolated()).then(app_log::config_dir).flatten()?;
    Some(d.join(LAST_CONNECTION_FILE))
}
pub(crate) fn save_last_connection_to(path: &Path, entry: &LastConnection) -> io::Result<()> {
    let url = clean_url(&entry.url);
    if url.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty url"));
    }
    let body = serde_json::to_vec_pretty(&json!({ "url": url, "oauth": entry.oauth }))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    connection_store::atomic_write_0600(path, &body)
}
pub(crate) fn load_last_connection_from(path: &Path) -> Option<LastConnection> {
    path.parent().filter(|p| is_real_dir(p))?;
    let (file, len) = open_regular_readonly(path).ok()?;
    let mut buf = (len <= MAX_LAST_BYTES).then(Vec::new)?;
    file.take(MAX_LAST_BYTES + 1).read_to_end(&mut buf).ok()?;
    let m = (buf.len() as u64 <= MAX_LAST_BYTES).then_some(buf)?;
    let obj: serde_json::Map<String, Value> = serde_json::from_slice(&m).ok()?;
    let url = clean_url(obj.get("url")?.as_str()?);
    let oauth = obj.get("oauth").and_then(Value::as_bool).unwrap_or(false);
    (!url.is_empty()).then_some(LastConnection { url, oauth })
}
pub(crate) fn persist_connection_to(s: &mut Cs, lp: Option<&Path>, c: &Connection) -> Option<Lc> {
    let base = clean_url(&c.url);
    (!base.is_empty()).then_some(())?;
    let tok = c.token.as_str();
    if !tok.trim().is_empty() {
        let oa = || s.load_oauth(&base).is_some_and(|e| e.access_token == tok);
        let st = || s.load_session_token(&base).as_deref() == Some(tok);
        if !(if c.oauth { oa() } else { st() }) {
            let _ = connection_store::store_token_with_store(s, &base, c.oauth, tok);
        } else if !s.policy().on {
            let _ = s.set_keychain_encryption(true);
        }
    }
    let _ = s.set_active(&account_key(&base), &base, c.oauth);
    let (url, oauth) = (base, c.oauth);
    let last = LastConnection { url, oauth };
    if let Some(p) = lp {
        let _ = save_last_connection_to(p, &last);
    }
    Some(last)
}
#[path = "connect_card_actions.rs"]
mod connect_card_actions;
#[path = "connect_persist.rs"]
mod connect_persist;
pub(crate) use connect_card_actions::is_auth_failure_reason;
pub use connect_persist::flush_pending_persists;
#[cfg(test)]
pub(crate) use connect_persist::persist_online_in_sync as persist_online_in;
pub(crate) fn load_primary_remote(dir: &Path) -> Option<SavedConnection> {
    let p = dir.join(connection_store::CONNECTIONS_FILE_NAME);
    let ok = |c: &SavedConnection| {
        c.is_primary && matches!(&*c.kind, "remote" | "cloud") && !clean_url(&c.url).is_empty()
    };
    connection_store::load_from(&p).ok()?.into_iter().find(ok)
}
pub(crate) fn load_or_open(
    s: &CredentialStore,
    url: &str,
    oauth: bool,
    prof: &str,
) -> Option<Connection> {
    let profile = if prof.is_empty() { "default" } else { prof }.to_owned();
    let h = s.load_connection(url, oauth);
    let hit = h.or_else(|| s.load_connection(url, !oauth));
    let mut c = hit.or_else(|| (!oauth).then(Connection::default))?;
    if c.url.is_empty() {
        c.url = url.to_owned();
    }
    c.profile = profile;
    Some(c)
}
pub(crate) fn restore_connection_from(
    s: &Cs,
    l: Option<&Path>,
    d: Option<&Path>,
) -> (Option<Lc>, Option<Connection>) {
    if let Some((_, saved)) = s.restore_active_connection() {
        let (url, oauth) = (clean_url(&saved.url), saved.oauth);
        return (Some(LastConnection { url, oauth }), Some(saved));
    }
    if let Some(last) = l.and_then(load_last_connection_from) {
        let conn = load_or_open(s, &last.url, last.oauth, "default");
        return (Some(last), conn);
    }
    if let Some(p) = d.and_then(load_primary_remote) {
        let (url, oauth) = (clean_url(&p.url), p.auth_mode == "oauth");
        let conn = load_or_open(s, &url, oauth, p.profile.trim());
        return (Some(LastConnection { url, oauth }), conn);
    }
    (None, None)
}
pub(crate) fn sync_connection_store(cs: &mut ConnectionStore, conn: &Connection) {
    let url = clean_url(&conn.url);
    if url.is_empty() {
        return;
    }
    let before = cs.list().to_vec();
    let mut list = before.clone();
    list.iter_mut().for_each(|e| e.is_primary = false);
    if gateway_bridge_mode(Some(&url)) == "remote" {
        use SavedConnection as Sc;
        let auth = if conn.oauth { "oauth" } else { "token" };
        let ok = conn.oauth && !conn.token.trim().is_empty();
        let m = |e: &&mut Sc| e.profile.is_empty() && e.kind != "ssh" && clean_url(&e.url) == url;
        if let Some(e) = list.iter_mut().find(m) {
            e.auth_mode = if e.kind == "cloud" { "oauth" } else { auth }.into();
            (e.oauth_connected, e.is_primary) = (ok, true);
        } else {
            let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
            let seg = rest.split('/').next().unwrap_or("");
            let label = if seg.is_empty() { &url } else { seg };
            let mut r = Sc::default();
            let id = connection_store::unique_connection_id(label, &list);
            (r.id, r.label, r.kind, r.url) = (id, label.into(), "remote".into(), url);
            (r.auth_mode, r.oauth_connected, r.is_primary) = (auth.into(), ok, true);
            list.push(r);
        }
    }
    if list != before {
        let _ = cs.save_all(list);
    }
}
pub(crate) fn connecting_status_label(gateway_raw: &str) -> String {
    let (r, d) = (redact_display_url(gateway_raw), DEFAULT_GATEWAY_URL);
    format!("Connecting to {}…", if r.is_empty() { d } else { &r })
}
fn row(g: f32) -> Div {
    div().flex().items_center().gap(px(g))
}
fn col(g: f32) -> Div {
    div().flex().flex_col().gap(px(g))
}
fn box_el(r: f32, bg: Hsla, bd: Hsla) -> Div {
    div().rounded(px(r)).bg(bg).border_1().border_color(bd)
}
fn txt(sz: f32, lh: f32, fg: Hsla) -> Div {
    div().text_size(px(sz)).line_height(px(lh)).text_color(fg)
}
fn trunc(s: String) -> Div {
    let d = div().min_w_0().flex_1().truncate();
    d.child(SharedString::from(s))
}
fn banner(bg: Hsla, bd: Hsla, fg: Hsla) -> Div {
    let d = box_el(R_CTRL, bg, bd).w_full().min_w_0();
    let d = d.px(px(12.0)).py(px(9.0)).flex().gap(px(8.0));
    d.text_size(px(fs_t::PORTAL_TYPE_META_SIZE)).text_color(fg)
}
fn focus_click(el: Div, input: &Entity<ComposerInput>) -> Div {
    let t = input.clone();
    el.on_mouse_down(MouseButton::Left, move |_, w, cx| {
        w.focus(&t.read(cx).focus_handle(cx), cx)
    })
}
pub(crate) const fn connect_actions_enabled(dialing: bool, login_busy: bool) -> (bool, bool) {
    (!dialing && !login_busy, login_busy || !dialing)
}
fn connect_error_text(msg: &str, secrets: &[&str]) -> String {
    let s = || sanitize_error_message(msg, secrets);
    gateway_failure_kind(msg).map_or_else(s, |k| k.message().to_owned())
}
/// Renders the Connect / Sign-In card centered above the fold.
pub(crate) fn render_connect_card(w: &Ws, b: bool, l: bool, e: Option<&str>, cx: &WsCx<'_>) -> Div {
    let (mode, t, bd) = (w.connection_mode, &w.theme, w.theme.border_hairline());
    let emb = w.has_machine_settings_webapp();
    let slim = use_slim_connect_card(emb, w.connect_card_expanded, l);
    use ButtonSize::{Md, Sm};
    use ButtonVariant::{Ghost as G, Secondary as S};
    let dialing = w.is_dialing() || b;
    let gw_raw = w.gateway_input.read(cx).text().to_owned();
    let clean_err = e.map(|m| w.connect_card_error(m, cx));
    let auth_err = clean_err.as_deref().is_some_and(is_auth_failure_reason);
    let has_oauth = !dialing
        && !l
        && !auth_err
        && connect_card_actions::has_stored_oauth(
            w,
            connect_card_actions::active_connect_gateway_url(w, &gw_raw).as_deref(),
            cx,
        );
    let (badge_lbl, badge_tone) = match (dialing, l, mode) {
        (true, _, _) => ("Connecting…", BadgeTone::Warning),
        (_, true, _) => ("Signing in…", BadgeTone::Brand),
        (_, _, ConnectionMode::Connected) => ("Connected", BadgeTone::Success),
        _ => ("Disconnected", BadgeTone::Neutral),
    };
    let actions = row(8.0).flex_wrap().pt(px(4.0));
    let (mut btns, weak) = (Vec::new(), cx.entity().downgrade());
    let mut push = |id: &'static str, lbl, v, on: Option<WsFn>| {
        let (w, b) = (weak.clone(), button(id, lbl, v, Md, t));
        let b = b.debug_selector(move || id.into());
        let b = match on {
            Some(f) => b.on_click(move |_, win, cx| _ = w.update(cx, |s, cx| f(s, win, cx))),
            None => b.opacity(t.opacity_disabled()).cursor_default(),
        };
        btns.push(b);
    };
    let gd: WsFn = |s, _, cx| s.try_golden_preview(cx);
    let plan_state = connect_card_actions::CardActionState {
        slim,
        dialing,
        login: l,
        mode,
        auth_err,
        has_oauth,
        can_reconnect: connect_card_actions::can_retry_lost(w, cx),
    };
    for act in connect_card_actions::plan_connect_actions(plan_state, "Sign in with browser") {
        push(
            act.id,
            act.label,
            act.variant,
            act.kind.map(connect_card_actions::action_handler),
        );
    }
    if resolve_default_fixture_path().is_some() {
        let (gid, gl) = ("workspace-try-golden-preview", "Try Golden Preview");
        push(gid, gl, G, Some(gd));
    }
    let (ww, wh) = (
        connect_card_actions::CONNECT_WING_WIDTH,
        connect_card_actions::CONNECT_WING_HEIGHT,
    );
    let wing = icon_sized(Icon::HermesWing, ww, wh, t.text_on_brand());
    let brand = row(0.0).flex_none().w(px(32.0)).h(px(36.0));
    let brand = brand.justify_center().rounded(px(R_CTRL));
    let brand = brand.bg(t.brand()).child(wing);
    let h = txt(fs_t::PORTAL_TYPE_DISPLAY_SM_SIZE, 26.0, t.text_primary());
    let h = h.font_family(wings_ui::faces::display());
    let h = h.font_weight(Theme::weight_display());
    let h = h.debug_selector(|| "portal-connect-heading".into());
    let h = h.child("Connect to Gateway");
    let sub = txt(fs_t::PORTAL_TYPE_CAPTION_SIZE, CAP_LH, t.text_tertiary());
    let titles = col(0.0).min_w_0().child(h);
    let left = row(10.0).min_w_0().child(brand);
    let left = left.child(titles.child(sub.child("Hermes Wings")));
    let hdr = row(12.0).justify_between().pb(px(12.0)).border_b_1();
    let hdr = hdr.border_color(t.border_divider()).child(left);
    let hdr = hdr.child(badge(badge_lbl, badge_tone, BadgeStyle::Pill, t));
    let cf = "Enter a gateway URL to sign in with your browser, or connect with a session token.";
    let copy = connect_card_actions::connect_card_copy(slim, auth_err, cf);
    let lsz = fs_t::PORTAL_TYPE_COMPACT_SIZE;
    let lead = txt(lsz, lh_t::PORTAL_SIDEBAR_ROW_LINE, t.text_secondary());
    let mut card = box_el(radius::PORTAL_RADIUS_PANEL, t.elevated(), bd).w_full();
    card = card.debug_selector(|| "portal-connect-card".into());
    card = card.max_w(px(468.0)).p(px(spacing::DIALOG_BODY_PADDING));
    card = card.shadow(t.shadow_floating()).flex().flex_col();
    card = card.gap(px(14.0)).child(hdr).child(lead.child(copy));
    if !slim {
        let h1 = "Remote HTTPS (e.g. your-server.example) or local loopback URL.";
        let h2 = "Optional — leave blank to sign in with browser. Never logged.";
        let f1 = input_field("Gateway URL", &w.gateway_input, None, h1, t);
        let f2 = input_field("Session token", &w.token_input, Some(Icon::Lock), h2, t);
        card = card.child(f1).child(f2);
    }
    let saved = (!dialing && !l).then_some(w.live.saved_connection.as_ref());
    if let Some(saved) = saved.flatten() {
        let rb = button("workspace-reconnect-saved", "Reconnect", S, Sm, t);
        let rb = rb.on_click(move |_, w, cx| _ = weak.update(cx, |s, cx| s.reconnect_saved(w, cx)));
        let b = banner(t.field(), bd, t.text_secondary()).items_center();
        let u = trunc(crate::server_label::connect_card_saved(w, &saved.url));
        card = card.child(b.justify_between().child(u).child(rb));
    }
    if dialing {
        let b = banner(t.badge_pending_fill(), bd, t.badge_warn_ink()).items_center();
        let b = b.debug_selector(|| "portal-connect-status".into());
        let sp = spinner(14.0, t.badge_warn_ink());
        let st = crate::server_label::connect_card_dialing(w, &gw_raw);
        card = card.child(b.child(sp).child(trunc(st)));
    }
    if let Some(msg) = clean_err.filter(|m| !m.is_empty()) {
        let b = banner(t.badge_error_fill(), t.border_danger(), t.badge_error_ink());
        let b = b.debug_selector(|| "portal-connect-error".into());
        let ic = div().flex_none().pt(px(1.0));
        let ic = ic.child(icon(Icon::Warning, 14.0, t.badge_error_ink()));
        let tx = div().min_w_0().flex_1().child(SharedString::from(msg));
        card = card.child(b.items_start().line_height(px(CAP_LH)).child(ic).child(tx));
    }
    let pad = px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER);
    let fw = Theme::weight_regular();
    let out = col(0.0).w_full().items_center().justify_center();
    let out = out.font_family(wings_ui::faces::body()).bg(t.stage_fill());
    let out = out.font_weight(fw).px(pad).py(px(24.0));
    out.child(card.child(actions.children(btns)))
}
fn input_field(l: &'static str, i: &Ci, ic: Option<Icon>, hint: &'static str, t: &Theme) -> Div {
    let mut hr = row(5.0).text_size(px(fs_t::PORTAL_TYPE_CAPTION_SIZE));
    hr = hr.line_height(px(CAP_LH)).text_color(t.text_tertiary());
    if let Some(k) = ic {
        hr = hr.child(icon(k, 11.0, t.text_tertiary()));
    }
    let lbl = div().text_size(px(fs_t::PORTAL_TYPE_META_SIZE));
    let lbl = lbl.font_weight(Theme::weight_medium()).cursor_pointer();
    let lbl = focus_click(lbl.text_color(t.text_secondary()).child(l), i);
    let fb = box_el(R_CTRL, t.field(), t.border_field());
    let fb = fb.w_full().min_w_0().min_h(px(34.0));
    let fb = fb.px(px(10.0)).py(px(6.0)).flex();
    let fb = fb.items_center().cursor_text();
    let inner = div().w_full().min_w_0().child(i.clone());
    let fb = focus_click(fb.child(inner), i);
    col(5.0).w_full().child(lbl).child(fb).child(hr.child(hint))
}
fn spawn_worker<T: Send + 'static>(
    name: &str,
    win: &mut Window,
    cx: &mut WsCx<'_>,
    work: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(&mut Ws, Option<T>, &mut Window, &mut WsCx<'_>) + 'static,
) -> bool {
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name(name.into());
    if b.spawn(move || _ = tx.send_blocking(work())).is_err() {
        return false;
    }
    cx.spawn_in(win, async move |weak, cx| {
        let out = rx.recv().await.ok();
        let _ = weak.update_in(cx, |this, w, cx| on_done(this, out, w, cx));
    })
    .detach();
    true
}
fn finish_probe(s: &mut Ws, g: u64, u: &str, out: OptP, w: &mut Window, cx: &mut WsCx<'_>) {
    if s.live.connection_generation != g {
        return;
    }
    s.live.connect_busy = false;
    let Some(p) = out else {
        return s.fail_connect("Gateway probe did not complete.", true, cx);
    };
    let (a, b) = (s.active_card_token(cx), s.secondary.active_secret());
    s.apply_probe_dispatch(u, classify_probe_result(&p, u, &[&a, &b]), w, cx);
}
fn finish_login(s: &mut Ws, a: &LoginAtt, rec: LoginRec, w: &mut Window, cx: &mut WsCx<'_>) {
    let (was, pan) = (s.live.login.busy(), rec.is_none());
    let res = rec.unwrap_or_else(|| Err(String::new()));
    let conn = s.live.login.finish(a, res);
    if !was || s.live.login.busy() {
        return;
    }
    if let Some(c) = conn {
        s.connect_connection(c, w, cx);
    } else if !pan && !s.live.login.error.is_empty() {
        s.fail_connect(s.live.login.error.clone(), true, cx);
    } else {
        if pan {
            log_disconnected(None);
        }
        cx.notify();
    }
}
impl Ws {
    pub(crate) fn is_dialing(&self) -> bool {
        self.connection_mode == ConnectionMode::Connecting || self.live.connect_busy
    }
    pub(crate) fn has_machine_settings_webapp(&self) -> bool {
        !webviews_denied() && resolve_webapp_dir(self.options.webapp_dir.as_deref()).is_some()
    }
    pub(crate) fn should_open_gateway_settings_on_disconnect(&self) -> bool {
        let live = self.is_live_mode() && self.options.state_preset.is_none();
        let w = resolve_webapp_dir(self.options.webapp_dir.as_deref()).is_some();
        let e = self.workspace.transcript.messages.is_empty();
        wants_gateway_settings_connect(live, self.connection_mode, w, webviews_denied(), e)
    }
    pub(crate) fn open_machine_settings_connect(&mut self, win: &mut Window, cx: &mut WsCx<'_>) {
        glue::open_gateway_settings_connect(self, win, cx);
    }
    pub(crate) fn open_startup_connect(&mut self, w: &mut Window, cx: &mut WsCx<'_>) -> bool {
        let open = !crate::first_run::open_if_unconfigured(self, w, cx)
            && !self.live.connect_busy
            && self.should_open_gateway_settings_on_disconnect();
        if open {
            self.auto_opened_connect_settings = true;
            self.open_machine_settings_connect(w, cx);
        }
        open
    }
    pub(crate) fn sync_auto_connect_settings(&mut self, win: &mut Window, cx: &mut WsCx<'_>) {
        if !self.auto_opened_connect_settings {
            return;
        }
        if !self.is_live_mode() || self.shell.active_nav != NavDestination::Settings {
            self.auto_opened_connect_settings = false;
        } else if self.connection_mode == ConnectionMode::Connected {
            self.auto_opened_connect_settings = false;
            cx.defer_in(win, |ws, w, cx| {
                let st = ws.shell.active_nav == NavDestination::Settings;
                if ws.connection_mode == ConnectionMode::Connected && st {
                    ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
                }
            });
        }
    }
    pub(crate) fn configure_connect_inputs(&mut self, cx: &mut WsCx<'_>) {
        crate::server_label::sync_live(&mut self.live, self.secondary.upstream());
        let (g, t) = (&self.gateway_input, &self.token_input);
        let gp = "https://your-server.example";
        g.update(cx, |i, c| i.set_placeholder(gp, c));
        let tp = "Optional — leave blank to sign in with browser";
        t.update(cx, |i, c| i.set_placeholder(tp, c));
    }
    pub(crate) fn set_gateway_text(&self, url: &str, only_if_empty: bool, cx: &mut WsCx<'_>) {
        let display = crate::ssh_machine::shown(url);
        if display.is_empty() {
            return;
        }
        self.gateway_input.update(cx, |i, cx| {
            let cur = i.text().trim();
            if (!only_if_empty || cur.is_empty()) && cur != display {
                i.set_text(display, cx);
            }
        });
    }
    fn connect_card_error(&self, msg: &str, cx: &WsCx<'_>) -> String {
        let (tok, sec) = (self.active_card_token(cx), self.secondary.active_secret());
        connect_error_text(msg, &[tok.as_str(), sec.as_str()])
    }
    fn fail_connect(&mut self, msg: impl Into<String>, log: bool, cx: &mut WsCx<'_>) {
        let msg = self.sanitize_toast_err(&msg.into(), cx).unwrap_or_default();
        if log {
            log_disconnected(Some(&msg));
        }
        self.live.connect_error = Some(msg);
        cx.notify();
    }
    pub(crate) fn restore_saved_connection(&mut self, cx: &mut WsCx<'_>) -> Option<Connection> {
        connect_persist::flush_pending_persists();
        if isolated() {
            return None;
        }
        let store = open_credential_store(app_log::config_dir());
        let (lp, cd) = (last_connection_path(), connection_store::default_dir());
        let (meta, conn) =
            connection_store::restore_at_launch(&store, lp.as_deref(), cd.as_deref());
        if let Some(meta) = meta {
            self.set_gateway_text(&meta.url, true, cx);
            self.live.saved_connection = Some(meta);
        }
        if conn.is_some() {
            return conn;
        }
        let s = "hermes-wings: could not restore saved credentials for";
        if let Some(active) = store.load_active() {
            let safe = redact_display_url(&active.url);
            self.set_gateway_text(&safe, true, cx);
            eprintln!("{s} {safe} (keychain unavailable or token missing)");
        }
        None
    }
    pub(crate) fn persist_online_connection(&mut self, c: Option<&Connection>, cx: &mut WsCx<'_>) {
        self.connect_card_expanded = false;
        self.auto_opened_connect_settings &= self.shell.active_nav == NavDestination::Settings;
        let Some(conn) = c.filter(|c| !clean_url(&c.url).is_empty()) else {
            return;
        };
        self.set_gateway_text(&clean_url(&conn.url), false, cx);
        if let Some(dir) = crate::ssh_machine::address_book(conn) {
            let (lp, generation) = (last_connection_path(), self.live.connection_generation);
            let (seq, rx) = connect_persist::enqueue_online_persist(dir, lp, conn.clone());
            cx.spawn(async move |weak, cx| {
                if let Ok(saved) = rx.recv().await {
                    let _ = weak.update(cx, |ws, cx| {
                        if ws.live.connection_generation == generation
                            && connect_persist::is_latest_seq(seq)
                        {
                            ws.live.saved_connection = saved;
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        glue::sync_online_connection_store(self, conn, !isolated());
        crate::first_run::sync_setup_mode(self, conn);
    }
    pub(crate) fn maybe_probe_remote_auth(
        &mut self,
        u: &str,
        t: &str,
        w: &mut Win,
        c: &mut Cx<'_>,
    ) -> bool {
        if !is_remote_https_url(u) || !t.trim().is_empty() || isolated() {
            return false;
        }
        if self.live.connect_busy {
            return true;
        }
        self.live.local_setup.cancel();
        self.live.login.cancel();
        self.gateway_url = Some(redact_display_url(u));
        let g = glue::bump_connection_generation(self);
        let (pu, tu) = (u.to_owned(), u.to_owned());
        self.live.connect_busy = true;
        let run = move || probe_remote_auth(&pu, &[]);
        let dn = move |s: &mut Ws, o, w: &mut Win, c: &mut Cx<'_>| finish_probe(s, g, &tu, o, w, c);
        if spawn_worker("wings-remote-probe", w, c, run, dn) {
            c.notify();
        } else {
            self.live.connect_busy = false;
            self.fail_connect("Could not start gateway probe worker.", true, c);
        }
        true
    }
    pub(crate) fn apply_probe_dispatch(&mut self, u: &str, d: Pd, w: &mut Win, c: &mut Cx<'_>) {
        match d {
            Pd::StartOAuth(msg) if isolated() => self.fail_connect(msg, false, c),
            Pd::StartOAuth(_) => {
                self.set_gateway_text(&normalize_gateway_url(u), false, c);
                if !self.live.login.busy() {
                    self.toggle_browser_signin(w, c);
                }
            }
            Pd::NeedsToken(m) | Pd::Error(m) => self.fail_connect(m, true, c),
            Pd::ConnectDirect(u) => self.connect_connection(direct_conn(u, String::new()), w, c),
        }
    }
    /// Starts or cancels the system-browser OAuth sign-in flow.
    pub fn toggle_browser_signin(&mut self, win: &mut Window, cx: &mut WsCx<'_>) {
        if self.live.login.busy() {
            self.live.login.cancel();
            self.live.connect_error = None;
            log_disconnected(None);
            return cx.notify();
        }
        if self.is_dialing() {
            return;
        }
        if isolated() {
            let msg = "Browser sign-in is disabled while isolation guards are active.";
            return self.fail_connect(msg, false, cx);
        }
        let n = normalize_gateway_url(self.gateway_input.read(cx).text());
        let installed = n.is_empty().then(signin::installed_origin);
        let origin = installed.unwrap_or_else(|| signin::normalize_gateway_url(&n));
        let Some(origin) = origin else {
            let msg = if n.starts_with("http://") {
                "Browser sign-in requires an HTTPS gateway URL (e.g. https://your-server.example)."
            } else if n.contains(['@', '?', '#', '%']) {
                "Remove credentials, query parameters, or fragments for browser sign-in."
            } else {
                "Enter a valid HTTPS gateway URL (e.g. https://your-server.example or /hermes)."
            };
            return self.fail_connect(msg, false, cx);
        };
        self.set_gateway_text(&origin, false, cx);
        let Some(attempt) = self.live.login.begin(&origin) else {
            return self.fail_connect(self.live.login.error.clone(), true, cx);
        };
        self.live.connect_error = None;
        let attempt = Arc::new(attempt);
        let w_attempt = Arc::clone(&attempt);
        let run = move || w_attempt.run();
        let dn =
            move |s: &mut Ws, r, w: &mut Win, c: &mut Cx<'_>| finish_login(s, &attempt, r, w, c);
        if spawn_worker("wings-browser-signin", win, cx, run, dn) {
            cx.notify();
        } else {
            self.live.login.cancel();
            self.fail_connect("Could not start browser sign-in worker.", true, cx);
        }
    }
    fn finish_offline(&mut self, clear_url: bool, cx: &mut WsCx<'_>) {
        crate::first_run::cancel_local_start(self);
        log_disconnected(None);
        self.shell
            .dismiss_toast(crate::live_client::CONNECTING_TOAST_ID);
        wings_protocol::ssh_remote::keep_only(None);
        self.live.reset_for_offline();
        crate::live_bridge::plugin_chrome_bridge::clear(&mut self.shell);
        self.cancel_voice();
        (self.rename, self.delete, self.shell.context_usage_panel) = (None, None, None);
        self.image_lightbox.clear();
        self.secondary.upstream().cancel_pending_connect();
        self.secondary.upstream().set_connection(None);
        if clear_url {
            self.gateway_url = None;
        }
        if clear_url || self.is_live_mode() {
            self.connection_mode = ConnectionMode::Disconnected;
            crate::link_preview_glue::clear_shared(cx);
            glue::reset_offline_workspace(&mut self.workspace, clear_url);
            wings_transcript::view::trim_thumbnails();
            self.project_client_now(cx);
            (self.live.last_timeline_rev, self.live.last_projection_key) = (None, None);
        } else {
            self.workspace.transcript.pr_loading.clear();
            self.workspace.transcript.linear_loading.clear();
        }
        cx.notify();
    }
    /// Cancels an in-flight connection or browser sign-in attempt.
    pub fn cancel_connect(&mut self, cx: &mut WsCx<'_>) {
        type Pcg = ProtocolClientGlobal;
        self.secondary.upstream().cancel_pending_connect();
        let phase = cx.try_global::<Pcg>().map(|g| g.0.phase);
        if phase == Some(Phase::Online) {
            self.shell
                .dismiss_toast(crate::live_client::CONNECTING_TOAST_ID);
            self.live.local_setup.cancel();
            self.live.login.cancel();
            if self.live.connect_busy {
                glue::bump_connection_generation(self);
            }
            (self.live.connect_busy, self.live.connect_error) = (false, None);
            return cx.notify();
        }
        if phase.is_some_and(|p| p != Phase::Setup) {
            cx.update_global::<Pcg, _>(|g, _| g.0.disconnect());
        }
        self.finish_offline(false, cx);
    }
    /// Cleanly disconnects from the active gateway and clears transient caches.
    pub fn disconnect(&mut self, cx: &mut WsCx<'_>) {
        self.flush_live_draft_now(cx);
        self.secondary.upstream().cancel_pending_connect();
        if cx.has_global::<ProtocolClientGlobal>() {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.disconnect());
            crate::unsent_glue::save(cx);
        }
        self.finish_offline(true, cx);
    }
}
#[cfg(test)]
#[path = "connect_card_tests.rs"]
mod tests;
