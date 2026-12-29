//! Holds messages while plugins look at them.
//!
//! With a `composer.middleware` handler registered, every text passes the gate once before it
//! leaves this client: a send, a steer, a queued entry when it is its turn, an edit. The app
//! collects questions with [`Client::take_asks`] and answers with [`Client::answer_ask`]; it may
//! take as long as it likes. Nothing is ever sent because an answer is late or missing.
//!
//! A message from the composer waits in [`HeldSend`], outside the composer, so the next one can be
//! typed. A queued entry waits in its place in the queue.

#[path = "send_gate_text.rs"]
mod text;

use std::collections::HashMap;

use super::attachments::Local;
use super::*;
pub use text::OutsideTexts;

/// Shown when a message comes back because the plugins that had to see it are gone.
/// Same text as `bots.canonical.sendStopped`.
pub const SEND_STOPPED_ERROR: &str = "Stopped before sending. Your message is still here.";
/// Passed entries remembered per chat before forgotten ones are dropped.
const MAX_PASSED: usize = 64;

/// What the app knows about middleware.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SendGate {
    /// There is no handler: messages go straight out.
    #[default]
    Open,
    /// Plugins are still starting, so a handler may appear.
    Wait,
    /// Handlers exist and can be asked.
    Ask,
    /// Handlers existed, and the page running them cannot be brought back.
    Shut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    Message {
        idle: bool,
    },
    Steer(queue::BusyInputMode),
    /// Machine text, with the resume it belongs to.
    Hidden(Option<String>),
    /// Resends the user message `key`, edited or as it was.
    Rewind {
        key: u64,
        edited: bool,
    },
    /// Replaces the text of a turn waiting in the gateway's queue.
    Replace(String),
}

/// What handlers made of a message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Passed {
    pub text: String,
    /// Text for the agent only.
    pub note: String,
    /// Ids of the attachments to keep; `None` keeps all.
    pub files: Option<Vec<u64>>,
}

/// A handler chain's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Send(Passed),
    Cancel,
}

/// A message outside the composer, waiting for its answer.
pub struct HeldSend {
    pub id: String,
    origin: Origin,
    text: String,
    attachments: Vec<Local>,
    reply_to: Option<ReplyTo>,
    asked: Option<u64>,
    passed: Option<Passed>,
}

impl HeldSend {
    /// Text to show, or `None` for text the user did not write.
    pub fn preview(&self) -> Option<&str> {
        (!matches!(self.origin, Origin::Hidden(_))).then_some(self.text.trim())
    }
    pub fn attachment_count(&self) -> usize {
        self.attachments.len()
    }
    /// The user's own words in it, with their files and quote.
    pub(super) fn unsent(&self) -> Option<(&str, &[Local], Option<&ReplyTo>)> {
        let own = !matches!(
            self.origin,
            Origin::Hidden(_) | Origin::Rewind { edited: false, .. }
        );
        own.then_some((&self.text, &self.attachments, self.reply_to.as_ref()))
    }
}

struct Asking {
    id: String,
    seq: Option<u64>,
    steer: bool,
}

/// Per-chat gate state.
#[derive(Default)]
pub struct Held {
    pub sends: Vec<HeldSend>,
    asking: Option<Asking>,
    /// Queue entries that passed, by id, with the exact content that did.
    passed: HashMap<String, (Passed, Vec<u64>)>,
    /// Set while a passed message leaves.
    pub(super) leaving: bool,
}

impl Held {
    /// Messages still awaiting the loader or a handler, in display order.
    pub fn waiting_ids(&self) -> Vec<String> {
        self.sends
            .iter()
            .map(|s| s.id.clone())
            .chain(self.asking.iter().map(|a| a.id.clone()))
            .collect()
    }

    /// Only the first visible, unanswered message can leave. Never skip an earlier row.
    pub fn skippable(&self) -> Option<&str> {
        if let Some(head) = self.sends.first() {
            return (head.passed.is_none() && head.preview().is_some()).then_some(&head.id);
        }
        self.asking.as_ref().map(|a| a.id.as_str())
    }

