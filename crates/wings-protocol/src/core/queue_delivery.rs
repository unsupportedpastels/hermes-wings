//! The one rule for messages whose answer never came. Such a message may have arrived: it is never
//! called failed, its text is kept, and sending that text again uses the same id, so the gateway
//! runs it once. When the chat turns out to hold it, the kept copy goes away.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::canonical::CanonicalRpc;
use crate::core::attachments::{self, Local};
use crate::core::chat::array;
use crate::core::slash_exec::SlashExec;
use crate::core::slash_exec_app::AppOp;
use crate::core::{Action, Client, Pending, ReplyTo, Tab, history};

/// Shown with the kept text (Desktop `use-quick-entry-bridge.ts`, `delivery-unknown`).
pub const DELIVERY_UNCONFIRMED_ERROR: &str =
    "Delivery unconfirmed. Check the chat before sending again.";
/// Kept identities per chat.
const MAX_KEPT: usize = 32;
const UNKNOWN: &str = "outcome unknown";

/// Whether a failed send may still have arrived.
pub fn is_unconfirmed(message: &str) -> bool {
    message.ends_with(UNKNOWN)
}

/// Marks a gateway error that does not prove a send was refused. As on Desktop
/// (`reportUncertainDelivery`), only a refusal code, a busy chat or a missing chat proves it.
pub(crate) fn mark_unproven(text: &mut String, error: &Value) {
    let refused = match error["code"].as_i64() {
        Some(4000..=4999) => error["data"]["reason"] != "SESSION_OWNER_UNCONFIRMED",
        // The request itself was refused before anything read it.
        Some(-32700 | -32602..=-32600) => true,
        _ => {
            let lower = text.to_ascii_lowercase();
            ["session busy", "session_busy", "session not found"]
                .iter()
                .any(|t| lower.contains(t))
                || error["data"]["admitted"] == false
                || error["data"]["reason"] == "runtime_draining"
        }
    };
    if !refused {
        text.push_str("; ");
        text.push_str(UNKNOWN);
    }
}

/// What became of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Waiting,
    Sent,
    /// It did not go out, and its text is back in the chat.
    Failed,
    /// It may have arrived. Its text is back in the chat too.
    Unconfirmed,
}

/// How many messages of a chat came back, and how many of those may have arrived.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    returned: u64,
    unconfirmed: u64,
}

#[derive(Default)]
pub struct Kept {
    pub(in crate::core) opening: HashMap<String, String>,
    pub(in crate::core) items: Vec<Unconfirmed>,
    marks: Marks,
    // In-memory only. Same words can belong to several submissions, and the
    // interrupted draft moves behind the editor, the send gate, or the held
    // list without changing owner.
    recovered: HashMap<String, Recovery>,
    local_retries: local_retry::LocalRetries,
    tracked_failed_len: usize,
    pending_return: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::core) enum DraftMerge {
    Keep,
    HeldAt(usize),
    Drop,
}

enum Recovery {
    Draft(Option<ReplyTo>),
    Held(usize),
    GateHeld {
        id: String,
        reply: Option<ReplyTo>,
    },
    Sending {
        gate_id: String,
        reply: Option<ReplyTo>,
    },
    Replaced,
}

#[path = "queue_local_retry.rs"]
mod local_retry;

impl Kept {
    /// The same words have one entry without an id at most (they were added to a running answer),
    /// and none next to one with an id: that id has to be found when they are sent again.
    pub(in crate::core) fn add(&mut self, item: Unconfirmed) {
        let same = |u: &Unconfirmed| u.text.trim() == item.text.trim() && u.files == item.files;
        if item.submission.is_empty() {
            if self.items.iter().any(same) {
                return;
            }
        } else {
            self.items.retain(|u| !same(u) || !u.submission.is_empty());
        }
        if self.items.len() >= MAX_KEPT {
            let old = self.items.remove(0);
            self.recovered.remove(&old.submission);
        }
        self.items.push(item);
    }

    pub(in crate::core) fn forget_draft(&mut self) {
        for place in self.recovered.values_mut() {
            if matches!(place, Recovery::Draft(_)) {
                *place = Recovery::Replaced;
            }
        }
    }

    fn find_matching_sid(
        &self,
        text: &str,
        files: &[u64],
        pred: impl Fn(&Recovery) -> bool,
    ) -> Option<String> {
        self.items
            .iter()
            .find(|u| {
                !u.submission.is_empty()
                    && u.text == text
                    && u.files == files
                    && self.recovered.get(&u.submission).is_some_and(&pred)
            })
            .map(|u| u.submission.clone())
    }

