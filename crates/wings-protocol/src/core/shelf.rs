//! Park durable tab projections only. Never move a socket, inbox, timer, service
//! grant, pending RPC or authority from an old workspace to its successor.
use super::*;

#[cfg(test)]
#[test]
fn pending_bot_visit_cannot_be_retired_mid_attach() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://fixture.invalid".into(),
        profile: "default".into(),
        oauth: true,
        token: "synthetic".into(),
    });
    c.phase = Phase::Online;
    c.agents.push("default".into());
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    assert!(c.start_bot("default"));
    assert!(!c.poll_bot(true));
    let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(method, "session.list");
    c.event(Event::Result {
        id,
        result: Ok(json!({"scope":"stored","sessions":[]})),
    });
    assert!(!c.poll_bot(true));
    assert!(matches!(rx.try_recv(),Ok(Command::Rpc{method,..}) if method=="session.create"));
    assert!(
        !c.can_shelve(),
        "Bot Chat create is still awaiting its receipt"
    );
}
#[cfg(test)]
#[test]
fn abandoned_agent_lookup_does_not_dial_on_machine_return() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://fixture.invalid".into(),
        profile: "default".into(),
        oauth: true,
        token: "synthetic".into(),
    });
    c.phase = Phase::Online;
    c.agents = vec!["default".into(), "other".into()];
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    assert!(c.start_bot("other"));
    assert!(matches!(rx.try_recv(), Ok(Command::Fork { .. })));
    assert!(!c.poll_bot(false));
    assert!(c.can_shelve());
    let shelf = c.shelve();
    assert!(
        shelf.profiles.is_empty(),
        "canceled lookup has no tab to restore"
    );
}
#[cfg(test)]
#[test]
fn unshelve_clamps_selected_and_skips_profiles_without_connection() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    let shelf = Shelf {
        tabs: vec![Tab::new(1)],
        selected: 99,
        closed: vec![],
        last: 1,
        watermark: 5,
        profiles: vec![(7, "other".into())],
    };
    c.unshelve(shelf);
    assert_eq!(c.selected, 0);
    assert!(c.parked.is_empty());
    assert!(rx.try_recv().is_err());

    // Empty shelf keeps one blank tab so Deref never panics; monotonic view/binding watermarks.
    c.unshelve(Shelf {
        tabs: vec![],
        selected: 3,
        closed: vec![],
        last: 0,
        watermark: 0,
        profiles: vec![],
    });
    assert_eq!((c.tabs.len(), c.selected), (1, 0));
    let _ = c.view_id;
    c.next_id = 10;
    c.tabs[0].binding = 10;
    let saved = c.shelve();
    assert!(saved.watermark >= 11);
    let post_disconnect_view = c.last_view;
    c.phase = Phase::Online;
    c.unshelve(saved);
    assert!(c.next_id >= 11);
    assert!(c.last_view >= post_disconnect_view);
}

pub struct Shelf {
    tabs: Vec<Tab>,
    selected: usize,
    closed: Vec<ClosedTab>,
    last: u64,
    watermark: u64,
    profiles: Vec<(u64, String)>,
}
impl Shelf {
    #[cfg(test)]
    pub(super) fn tabs(&self) -> &[Tab] {
        &self.tabs
    }
    pub fn supported(&self, c: &Client) -> Option<bool> {
        if self.profiles.is_empty() {
            return Some(true);
        }
        if c.pending
            .values()
            .any(|p| matches!(p.action, Action::Roster))
        {
            return None;
        }
        Some(self.profiles.iter().all(|(_, p)| c.agent_available(p)))
    }
}
impl Client {
    pub fn can_shelve(&self) -> bool {
        // A Bot Chat create has no tab owner until its receipt is admitted.
        self.bot_pending().is_none()
            && self.tabs.iter().all(|t| !self.protected(t))
            && std::iter::once(&self.pending)
                .chain(self.parked.values().map(|p| &p.pending))
                .all(|m| {
                    !m.values().any(|p| {
                        matches!(
                            p.action,
                            Action::ApprovalMode { write: true, .. } | Action::InboxRead { .. }
                        )
                    })
                })
    }
    pub fn shelve(&mut self) -> Shelf {
        self.activate(0);
        let profiles = self
            .parked
            .iter()
            // A canceled cold Bot lookup can leave an empty connection slot.
            // Rebind only actual live or reopenable tabs, never discovery alone.
            .filter(|&(&slot, _)| {
                self.tabs.iter().any(|t| t.slot == slot)
                    || self.closed.iter().any(|t| t.slot == slot)
            })
            .filter_map(|(&slot, p)| Some((slot, p.connection.as_ref()?.profile.clone())))
            .collect();
        for t in &mut self.tabs {
            t.history.invalidate();
            t.chat.subscription.clear();
            t.chat.provider_wait.clear();
            t.chat.subagent_controls.clear_pending();
            t.chat.clear_drafting_tool();
            t.chat.metrics = Default::default();
            t.chat.compaction.retire();
            t.slash = Default::default();
            t.model_picker = false;
            t.binding += 1;
        }
        let watermark = self
            .tabs
            .iter()
            .map(|t| t.binding)
            .fold(self.next_id, u64::max);
        let shelf = Shelf {
            tabs: std::mem::take(&mut self.tabs),
            selected: self.selected,
            closed: std::mem::take(&mut self.closed),
            last: self.last_view,
            watermark,
            profiles,
        };
        self.disconnect();
        shelf
    }
    /// Called once after this exact registry binding's fresh root handshake and roster.
    pub fn unshelve(&mut self, s: Shelf) {
        debug_assert!(self.primary_agent() && self.phase == Phase::Online);
        self.next_id = self.next_id.max(s.watermark);
        self.last_view = self.last_view.max(s.last);
        self.closed = s.closed;
        self.tabs = s.tabs;
        if self.tabs.is_empty() {
            self.push_draft();
        }
        self.selected = s.selected.min(self.tabs.len().saturating_sub(1));
        self.routing = None;
        if let Some(base) = self.connection.clone() {
            for (slot, profile) in s.profiles {
                let mut account = base.clone();
                account.profile = profile;
                let (tx, commands) = tokio::sync::mpsc::unbounded_channel();
                let _ = self.tx.send(Command::Fork { slot, commands });
                let mut other = Client::new(tx);
                other.slot = slot;
                other.connect(account);
                self.parked.insert(slot, super::agents::Parked::from(other));
            }
        }
        self.for_each_restoring_tab(0, Self::restore_chat);
        self.select(self.selected);
    }
}
