//! Session list paging, sidebar filtering, snapshot installation, and model catalog.
use super::*;
use std::collections::HashSet;

#[path = "sessions_page.rs"]
mod sessions_page;
#[path = "sessions_patch.rs"]
mod sessions_patch;
pub use sessions_page::PageOutcome;
pub use sessions_patch::{RowReadMark, SessionPatchOutcome};

const MAX_QUESTIONS: usize = 1_024;
const MAX_LINEAGE_IDS: usize = 1_024;
pub(super) const MAX_SESSIONS: usize = 20_000;
const MAX_CATALOG_MODELS: usize = 10_000;
const MAX_PROVIDER_SLUG_BYTES: usize = 256;
const MAX_PROVIDER_NAME_BYTES: usize = 512;
const MAX_MODEL_NAME_BYTES: usize = 512;
const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;

fn trimmed_str(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// Parse a trimmed, non-empty `git_branch` string from a `session.list` row.
pub fn parse_session_git_branch(row: &Value) -> Option<String> {
    trimmed_str(&row["git_branch"]).map(str::to_owned)
}

fn deferred_slot(
    live: bool,
    ep: uuid::Uuid,
    rev: u64,
    put: Option<(u64, &Value)>,
) -> Option<(u64, Value)> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    type Row = (u64, u64, Value, Instant);
    static S: OnceLock<Mutex<HashMap<(uuid::Uuid, bool), Row>>> = OnceLock::new();
    if ep == uuid::Uuid::nil() {
        return None;
    }
    let now = Instant::now();
    let mut m = S
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    m.retain(|_, r| now.saturating_duration_since(r.3) < Duration::from_secs(60));
    let prev = m.remove(&(ep, live));
    let Some((id, v)) = put else {
        return prev.filter(|r| r.0 == rev).map(|r| (r.1, r.2));
    };
    if m.len() >= 256
        && let Some(old) = m.iter().min_by_key(|(_, r)| r.3).map(|(k, _)| *k)
    {
        m.remove(&old);
    }
    m.insert((ep, live), (rev, id, v.clone(), now));
    None
}

pub(super) fn deferred_live_list(
    ep: uuid::Uuid,
    rev: u64,
    put: Option<(u64, &Value)>,
) -> Option<(u64, Value)> {
    if put.is_none() && rev == 0 {
        let _ = deferred_slot(false, ep, 0, None);
    }
    deferred_slot(true, ep, rev, put)
}

impl Client {
    /// Look up aggregated live work (`subagent.roster`) across a session's id, durable_id,
    /// and lineage aliases (`store/live-work-roster.ts:296-305`), summing pre-compression
    /// segments for the same conversation.
    pub fn roster_for_aliases(
        &self,
        profile: &str,
        id: &str,
        durable_id: &str,
        lineage_ids: &[String],
    ) -> Option<subagents::LiveWorkEntry> {
        let roster = self.profile_roster(profile)?;
        // No allocation for rows without live work (the common case, every frame).
        if roster.is_empty()
            || ![id, durable_id]
                .into_iter()
                .chain(lineage_ids.iter().map(String::as_str))
                .any(|a| !a.is_empty() && roster.contains_key(a))
        {
            return None;
        }
        let (mut seen, mut aliases) = (HashSet::new(), Vec::new());
        for a in [id, durable_id]
            .into_iter()
            .chain(lineage_ids.iter().map(String::as_str))
        {
            if !a.is_empty() && seen.insert(a) {
                aliases.push(a);
            }
        }
        let (mut total_sub, mut total_bg, mut found) = (0usize, 0usize, false);
        let (mut tasks, mut task_ids) = (Vec::<subagents::RosterTask>::new(), HashSet::new());
        for alias in aliases {
            if let Some(entry) = roster.get(alias) {
                found = true;
                total_sub = total_sub.saturating_add(entry.subagents);
                total_bg = total_bg.saturating_add(entry.background);
                for t in &entry.tasks {
                    if task_ids.insert(t.id.clone()) {
                        tasks.push(t.clone());
                    }
                }
            }
        }
        if !found {
            return None;
        }
        tasks.sort_by(|a, b| a.order().cmp(&b.order()));
        Some(subagents::LiveWorkEntry {
            subagents: total_sub.max(tasks.iter().filter(|t| t.status.is_live()).count()),
            background: total_bg,
            tasks,
        })
    }

