//! Message reactions (tapbacks): `message.react` writes, live `message.reaction`
//! pushes, and the optimistic store both feed.
//!
//! One reaction per author per message. The user's pick paints immediately; the
//! gateway's returned list then replaces it, and a rejected write falls back to
//! the last list the gateway confirmed.

use super::history::normalize::parse_display_metadata;
use super::*;
use sha2::{Digest, Sha256};
use std::cell::RefCell;

/// JSON-RPC method that sets, replaces, or clears one author's reaction.
pub const MESSAGE_REACT_METHOD: &str = "message.react";
/// Gateway event announcing a reaction the agent placed on a message.
pub const MESSAGE_REACTION_EVENT: &str = "message.reaction";
/// Quick reactions offered by the picker, in display order.
pub const QUICK_REACTIONS: [&str; 6] = ["❤️", "👍", "👎", "😂", "‼️", "❓"];
/// Undrained events kept while no workspace is projecting the client.
const MAX_INBOX_EVENTS: usize = 256;

/// Who placed a reaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReactionAuthor {
    User,
    Agent,
}

/// One reaction as the gateway stores it.
#[derive(Clone, Debug, PartialEq)]
pub struct MessageReaction {
    pub emoji: String,
    pub author: ReactionAuthor,
    pub at: Option<f64>,
    pub seen: bool,
}

impl MessageReaction {
    fn parse(v: &Value) -> Option<Self> {
        let emoji = field(v, "emoji").trim();
        let author = match field(v, "author") {
            "user" => ReactionAuthor::User,
            "agent" => ReactionAuthor::Agent,
            _ => return None,
        };
        (!emoji.is_empty()).then(|| Self {
            emoji: emoji.to_owned(),
            author,
            at: v["at"].as_f64(),
            seen: v["seen"] == true,
        })
    }
}

fn parse_reactions(v: &Value) -> Option<Vec<MessageReaction>> {
    let raw = v.as_array()?;
    Some(raw.iter().filter_map(MessageReaction::parse).collect())
}

/// Parses a `message.react` result into its durable row id and full reaction list.
pub fn parse_react_result(v: &Value) -> Option<(u64, Vec<MessageReaction>)> {
    let row_id = v["row_id"].as_u64().filter(|&id| id > 0)?;
    Some((row_id, parse_reactions(&v["reactions"])?))
}

/// One reaction as drawn on a message.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReactionChip {
    pub emoji: String,
    pub mine: bool,
}

/// Reaction view state carried by one transcript message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MessageReactions {
    /// True when the user may add or change a reaction on this message.
    pub enabled: bool,
    pub chips: Vec<ReactionChip>,
}

/// Owner of a set of row ids: ids are only unique inside one profile's database.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ReactionScope {
    endpoint: Option<[u8; 32]>,
    profile: String,
    session: String,
}

/// The message a `message.react` call addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReactionTarget {
    Row(u64),
    /// The newest stored row of this role, for a live message without a row id.
    Newest(&'static str),
}

/// A transcript row a reaction can be shown on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReactionRow {
    pub key: u64,
    durable: Option<u64>,
    newest: Option<&'static str>,
}

/// Builds `message.react` params; a `None` emoji clears the user's reaction.
pub fn react_params(session: &str, target: ReactionTarget, emoji: Option<&str>) -> Value {
    let mut params = json!({"session_id": session, "emoji": emoji, "author": "user"});
    match target {
        ReactionTarget::Row(id) => params["row_id"] = json!(id),
        ReactionTarget::Newest(role) => params["newest_role"] = json!(role),
    }
    params
}

/// A full reaction list the gateway reported for one row.
#[derive(Clone, Debug, PartialEq)]
pub struct ReactionEvent {
    pub scope: ReactionScope,
    pub row_id: u64,
    pub reactions: Vec<MessageReaction>,
    /// The live row this event names when no loaded row carries `row_id` yet.
    pub local_key: Option<u64>,
}

/// Reaction events and the feature switch waiting for the workspace to project them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReactionInbox {
    pub enabled: bool,
    events: RefCell<Vec<ReactionEvent>>,
}