    /// Whether queue entry `id` is waiting for its answer.
    pub fn is_asking(&self, id: &str) -> bool {
        self.asking.as_ref().is_some_and(|a| a.id == id)
    }
    pub(super) fn waits(&self, text: &str) -> bool {
        self.sends.iter().any(|h| h.text.trim() == text)
    }
    pub(super) fn contains(&self, id: &str) -> bool {
        self.sends.iter().any(|h| h.id == id)
    }
    pub(super) fn forget_question(&mut self, id: &str) {
        if self.is_asking(id) {
            self.asking = None;
        }
    }
    /// Marks a queue entry made from text that already passed.
    pub(super) fn mark_passed(&mut self, id: &str, text: &str, files: &[Local]) {
        let passed = Passed {
            text: text.to_owned(),
            ..Passed::default()
        };
        self.passed.insert(
            id.to_owned(),
            (passed, files.iter().map(|f| f.id).collect()),
        );
    }
}

/// One attachment as handlers see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskFile {
    pub id: u64,
    pub kind: &'static str,
    pub name: String,
}

/// A message for the handler chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub seq: u64,
    pub text: String,
    pub files: Vec<AskFile>,
}

fn ask_files(files: &[Local]) -> Vec<AskFile> {
    let file = |f: &Local| AskFile {
        id: f.id,
        kind: f.kind_str(),
        name: f.name.clone(),
    };
    files.iter().map(file).collect()
}

fn keep_files(files: &mut Vec<Local>, passed: &Passed) {
    if let Some(keep) = &passed.files {
        files.retain(|f| keep.contains(&f.id));
    }
}

impl Tab {
    /// Hands a message back to the user.
    fn return_held(&mut self, held: HeldSend) {
        if let Origin::Rewind { key, edited: true } = held.origin {
            let files = self.replays.take_ready(key);
            return self.return_edit(held.text, files);
        }
        if !matches!(
            held.origin,
            Origin::Hidden(_) | Origin::Rewind { edited: false, .. }
        ) {
            self.recover_held_send(&held.id, held.text, held.attachments, held.reply_to);
        }
    }

    /// Takes back everything that waits for plugins.
    pub(in crate::core) fn return_held_sends(&mut self) {
        for send in std::mem::take(&mut self.queue.held.sends) {
            self.return_held(send);
        }
    }

    /// Leaves an entry in the queue and stops the queue, as after repeated failures.
    fn stop_queue(&mut self, error: &str) {
        self.queue.held.asking = None;
        self.queue.parked = true;
        self.error = error.into();
    }
}

impl Client {
    pub fn send_gate(&self) -> SendGate {
        self.send_gate
    }

    pub(super) fn gate_open(&self) -> bool {
        self.send_gate == SendGate::Open || self.queue.held.leaving
    }

    /// Tells the client whether handlers exist, and moves waiting messages accordingly.
    pub fn set_send_gate(&mut self, gate: SendGate) {
        if self.send_gate == gate {
            return;
        }
        self.send_gate = gate;
        match gate {
            SendGate::Wait | SendGate::Ask => {}
            SendGate::Shut => self.lose_plugins(),
            SendGate::Open => {
                self.outside_texts.open();
                for tab in &mut self.tabs {
                    let held = &mut tab.queue.held;
                    for send in held.sends.iter_mut().filter(|s| s.asked.is_none()) {
                        send.passed.get_or_insert_with(|| Passed {
                            text: send.text.clone(),
                            ..Passed::default()
                        });
                    }
                }
                for index in 0..self.tabs.len() {
                    let asking = &mut self.tabs[index].queue.held.asking;
                    if asking.take_if(|a| a.seq.is_none()).is_some() {
                        self.with_tab(index, Self::continue_queue);
                    }
                }
            }
        }
        self.advance_sends();
    }

    /// The page running the handlers went away: whatever it was asked about comes back unsent.
    pub fn lose_plugins(&mut self) {
        let shut = self.send_gate == SendGate::Shut;
        self.outside_texts.lose(shut);
        for tab in &mut self.tabs {
            let sends = std::mem::take(&mut tab.queue.held.sends);
            let (lost, stay): (Vec<_>, Vec<_>) = sends
                .into_iter()
                .partition(|s| s.passed.is_none() && (shut || s.asked.is_some()));
            tab.queue.held.sends = stay;
            let any = !lost.is_empty();
            lost.into_iter().for_each(|held| tab.return_held(held));
            let asking = tab.queue.held.asking.as_ref();
            if asking.is_some_and(|a| shut || a.seq.is_some()) {
                tab.stop_queue(SEND_STOPPED_ERROR);
            } else if any {
                tab.error = SEND_STOPPED_ERROR.into();
            }
        }
    }

