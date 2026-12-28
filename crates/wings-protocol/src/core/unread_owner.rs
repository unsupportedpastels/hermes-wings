//! Owner-qualified Bot Chat unread markers and read-boundary reconciliation.
use super::*;
use crate::core::subagents::LiveWorkEntry as Work;
use crate::sidebar_model::{UnreadWrite as Guard, normalize_pin_connection_id as norm_c};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::WeakUnboundedSender;

pub use super::bot::{parse_latest_reply_id, warm_tab_covers_reply};
pub use crate::sidebar_model::normalize_pin_connection_id as normalize_connection_id;
type StrSet<'a> = HashSet<&'a str>;
pub const OWNER_MARKER: &str = "\u{0000}owner:";
const MAX_STORES: usize = 256;
pub type WorkMap = HashMap<String, Work>;
pub type OwnerRosterMap = HashMap<(String, String), WorkMap>;

pub fn owner_unread_id(id: &str, prof: &str, conn: &str) -> String {
    format!("{OWNER_MARKER}{}", json!([conn, prof, id]))
}
pub fn bot_unread_key(conn: Option<&str>, prof: &str) -> String {
    let c = conn.map(str::trim).filter(|s| !s.is_empty());
    format!("{}::{}", c.unwrap_or("legacy"), prof.trim())
}
pub fn normalize_profile(raw: &str) -> &str {
    let t = raw.trim();
    if t.is_empty() { "default" } else { t }
}
pub fn pin_guard_bucket(conn: &str, prof: &str) -> String {
    format!("{}::{}", norm_c(Some(conn)), normalize_profile(prof))
}
pub fn pin_guard_key(conn: &str, prof: &str, id: &str) -> String {
    format!("{}::{}", pin_guard_bucket(conn, prof), id.trim())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkerConnection {
    Bare,
    Scoped(String),
    Malformed,
}
fn decode_marker(prof: &str, id: &str) -> Result<(String, String), bool> {
    let rest = id.strip_prefix(OWNER_MARKER).ok_or(false)?;
    let Value::Array(p) = serde_json::from_str::<Value>(rest).map_err(|_| true)? else {
        return Err(true);
    };
    let [a, b, c] = p.as_slice() else {
        return Err(true);
    };
    let (Some(cn), Some(pr), Some(s)) = (a.as_str(), b.as_str(), c.as_str()) else {
        return Err(true);
    };
    (!cn.trim().is_empty() && !s.trim().is_empty() && pr == prof)
        .then(|| (cn.into(), s.into()))
        .ok_or(true)
}
/// Decodes a marker in `prof`'s bucket; malformed `OWNER_MARKER` entries never fall back.
pub fn marker_connection(prof: &str, id: &str) -> MarkerConnection {
    match decode_marker(prof, id) {
        Ok((c, _)) => MarkerConnection::Scoped(c),
        Err(false) => MarkerConnection::Bare,
        Err(true) => MarkerConnection::Malformed,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitUnreadMarkers {
    pub bare: Vec<String>,
    pub connections: Vec<String>,
}
pub fn split_unread_markers(prof: &str, ids: &[String]) -> SplitUnreadMarkers {
    let mut out = SplitUnreadMarkers::default();
    for id in ids {
        match marker_connection(prof, id) {
            MarkerConnection::Bare => out.bare.push(id.clone()),
            MarkerConnection::Scoped(c) => out.connections.push(c),
            MarkerConnection::Malformed => {}
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerScope {
    pub connection_id: String,
    pub profile: String,
    pub target_profile: Option<String>,
}
impl OwnerScope {
    pub fn new(c: &str, p: &str) -> Self {
        let (connection_id, profile) = (c.into(), p.into());
        Self {
            connection_id,
            profile,
            target_profile: None,
        }
    }
    pub fn effective_profile(&self) -> &str {
        self.target_profile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.profile)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotChatUnreadOwner {
    pub connection_id: String,
    pub profile: String,
    pub alias: String,
    pub id: String,
    pub tip: Option<String>,
    pub focused: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveBotTurn {
    pub root: String,
    pub revision: u64,
    pub polled: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CanonicalWatermark {
    pub tip: String,
    pub at: f64,
    pub count: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingWatermark {
    pub tip: String,
    pub count: Option<u64>,
    pub read: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RosterWatermark {
    pub last_active: f64,
    pub canonical: Option<CanonicalWatermark>,
    pub canonical_confirmed_empty: bool,
    pub pending: Option<PendingWatermark>,
    pub refreshing: Option<(String, u64)>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CanonicalSample {
    pub id: String,
    pub resolved_id: Option<String>,
    pub last_active: f64,
    pub message_count: Option<u64>,
    pub live_message_count: Option<u64>,
}
type Cs = CanonicalSample;
impl CanonicalSample {
    pub fn tip(&self) -> &str {
        self.resolved_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.id)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteTurnState {
    Working,
    NeedsInput,
    Unknown,
}
#[derive(Clone, Debug, PartialEq)]
pub enum LiveReadSample {
    TimedOut,
    Missing,
    Observed {
        chat: Cs,
        turn: Option<RemoteTurnState>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletionOutcome {
    ConsumedPolled,
    FocusedRead(String),
    MarkedLive(String),
    MarkedBare(String),
    Suppressed,
}

fn base_count(w: &RosterWatermark, tip: Option<&str>) -> Option<u64> {
    if w.canonical_confirmed_empty {
        return Some(0);
    }
    w.canonical
        .as_ref()
        .filter(|c| tip.is_none_or(|t| c.tip == t))
        .and_then(|c| c.count)
}
pub fn count_advanced(before: Option<&RosterWatermark>, tip: &str, count: Option<u64>) -> bool {
    matches!((before.and_then(|w| base_count(w, Some(tip))), count), (Some(b), Some(c)) if c > b)
}
pub fn reconciles_read(prev: Option<&RosterWatermark>, tip: &str, count: Option<u64>) -> bool {
    let Some(w) = prev else { return false };
    let Some(p) = w.pending.as_ref().filter(|p| p.read && p.tip == tip) else {
        return false;
    };
    let (Some(c), Some(b)) = (count, base_count(w, None)) else {
        return true;
    };
    let cap = b
        .saturating_add(2)
        .max(p.count.unwrap_or(0).saturating_add(1));
    w.canonical.as_ref().is_some_and(|x| x.tip != tip) || c <= cap
}
#[derive(Clone, Debug, Default)]
pub struct UnreadOwnerStore {
    pub markers: HashMap<String, Vec<String>>,
    pub transient: Vec<String>,
    pub mark_all_read_version: u64,
    pub last_read_at_ms: HashMap<String, i64>,
    pub guards: HashMap<String, Guard>,
    pub owners: Vec<BotChatUnreadOwner>,
    pub live_finishes: HashSet<String>,
    pub live_turns: HashMap<String, LiveBotTurn>,
    pub watermarks: HashMap<String, RosterWatermark>,
    pub roster_revision: u64,
    pub connection_revision: u64,
    pub read_revisions: HashMap<String, u64>,
    pub owner_rosters: OwnerRosterMap,
    pub active_connection_id: Option<String>,
    pub connection_installs: HashMap<String, String>,
    pub revision: u64,
    pub(super) suppress_settled: bool,
}
fn push_uniq(v: &mut Vec<String>, id: &str) {
    if !v.iter().any(|x| x == id) {
        v.push(id.into());
    }
}
fn scoped_marker(id: &str, prof: &str, conn: Option<&str>) -> Option<String> {
    let c = conn.filter(|c| !c.is_empty())?;
    (!prof.is_empty()).then(|| owner_unread_id(id, prof, c))
}
fn make_guard(conn: &str, prof: &str, value: bool, pending: bool, at_ms: i64) -> Guard {
    Guard {
        at_ms,
        value,
        pending,
        owner: Some(pin_guard_bucket(conn, prof)),
    }
}

impl UnreadOwnerStore {
    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
    pub fn advance_roster_revision(&mut self) -> u64 {
        self.roster_revision = self.roster_revision.wrapping_add(1);
        self.roster_revision
    }
    fn write_marker(&mut self, prof: &str, id: &str) {
        push_uniq(self.markers.entry(prof.into()).or_default(), id);
        push_uniq(&mut self.transient, id);
        self.bump();
    }
    fn remove_marker(&mut self, prof: &str, id: &str) -> bool {
        let mut rm = false;
        if let Some(b) = self.markers.get_mut(prof) {
            let n = b.len();
            b.retain(|x| x != id);
            rm = b.len() != n;
            if b.is_empty() {
                self.markers.remove(prof);
            }
        }
        let tn = self.transient.len();
        self.transient.retain(|x| x != id);
        if rm || self.transient.len() != tn {
            self.bump();
        }
        rm
    }
    pub fn set_bot_chat_unread_owners(&mut self, owners: Vec<BotChatUnreadOwner>) {
        if owners.is_empty() {
            self.live_finishes.clear();
        }
        self.owners = owners;
        self.bump();
    }
    pub fn upsert_bot_chat_owner(&mut self, o: BotChatUnreadOwner) {
        let key = (o.connection_id.as_str(), o.profile.as_str(), o.id.as_str());
        self.owners
            .retain(|c| (c.connection_id.as_str(), c.profile.as_str(), c.id.as_str()) != key);
        self.owners.push(o);
        self.bump();
    }
    fn owner_pos(&self, id: &str, o: &OwnerScope) -> Option<usize> {
        let p = o.effective_profile();
        self.owners.iter().position(|c| {
            c.connection_id == o.connection_id
                && (c.profile == p || c.alias == p)
                && (c.id == id || c.tip.as_deref() == Some(id))
        })
    }
    pub fn bot_chat_unread_owner(&self, id: &str, o: &OwnerScope) -> Option<&BotChatUnreadOwner> {
        self.owner_pos(id, o).map(|i| &self.owners[i])
    }
    pub fn has_owner_marker(&self, conn: &str, prof: &str, id: &str) -> bool {
        self.markers
            .get(prof)
            .is_some_and(|v| v.contains(&owner_unread_id(id, prof, conn)))
    }
    pub fn rotate_bot_chat_unread(&mut self, prev: &str, next: &str, o: &OwnerScope) -> bool {
        let ok = !prev.is_empty() && !next.is_empty() && prev != next;
        let Some(i) = ok.then(|| self.owner_pos(prev, o)).flatten() else {
            return false;
        };
        self.owners[i].tip = Some(next.into());
        let k = bot_unread_key(Some(&self.owners[i].connection_id), &self.owners[i].profile);
        let rev = self.advance_roster_revision();
        self.read_revisions.insert(k, rev);
        self.bump();
        true
    }
    pub fn begin_bot_chat_turn(&mut self, sid: &str, o: &OwnerScope) -> bool {
        self.last_read_at_ms.remove(sid);
        let Some(c) = self.bot_chat_unread_owner(sid, o).cloned() else {
            return false;
        };
        let k = bot_unread_key(Some(&c.connection_id), &c.profile);
        if let Some(w) = self.watermarks.get_mut(&k)
            && w.pending.as_ref().is_some_and(|p| p.read)
        {
            w.pending = None;
            w.refreshing = None;
        }
        let rev = self.advance_roster_revision();
        self.live_turns.insert(
            k,
            LiveBotTurn {
                root: c.id,
                revision: rev,
                polled: false,
            },
        );
        self.bump();
        true
    }
    pub fn record_polled_finish(&mut self, c: &str, p: &str, r: &str, rev: Option<u64>) -> bool {
        let Some(t) = self.live_turns.get_mut(&bot_unread_key(Some(c), p)) else {
            return false;
        };
        if t.root != r || rev.is_some_and(|v| v < t.revision) {
            return false;
        }
        t.polled = true;
        true
    }
    pub fn consume_polled_finish(&mut self, c: &str, p: &str, r: &str) -> bool {
        self.live_turns
            .remove(&bot_unread_key(Some(c), p))
            .is_some_and(|t| t.root == r && t.polled)
    }
    pub fn light_unread_completion(
        &mut self,
        id: &str,
        owner: Option<&OwnerScope>,
        hint: Option<&str>,
        focused: bool,
        now: i64,
    ) -> CompletionOutcome {
        use CompletionOutcome as O;
        if let Some(c) = owner
            .and_then(|o| self.bot_chat_unread_owner(id, o))
            .cloned()
        {
            if self.consume_polled_finish(&c.connection_id, &c.profile, &c.id) {
                return O::ConsumedPolled;
            }
            if c.focused {
                return O::FocusedRead(bot_unread_key(Some(&c.connection_id), &c.profile));
            }
            let m = owner_unread_id(&c.id, &c.profile, &c.connection_id);
            self.live_finishes.insert(m.clone());
            self.write_marker(&c.profile, &m);
            return O::MarkedLive(m);
        }
        if focused || now <= self.last_read_at_ms.get(id).copied().unwrap_or(-1) {
            return O::Suppressed;
        }
        let prof = hint
            .or_else(|| owner.map(|o| o.profile.as_str()))
            .unwrap_or("default");
        self.write_marker(normalize_profile(prof), id);
        O::MarkedBare(id.into())
    }
    pub fn mark_session_unread_finished(&mut self, id: &str, p: &str, c: Option<&str>) -> String {
        if let Some(m) = scoped_marker(id, p, c) {
            self.live_finishes.remove(&m);
            self.write_marker(p, &m);
            return m;
        }
        self.write_marker(normalize_profile(p), id);
        id.into()
    }
    pub fn ack_stored_session_id(
        &mut self,
        id: &str,
        p: &str,
        c: Option<&str>,
        at: Option<i64>,
    ) -> bool {
        if id.is_empty() {
            return false;
        }
        if let Some(ms) = at {
            let s = self.last_read_at_ms.entry(id.into()).or_insert(-1);
            *s = (*s).max(ms);
        }
        if let Some(m) = scoped_marker(id, p, c) {
            return self.remove_marker(p, &m) && self.live_finishes.remove(&m);
        }
        let _ = self.remove_marker(normalize_profile(p), id);
        false
    }
    pub fn mark_all_read(&mut self, all: bool, loaded: &[&str]) -> Vec<String> {
        self.mark_all_read_version = self.mark_all_read_version.wrapping_add(1);
        self.transient.clear();
        self.guards.retain(|_, g| !g.value);
        let mut acked = Vec::new();
        self.markers.retain(|p, ids| {
            let drop_b = all || loaded.contains(&p.as_str());
            ids.retain(|id| {
                if !id.starts_with(OWNER_MARKER) {
                    return !drop_b;
                }
                if self.live_finishes.remove(id) {
                    acked.push(id.clone());
                }
                false
            });
            !ids.is_empty()
        });
        self.bump();
        acked
    }
    pub fn reset_transient_for_switch(&mut self) {
        self.transient.clear();
        self.connection_revision = self.advance_roster_revision();
        self.bump();
    }
    pub fn recompute_unread(&mut self, sc: &StrSet, ld: &StrSet, mk: &[&str]) -> usize {
        let mut next = Vec::new();
        for id in self.markers.values().flatten() {
            if id.starts_with(OWNER_MARKER) {
                push_uniq(&mut next, id);
            }
        }
        mk.iter()
            .filter(|i| !sc.contains(**i))
            .for_each(|i| push_uniq(&mut next, i));
        for id in self.transient.iter().map(String::as_str) {
            if !id.starts_with(OWNER_MARKER) && !sc.contains(id) && !ld.contains(id) {
                push_uniq(&mut next, id);
            }
        }
        if self.transient != next {
            self.transient = next;
            self.bump();
        }
        self.transient.len()
    }
    pub fn forget_bot_chat_unread(&mut self, prof: &str, conn: &str) -> usize {
        let want = MarkerConnection::Scoped(conn.into());
        let mut doomed = HashSet::new();
        for id in self
            .markers
            .get(prof)
            .into_iter()
            .flatten()
            .chain(&self.transient)
        {
            if marker_connection(prof, id) == want {
                doomed.insert(id.clone());
            }
        }
        let refs: Vec<&str> = doomed.iter().map(String::as_str).collect();
        refs.iter().for_each(|id| {
            self.live_finishes.remove(*id);
        });
        self.forget_session_unread(&refs, Some(prof));
        let k = bot_unread_key(Some(conn), prof);
        self.live_turns.remove(&k);
        self.watermarks.remove(&k);
        self.read_revisions.remove(&k);
        self.owners
            .retain(|c| c.connection_id != conn || c.profile != prof);
        self.bump();
        doomed.len()
    }
    pub fn forget_session_unread(&mut self, cands: &[&str], prof: Option<&str>) {
        let ids: HashSet<&str> = cands.iter().copied().filter(|s| !s.is_empty()).collect();
        if ids.is_empty() {
            return;
        }
        self.markers.retain(|p, b| {
            if prof.is_none_or(|w| w == p) {
                b.retain(|x| !ids.contains(x.as_str()));
            }
            !b.is_empty()
        });
        self.transient.retain(|x| !ids.contains(x.as_str()));
        for id in ids {
            self.last_read_at_ms.remove(id);
        }
        self.bump();
    }
    pub fn predates_read(&self, conn: &str, prof: &str, rev: Option<u64>) -> bool {
        let rr = self
            .read_revisions
            .get(&bot_unread_key(Some(conn), prof))
            .copied()
            .unwrap_or(0);
        rev.is_some_and(|r| r < self.connection_revision.max(rr))
    }
    pub fn observe_canonical(&mut self, k: &str, ch: Option<&Cs>, act: f64, empty: bool) -> bool {
        let prev = self.watermarks.get(k).cloned();
        let pr = prev.as_ref();
        let at = ch.map_or(0.0, |c| c.last_active);
        let la = pr.map_or(0.0, |w| w.last_active).max(act).max(at);
        let prev_at = pr.and_then(|w| w.canonical.as_ref()).map_or(0.0, |b| b.at);
        let Some(s) = ch.filter(|c| !c.tip().is_empty() && at >= prev_at) else {
            let clr = empty && ch.is_none();
            let mut w = if clr {
                Default::default()
            } else {
                prev.unwrap_or_default()
            };
            w.canonical_confirmed_empty |= clr;
            w.last_active = la;
            self.watermarks.insert(k.into(), w);
            return false;
        };
        let tip = s.tip().to_owned();
        let had = pr.is_some_and(|w| w.canonical.is_some() || w.canonical_confirmed_empty);
        let pc = pr.and_then(|w| base_count(w, Some(&tip)));
        let count = pc
            .zip(s.message_count)
            .map(|(a, b)| a.max(b))
            .or(s.message_count)
            .or(pc);
        let can = CanonicalWatermark {
            tip: tip.clone(),
            at,
            count,
        };
        self.watermarks.insert(
            k.into(),
            RosterWatermark {
                last_active: la,
                canonical: Some(can),
                ..Default::default()
            },
        );
        let pend = pr
            .and_then(|w| w.pending.as_ref())
            .is_some_and(|p| p.tip == tip);
        let adv = pc
            .zip(s.message_count)
            .map_or((had && at > prev_at) || pend, |(p, c)| c > p);
        adv && !reconciles_read(pr, &tip, s.message_count)
    }
    pub fn observe_pending(&mut self, key: &str, pending: Option<PendingWatermark>, la: f64) {
        let mut w = self.watermarks.get(key).cloned().unwrap_or_default();
        if w.pending != pending {
            w.refreshing = None;
        }
        w.last_active = w.last_active.max(la);
        w.pending = pending;
        self.watermarks.insert(key.into(), w);
    }
    pub fn observe_live_read(&mut self, k: &str, tip: &str, rev: u64, o: LiveReadSample) -> bool {
        let floor = self.read_revisions.get(k).copied().unwrap_or(0);
        if tip.is_empty() || rev <= floor || self.live_turns.contains_key(k) {
            return false;
        }
        match o {
            LiveReadSample::TimedOut => {
                self.read_revisions.insert(k.into(), rev);
                let p = self.watermarks.get(k).and_then(|w| w.pending.as_ref());
                let count = p.filter(|p| p.tip == tip).and_then(|p| p.count);
                let next = PendingWatermark {
                    tip: tip.into(),
                    count,
                    read: true,
                };
                self.observe_pending(k, Some(next), 0.0);
                true
            }
            LiveReadSample::Observed { chat, turn }
                if chat.tip() == tip && matches!(turn, None | Some(RemoteTurnState::Unknown)) =>
            {
                self.read_revisions.insert(k.into(), rev);
                self.observe_canonical(k, Some(&chat), chat.last_active, false);
                true
            }
            _ => false,
        }
    }
    pub fn record_unread_guard(&mut self, c: &str, p: &str, id: &str, v: bool, q: bool, at: i64) {
        if id.trim().is_empty() {
            return;
        }
        self.guards
            .insert(pin_guard_key(c, p, id), make_guard(c, p, v, q, at));
        self.bump();
    }
    pub fn guards_for_connection(&self, conn: &str, at_ms: i64) -> HashMap<String, Guard> {
        let norm = norm_c(Some(conn));
        let pfx = format!("{norm}::");
        let mut out = HashMap::new();
        for (k, v) in &self.guards {
            if k.starts_with(&pfx) {
                out.insert(k.clone(), v.clone());
            }
        }
        for (prof, ids) in &self.markers {
            for id in ids {
                if let Ok((mc, mid)) = decode_marker(prof, id)
                    && norm_c(Some(&mc)) == norm
                {
                    out.entry(pin_guard_key(norm, prof, &mid))
                        .or_insert_with(|| make_guard(norm, prof, true, true, at_ms));
                }
            }
        }
        out
    }
}

type Reg = Vec<(WeakUnboundedSender<Command>, UnreadOwnerStore)>;
fn reg() -> &'static Mutex<Reg> {
    static R: OnceLock<Mutex<Reg>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(Vec::new()))
}
fn root_tx(c: &Client) -> &Tx {
    c.parked
        .get(&0)
        .filter(|_| c.slot != 0)
        .map_or(&c.tx, |p| &p.tx)
}
fn same(w: &WeakUnboundedSender<Command>, tx: &Tx) -> bool {
    w.upgrade().is_some_and(|u| u.same_channel(tx))
}
fn with_store<R>(c: &Client, f: impl FnOnce(&UnreadOwnerStore) -> R) -> R {
    static E: OnceLock<UnreadOwnerStore> = OnceLock::new();
    let (tx, g) = (root_tx(c), reg().lock().unwrap_or_else(|p| p.into_inner()));
    if let Some((_, s)) = g.iter().find(|(w, _)| same(w, tx)) {
        return f(s);
    }
    drop(g);
    f(E.get_or_init(UnreadOwnerStore::default))
}
fn with_store_mut<R>(c: &Client, f: impl FnOnce(&mut UnreadOwnerStore) -> R) -> R {
    let (tx, mut g) = (root_tx(c), reg().lock().unwrap_or_else(|p| p.into_inner()));
    g.retain(|(w, _)| w.strong_count() > 0);
    if let Some(i) = g.iter().position(|(w, _)| same(w, tx)) {
        return f(&mut g[i].1);
    }
    if g.len() >= MAX_STORES {
        g.remove(0);
    }
    g.push((tx.downgrade(), UnreadOwnerStore::default()));
    let i = g.len() - 1;
    f(&mut g[i].1)
}
fn inferred_conn(c: &Client) -> String {
    let u = c.gateway_url().unwrap_or("").trim();
    let loc = matches!(u.split_once("://"), Some(("http" | "ws", r)) if r.starts_with("127.0.0.1") || r.starts_with("localhost") || r.starts_with("[::1]"));
    if u.is_empty() || loc {
        "local".into()
    } else {
        u.into()
    }
}
fn rkey(c: &str, p: &str) -> (String, String) {
    (norm_c(Some(c)).into(), normalize_profile(p).into())
}

impl Client {
    pub fn set_unread_connection_id(&mut self, conn: Option<&str>) {
        let next = conn
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        with_store_mut(self, |s| {
            if s.active_connection_id != next {
                s.active_connection_id = next;
                s.bump();
            }
        });
    }
    pub fn unread_connection_id(&self) -> String {
        with_store(self, |s| s.active_connection_id.clone()).unwrap_or_else(|| inferred_conn(self))
    }
    pub fn unread_owner_revision(&self) -> u64 {
        with_store(self, |s| s.revision)
    }
    pub fn with_unread_owner<R>(&self, f: impl FnOnce(&UnreadOwnerStore) -> R) -> R {
        with_store(self, f)
    }
    pub fn with_unread_owner_mut<R>(&mut self, f: impl FnOnce(&mut UnreadOwnerStore) -> R) -> R {
        with_store_mut(self, f)
    }
    pub fn forget_bot_chat_unread(&mut self, prof: &str, conn: &str) -> usize {
        with_store_mut(self, |s| s.forget_bot_chat_unread(prof, conn))
    }
    pub fn rotate_bot_chat_unread(&mut self, c: &str, p: &str, a: &str, b: &str) -> bool {
        let o = OwnerScope::new(c, p);
        with_store_mut(self, |s| s.rotate_bot_chat_unread(a, b, &o))
    }
    pub fn owner_unread_guards(&self, conn: &str, now: i64) -> HashMap<String, Guard> {
        with_store(self, |s| s.guards_for_connection(conn, now))
    }
    fn remote_conn<'a>(&self, conn: Option<&'a str>) -> Option<&'a str> {
        let c = conn.map(str::trim).filter(|s| !s.is_empty())?;
        (norm_c(Some(c)) != norm_c(Some(&self.unread_connection_id()))).then_some(c)
    }
    pub(super) fn profile_roster_owner(&self, c: Option<&str>, p: &str) -> Option<WorkMap> {
        match self.remote_conn(c) {
            Some(rc) => with_store(self, |s| s.owner_rosters.get(&rkey(rc, p)).cloned()),
            None => self.profile_roster(p).cloned(),
        }
    }
    pub(super) fn roster_entry_for_tab_owner_impl(&self, t: &Tab, c: Option<&str>) -> Option<Work> {
        let Some(rc) = self.remote_conn(c) else {
            return self.roster_entry_for_tab(t);
        };
        let k = rkey(rc, &t.profile);
        with_store(self, |s| {
            let m = s.owner_rosters.get(&k)?;
            m.get(&t.chat.stored).or_else(|| m.get(&t.chat.id)).cloned()
        })
    }
    pub fn set_owner_roster_entries(&mut self, c: &str, p: &str, e: WorkMap) {
        let k = rkey(c, p);
        with_store_mut(self, |s| {
            if e.is_empty() {
                s.owner_rosters.remove(&k);
            } else {
                s.owner_rosters.insert(k, e);
            }
            s.bump();
        });
    }
    pub(super) fn sync_tab_unread_owner(&mut self, prof: &str, sid: &str, unread: bool) {
        let mut roots = Vec::new();
        for t in &mut self.tabs {
            if t.profile == prof && t.owns_session(sid) {
                t.unread = unread;
                if let Some(r) = t.bot_root.as_deref().filter(|r| !r.is_empty()) {
                    roots.push(r.to_owned());
                }
            }
        }
        let conn = self.unread_connection_id();
        let d = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = i64::try_from(d.unwrap_or_default().as_millis()).unwrap_or(i64::MAX);
        with_store_mut(self, |s| {
            s.record_unread_guard(&conn, prof, sid, unread, false, now);
            for r in &roots {
                if unread {
                    s.mark_session_unread_finished(r, prof, Some(&conn));
                } else {
                    s.ack_stored_session_id(r, prof, Some(&conn), Some(now));
                }
            }
            if !unread && roots.is_empty() {
                s.ack_stored_session_id(sid, prof, None, Some(now));
            }
        });
    }
    pub(super) fn forget_removed_session_unread(&mut self, p: &str, sid: &str, roots: &[String]) {
        let conn = self.unread_connection_id();
        with_store_mut(self, |s| {
            let mut doomed = vec![sid.to_owned()];
            doomed.extend(roots.iter().map(|r| owner_unread_id(r, p, &conn)));
            let r: Vec<&str> = doomed.iter().map(String::as_str).collect();
            s.forget_session_unread(&r, Some(p));
            for id in &doomed {
                s.live_finishes.remove(id);
            }
            s.guards.remove(&pin_guard_key(&conn, p, sid));
        });
    }
}

#[path = "unread_owner_hooks.rs"]
mod hooks;

#[cfg(test)]
#[path = "unread_owner_tests.rs"]
mod tests;
