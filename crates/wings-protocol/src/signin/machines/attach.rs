//! A picker click selects an index in the current immutable Portal view, not
//! an arbitrary URL or exchange audience. Always rediscover before exchanging.
use super::*;
pub struct HostedGrant(pub(crate) Connection, Option<[u8; 32]>);
impl HostedGrant {
    pub fn scope(&self) -> Option<[u8; 32]> {
        self.1
    }
    pub fn address(&self) -> &str {
        &self.0.url
    }
}
#[derive(PartialEq, Eq)]
pub(super) struct Binding {
    subject: Option<String>,
    team: Option<String>,
    id: String,
    url: String,
}
fn binding(snapshot: &Snapshot, index: usize) -> Option<Binding> {
    let [a] = snapshot.accounts.as_slice() else {
        return None;
    };
    if a.source != Source::Portal
        || !a.can_connect
        || a.state != State::Ready
        || a.error_code.is_some()
    {
        return None;
    }
    let row = a.machines.get(index)?;
    let url = row.dashboard()?;
    if row.is_current_gateway
        || row.is_self
        || row.missing
        || row.disconnected
        || !matches!(
            row.status.to_ascii_uppercase().as_str(),
            "RUNNING" | "SLEEPING"
        )
        || row.dashboard_gateway_state.as_deref().is_some_and(|s| {
            matches!(
                s.to_ascii_uppercase().as_str(),
                "OFFLINE" | "ERROR" | "STOPPED" | "FAILED"
            )
        })
        || a.machines
            .iter()
            .filter(|m| m.dashboard() == Some(url))
            .count()
            != 1
        || url.ends_with("/api/ws")
        || Url::parse(url).ok()?.host_str()?.trim_end_matches('.') == "portal.nousresearch.com"
    {
        return None;
    }
    Some(Binding {
        subject: a.user_id.clone(),
        team: a.org.as_ref().map(|t| t.id.clone()),
        id: row.id.clone(),
        url: url.to_owned(),
    })
}
impl Binding {
    fn confirm(&self, s: &Snapshot) -> Result<()> {
        let i = s
            .accounts
            .first()
            .and_then(|a| a.machines.iter().position(|m| m.id == self.id))
            .ok_or(Failure::Denied)?;
        if binding(s, i).as_ref() != Some(self) {
            return Err(Failure::Denied);
        }
        Ok(())
    }
    fn grant(&self, p: &PortalSession) -> Value {
        json!({"grant_type":"urn:ietf:params:oauth:grant-type:token-exchange","client_id":CLIENT_ID,
            "subject_token":p.access,"subject_token_type":"urn:ietf:params:oauth:token-type:access_token",
            "audience":format!("agent:{}",self.id)})
    }
    fn authorized(&self, s: Snapshot, p: &PortalSession, response: &Value) -> Result<Data> {
        self.confirm(&s)?;
        let token = checked_token(response, "Cloud instance").map_err(|_| Failure::Denied)?;
        if token == p.access || token == p.refresh || response["expires_in"].as_u64() == Some(0) {
            return Err(Failure::Denied);
        }
        Ok(Data::Authorized(
            s,
            Connection {
                url: self.url.clone(),
                token,
                oauth: true,
                profile: "default".into(),
            },
        ))
    }
    pub(super) fn exchange(
        &self,
        p: &mut PortalSession,
        http: &Client,
        base: &str,
        stop: &AtomicBool,
        current: Option<&str>,
    ) -> Result<Data> {
        if p.backoff
            .is_some_and(|until| std::time::Instant::now() < until)
        {
            return Err(Failure::Unavailable);
        }
        for attempt in 0..2 {
            active(stop)?;
            let snapshot = p.list(http, base, stop, current)?;
            self.confirm(&snapshot)?;
            active(stop)?;
            let response = http
                .post(format!("{base}/api/oauth/token"))
                .json(&self.grant(p))
                .send()
                .map_err(|_| Failure::Unavailable)?;
            let wait = response
                .headers()
                .get("retry-after")
                .and_then(|s| s.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(60)
                .clamp(1, 900);
            let (status, value) = read_response(response)?;
            active(stop)?;
            let code = value["error"].as_str();
            if status == 429 || code == Some("slow_down") {
                p.backoff = Some(std::time::Instant::now() + Duration::from_secs(wait));
                return Err(Failure::Unavailable);
            }
            if status == 200 {
                return self.authorized(snapshot, p, &value);
            }
            if code == Some("invalid_target") {
                return Err(Failure::Denied);
            }
            if attempt == 0 && (status == 401 || code == Some("invalid_grant")) {
                let before = p.access.clone();
                p.rotate(http, base, stop)?;
                if p.access == before || !p.can_connect {
                    return Err(Failure::Denied);
                }
                continue;
            }
            return Err(if (400..500).contains(&status) {
                Failure::Denied
            } else {
                Failure::Unavailable
            });
        }
        Err(Failure::Denied)
    }
}
impl Machines {
    fn selection(&self, index: usize) -> Option<Binding> {
        if self.busy() || self.session.is_none() {
            return None;
        }
        let View::Listed(s) = &self.view else {
            return None;
        };
        binding(s, index)
    }
    pub fn selectable(&self, index: usize) -> bool {
        self.selection(index).is_some()
    }
    pub fn begin_attach(&mut self, index: usize) -> Option<Job> {
        let target = self.selection(index)?;
        let session = self.session.take()?;
        Some(self.start(session, Operation::Attach(target)))
    }
    pub fn cancel_pending(&mut self) {
        if let Some(f) = &self.flight {
            f.store(true, Ordering::Release);
        }
    }
    /// None means superseded; an error never supplies a dialable connection.
    pub fn finish_attach(&mut self, done: Completion) -> Option<Result<HostedGrant>> {
        if !self
            .flight
            .as_ref()
            .is_some_and(|f| Arc::ptr_eq(f, &done.stop))
        {
            return None;
        }
        self.flight = None;
        self.session = Some(done.session);
        if active(&done.stop).is_err() {
            return Some(Err(Failure::Cancelled));
        }
        Some(match done.data {
            Ok(Data::Authorized(s, c)) => {
                let scope = s.accounts.first().and_then(|a| {
                    use sha2::{Digest, Sha256};
                    let m = a
                        .machines
                        .iter()
                        .find(|m| m.dashboard() == Some(c.url.as_str()))?;
                    Some(
                        Sha256::digest(
                            json!([a.user_id.as_ref()?, a.org.as_ref()?.id, m.id, c.url])
                                .to_string()
                                .as_bytes(),
                        )
                        .into(),
                    )
                });
                self.view = View::Listed(s);
                Ok(HostedGrant(c, scope))
            }
            Err(Failure::SignIn(h)) => {
                self.session = None;
                self.view = View::SignIn(h);
                Err(Failure::SignIn(h))
            }
            Err(e) => Err(e),
            _ => Err(Failure::Invalid),
        })
    }
    pub fn mark_connected(&mut self, url: &str) {
        self.current = Some(url.to_owned());
        if let View::Listed(s) = &mut self.view {
            for account in &mut s.accounts {
                let unique = account
                    .machines
                    .iter()
                    .filter(|row| row.dashboard() == Some(url))
                    .count()
                    == 1;
                for row in &mut account.machines {
                    row.is_current_gateway = unique && row.dashboard() == Some(url);
                }
            }
        }
    }
}
#[cfg(feature = "qa")]
impl Job {
    pub fn fixture_attach(
        self,
        name: &str,
        rows: Value,
        answer: std::result::Result<Value, Failure>,
    ) -> Completion {
        let Operation::Attach(b) = self.op else {
            panic!("not an attach")
        };
        let p = PortalSession {
            backoff: None,
            can_connect: true,
            access: "fixture-parent".into(),
            refresh: "fixture-refresh".into(),
            expires: 0,
            sub: Some(name.into()),
            org: None,
            label: None,
        };
        let data = (|| {
            let s = p.decode_listing(rows, self.current.as_deref())?;
            b.confirm(&s)?;
            b.authorized(s, &p, &answer?)
        })();
        Completion {
            stop: self.stop,
            session: Session::Fixture,
            viewer_only: false,
            merge_accounts: self.merge_accounts,
            data,
        }
    }
}
