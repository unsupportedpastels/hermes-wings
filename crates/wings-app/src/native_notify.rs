//! Native OS notification policy, sanitization, dispatch, and response routing
//! backed by GPUI `0.3.0` system notification and window-attention APIs.
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::attention::machines;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;
use gpui::{
    App, BorrowAppContext, Context, EntityId, Global, SystemNotification as SysNotif,
    SystemNotificationResponse as SysResp, Window, WindowHandle, WindowId,
};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};
use wings_protocol::core::{Decision, Phase, Tab};
use wings_shell::model::NavDestination;

#[path = "native_notify_activate.rs"]
pub(crate) mod activate;
#[path = "native_notify_events.rs"]
pub(crate) mod events;
#[path = "native_notify_prefs.rs"]
pub(crate) mod prefs_store;
#[path = "native_notify_text.rs"]
mod text;
pub(crate) use activate::parse_bridge_request;
#[cfg(test)]
pub(crate) use activate::prepare_for_windows;
use activate::{route_live_tab, window_tab_owner};
#[cfg(test)]
pub(crate) use prefs_store::load_prefs_from_raw;
pub(crate) use prefs_store::parse_prefs_value;
use text::{build_dedupe_key, clean_sid, sanitize_actions};
pub(crate) use text::{build_tag, q_id, sanitize_body, sanitize_title, truncate_session_name};

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;
type Kind = NativeNotifyKind;
type Req = NativeNotifyRequest;
type St = NativeNotifyState;
type Route = PendingNotifyRoute;
type WinCtx = NotifyWindowContext;
pub(crate) const NATIVE_NOTIFY_PREF_KEY: &str = "hermes:native-notifications";
pub(crate) const DEFAULT_COALESCE_TTL_MS: u64 = 1_000;
const MAX_COALESCE_TTL_MS: u64 = 86_400_000;
pub(crate) const MAX_DEDUPE_ENTRIES: usize = 256;
pub(crate) const MAX_TRACKED_SESSIONS: usize = 100;
pub(crate) const MAX_PENDING_ROUTES: usize = 64;
const MAX_WINDOW_STATES: usize = 64;
pub(crate) const MAX_SESSION_NAME_CHARS: usize = 80;
pub(crate) const MAX_TITLE_CHARS: usize = 120;
pub(crate) const MAX_BODY_CHARS: usize = 500;
pub(crate) const MAX_ACTIONS: usize = 4;
pub(crate) const MAX_TAG_CHARS: usize = 128;
pub(crate) const ACTION_APPROVE_ID: &str = "approve";
pub(crate) const ACTION_DENY_ID: &str = "deny";
pub(crate) const CHOICE_APPROVE: &str = "once";
pub(crate) const CHOICE_DENY: &str = "deny";

