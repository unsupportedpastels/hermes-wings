//! The tray shares the setup read. A plan check is only for a visible Mobile card.
use super::{NotificationItem, token};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::workspace_mutations::norm_profile;
use gpui::{App, BorrowAppContext, Context, Global, Window};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_protocol::remote_owner;
use wings_shell::model::{
    FreeTierNoticeCard as Card, FreeTierNoticeTone as Tone, NotificationTrayRow,
};

type C<'a> = Context<'a, Ws>;
pub(crate) const FREE: &str = "free-tier-notice";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Owner(u64, u128, String);

pub(crate) fn owner(profile: &str, cx: &App) -> Option<Owner> {
    let client = &cx.try_global::<Pcg>()?.0;
    let profile = norm_profile(profile);
    let target = (profile != client.profile()).then_some(profile);
    let (slot, epoch, name) = client.upstream_rpc_epoch(target)?;
    (norm_profile(&name) == profile).then(|| Owner(slot, epoch.as_u128(), profile.into()))
}

fn route(ws: &Ws, cx: &App) -> Option<Owner> {
    if ws.connection_mode != ConnectionMode::Connected || !ws.is_live_mode() {
        return None;
    }
    owner(&ws.workspace.active_profile, cx)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn text(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[derive(Clone)]
struct Notice {
    key: String,
    card: Card,
    expires: Option<u64>,
    experiment: Option<String>,
    variant: Option<String>,
}
impl Notice {
    fn parse(v: &Value) -> Option<Self> {
        let expires = v["expires_at"].as_f64().map(|n| n as u64);
        if v["placement"] != "tray" || expires.is_some_and(|t| t <= now()) {
            return None;
        }
        let id = text(&v["id"])?;
        let card = Card {
            title: text(&v["title"])?,
            body: text(&v["body"]),
            badge: text(&v["badge"]),
            tone: match v["tone"].as_str() {
                Some("warning") => Tone::Warning,
                Some("danger") => Tone::Danger,
                Some("success") => Tone::Success,
                _ => Tone::Neutral,
            },
            cta_label: text(&v["cta_label"]),
            cta_url: v["cta_url"]
                .as_str()
                .and_then(wings_shell::validate_portal_cta_url),
            dismissible: v["dismissible"].as_bool(),
            unseen: true,
        };
        Some(Self {
            key: token(FREE, &id),
            card,
            expires,
            experiment: text(&v["experiment"]),
            variant: text(&v["experiment_variant"]),
        })
    }
    fn active(&self, hidden: &[String], now: u64) -> bool {
        self.expires.is_none_or(|t| t > now)
            && (self.card.dismissible == Some(false) || !hidden.contains(&self.key))
    }
    fn eligible(&self, answers: &HashMap<String, String>) -> bool {
        self.experiment.as_ref().is_none_or(|key| {
            answers.get(key).is_some_and(|v| {
                !v.is_empty()
                    && v != "control"
                    && self.variant.as_ref().is_none_or(|want| want == v)
            })
        })
    }
}

#[derive(Clone, Default)]
struct Status {
    notices: Vec<Notice>,
    route: Option<bool>,
}
#[derive(Default)]
struct Cache {
    status: HashMap<Owner, Option<Arc<Status>>>,
    setup: HashMap<Owner, Option<bool>>,
}

/// When the bell opens during setup, wait for its read instead of duplicating it.
pub(crate) fn setup_started(profile: &str, cx: &mut App) -> Option<Owner> {
    let key = owner(profile, cx)?;
    let cache = cx.default_global::<Cache>();
    cache.setup.insert(key.clone(), None);
    Some(key)
}

pub(crate) fn setup_checked(profile: &str, free: bool, cx: &mut App) {
    if let Some(key) = owner(profile, cx)
        && let Some(route) = cx.default_global::<Cache>().setup.get_mut(&key)
    {
        *route = Some(free);
    }
}

pub(crate) fn setup_finished(key: Owner, cx: &mut App) {
    let cache = cx.default_global::<Cache>();
    let free = cache.setup.remove(&key).flatten();
    if let Some(Some(status)) = cache.status.get_mut(&key)
        && let Some(free) = free
    {
        Arc::make_mut(status).route = Some(free);
    }
}
impl Global for Cache {}

/// The setup request (and sign-in refresh) and a first tray opening use the same answer.
pub(crate) fn publish(key: Owner, value: Option<&Value>, cx: &mut App) {
    if owner(&key.2, cx).as_ref() != Some(&key) {
        return;
    }
    let cache = &mut cx.default_global::<Cache>().status;
    if cache.len() >= 32 {
        cache.retain(|k, _| k == &key);
    }
    let profile = key.2.clone();
    let status = cache.entry(key).or_default();
    if let Some(v) = value
        .filter(|v| v["has_guest"].is_boolean() && v.get("profile").is_none_or(|p| p == &profile))
    {
        let notices = v["notices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Notice::parse)
            .collect();
        *status = Some(Arc::new(Status {
            notices,
            route: None,
        }));
    } else if status.is_none() {
        *status = Some(Arc::default());
    }
    cx.refresh_windows();
}

#[derive(Default)]
pub(crate) struct Tray {
    owner: Option<Owner>,
    status: Option<Arc<Status>>,
    open: bool,
    serial: u64,
    plan: Option<(String, bool)>,
    free_route: Option<bool>,
    pub(super) paid: bool,
    variants: HashMap<String, String>,
    expiry: Option<gpui::Task<()>>,
    experiment: Option<String>,
}
impl Tray {
    fn active(&self, hidden: &[String]) -> impl Iterator<Item = &Notice> {
        let now = now();
        self.status
            .iter()
            .flat_map(|s| &s.notices)
            .filter(move |n| n.active(hidden, now))
    }
    fn shown(&self, hidden: &[String]) -> Option<&Notice> {
        self.active(hidden).find(|n| n.eligible(&self.variants))
    }
    pub(super) fn item(&self, hidden: &[String]) -> Option<NotificationItem> {
        let n = self.shown(hidden)?;
        Some(NotificationItem {
            token: n.key.clone(),
            row: NotificationTrayRow {
                id: FREE.into(),
                title: n.card.title.clone(),
                action_label: Some(
                    n.card
                        .cta_label
                        .clone()
                        .unwrap_or_else(|| wings_i18n::generated::strings::COMMON_CONTINUE.into()),
                ),
                ..Default::default()
            },
        })
    }
    pub(super) fn card(&self, hidden: &[String], seen: &[String]) -> Option<Card> {
        let n = self.shown(hidden)?;
        Some(Card {
            unseen: !seen.contains(&n.key),
            ..n.card.clone()
        })
    }
    pub(crate) fn closed(&mut self) {
        self.open = false;
        self.paid = false;
    }
}

fn request(client: HttpProxyClient, profile: String, experiment: Option<String>) -> Option<Value> {
    let mut req = ProxyRequest {
        method: "GET".into(),
        path: "/api/providers/oauth".into(),
        profile: Some(profile),
        ..Default::default()
    };
    if let Some(key) = experiment {
        req.method = "POST".into();
        req.path = "/api/webapp/experiments/evaluate".into();
        req.content_type = Some("application/json".into());
        req.body = json!({"experiments":[key]}).to_string().into_bytes();
    }
    let result = crate::live_rest::shared_runtime()?
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(5), client.forward_async(&req)).await
        })
        .ok()?
        .ok()?;
    if !(200..300).contains(&result.status) {
        return None;
    }
    serde_json::from_slice(&result.body).ok()
}

