//! Nous Portal cloud sign-in, discovery, and agent selection for `LightWelcome`.
//!
//! Mirrors `apps/desktop/src/components/remote-setup/use-portal-setup.ts` by delegating OAuth,
//! keychain persistence, and discovery directly to the shared `bridge_ops_cloud::CloudSession`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Context, Window};
use serde_json::Value;
use wings_i18n::host_bridge as bridge_copy;
use wings_platform::app_log;
use wings_protocol::api::Connection;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::signin::cloud::CloudError;
use wings_webview::guards::real_web_view_denied;

use super::{is_effectively_open, is_isolated, remote, spawn_bg};
use crate::runtime::{open_credential_store, sanitize_error_message};
use crate::upstream::bridge_ops::cloud::{error_text, session_for_dir};
use crate::workspace::WingsWorkspace;

type WsCx<'a> = Context<'a, WingsWorkspace>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum CloudPhase {
    #[default]
    Idle,
    Browser,
    Loading,
    Connecting,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CloudAgent {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) dashboard_url: Option<String>,
    pub(crate) status: String,
    pub(crate) gateway_state: String,
}

impl CloudAgent {
    pub(crate) fn is_available(&self) -> bool {
        if self.gateway_state.eq_ignore_ascii_case("down") {
            return false;
        }
        let s = self.status.to_ascii_lowercase();
        if matches!(s.as_str(), "sleeping" | "stopped" | "error" | "failed") {
            return false;
        }
        self.dashboard_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
    }