    pub(super) fn replace_draft_quote(
        &mut self,
        text: &str,
        files: &[Local],
        before: Option<&ReplyTo>,
        after: Option<&ReplyTo>,
    ) {
        let owns = |r: &Recovery| matches!(r, Recovery::Draft(q) if q.as_ref() == before);
        let sid = self.find_matching_sid(text, &file_ids(files), owns);
        self.forget_draft();
        if let Some(sid) = sid {
            self.recovered.insert(sid, Recovery::Draft(after.cloned()));
        }
    }

    pub(in crate::core) fn park_draft_for_gate(
        &mut self,
        gate_id: &str,
        text: &str,
        files: &[u64],
        reply: Option<&ReplyTo>,
    ) {
        let matched = self.find_matching_sid(
            text,
            files,
            |r| matches!(r, Recovery::Draft(orig) if orig.as_ref() == reply),
        );
        self.forget_draft();
        if let Some(sid) = matched {
            self.recovered.insert(
                sid,
                Recovery::GateHeld {
                    id: gate_id.to_owned(),
                    reply: reply.cloned(),
                },
            );
        }
    }

    pub(in crate::core) fn begin_gate_send(&mut self, gate_id: &str) {
        for place in self.recovered.values_mut() {
            if let Recovery::GateHeld { id, reply } = place
                && id == gate_id
            {
                *place = Recovery::Sending {
                    gate_id: std::mem::take(id),
                    reply: reply.take(),
                };
            }
        }
    }

    pub(in crate::core) fn finish_gate_send(&mut self, gate_id: &str) {
        for place in self.recovered.values_mut() {
            if matches!(
                place,
                Recovery::GateHeld { id, .. } | Recovery::Sending { gate_id: id, .. }
                    if id == gate_id
            ) {
                *place = Recovery::Replaced;
            }
        }
    }

    pub(super) fn restore_gate_held(&mut self, gate_id: &str, dest: DraftMerge) {
        if dest == DraftMerge::Keep {
            self.forget_draft();
        }
        for place in self.recovered.values_mut() {
            let reply = match place {
                Recovery::GateHeld { id, reply } if id == gate_id => reply.take(),
                Recovery::Sending { gate_id: id, reply } if id == gate_id => reply.take(),
                _ => continue,
            };
            *place = match dest {
                DraftMerge::Keep => Recovery::Draft(reply),
                DraftMerge::HeldAt(at) => Recovery::Held(at),
                DraftMerge::Drop => Recovery::Replaced,
            };
        }
    }

    pub(super) fn clear_stale_sending(&mut self) {
        for place in self.recovered.values_mut() {
            if matches!(place, Recovery::Sending { .. }) {
                *place = Recovery::Replaced;
            }
        }
    }

    pub(super) fn prepend_failure_from_draft(&mut self, returned: &super::FailedQueuedSubmission) {
        let ids = file_ids(&returned.attachments);
        let matched = self.find_matching_sid(
            &returned.text,
            &ids,
            |r| matches!(r, Recovery::Draft(orig) if *orig == returned.reply_to),
        );
        for place in self.recovered.values_mut() {
            match place {
                Recovery::Held(at) => *at += 1,
                Recovery::Draft(_) => *place = Recovery::Replaced,
                _ => {}
            }
        }
        if let Some(sid) = matched {
            self.recovered.insert(sid, Recovery::Held(0));
        }
    }

    // Follow a promoted recovery into the draft, including the next edit's prior.
    pub(super) fn remove_failure(
        &mut self,
        index: usize,
        promoted: Option<&super::FailedQueuedSubmission>,
    ) {
        if promoted.is_some() {
            self.forget_draft();
        }
        for place in self.recovered.values_mut() {
            if let Recovery::Held(at) = place {
                if *at == index {
                    *place = promoted
                        .map_or(Recovery::Replaced, |f| Recovery::Draft(f.reply_to.clone()));
                } else if *at > index {
                    *at -= 1;
                }
            }
        }
    }

    pub(super) fn count_tracked_return(&mut self) {
        self.marks.returned += 1;
        self.pending_return = false;
    }

    pub(in crate::core) fn count_return(&mut self) {
        self.marks.returned += 1;
        self.pending_return = true;
    }

