//! A chat opens with its newest messages; the older ones follow when the reader nears them, or
//! all of them when something needs the whole chat.
use super::saved::{self, SavedChats};
use super::{Arc, Client, Connection, History, Kind, Tab, Value, http, json};
use std::collections::HashMap;
use std::time::Duration;

/// Messages read when a chat opens in a window of ordinary height.
pub(super) const FIRST_PAGE: usize = 30;
/// Up to this height the first page fills the window with room to spare; a taller window gets
/// one message more for each [`PX_PER_MESSAGE`].
const ORDINARY_HEIGHT: f32 = 1_200.0;
const PX_PER_MESSAGE: f32 = 40.0;
/// Messages of one older page, and of a read that follows a longer transcript.
pub(super) const PAGE: usize = 120;
/// The most the gateway sends at once, used when all of a chat is wanted.
pub(super) const WHOLE_PAGE: usize = 500;
/// A page that failed is not asked for again sooner, however often the reader scrolls.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// A message that is still there keeps its place on screen, its selection and its height.
pub(super) fn adopt_keys(old: &[super::Row], new: &mut [super::Row]) {
    let stored = |r: &super::Row| Some((r.durable?, r.role));
    let mut keys: HashMap<_, _> = old
        .iter()
        .rev()
        .filter_map(|r| Some((stored(r)?, r.key)))
        .collect();
    for row in new {
        if let Some(key) = stored(row).and_then(|id| keys.remove(&id)) {
            row.key = key;
        }
    }
}

impl History {
    /// Whether older pages are still arriving for something that needs the whole chat.
    pub fn is_reading_whole(&self) -> bool {
        self.whole && self.has_older() && self.failed.is_none()
    }

    /// Unlike a tail read, this leaves what a running turn still has to settle alone.
    pub(super) fn request_older(&mut self) {
        if let Some(cursor) = self.cursor.clone() {
            self.pending = Some(Kind::Older(cursor));
            (self.running, self.failed, self.error) = (None, None, None);
        }
    }
}

impl Tab {
    /// A first page that is newer than everything on screen would cut the chat in two: asks
    /// for a wider one instead, once. Returns whether it did.
    pub(super) fn widen_tail(&mut self, kind: &Kind, page: &super::Page, limit: usize) -> bool {
        let h = &mut self.history;
        let apart = matches!(kind, Kind::Tail)
            && !(h.replace || h.wide)
            && limit < PAGE
            // A wider read at this same tail just failed the byte limit.
            && page.fits.is_none()
            && !matches!(page.load, super::fit::Load::Escalated)
            && page.cursor.is_some()
            && !h.ids.is_empty()
            && page.ids.is_disjoint(&h.ids);
        h.wide = apart;
        if apart {
            h.request(Kind::Tail);
        }
        apart
    }

    pub(super) fn page_limit(&self, kind: &Kind, first: usize) -> usize {
        let h = &self.history;
        match kind {
            // As much as is on screen, which it takes the place of.
            Kind::Tail if h.replace => self.chat.rows.len().clamp(first, WHOLE_PAGE),
            Kind::Tail if !h.wide => h.tail_fit.unwrap_or(first).min(first),
            Kind::Older(_) => {
                let wanted = if h.whole { WHOLE_PAGE } else { PAGE };
                h.fits.map_or(wanted, |fit| fit.limit.min(wanted))
            }
            Kind::Newer { .. } => h.newer_fits.map_or(PAGE, |fit| fit.limit.min(PAGE)),
            _ => PAGE,
        }
    }
}

impl History {
    /// The transcript was rewritten: the next page replaces what is on screen.
    pub(in crate::core) const fn replace_all(&mut self, rewritten: bool) {
        self.replace = rewritten;
    }
    /// Marks the active page as unconfirmed for integration tests in `wings-app`.
    #[doc(hidden)]
    pub const fn set_unconfirmed_for_test(&mut self, unconfirmed: bool) {
        self.replace = unconfirmed;
    }
}

impl Tab {
    /// The copy on disk belongs to the first page, and is shown only where nothing is yet.
    pub(super) fn saved_copy(
        &mut self,
        kind: &Kind,
        first_page: bool,
        saved: Option<Arc<SavedChats>>,
        a: &Connection,
        sid: &str,
    ) -> Option<saved::Copy> {
        if !matches!(kind, Kind::Tail) || !first_page {
            return None;
        }
        let show = !self.history.saved_seen && self.chat.rows.is_empty();
        self.history.saved_seen = true;
        let mut copy = saved::Copy::new(saved, a, sid, show)?;
        copy.preview_etag = self.history.preview_etag.take();
        Some(copy)
    }