    /// Total live subagents across all tabs (Desktop `use-statusbar-items.tsx:277-279`).
    pub fn live_subagents_total(&self) -> usize {
        self.tabs
            .iter()
            .map(|t| {
                t.chat
                    .subagents
                    .iter()
                    .filter(|s| s.status.is_live())
                    .count()
            })
            .sum()
    }
    /// Desktop's sidebar asks only for chats with at least one message
    /// (api/sessions.ts:144-200, :278-300 -- `min_messages=1`; the comment at
    /// app/session/hooks/use-session-list-actions.ts:623-625 names the reason:
    /// abandoned empty drafts). A refresh still keeps a message_count-0 row
    /// that is in sessionsToKeep (use-session-list-actions.ts:133-180):
    /// a working (in-flight) turn (:155), an open tile (:166-168) or the
    /// actively-viewed chat (:170-178) -- in Wings both are a tab of this
    /// window owning the id, which also covers a chat this window just
    /// created -- and a turn settled within the grace window (:157). Pinned
    /// rows (:156) reach the sidebar through the independent pin rail
    /// (workspace/sidebar_pins.rs `sidebar_rows`), which this never filters.
    /// A row without `message_count` is not judged.
    pub fn keeps_sidebar_row(&self, row: &Value, id: &str) -> bool {
        self.keeps_sidebar_row_with_subagents(row, id, false)
    }

