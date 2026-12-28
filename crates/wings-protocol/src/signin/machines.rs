//! Read-only Machines data. UI owns `Machines`; move each Job to a blocking
//! worker, and return its opaque Completion to the same entity's `finish`.
use super::{B64, CLIENT_ID, PORTAL, authorize, checked_token, gateway_base};
use crate::api::Connection;
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use url::Url;

mod attach;
mod client;
mod types;

pub use attach::HostedGrant;
pub use client::LocalInstall;
pub use types::{
    Account, Failure, Handoff, Machine, POLL_INTERVAL, ProviderTarget, Snapshot, Source, State,
    Team, View, Viewer,
};

use client::{Auth, CONSENT, Gateway, PortalSession, active, read_response};
use types::{Result, install_snapshot, parse, rows, text};

enum Session {
    Gateway(Gateway),
    Portal(PortalSession),
    #[cfg(any(test, feature = "qa"))]
    Fixture,
    Consent,
}
enum Operation {
    Attach(attach::Binding),
    Viewer,
    Snapshot,
    Refresh(Option<String>),
    Login,
    Start {
        account_id: Option<String>,
        machine_id: String,
    },
    Connect {
        account_id: Option<String>,
        machine_id: String,
    },
}
enum Data {
    Authorized(Snapshot, Connection),
    Viewer(Viewer),
    Machines(Snapshot),
}
#[must_use]
pub struct Job {
    stop: Arc<AtomicBool>,
    session: Session,
    op: Operation,
    current: Option<String>,
    auth_url: Arc<std::sync::Mutex<Option<String>>>,
    merge_accounts: bool,
}
#[must_use]
pub struct Completion {
    stop: Arc<AtomicBool>,
    session: Session,
    viewer_only: bool,
    merge_accounts: bool,
    data: Result<Data>,
}
impl Job {
    /// In-memory QA boundary: run the real listing decoder with no grant.
    /// This session cannot authorize a network request or open a browser.
    #[cfg(any(test, feature = "qa"))]
    pub fn fixture_listing(
        self,
        name: &str,
        allowed: bool,
        value: std::result::Result<Value, Failure>,
    ) -> Completion {
        let p = PortalSession {
            backoff: None,
            can_connect: allowed,
            access: String::new(),
            refresh: String::new(),
            expires: 0,
            sub: Some(name.to_owned()),
            org: None,
            label: Some(name.to_owned()),
        };
        let data = value
            .and_then(|v| p.decode_listing(v, self.current.as_deref()))
            .map(Data::Machines);
        Completion {
            stop: self.stop,
            session: Session::Fixture,
            viewer_only: false,
            merge_accounts: self.merge_accounts,
            data,
        }
    }
    /// Blocking. Only a job from `begin_portal` opens the system browser.
    pub fn run(self) -> Completion {
        self.run_at(PORTAL, |url| {
            super::open_system_browser(url, "Browser unavailable")
        })
    }
    fn run_at(
        mut self,
        portal: &str,
        open: impl FnOnce(&str) -> std::result::Result<(), String>,
    ) -> Completion {
        let stop = &self.stop;
        let data = (|| {
            active(stop)?;
            if matches!(self.op, Operation::Login) {
                let auth_slot = self.auth_url.clone();
                let open_capture = move |url: &str| {
                    if let Ok(mut guard) = auth_slot.lock() {
                        *guard = Some(url.to_owned());
                    }
                    open(url)
                };
                let result = authorize("", portal, false, stop, open_capture, |_, _, _, body| {
                    PortalSession::new(&body).map_err(|_| "Cloud sign-in needs permission.".into())
                });
                if let Ok(mut guard) = self.auth_url.lock() {
                    *guard = None;
                }
                active(stop)?;
                self.session = Session::Portal(result.map_err(|_| CONSENT)?);
            }
            let http = crate::http_proxy::pin_localhost_loopback_blocking(Client::builder())
                .user_agent(crate::http_proxy::WINGS_USER_AGENT)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(15))
                .build()
                .map_err(|_| Failure::Unavailable)?;
            active(stop)?;
            match &mut self.session {
                Session::Gateway(g) => {
                    let v = g.send(&http, &self.op)?;
                    if matches!(self.op, Operation::Viewer) {
                        let viewer: Viewer = parse(v)?;
                        if viewer.user_id.trim().is_empty() || viewer.provider.trim().is_empty() {
                            return Err(Failure::Invalid);
                        }
                        Ok(Data::Viewer(viewer))
                    } else if matches!(self.op, Operation::Start { .. })
                        && v.get("accounts").is_none()
                    {
                        if !v.is_object() {
                            return Err(Failure::Invalid);
                        }
                        active(stop)?;
                        let snap = g.send(&http, &Operation::Snapshot)?;
                        install_snapshot(snap, self.current.as_deref()).map(Data::Machines)
                    } else {
                        install_snapshot(v, self.current.as_deref()).map(Data::Machines)
                    }
                }
                Session::Portal(p) if matches!(self.op, Operation::Attach(_)) => {
                    let Operation::Attach(binding) = &self.op else {
                        unreachable!()
                    };
                    binding.exchange(p, &http, portal, stop, self.current.as_deref())
                }
                Session::Portal(p) if matches!(self.op, Operation::Start { .. }) => {
                    let Operation::Start { machine_id, .. } = &self.op else {
                        unreachable!()
                    };
                    p.start_machine(&http, portal, machine_id, stop, self.current.as_deref())
                        .map(Data::Machines)
                }
                Session::Portal(p) => p
                    .list(&http, portal, stop, self.current.as_deref())
                    .map(Data::Machines),
                #[cfg(any(test, feature = "qa"))]
                Session::Fixture => Err(Failure::Invalid),
                Session::Consent => Err(CONSENT),
            }
        })();
        Completion {
            stop: self.stop,
            session: self.session,
            viewer_only: matches!(self.op, Operation::Viewer),
            merge_accounts: self.merge_accounts,
            data,
        }
    }
}
/// Per-window data owner. Credentials are moved into one job at a time, never
/// cloned for concurrent refreshes or exposed in view models. Rebind on every
/// gateway/login change, even when the URL or user name stayed the same.
pub struct Machines {
    view: View,
    viewer: Option<Viewer>,
    current: Option<String>,
    session: Option<Session>,
    flight: Option<Arc<AtomicBool>>,
    auth_url: Arc<std::sync::Mutex<Option<String>>>,
    disconnected: HashSet<String>,
}
impl Default for Machines {
    fn default() -> Self {
        Self {
            view: View::SignedOut,
            viewer: None,
            current: None,
            session: None,
            flight: None,
            auth_url: Arc::new(std::sync::Mutex::new(None)),
            disconnected: HashSet::new(),
        }
    }
}
impl Drop for Machines {
    fn drop(&mut self) {
        self.logout()
    }
}
impl Machines {
    pub fn view(&self) -> &View {
        &self.view
    }
    pub fn viewer(&self) -> Option<&Viewer> {
        self.viewer.as_ref()
    }
    pub fn current_gateway(&self) -> Option<&str> {
        self.current.as_deref()
    }
    pub fn busy(&self) -> bool {
        self.flight.is_some()
    }
    pub fn logout(&mut self) {
        self.clear_cloud();
        self.viewer = None;
        self.current = None;
    }
    pub fn pending_sign_in_url(&self) -> Option<String> {
        self.auth_url.lock().ok().and_then(|g| g.clone())
    }
    /// Test hook. Absent from release builds: the binary's own unit tests
    /// link this library without `cfg(test)`, so the gate also admits debug
    /// builds (where those tests run) alongside `qa`.
    #[doc(hidden)]
    #[cfg(any(test, feature = "qa", debug_assertions))]
    pub fn set_pending_sign_in_url_for_test(&self, url: Option<String>) {
        if let Ok(mut g) = self.auth_url.lock() {
            *g = url;
        }
    }
    pub fn clear_cloud(&mut self) {
        if let Some(stop) = self.flight.take() {
            stop.store(true, Ordering::Release)
        }
        self.auth_url = Arc::new(std::sync::Mutex::new(None));
        self.session = None;
        self.disconnected.clear();
        self.view = View::SignedOut;
    }
    fn take_idle_session(&mut self) -> Option<Session> {
        (!self.busy()).then(|| self.session.take()).flatten()
    }
    fn start(&mut self, session: Session, op: Operation) -> Job {
        self.start_inner(session, op, false)
    }
    fn start_inner(&mut self, session: Session, op: Operation, merge_accounts: bool) -> Job {
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(prev) = self.flight.replace(stop.clone()) {
            prev.store(true, Ordering::Release);
        }
        let auth_url = Arc::new(std::sync::Mutex::new(None));
        self.auth_url = auth_url.clone();
        if !matches!(self.view, View::Listed(_)) {
            self.view = View::Loading;
        }
        Job {
            stop,
            session,
            op,
            current: self.current.clone(),
            auth_url,
            merge_accounts,
        }
    }
    /// Read the viewer on this gateway only. No implicit Cloud login.
    pub fn bind_gateway(&mut self, c: &Connection) -> Result<Job> {
        self.logout();
        let g = Gateway::from_connection(c)?;
        self.current = Some(g.url.clone());
        Ok(self.start(Session::Gateway(g), Operation::Viewer))
    }
    /// Optional, passive, explicitly supplied local install. Never use the
    /// active remote as a substitute. Rebind here after provider onboarding.
    pub fn bind_install(&mut self, install: Arc<dyn LocalInstall>) -> Result<Job> {
        self.clear_cloud();
        let origin = install.api_origin();
        let url = Url::parse(origin).map_err(|_| Failure::Invalid)?;
        if !matches!(url.scheme(), "http" | "https")
            || !matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            || url.port().is_none()
            || url.origin().ascii_serialization() != origin
        {
            return Err(Failure::Invalid);
        }
        let g = Gateway {
            url: origin.to_owned(),
            auth: Auth::Install(install),
        };
        Ok(self.start(Session::Gateway(g), Operation::Snapshot))
    }
    /// User gesture only. This is a new principal even when the team repeats.
    pub fn begin_portal(&mut self) -> Job {
        self.clear_cloud();
        self.start(Session::Consent, Operation::Login)
    }
    /// Sign in an additional Portal account and merge it with existing accounts.
    pub fn add_portal_account(&mut self) -> Job {
        if let Some(stop) = self.flight.take() {
            stop.store(true, Ordering::Release);
        }
        self.start_inner(Session::Consent, Operation::Login, true)
    }
    /// Start a stopped or sleeping Cloud machine (`POST /api/cloud/agents/:id/start`).
    pub fn start_machine(&mut self, account_idx: usize, machine_idx: usize) -> Option<Job> {
        if self.busy() || self.session.is_none() {
            return None;
        }
        let (account_id, machine_id) = match &self.view {
            View::Listed(s) => {
                let acc = s.accounts.get(account_idx)?;
                let m = acc.machines.get(machine_idx)?;
                (acc.id.clone(), m.id.clone())
            }
            _ => return None,
        };
        let session = self.session.take()?;
        Some(self.start(
            session,
            Operation::Start {
                account_id,
                machine_id,
            },
        ))
    }
    /// Reconnect a previously disconnected Cloud machine (`POST /api/cloud/agents/:id/connect`).
    pub fn connect_machine(&mut self, account_idx: usize, machine_idx: usize) -> Option<Job> {
        if self.busy() || self.session.is_none() {
            return None;
        }
        let (account_id, machine_id) = match &mut self.view {
            View::Listed(s) => {
                let acc = s.accounts.get_mut(account_idx)?;
                let m = acc.machines.get_mut(machine_idx)?;
                m.disconnected = false;
                self.disconnected.remove(&m.id);
                (acc.id.clone(), m.id.clone())
            }
            _ => return None,
        };
        let session = self.session.take()?;
        Some(self.start(
            session,
            Operation::Connect {
                account_id,
                machine_id,
            },
        ))
    }
    /// Persistently disconnect a Cloud machine locally so refreshes keep it disconnected.
    pub fn disconnect_machine(&mut self, account_idx: usize, machine_idx: usize) -> bool {
        let View::Listed(s) = &mut self.view else {
            return false;
        };
        let Some(acc) = s.accounts.get_mut(account_idx) else {
            return false;
        };
        let Some(m) = acc.machines.get_mut(machine_idx) else {
            return false;
        };
        m.disconnected = true;
        self.disconnected.insert(m.id.clone());
        true
    }
    /// Refresh a specific account by id (or all accounts when None).
    pub fn refresh_account(&mut self, account_id: Option<String>) -> Option<Job> {
        let session = self.take_idle_session()?;
        Some(self.start(session, Operation::Refresh(account_id)))
    }
    /// Schedule while visible (POLL_INTERVAL). Busy reads are coalesced.
    pub fn snapshot(&mut self) -> Option<Job> {
        let session = self.take_idle_session()?;
        Some(self.start(session, Operation::Snapshot))
    }
    /// Explicit refresh. Desktop currently has one install account; {} means all.
    pub fn refresh(&mut self) -> Option<Job> {
        let id = match &self.view {
            View::Listed(s) if s.accounts.len() == 1 => s.accounts[0].id.clone(),
            _ => None,
        };
        self.refresh_account(id)
    }
    /// False means this job has been superseded. Never publish its contents.
    pub fn finish(&mut self, done: Completion) -> bool {
        if !self
            .flight
            .as_ref()
            .is_some_and(|f| Arc::ptr_eq(f, &done.stop))
        {
            return false;
        }
        self.flight = None;
        self.view = match done.data {
            Ok(Data::Authorized(..)) => View::Failed(Failure::Invalid),
            Ok(Data::Viewer(viewer)) => {
                self.viewer = Some(viewer);
                View::SignIn(Handoff::PortalBrowser)
            }
            Ok(Data::Machines(mut s)) => {
                for acc in &mut s.accounts {
                    for m in &mut acc.machines {
                        if self.disconnected.contains(&m.id) {
                            m.disconnected = true;
                        }
                    }
                }
                if done.merge_accounts
                    && let View::Listed(prev) = std::mem::replace(&mut self.view, View::SignedOut)
                {
                    let mut merged = prev.accounts;
                    for next_acc in s.accounts {
                        if let Some(pos) = merged
                            .iter()
                            .position(|a| a.id.is_some() && a.id == next_acc.id)
                        {
                            merged[pos] = next_acc;
                        } else {
                            merged.push(next_acc);
                        }
                    }
                    s.accounts = merged;
                }
                self.session = Some(done.session);
                if s.accounts.is_empty() {
                    View::SignIn(Handoff::InstallNous)
                } else {
                    View::Listed(s)
                }
            }
            Err(Failure::SignIn(h)) => {
                if h == Handoff::Gateway {
                    self.viewer = None;
                    self.current = None;
                }
                if h == Handoff::InstallNous {
                    self.session = Some(done.session);
                }
                View::SignIn(h)
            }
            Err(e) => {
                if !matches!(done.session, Session::Consent) && !done.viewer_only {
                    self.session = Some(done.session);
                }
                View::Failed(e)
            }
        };
        true
    }
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod denied_tests {
    use super::*;

    #[test]
    fn browser_sign_in_and_portal_job_refuse_when_keychain_denied() {
        assert!(crate::credentials::os_keychain_denied());
        let stop = AtomicBool::new(false);
        assert_eq!(
            super::super::sign_in("", false, &stop).err().as_deref(),
            Some(super::super::BROWSER_DENIED)
        );
        assert_eq!(
            super::super::sign_in("https://example.invalid", false, &stop)
                .err()
                .as_deref(),
            Some(super::super::BROWSER_DENIED)
        );
        assert_eq!(
            super::super::open_system_browser("https://example.invalid", "Browser unavailable")
                .unwrap_err(),
            super::super::BROWSER_DENIED
        );
        let mut machines = Machines::default();
        let done = machines.begin_portal().run();
        assert!(machines.finish(done));
        assert!(matches!(machines.view(), View::SignIn(_)));
        assert!(machines.pending_sign_in_url().is_none());
    }
}
