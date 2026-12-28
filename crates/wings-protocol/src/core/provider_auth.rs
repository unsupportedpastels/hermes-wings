//! Sign-in health of the providers an agent uses, kept current by `provider.auth.changed`.
use super::{Action, Client, field};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// One provider sign-in, as the gateway last checked it.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthHealth {
    pub profile: String,
    pub provider: String,
    pub label: String,
    pub reason: String,
    pub detail: String,
    pub refreshing: bool,
    stale: bool,
    checked_at: f64,
}

impl AuthHealth {
    /// The gateway could not check the sign-in, so it may still be good.
    pub fn unreachable(&self) -> bool {
        self.reason == "probe_unreachable"
    }

    fn failure(&self) -> String {
        format!("{}\0{}", self.reason, self.detail)
    }
}

type Key = (String, String);

#[derive(Default)]
pub(super) struct ProviderAuth {
    entries: HashMap<Key, AuthHealth>,
    checked: HashMap<Key, f64>,
    dismissed: HashMap<Key, String>,
    refreshing: HashSet<Key>,
    restored: Vec<String>,
    expired: Vec<AuthHealth>,
    pub(super) dirty: bool,
}

/// What the notices should look like now.
#[derive(Debug, Default, PartialEq)]
pub struct AuthNotices {
    /// Every sign-in that needs attention and was not dismissed.
    pub stale: Vec<AuthHealth>,
    /// Labels of providers that just recovered.
    pub restored: Vec<String>,
    /// Sign-ins that expired just now, for a system notification.
    pub expired: Vec<AuthHealth>,
}

pub(in crate::core) enum AuthCall {
    Status {
        profile: String,
        baseline: HashMap<Key, f64>,
    },
    Refresh(Key),
}

impl ProviderAuth {
    fn forget(&mut self, key: &Key) {
        self.dismissed.remove(key);
        self.dirty |= self.entries.remove(key).is_some();
    }

    /// Applies one health record and returns its key. An older check never replaces a newer one.
    fn apply(&mut self, v: &Value, own_profile: &str, live: bool) -> Option<Key> {
        let provider = field(v, "provider");
        let status = field(v, "status");
        let checked_at = v["checked_at"].as_f64()?;
        if provider.is_empty() || !matches!(status, "healthy" | "stale" | "absent") {
            return None;
        }
        let profile = match field(v, "profile").trim() {
            "" => own_profile,
            p => p,
        };
        let key = (profile.to_owned(), provider.to_owned());
        if checked_at < self.checked.get(&key).copied().unwrap_or(0.0) {
            return Some(key);
        }
        self.checked.insert(key.clone(), checked_at);
        if status == "absent" {
            self.forget(&key);
            return Some(key);
        }
        let label = match field(v, "provider_label").trim() {
            "" => provider,
            l => l,
        };
        let next = AuthHealth {
            profile: key.0.clone(),
            provider: provider.to_owned(),
            label: label.to_owned(),
            reason: field(v, "reason").trim().to_owned(),
            detail: field(v, "detail").trim().to_owned(),
            refreshing: false,
            stale: status == "stale",
            checked_at,
        };
        let was_stale = self.entries.get(&key).is_some_and(|e| e.stale);
        if !next.stale {
            self.dismissed.remove(&key);
            if was_stale {
                self.restored.push(next.label.clone());
            }
        } else if live && !was_stale && !next.unreachable() {
            self.expired.push(next.clone());
        }
        self.dirty |= next.stale || was_stale;
        self.entries.insert(key.clone(), next);
        Some(key)
    }
}

impl Client {
    pub(super) fn provider_auth_event(&mut self, method: &str, p: &Value) {
        let body = &p["payload"];
        if method == "event"
            && p["type"] == "provider.auth.changed"
            && self.in_scope(p)
            && (self.in_scope(body) || self.speaks_for(field(body, "profile")))
        {
            let profile = self.profile().to_owned();
            self.apply_auth_record(body, &profile, true);
        }
    }

    fn apply_auth_record(&mut self, v: &Value, profile: &str, live: bool) -> Option<Key> {
        let mut v = v.clone();
        let detail = self.redact(field(&v, "detail"));
        v["detail"] = json!(detail);
        self.provider_auth.apply(&v, profile, live)
    }

