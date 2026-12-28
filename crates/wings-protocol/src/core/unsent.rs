//! What the user wrote and no gateway is known to have: messages on their way, messages that came
//! back, messages that wait, and the box of a chat that was never sent. The app keeps a copy on
//! disk (`unsent_disk.rs` there), so a crash, a quit or a change to another machine loses none.
//!
//! Such a message comes back in its own chat, under the id it was sent with, and never leaves by
//! itself. When the chat turns out to hold it, the copy goes away (`queue_delivery.rs`).
#[path = "unsent_requests.rs"]
mod requests;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::attachments::{Files, Local};
use super::queue::delivery::{DraftMerge, Kept, Unconfirmed, file_ids};
use super::queue::{FailedQueuedSubmission, QueuedPrompt};
use super::rewind::RewindStage;
use super::workspace::ClosedTab;
use super::*;

/// The gateway a message was written for, and who was signed in there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Owner {
    pub gateway: String,
    pub identity: String,
}
impl Owner {
    /// `None` without an address. Addresses that change with every start are not used, and
    /// neither are secrets that are renewed.
    pub fn of(conn: &Connection) -> Option<Self> {
        let (gateway, identity) = if crate::local_gateway::signs(conn) {
            ("local".to_owned(), String::new())
        } else if let Some(machine) = crate::ssh_remote::machine_id(conn) {
            (format!("ssh:{machine}"), String::new())
        } else {
            let who = conn.oauth.then(|| {
                let who = crate::credentials::runtime_oauth(&conn.url);
                who.map(|w| format!("{}:{}", w.provider, w.user_id))
            });
            let url = crate::credentials::normalize_base_url(&conn.url);
            (url, who.flatten().unwrap_or_default())
        };
        (!gateway.is_empty()).then_some(Self { gateway, identity })
    }
}
fn short_hash(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    let hash = h.finalize();
    hash[..16].iter().map(|b| format!("{b:02x}")).collect()
}
/// A file of a message. Its content is not kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFile {
    pub name: String,
    /// Absent for a pasted picture.
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMessage {
    /// Unique among all saved messages.
    pub id: String,
    /// The id the gateway knows it by, so that sending it again runs it once. Empty when it was
    /// never sent, or goes without one.
    #[serde(default)]
    pub submission: String,
    pub owner: Owner,
    pub agent: String,
    /// The stored chat, empty for a new one.
    pub chat: String,
    /// The draft key of a new chat.
    #[serde(default)]
    pub draft: String,
    pub text: String,
    #[serde(default)]
    pub files: Vec<SavedFile>,
    #[serde(default)]
    pub reply_to: Option<ReplyTo>,
    /// It stood in the list of waiting messages.
    #[serde(default)]
    pub waiting: bool,
    /// It is what stood in the box of a new chat, or of one that was put aside.
    #[serde(default)]
    pub boxed: bool,
    /// See `Unconfirmed::source`.
    #[serde(default)]
    pub source: Option<u64>,
    /// Its place among the messages of its chat.
    #[serde(default)]
    pub place: usize,
}
/// A saved message with its files read again.
pub struct Loaded {
    message: SavedMessage,
    files: Vec<Local>,
    /// A file that is gone.
    missing: Option<String>,
}
impl SavedMessage {
    /// A name for the file it is saved in.
    pub fn file_name(&self) -> String {
        short_hash(&[&self.id])
    }
    /// Reads the attached files.
    pub fn load(self) -> Loaded {
        let (mut files, mut missing) = (Vec::new(), None);
        for file in &self.files {
            match file.path.clone().map(Local::from_path) {
                Some(Ok(local)) => files.push(local),
                _ => missing = Some(file.name.clone()),
            }
        }
        Loaded {
            message: self,
            files,
            missing,
        }
    }
}

/// Work put aside until its chat is open again.
pub(in crate::core) struct Stowed {
    owner: Owner,
    tab: ClosedTab,
}

/// Collects the messages of one chat.
struct Collector<'a> {
    owner: &'a Owner,
    agent: &'a str,
    chat: &'a str,
    draft: &'a str,
    out: &'a mut Vec<SavedMessage>,
}