    pub(in crate::core) fn sync_failed_len(&mut self, len: usize) {
        self.tracked_failed_len = len;
        self.pending_return = false;
    }

    pub(super) fn take_external_return_len(&mut self) -> Option<usize> {
        std::mem::take(&mut self.pending_return).then(|| self.tracked_failed_len + 1)
    }

    pub(super) fn relocate_external_failure(
        &mut self,
        index: usize,
        failed: &super::FailedQueuedSubmission,
        still_in_box: bool,
    ) {
        if self
            .recovered
            .values()
            .any(|place| matches!(place, Recovery::Held(at) if *at == index))
        {
            return;
        }
        let ids = file_ids(&failed.attachments);
        let sending = self.find_matching_sid(
            &failed.text,
            &ids,
            |r| matches!(r, Recovery::Sending { reply, .. } if *reply == failed.reply_to),
        );
        let target = sending.or_else(|| {
            (!still_in_box)
                .then(|| {
                    self.find_matching_sid(
                        &failed.text,
                        &ids,
                        |r| matches!(r, Recovery::Draft(reply) if *reply == failed.reply_to),
                    )
                })
                .flatten()
        });
        if let Some(sid) = target {
            self.recovered.insert(sid, Recovery::Held(index));
        }
    }

    pub(in crate::core) fn merge_from(
        &mut self,
        mut other: Self,
        failed_offset: usize,
        draft: DraftMerge,
    ) {
        self.opening.extend(other.opening);
        if draft == DraftMerge::Keep {
            self.forget_draft();
        }
        for item in other.items {
            let place = (!item.submission.is_empty())
                .then(|| other.recovered.remove(&item.submission))
                .flatten()
                .map(|p| match p {
                    Recovery::Draft(reply) => match draft {
                        DraftMerge::Keep => Recovery::Draft(reply),
                        DraftMerge::HeldAt(at) => Recovery::Held(at),
                        DraftMerge::Drop => Recovery::Replaced,
                    },
                    Recovery::Held(at) => Recovery::Held(at + failed_offset),
                    Recovery::GateHeld { .. } | Recovery::Sending { .. } | Recovery::Replaced => {
                        Recovery::Replaced
                    }
                });
            let sid = place.is_some().then(|| item.submission.clone());
            self.add(item);
            if let (Some(sid), Some(place)) = (sid, place) {
                self.recovered.insert(sid, place);
            }
        }
    }
}

pub(in crate::core) struct Unconfirmed {
    /// Empty when the gateway takes no id for this kind of message.
    pub(in crate::core) submission: String,
    pub(in crate::core) text: String,
    pub(in crate::core) files: Vec<u64>,
    /// The stored message these words came from. While the chat still has it, nothing was cut.
    pub(in crate::core) source: Option<u64>,
}

pub(in crate::core) fn file_ids(files: &[Local]) -> Vec<u64> {
    files.iter().map(|f| f.id).collect()
}

pub(in crate::core) fn row_mark(row: u64) -> String {
    format!("row:{row}")
}

/// Adds the ids of the sends a stored message holds, and the mark of its own row.
pub(in crate::core) fn stored_ids(message: &Value, out: &mut HashSet<String>) {
    if message["role"] != "user" {
        return;
    }
    if let Some(row) = message["row_id"].as_u64() {
        out.insert(row_mark(row));
    }
    let Some(meta) = history::normalize::parse_display_metadata(&message["display_metadata"])
    else {
        return;
    };
    let many = array(&meta["submission_ids"]).iter();
    let ids = many.chain(std::iter::once(&meta["submission_id"]));
    out.extend(ids.filter_map(Value::as_str).map(str::to_owned));
}

impl Tab {
    fn has_unconfirmed(&self, text: &str) -> bool {
        let mut kept = self.queue.kept.items.iter();
        kept.any(|u| u.text.trim() == text.trim())
    }

    /// Whether the current composer draft matches a retained unconfirmed submission id
    /// (`resend_id` would return `Some`). Desktop `use-composer-submit.ts:569-572,894`.
    pub(in crate::core) fn has_resend_id_for_draft(&self) -> bool {
        let files = file_ids(self.files.items());
        let text = self.draft.trim();
        self.queue
            .kept
            .items
            .iter()
            .any(|u| !u.submission.is_empty() && u.text.trim() == text && u.files == files)
    }

