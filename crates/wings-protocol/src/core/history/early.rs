//! Shows a chat before its agent is online: the copy on disk at once, and the first page over
//! HTTP while the connection is still being made. It is the read the opening sends anyway, only
//! sooner, and once per opening. Until the gateway has confirmed a copy, nothing can be done to
//! its messages. New input waits in the local queue for an authoritative binding.
use super::{Client, History, Kind, Phase, Tab, cache, http};
use crate::gateway_auth::has_auth;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Early {
    #[default]
    Not,
    /// Asked for, or under way.
    Reading,
    Done,
}

/// What an opening has reached by the time its agent comes online.
pub(in crate::core) struct Opening {
    pending: Option<Kind>,
    running: Option<u64>,
    applied: bool,
    sid: String,
    warm: Option<cache::TranscriptVersion>,
}

impl History {
    /// The rows on screen are a copy the gateway has not confirmed yet.
    pub fn is_unconfirmed(&self) -> bool {
        self.replace
    }

    pub(super) fn is_early(&self) -> bool {
        self.early == Early::Reading
    }

    // Once the early page is confirmed by HTTP, the reader can page back even
    // if the socket handshake hasn't finished. Never use a saved cursor alone.
    pub(super) fn may_read_early(&self) -> bool {
        self.is_early() || (self.eager_applied && !self.replace)
    }

    /// Whether this was an early read. Failures of one are not shown: the opening reads again.
    pub(super) fn end_early(&mut self) -> bool {
        let early = self.is_early();
        if early {
            self.early = Early::Done;
        }
        early
    }

    pub(in crate::core) fn take_opening(&mut self) -> Option<Opening> {
        (self.eager || self.warm_version.is_some()).then(|| Opening {
            pending: self.pending.take(),
            running: self.running.take(),
            applied: self.eager_applied,
            sid: std::mem::take(&mut self.eager_sid),
            warm: self.warm_version.take(),
        })
    }

    fn resume_opening(&mut self, from: Opening) {
        self.eager = from.warm.is_none();
        (self.pending, self.running) = (from.pending, from.running);
        (self.eager_applied, self.eager_sid) = (from.applied, from.sid);
        self.warm_version = from.warm;
    }
}

impl Client {
    /// The chat is not attached, or what it shows may not be what the gateway has.
    pub(in crate::core) fn not_as_stored(&self) -> bool {
        self.retry || self.opening() || self.history.is_unconfirmed()
    }

    /// Whether the messages of `t` may be read now.
    pub(super) fn may_read(&self, t: &Tab) -> bool {
        match self.phase_for(t) {
            Phase::Online => true,
            Phase::Connecting => t.history.may_read_early(),
            Phase::Setup | Phase::Lost => false,
        }
    }

    /// Goes on with what was reached before the agent came online. A read under way now belongs
    /// to the opening that was just sent.
    pub(in crate::core) fn carry_opening(&mut self, from: Option<Opening>) {
        let Some(from) = from else {
            return;
        };
        let (running, binding) = (from.running, self.binding);
        self.history.resume_opening(from);
        for job in &mut self.reader.jobs {
            if Some(job.id) == running {
                job.binding = binding;
            }
        }
    }

    /// Restore the same owner-checked page the worker uses, before projecting
    /// the new view. No credentials or rows cross a machine or agent switch.
    pub(super) fn preview_saved(&mut self, i: usize) {
        let t = &self.tabs[i];
        if t.history.saved_seen || !t.chat.rows.is_empty() || !t.history.eager {
            return;
        }
        let Some(saved) = self.reader.saved_chats() else {
            return;
        };
        let (account, extras) = self
            .parked
            .get(&t.slot)
            .map_or((&self.connection, &self.session_extras), |p| {
                (&p.connection, &p.session_extras)
            });
        let Some(mut a) = account.clone().filter(|a| a.profile == t.profile) else {
            return;
        };
        a.profile = crate::remote_owner::wire_profile(&t.profile).to_owned();
        let sid = &t.chat.stored;
        let Some(found) = saved.place(&a, sid).and_then(|p| saved.preview(&p)) else {
            return;
        };
        let allowed = http::collect_allowed_sids(sid, t.lookup_id(), extras);
        if let Ok(page) = super::page::parse(
            &a,
            sid,
            &allowed,
            &Kind::Tail,
            super::older::PAGE,
            Vec::new(),
            &found.body,
        ) {
            self.show_saved(i, page, super::current_reaction_epoch());
            let h = &mut self.tabs[i].history;
            if h.replace {
                h.saved_seen = true;
                h.preview_etag = found.etag;
            }
        }
    }

    pub(super) fn start_early_reads(&mut self) {
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            let bare = t.chat.id.is_empty() && t.chat.rows.is_empty() && !t.retry;
            // A tab nobody looked at since the restart asks nothing.
            if t.is_asleep()
                || self.phase_for(t) != Phase::Connecting
                || t.history.early != Early::Not
                || !bare
                || t.chat.stored.is_empty()
                || t.history.pending.is_some()
            {
                continue;
            }
            let (account, one_use) = self
                .parked
                .get(&t.slot)
                .map_or((&self.connection, self.one_use), |p| {
                    (&p.connection, p.one_use)
                });
            let sid = t.chat.stored.clone();
            let usable = account.as_ref().is_some_and(|a| {
                a.profile == t.profile && has_auth(a) && http::endpoint(a, &sid).is_ok()
            });
            if one_use || !usable {
                continue;
            }
            let listed = self
                .listed_in(t.slot, &t.profile, &sid)
                .and_then(|row| row.count);
            let h = &mut self.tabs[i].history;
            h.early = Early::Reading;
            h.listed = listed;
            h.request_eager(&sid);
            if i == self.selected {
                self.preview_saved(i);
            }
        }
    }

    /// The gateway does not have the chat that was opened before it could be asked, or it was not
    /// to be opened: an empty chat takes its place.
    pub fn drop_early_chat(&mut self) {
        let (at, view) = (self.selected, self.view_id);
        self.pending.retain(|_, p| p.owner != Some(view));
        self.last_view += 1;
        let mut empty = Tab::new(self.last_view);
        (empty.slot, empty.profile) = (self.slot, self.profile().to_owned());
        if let Some(tab) = self.tabs.get_mut(at) {
            *tab = empty;
        }
    }
}