impl ReactionInbox {
    pub fn extend(&mut self, events: impl IntoIterator<Item = ReactionEvent>) {
        let queued = self.events.get_mut();
        queued.extend(events);
        let excess = queued.len().saturating_sub(MAX_INBOX_EVENTS);
        queued.drain(..excess);
    }

    /// Reads `display.message_reactions`, which is off unless the profile enables it.
    pub fn set_enabled(&mut self, display: &Value) {
        let raw = &display["message_reactions"];
        self.enabled = raw == true || raw == "true" || raw == 1;
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The feature switch and the queued events, which this empties. Shared access lets
    /// a render drain them without marking the client changed and scheduling another.
    pub fn take(&self) -> (bool, Vec<ReactionEvent>) {
        (self.enabled, self.events.take())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RowRef {
    Durable(u64),
    Local(u64),
}

#[derive(Debug, Default)]
struct Entry {
    confirmed: Vec<MessageReaction>,
    /// Newest write whose reply set `confirmed`.
    applied: u64,
    /// Newest unanswered write and the user's reaction it asks for.
    pending: Option<(u64, Option<String>)>,
}

impl Entry {
    fn mine(&self) -> Option<&str> {
        match &self.pending {
            Some((_, emoji)) => emoji.as_deref(),
            None => self
                .confirmed
                .iter()
                .find(|r| r.author == ReactionAuthor::User)
                .map(|r| r.emoji.as_str()),
        }
    }
}

#[derive(Debug, Default)]
struct ScopeStore {
    revision: u64,
    entries: HashMap<RowRef, Entry>,
    /// Durable ids learned for live rows, by row key.
    learned: HashMap<u64, u64>,
}

impl ScopeStore {
    fn resolve(&self, row: &ReactionRow) -> RowRef {
        row.durable
            .or_else(|| self.learned.get(&row.key).copied())
            .map_or(RowRef::Local(row.key), RowRef::Durable)
    }

    fn entry_mut(&mut self, row: &ReactionRow) -> &mut Entry {
        let at = self.resolve(row);
        self.entries.entry(at).or_default()
    }

    /// Records a live row's durable id and moves its pending state under that id.
    fn learn(&mut self, key: u64, row_id: u64) {
        self.learned.insert(key, row_id);
        if let Some(local) = self.entries.remove(&RowRef::Local(key)) {
            let entry = self.entries.entry(RowRef::Durable(row_id)).or_default();
            entry.pending = local.pending.or(entry.pending.take());
        }
    }
}

/// Identifies one optimistic write until its reply settles it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReactionTicket {
    scope: ReactionScope,
    row: ReactionRow,
    token: u64,
}

/// An optimistic write ready to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReactionWrite {
    pub ticket: ReactionTicket,
    pub target: ReactionTarget,
    /// `None` retracts, so a stale client can never re-add what it meant to remove.
    pub emoji: Option<String>,
}

/// Reactions this client knows, with unanswered user picks layered on top.
#[derive(Debug, Default)]
pub struct ReactionStore {
    scopes: HashMap<ReactionScope, ScopeStore>,
    last_token: u64,
}

impl ReactionStore {
    /// Counts pushes, history, picks and settlements only for this database and chat.
    pub fn revision(&self, scope: &ReactionScope) -> u64 {
        self.scopes.get(scope).map_or(0, |s| s.revision)
    }

    pub fn has_scope(&self, scope: &ReactionScope) -> bool {
        self.scopes.contains_key(scope)
    }

    /// The wire target for `row`, or `None` while the gateway cannot address it.
    pub fn target(&self, scope: &ReactionScope, row: &ReactionRow) -> Option<ReactionTarget> {
        let learned = self.scopes.get(scope).and_then(|s| s.learned.get(&row.key));
        row.durable
            .or(learned.copied())
            .map(ReactionTarget::Row)
            .or(row.newest.map(ReactionTarget::Newest))
    }