    /// The id of the unconfirmed message `text` and `files` repeat unchanged.
    pub(in crate::core) fn resend_id(&mut self, text: &str, files: &[u64]) -> Option<String> {
        let same = |u: &Unconfirmed| u.text.trim() == text.trim() && u.files == files;
        let rank = |u: &Unconfirmed| match self.queue.kept.recovered.get(&u.submission) {
            Some(Recovery::Sending { .. }) => 0u8,
            Some(Recovery::Draft(_)) => 1,
            None => 2,
            Some(Recovery::Held(_) | Recovery::GateHeld { .. } | Recovery::Replaced) => 3,
        };
        let at = self
            .queue
            .kept
            .items
            .iter()
            .enumerate()
            .filter(|(_, u)| same(u) && !u.submission.is_empty())
            .min_by_key(|(i, u)| (rank(u), *i))
            .map(|(i, _)| i);
        let items = &mut self.queue.kept.items;
        let id = at.map(|at| items.remove(at).submission);
        // One without an id cannot be told apart from this send any more.
        items.retain(|u| !same(u) || !u.submission.is_empty());
        if let Some(id) = &id {
            self.queue.kept.recovered.remove(id);
        }
        id
    }

    fn keep_unconfirmed(
        &mut self,
        submission: String,
        text: String,
        files: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) {
        // Hidden machine text never becomes a draft.
        if !text.trim().is_empty() || !files.is_empty() {
            self.queue.kept.marks.unconfirmed += 1;
            let item = Unconfirmed {
                submission,
                text: text.clone(),
                files: file_ids(&files),
                source: None,
            };
            let index = self.queue.failed_submissions.len();
            let place = if self.recover_to_draft(text, files, reply_to.clone()) {
                self.queue.kept.forget_draft();
                Recovery::Draft(reply_to)
            } else {
                Recovery::Held(index)
            };
            if !item.submission.is_empty() {
                self.queue
                    .kept
                    .recovered
                    .insert(item.submission.clone(), place);
            }
            self.queue.kept.add(item);
            self.error = DELIVERY_UNCONFIRMED_ERROR.into();
        }
    }

    /// A prompt run again whose stored copy, row `source`, may be cut off the chat.
    pub(in crate::core) fn keep_rerun(
        &mut self,
        submission: String,
        text: String,
        files: Vec<Local>,
        source: u64,
    ) {
        self.keep_unconfirmed(submission, text, files, None);
        if let Some(last) = self.queue.kept.items.last_mut() {
            last.source = Some(source);
        }
    }

    fn drop_landed(&mut self, item: &Unconfirmed) {
        let original = match self.queue.kept.recovered.remove(&item.submission) {
            Some(Recovery::Draft(reply)) => reply,
            Some(Recovery::Held(at)) => {
                self.dismiss_failed_submission(at);
                return;
            }
            Some(Recovery::GateHeld { .. } | Recovery::Sending { .. } | Recovery::Replaced) => {
                return;
            }
            // Saved work from an earlier process has no live placement record.
            None => return self.drop_kept(&item.text, &item.files),
        };
        let same = |text: &str, files: &[Local], reply: Option<&ReplyTo>| {
            text == item.text
                && reply == original.as_ref()
                && files.iter().map(Local::id).eq(item.files.iter().copied())
        };
        if let Some(edit) = &mut self.queue.editing {
            let prior = self.queue.prior_reply.as_ref();
            if same(&edit.prior_draft, &edit.prior_files, prior) {
                edit.prior_draft.clear();
                edit.prior_files.clear();
                self.queue.prior_reply = None;
            }
        } else if same(&self.draft, self.files.items(), self.pending_reply()) {
            self.clear_returned_draft();
        }
    }

    fn clear_returned_draft(&mut self) {
        self.draft.clear();
        _ = self.files.take_local();
        _ = self.files.take_pending_reply();
        self.promote_failed_submission();
    }

    fn drop_kept(&mut self, text: &str, files: &[u64]) {
        let same = |t: &str, f: &[Local]| t.trim() == text.trim() && file_ids(f) == files;
        if self.queue.editing.is_none() && same(&self.draft, self.files.items()) {
            self.clear_returned_draft();
            return;
        }
        let failed = &self.queue.failed_submissions;
        if let Some(at) = failed.iter().position(|f| same(&f.text, &f.attachments)) {
            self.dismiss_failed_submission(at);
        }
    }