    /// The one read per connection: it covers whatever changed while this agent was away.
    pub(super) fn read_provider_auth(&mut self) {
        let profile = self.profile().to_owned();
        self.provider_auth.refreshing.retain(|k| k.0 != profile);
        let mut baseline = self.provider_auth.checked.clone();
        baseline.retain(|k, _| k.0 == profile);
        let call = AuthCall::Status { profile, baseline };
        self.rpc(
            Action::ProviderAuth(call),
            "provider.auth.status",
            json!({}),
        );
    }

    /// Asks the gateway to check a sign-in again. Returns `false` when that agent is offline.
    pub fn refresh_provider_auth(&mut self, profile: &str, provider: &str) -> bool {
        let key = (profile.to_owned(), provider.to_owned());
        if self.provider_auth.refreshing.contains(&key) {
            return true;
        }
        let old = self.slot;
        if self.profile() != profile {
            let slot = self.parked.iter().find_map(|(slot, p)| {
                let c = p.connection.as_ref()?;
                (c.profile == profile).then_some(*slot)
            });
            if !slot.is_some_and(|slot| self.activate(slot)) {
                return false;
            }
        }
        let call = Action::ProviderAuth(AuthCall::Refresh(key.clone()));
        let sent = self.rpc_sent(call, "provider.auth.refresh", json!({"provider": provider}));
        self.activate(old);
        if sent {
            self.provider_auth.refreshing.insert(key);
        }
        self.provider_auth.dirty = true;
        sent
    }

    pub(super) fn provider_auth_reply(&mut self, call: AuthCall, reply: Result<&Value, &str>) {
        match (call, reply) {
            (AuthCall::Status { profile, baseline }, Ok(v)) => {
                let Some(rows) = v["providers"].as_array() else {
                    return;
                };
                let mut seen = HashSet::new();
                for row in rows {
                    seen.extend(self.apply_auth_record(row, &profile, false));
                }
                // A push that landed after the request is newer than this list.
                let auth = &mut self.provider_auth;
                let gone: Vec<Key> = auth
                    .entries
                    .iter()
                    .filter(|(k, e)| {
                        k.0 == profile
                            && !seen.contains(*k)
                            && e.checked_at <= baseline.get(*k).copied().unwrap_or(0.0)
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for key in gone {
                    auth.forget(&key);
                }
            }
            // An older gateway has no such method and reports nothing.
            (AuthCall::Status { .. }, Err(_)) => {}
            (AuthCall::Refresh(key), reply) => {
                self.provider_auth.refreshing.remove(&key);
                match reply {
                    Ok(v) => {
                        self.apply_auth_record(&v["health"], &key.0, false);
                    }
                    Err(message) => {
                        let message = self.redact(message);
                        if let Some(entry) = self.provider_auth.entries.get_mut(&key) {
                            entry.detail = message;
                        }
                    }
                }
                self.provider_auth.dirty = true;
            }
        }
    }

    pub(super) fn has_sign_in_notice(&self, profile: &str) -> bool {
        let auth = &self.provider_auth;
        let shown = |(k, e): (&Key, &AuthHealth)| {
            k.0 == profile && e.stale && auth.dismissed.get(k) != Some(&e.failure())
        };
        auth.entries.iter().any(shown)
    }

    /// Hides a notice until that sign-in recovers or fails in another way.
    pub fn dismiss_provider_auth(&mut self, profile: &str, provider: &str) {
        let key = (profile.to_owned(), provider.to_owned());
        if let Some(entry) = self.provider_auth.entries.get(&key) {
            self.provider_auth.dismissed.insert(key, entry.failure());
        }
    }

    /// The notices to show, or `None` when nothing changed since the last call.
    pub fn take_provider_auth_notices(&mut self) -> Option<AuthNotices> {
        let auth = &mut self.provider_auth;
        if !std::mem::take(&mut auth.dirty) {
            return None;
        }
        let mut stale: Vec<AuthHealth> = auth
            .entries
            .iter()
            .filter(|(k, e)| e.stale && auth.dismissed.get(*k) != Some(&e.failure()))
            .map(|(k, e)| AuthHealth {
                refreshing: auth.refreshing.contains(k),
                ..e.clone()
            })
            .collect();
        stale.sort_by(|a, b| (&a.profile, &a.provider).cmp(&(&b.profile, &b.provider)));
        Some(AuthNotices {
            stale,
            restored: std::mem::take(&mut auth.restored),
            expired: std::mem::take(&mut auth.expired),
        })
    }
}

#[cfg(test)]
#[path = "provider_auth_tests.rs"]
mod tests;