impl Collector<'_> {
    fn add(&mut self, submission: &str, text: &str, files: &[Local], reply: Option<&ReplyTo>) {
        if text.trim().is_empty() && files.is_empty() {
            return;
        }
        let mut id = submission.to_owned();
        if id.is_empty() {
            let same = |m: &&SavedMessage| m.text == text && m.submission.is_empty();
            let nth = self.out.iter().filter(same).count().to_string();
            id = self.own_id(&[text, &nth]);
        }
        self.out.push(SavedMessage {
            id,
            submission: submission.to_owned(),
            owner: self.owner.clone(),
            agent: self.agent.to_owned(),
            chat: self.chat.to_owned(),
            draft: self.draft.to_owned(),
            text: text.to_owned(),
            files: files.iter().map(Local::saved).collect(),
            reply_to: reply.cloned(),
            waiting: false,
            boxed: false,
            source: None,
            place: 0,
        });
    }

    /// An id for something of this chat that was never sent.
    fn own_id(&self, what: &[&str]) -> String {
        let place = [
            self.owner.gateway.as_str(),
            &self.owner.identity,
            self.agent,
            self.chat,
            self.draft,
        ];
        short_hash(&[&short_hash(&place), &short_hash(what)])
    }

    fn add_box(&mut self, text: &str, files: &Files) {
        let before = self.out.len();
        self.add("", text, files.items(), files.pending_reply());
        let id = self.own_id(&[]);
        if let Some(m) = self.out.get_mut(before) {
            (m.id, m.boxed) = (id, true);
        }
    }

    /// Messages that came back, wherever they stand, and messages that wait.
    fn add_kept(
        &mut self,
        (draft, files): (&str, &Files),
        failed: &[FailedQueuedSubmission],
        kept: &Kept,
        waiting: &[QueuedPrompt],
    ) {
        let mut told = vec![false; failed.len()];
        for item in &kept.items {
            let same = |f: &FailedQueuedSubmission| {
                f.text.trim() == item.text.trim() && file_ids(&f.attachments) == item.files
            };
            let before = self.out.len();
            if let Some(at) = (0..failed.len()).find(|&i| !told[i] && same(&failed[i])) {
                told[at] = true;
                let f = &failed[at];
                self.add(
                    &item.submission,
                    &f.text,
                    &f.attachments,
                    f.reply_to.as_ref(),
                );
            } else if item.is_in(draft) {
                let here = file_ids(files.items()) == item.files;
                let own = if here { files.items() } else { &[] };
                self.add(&item.submission, &item.text, own, files.pending_reply());
            }
            if let Some(added) = self.out.get_mut(before) {
                added.source = item.source;
            }
        }
        for (f, _) in failed.iter().zip(&told).filter(|(_, told)| !**told) {
            self.add("", &f.text, &f.attachments, f.reply_to.as_ref());
        }
        for q in waiting {
            self.add_waiting(&q.id, &q.text, &q.attachments, q.reply_to.as_ref());
        }
    }

    fn add_waiting(&mut self, id: &str, text: &str, files: &[Local], reply: Option<&ReplyTo>) {
        let before = self.out.len();
        self.add(id, text, files, reply);
        self.out[before..].iter_mut().for_each(|m| m.waiting = true);
    }
}

impl Unconfirmed {
    /// Whether its words stand in the box, alone or in front of newer ones.
    fn is_in(&self, draft: &str) -> bool {
        let (draft, text) = (draft.trim(), self.text.trim());
        let ahead = draft.strip_prefix(text);
        draft == text || ahead.is_some_and(|rest| rest.starts_with("\n\n"))
    }
}

impl ClosedTab {
    fn collect(&self, owner: &Owner, out: &mut Vec<SavedMessage>) {
        // Its chat was deleted: nothing of it is kept on disk.
        if self.stored.is_empty() && self.draft_key.is_empty() {
            return;
        }
        let mut c = Collector {
            owner,
            agent: &self.profile,
            chat: &self.stored,
            draft: if self.stored.is_empty() {
                &self.draft_key
            } else {
                ""
            },
            out,
        };
        if !self.by_user {
            c.add_box(&self.draft, &self.files);
        }
        let u = &self.unsent;
        c.add_kept((&self.draft, &self.files), &u.failed, &u.kept, &u.waiting);
    }
}

impl Client {
    /// Whose gateway this is.
    pub fn owner(&self) -> Option<&Owner> {
        self.owner.as_ref()
    }

    pub(super) fn note_owner(&mut self) {
        let owner = self.connection.as_ref().and_then(Owner::of);
        if self.slot == 0 && owner.is_some() {
            self.owner = owner;
        }
    }

    /// Changes whenever a message leaves, so that its copy is written at once.
    pub fn unsent_rev(&self) -> u64 {
        self.unsent_rev
    }

