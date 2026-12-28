//! After the network was gone, the chat list that is already here is checked, not loaded again.
//! The same goes for the list that was kept on disk since the last start.

use std::collections::HashMap;

use super::mentions::{self, RosterAgent};
use super::types::{is_placeholder_title, session_title};
use super::{Client, Phase, agents};
use crate::api::Connection;
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct ListCheck {
    /// The account each agent's list was loaded for.
    loaded_for: HashMap<u64, Connection>,
    due: bool,
    /// The list is the one from disk, and the gateway has not been heard about it.
    from_disk: bool,
    /// So are the agents.
    pub(super) agents_from_disk: bool,
    /// It cannot be kept even if nothing changed: there were more chats than are saved.
    partial: bool,
    early: Early,
}

impl ListCheck {
    pub(super) fn shown_from_disk(&mut self, whole: bool) {
        (self.from_disk, self.partial) = (true, !whole);
    }
}

/// The first comparison, made while the connection is still being set up.
#[derive(Default, PartialEq)]
enum Early {
    #[default]
    None,
    Running,
    Differs,
}

impl Client {
    /// Whether the chats and agents on screen are only known from the last start. Nothing may be
    /// done to them yet: they may be gone.
    pub fn list_unconfirmed(&self) -> bool {
        self.chats_unconfirmed() || self.list_check.agents_from_disk
    }

    pub fn chats_unconfirmed(&self) -> bool {
        self.list_check.from_disk
    }