    pub(crate) fn status_label(&self) -> &str {
        if self.gateway_state.eq_ignore_ascii_case("down") {
            "Offline"
        } else if self.status.is_empty() {
            if self.dashboard_url.is_some() {
                "Running"
            } else {
                "Starting"
            }
        } else {
            &self.status
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CloudTeam {
    pub(crate) org_name: Option<String>,
    pub(crate) is_personal: bool,
    pub(crate) portal_base_url: String,
    pub(crate) agents: Vec<CloudAgent>,
}

#[derive(Default)]
pub(crate) struct FirstRunCloud {
    pub(crate) phase: CloudPhase,
    pub(crate) team: Option<CloudTeam>,
    pub(crate) picks: Vec<String>,
    pub(crate) error: Option<String>,
    pub(crate) login_failed: bool,
    pub(crate) seq: u64,
    /// Per-attempt flags so `discover()` -> `login()` fallback cancels without hitting a peer window.
    pub(crate) login_started: Arc<AtomicBool>,
    pub(crate) cancelled: Arc<AtomicBool>,
}

impl FirstRunCloud {
    pub(crate) fn is_choosing(&self) -> bool {
        self.team.is_some() || self.phase != CloudPhase::Idle
    }

    pub(crate) fn reset(&mut self) {
        self.seq = self.seq.wrapping_add(1);
        self.phase = CloudPhase::Idle;
        self.team = None;
        self.picks.clear();
        self.error = None;
        self.login_failed = false;
        self.login_started = Arc::default();
        self.cancelled = Arc::default();
    }
}

pub(crate) fn begin_login_attempt(started: &AtomicBool, cancelled: &AtomicBool) -> bool {
    started.store(true, Ordering::SeqCst);
    if cancelled.load(Ordering::SeqCst) {
        started.store(false, Ordering::SeqCst);
        return false;
    }
    true
}

pub(crate) fn should_cancel_session(cloud: &FirstRunCloud) -> bool {
    cloud.cancelled.store(true, Ordering::SeqCst);
    cloud.phase == CloudPhase::Browser || cloud.login_started.load(Ordering::SeqCst)
}

fn cloud_dir(ws: &WingsWorkspace) -> Option<PathBuf> {
    ws.first_run
        .persist_override
        .as_ref()
        .map(|p| p.conn_dir.clone())
        .or_else(app_log::config_dir)
}

fn parse_team(portal_base_url: String, value: &Value) -> CloudTeam {
    let org = &value["org"];
    let org_name = org["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let is_personal = org["isPersonal"].as_bool().unwrap_or(org_name.is_none());
    let agents = value["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let id = row["id"].as_str()?.trim().to_owned();
            if id.is_empty() {
                return None;
            }
            let name = row["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&id)
                .to_owned();
            let dashboard_url = row["dashboardUrl"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let status = row["status"].as_str().unwrap_or_default().to_owned();
            let gateway_state = row["dashboardGatewayState"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Some(CloudAgent {
                id,
                name,
                dashboard_url,
                status,
                gateway_state,
            })
        })
        .collect();
    CloudTeam {
        org_name,
        is_personal,
        portal_base_url,
        agents,
    }
}

fn set_error(ws: &mut WingsWorkspace, msg: String, login_failed: bool, cx: &mut WsCx<'_>) {
    ws.first_run.cloud.phase = CloudPhase::Idle;
    ws.first_run.cloud.error = Some(sanitize_error_message(&msg, &[]));
    ws.first_run.cloud.login_failed |= login_failed;
    cx.notify();
}

pub(crate) fn start_signin(
    ws: &mut WingsWorkspace,
    switch_account: bool,
    win: &mut Window,
    cx: &mut WsCx<'_>,
) {
    if ws.first_run.cloud.phase != CloudPhase::Idle {
        return;
    }
    if is_isolated() || os_keychain_denied() || real_web_view_denied() {
        set_error(ws, bridge_copy::ISOLATED.to_owned(), true, cx);
        return;
    }
    let dir = cloud_dir(ws);
    let (session, opener) = session_for_dir(dir.as_deref());
    let needs_login = switch_account || !session.signed_in();
    let seq = ws.first_run.cloud.seq.wrapping_add(1);
    ws.first_run.cloud.seq = seq;
    ws.first_run.cloud.error = None;
    ws.first_run.cloud.phase = if needs_login {
        CloudPhase::Browser
    } else {
        CloudPhase::Loading
    };
    if switch_account {
        ws.first_run.cloud.team = None;
        ws.first_run.cloud.picks.clear();
    }
    let started = Arc::new(AtomicBool::new(needs_login));
    let cancelled = Arc::new(AtomicBool::new(false));
    ws.first_run.cloud.login_started = Arc::clone(&started);
    ws.first_run.cloud.cancelled = Arc::clone(&cancelled);
    cx.notify();

    spawn_bg(
        "wings-first-run-cloud",
        win,
        cx,
        move || -> Result<Option<CloudTeam>, (String, bool)> {
            if switch_account {
                let _ = session.logout();
            }
            if needs_login {
                if !begin_login_attempt(&started, &cancelled) {
                    return Ok(None);
                }
                let res = session
                    .login(|url| opener(url))
                    .map_err(|e| (error_text(e), true));
                started.store(false, Ordering::SeqCst);
                let outcome = res?;
                if outcome.cancelled || !outcome.signed_in {
                    return Ok(None);
                }
            }
            let raw = match session.discover() {
                Ok(v) => v,
                Err(CloudError::NotSignedIn | CloudError::SessionExpired) if !needs_login => {
                    if !begin_login_attempt(&started, &cancelled) {
                        return Ok(None);
                    }
                    let res = session
                        .login(|url| opener(url))
                        .map_err(|e| (error_text(e), true));
                    started.store(false, Ordering::SeqCst);
                    let outcome = res?;
                    if outcome.cancelled || !outcome.signed_in {
                        return Ok(None);
                    }
                    session.discover().map_err(|e| (error_text(e), false))?
                }
                Err(e) => return Err((error_text(e), false)),
            };
            Ok(Some(parse_team(session.portal_base_url().to_owned(), &raw)))
        },
        move |ws, out, _, cx| {
            if ws.first_run.cloud.seq != seq || !is_effectively_open(ws) {
                return;
            }
            ws.first_run.cloud.phase = CloudPhase::Idle;
            match out {
                Some(Ok(Some(team))) => {
                    let available: Vec<&CloudAgent> =
                        team.agents.iter().filter(|a| a.is_available()).collect();
                    ws.first_run.cloud.picks = if available.len() == 1 {
                        vec![available[0].id.clone()]
                    } else {
                        Vec::new()
                    };
                    ws.first_run.cloud.login_failed = false;
                    ws.first_run.cloud.team = Some(team);
                }
                Some(Ok(None)) => {}
                Some(Err((msg, login_failed))) => set_error(ws, msg, login_failed, cx),
                None => set_error(ws, bridge_copy::CLOUD_SIGN_IN_FAILED.to_owned(), true, cx),
            }
            cx.notify();
        },
    );
}

pub(crate) fn cancel_pending_only(ws: &WingsWorkspace) {
    if should_cancel_session(&ws.first_run.cloud) {
        let dir = cloud_dir(ws);
        let (session, _) = session_for_dir(dir.as_deref());
        let _ = session.cancel_login();
    }
}

pub(crate) fn cancel(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    cancel_pending_only(ws);
    ws.first_run.cloud.reset();
    let focus = ws.first_run.focus.clone();
    win.focus(&focus, cx);
    cx.notify();
}

pub(crate) fn sign_out(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    let dir = cloud_dir(ws);
    let (session, _) = session_for_dir(dir.as_deref());
    cancel(ws, win, cx);
    spawn_bg(
        "wings-first-run-cloud-logout",
        win,
        cx,
        move || {
            let _ = session.logout();
        },
        |_, _, _, _| {},
    );
}

pub(crate) fn toggle_pick(ws: &mut WingsWorkspace, id: &str, cx: &mut WsCx<'_>) {
    if ws.first_run.cloud.phase != CloudPhase::Idle {
        return;
    }
    if let Some(pos) = ws.first_run.cloud.picks.iter().position(|p| p == id) {
        ws.first_run.cloud.picks.remove(pos);
    } else {
        ws.first_run.cloud.picks.push(id.to_owned());
    }
    cx.notify();
}

pub(crate) fn connect_picks(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    if ws.first_run.cloud.phase != CloudPhase::Idle {
        return;
    }
    let Some(team) = ws.first_run.cloud.team.as_ref() else {
        return;
    };
    let chosen: Vec<(String, String)> = ws
        .first_run
        .cloud
        .picks
        .iter()
        .filter_map(|id| {
            let a = team
                .agents
                .iter()
                .find(|a| &a.id == id && a.is_available())?;
            Some((a.id.clone(), a.dashboard_url.clone()?))
        })
        .collect();
    if chosen.is_empty() {
        return;
    }
    let dir = cloud_dir(ws);
    let (session, _) = session_for_dir(dir.as_deref());
    let seq = ws.first_run.cloud.seq.wrapping_add(1);
    ws.first_run.cloud.seq = seq;
    ws.first_run.cloud.phase = CloudPhase::Connecting;
    ws.first_run.cloud.error = None;
    cx.notify();

    spawn_bg(
        "wings-first-run-cloud-connect",
        win,
        cx,
        move || -> Result<String, String> {
            let mut primary = None;
            for (id, url) in chosen {
                let base = session.agent_sign_in(&url, Some(&id)).map_err(error_text)?;
                if primary.is_none() {
                    primary = Some(base);
                }
            }
            primary.ok_or_else(|| bridge_copy::CLOUD_SIGN_IN_FAILED.to_owned())
        },
        move |ws, out, w, cx| {
            if ws.first_run.cloud.seq != seq || !is_effectively_open(ws) {
                return;
            }
            match out {
                Some(Ok(base)) => {
                    let store = open_credential_store(cloud_dir(ws));
                    let token = store
                        .load_oauth(&base)
                        .map(|t| t.access_token)
                        .unwrap_or_default();
                    let conn = Connection {
                        url: base,
                        token,
                        oauth: true,
                        ..Connection::default()
                    };
                    ws.first_run.cloud.phase = CloudPhase::Idle;
                    remote::save_and_open(ws, conn, w, cx);
                }
                Some(Err(msg)) => set_error(ws, msg, false, cx),
                None => set_error(ws, bridge_copy::CLOUD_SIGN_IN_FAILED.to_owned(), false, cx),
            }
            cx.notify();
        },
    );
}