/// Notification category matching Hermes Desktop's `hermes:native-notifications` contract.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum NativeNotifyKind {
    Approval,
    Input,
    TurnDone,
    TurnError,
    BackgroundDone,
    Inbox,
    Credits,
    #[default]
    Plugin,
}
pub(super) const KIND_KEYS: [(Kind, &str, &str); 8] = [
    (Kind::Approval, "approval", "approval"),
    (Kind::Input, "input", "input"),
    (Kind::TurnDone, "turnDone", "turn-done"),
    (Kind::TurnError, "turnError", "turn-error"),
    (Kind::BackgroundDone, "backgroundDone", "background-done"),
    (Kind::Inbox, "inbox", "inbox"),
    (Kind::Credits, "credits", "credits"),
    (Kind::Plugin, "plugin", "plugin"),
];
impl NativeNotifyKind {
    pub(crate) const fn as_str(self) -> &'static str {
        KIND_KEYS[self as usize].1
    }
    const fn tag_slug(self) -> &'static str {
        KIND_KEYS[self as usize].2
    }
    pub(crate) fn from_str_opt(raw: &str) -> Option<Self> {
        let mut norm = String::with_capacity(raw.len());
        for c in raw.trim().chars().filter(|c| !matches!(c, '_' | '-')) {
            norm.push(c.to_ascii_lowercase());
        }
        KIND_KEYS
            .iter()
            .find_map(|&(k, key, _)| key.eq_ignore_ascii_case(&norm).then_some(k))
    }
}
/// Parsed user preferences for native OS notifications (all enabled by default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeNotifyPrefs {
    pub(crate) enabled: bool,
    pub(crate) kinds: [bool; 8],
}
impl Default for NativeNotifyPrefs {
    fn default() -> Self {
        Self {
            enabled: true,
            kinds: [true; 8],
        }
    }
}
impl NativeNotifyPrefs {
    pub(crate) const fn is_kind_enabled(&self, kind: Kind) -> bool {
        self.enabled && self.kinds[kind as usize]
    }
}
/// Unsanitized request passed to [`NativeNotifyState::prepare_notification`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NativeNotifyRequest {
    pub(crate) kind: Kind,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) profile: Option<String>,
    pub(crate) slot: Option<u64>,
    pub(crate) view_id: Option<u64>,
    pub(crate) session_id: Option<String>,
    pub(crate) focus_session_id: Option<String>,
    pub(crate) tag: Option<String>,
    pub(crate) coalesce_key: Option<String>,
    pub(crate) coalesce_ttl_ms: Option<u64>,
    pub(crate) global: bool,
    pub(crate) actions: Vec<(String, String)>,
    pub(crate) approval_id: Option<String>,
    pub(crate) approval_decision: Option<Decision>,
    pub(crate) activate: Option<String>,
    pub(crate) action_activates: HashMap<String, String>,
    pub(crate) from_webview: bool,
    pub(crate) bypass_gate: bool,
}
impl NativeNotifyRequest {
    pub(crate) fn new(kind: Kind, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            body: body.into(),
            ..Self::default()
        }
    }
}
/// Focus and active-session context evaluated by [`NativeNotifyState::should_fire`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NotifyWindowContext {
    pub(crate) window_active: bool,
    pub(crate) window_visible: bool,
    pub(crate) active_profile: Option<String>,
    pub(crate) active_session_id: Option<String>,
}
/// Prepared GPUI notification ready to deliver without mutating policy state further.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreparedNotification {
    pub(crate) notification: SysNotif,
    pub(crate) request_attention: bool,
}
/// Live-bound route stored per dispatched notification tag until activated, dismissed, or evicted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingNotifyRoute {
    pub(crate) seq: u64,
    pub(crate) kind: Kind,
    pub(crate) window_id: Option<WindowId>,
    pub(crate) profile: Option<String>,
    pub(crate) slot: Option<u64>,
    pub(crate) view_id: Option<u64>,
    pub(crate) session_id: Option<String>,
    pub(crate) focus_session_id: Option<String>,
    pub(crate) approval_id: Option<String>,
    pub(crate) approval_decision: Option<Decision>,
    pub(crate) activate: Option<String>,
    pub(crate) action_activates: HashMap<String, String>,
    pub(crate) connection_generation: u64,
    pub(crate) from_webview: bool,
}
type WinFocus = (WindowId, bool, bool, Option<String>, Option<String>);
/// Process-wide bounded state for native OS notifications and window attention.
#[derive(Default)]
pub(crate) struct NativeNotifyState {
    pub(crate) prefs: NativeNotifyPrefs,
    prefs_hydrated: bool,
    handler_installed: bool,
    pub(crate) dedupe: HashMap<String, (Instant, Duration)>,
    pub(crate) tracked_sessions: VecDeque<String>,
    pub(crate) pending_routes: HashMap<String, Route>,
    pub(crate) pending_activate: Option<activate::PendingActivate>,
    pub(crate) window_states: HashMap<EntityId, WinFocus>,
    pub(crate) attention_requested: bool,
    pub(super) seq: u64,
}
impl Global for NativeNotifyState {}
fn evict_if_full<V, K: Ord>(m: &mut HashMap<String, V>, cap: usize, key: impl Fn(&V) -> K) {
    while m.len() >= cap {
        let cmp = |(a, va): &(&String, &V), (b, vb): &(&String, &V)| {
            key(va).cmp(&key(vb)).then_with(|| a.cmp(b))
        };
        let Some(k) = m.iter().min_by(cmp).map(|(k, _)| k.clone()) else {
            break;
        };
        m.remove(&k);
    }
}
impl NativeNotifyState {
    pub(crate) fn is_prefs_hydrated(&self) -> bool {
        self.prefs_hydrated
    }
    /// Records `session_id` as recently interacted in the bounded 100-entry LRU.
    pub(crate) fn note_session(&mut self, session_id: &str) {
        let Some(clean) = clean_sid(session_id) else {
            return;
        };
        if let Some(pos) = self.tracked_sessions.iter().position(|id| id == clean) {
            self.tracked_sessions.remove(pos);
        }
        while self.tracked_sessions.len() >= MAX_TRACKED_SESSIONS {
            self.tracked_sessions.pop_front();
        }
        self.tracked_sessions.push_back(clean.to_owned());
    }
    pub(crate) fn is_tracked(&self, sid: &str) -> bool {
        self.tracked_sessions.iter().any(|id| id == sid)
    }
    /// Evaluates whether a notification should fire given prefs, focus, and session LRU.
    pub(crate) fn should_fire(&self, k: Kind, global: bool, sid: Option<&str>, c: &WinCtx) -> bool {
        if !self.prefs.is_kind_enabled(k) {
            return false;
        }
        let bg = !c.window_visible || !c.window_active;
        if global {
            return bg;
        }
        let act = c.active_session_id.as_deref();
        let same = sid.is_some() && sid == act;
        match k {
            Kind::Approval | Kind::Input => bg || sid.is_some_and(|id| act != Some(id)),
            Kind::TurnDone | Kind::TurnError => {
                bg && sid.is_some_and(|id| same || self.is_tracked(id))
            }
            _ => bg && same,
        }
    }
    /// Validates policy, dedupe/coalesce, sanitization, and route registration for one request.
    pub(crate) fn prepare_notification(
        &mut self,
        mut req: Req,
        ctx: &WinCtx,
        gen_id: u64,
        window_id: Option<WindowId>,
        sec: &[&str],
        now: Instant,
    ) -> Option<PreparedNotification> {
        let opt = |v: &Option<String>| v.as_deref().and_then(clean_sid).map(str::to_owned);
        let had_profile = req.profile.as_deref().is_some_and(|p| !p.trim().is_empty());
        let (prof, sid, fsid) = (
            activate::request_profile(&mut req, ctx),
            opt(&req.session_id),
            opt(&req.focus_session_id),
        );
        let unroutable_profile = had_profile && prof.is_none();
        let diff_prof =
            prof.is_some() && ctx.active_profile.is_some() && prof != ctx.active_profile;
        let eff_ctx = if diff_prof {
            WinCtx {
                active_session_id: None,
                ..ctx.clone()
            }
        } else {
            ctx.clone()
        };
        let bypass = req.from_webview && req.bypass_gate;
        if !bypass && !self.should_fire(req.kind, req.global, sid.as_deref(), &eff_ctx) {
            return None;
        }
        let mut title = sanitize_title(&req.title, sec);
        let body = sanitize_body(&req.body, sec);
        if title.is_empty() && body.is_empty() {
            return None;
        }
        if title.is_empty() {
            title = crate::APP_DISPLAY_NAME.to_owned();
        }
        let (ck, rt) = (req.coalesce_key.as_deref(), req.tag.as_deref());
        let dk = build_dedupe_key(req.kind, ck, prof.as_deref(), sid.as_deref(), rt);
        let ms = req.coalesce_ttl_ms.filter(|&m| m > 0);
        let ttl = Duration::from_millis(
            ms.unwrap_or(DEFAULT_COALESCE_TTL_MS)
                .min(MAX_COALESCE_TTL_MS),
        );
        self.dedupe
            .retain(|_, (at, w)| now.saturating_duration_since(*at) < *w);
        if self.dedupe.contains_key(&dk) {
            return None;
        }
        evict_if_full(&mut self.dedupe, MAX_DEDUPE_ENTRIES, |(a, w)| {
            (a.checked_add(*w), *a)
        });
        self.dedupe.insert(dk, (now, ttl));
        self.seq = self.seq.wrapping_add(1);
        let tag = build_tag(req.kind, rt, self.seq);
        let (slot, vid, aid, dec) = if req.from_webview {
            (None, None, None, None)
        } else {
            (
                req.slot,
                req.view_id,
                req.approval_id,
                req.approval_decision,
            )
        };
        if !self.pending_routes.contains_key(&tag) {
            evict_if_full(&mut self.pending_routes, MAX_PENDING_ROUTES, |r| r.seq);
        }
        let route = Route {
            seq: self.seq,
            kind: req.kind,
            window_id,
            profile: prof,
            slot,
            view_id: (!unroutable_profile).then_some(vid).flatten(),
            session_id: (!unroutable_profile).then_some(sid).flatten(),
            focus_session_id: (!unroutable_profile).then_some(fsid).flatten(),
            approval_id: aid,
            approval_decision: dec,
            activate: (!unroutable_profile)
                .then(|| {
                    req.activate
                        .as_deref()
                        .and_then(activate::normalize_activate_route)
                })
                .flatten(),
            action_activates: if unroutable_profile {
                HashMap::new()
            } else {
                req.action_activates
                    .into_iter()
                    .filter_map(|(k, v)| Some((k, activate::normalize_activate_route(&v)?)))
                    .collect()
            },
            connection_generation: gen_id,
            from_webview: req.from_webview,
        };
        self.pending_routes.insert(tag.clone(), route);
        let request_attention = !ctx.window_active || !ctx.window_visible;
        self.attention_requested |= request_attention;
        let actions = sanitize_actions(req.actions, sec);
        let notification = SysNotif {
            tag: tag.into(),
            title: title.into(),
            body: body.into(),
            actions,
        };
        Some(PreparedNotification {
            notification,
            request_attention,
        })
    }
    /// Removes and returns the single-use route bound to `tag`.
    pub(crate) fn take_route(&mut self, tag: &str) -> Option<Route> {
        self.pending_routes.remove(tag)
    }
    /// Clears `attention_requested` and removes/returns pending tags tied to `active_sid`.
    #[cfg(test)]
    pub(crate) fn on_window_activated(&mut self, active_sid: Option<&str>) -> Vec<String> {
        self.on_window_activated_scoped(None, active_sid)
    }
    /// Clears `attention_requested` and removes pending tags matching `(active_profile, active_sid)`.
    pub(crate) fn on_window_activated_scoped(
        &mut self,
        active_profile: Option<&str>,
        active_sid: Option<&str>,
    ) -> Vec<String> {
        self.attention_requested = false;
        let Some(a) = active_sid.filter(|id| !id.is_empty()) else {
            return Vec::new();
        };
        let hit = |r: &Route| {
            let prof_ok =
                active_profile.is_none_or(|ap| r.profile.as_deref().is_none_or(|p| p == ap));
            prof_ok
                && (r.session_id.as_deref() == Some(a) || r.focus_session_id.as_deref() == Some(a))
        };
        let mut tags: Vec<String> = self
            .pending_routes
            .iter()
            .filter(|&(_, r)| hit(r))
            .map(|(t, _)| t.clone())
            .collect();
        tags.sort();
        tags.iter().for_each(|t| _ = self.pending_routes.remove(t));
        tags
    }
    pub(crate) fn record_win(
        &mut self,
        eid: EntityId,
        wid: WindowId,
        active: bool,
        visible: bool,
        profile: Option<String>,
        sid: Option<String>,
    ) {
        if !self.window_states.contains_key(&eid) && self.window_states.len() >= MAX_WINDOW_STATES {
            self.window_states.clear();
        }
        self.window_states
            .insert(eid, (wid, active, visible, profile, sid));
    }
}
/// Pure suppression predicate combining preset and process-wide isolation flags.
pub(crate) const fn is_suppressed(preset: bool, kc: bool, plat: bool, wv: bool) -> bool {
    preset || kc || plat || wv
}
fn env_suppressed() -> bool {
    let kc = wings_protocol::credentials::os_keychain_denied();
    let (pl, wv) = (
        wings_platform::real_web_view_denied(),
        wings_webview::guards::real_web_view_denied(),
    );
    is_suppressed(false, kc, pl, wv)
}
/// Returns `true` when native OS notifications and window attention must be suppressed.
pub(crate) fn notifications_suppressed(ws: &Ws) -> bool {
    ws.options.state_preset.is_some() || env_suppressed()
}
/// Registers GPUI's global system-notification response handler once per app instance.
pub(crate) fn install_notification_response_handler(cx: &mut App) {
    let had =
        cx.update_default_global::<St, _>(|s, _| std::mem::replace(&mut s.handler_installed, true));
    if !had {
        cx.on_system_notification_response(|r, cx| {
            // GPUI 0.3.0 invokes this callback outside `App::update`, so `cx.defer`
            // can stay queued while idle; spawn a foreground turn that enters `update`.
            cx.spawn(async move |cx| cx.update(|cx| handle_response(r, cx)))
                .detach();
        });
        cx.on_window_closed(|cx, id| activate::prune_window(id, cx))
            .detach();
    }
}
/// Installs per-window focus/visibility observers, response handler, and startup prefs once.
pub(crate) fn attach_window(ws: &Ws, w: &mut Window, cx: &mut Cx<'_>) {
    let (eid, wid) = (cx.entity_id(), w.window_handle().window_id());
    let (act, vis) = (w.is_window_active(), w.visibility().is_visible());
    let live: HashSet<WindowId> = cx.windows().into_iter().map(|h| h.window_id()).collect();
    let (prof0, sid0) = window_tab_owner(ws, cx);
    let (attached, hydrate) = cx.update_default_global::<St, _>(|st, _| {
        st.window_states.retain(|_, f| live.contains(&f.0));
        let seen = st.window_states.contains_key(&eid);
        st.record_win(eid, wid, act, vis, prof0, sid0);
        (seen, !std::mem::replace(&mut st.prefs_hydrated, true))
    });
    if hydrate && !notifications_suppressed(ws) && !ws.options.headless_smoke {
        let p = prefs_store::load_startup_prefs();
        cx.update_default_global::<St, _>(|st, _| st.prefs = p);
    }
    install_notification_response_handler(cx);
    if attached {
        return;
    }
    cx.observe_window_activation(w, move |this, w, cx| {
        let (a, v) = (w.is_window_active(), w.visibility().is_visible());
        crate::tray_glue::on_activation(w, a, cx);
        if !a {
            crate::rail_glue::on_deactivate(this, w, cx);
        }
        let (prof, sid) = window_tab_owner(this, cx);
        let tags = cx.update_default_global::<St, _>(|st, _| {
            let prev = st.window_states.get(&eid).is_some_and(|f| f.1);
            st.record_win(eid, wid, a, v, prof.clone(), sid.clone());
            let chat = this.shell.active_nav == NavDestination::Chats
                && this.group_chats.active_room.is_none();
            if a && v && !prev && chat {
                return st.on_window_activated_scoped(prof.as_deref(), sid.as_deref());
            }
            st.attention_requested &= !a;
            Vec::new()
        });
        if !tags.is_empty() && !notifications_suppressed(this) {
            dismiss_tags(&tags, cx);
        }
    })
    .detach();
    cx.observe_window_visibility(w, move |this, v, w, cx| {
        let a = w.is_window_active();
        let (prof, sid) = window_tab_owner(this, cx);
        cx.update_default_global::<St, _>(|st, _| {
            st.record_win(eid, wid, a, v.is_visible(), prof, sid);
        });
    })
    .detach();
}
/// Applies and persists an inbound device-local `hermes:native-notifications` value.
pub(crate) fn apply_guest_pref_at(
    ws: &Ws,
    values: &Map<String, Value>,
    prefs_path: Option<&Path>,
    cx: &mut Cx<'_>,
) -> bool {
    let Some(p) = values
        .get(NATIVE_NOTIFY_PREF_KEY)
        .and_then(parse_prefs_value)
    else {
        return false;
    };
    cx.update_default_global::<St, _>(|st, _| {
        st.prefs = p.clone();
        st.prefs_hydrated = true;
    });
    let has_preset = ws.options.state_preset.is_some();
    if let Some(target) =
        prefs_store::resolve_persist_path(has_preset, ws.options.headless_smoke, prefs_path)
    {
        let _ = prefs_store::save_to(&target, &p);
    }
    true
}
/// Dispatches a native OS notification for an inbound `guest.notify` bridge payload.
pub(crate) fn dispatch_from_bridge(ws: &Ws, v: &Value, w: &mut Window, cx: &mut Cx<'_>) -> bool {
    dispatch_request(ws, parse_bridge_request(v), w, cx)
}
/// Dispatches a single notification request against `w` when not suppressed.
pub(crate) fn dispatch_request(ws: &Ws, mut req: Req, w: &mut Window, cx: &mut Cx<'_>) -> bool {
    let (eid, wid) = (cx.entity_id(), w.window_handle().window_id());
    let (act, vis) = (w.is_window_active(), w.visibility().is_visible());
    let (aprof, asid) = window_tab_owner(ws, cx);
    let live: HashSet<WindowId> = cx.windows().into_iter().map(|h| h.window_id()).collect();
    cx.update_default_global::<St, _>(|st, _| {
        st.window_states.retain(|_, f| live.contains(&f.0));
        st.record_win(eid, wid, act, vis, aprof.clone(), asid.clone());
    });
    if notifications_suppressed(ws) {
        return false;
    }
    if req.profile.is_none() && req.session_id.is_some() && !req.from_webview {
        req.profile = aprof.clone();
    }
    let ctx = WinCtx {
        window_active: act,
        window_visible: vis,
        active_profile: aprof,
        active_session_id: asid,
    };
    let (c, k) = (ws.active_card_token(cx), ws.secondary.active_secret());
    let (sent, attn) = emit_batch([req], &ctx, Some(wid), &[&c, &k], cx);
    if attn {
        w.request_attention();
    }
    sent
}
fn emit_batch(
    reqs: impl IntoIterator<Item = Req>,
    ctx: &WinCtx,
    wid: Option<WindowId>,
    sec: &[&str],
    cx: &mut App,
) -> (bool, bool) {
    install_notification_response_handler(cx);
    let g = events::observation_epoch(cx);
    let (now, mut sent, mut attn) = (Instant::now(), false, false);
    for req in reqs {
        let p = cx.update_default_global::<St, _>(|s, _| {
            activate::prepare_for_windows(s, req, ctx, wid, g, sec, now)
        });
        if let Some(p) = p {
            cx.show_system_notification(p.notification);
            (sent, attn) = (true, attn || p.request_attention);
        }
    }
    (sent, attn)
}
/// Dispatches live-sync requests using the workspace entity's tracked window state,
/// deferring `Window::request_attention` to avoid re-entrant entity borrows.
pub(crate) fn dispatch_for_entity(ws: &Ws, reqs: Vec<Req>, sec: &[&str], cx: &mut Cx<'_>) {
    let (eid, fb) = (cx.entity_id(), cx.active_window().is_some());
    let (aprof, asid) = window_tab_owner(ws, cx);
    let live: HashSet<WindowId> = cx.windows().into_iter().map(|h| h.window_id()).collect();
    let (wid, ctx) = cx.update_default_global::<St, _>(|st, _| {
        st.window_states.retain(|_, f| live.contains(&f.0));
        if let Some(entry) = st.window_states.get_mut(&eid) {
            (entry.3, entry.4) = (aprof.clone(), asid.clone());
        }
        let f = st.window_states.get(&eid).map(|x| (x.0, x.1, x.2));
        let c = WinCtx {
            window_active: f.map_or(fb, |x| x.1),
            window_visible: f.is_none_or(|x| x.2),
            active_profile: aprof.clone(),
            active_session_id: asid,
        };
        (f.map(|x| x.0), c)
    });
    if reqs.is_empty() || notifications_suppressed(ws) {
        return;
    }
    let reqs = reqs.into_iter().map(|mut req| {
        if req.profile.is_none() && req.session_id.is_some() && !req.from_webview {
            req.profile = aprof.clone();
        }
        req
    });
    if emit_batch(reqs, &ctx, wid, sec, cx).1
        && let Some(id) = wid
    {
        App::defer(cx, move |cx| request_attention_for(id, cx));
    }
}
fn request_attention_for(id: WindowId, cx: &mut App) {
    if let Some(h) = find_ws_win(Some(id), cx) {
        let _ = h.update(cx, |ws, w, _| {
            let bg = !w.is_window_active() || !w.visibility().is_visible();
            if !notifications_suppressed(ws) && bg {
                w.request_attention();
            }
        });
    }
}
pub(crate) fn dismiss_tags(tags: &[String], cx: &App) {
    tags.iter()
        .for_each(|t| cx.dismiss_system_notification(t).detach());
}
fn find_ws_win(pref: Option<WindowId>, cx: &App) -> Option<WindowHandle<Ws>> {
    pref.and_then(|id| cx.windows().into_iter().find(|h| h.window_id() == id))
        .and_then(|h| h.downcast::<Ws>())
        .or_else(|| cx.active_window().and_then(|h| h.downcast::<Ws>()))
        .or_else(|| cx.windows().into_iter().find_map(|h| h.downcast::<Ws>()))
}
fn handle_response(resp: SysResp, cx: &mut App) {
    let Some(r) = cx.update_default_global::<St, _>(|s, _| s.take_route(resp.tag.as_ref())) else {
        return;
    };
    let Some(h) = find_ws_win(r.window_id, cx) else {
        if !env_suppressed() {
            cx.activate(true);
        }
        return;
    };
    cx.activate(true);
    crate::tray_glue::restore(cx);
    let _ = h.update(cx, |ws, w, cx| {
        w.activate_window();
        apply_route(ws, &r, resp.action_id.as_deref(), w, cx);
    });
}
fn approval_choice(r: &Route, act: Option<&str>, g: u64) -> Option<&'static str> {
    if r.from_webview
        || r.kind != Kind::Approval
        || r.approval_id.is_none()
        || r.connection_generation != g
    {
        return None;
    }
    match act? {
        ACTION_APPROVE_ID => Some(CHOICE_APPROVE),
        ACTION_DENY_ID => Some(CHOICE_DENY),
        _ => None,
    }
}
fn apply_route(ws: &mut Ws, r: &Route, act: Option<&str>, w: &mut Window, cx: &mut Cx<'_>) {
    let live = ws.is_live_mode();
    let gateway = events::observation_epoch(cx);
    if live && gateway != r.connection_generation {
        return;
    }
    activate::clear_pending_activate(cx);
    if activate::open_activate_route(ws, r, act, w, cx) {
        cx.notify();
        return;
    }
    let sid = r.focus_session_id.as_deref().or(r.session_id.as_deref());
    if !r.from_webview && live && machines::open_own(ws, r.profile.as_deref(), sid, w, cx) {
        crate::focus_return::suppress_closing_restore(ws);
        return;
    }
    if live
        && cx.has_global::<Pcg>()
        && cx.update_global::<Pcg, _>(|g, _| route_live_tab(&mut g.0, r, sid))
    {
        crate::teammate_waits_glue::agent_open::cancel(ws, cx);
        crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
        ws.sync_live_after(w, cx);
        if let Some(id) = sid {
            cx.update_default_global::<St, _>(|s, _| s.note_session(id));
        }
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
        crate::focus_return::suppress_closing_restore(ws);
    } else if !live && let Some(id) = sid {
        let mut agent_ok = true;
        if let Some(p) = r.profile.as_deref().filter(|p| !p.is_empty()) {
            ws.workspace.select_agent(p, Some(&mut ws.shell));
            agent_ok = norm_profile(&ws.workspace.active_profile) == norm_profile(p);
        }
        if agent_ok {
            ws.workspace.select_session(Some(id), Some(&mut ws.shell));
            ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
            crate::focus_return::suppress_closing_restore(ws);
        }
    }
    if let Some(ch) = approval_choice(r, act, gateway)
        && live
        && ws.connection_mode == ConnectionMode::Connected
        && let (Some(aid), Some(dec)) = (r.approval_id.as_deref(), r.approval_decision.as_ref())
        && is_approval_live(r, aid, dec, ch, cx)
    {
        let find = |ws: &Ws| {
            ws.live
                .approval_decisions
                .iter()
                .find_map(|(k, v)| (v == dec).then(|| k.clone()))
        };
        let cid = find(ws).or_else(|| {
            ws.live.last_timeline_rev = None;
            ws.project_client_now(cx);
            find(ws)
        });
        if let Some(id) = cid {
            let choice = if ch == "deny" {
                wings_transcript::model::ApprovalChoice::Deny
            } else {
                wings_transcript::model::ApprovalChoice::Once
            };
            crate::approval_glue::answer(ws, &id, choice, None, cx);
        }
    }
    cx.notify();
}
fn is_approval_live(r: &Route, aid: &str, dec: &Decision, ch: &str, cx: &App) -> bool {
    cx.try_global::<Pcg>().is_some_and(|g| {
        g.0.tabs.iter().any(|t| {
            g.0.phase_for(t) == Phase::Online
                && !g.0.opening_tab(t.view_id)
                && !t.retry
                && r.profile.as_deref().is_none_or(|p| t.profile == p)
                && r.session_id.as_deref().is_none_or(|id| t.owns_session(id))
                && t.chat.questions.front().is_some_and(|q| {
                    q.approval
                        && !q.waiting
                        && q.generation
                            .is_none_or(|gen_id| gen_id == t.chat.generation)
                        && q_id(&q.id) == aid
                        && t.decision_for(q) == *dec
                        && q.allows(ch)
                })
        })
    })
}
pub(crate) fn poll_pending_activate(ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>) {
    activate::poll_pending_activate_at(ws, Instant::now(), w, cx);
}
pub(crate) fn poll_pending_activate_at(ws: &mut Ws, now: Instant, w: &mut Window, cx: &mut Cx<'_>) {
    activate::poll_pending_activate_at(ws, now, w, cx);
}
pub(crate) fn clear_pending_activate_for(owner_id: EntityId, cx: &mut App) {
    activate::clear_pending_activate_for(owner_id, cx);
}
pub(crate) fn accept_switch_origin(ws: &Ws, owner_id: EntityId, target: &str, cx: &mut App) {
    activate::accept_switch_origin(ws, owner_id, target, cx);
}
pub(crate) fn accept_switch_nav(
    owner_id: EntityId,
    target: &str,
    nav: NavDestination,
    cx: &mut App,
) {
    activate::accept_switch_nav(owner_id, target, nav, cx);
}
fn shown<'a>(ws: &Ws, cx: &'a App) -> Option<&'a Tab> {
    let g = ws.is_live_mode().then(|| cx.try_global::<Pcg>())??;
    let split = ws.live.splits.as_ref().is_some_and(|l| l.host.is_some());
    let view = split.then(|| ws.front_chat()).flatten();
    crate::live_client::helpers::displayed_tab(&g.0, view)
}
pub(crate) fn active_profile(ws: &Ws, cx: &App) -> Option<String> {
    shown(ws, cx)
        .and_then(|t| text::tab_profile(&t.profile))
        .or_else(|| text::tab_profile(&ws.workspace.active_profile))
}
pub(crate) fn active_sid(ws: &Ws, cx: &App) -> Option<String> {
    shown(ws, cx).and_then(tab_sid).or_else(|| {
        ws.workspace
            .active_session_id
            .as_deref()
            .and_then(clean_sid)
            .map(str::to_owned)
    })
}
pub(crate) fn tab_sid(t: &Tab) -> Option<String> {
    let raw = [&t.chat.id, &t.chat.stored][usize::from(t.chat.id.is_empty())];
    (!raw.is_empty()).then(|| raw.clone())
}
#[cfg(test)]
#[path = "native_notify_tests.rs"]
mod tests;