fn account(response: &Value) -> Option<String> {
    let nous = response["providers"]
        .as_array()?
        .iter()
        .find(|p| p["id"] == "nous")?;
    let status = &nous["status"];
    if status["logged_in"] != true || status["free_tier"] == true {
        return None;
    }
    Some(
        text(&status["account_email"])
            .or_else(|| text(&status["email"]))
            .unwrap_or_default(),
    )
}
fn paid(value: &Value) -> Option<bool> {
    if value["ok"] != true
        || !value["error"].is_null() && value["error"] != false && value["error"] != ""
    {
        return None;
    }
    if value["logged_in"] != true {
        return Some(false);
    }
    value["paid_plan"].as_bool()
}

fn current(ws: &Ws, key: &Owner, serial: u64, cx: &App) -> bool {
    ws.shell.notifications_open
        && ws.live.tray.serial == serial
        && route(ws, cx).as_ref() == Some(key)
}
fn check_plan(ws: &mut Ws, key: Owner, cx: &mut C<'_>) {
    let serial = ws.live.tray.serial;
    let Some(client) = crate::remote_chats::client_of(ws, &key.2) else {
        return;
    };
    if wings_protocol::fleet_roster::is_hermes_cloud_url(&client.connection().url) {
        return;
    }
    let profile = key.2.clone();
    // The free route is a readiness verdict, not the presence of a guest identity.
    let check = if ws.live.tray.free_route.is_none() {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.workspace_slot_rpc(
                key.0,
                &profile,
                "setup.runtime_check",
                json!({"profile":profile}),
            )
        })
    } else {
        None
    };
    cx.spawn(async move |weak, cx| {
        if let Some(check) = check {
            let answer = check.recv().await.ok().and_then(Result::ok);
            let proceed = weak.update(cx, |ws, cx| {
                if !current(ws, &key, serial, cx) || ws.shell.mobile_app_notice.is_none() {
                    return false;
                }
                ws.live.tray.free_route = Some(
                    answer
                        .as_ref()
                        .is_some_and(|a| a["free_tier_route"] == true),
                );
                ws.live.tray.free_route != Some(true)
            });
            if !matches!(proceed, Ok(true)) {
                return;
            }
        }
        let providers = cx
            .background_executor()
            .spawn(async move { request(client, profile, None) })
            .await;
        let next = weak.update(cx, |ws, cx| {
            if !current(ws, &key, serial, cx) || ws.shell.mobile_app_notice.is_none() {
                return None;
            }
            let Some(id) = providers.as_ref().and_then(account) else {
                ws.live.tray.plan = None;
                return None;
            };
            if let Some((known, verdict)) = &ws.live.tray.plan
                && *known == id
            {
                ws.live.tray.paid = *verdict;
                cx.notify();
                return None;
            }
            ws.live.tray.plan = None;
            let rpc = cx.update_global::<Pcg, _>(|g, _| {
                g.0.workspace_slot_rpc(
                    key.0,
                    &key.2,
                    "subscription.state",
                    json!({"profile":key.2}),
                )
            })?;
            Some((id, rpc))
        });
        let Ok(Some((id, rpc))) = next else {
            return;
        };
        let Ok(Ok(answer)) = rpc.recv().await else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| {
            if current(ws, &key, serial, cx)
                && answer.get("profile").is_none_or(|p| p == &key.2)
                && let Some(verdict) = paid(&answer)
            {
                ws.live.tray.plan = Some((id, verdict));
                ws.live.tray.paid = verdict;
                cx.notify();
            }
        });
    })
    .detach();
}