    pub(super) fn note_leaving(&mut self, action: &Action) {
        if matches!(
            action,
            Action::Create
                | Action::Attach(_)
                | Action::Submit(..)
                | Action::Steer(_)
                | Action::RewindInterrupt(_)
                | Action::Resend(_)
        ) {
            self.unsent_rev += 1;
        }
    }

    /// Every message of the user that no gateway is known to have.
    pub fn unsent(&self) -> Vec<SavedMessage> {
        let mut all = self.collect_all();
        for i in 1..all.len() {
            let (last, m) = (&all[i - 1], &all[i]);
            let same = (&last.agent, &last.chat, &last.draft) == (&m.agent, &m.chat, &m.draft);
            all[i].place = if same { last.place + 1 } else { 0 };
        }
        all
    }

    fn collect_all(&self) -> Vec<SavedMessage> {
        let mut out = Vec::new();
        for s in &self.stowed {
            s.tab.collect(&s.owner, &mut out);
        }
        let Some(owner) = self.owner.clone() else {
            return out;
        };
        for closed in &self.closed {
            closed.collect(&owner, &mut out);
        }
        for index in 0..self.tabs.len() {
            if !self.tabs[index].retired_replay && self.has_unsent(index) {
                self.collect_tab(index, &owner, &mut out);
            }
        }
        out
    }

    /// Offers `text` in chat `view`, next to what is there. It was saved for this chat, and the box
    /// shows something else.
    pub fn offer_back(&mut self, view: u64, text: String) {
        if let Some(index) = self.index_of(view) {
            self.tabs[index].recover_failed_queue_submission(text, Vec::new(), None);
        }
    }

    /// Whether [`Self::take_landed`] has something.
    pub fn has_landed(&self) -> bool {
        self.tabs.iter().any(|t| !t.landed.is_empty())
    }

    /// Stored chats, by view, with texts they turned out to hold. A saved draft with these words
    /// is out of date.
    pub fn take_landed(&mut self) -> Vec<(u64, Vec<String>)> {
        let tabs = self.tabs.iter_mut().filter(|t| !t.landed.is_empty());
        tabs.map(|t| (t.view_id, std::mem::take(&mut t.landed)))
            .collect()
    }

    /// Whether a new chat holds unsent words and has no draft key to save them under.
    pub fn needs_draft_keys(&self) -> bool {
        (0..self.tabs.len()).any(|i| self.needs_draft_key(i))
    }

    fn needs_draft_key(&self, index: usize) -> bool {
        let tab = &self.tabs[index];
        tab.chat.stored.is_empty() && tab.draft_key.is_empty() && self.has_unsent(index)
    }

    pub fn give_draft_keys(&mut self) {
        for index in 0..self.tabs.len() {
            if self.needs_draft_key(index) {
                self.tabs[index].own_draft_key();
            }
        }
    }

    fn has_unsent(&self, index: usize) -> bool {
        let tab = &self.tabs[index];
        let mut pending = self.pending_for(tab.slot).values();
        tab.creating.is_some()
            || tab.files.is_sending()
            || tab.has_failed_submissions()
            || !tab.queue.kept.items.is_empty()
            || !tab.queue.entries.is_empty()
            || !tab.queue.held.sends.is_empty()
            || tab.chat.stored.is_empty() && tab.has_draft()
            || pending.any(|p| p.owner == Some(tab.view_id))
    }

    fn collect_tab(&self, index: usize, owner: &Owner, out: &mut Vec<SavedMessage>) {
        let tab = &self.tabs[index];
        let mut c = Collector {
            owner,
            agent: &tab.profile,
            chat: &tab.chat.stored,
            draft: if tab.chat.stored.is_empty() {
                &tab.draft_key
            } else {
                ""
            },
            out,
        };
        let q = &tab.queue;
        let leaving = tab.creating.as_deref().or_else(|| tab.files.sending());
        if let Some(text) = leaving {
            // On a plain direct create, opening an edit moved the original tray
            // behind it. A separate first-send tray takes precedence when present.
            let files = if tab.creating.is_some()
                && !tab.files.has_first_send()
                && let Some(edit) = &q.editing
            {
                &edit.prior_files[..]
            } else {
                tab.files.send_items()
            };
            let reply = tab.files.inflight_reply();
            match &q.sending_entry {
                Some(entry) => c.add_waiting(&entry.id, text, files, reply),
                None => c.add("", text, files, reply),
            }
        }
        let pending = self.pending_for(tab.slot).iter();
        let mut mine: Vec<_> = pending
            .filter(|(_, p)| p.owner == Some(tab.view_id))
            .collect();
        mine.sort_unstable_by_key(|(id, _)| **id);
        for (_, p) in mine {
            tab.collect_action(&p.action, &mut c);
        }
        for held in &q.held.sends {
            if let Some((text, files, reply)) = held.unsent() {
                let before = c.out.len();
                c.add(&held.id, text, files, reply);
                if let Some(added) = c.out.get_mut(before) {
                    added.submission.clear();
                }
            }
        }
        let draft = tab.box_text();
        // The box of an open stored chat stands in the file of drafts.
        if leaving.is_none() && tab.chat.stored.is_empty() {
            c.add_box(draft, &tab.files);
        }
        c.add_kept(
            (draft, &tab.files),
            &q.failed_submissions,
            &q.kept,
            &q.entries,
        );
    }