    /// The words on screen of the turn `submission` started, unless it is known to run.
    pub(in crate::core) fn sent_text(&self, submission: &str) -> &str {
        let known = !self.chat.admission.is_empty() || self.chat.stream.is_some();
        let here = self.chat.submission == submission && !known;
        let row = self.chat.active_user.filter(|_| here);
        row.and_then(|i| self.chat.rows.get(i))
            .map_or("", |r| &r.text)
    }

    /// The text of the turn `submission` started. `None` when that turn is known to run or is over.
    fn take_sent_row(&mut self, submission: &str) -> Option<String> {
        if self.chat.submission != submission
            || !self.chat.admission.is_empty()
            || self.chat.stream.is_some()
        {
            return None;
        }
        let row = self.chat.active_user.take();
        let Some(row) = row.filter(|&i| i < self.chat.rows.len()) else {
            return Some(String::new());
        };
        let text = self.chat.rows[row].text.clone();
        self.chat.remove_row(row);
        Some(text)
    }

    /// Clears the error line, unless a text that may have arrived is still offered.
    pub(in crate::core) fn reset_error(&mut self) {
        self.error.clear();
        let mut kept = self.queue.kept.items.iter();
        if kept.any(|u| self.has_back(u.text.trim())) {
            self.error = DELIVERY_UNCONFIRMED_ERROR.into();
        }
    }

    /// Whether the chat got `text` back after a send that did not go through.
    fn has_back(&self, text: &str) -> bool {
        let draft = self.draft.trim();
        let ahead = draft
            .strip_prefix(text)
            .is_some_and(|r| r.starts_with("\n\n"));
        let mut failed = self.queue.failed_submissions.iter();
        draft == text || ahead || failed.any(|f| f.text.trim() == text)
    }
}

impl Client {
    /// A `prompt.submit` that may have arrived.
    pub(in crate::core) fn submit_unconfirmed(
        &mut self,
        submission: String,
        original: Option<Box<attachments::Original>>,
    ) {
        let row = self.take_sent_row(&submission);
        self.refresh_chat();
        let Some(row) = row else {
            return;
        };
        let (text, files, reply_to) = match original {
            Some(o) if !o.text.is_empty() || !o.local.is_empty() => (o.text, o.local, o.reply_to),
            _ => (row, Vec::new(), None),
        };
        self.keep_unconfirmed(submission, text, files, reply_to);
    }

    /// A message for the gateway's queue, or a new text for one there, that may have arrived.
    pub(in crate::core) fn queued_unconfirmed(
        &mut self,
        submission: String,
        text: String,
        reply_to: Option<ReplyTo>,
    ) {
        let files = self.queue.canonical.take_retained_files(&submission);
        self.queue.canonical.drop_optimistic(&submission);
        self.refresh_chat();
        self.keep_unconfirmed(submission, text, files, reply_to);
    }

    /// A correction to the running turn that may have arrived.
    pub(in crate::core) fn steer_unconfirmed(&mut self, text: String) {
        self.refresh_chat();
        self.keep_unconfirmed(String::new(), text, Vec::new(), None);
    }