    pub(super) fn keeps_sidebar_row_with_subagents(
        &self,
        row: &Value,
        id: &str,
        allow_subagent: bool,
    ) -> bool {
        let src = field(row, "source");
        let excluded = is_excluded_sidebar_source(src)
            && !(allow_subagent && src.eq_ignore_ascii_case("subagent"));
        if excluded || row.get("is_internal_child").and_then(Value::as_bool) == Some(true) {
            return false;
        }
        if row["message_count"].as_u64() != Some(0) {
            return true;
        }
        row["running"] == true
            || self
                .tabs
                .iter()
                .any(|t| t.slot == self.slot && t.owns_session(id))
            || self
                .recently_settled
                .get(id)
                .is_some_and(|at| at.elapsed() < SESSION_SETTLE_GRACE)
    }
    /// Desktop marks a stored id settled when its turn ends
    /// (store/session-states.ts:616-619).
    pub fn mark_settled(&mut self, ids: &[&str]) {
        self.recently_settled
            .retain(|_, at| at.elapsed() < SESSION_SETTLE_GRACE);
        let now = std::time::Instant::now();
        for id in ids.iter().filter(|id| !id.is_empty()) {
            self.recently_settled.insert((*id).to_owned(), now);
        }
        self.record_settled_unread(ids);
    }
    pub fn listing(&self) -> bool {
        self.pending
            .values()
            .any(|p| matches!(p.action, Action::List { .. }))
    }
    /// Create failures since the last call, each shown once as Desktop's
    /// `notifyError(err, copy.sessionUnavailable)` toast.
    pub fn take_create_failures(&mut self) -> Vec<String> {
        std::mem::take(&mut self.create_failures)
    }
    /// Outstanding creates for adapters without a wire deadline. The native
    /// transport already enforces CREATE_TIMEOUT after the frame is flushed.
    pub fn take_create_deadlines(&mut self) -> Vec<(u64, u64)> {
        std::mem::take(&mut self.create_deadlines)
    }
    /// Fails a `session.create` still unanswered at its deadline through the
    /// ordinary failure path, so its tab stops "Opening chat…" and gets the
    /// draft back. A late reply then finds no pending entry and is dropped.
    pub fn expire_create(&mut self, slot: u64, id: u64) -> bool {
        if (slot != self.slot && !self.parked.contains_key(&slot))
            || !self
                .pending_for(slot)
                .get(&id)
                .is_some_and(|p| matches!(p.action, Action::Create))
        {
            return false;
        }
        let err = Err(CREATE_TIMEOUT_MESSAGE.into());
        let mut ev = Event::Result { id, result: err };
        if slot != 0 {
            ev = Event::Agent {
                slot,
                event: Box::new(ev),
            };
        }
        self.event(ev);
        true
    }
    /// True once the session list for this connection has answered with no error and no
    /// list RPC is currently in flight (Desktop `lib/existing-user.ts:15-16`).
    pub fn sessions_settled(&self) -> bool {
        !self.listing()
            && !self.list_failed
            && (self.list_settled || (self.connection.is_none() && !self.list_requested))
    }
    pub fn opening(&self) -> bool {
        self.opening_tab(self.view_id)
    }
    pub fn stopping(&self) -> bool {
        self.pending
            .values()
            .any(|p| p.owner == Some(self.view_id) && matches!(p.action, Action::Stop))
    }
    pub fn idle(&self) -> bool {
        self.phase == Phase::Online
            && (self.roster_revision == 0 || self.agent_available(self.profile()))
            && !self.retry
            && !self.history.loading_tail()
            && !self.protected_if(self, true)
            && !self.mail.read_only(self)
    }
    pub fn list(&mut self, append: bool) {
        if self.is_remote_slot() {
            // The sidebar's list is this machine's.
            let front = self.focus_home();
            self.list(append);
            return self.focus_slot(front);
        }
        if self.phase != Phase::Online {
            deferred_live_list(self.sidebar_epoch, self.sidebar_revision, None);
            return;
        }
        if append && self.cursor.is_empty() {
            return;
        }
        if self.listing() {
            self.refresh_pending |= !append;
            return;
        }
        (self.refresh_pending, self.replace_list) = (false, !append);
        if !append {
            deferred_live_list(self.sidebar_epoch, 0, None);
            let trimmed: String = self.search.trim().chars().take(200).collect();
            let next_q = trimmed.trim_end();
            if next_q != self.query {
                self.query = next_q.to_owned();
                self.cursor.clear();
            }
            if self.sidebar_epoch == uuid::Uuid::nil() {
                self.sidebar_epoch = uuid::Uuid::new_v4();
            }
        }
        let mut p = json!({"scope":"stored","picker":true,"limit":64});
        if !self.query.is_empty() {
            p["query"] = json!(self.query);
        }
        if append {
            p["cursor"] = json!(self.cursor);
        }
        self.list_requested = true;
        self.rpc(Action::List { live: false }, "session.list", p);
        if !append {
            self.sidebar_revision = self.next_id;
            let live = json!({"scope":"live","picker":true,"limit":200});
            self.rpc(Action::List { live: true }, "session.list", live);
        }
    }
    // A read started before the verified REST write may still be in flight.
    // Retire only that catalogue read; never touch session-scoped selections.
    pub fn verified_default(&mut self, model: Model) {
        self.pending
            .retain(|_, pending| !matches!(pending.action, Action::Models));
        self.default_model = model;
    }
    pub fn load_models(&mut self) {
        self.load_models_refresh(false);
    }
    pub fn load_models_refresh(&mut self, refresh: bool) {
        if self.phase != Phase::Online {
            return;
        }
        if refresh {
            self.pending
                .retain(|_, p| !matches!(p.action, Action::Models));
        } else if self.models_loading() {
            return;
        }
        let mut params = json!({"explicit_only":true});
        if refresh {
            params["refresh"] = json!(true);
        }
        let mut session_id = String::new();
        if self.routed_on_slot() && !self.chat.id.is_empty() {
            session_id.clone_from(&self.chat.id);
            params["session_id"] = json!(self.chat.id);
        }
        if self.rpc_sent(Action::Models, "model.options", params) {
            self.clear_models_error();
            self.record_current_models_scope(self.next_id, session_id);
        }
    }
    pub fn models_loading(&self) -> bool {
        self.pending
            .values()
            .any(|p| matches!(p.action, Action::Models))
    }
    pub fn follow_default_model(&mut self) {
        if self.chat.id.is_empty() {
            self.set_new_chat_model(None);
            self.choose_for_new_chats(new_chat_model::ModelChoice::Default);
            self.chat.model = Model::default();
            self.chat.effort = None;
            self.chat.effort_wire = None;
        }
    }
    pub(super) fn install_snapshot(&mut self, v: &Value, created: bool) {
        if !created
            && self.waiting_for_attach()
            && (self.archived_parked || history::opening::archived(v))
        {
            self.failed(Action::Resume, "Chat archived");
            return;
        }
        let mut next = Chat::snapshot(v);
        if next.id.is_empty()
            || !self.queue.accepts_binding(&next)
            || !self.in_scope(v)
            || !self.in_scope(&v["usage"])
            || !self.in_scope(&v["info"])
            || !self.in_scope(&v["info"]["usage"])
            || !self.in_scope(&v["todo_state"])
            || self.tabs.iter().any(|t| {
                t.slot == self.slot
                    && t.view_id != self.view_id
                    && (t.chat.id == next.id
                        || (!t.chat.id.is_empty() && t.chat.stored == next.stored))
            })
        {
            let act = if created {
                Action::Create
            } else {
                Action::Resume
            };
            self.failed(act, "Invalid or already open session");
            return;
        }
        let u64_field = |k: &str| v[k].as_u64().or_else(|| v["info"][k].as_u64());
        if !created
            && next.id == self.chat.id
            && !self.chat.epoch.is_empty()
            && next.epoch == self.chat.epoch
            && (u64_field("execution_generation").is_some_and(|g| g < self.chat.generation)
                || u64_field("revision").is_some_and(|r| r < self.chat.revision)
                || self.is_stale_snapshot_sequence(&next.epoch, u64_field("last_sequence")))
        {
            if self.chat.subscription.is_empty() {
                self.failed(Action::Resume, "Stale session snapshot");
            }
            return;
        }
        if let Some(raw) = v["busy_input_mode"].as_str().or_else(|| v["busy"].as_str()) {
            self.busy_input_mode = Some(queue::BusyInputMode::parse(raw));
            self.queue.busy_mode.clear_read();
        } else if next.id != self.chat.id {
            self.busy_input_mode = None;
            self.reset_busy_mode_read();
        }
        let titled = !next.title.is_empty();
        if !titled && !created {
            next.title.clone_from(&self.chat.title);
        }
        if next.id == self.chat.id
            && next.busy
            && self.chat.busy
            && next.generation == self.chat.generation
            && next.epoch == self.chat.epoch
        {
            self.catch_up_stream(&next);
            next.resume_stream(&self.chat);
        }
        // A queued turn is not "running" in a resume snapshot. Restore Stop
        // only for our own accepted admission, never the first queued peer.
        if next.stored == self.chat.stored
            && !next.busy
            && self.chat.queued_submission
            && !self.chat.admission.is_empty()
            && array(&v["pending"])
                .iter()
                .any(|p| p["status"] == "queued" && p["admission_id"] == self.chat.admission)
        {
            next.queued_submission = true;
            next.admission.clone_from(&self.chat.admission);
            next.busy = true;
            next.status = "Queued…".into();
            if let Some(user) = self.chat.active_user.and_then(|i| self.chat.rows.get(i)) {
                let index = next.push("user", user.text.clone());
                next.rows[index].key = user.key;
                next.active_user = Some(index);
            }
        }
        next.questions.truncate(MAX_QUESTIONS);
        if next.id == self.chat.id && !self.chat.questions.is_empty() {
            // The transport emits a server request only once per socket. A
            // replay-gap snapshot can confirm it without delivering it again.
            let room = MAX_QUESTIONS.saturating_sub(next.questions.len());
            let open_ids: Option<HashSet<&Value>> = (room > 0)
                .then_some(&v["open_requests"])
                .and_then(Value::as_array)
                .map(|rows| rows.iter().map(|r| &r["id"]).collect());
            let mut fresh_idx: HashMap<(&Value, u64, bool), usize> = HashMap::new();
            for (i, r) in next.questions.iter().enumerate() {
                if let Some(g) = r.generation {
                    fresh_idx.entry((&r.id, g, r.approval)).or_insert(i);
                }
            }
            let (mut keep, mut updates) = (Vec::new(), HashMap::new());
            for q in std::mem::take(&mut self.chat.questions) {
                if let Some(g) = q.generation {
                    if let Some(&i) = fresh_idx.get(&(&q.id, g, q.approval)) {
                        updates.insert(i, (q.answer, q.answers));
                    }
                } else if keep.len() < room
                    && open_ids.as_ref().is_none_or(|ids| ids.contains(&q.id))
                {
                    keep.push(q);
                }
            }
            for (i, (answer, answers)) in updates {
                (next.questions[i].answer, next.questions[i].answers) = (answer, answers);
            }
            next.questions.extend(keep);
        }
        if !created {
            self.retain_history(&mut next, v);
        }
        // Keep identity for the unchanged prefix of a resnapshot. Repeated
        // identical messages still have independent keys within the view.
        for (before, after) in self.chat.rows.iter().zip(&mut next.rows) {
            if before.role != after.role || before.text != after.text {
                break;
            }
            after.key = before.key;
        }
        if next.id == self.chat.id {
            next.yolo.retain_if_missing(&self.chat.yolo);
            next.subagents = std::mem::take(&mut self.chat.subagents);
            next.retired_subagents = std::mem::take(&mut self.chat.retired_subagents);
            next.subagent_meta = std::mem::take(&mut self.chat.subagent_meta);
            next.delegations = std::mem::take(&mut self.chat.delegations);
            next.status_stack = std::mem::take(&mut self.chat.status_stack);
            next.status_stack.control.pending_action = None;
            if v["todo_state"].is_object() {
                next.status_stack.apply_todo_event(
                    None,
                    None,
                    Some(&v["todo_state"]),
                    v["todo_state"]["revision"].as_u64(),
                );
            }
            if !next.busy {
                next.status_stack.on_turn_finished();
            }
        }
        let same_session = !self.chat.id.is_empty()
            && (next.id == self.chat.id || next.stored == self.chat.stored);
        self.retry = false;
        self.archived_parked = false;
        if same_session {
            next.keep_turn_facts(&mut self.chat);
        }
        next.timeline_revision = self.chat.timeline_revision.wrapping_add(1);
        self.chat = next;
        self.restore_secret_prompts(v);
        self.load_effort_caps();
        if titled {
            self.sync_title();
        }
        self.unstow();
        self.on_snapshot_installed_queue(v, same_session);
    }
    pub(super) fn flush_deferred_stored_list(&mut self) {
        let (ep, rev) = (self.sidebar_epoch, self.sidebar_revision);
        if self.replace_list
            && let Some((id, v)) = deferred_slot(false, ep, rev, None)
        {
            self.apply_session_list(id, false, &v);
        }
    }
    pub(super) fn apply_session_list(&mut self, rpc_id: u64, live: bool, v: &Value) {
        let (ep, rev) = (self.sidebar_epoch, self.sidebar_revision);
        if !self.in_scope(v) {
            if !live && rpc_id >= rev {
                self.replace_list = false;
                deferred_live_list(ep, 0, None);
            } else if live && rpc_id >= rev {
                self.flush_deferred_stored_list();
            }
            return;
        }
        if rpc_id < rev {
            return;
        }
        if !live {
            (self.list_failed, self.list_settled, self.storage_corrupt) = (false, true, None);
            let is_live = |p: &Pending| matches!(p.action, Action::List { live: true });
            if ep != uuid::Uuid::nil() && self.replace_list && self.pending.values().any(is_live) {
                deferred_slot(false, ep, rev, Some((rpc_id, v)));
                return;
            }
        } else if self.replace_list {
            let is_stored = |p: &Pending| matches!(p.action, Action::List { live: false });
            if ep != uuid::Uuid::nil() && self.pending.values().any(is_stored) {
                deferred_slot(true, ep, rev, Some((rpc_id, v)));
                return;
            }
            if self.list_failed {
                self.replace_list = false;
                deferred_live_list(ep, 0, None);
                return;
            }
            if let Some((sid, sv)) = deferred_slot(false, ep, rev, None) {
                self.apply_session_list(sid, false, &sv);
                self.apply_session_list(rpc_id, true, v);
                return;
            }
        }
        let deferred = (!live && self.replace_list)
            .then(|| deferred_slot(true, ep, rev, None))
            .flatten();
        let mut older = None;
        if self.replace_list {
            older = self.take_loaded_older(live);
            self.replace_list = false;
        }
        if !live {
            self.cursor = field(v, "next_cursor").to_owned();
            self.note_list_loaded();
        }
        let mut seen: HashSet<String> = self.sessions.iter().map(|s| s.id.clone()).collect();
        let needle = (live && !self.query.is_empty()).then(|| self.query.to_lowercase());
        let allow_subagents = !live || self.has_listed_subagent();
        for row in array(&v["sessions"]) {
            if self.sessions.len() >= MAX_SESSIONS {
                break;
            }
            let s = field(row, "session_id");
            let id = if s.is_empty() { field(row, "id") } else { s };
            if id.is_empty()
                || !self.in_scope(row)
                || seen.contains(id)
                || self.is_removed_row(rpc_id, id)
                || !self.keeps_sidebar_row_with_subagents(row, id, allow_subagents)
            {
                continue;
            }
            let owns = |t: &Tab| t.slot == self.slot && t.owns_session(id);
            let named = ["title", "root_title", "preview"]
                .iter()
                .any(|k| !field(row, k).trim().is_empty());
            let empty_own =
                !named && row["message_count"].as_u64() == Some(0) && self.tabs.iter().any(owns);
            let mut title = if empty_own {
                UNTITLED.into()
            } else {
                session_title(row)
            };
            if let Some(needle) = needle.as_deref()
                && !title.to_lowercase().contains(needle)
                && !id.to_lowercase().contains(needle)
            {
                continue;
            }
            if let Some(tab) = self.tabs.iter_mut().find(|t| owns(t)) {
                if rpc_id <= tab.title_after && !tab.chat.title.is_empty() {
                    title.clone_from(&tab.chat.title);
                } else if !is_placeholder_title(&title) {
                    tab.chat.compaction.title = field(row, "title").trim().to_owned();
                    tab.chat.title.clone_from(&title);
                }
            }
            let pos_f64 = |k| row[k].as_f64().filter(|t| *t > 0.);
            let active_at = ["last_active_at", "last_active", "updated_at", "ended_at"]
                .into_iter()
                .find_map(pos_f64)
                .or_else(|| row["started_at"].as_f64())
                .unwrap_or_default();
            let created_at = pos_f64("started_at").or_else(|| pos_f64("created_at"));
            let created_at = created_at.unwrap_or(active_at);
            let u64_of = |k| row[k].as_u64().unwrap_or(0);
            let tokens = row["total_tokens"]
                .as_u64()
                .unwrap_or_else(|| u64_of("input_tokens").saturating_add(u64_of("output_tokens")));
            let cost_usd = ["cost_usd", "actual_cost_usd", "estimated_cost_usd"]
                .into_iter()
                .find_map(|k| row[k].as_f64())
                .unwrap_or(0.);
            let d = field(row, "_lineage_root_id");
            let durable_id = if d.is_empty() { id } else { d }.to_owned();
            let subagents: Vec<SubagentSummary> = array(&row["subagents"])
                .iter()
                .filter_map(|item| {
                    let sid = item["id"].as_str().or_else(|| item["session_id"].as_str());
                    let sid = sid.filter(|s| !s.is_empty())?;
                    let lk = ["label", "title", "goal"];
                    let label = lk.into_iter().find_map(|k| item[k].as_str()).unwrap_or(sid);
                    let st = field(item, "status");
                    Some(SubagentSummary {
                        id: sid.to_owned(),
                        label: label.to_owned(),
                        running: item["running"] == true || matches!(st, "running" | "queued"),
                        failed: matches!(st, "failed" | "interrupted" | "timeout" | "error"),
                    })
                })
                .collect();
            let delegating = row["active_subagent_count"]
                .as_u64()
                .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
                .unwrap_or_else(|| subagents.iter().filter(|s| s.running).count());
            let trimmed = |k| trimmed_str(&row[k]);
            let (is_internal_child, source_str) =
                (row["is_internal_child"] == true, field(row, "source"));
            let reset_from = trimmed("_reset_from").map(str::to_owned);
            let parent_session_id =
                (source_str != "subagent" && !is_internal_child && reset_from.is_none())
                    .then(|| trimmed("_branched_from").or_else(|| trimmed("parent_session_id")))
                    .flatten()
                    .map(str::to_owned);
            let lineage_ids = Self::parse_lineage_ids(row);
            let p = field(row, "project_id");
            let project_id = (!p.is_empty()).then(|| p.to_owned());
            let (sid_own, mc, md) = (id.to_owned(), u64_of("message_count"), field(row, "model"));
            seen.insert(sid_own.clone());
            let mut extras = SessionExtras {
                durable_id,
                unread: row["unread"] == true,
                archived: row["archived"] == true || row["archived"] == 1,
                source: source_str.to_owned(),
                created_at,
                tokens,
                cost_usd,
                project_id,
                parent_session_id,
                reset_from,
                fork_after: row["fork_after_row_id"].as_u64(),
                is_internal_child,
                lineage_ids,
                delegating,
                background: row["background"] == true || row["background_running"] == true,
                subagents,
                titled: types::is_titled(row),
                ..SessionExtras::default()
            };
            Self::attach_search_meta(&mut extras, row);
            self.session_extras.insert(sid_own.clone(), extras);
            let (busy, detail) = (row["running"] == true, format!("{mc} messages   ·   {md}"));
            let session = Session {
                id: sid_own,
                busy,
                active_at,
                title,
                detail,
            };
            self.sessions.push(session);
        }
        self.restore_loaded_older(older);
        self.sessions
            .sort_by(|a, b| b.active_at.total_cmp(&a.active_at));
        if let Some((live_id, live_v)) = deferred {
            self.apply_session_list(live_id, true, &live_v);
        }
    }
    #[cfg(test)]
    pub(super) fn apply_models_catalog(&mut self, v: &Value) {
        self.apply_models_catalog_scoped(None, v);
    }
    pub(super) fn apply_models_catalog_for(&mut self, rpc_id: u64, v: &Value) {
        let scope = self.picker_usage.take_models_scope(self.slot, rpc_id);
        if scope.as_ref().is_some_and(|s| s.profile != self.profile()) {
            return;
        }
        self.apply_models_catalog_scoped(scope.as_ref(), v);
    }
    fn apply_models_catalog_scoped(
        &mut self,
        scope: Option<&picker_usage::ModelsScope>,
        v: &Value,
    ) {
        if !self.in_scope(v) {
            return;
        }
        self.clear_models_error();
        self.effort_catalog = effort::Catalog::read(v);
        let meta = status::CatalogMeta::parse(v);
        let payload_sid = field(v, "session_id");
        let payload_prov = meta.as_deref().and_then(|m| m.route_provider_slug());
        for tab in self.tabs.iter_mut().filter(|t| t.slot == self.slot) {
            let route_owner = if !payload_sid.is_empty() {
                tab.chat.id == payload_sid
            } else if let Some(sc) = scope.filter(|s| !s.session_id.is_empty()) {
                sc.view_id == Some(tab.view_id)
                    && tab.binding == sc.binding
                    && tab.chat.id == sc.session_id
            } else {
                let tp = tab.chat.model.provider.trim();
                tp.is_empty() || payload_prov.is_none_or(|p| tp.eq_ignore_ascii_case(p))
            };
            if route_owner {
                tab.chat.metrics.set_catalog(meta.as_ref());
            } else {
                tab.chat.metrics.update_shared_account(meta.as_ref());
            }
        }
        self.models.clear();
        let old = std::mem::take(&mut self.model_catalog);
        self.picker_usage.bump_revision();
        self.default_model = Model::read(v);
        let (mut catalog_bytes, mut feat_n, mut feat_b) = (0usize, 0, 0);
        let feat_caps = (MAX_CATALOG_MODELS, MAX_MODEL_NAME_BYTES, MAX_CATALOG_BYTES);
        for provider in array(&v["providers"]) {
            if self.models.len() >= MAX_CATALOG_MODELS || catalog_bytes >= MAX_CATALOG_BYTES {
                break;
            }
            let (slug, raw_models) = (field(provider, "slug"), array(&provider["models"]));
            let reauth = provider["reauth_required"].as_bool() == Some(true);
            if slug.is_empty()
                || slug.len() > MAX_PROVIDER_SLUG_BYTES
                || (raw_models.is_empty() && !reauth)
            {
                continue;
            }
            let display = match field(provider, "name") {
                n if !n.is_empty() && n.len() <= MAX_PROVIDER_NAME_BYTES => n,
                _ => slug,
            };
            let unavail: HashSet<&str> = array(&provider["unavailable_models"])
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| s.len() <= MAX_MODEL_NAME_BYTES)
                .collect();
            let (mut models, mut used) = (Vec::new(), slug.len() + display.len());
            for name in raw_models.iter().filter_map(Value::as_str) {
                if self.models.len() >= MAX_CATALOG_MODELS {
                    break;
                }
                if name.is_empty() || name.len() > MAX_MODEL_NAME_BYTES || unavail.contains(name) {
                    continue;
                }
                let add = slug.len() + name.len() * 2;
                if catalog_bytes.saturating_add(used).saturating_add(add) > MAX_CATALOG_BYTES {
                    break;
                }
                used += add;
                models.push(name.to_owned());
                let (provider, model) = (slug.to_owned(), name.to_owned());
                self.models.push(Model { provider, model });
            }
            if models.is_empty() && !reauth {
                continue;
            }
            catalog_bytes += used;
            let mut cat = CatalogProvider::default();
            (cat.slug, cat.name, cat.models) = (slug.into(), display.into(), models);
            let raw_feat = array(&provider["featured_models"]);
            cat.read_featured(raw_feat, feat_caps, &mut feat_n, &mut feat_b);
            picker_usage::parse_provider_extras(&mut cat, provider);
            self.model_catalog.push(cat);
        }
        self.catalog_replaced(&old, scope, v);
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod sessions_tests;