    /// Takes everything unsent out of the open and closed tabs, for a later return to this
    /// gateway. Requests under way have lost their answers.
    pub(super) fn stow_work(&mut self) -> Vec<Stowed> {
        if self.owner.is_none() {
            return std::mem::take(&mut self.stowed);
        }
        let slots: Vec<u64> = self.parked.keys().copied().chain([0]).collect();
        for slot in slots {
            if self.activate(slot) {
                self.keep_lost_steers(None);
                let mine = self.tabs.iter_mut().filter(|t| t.slot == slot);
                mine.for_each(|t| {
                    t.restore_unsent();
                    t.clear_queue_prepared_attachments();
                });
            }
        }
        let tabs = std::mem::take(&mut self.tabs).into_iter();
        let open = tabs.filter(|t| !t.retired_replay).map(|mut tab| {
            tab.own_draft_key();
            let mut work = ClosedTab::from_tab(tab, false);
            work.by_user = false;
            work
        });
        let closed = std::mem::take(&mut self.closed).into_iter();
        closed.chain(open).for_each(|tab| self.stow(tab));
        self.tabs = vec![Tab::new(self.last_view)];
        (self.selected, self.routing) = (0, None);
        std::mem::take(&mut self.stowed)
    }

    /// Puts the work of a tab aside that can no longer be reopened.
    pub(super) fn stow(&mut self, mut tab: ClosedTab) {
        if tab.by_user && !tab.stored.is_empty() && !tab.files.any() {
            // The file of drafts has the text, and knows whether it was sent since.
            tab.draft.clear();
            tab.unsent.kept.forget_draft();
        }
        let Some(owner) = self.owner.clone().filter(|_| tab.holds_work()) else {
            return;
        };
        match self.stowed_for(&owner, &tab.profile, &tab.stored, &tab.draft_key) {
            Some(at) => self.stowed[at].tab.absorb(tab),
            None => self.stowed.push(Stowed { owner, tab }),
        }
    }

    fn stowed_for(&self, owner: &Owner, agent: &str, chat: &str, key: &str) -> Option<usize> {
        self.stowed.iter().position(|s| {
            let same = s.tab.stored == chat && (!chat.is_empty() || s.tab.draft_key == key);
            s.owner == *owner && s.tab.profile == agent && same
        })
    }

    /// Forgets the unsent work for the gateway at `url`: the user signed out there.
    pub fn forget_unsent(&mut self, url: &str) {
        let gateway = crate::credentials::normalize_base_url(url);
        self.stowed.retain(|s| s.owner.gateway != gateway);
        self.owner.take_if(|o| o.gateway == gateway);
    }

    /// Forgets the unsent work of deleted chats of `agent`.
    pub(super) fn forget_unsent_of(&mut self, agent: &str, chats: &[String]) {
        let owner = self.owner.as_ref();
        self.stowed.retain(|s| {
            Some(&s.owner) != owner || s.tab.profile != agent || !chats.contains(&s.tab.stored)
        });
    }

    /// Takes over messages saved by an earlier run. `draft` finds the saved text in the box of an
    /// agent's chat.
    pub fn load_unsent(
        &mut self,
        mut saved: Vec<Loaded>,
        draft: impl Fn(&str, &str) -> Option<String>,
    ) {
        // The box first: a returned message that stands in it then finds its words there.
        saved.sort_by_key(|l| {
            let m = &l.message;
            (!m.boxed, m.submission.is_empty(), m.place)
        });
        for loaded in saved {
            let m = &loaded.message;
            let at = match self.stowed_for(&m.owner, &m.agent, &m.chat, &m.draft) {
                Some(at) => at,
                None => {
                    let text = (!m.chat.is_empty()).then(|| draft(&m.agent, &m.chat));
                    let text = text.flatten().unwrap_or_default();
                    let tab = ClosedTab::for_draft(&m.agent, &m.chat, &m.draft, text);
                    let owner = m.owner.clone();
                    self.stowed.push(Stowed { owner, tab });
                    self.stowed.len() - 1
                }
            };
            self.stowed[at].tab.take_saved(loaded);
        }
    }

