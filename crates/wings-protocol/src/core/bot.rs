//! A click is a pending visit, never a provisional conversation. Only the
//! canonical authority (required by the transport) owns the named registry.
#[path = "bot_relay.rs"]
pub mod bot_relay;
#[path = "bot_open.rs"]
mod open;
#[cfg(test)]
#[path = "bot_open_tests.rs"]
mod open_tests;
use super::*;
use async_channel::{Receiver, TryRecvError};
const TITLE: &str = "Bot Chat";
pub fn warm_tab_covers_reply(s: u64, ok: bool, a: Option<i64>, b: Option<i64>, e: u64) -> bool {
    ok && (matches!((b, a), (Some(x), Some(y)) if x == y) || (e > 0 && s >= e))
}
pub fn parse_latest_reply_id(page: &Value, sid: &str, prof: Option<&str>) -> Option<i64> {
    if page["session_id"].as_str() != Some(sid) || page["order"].as_str() == Some("oldest") {
        return None;
    }
    let gp = page["profile"].as_str().unwrap_or("");
    if !gp.is_empty() && prof.is_some_and(|w| w != gp) {
        return None;
    }
    let row = page["messages"].as_array()?.last()?;
    let rs = row["session_id"].as_str().unwrap_or("");
    if row["role"].as_str() != Some("assistant") || (!rs.is_empty() && rs != sid) {
        return None;
    }
    row.get("row_id").or_else(|| row.get("id"))?.as_i64()
}
struct Identity {
    root: String,
    tip: String,
}
enum Step {
    Dial,
    Lookup(Receiver<Value>),
    Attach {
        reply: Receiver<Value>,
        identity: Option<Identity>,
        rpc: u64,
        omitted: bool,
    },
}
pub(super) struct Visit {
    slot: u64,
    profile: String,
    source: u64,
    step: Step,
    cancelled: bool,
    /// A reclaim re-resume (plugin.tsx:762-778, `background: true`): it
    /// never navigates, survives pages over the chat, and a failure stays
    /// silent behind the Reopen prompt (:775-777).
    background: bool,
    /// Replaces `source` tab when idle and draft-free; `false` always pushes a new tab.
    in_place: bool,
}
fn lookup(v: &Value) -> Result<Option<Identity>, ()> {
    // Only the canonical exact-title branch returns scope=stored to this
    // unscoped request. A live/default/legacy window cannot prove absence.
    if v["scope"] != "stored" {
        return Err(());
    }
    let rows = v["sessions"].as_array().ok_or(())?;
    let row = match rows.as_slice() {
        [] => return Ok(None),
        [row] => row,
        _ => return Err(()),
    };
    let root = field(row, "id");
    let tip = field(row, "resolved_id");
    let root_title = field(row, "root_title").trim();
    let title = field(row, "title").trim();
    let title_matches = root_title == TITLE || (root_title.is_empty() && title == TITLE);
    if root.trim().is_empty()
        || tip.trim().is_empty()
        || field(row, "session_id") != tip
        || !title_matches
    {
        return Err(());
    }
    Ok(Some(Identity {
        root: root.into(),
        tip: tip.into(),
    }))
}
impl Client {
    pub fn bot_pending(&self) -> Option<&str> {
        self.bot.as_ref().map(|b| b.profile.as_str())
    }
    /// Returns `(root, tip)` for a canonical Bot Chat tab carrying a `bot_root` identity.
    pub fn bot_canonical_identity_for_tab<'a>(&self, tab: &'a Tab) -> Option<(&'a str, &'a str)> {
        let root = tab.bot_root.as_deref().filter(|r| !r.is_empty())?;
        let tip = if !tab.chat.stored.is_empty() {
            tab.chat.stored.as_str()
        } else if !tab.chat.id.is_empty() {
            tab.chat.id.as_str()
        } else {
            root
        };
        Some((root, tip))
    }
    fn sync_bot_unread_owner(&mut self, profile: &str, root: &str, tip: &str, background: bool) {
        self.sync_bot_owner_attach(profile, root, tip, background);
    }
    pub(super) fn bot_attaching(&self, through: u64) -> bool {
        self.bot.as_ref().is_some_and(|b| {
            b.slot == self.slot && matches!(b.step,Step::Attach{rpc,..} if rpc<=through)
        })
    }
    pub(super) fn bot_visit_on(&self, slot: u64) -> bool {
        self.bot.as_ref().is_some_and(|b| b.slot == slot)
    }
    pub fn start_bot(&mut self, profile: &str) -> bool {
        self.start_bot_mode(profile, false)
    }
    pub fn poll_bot(&mut self, allowed: bool) -> bool {
        let Some(mut visit) = self.bot.take() else {
            return false;
        };
        let old = self.slot;
        let on_source = self
            .tabs
            .get(self.routing.unwrap_or(self.selected))
            .is_some_and(|t| t.view_id == visit.source);
        visit.cancelled |=
            (!allowed && !visit.background) || !on_source || !self.agent_available(&visit.profile);
        if !self.activate(visit.slot) {
            return false;
        }
        let result = self.advance_bot(&mut visit);
        if matches!(result, Ok(true)) {
            // A background re-resume refreshed the open chat in place.
            return !visit.background;
        }
        if matches!(result, Ok(false)) {
            self.bot = Some(visit);
            self.activate(old);
            return false;
        }
        self.activate(old);
        if !visit.cancelled
            && !visit.background
            && let Some(tab) = self.tabs.get_mut(self.routing.unwrap_or(self.selected))
        {
            tab.error = format!("Could not open {}’s Bot Chat. Try again.", visit.profile);
        }
        false
    }
    fn advance_bot(&mut self, b: &mut Visit) -> Result<bool, ()> {
        if self.profile() != b.profile || self.phase == Phase::Lost {
            return Err(());
        }
        if b.cancelled && !matches!(b.step, Step::Attach { .. }) {
            return Err(());
        }
        if self.phase != Phase::Online {
            return Ok(false);
        }
        match &mut b.step {
            Step::Dial => {
                b.step = Step::Lookup(self.directory_read(
                    "session.list",
                    json!({"title":TITLE,"include_hidden":true,"limit":200}),
                ));
            }
            Step::Lookup(reply) => {
                let value = match reply.try_recv() {
                    Ok(v) => v,
                    Err(TryRecvError::Empty) => return Ok(false),
                    Err(_) => return Err(()),
                };
                if value["sessions"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| !self.in_scope(row)))
                {
                    return Err(());
                }
                let identity = lookup(&value)?;
                let (method, params) = if let Some(i) = &identity {
                    if let Some(index) = self.tabs.iter().position(|t| {
                        t.slot == b.slot && (t.owns_session(&i.tip) || t.owns_session(&i.root))
                    }) {
                        // Front the exact owner only. Refresh through the normal
                        // binding path; never retire a pending prompt or decision.
                        let prev_tip = self.tabs[index].chat.stored.clone();
                        self.select(index);
                        self.workspace_mode = workspace::WorkspaceMode::Bots;
                        self.bot_root = Some(i.root.clone());
                        if !prev_tip.is_empty() && prev_tip != i.tip {
                            let conn = self.unread_connection_id();
                            self.rotate_bot_chat_unread(&conn, &b.profile, &prev_tip, &i.tip);
                        }
                        self.sync_bot_unread_owner(&b.profile, &i.root, &i.tip, b.background);
                        let tip = i.tip.clone();
                        self.refresh_or_defer_bot_at(index, Some(&tip));
                        return Ok(true);
                    }
                    if b.background {
                        // The open chat is not the canonical chat any more:
                        // keep Reopen rather than navigate.
                        return Err(());
                    }
                    ("session.resume", self.resume_params(&i.tip))
                } else {
                    if b.background {
                        return Err(());
                    }
                    if self.bot_hints.contains(&b.profile)
                        || self
                            .tabs
                            .iter()
                            .any(|t| t.slot == b.slot && t.bot_root.is_some())
                    {
                        return Err(());
                    }
                    (
                        "session.create",
                        json!({"source":"gui","request_id":uuid(),"title":TITLE,"hidden":true,"follow_profile_config":true}),
                    )
                };
                let (tx, reply) = async_channel::bounded(1);
                let omitted = params["omit_messages"] == true;
                self.rpc(Action::BotAttach(tx), method, params);
                b.step = Step::Attach {
                    reply,
                    identity,
                    rpc: self.next_id,
                    omitted,
                };
            }
            Step::Attach {
                reply,
                identity,
                rpc,
                omitted,
            } => {
                let value = match reply.try_recv() {
                    Ok(v) => v,
                    Err(TryRecvError::Empty) => return Ok(false),
                    Err(_) => {
                        // An older gateway refuses `omit_messages`: ask once more without it.
                        if let Some(i) = identity.as_ref().filter(|_| *omitted && !b.cancelled)
                            && !self.may_omit_messages(&i.tip)
                        {
                            let params = self.resume_params(&i.tip);
                            let (tx, again) = async_channel::bounded(1);
                            self.rpc(Action::BotAttach(tx), "session.resume", params);
                            (*reply, *rpc, *omitted) = (again, self.next_id, false);
                            return Ok(false);
                        }
                        self.flush_bot();
                        return Err(());
                    }
                };
                let id = field(&value, "session_id");
                let subscription = field(&value, "subscription_id");
                let scoped = self.in_scope(&value)
                    && self.in_scope(&value["info"])
                    && self.in_scope(&value["info"]["usage"]);
                let ok = scoped
                    && !id.trim().is_empty()
                    && !subscription.is_empty()
                    && field(&value, "stored_session_id") == id
                    && identity.as_ref().is_none_or(|i| i.tip == id);
                let existing = self
                    .tabs
                    .iter()
                    .position(|t| t.slot == b.slot && t.owns_session(id));
                let detach_needed = scoped
                    && !id.is_empty()
                    && !subscription.is_empty()
                    && existing.is_none_or(|i| self.tabs[i].chat.subscription != subscription);
                if !ok || b.cancelled {
                    if detach_needed {
                        self.rpc(
                            Action::Detach,
                            "session.detach",
                            json!({"session_id":id,"subscription_id":subscription}),
                        );
                    }
                    self.flush_bot();
                    return Err(());
                }
                let root = identity
                    .as_ref()
                    .map_or_else(|| id.to_owned(), |i| i.root.clone());
                if let Some(i) = existing {
                    let prev_tip = self.tabs[i].chat.stored.clone();
                    let newer = self.tabs[i].binding > *rpc;
                    self.select(i);
                    self.workspace_mode = workspace::WorkspaceMode::Bots;
                    self.bot_root = Some(root.clone());
                    if !prev_tip.is_empty() && prev_tip != id {
                        let conn = self.unread_connection_id();
                        self.rotate_bot_chat_unread(&conn, &b.profile, &prev_tip, id);
                    }
                    self.sync_bot_unread_owner(&b.profile, &root, id, b.background);
                    if newer {
                        if detach_needed {
                            self.rpc(
                                Action::Detach,
                                "session.detach",
                                json!({"session_id":id,"subscription_id":subscription}),
                            );
                        }
                        self.flush_bot();
                        return Ok(true);
                    }
                } else {
                    self.place_bot_tab(b.source, b.in_place);
                    self.restore_bot_draft(id, &root);
                    self.workspace_mode = workspace::WorkspaceMode::Bots;
                    self.bot_root = Some(root.clone());
                    self.sync_bot_unread_owner(&b.profile, &root, id, b.background);
                }
                self.binding = *rpc;
                self.receipt(*rpc, Action::Resume, value);
                self.flush_bot();
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// Desktop's proactive reclaim refresh (plugins/hermes-bots/plugin.tsx:
    /// 716-780): when the gateway reaps the runtime behind the OPEN canonical
    /// Bot Chat, re-resume it in place right away instead of waiting for the
    /// user's Reopen. Only the open (selected) chat with a registry identity
    /// qualifies (:741-753). Like Desktop's `openBotCanonicalChat(bot,
    /// { background: true })` (:762), it looks the canonical chat up again
    /// (`session.list` by title) and resumes the tip that lookup names, which
    /// may have moved on from the stored id. It never navigates, and a failed
    /// lookup or resume leaves the normal Reopen recovery as the backstop
    /// (:775-777).
    pub(super) fn rewake_reclaimed_bot(&mut self) {
        let Some(tab) = self.tabs.get(self.routing.unwrap_or(self.selected)) else {
            return;
        };
        let open = self
            .tabs
            .get(self.selected)
            .is_some_and(|t| t.view_id == tab.view_id);
        let has_bot_root = tab.bot_root.is_some();
        let profile = self.profile().to_owned();
        if !open || !has_bot_root || !self.agent_available(&profile) {
            return;
        }
        if self.bot.is_some() || !self.start_bot(&profile) {
            return;
        }
        if let Some(v) = self.bot.as_mut() {
            v.background = true;
        }
        self.poll_bot(true);
    }
    fn flush_bot(&mut self) {
        for (through, event) in std::mem::take(&mut self.early) {
            if self.phase == Phase::Online {
                self.dispatch_frame(event, through);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    type Queue = tokio::sync::mpsc::UnboundedReceiver<Command>;
    fn owner() -> (Client, Queue) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            profile: "atlas".into(),
            url: "https://offline.example.test".into(),
            oauth: true,
            token: "synthetic".into(),
        });
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
        c.event(Event::Connecting(String::new()));
        c.phase = Phase::Online;
        c.agents = vec!["atlas".into(), "birch".into()];
        c.draft = "unsent Atlas".into();
        (c, rx)
    }
    fn take(q: &mut Queue, method: &str) -> (u64, Value) {
        let Command::Rpc {
            id,
            method: m,
            params,
        } = q.try_recv().unwrap()
        else {
            panic!()
        };
        assert_eq!(m, method);
        (id, params)
    }
    fn reply(c: &mut Client, id: u64, v: Value) -> bool {
        c.event(Event::Result { id, result: Ok(v) });
        c.poll_bot(true)
    }
    fn start(c: &mut Client, q: &mut Queue) -> u64 {
        assert!(c.start_bot("atlas"));
        assert!(!c.poll_bot(true));
        let (id, p) = take(q, "session.list");
        assert_eq!(
            p,
            json!({"profile":"atlas","title":"Bot Chat","include_hidden":true,"limit":200})
        );
        id
    }
    fn found() -> Value {
        json!({"scope":"stored","sessions":[{"id":"root","session_id":"tip","resolved_id":"tip","root_title":"Bot Chat","title":""}]})
    }
    fn snapshot() -> Value {
        json!({"session_id":"tip","stored_session_id":"tip","subscription_id":"sub","messages":[{"role":"user","content":"Hello"}]})
    }
    #[test]
    fn never_mint_from_error_unverified_window_or_ambiguous_identity() {
        for bad in [
            Value::Null,
            json!({"sessions":[]}),
            json!({"scope":"live","sessions":[]}),
            json!({"profile":"birch","scope":"stored","sessions":[]}),
            json!({"scope":"stored","sessions":[{"title":"Other"}]}),
            json!({"scope":"stored","sessions":[{"id":"root","session_id":"tip","resolved_id":"tip","root_title":"Renamed","title":"Bot Chat"}]}),
            json!({"scope":"stored","sessions":[{},{}]}),
        ] {
            let (mut c, mut q) = owner();
            let id = start(&mut c, &mut q);
            assert!(!reply(&mut c, id, bad));
            assert!(q.try_recv().is_err());
            assert_eq!(c.tabs.len(), 1);
            assert_eq!(c.draft, "unsent Atlas");
            assert!(!c.error.is_empty());
        }
        let (mut c, mut q) = owner();
        assert!(!c.start_bot("not-served"));
        let id = start(&mut c, &mut q);
        c.event(Event::Result {
            id,
            result: Err("unavailable".into()),
        });
        assert!(!c.poll_bot(true));
        assert!(q.try_recv().is_err());
        let id = start(&mut c, &mut q);
        c.bot_hints.push("atlas".into());
        assert!(!reply(&mut c, id, json!({"scope":"stored","sessions":[]})));
        assert!(q.try_recv().is_err());
    }
    #[test]
    fn confirmed_miss_mints_once_without_creating_a_draft_or_sending() {
        let (mut c, mut q) = owner();
        let id = start(&mut c, &mut q);
        assert!(c.start_bot("atlas"));
        assert!(!c.poll_bot(true));
        assert!(!reply(&mut c, id, json!({"scope":"stored","sessions":[]})));
        let (id, p) = take(&mut q, "session.create");
        assert_eq!(p["profile"], "atlas");
        assert_eq!(p["title"], TITLE);
        assert_eq!(p["hidden"], true);
        assert_eq!(p["follow_profile_config"], true);
        assert_eq!(p["source"], "gui");
        assert!(p.get("model").is_none());
        assert_eq!(c.tabs.len(), 1);
        assert!(c.start_bot("atlas"));
        assert!(!c.poll_bot(true));
        assert!(q.try_recv().is_err());
        assert!(reply(&mut c, id, snapshot()));
        assert_eq!(c.tabs.len(), 2);
        assert_eq!(c.tabs[0].draft, "unsent Atlas");
        assert_eq!(c.chat.id, "tip");
        assert!(c.draft.is_empty());
        while let Ok(Command::Rpc { method, .. }) = q.try_recv() {
            assert!(!matches!(
                method.as_str(),
                "session.create" | "prompt.submit"
            ));
        }
        c.select(0);
        let id = start(&mut c, &mut q);
        assert!(reply(&mut c, id, found()));
        assert_eq!(c.tabs.len(), 2);
        assert!(c.owns_session("root"));
        assert_eq!(c.chat.id, "tip");
    }
    #[test]
    fn cancelled_or_failed_attach_leaves_no_phantom() {
        for cancel in [false, true] {
            let (mut c, mut q) = owner();
            let id = start(&mut c, &mut q);
            assert!(!reply(&mut c, id, found()));
            let (id, p) = take(&mut q, "session.resume");
            assert_eq!(p["session_id"], "tip");
            if cancel {
                c.new_tab();
                c.draft = "newer".into();
                assert!(!reply(&mut c, id, snapshot()));
                assert_eq!(c.draft, "newer");
                assert_eq!(take(&mut q, "session.detach").1["subscription_id"], "sub");
                assert_eq!(c.tabs.len(), 2);
            } else {
                assert!(!reply(&mut c, id, json!({"session_id":"not-the-tip"})));
                assert_eq!(c.tabs.len(), 1);
            }
            assert_eq!(c.tabs[0].draft, "unsent Atlas");
            assert!(c.tabs.iter().all(|t| t.bot_root.is_none()));
        }
    }
    fn reclaim(c: &mut Client, id: &str) {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({"type":"session.reclaimed","session_id":id,"payload":{"session_id":id,"stored_session_id":id}}),
        });
    }
    fn resumes(q: &mut Queue) -> Vec<Value> {
        let mut out = vec![];
        while let Ok(cmd) = q.try_recv() {
            if let Command::Rpc { method, params, .. } = cmd
                && method == "session.resume"
            {
                out.push(params);
            }
        }
        out
    }
    /// agents-037, Desktop plugin.tsx:716-780: a reclaimed OPEN canonical Bot
    /// Chat re-resumes in place at once; a background one, or a plain chat,
    /// keeps the explicit Reopen recovery.
    #[test]
    fn reclaimed_open_bot_chat_re_resumes_in_place() {
        let (mut c, mut q) = owner();
        let id = start(&mut c, &mut q);
        assert!(!reply(&mut c, id, found()));
        let (id, _) = take(&mut q, "session.resume");
        assert!(reply(&mut c, id, snapshot()));
        assert_eq!(c.chat.id, "tip");
        let bot_view = c.view_id;
        while q.try_recv().is_ok() {}
        reclaim(&mut c, "tip");
        // Desktop re-resolves the canonical chat first (plugin.tsx:762).
        // Skip the sidebar refresh self.list(false) sent just before it.
        let id = take_bot_lookup(&mut q);
        assert!(!reply(&mut c, id, found()), "in place: no navigation");
        let sent = resumes(&mut q);
        assert_eq!(sent.len(), 1, "the open Bot Chat re-resumes once");
        assert_eq!(sent[0]["session_id"], "tip");
        assert_eq!(sent[0]["profile"], "atlas");
        assert_eq!(c.view_id, bot_view, "never navigates");
        assert!(
            !c.retry && c.error.is_empty(),
            "no Reopen prompt while it re-resumes"
        );
        // The re-resume lands and the chat is attached again.
        let resume_id = c.next_id;
        c.event(Event::Result {
            id: resume_id,
            result: Ok(snapshot()),
        });
        assert_eq!(c.chat.id, "tip");
        // A background Bot Chat (another tab is open) keeps Reopen.
        c.select(0);
        while q.try_recv().is_ok() {}
        reclaim(&mut c, "tip");
        assert!(resumes(&mut q).is_empty());
        let bot = c.tabs.iter().find(|t| t.view_id == bot_view).unwrap();
        assert!(bot.retry && bot.chat.id.is_empty());
        // A plain open chat keeps Reopen too.
        c.chat.id = "plain".into();
        c.chat.stored = "plain".into();
        reclaim(&mut c, "plain");
        assert!(resumes(&mut q).is_empty());
        assert!(c.retry);
    }
    fn take_bot_lookup(q: &mut Queue) -> u64 {
        let mut found = None;
        while let Ok(cmd) = q.try_recv() {
            if let Command::Rpc { id, method, params } = cmd {
                assert_ne!(
                    method, "session.resume",
                    "nothing resumes before the lookup answers"
                );
                if method == "session.list" && params["title"] == "Bot Chat" {
                    assert!(found.is_none(), "one canonical lookup only");
                    found = Some(id);
                }
            }
        }
        found.expect("the re-resume looks the canonical chat up")
    }
    /// Round 3 item 5: the re-resume looks the canonical chat up again, as
    /// Desktop's openBotCanonicalChat does (plugin.tsx:762), and resumes the
    /// tip it names now, not the stored id. A lookup that no longer names
    /// this chat, or fails, stays silent behind Reopen and never navigates.
    #[test]
    fn reclaimed_bot_chat_resumes_the_canonical_chat_the_lookup_names_now() {
        let (mut c, mut q) = owner();
        let id = start(&mut c, &mut q);
        assert!(!reply(&mut c, id, found()));
        let (id, _) = take(&mut q, "session.resume");
        assert!(reply(&mut c, id, snapshot()));
        let bot_view = c.view_id;
        let tabs = c.tabs.len();
        while q.try_recv().is_ok() {}
        reclaim(&mut c, "tip");
        // The canonical chat moved on: same root, a new tip.
        let moved = json!({"scope":"stored","sessions":[{"id":"root","session_id":"tip2","resolved_id":"tip2","root_title":"Bot Chat","title":""}]});
        let id = take_bot_lookup(&mut q);
        assert!(!reply(&mut c, id, moved));
        let (resume_id, resume_params) = take(&mut q, "session.resume");
        assert_eq!(
            resume_params["session_id"], "tip2",
            "the tip the lookup names, not the stored id"
        );
        assert!(resumes(&mut q).is_empty(), "one resume only");
        assert!(
            !reply(&mut c, resume_id, snapshot()),
            "in place: no navigation"
        );
        assert_eq!((c.view_id, c.tabs.len()), (bot_view, tabs), "in place");
        // A lookup that names another chat, or none, resumes nothing and
        // leaves the Reopen prompt; still no navigation.
        for other in [
            json!({"scope":"stored","sessions":[{"id":"elsewhere","session_id":"x","resolved_id":"x","root_title":"Bot Chat","title":""}]}),
            json!({"scope":"stored","sessions":[]}),
            Value::Null,
        ] {
            c.chat.id = "tip2".into();
            while q.try_recv().is_ok() {}
            reclaim(&mut c, "tip2");
            let id = take_bot_lookup(&mut q);
            assert!(!reply(&mut c, id, other));
            assert!(resumes(&mut q).is_empty());
            assert!(c.retry, "Reopen stays");
            assert_eq!(
                c.error,
                "This chat is no longer attached. Reopen it before sending."
            );
            assert_eq!((c.view_id, c.tabs.len()), (bot_view, tabs));
            assert!(c.bot.is_none());
        }
    }
    #[test]
    fn cold_owner_exact_lookup_and_lineage_do_not_front_identical_foreign_id() {
        let (mut c, mut q) = owner();
        c.chat.stored = "tip".into();
        assert!(c.start_bot("birch"));
        assert!(!c.poll_bot(true));
        let Command::Fork { slot, mut commands } = q.try_recv().unwrap() else {
            panic!()
        };
        assert!(matches!(commands.try_recv(),Ok(Command::Connect(a)) if a.profile=="birch"));
        let event = |e| Event::Agent {
            slot,
            event: Box::new(e),
        };
        c.event(event(Event::Connecting(String::new())));
        c.event(event(Event::Connected));
        while let Ok(command) = commands.try_recv() {
            if let Command::Rpc { method, .. } = command {
                assert_ne!(method, "session.create");
            }
        }
        assert!(!c.poll_bot(true));
        let (id, p) = take(&mut commands, "session.list");
        assert_eq!(p["profile"], "birch");
        c.event(event(Event::Result {
            id,
            result: Ok(found()),
        }));
        assert!(!c.poll_bot(true));
        let (id, p) = take(&mut commands, "session.resume");
        assert_eq!(p["session_id"], "tip");
        assert_eq!(p["profile"], "birch");
        assert_eq!(c.profile(), "atlas");
        c.event(event(Event::Result {
            id,
            result: Ok(snapshot()),
        }));
        assert!(c.poll_bot(true));
        assert_eq!(c.profile(), "birch");
        assert_eq!(c.tabs.len(), 2);
        assert_eq!(c.bot_root.as_deref(), Some("root"));
        assert_eq!(c.tabs[0].draft, "unsent Atlas");
    }
    #[test]
    fn attach_rejects_foreign_nested_info_and_stale_existing_binding() {
        let (mut c, mut q) = owner();
        let id = start(&mut c, &mut q);
        assert!(!reply(&mut c, id, found()));
        let (resume_id, _) = take(&mut q, "session.resume");
        let foreign = json!({
            "session_id": "tip", "stored_session_id": "tip", "subscription_id": "sub",
            "info": {"profile": "birch"}
        });
        assert!(!reply(&mut c, resume_id, foreign));
        assert_eq!(c.tabs.len(), 1);
        assert!(c.tabs[0].bot_root.is_none());
        assert!(q.try_recv().is_err(), "never detach foreign profile");

        let (mut c, mut q) = owner();
        let id = start(&mut c, &mut q);
        assert!(!reply(&mut c, id, found()));
        let (resume_id, _) = take(&mut q, "session.resume");
        c.chat.id = "tip".into();
        c.chat.subscription = "sub-new".into();
        c.binding = resume_id + 5;
        let stale =
            json!({"session_id": "tip", "stored_session_id": "tip", "subscription_id": "sub-old"});
        assert!(reply(&mut c, resume_id, stale));
        assert_eq!(c.binding, resume_id + 5);
        assert_eq!(c.chat.subscription, "sub-new");
        assert_eq!(c.bot_root.as_deref(), Some("root"));
        assert_eq!(
            take(&mut q, "session.detach").1["subscription_id"],
            "sub-old"
        );
    }
    #[test]
    fn bot_polling_and_start_guard_empty_tabs_and_oob_cursors() {
        for (clear, selected, routing) in [
            (false, 99, None),
            (false, 0, Some(42)),
            (false, 99, Some(42)),
            (true, 0, None),
            (true, 99, Some(42)),
        ] {
            let (mut c, mut q) = owner();
            c.bot_root = Some("root".into());
            assert!(c.start_bot("atlas"));
            if clear {
                c.tabs.clear();
            }
            c.selected = selected;
            c.routing = routing;
            assert!(!c.poll_bot(true));
            assert!(c.bot.is_none());
            assert!(!c.start_bot("atlas"));
            assert!(c.bot.is_none());
            c.rewake_reclaimed_bot();
            assert!(c.bot.is_none());
            assert!(q.try_recv().is_err());
            if let Some(tab) = c.tabs.first() {
                assert!(tab.error.is_empty());
            }
        }
        // An in-flight attach still detaches when its reply lands after tabs are cleared.
        let (mut c, mut q) = owner();
        let list_id = start(&mut c, &mut q);
        assert!(!reply(&mut c, list_id, found()));
        let (resume_id, _) = take(&mut q, "session.resume");
        c.event(Event::Result {
            id: resume_id,
            result: Ok(snapshot()),
        });
        c.tabs.clear();
        assert!(!c.poll_bot(true));
        assert!(c.bot.is_none());
        assert_eq!(take(&mut q, "session.detach").1["subscription_id"], "sub");
    }
}
