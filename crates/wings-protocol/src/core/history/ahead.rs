//! Reads the first page of a chat the user is likely to open next, so it is there at the click.
//!
//! It is the same read the opening would send, only earlier: when the chat's list row still says
//! the same afterwards, the opening sends none. Nothing here runs on its own. The app asks, at
//! most one read is under way, and any other work of the client ends it.
use super::older::PAGE;
use super::painted::Base;
use super::{Client, Kind, Page, Phase, freshness, http, mpsc, saved};
use crate::api::Connection;
use std::sync::Arc;
use std::time::Duration;

/// Pages kept for chats that were not opened after all.
const MAX_READY: usize = 4;
/// A gateway that took longer for the last chat has other things to do.
const QUICK: Duration = Duration::from_millis(400);

/// Which chat, and what its list row said when it was read.
#[derive(PartialEq)]
struct Target {
    url: String,
    profile: String,
    sid: String,
    row: freshness::RowStamp,
}

struct Under {
    target: Target,
    rx: mpsc::Receiver<Result<Page, &'static str>>,
    _handle: http::FetchHandle,
}

#[derive(Default)]
pub(super) struct Ahead {
    under_way: Option<Under>,
    ready: Vec<(Target, Page)>,
    /// How long the last page took; unknown after a failure.
    pub(super) last_read: Option<Duration>,
}

#[cfg(test)]
impl Ahead {
    pub(super) const fn is_under_way(&self) -> bool {
        self.under_way.is_some()
    }
}

impl Client {
    /// Reads the newest messages of `sid` now, in case it is opened next. Returns whether a read
    /// was sent; it is not when anything else is going on, when the last read was slow, or when
    /// the chat is there already.
    pub fn read_ahead(&mut self, sid: &str, wake: impl Fn() + Send + Sync + 'static) -> bool {
        self.stop_read_ahead();
        let quick = self.reader.ahead.last_read.is_some_and(|t| t < QUICK);
        if !quick || !self.has_nothing_to_do() || !self.may_omit_messages(sid) {
            return false;
        }
        let Some((target, account)) = self.ahead_target(sid) else {
            return false;
        };
        let open = self.tabs.iter().any(|t| t.owns_session(sid));
        let known = self.reader.ahead.ready.iter().any(|(t, _)| *t == target);
        let warm = &self.reader.cache;
        if open || known || warm.contains(&target.url, &target.profile, sid) {
            return false;
        }
        let (tx, rx) = mpsc::sync_channel(2);
        let base = Base {
            limit: self.reader.first_page().min(PAGE),
            copy: saved::Copy::new(self.reader.saved_chats(), &account, sid, false),
            ahead: true,
            ..Default::default()
        };
        let allowed = http::collect_allowed_sids(sid, sid, &self.session_extras);
        let sent = http::spawn_fetch(
            account,
            sid.to_owned(),
            allowed,
            Kind::Tail,
            base,
            tx,
            Arc::new(wake),
        );
        let Ok(_handle) = sent else {
            return false;
        };
        self.reader.ahead.under_way = Some(Under {
            target,
            rx,
            _handle,
        });
        true
    }

    /// Ends a read under way: the pointer moved on, or the user did something else.
    pub fn stop_read_ahead(&mut self) {
        self.reader.ahead.under_way = None;
    }

    fn has_nothing_to_do(&self) -> bool {
        self.phase == Phase::Online
            && self.pending.is_empty()
            && self.reader.jobs.is_empty()
            && !(self.tabs.iter()).any(|t| t.chat.busy || t.history.pending.is_some())
    }

    /// `None` without a list row: nothing could say later whether the page still holds.
    fn ahead_target(&self, sid: &str) -> Option<(Target, Connection)> {
        let mut account = self.connection.clone()?;
        account.profile = crate::remote_owner::wire_profile(&account.profile).to_owned();
        let url = self.gateway_url_for_slot(self.slot)?;
        let row = self.listed_row(sid)?;
        let target = Target {
            url,
            profile: self.profile().to_owned(),
            sid: sid.to_owned(),
            row,
        };
        Some((target, account))
    }

    pub(super) fn poll_read_ahead(&mut self) {
        let Some(under) = &self.reader.ahead.under_way else {
            return;
        };
        let result = match under.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) if self.has_nothing_to_do() => return,
            Err(_) => return self.stop_read_ahead(),
        };
        let ahead = &mut self.reader.ahead;
        if let (Some(under), Ok(page)) = (ahead.under_way.take(), result) {
            let same = |t: &Target| (&t.url, &t.sid) == (&under.target.url, &under.target.sid);
            ahead.ready.retain(|(t, _)| !same(t));
            if ahead.ready.len() == MAX_READY {
                ahead.ready.remove(0);
            }
            ahead.ready.push((under.target, page));
        }
    }

    /// Shows the page read ahead for the chat that is being opened. Returns `false` when there
    /// is none, or its list row has changed since.
    pub(super) fn open_with_ahead(&mut self, sid: &str) -> bool {
        self.stop_read_ahead();
        let ready = &self.reader.ahead.ready;
        let Some(at) = ready.iter().position(|(t, _)| t.sid == sid) else {
            return false;
        };
        let (target, page) = self.reader.ahead.ready.remove(at);
        if self.ahead_target(sid).is_none_or(|(now, _)| now != target) {
            return false;
        }
        let active = self.routing.unwrap_or(self.selected);
        let reply = page.reply;
        self.history.begin_eager(sid);
        let Ok(reactions) = self.apply_page(&Kind::Tail, page) else {
            self.history.eager = false;
            return false;
        };
        self.note_painted(reply);
        self.history.eager_applied = true;
        self.publish_reactions(active, reactions, super::current_reaction_epoch());
        true
    }
}

impl super::Reader {
    /// Another account: nothing read for the last one may show.
    pub(in crate::core) fn forget_all(&mut self) {
        self.cache.clear();
        self.stamps.clear();
        self.ahead = Ahead::default();
    }
}