    /// Questions the handlers have not been asked yet, one message per chat at a time.
    pub fn take_asks(&mut self) -> Vec<Ask> {
        let mut asks = Vec::new();
        if self.send_gate != SendGate::Ask {
            return asks;
        }
        let next = &mut self.next_ask;
        let mut number = || {
            *next += 1;
            *next
        };
        asks.extend(self.outside_texts.ask(&mut number));
        for tab in &mut self.tabs {
            let queue = &mut tab.queue;
            if let Some(head) = queue.held.sends.first_mut()
                && head.asked.is_none()
                && head.passed.is_none()
            {
                let seq = number();
                head.asked = Some(seq);
                asks.push(Ask {
                    seq,
                    text: head.text.clone(),
                    files: ask_files(&head.attachments),
                });
            }
            let Some(asking) = queue.held.asking.as_mut().filter(|a| a.seq.is_none()) else {
                continue;
            };
            let Some(entry) = queue.entries.iter().find(|e| e.id == asking.id) else {
                queue.held.asking = None;
                continue;
            };
            let seq = number();
            asking.seq = Some(seq);
            asks.push(Ask {
                seq,
                text: entry.text.clone(),
                files: ask_files(&entry.attachments),
            });
        }
        asks
    }

    /// Whether any chat has a message waiting.
    pub fn has_waiting(&self) -> bool {
        let waiting = |t: &Tab| !t.queue.held.sends.is_empty() || t.queue.held.asking.is_some();
        self.outside_texts.any() || self.tabs.iter().any(waiting)
    }

    /// Whether [`Client::take_asks`] would return anything.
    pub fn has_asks(&self) -> bool {
        self.send_gate == SendGate::Ask
            && (self.outside_texts.any_unasked()
                || self.tabs.iter().any(|t| {
                    let held = &t.queue.held;
                    let head = held.sends.first();
                    head.is_some_and(|h| h.asked.is_none() && h.passed.is_none())
                        || held.asking.as_ref().is_some_and(|a| a.seq.is_none())
                }))
    }

    /// Takes the handlers' answer. Unknown, repeated and cancelled questions are ignored.
    pub fn answer_ask(&mut self, seq: u64, answer: Answer) {
        let verdict = match &answer {
            Answer::Send(passed) => Some(passed.text.clone()),
            Answer::Cancel => None,
        };
        if self.outside_texts.answer(seq, verdict) {
            return;
        }
        for index in 0..self.tabs.len() {
            let held = &mut self.tabs[index].queue.held;
            if let Some(at) = held.sends.iter().position(|s| s.asked == Some(seq)) {
                let send = &mut held.sends[at];
                match answer {
                    Answer::Send(passed) => send.passed = Some(passed),
                    // As on Desktop, a turn that already happened is repeated regardless.
                    Answer::Cancel if send.origin.repeats() => {
                        send.passed = Some(Passed {
                            text: send.text.clone(),
                            ..Passed::default()
                        });
                    }
                    Answer::Cancel => {
                        let send = held.sends.remove(at);
                        self.tabs[index].return_held(send);
                    }
                }
                self.advance_sends();
                return;
            }
            if held.asking.as_ref().is_some_and(|a| a.seq == Some(seq)) {
                return self.with_tab(index, |c| c.answer_entry(answer));
            }
        }
    }

    fn answer_entry(&mut self, answer: Answer) {
        let Some(asking) = self.queue.held.asking.take() else {
            return;
        };
        let Answer::Send(passed) = answer else {
            return self.stop_queue(queue::QUEUE_STUCK_ERROR);
        };
        let Some(entry) = self.queue.entries.iter_mut().find(|e| e.id == asking.id) else {
            return;
        };
        entry.text.clone_from(&passed.text);
        keep_files(&mut entry.attachments, &passed);
        let files = entry.attachments.iter().map(|f| f.id).collect();
        if entry.text.trim().is_empty() && entry.attachments.is_empty() {
            return self.stop_queue(queue::QUEUE_STUCK_ERROR);
        }
        let queue = &mut self.queue;
        if queue.held.passed.len() >= MAX_PASSED {
            let entries = &queue.entries;
            let known = |id: &String| entries.iter().any(|e| e.id == *id);
            queue.held.passed.retain(|id, _| known(id));
        }
        queue.held.passed.insert(asking.id.clone(), (passed, files));
        if asking.steer && self.chat.busy && self.steer_queued_now(&asking.id) {
            return;
        }
        self.continue_queue();
    }

