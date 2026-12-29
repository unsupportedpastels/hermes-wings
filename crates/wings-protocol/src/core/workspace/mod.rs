//! A workspace shares its view allocator across independent profile connections.
mod archive_park;
mod guard;
mod invariant;
mod open;
use super::*;
use std::ops::{Deref, DerefMut};
pub(in crate::core) struct Pending {
    pub(in crate::core) owner: Option<u64>,
    pub(in crate::core) action: Action,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkspaceMode {
    #[default]
    Sessions,
    Bots,
}
pub(in crate::core) struct ClosedTab {
    workspace_mode: WorkspaceMode,
    bot_root: Option<String>,
    pub(in crate::core) slot: u64,
    parked: bool,
    pub(in crate::core) view: u64,
    /// The tab that followed it.
    pub(in crate::core) before: Option<u64>,
    /// The user closed it: the text of a new chat is then not brought back after a restart.
    pub(in crate::core) by_user: bool,
    pub(in crate::core) draft_directory: Option<ProjectDirectory>,
    pub(in crate::core) lookup: String,
    pub(in crate::core) stored: String,
    pub(in crate::core) draft: String,
    // The unsaved chat's own draft key (Desktop `__new__:<uuid>`), kept across close/reopen.
    pub(in crate::core) draft_key: String,
    pub(in crate::core) profile: String,
    pub(in crate::core) files: attachments::Files,
    pub(in crate::core) unsent: queue::Unsent,
    pub(in crate::core) model: Model,
    pub(in crate::core) effort: Option<&'static str>,
}
/// Capture this when rendering an action. A stale click must not approve a
/// different request, even if the same tab is still at the same position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub(in crate::core) view: u64,
    pub(in crate::core) binding: u64,
    pub(in crate::core) id: Value,
    generation: Option<u64>,
    pub(in crate::core) approval: bool,
}
#[derive(Default)]
pub struct Tab {
    pub(in crate::core) pane_revision: u64,
    pub(in crate::core) slot: u64,
    pub profile: String,
    // A picker may name the physical tip, while resume returns its canonical owner.
    pub(in crate::core) lookup: String,
    // A picker read issued before this watermark cannot undo a live rename.
    pub(in crate::core) title_after: u64,
    pub(in crate::core) process_list_after: u64,
    pub(in crate::core) process_list: super::status_stack::ProcessListState,
    pub view_id: u64,
    pub binding: u64,
    pub chat: Chat,
    pub(in crate::core) last_compact: Option<compact::Attempt>,
    pub history: history::History,
    pub draft: String,
    /// This unsaved chat's own draft key, minted on first save (Desktop
    /// store/composer.ts:278-298 `__new__:<uuid>`). Empty until then.
    pub draft_key: String,
    /// Set when `session.create` gives this chat its stored id: the next sync
    /// moves the `__new__` draft to the session key (Desktop
    /// `adoptNewSessionDraft`, store/composer.ts:654-667).
    pub adopt_draft: bool,
    pub draft_directory: Option<ProjectDirectory>,
    pub(in crate::core) retired_replay: bool,
    pub(in crate::core) missing: super::gone_chat::Missing,
    pub restored_draft: Option<super::gone_chat::RestoredDraft>,
    /// Gone chat id kept until the app checks `DraftStore` if the box was empty on transition.
    pub gone_from: Option<String>,
    pub files: attachments::Files,
    pub busy_input_mode: Option<queue::BusyInputMode>,
    pub voice_lines: crate::voice_live::captions::Kept,
    pub queue: queue::Queue,
    pub input_history: input_history::InputHistory,
    pub slash: slash::Menu,
    pub mentions: mentions::MentionMenu,
    // A fresh draft may arm only its own create. Neither field is persisted.
    pub(in crate::core) yolo_arm: Option<slash_exec::YoloOwner>,
    pub(in crate::core) yolo_wait: Option<u64>,
    pub creating: Option<String>,
    pub creating_slash: Option<String>,
    pub error: String,
    pub bot_notice: Option<(String, String)>,
    pub model_switch: model_switch::ModelSwitch,
    pub snoozed: Option<Value>,
    pub unread: bool,
    pub retry: bool,
    pub model_picker: bool,
    pub palette_picker: bool,
    pub session_picker: bool,
    pub workspace_mode: WorkspaceMode,
    /// `/journey` asked the workspace to open the Star Map page.
    pub starmap_open: bool,
    pub replays: resend::Replays,
    pub bot_root: Option<String>,
    pub teammate_waits: Vec<teammate_waits::TeammateDelivery>,
    pub teammate_waits_stale: bool,
    pub teammate_waits_unsupported: bool,
    pub runstate_dirty: bool,
    /// This chat waits on a password, secret or vault prompt (core/secret_prompts.rs).
    pub secret_waiting: bool,
    /// The messages a rewind took off the screen, with its submission, for when it did not happen.
    pub(in crate::core) rewound: (String, Vec<Row>),
    /// Texts the chat turned out to hold, until the app removed them from the file of drafts.
    pub(in crate::core) landed: Vec<String>,
    pub(in crate::core) stop_click: Option<pending_stop::StopClick>,
    /// The last branch request, kept until its answer comes.
    pub(in crate::core) branch_try: Option<Value>,
    pub(in crate::core) asleep: bool,
    /// Came back after a restart and has not answered yet.
    pub(in crate::core) restored: bool,
    /// True after `session.updated { archived: true }` parked this tab's subscription.
    pub(in crate::core) archived_parked: bool,
    /// Deferred Bot Chat refresh queued while the tab was busy/protected; `Some(tip)` stores an
    /// updated canonical tip (empty means refresh the current `chat.stored`).
    pub(in crate::core) bot_refresh_deferred: Option<String>,
}
impl Tab {
    pub fn new(view_id: u64) -> Self {
        Self {
            profile: "default".into(),
            view_id,
            ..Default::default()
        }
    }
    /// The key this composer's draft is saved under. A stored chat uses its
    /// session (Desktop `draftKey(scope)`, store/composer.ts:310); an unsaved
    /// chat gets its own `__new__:<uuid>` key for its lifetime (store/composer.ts:278-298),
    /// so two new chats never share, overwrite or delete one another's draft.
    pub fn own_draft_key(&mut self) -> String {
        if !self.chat.stored.is_empty() {
            return format!("{}:{}", self.profile, self.chat.stored);
        }
        if self.draft_key.is_empty() {
            self.draft_key = format!("{}:__new__:{}", self.profile, uuid::Uuid::new_v4());
        }
        self.draft_key.clone()
    }
    pub fn owns_session(&self, id: &str) -> bool {
        !id.is_empty()
            && (self.bot_root.as_deref() == Some(id)
                || self.lookup == id
                || self.chat.stored == id
                || self.chat.id == id)
    }
    #[cfg(test)]
    pub fn set_lookup_for_test(&mut self, lookup: &str) {
        self.lookup = lookup.into();
    }
    pub fn rows(&self) -> &[Row] {
        &self.chat.rows
    }
    pub fn question(&self) -> Option<&Question> {
        self.chat.questions.front()
    }
    pub fn decision(&self) -> Option<Decision> {
        let q = self.question()?;
        Some(self.decision_for(q))
    }
    pub fn decision_for(&self, q: &Question) -> Decision {
        Decision {
            view: self.view_id,
            binding: self.binding,
            id: q.id.clone(),
            generation: q.generation,
            approval: q.approval,
        }
    }
    pub fn clarify_card(&self) -> Option<ClarifyCard> {
        let q = self.chat.questions.front().filter(|q| !q.approval)?;
        let decision = self.decision_for(q);
        let is_canonical_single = q.generation.is_some() && !q.data["questions"].is_array();
        let questions = if is_canonical_single {
            let choices: Vec<String> = q.data["choices"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let multi_select = q.data["multi_select"] == true && !choices.is_empty();
            vec![ClarifyQuestionItem {
                qid: "single".into(),
                question: field(&q.data, "question").to_owned(),
                choices,
                multi_select,
            }]
        } else {
            q.data["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    let qid = item["qid"].as_str()?.to_owned();
                    let choices: Vec<String> = item["choices"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    let multi_select = item["multi_select"] == true && !choices.is_empty();
                    Some(ClarifyQuestionItem {
                        qid,
                        question: field(item, "question").to_owned(),
                        choices,
                        multi_select,
                    })
                })
                .collect()
        };
        if questions.is_empty() {
            return None;
        }
        Some(ClarifyCard {
            decision,
            is_canonical_single,
            questions,
            waiting: q.waiting,
        })
    }
    pub fn approval_cards(&self) -> Vec<ApprovalCard> {
        if self.history.is_unconfirmed() {
            return Vec::new();
        }
        self.chat
            .questions
            .iter()
            .filter(|q| q.approval)
            .map(|q| ApprovalCard {
                left_out: self.left_out(q),
                ..ApprovalCard::new(self.decision_for(q), q)
            })
            .collect()
    }
    /// The tab strip's name, Desktop's tileTitle (app/chat/session-tile.tsx:
    /// 750-770): a stored chat with no title and no preview reads the Portal
    /// placeholder 'Untitled chat'.
    pub fn title(&self) -> &str {
        self.name(UNTITLED)
    }
    /// The chat's name on sessionTitle surfaces (lib/chat-runtime.ts:73-75),
    /// e.g. the Ctrl+Tab switcher (app/session-switcher.tsx:77): the same
    /// title -> preview order, ending in 'Untitled session'.
    pub fn session_title(&self) -> &str {
        self.name(UNTITLED_SESSION)
    }
    fn name<'a>(&'a self, untitled: &'a str) -> &'a str {
        let title = if !self.chat.title.is_empty() && self.chat.title != self.chat.stored {
            &self.chat.title
        } else if let Some(row) = self.chat.rows.iter().find(|r| r.role == "user") {
            &row.text
        } else if let Some(text) = self.creating.as_ref() {
            text
        } else if !self.chat.stored.is_empty() {
            // A stored chat with no title and no preview: never its id.
            untitled
        } else if !self.draft.trim().is_empty() {
            &self.draft
        } else {
            "New chat"
        };
        title.trim_start().lines().next().unwrap_or("Chat")
    }
    pub fn attention(&self) -> bool {
        !self.chat.questions.is_empty() || self.has_pending_confirmation() || self.secret_waiting
    }
    /// The sidebar's needs-input state.
    pub fn needs_input(&self) -> bool {
        self.secret_waiting
            || self.has_pending_confirmation()
            || self.show_question()
            || self.chat.questions.iter().any(|q| q.approval)
    }
    pub fn show_question(&self) -> bool {
        !self.history.is_unconfirmed()
            && self
                .chat
                .questions
                .front()
                .is_some_and(|q| self.snoozed.as_ref() != Some(&q.id))
    }
    pub fn recover(&mut self, mut text: String) {
        if text.is_empty() {
            return;
        }
        if !self.draft.is_empty() {
            text.push_str("\n\n");
            text.push_str(&self.draft);
        }
        self.draft = text;
    }
    fn restore_inflight_send(&mut self) {
        if self.hold_first_send() {
            self.promote_failed_submission();
            return;
        }
        self.restore_unsent_queue();
        if let Some(text) = self.files.take_text() {
            self.recover(text);
        }
    }
    pub fn restore_unsent(&mut self) {
        self.yolo_arm = None;
        self.restore_inflight_send();
        if let Some(text) = self.creating.take() {
            self.recover(text);
        }
        if let Some(cmd) = self.creating_slash.take() {
            self.recover(cmd);
        }
    }
}

// UI and chat actions address the selected tab. Synchronous reducers use a
// scoped cursor instead, so follow-up RPCs inherit the receipt's owner.
impl Deref for Client {
    type Target = Tab;
    fn deref(&self) -> &Tab {
        self.deref_tab()
    }
}
impl DerefMut for Client {
    fn deref_mut(&mut self) -> &mut Tab {
        self.deref_tab_mut()
    }
}
impl Client {
    pub(in crate::core) fn with_tab(&mut self, index: usize, f: impl FnOnce(&mut Self)) {
        let Some(slot) = self.tabs.get(index).map(|t| t.slot) else {
            return;
        };
        let old = self.slot;
        if !self.activate(slot) {
            return;
        }
        let previous_len = self.tabs.len();
        let previous = self.routing.replace(index);
        f(self);
        self.routing = self.restore_routing(previous, previous_len);
        self.activate(old);
    }
    /// Reorder one or more tabs within the tab strip (`reorderPanesInGroup`),
    /// inserting `moving` in their current relative order right before `before`
    /// (or at the end when `before` is `None`). Preserves the active `view_id`.
    pub fn reorder_tabs(&mut self, moving: &[u64], before: Option<u64>) {
        if moving.is_empty() || self.tabs.len() < 2 {
            return;
        }
        let (active_id, routing_id) = self.tab_cursor_ids();
        let moving_set: std::collections::HashSet<u64> = moving.iter().copied().collect();
        if before.is_some_and(|id| moving_set.contains(&id)) {
            return;
        }
        let mut extracted = Vec::with_capacity(moving_set.len());
        let mut kept = Vec::with_capacity(self.tabs.len());
        for tab in self.tabs.drain(..) {
            if moving_set.contains(&tab.view_id) {
                extracted.push(tab);
            } else {
                kept.push(tab);
            }
        }
        if extracted.is_empty() {
            self.tabs = kept;
            return;
        }
        let insert_at = before
            .and_then(|target| kept.iter().position(|t| t.view_id == target))
            .unwrap_or(kept.len());
        kept.splice(insert_at..insert_at, extracted);
        self.tabs = kept;
        self.restore_tab_cursor_ids(active_id, routing_id);
    }
    pub fn select(&mut self, index: usize) {
        let _ = self.select_with_ack(index, true);
    }
    /// Switches the active tab and slot to `index` without clearing `unread` or
    /// `snoozed`, retiring compaction, or acknowledging a user visit.
    /// Returns `true` when `index` is now active.
    pub fn select_silent(&mut self, index: usize) -> bool {
        self.select_with_ack(index, false)
    }
    fn select_with_ack(&mut self, index: usize, ack: bool) -> bool {
        if index >= self.tabs.len() {
            return false;
        }
        let was_selected = self.selected;
        let asleep = self.tabs[index].asleep;
        if !self.rouse(index) {
            self.drop_agentless(index);
            return false;
        }
        if !self.activate(self.tabs[index].slot) {
            return false;
        }
        if ack {
            if self.selected != index {
                if let Some(prev) = self.tabs.get_mut(self.selected) {
                    prev.clear_held_enter();
                    let left = prev.slot;
                    if left != self.slot {
                        self.pause_opening_slot(left);
                    }
                }
                self.tabs[index].chat.compaction.retire();
            }
            self.selected = index;
            self.tabs[index].unread = false;
            self.tabs[index].snoozed = None;
            self.ack_tab_visit_unread(index);
        } else {
            self.selected = index;
        }
        self.read_when_shown(std::time::Instant::now());
        if asleep {
            let routing = self.routing.replace(index);
            self.load_roused();
            self.routing = routing;
        } else if was_selected != index {
            self.resume_if_parked(index);
        }
        true
    }
    pub fn new_tab(&mut self) {
        if self.phase != Phase::Online {
            return;
        }
        self.push_draft();
    }
    pub(in crate::core) fn push_draft(&mut self) {
        self.last_view += 1;
        let mut draft = Tab::new(self.last_view);
        draft.slot = self.slot;
        draft.profile = self.profile().to_owned();
        draft.draft_directory = self.next_directory.clone();
        self.tabs.push(draft);
        self.select(self.tabs.len() - 1);
    }
    pub fn close(&mut self, index: usize) {
        self.close_or_park(index, false, false);
    }
    pub fn close_confirmed(&mut self, index: usize) {
        self.close_or_park(index, false, true);
    }
    /// Unsent drafts held by the reopen stack (closed and parked entries):
    /// (profile, stored session id, own draft key, text).
    pub fn closed_drafts(&self) -> impl Iterator<Item = (&str, &str, &str, &str)> {
        self.closed
            .iter()
            .filter(|entry| !entry.draft.trim().is_empty())
            .map(|entry| {
                (
                    entry.profile.as_str(),
                    entry.stored.as_str(),
                    entry.draft_key.as_str(),
                    entry.draft.as_str(),
                )
            })
    }
    pub fn has_parked_draft(&self) -> bool {
        self.closed.iter().any(|entry| entry.parked)
    }
    // Ctrl+N isn't an explicit discard. Keep parked drafts out of normal
    // history eviction and reserve at least one slot for explicit closes.
    pub(super) fn close_or_park(&mut self, index: usize, park: bool, force: bool) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let online = self.phase_for(tab) == Phase::Online;
        if !online
            && !tab.asleep
            && !self.agent_rests(tab.slot)
            && !crate::remote_owner::is_remote(&tab.profile)
        {
            return;
        }
        if !force && self.protected(&self.tabs[index]) {
            self.error = "This tab is still working or needs a response. Finish or stop the turn before closing it.".into();
            return;
        }
        self.tabs[index].close_file_read();
        let waiting = self.tabs[index].yolo_wait;
        self.tabs[index].hold_first_send();
        if let Some(id) = waiting {
            self.with_tab(index, |c| {
                c.pending.remove(&id);
            });
        }
        if online && !self.tabs[index].chat.subscription.is_empty() {
            self.with_tab(index, |c| {
                c.rpc(
                    Action::Detach,
                    "session.detach",
                    json!({"session_id":c.chat.id,"subscription_id":c.chat.subscription}),
                )
            });
        }
        let mut tab = self.tabs.remove(index);
        let before = self.tabs.get(index).map(|t| t.view_id);
        if tab.chat.busy {
            self.note_left_running(tab.slot);
        }
        if !tab.asleep {
            self.save_tab_transcript(&tab);
        }
        if self.tabs.is_empty() {
            // Always keep one blank tab even if `session.detach` flipped phase to Lost.
            self.routing = None;
            self.focus_home();
            self.push_draft();
        } else if self.selected == index {
            let next = index.min(self.tabs.len() - 1);
            self.select(next);
            if self.selected >= self.tabs.len() {
                self.selected = next;
            }
        } else if self.selected > index {
            self.selected -= 1;
        }
        self.on_tab_removed(index);
        self.release_idle_remotes();
        // Deleting an archive item must not close or alter the live editor, but
        // closing that editor later must not put a deleted ID back in replay.
        let keeps = tab.has_draft() || !tab.queue.entries.is_empty();
        if tab.retired_replay {
            if !keeps {
                return;
            }
            tab.chat.stored.clear();
            tab.lookup.clear();
        }
        if tab.chat.stored.is_empty() && !tab.retired_replay && keeps {
            tab.own_draft_key();
        }
        if !tab.chat.stored.is_empty()
            || keeps
            || !tab.chat.model.model.is_empty()
            || tab.chat.effort.is_some()
        {
            let mut entry = ClosedTab::from_tab(tab, park && keeps);
            entry.before = before;
            self.closed.push(entry);
            if self.closed.len() > 32 {
                let oldest = self
                    .closed
                    .iter()
                    .position(|entry| !entry.parked)
                    .unwrap_or(0);
                let oldest = self.closed.remove(oldest);
                self.stow(oldest);
            }
        }
    }
    pub fn reopen(&mut self) {
        if self.phase != Phase::Online || self.reopen_remote() {
            return;
        }
        let Some(slot) = self.closed.last().map(|t| t.slot) else {
            return;
        };
        let rested = self.agent_rests(slot);
        self.wake_agent(slot);
        if let Some(last) = self.closed.last() {
            let agent = self.parked.get(&slot).filter(|_| !rested);
            if agent.is_some_and(|a| a.phase != Phase::Online) {
                return;
            }
            let already_open = !last.stored.is_empty()
                && self
                    .tabs
                    .iter()
                    .any(|t| t.slot == slot && t.owns_session(&last.stored));
            let changed = self.slot != slot;
            if changed {
                if !self.activate(slot) {
                    return;
                }
                if !already_open {
                    self.push_draft();
                }
            }
            let stored = if already_open {
                self.closed.pop().unwrap().stored
            } else {
                self.closed.last().unwrap().stored.clone()
            };
            if !stored.is_empty() && rested {
                self.open_owned_mode(&stored, true);
            } else if !stored.is_empty() {
                self.open_session(&stored);
            } else {
                let last = self.closed.pop().unwrap();
                if !changed {
                    self.new_tab();
                }
                self.ensure_non_empty_tab();
                self.restore_closed_draft(last.draft, last.files, last.unsent);
                self.draft_key = last.draft_key;
                self.draft_directory = last.draft_directory;
                self.chat.model = last.model;
                self.chat.effort = last.effort;
            }
        }
    }
    // Sidebar navigation is not a network resubscription. Always prefer
    // the existing tab, including when its first snapshot is outstanding.
}
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod empty_tab_tests {
    use super::*;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel as chan};
    type Rx = UnboundedReceiver<Command>;
    #[test]
    fn connect_and_lost_guard_empty_tabs_and_oob_cursors() {
        let conn = |u: &str| {
            let mut c = Connection::default();
            (c.url, c.profile) = (u.into(), "p".into());
            c
        };
        for (keep, sel, route) in Client::oob_tab_cases() {
            let (tx, mut rx) = chan();
            let mut c = Client::new(tx);
            c.tabs.truncate(keep);
            (c.selected, c.routing) = (sel, route);
            c.connect(conn(""));
            assert!(c.phase == Phase::Setup && c.tabs.first().is_none_or(|t| t.error.is_empty()));
            c.connect(conn("https://host.invalid"));
            let dialed = matches!(rx.try_recv(), Ok(Command::Connect(_)));
            assert!(c.phase == Phase::Connecting && dialed);
            assert!(c.tabs.first().is_none_or(|t| t.profile == "p"));
            c.status_focus = Some((0, std::time::Instant::now(), true));
            c.lost("drop".into());
            let clr = c.status_focus.is_none();
            assert_eq!((c.phase, clr), (Phase::Lost, keep == 1 && sel == 0));
        }
        let mut c = Client::new(chan().0);
        c.tabs.clear();
        c.connect(conn("https://host.invalid"));
        assert_eq!(c.phase, Phase::Lost);
    }
    fn parked_client(rt: &str, pt: &str, rp: Phase, pp: Phase) -> (Client, Rx) {
        let ((tx0, _), (tx1, rx1)) = (chan(), chan());
        let mk = |tok: &str, prof: &str| Connection {
            url: "https://host.invalid".into(),
            token: tok.into(),
            oauth: false,
            profile: prof.into(),
        };
        let (mut c, mut p1, mut tab) = (Client::new(tx0), Client::new(tx1), Tab::new(1));
        (c.phase, c.connection) = (rp, Some(mk(rt, "default")));
        (p1.slot, p1.phase, p1.connection) = (1, pp, Some(mk(pt, "lab")));
        c.parked.insert(1, agents::Parked::from(p1));
        (tab.slot, tab.profile) = (1, "lab".into());
        c.tabs.push(tab);
        (c, rx1)
    }
    #[test]
    fn rpc_errors_redact_root_and_parked_slot_tokens() {
        let (mut c, _) = parked_client("tok-r", "tok-r-ext", Phase::Online, Phase::Online);
        let mut empty = Client::new(chan().0);
        (empty.slot, empty.connection) = (2, Some(Connection::default()));
        c.parked.insert(2, agents::Parked::from(empty));
        let (raw, b) = ("err tok-r-ext and tok-r", c.binding);
        let (atx, arx) = async_channel::bounded(1);
        let (rtx, rrx) = async_channel::bounded(1);
        let (gtx, grx) = async_channel::bounded(1);
        let gm = format!("{raw}{}", crate::api::ADMITTED_NOTHING);
        c.failed(Action::AgentRpc(None, atx), raw);
        c.failed(Action::RpcResult(rtx), raw);
        c.failed(Action::Group("default".into(), gtx), &gm);
        c.chat.status_stack.control.read_rpc = Some(1);
        assert!(
            c.control_failed(1, Action::SessionControlRead(b), raw)
                .is_none()
        );
        let re = c.chat.status_stack.control.error.clone().unwrap();
        c.chat.status_stack.control.action_rpc = Some(2);
        assert!(
            c.control_failed(2, Action::SessionControlRun(b), raw)
                .is_none()
        );
        let ru = c.chat.status_stack.control.error.clone().unwrap();
        let a = arx.try_recv().unwrap().unwrap_err();
        let r = rrx.try_recv().unwrap().unwrap_err();
        let g = grx.try_recv().unwrap()["error"]["message"].clone();
        let red = "err [redacted] and [redacted]";
        assert!([a, r, re, ru].iter().all(|s| s == red) && g == red);
        c.chat.status_stack.control.read_rpc = Some(3);
        let missing = "method not found tok-r";
        assert!(
            c.control_failed(3, Action::SessionControlRead(b), missing)
                .is_none()
        );
        let st = &c.chat.status_stack.control;
        assert!(st.unsupported && st.error.is_none());
        assert!(c.activate(1) && c.redact(raw) == red);
        let on = Phase::Online;
        let (mut rc, mut rr) = parked_client("tok-unsupported", "tok-unsupported-p", on, on);
        let (lab, t) = (["lab".into()], std::time::Instant::now());
        let rf = |c: &mut Client, m: &str| c.failed(Action::SubagentRoster("lab".into()), m);
        rc.refresh_live_work_rosters(&lab, t);
        assert!(rr.try_recv().is_ok());
        rf(&mut rc, "err tok-unsupported tok-unsupported-p");
        rf(&mut rc, "unsupported");
        assert!(!rc.rosters_unsupported());
        rc.refresh_live_work_rosters(&[], t);
        rc.refresh_live_work_rosters(&lab, t);
        rf(&mut rc, "unsupported tok-unsupported");
        assert!(rc.rosters_unsupported());
    }
    #[test]
    fn stage_files_and_close_use_target_slot_phase() {
        let (mut c, mut rx1) = parked_client("", "", Phase::Online, Phase::Lost);
        let (v0, v1) = (c.tabs[0].view_id, c.tabs[1].view_id);
        let mk = || {
            let (name, data) = ("a.txt".into(), b"hi".to_vec());
            vec![Attachment::Bytes { name, data }]
        };
        c.stage_files_capped(v1, 25, mk(), || {});
        c.close(1);
        assert!(!c.tabs[1].files.any() && c.tabs.len() == 2 && rx1.try_recv().is_err());
        c.phase = Phase::Lost;
        c.parked.get_mut(&1).unwrap().phase = Phase::Online;
        c.stage_files_capped(v0, 25, mk(), || {});
        let (dtx, drx) = std::sync::mpsc::channel();
        c.stage_files_capped(v1, 25, mk(), move || _ = dtx.send(()));
        assert!(!c.tabs[0].files.any() && c.tabs[1].files.reading());
        drx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert!(c.poll_files() && c.tabs[1].files.items().len() == 1);
        (c.tabs[1].chat.id, c.tabs[1].chat.subscription) = ("s1".into(), "sub1".into());
        c.close(0);
        assert_eq!(c.tabs.len(), 2);
        c.close(1);
        let det =
            matches!(rx1.try_recv(), Ok(Command::Rpc { method, .. }) if method == "session.detach");
        assert!(c.tabs.len() == 1 && det);
    }
    #[test]
    fn clarify_batch_merge_front_gate_and_empty_choices_multi_select() {
        let (tx, mut rx) = chan();
        let mut c = Client::new(tx);
        (c.phase, c.chat.id) = (Phase::Online, "s1".into());
        let mut chk = |data: &Value, resp: &str, want: Value| {
            c.chat.ask(json!("b"), None, false, data.clone());
            c.answer_for(&c.decision().unwrap(), resp);
            let ok = matches!(rx.try_recv(), Ok(Command::Reply { result: Ok(v), .. }) if v == want);
            assert!(ok, "resp={resp}");
        };
        let a = |v| json!({"answers":v});
        let two = json!({"questions":[{"qid":"q1"},{"qid":"q2"}],"answers":{"q1":"keep"}});
        let one = json!({"questions":[{"qid":"q0","question":"Pick","choices":["Yes","No"]}]});
        let tw = a(json!({"q1":"A","q2":"[\"B\",\"C\"]"}));
        chk(&two, r#"{"q1":"A","q2":["B","C"],"extra":"X"}"#, tw);
        chk(&two, r#"{"q1":"","q2":[],"q3":1}"#, a(json!({"q1":"keep"})));
        chk(&two, "plain", a(json!({"q1":"keep"})));
        let ek = a(json!({"k1":"V","k2":"[\"X\"]"}));
        chk(&json!({}), r#"{"k1":"V","k2":["X"]}"#, ek);
        let q0a = a(json!({"q0":"[\"A\",\"B\"]"}));
        chk(&one, "Yes", a(json!({"q0":"Yes"})));
        chk(&one, r#"{"k":"v"}"#, a(json!({"q0":"{\"k\":\"v\"}"})));
        chk(&one, r#"{"q0":["A","B"]}"#, q0a);
        chk(&one, r#"{"q0":""}"#, a(json!({})));
        chk(&one, r#"["Yes","No"]"#, a(json!({"q0":"[\"Yes\",\"No\"]"})));
        chk(&one, "submit", a(json!({"q0":"submit"})));
        chk(&one, "", json!({}));
        let q_a = json!({"question":"Q","choices":["A"],"multi_select":true});
        c.chat
            .ask(json!("ap"), Some(0), true, json!({"command":"ls"}));
        c.chat.ask(json!("cl"), Some(0), false, q_a);
        assert!(c.clarify_card().is_none());
        c.chat.questions.pop_front();
        assert!(c.clarify_card().unwrap().questions[0].multi_select);
        let ms = |ch| json!({"choices":ch,"multi_select":true});
        for d in [ms(json!([])), json!({"multi_select":true}), ms(json!([1]))] {
            c.chat.questions.clear();
            c.chat.ask(json!("cs"), Some(0), false, d);
            assert!(!c.clarify_card().unwrap().questions[0].multi_select);
        }
        c.chat.questions.clear();
        let cb = json!({"questions":[{"qid":"q1","choices":[],"multi_select":true},{"qid":"q2","choices":["A"],"multi_select":true}]});
        c.chat.ask(json!("cb"), None, false, cb);
        let qs = c.clarify_card().unwrap().questions;
        assert!(!qs[0].multi_select && qs[1].multi_select);
    }
}