    /// Gives the chat in the routed tab what was put aside for it.
    pub(super) fn unstow(&mut self) {
        self.unstow_at(self.routing.unwrap_or(self.selected));
    }

    pub(super) fn unstow_at(&mut self, at: usize) {
        let (Some(owner), true) = (self.owner.clone(), at < self.tabs.len()) else {
            return;
        };
        let mut i = 0;
        while i < self.stowed.len() {
            let (s, tab) = (&self.stowed[i], &self.tabs[at]);
            let same_chat = if s.tab.stored.is_empty() {
                !s.tab.draft_key.is_empty() && s.tab.draft_key == tab.draft_key
            } else {
                tab.owns_session(&s.tab.stored) || tab.owns_session(&s.tab.lookup)
            };
            if s.owner == owner && s.tab.profile == tab.profile && same_chat {
                let work = self.stowed.remove(i).tab;
                self.tabs[at].take_work(work);
            } else {
                i += 1;
            }
        }
    }

    /// Whether [`Self::open_stowed_chats`] has something to do.
    pub fn has_stowed_chats(&self) -> bool {
        let here = |s: &Stowed| {
            let agent = &s.tab.profile;
            Some(&s.owner) == self.owner.as_ref()
                && s.tab.stored.is_empty()
                && (agent == self.profile() || self.agent_available(agent))
        };
        self.phase == Phase::Online && self.stowed.iter().any(here)
    }

    /// Opens the new chats put aside for this gateway, behind the open tabs. Call it when the
    /// gateway is online and its saved tabs are back.
    pub fn open_stowed_chats(&mut self) -> bool {
        if !self.has_stowed_chats() {
            return false;
        }
        let Some(owner) = self.owner.clone() else {
            return false;
        };
        for index in 0..self.tabs.len() {
            if self.tabs[index].chat.stored.is_empty() {
                self.unstow_at(index);
            }
        }
        let front = self.view_id;
        let mut opened = false;
        while let Some(i) = self.stowed.iter().position(|s| {
            let here = s.tab.profile == self.profile() || self.agent_available(&s.tab.profile);
            s.owner == owner && s.tab.stored.is_empty() && here
        }) {
            let agent = self.stowed[i].tab.profile.clone();
            let unused = self.tabs.iter().position(|t| {
                let new = !t.asleep && t.chat.stored.is_empty() && t.chat.id.is_empty();
                t.profile == agent && new && !t.has_draft() && t.creating.is_none()
            });
            let index = match unused {
                Some(index) => index,
                None if agent == self.profile() => {
                    self.new_tab();
                    self.selected
                }
                None if self.new_agent_tab(&agent) => self.selected,
                None => break,
            };
            let work = self.stowed.remove(i).tab;
            self.tabs[index].take_new_chat(work);
            opened = true;
        }
        if let Some(index) = self.index_of(front) {
            self.select_silent(index);
        }
        opened
    }
}

impl Tab {
    /// The words that belong in the box, also while a waiting message is edited in it.
    pub fn box_text(&self) -> &str {
        let editing = self.queue.editing.as_ref();
        editing.map_or(&self.draft, |e| &e.prior_draft)
    }

    fn take_new_chat(&mut self, mut work: ClosedTab) {
        self.draft_key = std::mem::take(&mut work.draft_key);
        self.draft_directory = work.draft_directory.take();
        self.chat.model = std::mem::take(&mut work.model);
        self.chat.effort = work.effort.take();
        self.take_work(work);
    }