    /// Paints the user's pick; picking the current reaction again retracts it.
    pub fn begin(
        &mut self,
        scope: &ReactionScope,
        row: ReactionRow,
        emoji: &str,
    ) -> Option<ReactionWrite> {
        let picked = emoji.trim();
        let target = self.target(scope, &row).filter(|_| !picked.is_empty())?;
        self.last_token += 1;
        let token = self.last_token;
        let store = self.scopes.entry(scope.clone()).or_default();
        store.revision += 1;
        let entry = store.entry_mut(&row);
        let emoji = (entry.mine() != Some(picked)).then(|| picked.to_owned());
        entry.pending = Some((token, emoji.clone()));
        let scope = scope.clone();
        Some(ReactionWrite {
            ticket: ReactionTicket { scope, row, token },
            target,
            emoji,
        })
    }

    /// Settles a write with the gateway's list, or with `None` when it failed.
    /// A newer unanswered pick on the same message stays painted either way.
    pub fn settle(&mut self, ticket: &ReactionTicket, reply: Option<(u64, Vec<MessageReaction>)>) {
        let Some(store) = self.scopes.get_mut(&ticket.scope) else {
            return;
        };
        if let Some((row_id, _)) = &reply
            && matches!(store.resolve(&ticket.row), RowRef::Local(_))
        {
            store.learn(ticket.row.key, *row_id);
        }
        store.revision += 1;
        let entry = store.entry_mut(&ticket.row);
        if let Some((_, reactions)) = reply
            && ticket.token > entry.applied
        {
            entry.confirmed = reactions;
            entry.applied = ticket.token;
        }
        entry.pending.take_if(|p| p.0 == ticket.token);
    }

    /// Applies a reaction list pushed by the gateway.
    pub fn apply_event(&mut self, event: ReactionEvent) {
        let store = self.scopes.entry(event.scope).or_default();
        store.revision += 1;
        if let Some(key) = event.local_key
            && !store.learned.contains_key(&key)
            && !store.learned.values().any(|&id| id == event.row_id)
        {
            store.learn(key, event.row_id);
        }
        let entry = store.entries.entry(RowRef::Durable(event.row_id));
        entry.or_default().confirmed = event.reactions;
    }

    /// The user's reaction followed by the agent's, as drawn on `row`.
    pub fn chips(&self, scope: &ReactionScope, row: &ReactionRow) -> Vec<ReactionChip> {
        let entry = self
            .scopes
            .get(scope)
            .and_then(|s| s.entries.get(&s.resolve(row)));
        let Some(entry) = entry else {
            return Vec::new();
        };
        let mine = entry.mine().map(|emoji| (emoji, true));
        let agent = entry
            .confirmed
            .iter()
            .filter(|r| r.author == ReactionAuthor::Agent)
            .map(|r| (r.emoji.as_str(), false));
        mine.into_iter()
            .chain(agent)
            .map(|(emoji, mine)| ReactionChip {
                emoji: emoji.to_owned(),
                mine,
            })
            .collect()
    }
}

fn saved_id(row: &Row) -> Option<u64> {
    row.durable_id.filter(|&id| id > 0)
}

/// Finds the trailing id-less row of `role` when `row_id` stays strictly between
/// its adjacent saved neighbors, so an older or out-of-range push cannot claim it.
fn matching_live_key(rows: &[Row], role: &str, row_id: u64) -> Option<u64> {
    let idx = rows
        .iter()
        .rposition(|r| r.role == role && r.durable_id.is_none())?;
    let prev = rows[..idx].iter().rev().find_map(saved_id);
    let next = rows[idx + 1..].iter().find_map(saved_id);
    (prev.is_none_or(|id| row_id > id) && next.is_none_or(|id| row_id < id))
        .then_some(rows[idx].key)
}

impl Client {
    /// Resolve the displayed tab's database without scanning its rows or switching sockets.
    pub fn reaction_scope(&self, tab: &Tab) -> Option<ReactionScope> {
        let connection = if tab.slot == self.slot {
            &self.connection
        } else {
            &self.parked.get(&tab.slot)?.connection
        };
        (!tab.chat.id.is_empty()).then(|| ReactionScope {
            // Preserve exact endpoint identity even when the public URL is filtered.
            endpoint: connection.as_ref().map(|c| Sha256::digest(&c.url).into()),
            profile: tab.profile.clone(),
            session: tab.chat.id.clone(),
        })
    }