fn evaluate(ws: &mut Ws, key: &Owner, cx: &mut C<'_>) {
    // Only the local viewer can be assigned an experiment, never the remote machine's owner.
    let tray = &ws.live.tray;
    use crate::workspace_actions::session_actions::project_crud::open_terminal_glue::is_local_connection;
    if tray.experiment.is_some() || remote_owner::is_remote(&key.2) {
        return;
    }
    let pending = tray
        .active(&ws.shell.tray_ledger.dismissed)
        .take_while(|n| !n.eligible(&tray.variants))
        .filter_map(|n| n.experiment.as_ref())
        .find(|e| !tray.variants.contains_key(*e))
        .cloned();
    let Some(exp) = pending.filter(|_| is_local_connection(ws)) else {
        return;
    };
    let Some(client) = ws.secondary.upstream().http_client() else {
        return;
    };
    let profile = key.2.clone();
    let name = exp.clone();
    let serial = tray.serial;
    ws.live.tray.experiment = Some(exp.clone());
    cx.spawn(async move |weak, cx| {
        let answer = cx
            .background_executor()
            .spawn(async move { request(client, profile, Some(name)) })
            .await;
        let _ = weak.update(cx, |ws, cx| {
            let tray = &mut ws.live.tray;
            if tray.serial == serial {
                let variant = answer
                    .and_then(|a| text(&a["variants"][&exp]))
                    .unwrap_or_else(|| "control".into());
                tray.variants.insert(exp, variant);
                tray.experiment = None;
                cx.notify();
            }
        });
    })
    .detach();
}