    /// Puts work back next to what the user wrote meanwhile.
    fn take_work(&mut self, mut work: ClosedTab) {
        let files = work.files.take_local();
        let reply = work.files.take_pending_reply();
        let busy = !self.draft.is_empty() || self.files.any() || self.queue.editing.is_some();
        let draft = if !busy {
            self.draft = work.draft;
            self.files.set_local(files);
            self.files.set_pending_reply(reply);
            DraftMerge::Keep
        } else if work.draft.contains(self.draft.trim()) && !self.files.any() {
            self.draft = work.draft;
            self.files.set_local(files);
            if self.files.pending_reply().is_none() {
                self.files.set_pending_reply(reply);
            }
            if self.queue.editing.is_none() {
                DraftMerge::Keep
            } else {
                DraftMerge::Drop
            }
        } else if !files.is_empty() || !self.draft.contains(work.draft.trim()) {
            self.recover_for_merge(work.draft, files, reply)
        } else {
            // Otherwise the box already has these words, with newer ones.
            DraftMerge::Drop
        };
        if let Some(issue) = work.files.swap_issue(None) {
            self.files.swap_issue(Some(issue));
        }
        self.add_unsent_with(work.unsent, draft);
    }
}

impl ClosedTab {
    /// The words of `item` in the list, if they came from the box and belong to no message yet.
    fn moved_box(&mut self, item: &Unconfirmed) -> Option<&mut FailedQueuedSubmission> {
        let kept = self.unsent.kept.items.iter();
        let taken = kept.filter(|k| k.text.trim() == item.text.trim()).count();
        let mut failed = self.unsent.failed.iter_mut();
        failed
            .by_ref()
            .filter(|f| !item.submission.is_empty() && item.is_in(&f.text))
            .nth(taken)
    }

    /// Takes over the work of another tab of the same chat.
    fn absorb(&mut self, mut other: Self) {
        self.by_user &= other.by_user;
        let (files, reply) = (other.files.take_local(), other.files.take_pending_reply());
        let known = self.draft.contains(other.draft.trim()) && files.is_empty();
        let draft = if other.draft.contains(self.draft.trim()) && !self.files.any() {
            self.draft = other.draft;
            self.files.set_local(files);
            self.files.set_pending_reply(reply);
            DraftMerge::Keep
        } else if !known {
            let at = self.unsent.failed.len();
            self.unsent.failed.push(FailedQueuedSubmission {
                text: other.draft,
                attachments: files,
                reply_to: reply,
            });
            DraftMerge::HeldAt(at)
        } else {
            DraftMerge::Drop
        };
        let offset = self.unsent.failed.len();
        self.unsent.failed.extend(other.unsent.failed);
        self.unsent
            .kept
            .merge_from(other.unsent.kept, offset, draft);
        self.unsent.kept.sync_failed_len(self.unsent.failed.len());
        self.unsent.waiting.extend(other.unsent.waiting);
        self.unsent
            .unconfirmed_steers
            .extend(other.unsent.unconfirmed_steers);
    }

    /// Adds a message read from disk.
    fn take_saved(&mut self, loaded: Loaded) {
        let Loaded {
            message: m,
            files,
            missing,
        } = loaded;
        if let Some(name) = missing {
            self.files.swap_issue(Some(format!(
                "{name} is no longer attached to your unsent message. Attach it again."
            )));
        }
        if m.boxed {
            // The file of drafts may have newer words for the same box. Both stay.
            if m.text.contains(self.draft.trim()) {
                self.draft = m.text;
                self.files.set_local(files);
                self.files.set_pending_reply(m.reply_to);
            } else if !files.is_empty() || !self.draft.contains(m.text.trim()) {
                self.unsent.failed.push(FailedQueuedSubmission {
                    text: m.text,
                    attachments: files,
                    reply_to: m.reply_to,
                });
            }
            return;
        }
        if m.waiting {
            self.unsent.waiting.push(QueuedPrompt {
                id: m.id,
                text: m.text,
                attachments: files,
                expanded: false,
                reply_to: m.reply_to,
            });
            return;
        }
        let mut item = Unconfirmed {
            submission: m.submission,
            text: m.text.clone(),
            files: file_ids(&files),
            source: m.source,
        };
        // The box was saved with the same words: they get their id back, not a second copy.
        if item.is_in(&self.draft) {
            if self.files.items().is_empty() {
                self.files.set_local(files);
                self.files.set_pending_reply(m.reply_to);
            } else {
                item.files = file_ids(self.files.items());
            }
        } else if let Some(f) = self.moved_box(&item) {
            if f.attachments.is_empty() {
                (f.attachments, f.reply_to) = (files, m.reply_to);
            } else {
                item.files = file_ids(&f.attachments);
            }
        } else {
            self.unsent.failed.push(FailedQueuedSubmission {
                text: m.text,
                attachments: files,
                reply_to: m.reply_to,
            });
        }
        if !item.submission.is_empty() {
            self.unsent.kept.items.push(item);
        }
    }
}

#[cfg(test)]
#[path = "unsent_tests.rs"]
mod tests;