    /// The reaction scope and user/assistant rows of one tab.
    ///
    /// A row without a durable id is addressable only as the newest of its role, and
    /// only once the turn is over: mid-turn the newest stored row can be an older one.
    pub fn reaction_rows(&self, view_id: u64) -> Option<(ReactionScope, Vec<ReactionRow>)> {
        let tab = self.tabs.get(self.index_of(view_id)?)?;
        let scope = self.reaction_scope(tab)?;
        let mut seen: Vec<&str> = Vec::with_capacity(2);
        let mut rows = Vec::new();
        for row in tab.rows().iter().rev() {
            let role = match row.role {
                "user" => "user",
                "assistant" => "assistant",
                _ => continue,
            };
            let first = !seen.contains(&role);
            if first {
                seen.push(role);
            }
            rows.push(ReactionRow {
                key: row.key,
                durable: saved_id(row),
                newest: (first && !row.streaming && !tab.chat.busy).then_some(role),
            });
        }
        rows.reverse();
        Some((scope, rows))
    }

    /// Sends one `message.react` on the socket that owns `view_id`'s session.
    pub fn send_reaction(
        &mut self,
        view_id: u64,
        write: &ReactionWrite,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let (tx, mut rx) = async_channel::bounded(1);
        let session = &write.ticket.scope.session;
        let Some(index) = self.index_of(view_id).filter(|&i| {
            self.tabs[i].chat.id == *session && !self.tabs[i].history.is_unconfirmed()
        }) else {
            let _ = tx.try_send(Err("This chat is no longer open.".into()));
            return rx;
        };
        let params = react_params(session, write.target, write.emoji.as_deref());
        self.with_tab(index, |c| {
            let profile = c.profile().to_owned();
            rx = c.agent_rpc(Some(&profile), MESSAGE_REACT_METHOD, params);
        });
        rx
    }

    /// Reads a `message.reaction` push for a session open on the current socket.
    pub fn reaction_event(&self, method: &str, params: &Value) -> Option<ReactionEvent> {
        let payload = &params["payload"];
        if self.phase != Phase::Online
            || method != "event"
            || params["type"] != MESSAGE_REACTION_EVENT
            || !self.in_scope(params)
            || !self.in_scope(payload)
        {
            return None;
        }
        let session = field(params, "session_id");
        let tab = self
            .tabs
            .iter()
            .find(|t| t.slot == self.slot && !session.is_empty() && t.owns_session(session))?;
        let (row_id, reactions) = parse_react_result(payload)?;
        let role = match field(payload, "role") {
            "assistant" => "assistant",
            _ => "user",
        };
        let rows = tab.rows();
        let known = rows.iter().any(|r| saved_id(r) == Some(row_id));
        Some(ReactionEvent {
            scope: self.reaction_scope(tab)?,
            row_id,
            reactions,
            local_key: (!known)
                .then(|| matching_live_key(rows, role, row_id))
                .flatten(),
        })
    }