    fn continue_queue(&mut self) {
        self.flush_ready_local_queue_to_canonical();
        if !self.queue.parked && !self.chat.busy {
            self.drain_next_queued();
        }
    }

    /// Whether queue entry `id` may leave now. Otherwise it starts waiting for its answer.
    pub(super) fn entry_passes(&mut self, id: &str, steer: bool) -> bool {
        let Some(entry) = self.queue.entries.iter().find(|e| e.id == id) else {
            return false;
        };
        let content = (entry.text.clone(), entry.attachments.iter().map(|f| f.id));
        let same = |(p, files): &&(Passed, Vec<u64>)| {
            p.text == content.0 && files.iter().copied().eq(content.1.clone())
        };
        if let Some((passed, _)) = self.queue.held.passed.get(id).filter(same) {
            let (text, note) = (passed.text.clone(), passed.note.clone());
            self.stage_agent_note(&text, note);
            return true;
        }
        match self.send_gate {
            // An entry whose question is open keeps waiting even if the handler was just removed.
            SendGate::Open => return !self.queue.held.is_asking(id),
            SendGate::Shut => self.stop_queue(SEND_STOPPED_ERROR),
            SendGate::Wait | SendGate::Ask => match &mut self.queue.held.asking {
                Some(asking) if asking.id == id => asking.steer |= steer,
                Some(_) => {}
                None => {
                    self.queue.held.asking = Some(Asking {
                        id: id.to_owned(),
                        seq: None,
                        steer,
                    });
                }
            },
        }
        false
    }

    /// Moves the draft out of the composer to wait. `None` means the caller sends it itself.
    pub(super) fn hold_message(&mut self) -> Option<bool> {
        let direct = self.queue.active_send.is_none();
        if self.gate_open() || !direct || !self.sendable() {
            return None;
        }
        let slash = queue::should_run_slash_command(None, &self.draft);
        if slash && self.files.any() && !slash_exec::allows_slash_attachments(&self.draft) {
            return None;
        }
        if !slash
            && ((self.chat.busy && (self.draft_cannot_steer() || self.queues_when_busy()))
                || !self.can_send_or_steer())
        {
            return None;
        }
        Some(self.hold_draft(Origin::Message {
            idle: !self.chat.busy,
        }))
    }

    /// Whether a draft sent mid-turn has to wait in the queue.
    pub(super) fn draft_cannot_steer(&self) -> bool {
        !self.chat.questions.is_empty()
            || self.secret_waiting
            || !self.files.items().is_empty()
            || self.chat.id.is_empty()
            || self.files.pending_reply().is_some()
    }

    fn queues_when_busy(&self) -> bool {
        matches!(
            self.busy_input_mode,
            None | Some(queue::BusyInputMode::Queue)
        )
    }

    fn can_send_or_steer(&self) -> bool {
        self.chat.busy || self.idle()
    }

    pub(super) fn hold_steer(&mut self, mode: queue::BusyInputMode) -> Option<bool> {
        (!self.gate_open()).then(|| self.hold_draft(Origin::Steer(mode)))
    }

    fn hold_draft(&mut self, origin: Origin) -> bool {
        if self.send_gate == SendGate::Shut {
            self.error = SEND_STOPPED_ERROR.into();
            return false;
        }
        self.error.clear();
        self.reset_slash();
        let (text, files) = (std::mem::take(&mut self.draft), self.files.take_local());
        let reply_to = self.files.take_pending_reply();
        self.push_held(origin, text, files, reply_to);
        let queue = &mut self.queue;
        if let Some(held) = queue.held.sends.last() {
            let ids = queue::delivery::file_ids(&held.attachments);
            queue
                .kept
                .park_draft_for_gate(&held.id, &held.text, &ids, held.reply_to.as_ref());
        }
        self.promote_if_sent(true)
    }