    /// Paints the copy on disk. The read goes on, and what it brings takes its place.
    fn paint_saved(&mut self, page: super::Page) -> Vec<Value> {
        if !self.chat.rows.is_empty() || self.chat.busy {
            return Vec::new();
        }
        let running = self.history.running;
        let pending = self.history.pending.take();
        let shown = self.apply_page(&Kind::Tail, page);
        let h = &mut self.history;
        (h.running, h.pending) = (running, pending);
        h.replace = shown.is_ok();
        h.prefix = self.chat.rows.len();
        shown.unwrap_or_default()
    }
}

impl super::Reader {
    pub(super) fn saved_chats(&self) -> Option<Arc<SavedChats>> {
        self.saved.clone().or_else(SavedChats::global)
    }

    /// Messages of the first page, for the window chats are shown in.
    pub(super) fn first_page(&self) -> usize {
        let extra = (self.view_height - ORDINARY_HEIGHT).max(0.0) / PX_PER_MESSAGE;
        (FIRST_PAGE + extra.ceil() as usize).min(PAGE)
    }
}

impl Client {
    /// Hands on the reactions of a page, except where a live one came after `started`.
    pub(super) fn publish_reactions(&mut self, i: usize, reactions: Vec<Value>, started: u64) {
        if reactions.is_empty() {
            return;
        }
        let view = self.tabs[i].view_id;
        self.with_tab(i, |c| {
            let mut events = c.history_reactions(view, &json!({"messages": reactions}));
            super::filter_fresh_reactions(&mut events, started);
            c.reactions.extend(events);
        });
    }

    pub(super) fn show_saved(&mut self, i: usize, page: super::Page, started: u64) {
        let reactions = self.tabs[i].paint_saved(page);
        self.publish_reactions(i, reactions, started);
    }

    /// The chat was deleted: its copy on disk goes too.
    pub fn forget_saved_chat(&self, profile: &str, sid: &str) {
        if let Some(saved) = self.reader.saved_chats() {
            saved.forget_chat(crate::remote_owner::wire_profile(profile), sid);
        }
    }

    pub(in crate::core) fn sweep_saved_other_identities(&self) {
        if let (Some(saved), Some(a)) = (self.reader.saved_chats(), self.connection.as_ref()) {
            saved.sweep_other_identities(a);
        }
    }

    /// Tells how tall the chat area is, in logical pixels.
    pub fn set_view_height(&mut self, px: f32) {
        self.reader.view_height = px;
    }

    /// Whether a resume of `sid` may leave the messages out, to be read page by page instead.
    pub(in crate::core) fn may_omit_messages(&self, sid: &str) -> bool {
        self.reader.modern && !self.reader.omit_refused && self.can_read_tail(sid)
    }

    pub(super) fn can_read_tail(&self, sid: &str) -> bool {
        !self.one_use
            && self
                .connection
                .as_ref()
                .is_some_and(|c| crate::gateway_auth::has_auth(c) && http::endpoint(c, sid).is_ok())
    }

    /// Parameters to resume `sid`: its messages follow page by page, if the gateway can do that.
    pub(in crate::core) fn resume_params(&self, sid: &str) -> Value {
        let how = if self.may_omit_messages(sid) {
            "omit_messages"
        } else {
            "display_projection"
        };
        let mut params = json!({"session_id": sid, "source": "desktop"});
        params[how] = json!(true);
        params
    }

    /// Whether `message` refuses `omit_messages`, as a gateway does that does not know it. Such
    /// a gateway is not asked again.
    pub(in crate::core) fn note_omit_refused(&mut self, message: &str) -> bool {
        let refused = !self.reader.omit_refused && message.contains("omit_messages");
        self.reader.omit_refused |= refused;
        refused
    }

    /// Asks for the page before the oldest loaded message of `view`. Returns `true` when a read
    /// was queued; one that is already running, or failed a moment ago, is left alone.
    pub fn read_older(&mut self, view: u64) -> bool {
        self.queue_older(view, false)
    }

    /// Like [`Self::read_older`], continuing until nothing older is left.
    pub fn read_whole(&mut self, view: u64) -> bool {
        self.queue_older(view, true)
    }

    fn queue_older(&mut self, view: u64, whole: bool) -> bool {
        let Some(i) = self.index_of(view) else {
            return false;
        };
        let t = &self.tabs[i];
        if !t.history.has_older()
            || t.history.historical
            || t.history.error == Some(http::LEGACY)
            || !self.may_read(t)
            || t.history.is_unconfirmed()
            || (self.opening_tab(view) && !t.history.eager_applied)
        {
            return false;
        }
        let h = &mut self.tabs[i].history;
        h.whole |= whole;
        let resting = match &h.failed {
            Some(Kind::Older(_)) => {
                h.error == Some(http::LARGE)
                    || h.failed_at.is_some_and(|at| at.elapsed() < RETRY_AFTER)
            }
            Some(_) => true,
            None => false,
        };
        if resting || h.pending.is_some() {
            return false;
        }
        let t = &mut self.tabs[i];
        t.clear_surfaced_history_error();
        t.history.request_older();
        true
    }
}