    /// The gateway has the same chats as the list on screen. `names` are the first messages of
    /// chats without a title, which are not kept on disk. Returns `false` when a name is still
    /// missing, and the list has to be loaded after all.
    pub fn confirm_list<'a>(&mut self, names: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
        if !std::mem::take(&mut self.list_check.from_disk) {
            return true;
        }
        let names: std::collections::HashMap<_, _> = names.collect();
        let mut whole = true;
        for s in self.sessions.iter_mut() {
            if !is_placeholder_title(&s.title) {
                continue;
            }
            match names.get(s.id.as_str()) {
                Some(text) => s.title = session_title(&json!({"preview": text})),
                None => whole = false,
            }
        }
        whole
    }

    pub fn early_check_started(&mut self) {
        self.list_check.early = Early::Running;
    }

    /// The early comparison is done. Returns whether the list has to be compared now, because
    /// the connection was there first.
    pub fn early_check_done(&mut self, differs: bool) -> bool {
        let online = self.phase == Phase::Online;
        let running = std::mem::take(&mut self.list_check.early) == Early::Running;
        if running && differs && online {
            self.list_check.due = false;
            self.list(false);
        } else if running && differs {
            self.list_check.early = Early::Differs;
        }
        running && online && !differs
    }

    /// Agents as they were last seen, until the gateway has named them.
    pub(super) fn show_saved_agents(&mut self, v: &Value) {
        if self.agent_account().is_none() {
            return;
        }
        let rows = v["profiles"].as_array().map_or(&[][..], Vec::as_slice);
        self.roster_rows = rows
            .iter()
            .filter(|r| r.get("canonical_session").is_some())
            .filter_map(RosterAgent::from_profile_row)
            .collect();
        mentions::claim_default_handles(&mut self.roster_rows);
        self.agents = self.roster_rows.iter().map(|r| r.name.clone()).collect();
        self.profile_appearances = agents::parse_profile_appearances(v);
        self.list_check.agents_from_disk = !self.agents.is_empty();
    }

    /// The gateway's agents are here, or it has none to name.
    pub(super) fn drop_saved_agents(&mut self) {
        if std::mem::take(&mut self.list_check.agents_from_disk) {
            self.agents.clear();
        }
    }

    pub(super) fn note_list_loaded(&mut self) {
        self.list_check.from_disk = false;
        self.list_check.partial = false;
        let loaded = &mut self.list_check.loaded_for;
        match self.connection.clone().filter(|_| self.query.is_empty()) {
            Some(account) => loaded.insert(self.slot, account),
            None => loaded.remove(&self.slot),
        };
        self.list_check.due = false;
    }

    /// On connecting: loads the chat list, unless the one of this account is still here. The
    /// app then compares it with the server's and loads it if anything differs.
    pub(super) fn list_or_check(&mut self) {
        let shown = self.tabs.get(self.selected).map(|t| t.slot) == Some(self.slot);
        let same = self
            .list_check
            .loaded_for
            .get(&self.slot)
            .zip(self.connection.as_ref())
            .is_some_and(|(c, n)| n.profile == c.profile && crate::credentials::same_account(n, c));
        let plain = self.query.is_empty() && self.search.trim().is_empty();
        let differs = self.list_check.early == Early::Differs || self.list_check.partial;
        if differs {
            self.list_check.early = Early::None;
        }
        let here = !self.list_failed && !self.sessions.is_empty() && !differs;
        self.list_check.due = same && shown && plain && here;
        if self.list_check.due {
            (self.refresh_pending, self.replace_list, self.list_settled) = (false, false, true);
        } else {
            self.list(false);
        }
    }

    /// The comparison could not start because the same list is already being read.
    pub fn put_back_list_check(&mut self) {
        self.list_check.due = true;
    }

    /// Whether the list on screen still has to be compared with the server's. Whoever gets
    /// `true` has to do it, and to call [`Self::list`] when that fails.
    pub fn take_list_check(&mut self) -> bool {
        self.phase == Phase::Online
            && self.list_check.early != Early::Running
            && std::mem::take(&mut self.list_check.due)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{Command, Event};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    type Rx = UnboundedReceiver<Command>;

    fn lists(rx: &mut Rx) -> Vec<(u64, String)> {
        let sent = std::iter::from_fn(|| rx.try_recv().ok());
        sent.filter_map(|c| match c {
            Command::Rpc { id, method, params } if method == "session.list" => {
                Some((id, params["scope"].as_str().unwrap().to_owned()))
            }
            _ => None,
        })
        .collect()
    }

    fn online(c: &mut Client) {
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
    }

    fn account(token: &str) -> Connection {
        Connection {
            url: "http://127.0.0.1:18650".into(),
            token: token.into(),
            ..Default::default()
        }
    }

    fn loaded() -> (Client, Rx) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(account("synthetic"));
        online(&mut c);
        assert!(!c.take_list_check(), "the first list is loaded");
        for (id, _) in lists(&mut rx) {
            let result = Ok(json!({"sessions": [{"id": "s1", "title": "One"}]}));
            c.event(Event::Result { id, result });
        }
        assert_eq!(c.sessions.len(), 1);
        (c, rx)
    }

    fn drop_and_return(c: &mut Client, rx: &mut Rx) -> usize {
        c.event(Event::Disconnected("Connection reset".into()));
        c.force_reconnect();
        online(c);
        lists(rx).len()
    }

    #[test]
    fn a_dropped_connection_checks_the_list_and_loads_it_only_when_told() {
        let (mut c, mut rx) = loaded();
        assert_eq!(drop_and_return(&mut c, &mut rx), 0);
        assert!(c.list_settled && c.sessions.len() == 1);
        // Dropped again before anyone compared it: still to be done.
        assert_eq!(drop_and_return(&mut c, &mut rx), 0);
        assert!(c.take_list_check());
        assert!(!c.take_list_check(), "once");
        c.list(false);
        assert_eq!(lists(&mut rx).len(), 2);
        // That load was lost with the connection, so the list is not known to be whole.
        c.event(Event::Disconnected("Connection reset".into()));
        assert!(!c.take_list_check(), "nothing to compare while offline");
    }

    #[test]
    fn another_account_a_search_or_a_failed_load_get_the_whole_list() {
        let (mut c, mut rx) = loaded();
        c.connection = Some(account("someone-else"));
        assert_eq!(drop_and_return(&mut c, &mut rx), 2);

        let (mut c, mut rx) = loaded();
        c.search = "plan".into();
        assert_eq!(drop_and_return(&mut c, &mut rx), 2);

        let (mut c, mut rx) = loaded();
        c.list_failed = true;
        assert_eq!(drop_and_return(&mut c, &mut rx), 2);
        assert!(!c.take_list_check());
    }
}