    /// Stored reactions carried by a loaded page of `view_id`'s history (`display_metadata`).
    ///
    /// Rows without reactions yield nothing: a mid-turn snapshot can predate a live
    /// reaction, and an empty entry would erase it.
    pub fn history_reactions(&self, view_id: u64, page: &Value) -> Vec<ReactionEvent> {
        let Some(scope) = self
            .index_of(view_id)
            .and_then(|i| self.reaction_scope(&self.tabs[i]))
        else {
            return Vec::new();
        };
        let event = |m: &Value| {
            let row_id = m["row_id"].as_u64().or_else(|| m["id"].as_u64())?;
            let meta = parse_display_metadata(&m["display_metadata"])?;
            let reactions = parse_reactions(&meta["reactions"]).filter(|r| !r.is_empty())?;
            Some(ReactionEvent {
                scope: scope.clone(),
                row_id,
                reactions,
                local_key: None,
            })
        };
        array(&page["messages"]).iter().filter_map(event).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    fn online(messages: Value) -> (Client, UnboundedReceiver<Command>) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "wss://example.test/api/ws".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        c.install_snapshot(
            &json!({"session_id": "s1", "stored_session_id": "s1", "messages": messages}),
            false,
        );
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    fn history() -> Value {
        json!([
            {"role": "user", "text": "Hi", "row_id": 10},
            {"role": "assistant", "text": "Hello", "row_id": 11},
        ])
    }

    fn push(session: &str, row_id: u64, role: &str) -> Value {
        json!({"type": "message.reaction", "session_id": session, "payload": {
            "row_id": row_id, "role": role,
            "reactions": [{"emoji": "👍", "author": "agent", "at": 5.0}],
        }})
    }

    fn list(v: Value) -> Vec<MessageReaction> {
        parse_reactions(&v).unwrap()
    }

    fn drawn(store: &ReactionStore, scope: &ReactionScope, row: &ReactionRow) -> Vec<String> {
        let chips = store.chips(scope, row).into_iter();
        chips.map(|c| format!("{}{}", c.emoji, c.mine)).collect()
    }

    #[test]
    fn reaction_owner_distinguishes_filtered_endpoints_and_rejects_a_removed_slot() {
        let (mut c, _rx) = online(history());
        let view = c.view_id;
        let scope_at = |c: &mut Client, host: &str| {
            c.connection.as_mut().unwrap().url = format!("https://{host}.example.test/#chat");
            assert!(c.gateway_url_for(&c.tabs[0]).is_none());
            c.reaction_rows(view).unwrap().0
        };
        let first = scope_at(&mut c, "first");
        let second = scope_at(&mut c, "second");
        assert!(first != second);
        assert!(!format!("{first:?}").contains("example.test"));
        c.tabs[0].slot = u64::MAX;
        assert!(c.reaction_rows(view).is_none());
    }

    #[test]
    fn params_and_results_match_the_wire_contract() {
        assert_eq!(
            react_params("s1", ReactionTarget::Row(7), Some("👍")),
            json!({"session_id": "s1", "row_id": 7, "emoji": "👍", "author": "user"})
        );
        assert_eq!(
            react_params("s1", ReactionTarget::Newest("assistant"), None),
            json!({"session_id": "s1", "newest_role": "assistant", "emoji": null, "author": "user"})
        );
        let (id, got) = parse_react_result(&json!({"row_id": 7, "reactions": [
            {"emoji": "👍", "author": "agent", "at": 1.5, "seen": true, "extra": 1},
            {"emoji": " ", "author": "user"}, {"emoji": "❓", "author": "other"}, 4,
        ]}))
        .unwrap();
        assert_eq!((id, got.len()), (7, 1));
        assert!(got[0].seen && got[0].at == Some(1.5));
        for bad in [
            json!({}),
            json!({"row_id": 0, "reactions": []}),
            json!({"row_id": 7}),
        ] {
            assert_eq!(parse_react_result(&bad), None);
        }
    }

    #[test]
    fn pick_replace_retract_and_rollback() {
        let (c, _rx) = online(history());
        let (scope, rows) = c.reaction_rows(c.view_id).unwrap();
        let (row, mut store) = (rows[0], ReactionStore::default());
        assert!(!store.has_scope(&scope) && store.begin(&scope, row, " ").is_none());

        let first = store.begin(&scope, row, "👍").unwrap();
        assert_eq!(first.target, ReactionTarget::Row(10));
        assert_eq!(drawn(&store, &scope, &row), ["👍true"]);
        let second = store.begin(&scope, row, "❓").unwrap();
        // The first reply confirms underneath without disturbing the newer pick.
        let reply = json!([{"emoji": "👍", "author": "user"}, {"emoji": "😂", "author": "agent"}]);
        store.settle(&first.ticket, Some((10, list(reply))));
        assert_eq!(drawn(&store, &scope, &row), ["❓true", "😂false"]);
        store.settle(&second.ticket, None);
        assert_eq!(drawn(&store, &scope, &row), ["👍true", "😂false"]);

        let retract = store.begin(&scope, row, "👍").unwrap();
        assert_eq!(retract.emoji, None);
        assert_eq!(drawn(&store, &scope, &row), ["😂false"]);
        store.settle(&retract.ticket, Some((10, vec![])));
        assert!(drawn(&store, &scope, &row).is_empty());
        // A late reply to an older write cannot restore what a newer one cleared.
        let late = list(json!([{"emoji": "👍", "author": "user"}]));
        store.settle(&first.ticket, Some((10, late)));
        assert!(drawn(&store, &scope, &row).is_empty());
    }

    #[test]
    fn live_rows_use_newest_role_then_learn_their_row_id() {
        let (mut c, mut rx) = online(history());
        c.chat.begin("Again".into(), "sub-1".into());
        let view = c.view_id;
        let live = |c: &Client| *c.reaction_rows(view).unwrap().1.last().unwrap();
        let mut store = ReactionStore::default();
        let scope = c.reaction_rows(view).unwrap().0;
        // Mid-turn the newest stored user row may still be the previous prompt.
        assert_eq!(store.target(&scope, &live(&c)), None);
        assert!(store.begin(&scope, live(&c), "👍").is_none());
        c.chat.finish();
        let row = live(&c);
        let write = store.begin(&scope, row, "👍").unwrap();
        assert_eq!(write.target, ReactionTarget::Newest("user"));

        let reply = c.send_reaction(view, &write);
        let Ok(Command::Rpc { id, method, params }) = rx.try_recv() else {
            panic!("expected message.react");
        };
        assert_eq!(method, MESSAGE_REACT_METHOD);
        assert_eq!(
            params,
            json!({"session_id": "s1", "newest_role": "user", "emoji": "👍",
                "author": "user", "profile": "default"})
        );
        let ok = json!({"row_id": 12, "reactions": [{"emoji": "👍", "author": "user"}]});
        c.event(Event::Result { id, result: Ok(ok) });
        let parsed = parse_react_result(&reply.try_recv().unwrap().unwrap());
        store.settle(&write.ticket, parsed);
        assert_eq!(store.target(&scope, &row), Some(ReactionTarget::Row(12)));
        assert_eq!(drawn(&store, &scope, &row), ["👍true"]);

        // An unpersisted row that is not the newest of its role is not addressable.
        c.chat.push("user", "Newer".into());
        let rows = c.reaction_rows(view).unwrap().1;
        let fresh = ReactionStore::default();
        assert_eq!(fresh.target(&scope, &rows[rows.len() - 2]), None);

        c.chat.id = "s2".into();
        let gone = c.send_reaction(view, &write).try_recv().unwrap();
        assert!(gone.is_err() && rx.try_recv().is_err());
    }

    #[test]
    fn pushed_reactions_reach_known_and_live_rows_only_in_scope() {
        let (mut c, _rx) = online(history());
        let view = c.view_id;
        let mut store = ReactionStore::default();
        let known = push("s1", 11, "assistant");
        let known = c.reaction_event("event", &known).unwrap();
        assert_eq!(known.local_key, None);
        store.apply_event(known);
        let (scope, rows) = c.reaction_rows(view).unwrap();
        assert_eq!(drawn(&store, &scope, &rows[1]), ["👍false"]);

        c.chat.begin("Live".into(), "sub-1".into());
        let live = *c.reaction_rows(view).unwrap().1.last().unwrap();
        let event = c.reaction_event("event", &push("s1", 12, "user")).unwrap();
        assert_eq!(event.local_key, Some(live.key));
        store.apply_event(event);
        assert_eq!(drawn(&store, &scope, &live), ["👍false"]);
        assert_eq!(store.target(&scope, &live), Some(ReactionTarget::Row(12)));

        let mut foreign = push("s1", 11, "user");
        foreign["profile"] = json!("other");
        let mut malformed = push("s1", 11, "user");
        malformed["payload"]["reactions"] = json!("x");
        let unopened = push("s9", 11, "user");
        for bad in [foreign, malformed, unopened, push("", 11, "user")] {
            assert_eq!(c.reaction_event("event", &bad), None);
        }
        assert_eq!(c.reaction_event("other", &push("s1", 11, "user")), None);
        c.phase = Phase::Lost;
        assert_eq!(c.reaction_event("event", &push("s1", 11, "user")), None);
    }

    #[test]
    fn inbox_is_bounded_and_history_seeds_stored_reactions() {
        let (c, _rx) = online(history());
        let stored = json!([{"emoji": "❤️", "author": "user"}]);
        let page = json!({"messages": [
            {"row_id": 10, "display_metadata": {"reactions": stored}},
            {"row_id": 11, "display_metadata": json!({"reactions": stored}).to_string()},
            {"row_id": 12, "display_metadata": {"reactions": []}},
            {"row_id": 13},
        ]});
        let events = c.history_reactions(c.view_id, &page);
        let ids: Vec<_> = events.iter().map(|e| e.row_id).collect();
        assert_eq!(ids, [10, 11]);
        assert!(c.history_reactions(u64::MAX, &page).is_empty());

        let mut inbox = ReactionInbox::default();
        for (raw, want) in [("true", true), ("null", false), ("1", true)] {
            let raw: Value = serde_json::from_str(raw).unwrap();
            inbox.set_enabled(&json!({"message_reactions": raw}));
            assert_eq!(inbox.enabled, want);
        }
        for _ in 0..200 {
            inbox.extend(events.clone());
        }
        assert_eq!(inbox.take().1.len(), MAX_INBOX_EVENTS);
        assert_eq!(inbox.take(), (true, vec![]));
    }

    #[test]
    fn out_of_order_push_never_binds_idless_row_across_saved_neighbors() {
        let (mut c, _rx) = online(json!([{"role": "user", "text": "Old", "row_id": 100}]));
        let view = c.view_id;
        c.chat.begin("Busy".into(), "sub-1".into());
        c.chat.rows.last_mut().unwrap().key = 42;
        let (scope, rows) = c.reaction_rows(view).unwrap();
        let busy = rows[1];
        assert_eq!(busy.key, 42);

        let mut store = ReactionStore::default();
        let old = c.reaction_event("event", &push("s1", 9, "user")).unwrap();
        assert_eq!(old.local_key, None);
        store.apply_event(old);
        assert!(drawn(&store, &scope, &busy).is_empty());
        assert_eq!(store.target(&scope, &busy), None);
        let unloaded = ReactionRow {
            key: 0,
            durable: Some(9),
            newest: None,
        };
        assert_eq!(drawn(&store, &scope, &unloaded), ["👍false"]);
        assert_eq!(
            c.reaction_event("event", &push("s1", 100, "user"))
                .unwrap()
                .local_key,
            None
        );

        // A following saved row also blocks pushes with an equal or larger durable id.
        let mut after = Row::test("assistant", "Later");
        after.durable_id = Some(200);
        c.chat.rows.push(after);
        let eq_next = c.reaction_event("event", &push("s1", 200, "user")).unwrap();
        let high = c.reaction_event("event", &push("s1", 250, "user")).unwrap();
        assert_eq!((eq_next.local_key, high.local_key), (None, None));
        let mid = c.reaction_event("event", &push("s1", 150, "user")).unwrap();
        assert_eq!(mid.local_key, Some(42));
    }

    #[test]
    fn connect_loads_reaction_display_pref_from_full_config() {
        let connect_and_reply = |profile: &str, payload: Value| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut c = Client::new(tx);
            c.connect(Connection {
                url: "https://h.invalid".into(),
                token: "synthetic-tok".into(),
                profile: profile.into(),
                oauth: false,
            });
            c.event(Event::Connecting(String::new()));
            c.event(Event::Connected);
            assert!(!c.reactions.enabled);
            let mut full_id = None;
            while let Ok(cmd) = rx.try_recv() {
                if let Command::Rpc { id, method, params } = cmd
                    && method == "config.get"
                    && params["key"] == "full"
                {
                    assert_eq!(params["profile"], profile);
                    full_id = Some(id);
                }
            }
            let id = full_id.expect("expected config.get(full) on connect");
            c.event(Event::Result {
                id,
                result: Ok(payload),
            });
            c
        };
        let enabled = connect_and_reply(
            "qa",
            json!({"config": {"display": {"message_reactions": true}}}),
        );
        assert!(enabled.reactions.take().0);

        let disabled = connect_and_reply(
            "qa",
            json!({"config": {"display": {"message_reactions": false}}}),
        );
        assert!(!disabled.reactions.take().0);

        let foreign = connect_and_reply(
            "qa",
            json!({"profile": "other", "config": {"display": {"message_reactions": true}}}),
        );
        assert!(!foreign.reactions.take().0);
    }
}