    /// Keeps the texts of sends whose answer will not be read any more.
    pub(in crate::core) fn keep_pending_sends(&mut self, view: Option<u64>) {
        let ours = |p: &Pending| {
            p.owner.is_some()
                && (view.is_none() || p.owner == view)
                && match &p.action {
                    Action::Submit(_, o) => {
                        !o.as_deref().is_some_and(attachments::Original::is_rpc)
                    }
                    Action::Steer(s) => match s.canonical.as_deref() {
                        None => true,
                        Some(rpc) => matches!(
                            rpc,
                            CanonicalRpc::SubmitQueued { .. } | CanonicalRpc::ReplaceQueued { .. }
                        ),
                    },
                    Action::RewindInterrupt(_) | Action::Resend(_) => true,
                    Action::SlashExec(SlashExec::App(op)) => matches!(**op, AppOp::Cut(_)),
                    Action::SlashExec(SlashExec::Steer(_)) => true,
                    Action::SlashExec(SlashExec::Btw(_, f) | SlashExec::Background(_, f)) => {
                        !f.is_empty()
                    }
                    _ => false,
                }
        };
        let mut ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| ours(p))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        for id in ids {
            let Some(p) = self.pending.remove(&id) else {
                continue;
            };
            if let Some(index) = p.owner.and_then(|v| self.index_of(v)) {
                self.with_tab(index, |c| c.keep_pending_send(p.action));
            }
        }
    }

    fn keep_pending_send(&mut self, action: Action) {
        match action {
            Action::RewindInterrupt(pending) => self.give_back_rewind(*pending, false),
            Action::Resend(resend) => self.resend_failed(*resend, "connection lost"),
            Action::SlashExec(SlashExec::App(op)) => {
                if let AppOp::Cut(cut) = *op {
                    self.keep_cut(&cut);
                }
            }
            Action::SlashExec(kind) => self.keep_unsent_slash(kind),
            Action::Submit(submission, original) => {
                let Some(row) = self.take_sent_row(&submission) else {
                    return;
                };
                let (text, files, reply_to) = match original {
                    Some(o) if !o.text.is_empty() || !o.local.is_empty() => {
                        (o.text, o.local, o.reply_to)
                    }
                    _ => (row, Vec::new(), None),
                };
                self.keep_unconfirmed(submission, text, files, reply_to);
            }
            Action::Steer(steer) => match steer.canonical.map(|rpc| *rpc) {
                Some(
                    CanonicalRpc::SubmitQueued {
                        submission_id,
                        text,
                        reply_to,
                        ..
                    }
                    | CanonicalRpc::ReplaceQueued {
                        submission_id,
                        text,
                        reply_to,
                        ..
                    },
                ) => {
                    let files = self.queue.canonical.take_retained_files(&submission_id);
                    self.queue.canonical.drop_optimistic(&submission_id);
                    self.keep_unconfirmed(submission_id, text, files, reply_to);
                }
                _ => {
                    if let Some(id) = steer.queued_id {
                        return self.queue.park_lost_steer(&id);
                    }
                    self.remove_optimistic_row(steer.optimistic_key);
                    self.keep_unconfirmed(String::new(), steer.text, Vec::new(), None);
                }
            },
            _ => {}
        }
    }

    /// Taken before a send, for [`Self::delivery_of`].
    pub fn delivery_marks(&self, view: u64) -> Marks {
        let tab = self.index_of(view).and_then(|i| self.tabs.get(i));
        tab.map(|t| t.queue.kept.marks).unwrap_or_default()
    }

    /// What became of `text`, sent to chat `view` after `before` was taken.
    pub fn delivery_of(&mut self, view: u64, text: &str, before: Marks) -> Delivery {
        let Some(index) = self.index_of(view) else {
            return Delivery::Unconfirmed;
        };
        let mut out = Delivery::Sent;
        self.with_tab(index, |c| {
            let asked = c.queue.held.waits(text);
            let waits = c.creating.is_some()
                || c.files.is_sending()
                || c.pending.values().any(|p| {
                    p.owner == Some(view)
                        && matches!(
                            p.action,
                            Action::Create
                                | Action::Submit(..)
                                | Action::Steer(_)
                                | Action::Attach(_)
                        )
                });
            // A plugin may have changed the words, so they cannot be looked up.
            let changed = !c.gate_open();
            let now = c.queue.kept.marks;
            out = if c.has_unconfirmed(text) || changed && now.unconfirmed > before.unconfirmed {
                Delivery::Unconfirmed
            } else if waits || asked {
                Delivery::Waiting
            } else if c.has_back(text) || changed && now.returned > before.returned {
                Delivery::Failed
            } else {
                Delivery::Sent
            };
        });
        out
    }

    /// Takes a returned `text` out of chat `view`, for a caller that shows it itself.
    pub fn take_back(&mut self, view: u64, text: &str) {
        let Some(tab) = self.index_of(view).and_then(|i| self.tabs.get_mut(i)) else {
            return;
        };
        let rest = tab.draft.trim().strip_prefix(text);
        if let Some(rest) = rest.and_then(|r| r.strip_prefix("\n\n")) {
            tab.draft = rest.to_owned();
        } else {
            tab.drop_kept(text, &[]);
        }
    }
}

#[cfg(test)]
#[path = "queue_delivery_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "queue_landed_edit_tests.rs"]
mod landed_edit;

#[cfg(test)]
#[path = "queue_receipt_move_tests.rs"]
mod receipt_move;

#[cfg(test)]
#[path = "queue_receipt_stow_tests.rs"]
mod receipt_stow;

#[cfg(test)]
#[path = "queue_quote_receipt_tests.rs"]
mod quote_receipt;