    fn push_held(
        &mut self,
        origin: Origin,
        text: String,
        attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) {
        self.queue.held.sends.push(HeldSend {
            id: uuid(),
            origin,
            text,
            attachments,
            reply_to,
            asked: None,
            passed: None,
        });
    }

    /// Holds text that does not come from the composer. `None` means the caller goes ahead.
    fn hold_text(&mut self, origin: Origin, text: &str) -> Option<bool> {
        if self.gate_open() {
            return None;
        }
        if self.send_gate == SendGate::Shut {
            self.error = SEND_STOPPED_ERROR.into();
            return Some(false);
        }
        self.push_held(origin, text.to_owned(), Vec::new(), None);
        Some(true)
    }

    pub(super) fn hold_hidden(&mut self, text: &str, goal_resume: Option<&str>) -> Option<bool> {
        self.hold_text(Origin::Hidden(goal_resume.map(str::to_owned)), text)
    }

    /// Starts a rewind to user message `index`, or holds it. An edit the gate refuses goes back
    /// to the composer.
    pub(super) fn gated_rewind(&mut self, index: usize, text: String, verb: &'static str) {
        let Some(key) = self.chat.rows.get(index).map(|r| r.key) else {
            return;
        };
        let edited = verb == "edit";
        match self.hold_text(Origin::Rewind { key, edited }, &text) {
            None => self.start_rewind(index, text, verb),
            Some(false) if edited => {
                let files = self.replays.take_ready(key);
                self.return_edit(text, files);
            }
            Some(_) => {}
        }
    }

    /// Holds a new text for gateway queue row `admission_id`.
    pub(super) fn hold_replace(
        &mut self,
        admission_id: &str,
        text: &str,
        files: &[Local],
        reply_to: Option<&ReplyTo>,
    ) -> Option<bool> {
        let held = self.hold_text(Origin::Replace(admission_id.to_owned()), text)?;
        if held && let Some(last) = self.queue.held.sends.last_mut() {
            (last.attachments, last.reply_to) = (files.to_vec(), reply_to.cloned());
        }
        Some(held)
    }

    /// Explicit permission for just this waiting row in this view. Forget the question before
    /// releasing it, so neither a late handler answer nor another click can repeat the send.
    pub fn send_without_plugins(&mut self, view: u64, id: &str) {
        let Some(index) = self.index_of(view) else {
            return;
        };
        let tab = &mut self.tabs[index];
        let held = &mut tab.queue.held;
        if held.skippable() != Some(id) {
            return;
        }
        if let Some(send) = held.sends.first_mut() {
            send.asked = None;
            send.passed = Some(Passed {
                text: send.text.clone(),
                ..Passed::default()
            });
            self.advance_sends();
        } else if held.is_asking(id)
            && let Some(entry) = tab.queue.entries.iter().find(|e| e.id == id)
        {
            let text = entry.text.clone();
            self.with_tab(index, |c| {
                c.answer_entry(Answer::Send(Passed {
                    text,
                    ..Passed::default()
                }))
            });
        }
    }

    /// Takes a waiting message back. It returns to the composer exactly as it was, or next to a
    /// newer draft. A late answer for it is ignored.
    pub fn cancel_send(&mut self, id: &str) -> bool {
        let held = &mut self.queue.held;
        if let Some(at) = held.sends.iter().position(|s| s.id == id) {
            let send = held.sends.remove(at);
            self.return_held(send);
            self.advance_sends();
            return true;
        }
        if !held.is_asking(id) {
            return false;
        }
        held.asking = None;
        if let Some(at) = self.queue.entries.iter().position(|e| e.id == id) {
            let entry = self.queue.entries.remove(at);
            self.recover_failed_queue_submission(entry.text, entry.attachments, entry.reply_to);
        }
        true
    }

    /// Sends passed messages whose chat can take them. Order within a chat is kept.
    /// Returns whether one was sent or came back.
    pub fn advance_sends(&mut self) -> bool {
        let mut moved = false;
        let views: Vec<u64> = self.tabs.iter().map(|t| t.view_id).collect();
        for view in views {
            while let Some(index) = self.index_of(view) {
                let tab = &self.tabs[index];
                let passed = tab
                    .queue
                    .held
                    .sends
                    .first()
                    .is_some_and(|h| h.passed.is_some());
                let busy_files = tab.files.reading() || tab.files.is_sending();
                if !passed || tab.creating.is_some() || busy_files {
                    break;
                }
                let before = tab.queue.held.sends.len();
                self.with_tab(index, Self::release_held);
                let left = self
                    .index_of(view)
                    .map(|i| self.tabs[i].queue.held.sends.len());
                moved |= left != Some(before);
                if left.is_none_or(|left| left >= before) {
                    break;
                }
            }
        }
        moved
    }