impl Ws {
    pub(crate) fn sync_account_notifications(&mut self, cx: &mut C<'_>) {
        let scope = route(self, cx);
        let tray = &mut self.live.tray;
        if tray.owner != scope {
            *tray = Tray {
                owner: scope.clone(),
                serial: tray.serial.wrapping_add(1),
                ..Default::default()
            };
        }
        let Some(key) = scope else {
            return self.sync_notifications(None);
        };
        let cache = cx.try_global::<Cache>();
        let waiting = cache.is_some_and(|c| c.setup.contains_key(&key));
        let status = cache.and_then(|c| c.status.get(&key));
        let missing = status.is_none();
        if let Some(Some(s)) = status
            && !tray.status.as_ref().is_some_and(|t| Arc::ptr_eq(t, s))
        {
            tray.status = Some(s.clone());
            tray.plan = None;
            tray.free_route = s.route;
            tray.variants.clear();
            tray.closed();
            tray.expiry = s
                .notices
                .iter()
                .filter_map(|n| n.expires)
                .any(|t| t > now())
                .then(|| {
                    cx.spawn(async move |weak, cx| {
                        loop {
                            let at = now();
                            let next = weak.read_with(cx, |ws, _| {
                                ws.live
                                    .tray
                                    .status
                                    .iter()
                                    .flat_map(|s| &s.notices)
                                    .filter_map(|n| n.expires)
                                    .filter(|t| *t > at)
                                    .min()
                            });
                            let Ok(Some(t)) = next else {
                                break;
                            };
                            cx.background_executor()
                                .timer(Duration::from_millis((t - at).min(2_147_483_647)))
                                .await;
                            if weak.update(cx, |_, cx| cx.notify()).is_err() {
                                break;
                            }
                        }
                    })
                });
        }
        if !self.shell.notifications_open {
            tray.closed();
        }
        self.sync_notifications(None);
        if !self.shell.notifications_open || waiting {
            return;
        }
        if missing {
            cx.default_global::<Cache>()
                .status
                .insert(key.clone(), None);
            let rpc = cx.update_global::<Pcg, _>(|g, _| {
                g.0.workspace_slot_rpc(key.0, &key.2, "free_tier.status", json!({"profile":key.2}))
            });
            cx.spawn(async move |_, cx| {
                let status = match rpc {
                    Some(rx) => rx.recv().await.ok().and_then(Result::ok),
                    None => None,
                };
                cx.update(|cx| publish(key, status.as_ref(), cx));
            })
            .detach();
            return;
        }
        let Some(_) = self.live.tray.status.as_ref() else {
            return;
        };
        if !self.live.tray.open {
            let (machine, _) =
                remote_owner::decode(&key.2).unwrap_or((&self.workspace.connection_id, ""));
            self.live.tray.open = true;
            self.live.tray.serial = self.live.tray.serial.wrapping_add(1);
            self.live.tray.experiment = None;
            if self.live.tray.free_route != Some(true)
                && self.shell.mobile_app_notice.is_some()
                && !self.workspace.sidebar.is_cloud_connection(machine)
            {
                check_plan(self, key.clone(), cx);
            }
        }
        evaluate(self, &key, cx);
    }
    pub(crate) fn open_tray_notice(&mut self, w: &mut Window, cx: &mut C<'_>) {
        let Some(card) = self.shell.free_tier_notice.clone() else {
            return;
        };
        if self.live.tray.owner != route(self, cx) {
            return;
        }
        self.mark_notifications_read(Some(FREE), None);
        self.shell.notifications_open = false;
        if let Some(url) = card
            .cta_url
            .and_then(|u| wings_shell::validate_portal_cta_url(&u))
        {
            crate::workspace_actions::browser_pane::open_external(self, &url, cx);
        } else {
            use crate::secondary::bridge_push_glue as bridge;
            let mut destination = "/settings?tab=providers&pview=accounts".to_owned();
            let target = if let Some((machine, agent)) =
                remote_owner::decode(&self.workspace.active_profile)
            {
                use crate::live_rest::percent_encode;
                destination.push_str(&format!(
                    "&connection={}&agentProfile={}",
                    percent_encode(machine),
                    percent_encode(agent)
                ));
                bridge::ProviderOAuthTarget::new("nous", machine, agent)
            } else {
                bridge::provider_oauth_target(self, "nous", None, cx)
            };
            self.live.tray.plan = None;
            bridge::open_provider_reconnect(self, destination, Some(target), Some(w), cx);
        }
    }
}
