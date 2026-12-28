//! Read-only multi-slot inspection helpers for [`super::Client`].

use std::collections::HashMap;

use super::{Client, Connection, Phase, Session, SessionExtras};

fn norm_slot_profile(raw: &str) -> &str {
    match raw.trim() {
        "" => "default",
        other => other,
    }
}

impl Client {
    /// Returns `(profile, sessions, session_extras)` for each parked online agent slot,
    /// sorted deterministically by slot id.
    pub fn parked_online_sessions(
        &self,
    ) -> Vec<(&str, &[Session], &HashMap<String, SessionExtras>)> {
        let mut slots: Vec<u64> = self
            .parked
            .iter()
            .filter_map(|(&slot, parked)| (parked.phase == Phase::Online).then_some(slot))
            .collect();
        slots.sort_unstable();
        slots
            .into_iter()
            .filter_map(|slot| {
                let parked = self.parked.get(&slot)?;
                let profile = parked
                    .connection
                    .as_ref()
                    .map_or("default", |c| c.profile.as_str());
                Some((profile, parked.sessions.as_slice(), &parked.session_extras))
            })
            .collect()
    }

    /// Returns the online REST [`Connection`] owning `view_id` (or the selected tab
    /// when `None`), reading parked agent slots without switching the active socket.
    pub fn rest_account_for_view(&self, view_id: Option<u64>) -> Option<Connection> {
        let Some(vid) = view_id else {
            return self.profile_rest_account();
        };
        let tab = self.tabs.iter().find(|t| t.view_id == vid)?;
        let (phase, conn) = match self.parked.get(&tab.slot) {
            Some(p) => (p.phase, p.connection.as_ref()),
            None if tab.slot == self.slot => (self.phase, self.connection.as_ref()),
            None => return None,
        };
        if phase != Phase::Online {
            return None;
        }
        let conn = conn.filter(|c| !c.url.is_empty())?;
        if !tab.profile.trim().is_empty()
            && norm_slot_profile(&tab.profile) != norm_slot_profile(&conn.profile)
        {
            return None;
        }
        Some(conn.clone())
    }

    /// Returns an online REST [`Connection`] for `profile`, preferring the matching
    /// active or parked slot and falling back to the primary online connection scoped
    /// to `profile` when on the same gateway.
    pub fn rest_account_for_profile(&self, profile: &str) -> Option<Connection> {
        let trimmed = profile.trim();
        let want = norm_slot_profile(trimmed);
        if self.phase == Phase::Online
            && let Some(conn) = self.connection.as_ref().filter(|c| !c.url.is_empty())
            && norm_slot_profile(&conn.profile) == want
        {
            return Some(conn.clone());
        }
        let mut slots: Vec<u64> = self.parked.keys().copied().collect();
        slots.sort_unstable();
        for slot in slots {
            if let Some(p) = self.parked.get(&slot)
                && let Some(conn) = p.connection.as_ref().filter(|c| !c.url.is_empty())
                && norm_slot_profile(&conn.profile) == want
            {
                return (p.phase == Phase::Online).then(|| conn.clone());
            }
        }
        if crate::remote_owner::is_remote(want) {
            return None;
        }
        let mut base = self.home_rest_account()?;
        if !trimmed.is_empty() {
            base.profile = trimmed.to_owned();
        }
        Some(base)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Tab, agents};
    use super::*;

    fn conn(url: &str, token: &str, profile: &str) -> Connection {
        Connection {
            url: url.into(),
            token: token.into(),
            oauth: false,
            profile: profile.into(),
        }
    }

    #[test]
    fn rest_account_for_view_and_profile_routes_to_owning_slot() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.tools_test_owner(0, "alpha");
        c.connection = Some(conn("http://127.0.0.1:9001", "tok-a", "alpha"));
        c.tabs[0].view_id = 10;
        let (tx_b, mut rx_b) = tokio::sync::mpsc::unbounded_channel();
        let mut beta = Client::new(tx_b);
        beta.phase = Phase::Online;
        beta.tools_test_owner(1, "beta");
        beta.connection = Some(conn("http://127.0.0.1:9002", "tok-b", "beta"));
        c.parked.insert(1, agents::Parked::from(beta));
        let mut tab_b = Tab::new(20);
        tab_b.slot = 1;
        tab_b.profile = "beta".into();
        c.tabs.push(tab_b);

        let a = c.rest_account_for_view(Some(10)).expect("alpha conn");
        assert_eq!((a.token.as_str(), a.profile.as_str()), ("tok-a", "alpha"));
        let b = c.rest_account_for_view(Some(20)).expect("beta conn");
        assert_eq!((b.token.as_str(), b.profile.as_str()), ("tok-b", "beta"));
        let bp = c.rest_account_for_profile("beta").expect("beta by profile");
        assert_eq!(
            (bp.token.as_str(), bp.url.as_str()),
            ("tok-b", "http://127.0.0.1:9002")
        );
        let gamma = c
            .rest_account_for_profile("gamma")
            .expect("fallback scoped");
        assert_eq!(
            (gamma.token.as_str(), gamma.profile.as_str()),
            ("tok-a", "gamma")
        );
        // Offline/resting parked slot must not fall back to the active slot's token or wake it.
        c.parked.get_mut(&1).expect("slot 1").phase = Phase::Lost;
        assert!(c.rest_account_for_view(Some(20)).is_none());
        assert!(c.rest_account_for_profile("beta").is_none());
        assert!(
            c.rest_account_for_profile(&crate::remote_owner::encode("far", "work"))
                .is_none()
        );
        assert!(rx.try_recv().is_err() && rx_b.try_recv().is_err());
    }
}