    fn release_held(&mut self) {
        let online = self.phase == Phase::Online && !self.retry;
        if online && self.opening() {
            return;
        }
        let mut held = self.queue.held.sends.remove(0);
        let Some(passed) = held.passed.take() else {
            return;
        };
        if !online {
            return self.return_held(held);
        }
        let mut files = held.attachments.clone();
        keep_files(&mut files, &passed);
        if passed.text.trim().is_empty() && files.is_empty() {
            return self.return_held(held);
        }
        self.queue.held.leaving = true;
        self.queue.kept.begin_gate_send(&held.id);
        let view = self.view_id;
        let sent = self.send_passed(&held, &passed, files);
        if let Some(index) = self.index_of(view) {
            let tab = &mut self.tabs[index];
            tab.queue.held.leaving = false;
            if !sent {
                tab.return_held(held);
            } else if tab.creating.is_none() && !tab.files.is_sending() {
                tab.queue.kept.finish_gate_send(&held.id);
            }
        }
    }

    fn send_passed(&mut self, held: &HeldSend, passed: &Passed, files: Vec<Local>) -> bool {
        let (text, note) = (passed.text.clone(), passed.note.clone());
        match &held.origin {
            Origin::Message { .. } | Origin::Steer(_) => {
                self.stage_agent_note(&text, note);
                self.send_beside_draft(held, text, files)
            }
            Origin::Hidden(goal_resume) => {
                self.submit_hidden_resuming(text, goal_resume.clone());
                true
            }
            Origin::Rewind { key, edited } => {
                let Some(index) = self.chat.rows.iter().position(|r| r.key == *key) else {
                    return false;
                };
                // A repeated turn keeps the words that are in the chat; plugins only add a note.
                let (text, verb) = if *edited {
                    (text, "edit")
                } else {
                    (held.text.clone(), "regenerate")
                };
                if text == passed.text {
                    self.stage_agent_note(&text, note);
                }
                self.start_rewind(index, text, verb);
                true
            }
            Origin::Replace(id) => {
                self.stage_agent_note(&text, note);
                self.replace_queued_admission(id, text, files, held.reply_to.clone())
            }
        }
    }

    /// Sends `text` while whatever the user is writing now stays in the composer.
    fn send_beside_draft(&mut self, held: &HeldSend, text: String, files: Vec<Local>) -> bool {
        let view = self.view_id;
        let draft = std::mem::replace(&mut self.draft, text);
        let own_files = self.files.take_local();
        let own_reply = self.files.replace_pending_reply(held.reply_to.clone());
        let issue = self.files.swap_issue(None);
        let editing = self.queue.editing.take();
        self.files.set_local(files);
        let sent = match &held.origin {
            // Two idle sends can pass together, before the first chat's busy preference
            // arrives. The second is a follow-up, never a request to interrupt the first.
            Origin::Message { idle: true }
                if self.chat.busy && !queue::should_run_slash_command(None, &self.draft) =>
            {
                self.queue_current_draft()
            }
            Origin::Steer(mode) if self.chat.busy => self.steer_draft(*mode),
            _ => self.send_checked(),
        };
        let Some(index) = self.index_of(view) else {
            return sent;
        };
        let tab = &mut self.tabs[index];
        let on_the_way = tab.creating.is_some() || tab.files.is_sending();
        tab.draft = draft;
        if on_the_way {
            tab.queue.stashed_draft_files = own_files;
        } else {
            tab.files.set_local(own_files);
        }
        tab.files.swap_issue(issue);
        tab.restore_editor_after_send(editing, own_reply);
        sent
    }
}

impl Origin {
    fn repeats(&self) -> bool {
        matches!(self, Self::Rewind { edited: false, .. })
    }
}

#[cfg(test)]
#[path = "send_gate_tests.rs"]
mod tests;
