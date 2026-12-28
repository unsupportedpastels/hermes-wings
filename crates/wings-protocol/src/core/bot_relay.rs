//! Cross-connection bot relay RPCs (`bot_relay.*`) and `bot_relay.outbox.pending` push intake.
//! Mirrors Hermes Desktop `6ecdb1f` (`plugins/hermes-bots/relay.ts`, `relay-budget.ts`,
//! `api/canonical-protocol.ts`, `apps/shared/src/gateway-contract.openrpc.json`).
//! Note: wire `BOT_RELAY_DELIVER_METHOD` -> `RELAY_DELIVER_TIMEOUT` (1,500 s) in `transport.rs` (`RPC` is 120 s).
use super::super::{slash_exec::is_missing_method, *};
use async_channel::{Receiver, TryRecvError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fmt;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc::WeakUnboundedSender;
use {BotRelayDeliveryOutcome as Out, BotRelayError as E, BotRelayMethod as M};

pub const BOT_RELAY_ROSTER_SYNC_METHOD: &str = "bot_relay.roster.sync";
pub const BOT_RELAY_OUTBOX_DRAIN_METHOD: &str = "bot_relay.outbox.drain";
pub const BOT_RELAY_DELIVER_METHOD: &str = "bot_relay.deliver";
pub const BOT_RELAY_REPLY_METHOD: &str = "bot_relay.reply";
pub const BOT_RELAY_OUTBOX_PENDING_EVENT: &str = "bot_relay.outbox.pending";
/// Delivery & waiter budgets from `relay-budget.ts` (120 + 2*600 + 180 = 1,500 s).
pub const RELAY_DELIVER_TIMEOUT: Duration = Duration::from_secs(1_500);
pub const RELAY_REPLY_WAIT: Duration = Duration::from_secs(3_120);
pub const MAX_RELAY_AGENTS: usize = 1_024;
pub const MAX_RELAY_ENVELOPES: usize = 1_024;
const MAX_PENDING_SIGNALS: usize = 64;
const MAX_SLOT_RECORDS: usize = agents::MAX_AGENT_ROSTER;
const MAX_STORES: usize = 256;
const DISCONNECTED_UNKNOWN: &str = "Disconnected before reply; outcome unknown";
const RUNTIME_DRAINING_MSG: &str = "The gateway is draining. Try reconnecting shortly.";
type Res<T> = Result<T, E>;
type WireRx = Receiver<Result<Value, String>>;
type ParseFn<T> = fn(Value, &str, Option<&str>) -> Res<T>;
type WireState<T> = (WireRx, Option<String>, ParseFn<T>);
type Registry = Vec<(WeakUnboundedSender<Command>, BotRelayStore)>;

/// One of the four client-to-gateway `bot_relay.*` RPC methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BotRelayMethod {
    RosterSync = 0,
    OutboxDrain = 1,
    Deliver = 2,
    Reply = 3,
}
impl BotRelayMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RosterSync => BOT_RELAY_ROSTER_SYNC_METHOD,
            Self::OutboxDrain => BOT_RELAY_OUTBOX_DRAIN_METHOD,
            Self::Deliver => BOT_RELAY_DELIVER_METHOD,
            Self::Reply => BOT_RELAY_REPLY_METHOD,
        }
    }
    const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayAgentRow {
    pub profile: Option<String>,
    pub handle: Option<String>,
    pub connection_id: Option<String>,
    pub connection_label: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub online: Option<bool>,
    pub install: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BotRelayRosterSyncParams {
    pub profile: Option<String>,
    pub agents: Option<Vec<RelayAgentRow>>,
    pub desktop: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct BotRelayRosterSyncResult {
    pub count: u64,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BotRelayOutboxDrainParams {
    pub profile: Option<String>,
    pub desktop: Option<String>,
}
/// One queued cross-connection envelope claimed from a gateway's outbox.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayEnvelope {
    pub id: String,
    pub created_at: f64,
    pub from_profile: String,
    pub from_handle: String,
    pub target_connection: String,
    pub target_profile: String,
    pub target_handle: String,
    pub message: String,
    pub canonical_delivery_v1: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BotRelayOutboxDrainResult {
    pub envelopes: Vec<RelayEnvelope>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BotRelayDeliverParams {
    pub id: String,
    pub profile: String,
    pub message: String,
    pub from_profile: Option<String>,
    pub from_handle: Option<String>,
    pub from_connection: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct BotRelayDeliverResult {
    pub status: String,
    pub delivery_id: String,
    pub profile_home: String,
    pub session_id: String,
    pub admission_id: Option<String>,
    pub refused: Option<bool>,
    pub message: String,
    pub reply: Option<String>,
    pub retry_admission_id: Option<String>,
    pub error: Option<String>,
    pub reason: Option<String>,
    pub target_state: Option<String>,
}
/// Settlement classification for a `bot_relay.deliver` receipt (`relay.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BotRelayDeliveryOutcome {
    Settled {
        reply: String,
    },
    Failed {
        error: String,
        reason: Option<String>,
    },
    Pending {
        status: String,
        ambiguous: bool,
    },
    UnverifiedIdentity,
}
impl BotRelayDeliverResult {
    pub fn is_canonical_receipt(&self, id: &str) -> bool {
        let adm = self.admission_id.as_deref().is_some_and(|s| !s.is_empty());
        let refused = self.refused == Some(true) && self.status == "failed";
        !id.is_empty() && self.delivery_id == id && (adm || refused)
    }
    pub fn classify(&self, id: &str) -> Out {
        if !self.is_canonical_receipt(id) {
            return Out::UnverifiedIdentity;
        }
        match self.status.as_str() {
            "settled" => Out::Settled {
                reply: self.reply.clone().unwrap_or_default(),
            },
            "failed" => {
                let err = [&self.error, &self.reply]
                    .into_iter()
                    .find_map(|o| o.as_deref().filter(|s| !s.is_empty()))
                    .unwrap_or("delivery failed");
                Out::Failed {
                    error: err.into(),
                    reason: self.reason.clone(),
                }
            }
            s => Out::Pending {
                status: s.into(),
                ambiguous: s == "ambiguous",
            },
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BotRelayReplyParams {
    pub profile: Option<String>,
    pub id: String,
    pub reply: Option<String>,
    pub error: Option<String>,
    pub reason: Option<String>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct BotRelayReplyResult {
    pub ok: Option<bool>,
}
/// Coalesced `bot_relay.outbox.pending` push notification recorded for a live slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotRelayOutboxPending {
    pub slot: u64,
    pub profile: String,
    pub epoch: uuid::Uuid,
    pub connection_id: Option<String>,
    pub broadcast_id: Option<String>,
}
/// Connection identity captured at dispatch to reject stale or superseded replies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotRelayFence {
    pub method: M,
    pub slot: u64,
    pub profile: String,
    pub url: String,
    pub epoch: uuid::Uuid,
    pub rpc_id: u64,
    pub generation: u64,
}
/// Typed failure for `bot_relay.*` calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BotRelayError {
    Unsupported(String),
    InvalidParams(String),
    Offline(String),
    OutcomeUnknown(String),
    RuntimeDraining(String),
    Transport(String),
    Rejected(String),
    Malformed(String),
    Stale,
}
impl BotRelayError {
    /// Classifies an RPC error string, stripping trailing transport suffix markers.
    pub fn classify(raw: &str) -> Self {
        let mut t = raw.trim();
        while let Some(r) = t.strip_suffix(crate::api::ADMITTED_NOTHING) {
            t = r;
        }
        let (clean, draining) = crate::transport::strip_runtime_draining(t);
        let lo = clean.to_ascii_lowercase();
        let bad = "invalid_params|invalid params|extra inputs are not permitted|unexpected keyword|unknown field";
        let s = || clean.to_owned();
        let off = clean.starts_with("Offline.") || clean == "Not connected; request not sent";
        match clean {
            c if is_missing_method(c) => Self::Unsupported(s()),
            c if c.ends_with("outcome unknown") => Self::OutcomeUnknown(s()),
            c if draining || c == RUNTIME_DRAINING_MSG => Self::RuntimeDraining(s()),
            _ if off => Self::Offline(s()),
            c if crate::transport::gateway_failure_kind(c).is_some() => Self::Transport(s()),
            _ if bad.split('|').any(|n| lo.contains(n)) => Self::InvalidParams(s()),
            _ => Self::Rejected(s()),
        }
    }
    pub const fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported(_))
    }
    pub const fn is_invalid_params(&self) -> bool {
        matches!(self, Self::InvalidParams(_))
    }
    pub const fn should_retain_pin(&self) -> bool {
        !matches!(
            self,
            Self::Unsupported(_) | Self::InvalidParams(_) | Self::Rejected(_)
        )
    }
}
impl fmt::Display for BotRelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stale => "Stale bot relay reply ignored.",
            Self::Unsupported(m)
            | Self::InvalidParams(m)
            | Self::Offline(m)
            | Self::OutcomeUnknown(m)
            | Self::RuntimeDraining(m)
            | Self::Transport(m)
            | Self::Rejected(m)
            | Self::Malformed(m) => m,
        })
    }
}
impl std::error::Error for BotRelayError {}

/// Typed reply handle for an in-flight or locally refused `bot_relay.*` RPC.
pub struct BotRelayReply<T> {
    pub method: M,
    fence: Option<BotRelayFence>,
    inner: Result<WireState<T>, Receiver<E>>,
}
impl<T> BotRelayReply<T> {
    fn from_sent(
        method: M,
        did: Option<String>,
        sent: Res<(BotRelayFence, WireRx)>,
        p: ParseFn<T>,
    ) -> Self {
        let (fence, inner) = match sent {
            Ok((f, rx)) => (Some(f), Ok((rx, did, p))),
            Err(err) => {
                let (tx, rx) = async_channel::bounded(1);
                let _ = tx.try_send(err);
                (None, Err(rx))
            }
        };
        Self {
            method,
            fence,
            inner,
        }
    }
    pub fn fence(&self) -> Option<&BotRelayFence> {
        self.fence.as_ref()
    }
    pub async fn recv(self) -> Res<T> {
        let unk = || E::OutcomeUnknown(DISCONNECTED_UNKNOWN.into());
        match (self.inner, self.fence) {
            (Err(rx), _) => Err(rx.recv().await.unwrap_or_else(|_| unk())),
            (Ok((rx, did, f)), Some(fn_)) => {
                decode(rx.recv().await.ok(), &fn_.profile, did.as_deref(), f)
            }
            _ => Err(E::Stale),
        }
    }
    pub fn try_recv(&self) -> Res<Option<T>> {
        match (&self.inner, self.fence.as_ref()) {
            (Err(rx), _) => match rx.try_recv() {
                Ok(e) => Err(e),
                Err(TryRecvError::Empty) => Ok(None),
                Err(TryRecvError::Closed) => Err(E::Stale),
            },
            (Ok((rx, did, f)), Some(fn_)) => match rx.try_recv() {
                Ok(raw) => decode(Some(raw), &fn_.profile, did.as_deref(), *f).map(Some),
                Err(TryRecvError::Empty) => Ok(None),
                Err(TryRecvError::Closed) => Err(E::OutcomeUnknown(DISCONNECTED_UNKNOWN.into())),
            },
            _ => Err(E::Stale),
        }
    }
    /// Non-blocking poll guarded by `client`'s fence via [`Client::bot_relay_finish`].
    pub fn poll_with(&self, client: &mut Client) -> Res<Option<T>> {
        let Some(f) = self.fence.as_ref() else {
            return self.try_recv();
        };
        if !client.bot_relay_fence_current(f) {
            return Err(E::Stale);
        }
        match self.try_recv() {
            Ok(None) => Ok(None),
            Ok(Some(v)) => client.bot_relay_finish(f, Ok(v)).map(Some),
            Err(e) => client.bot_relay_finish(f, Err(e)).map(Some),
        }
    }
}

/// Validates the OpenRPC `desktop` relay-owner pattern (`^[0-9a-f]{32}$`).
pub fn is_valid_desktop_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
/// Translates `BotRelayDeliverParams` into `CanonicalBotDeliverParams` (`canonical-protocol.ts`).
pub fn canonical_deliver_params(p: &BotRelayDeliverParams) -> Value {
    let from = p.from_profile.as_deref().unwrap_or("").trim();
    let conn = p.from_connection.as_deref().unwrap_or("").trim();
    let raw_h = p.from_handle.as_deref().unwrap_or("").trim();
    let handle = raw_h.strip_prefix('@').unwrap_or(raw_h);
    let mut out = json!({"id": p.id, "profile": p.profile, "message": p.message});
    if from.is_empty() {
        return out;
    }
    let stamp_ch = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    let ok_h = |s: &str| {
        let b = s.as_bytes();
        (1..=64).contains(&b.len())
            && b[0].is_ascii_alphanumeric()
            && b[1..].iter().copied().all(stamp_ch)
    };
    if ok_h(handle) && ok_h(conn) {
        out["message"] = json!(qualify_stamp(&p.message, handle, conn, stamp_ch));
    }
    let id = if conn.is_empty() {
        format!("bot:{from}")
    } else {
        format!("bot:{conn}/{from}")
    };
    let name = if handle.is_empty() { from } else { handle };
    out["author"] = json!({"id": id, "name": name, "is_bot": true});
    out
}
fn qualify_stamp(msg: &str, handle: &str, conn: &str, is_ch: impl Fn(u8) -> bool) -> String {
    const PFX: &str = "Message from \u{1F916} ";
    let Some(rest) = msg.strip_prefix(PFX) else {
        return msg.into();
    };
    let Some(first) = rest.chars().next() else {
        return msg.into();
    };
    let mut pos = first.len_utf8();
    while let Some(rel) = rest[pos..].find(" (@") {
        let open = pos + rel + 3;
        let tail = &rest[open..];
        let n = tail.bytes().take_while(|&b| is_ch(b)).count();
        if n > 0 && tail[n..].starts_with("): ") {
            let cut = PFX.len() + open;
            return format!("{}{handle}@{conn}{}", &msg[..cut], &msg[cut + n..]);
        }
        pos = open;
    }
    msg.into()
}
fn valid_profile(s: &str) -> bool {
    !s.is_empty()
        && !matches!(s, "." | "..")
        && s.trim() == s
        && !s.contains(['/', '\\'])
        && !s.chars().any(char::is_control)
}
fn valid_id(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}
fn strip_nulls(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.retain(|_, x| !x.is_null());
            m.values_mut().for_each(strip_nulls);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}
fn check_json<T: Serialize>(
    p: &T,
    prof: Option<&str>,
    desk: Option<&str>,
    ok: bool,
    msg: &str,
) -> Res<Value> {
    let err = if prof.is_some_and(|x| !valid_profile(x)) {
        "Invalid relay profile name."
    } else if desk.is_some_and(|d| !is_valid_desktop_id(d)) {
        "Desktop id must be 32 lowercase hex chars."
    } else if !ok {
        msg
    } else {
        let mut v =
            serde_json::to_value(p).map_err(|_| E::InvalidParams("Serialize failed.".into()))?;
        strip_nulls(&mut v);
        return Ok(v);
    };
    Err(E::InvalidParams(err.into()))
}
fn tok(vals: &[&Value]) -> Option<String> {
    vals.iter()
        .filter_map(|v| v.as_str().map(str::trim))
        .find(|s| valid_id(s))
        .map(str::to_owned)
}
fn decode<T>(
    got: Option<Result<Value, String>>,
    prof: &str,
    did: Option<&str>,
    f: ParseFn<T>,
) -> Res<T> {
    let unk = || E::OutcomeUnknown(DISCONNECTED_UNKNOWN.into());
    let val = got.ok_or_else(unk)?.map_err(|m| E::classify(&m))?;
    if !val.is_object() || val.get("profile").is_some_and(|p| p != prof) {
        return Err(E::Malformed("Invalid or out-of-scope reply.".into()));
    }
    f(val, prof, did)
}
fn parse_json<T: DeserializeOwned>(v: Value, _: &str, _: Option<&str>) -> Res<T> {
    serde_json::from_value(v).map_err(|_| E::Malformed("Unexpected bot relay reply shape.".into()))
}
fn parse_drain(v: Value, prof: &str, _: Option<&str>) -> Res<BotRelayOutboxDrainResult> {
    let rows = v["envelopes"]
        .as_array()
        .ok_or_else(|| E::Malformed("Missing envelopes.".into()))?;
    if rows.len() > MAX_RELAY_ENVELOPES {
        return Err(E::Malformed("Too many relay envelopes.".into()));
    }
    let mut envelopes = Vec::with_capacity(rows.len());
    for row in rows {
        if row.get("profile").is_some_and(|p| p != prof) {
            return Err(E::Malformed("Envelope profile mismatch.".into()));
        }
        let env: RelayEnvelope = parse_json(row.clone(), "", None)?;
        if !env.id.trim().is_empty() {
            envelopes.push(env);
        }
    }
    Ok(BotRelayOutboxDrainResult { envelopes })
}
fn parse_deliver(v: Value, _: &str, did: Option<&str>) -> Res<BotRelayDeliverResult> {
    let r: BotRelayDeliverResult = parse_json(v, "", None)?;
    let no_opt = [&r.reply, &r.error, &r.admission_id]
        .iter()
        .all(|o| o.is_none());
    let empty = r.status.is_empty() && r.delivery_id.is_empty() && no_opt && r.refused.is_none();
    if empty || (!r.delivery_id.is_empty() && did.is_some_and(|w| r.delivery_id != w)) {
        return Err(E::Malformed("Empty or mismatched deliver reply.".into()));
    }
    Ok(r)
}

#[derive(Default)]
struct BotRelayStore {
    generation: u64,
    floor: u64,
    tick: u64,
    slots: HashMap<(u64, uuid::Uuid), (u8, u64, u64)>,
    pending: Vec<(BotRelayOutboxPending, String)>,
}
impl BotRelayStore {
    fn unsup(&self, k: (u64, uuid::Uuid), m: M) -> bool {
        self.slots.get(&k).is_some_and(|(b, _, _)| b & m.bit() != 0)
    }
    fn high_water(&self, k: (u64, uuid::Uuid)) -> u64 {
        self.slots.get(&k).map_or(self.floor, |&(_, n, _)| n)
    }
    fn push(&mut self, sig: BotRelayOutboxPending, url: String) {
        let dup = self.pending.iter().any(|(s, u)| {
            let b = sig.broadcast_id.is_some() && sig.broadcast_id == s.broadcast_id;
            let r = s.profile == sig.profile && *u == url && s.connection_id == sig.connection_id;
            s.slot == sig.slot && s.epoch == sig.epoch && (r || b)
        });
        if dup {
            return;
        }
        if self.pending.len() >= MAX_PENDING_SIGNALS {
            self.pending.remove(0);
        }
        self.pending.push((sig, url));
    }
}
fn reg_lock(c: &Client) -> (&Tx, std::sync::MutexGuard<'_, Registry>) {
    static REG: OnceLock<Mutex<Registry>> = OnceLock::new();
    let tx = c
        .parked
        .get(&0)
        .filter(|_| c.slot != 0)
        .map_or(&c.tx, |p| &p.tx);
    let g = REG
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    (tx, g)
}
fn has_tx(w: &WeakUnboundedSender<Command>, tx: &Tx) -> bool {
    w.upgrade().is_some_and(|u| u.same_channel(tx))
}
fn with_store<R>(c: &Client, f: impl FnOnce(Option<&BotRelayStore>) -> R) -> R {
    let (tx, g) = reg_lock(c);
    f(g.iter().find(|(w, _)| has_tx(w, tx)).map(|(_, s)| s))
}
fn with_store_mut<R>(c: &Client, f: impl FnOnce(&mut BotRelayStore) -> R) -> R {
    let (tx, mut g) = reg_lock(c);
    g.retain(|(w, _)| w.strong_count() > 0);
    if let Some((_, s)) = g.iter_mut().find(|(w, _)| has_tx(w, tx)) {
        return f(s);
    }
    if g.len() >= MAX_STORES {
        g.remove(0);
    }
    let idx = g.len();
    g.push((tx.downgrade(), BotRelayStore::default()));
    f(&mut g[idx].1)
}
fn conn_pair(c: Option<&Connection>) -> (&str, &str) {
    c.map_or(("default", ""), |c| (c.profile.as_str(), c.url.as_str()))
}

impl Client {
    fn relay_snap(&self, slot: u64) -> Option<(Phase, usize, &str, &str, uuid::Uuid)> {
        if slot == self.slot {
            let (p, u) = conn_pair(self.connection.as_ref());
            Some((self.phase, self.pending_starts, p, u, self.sidebar_epoch))
        } else {
            let pk = self.parked.get(&slot)?;
            let (p, u) = conn_pair(pk.connection.as_ref());
            Some((pk.phase, pk.pending_starts, p, u, pk.sidebar_epoch))
        }
    }
    fn relay_matches(&self, slot: u64, prof: &str, url: &str, ep: uuid::Uuid) -> bool {
        self.relay_snap(slot) == Some((Phase::Online, 0, prof, url, ep))
    }
    /// Returns the existing active or parked slot serving `profile`, without dialing.
    pub fn bot_relay_slot_for(&self, profile: &str) -> Option<u64> {
        if !valid_profile(profile) {
            return None;
        }
        if self.profile() == profile && (self.connection.is_some() || self.phase == Phase::Online) {
            return Some(self.slot);
        }
        self.parked.iter().find_map(|(&s, p)| {
            p.connection
                .as_ref()
                .is_some_and(|c| c.profile == profile)
                .then_some(s)
        })
    }
    pub fn bot_relay_is_unsupported(&self, slot: u64, method: M) -> bool {
        self.relay_snap(slot).is_some_and(|s| {
            with_store(self, |st| st.is_some_and(|x| x.unsup((slot, s.4), method)))
        })
    }
    pub fn bot_relay_fence_current(&self, f: &BotRelayFence) -> bool {
        self.relay_matches(f.slot, &f.profile, &f.url, f.epoch)
            && with_store(self, |st| {
                st.is_none_or(|s| {
                    s.generation == f.generation
                        && (f.method != M::RosterSync || f.rpc_id > s.high_water((f.slot, f.epoch)))
                })
            })
    }
    /// Settles a completed reply against `f`, rejecting stale replies and caching `-32601`.
    pub fn bot_relay_finish<T>(&mut self, f: &BotRelayFence, res: Res<T>) -> Res<T> {
        if !self.relay_matches(f.slot, &f.profile, &f.url, f.epoch) {
            return Err(E::Stale);
        }
        let (k, roster) = ((f.slot, f.epoch), f.method == M::RosterSync);
        let ok = with_store_mut(self, |s| {
            if s.generation != f.generation || (roster && f.rpc_id <= s.high_water(k)) {
                return false;
            }
            let mark = matches!(res, Err(E::Unsupported(_))) && (roster || f.rpc_id > s.floor);
            if (mark || res.is_ok()) && (roster || mark || s.slots.contains_key(&k)) {
                if !s.slots.contains_key(&k) && s.slots.len() >= MAX_SLOT_RECORDS {
                    s.slots
                        .retain(|x, _| self.relay_snap(x.0).is_some_and(|r| r.4 == x.1));
                    if s.slots.len() >= MAX_SLOT_RECORDS {
                        let up = |sl| {
                            self.relay_snap(sl)
                                .is_some_and(|r| r.0 == Phase::Online && r.1 == 0)
                        };
                        let ev = s
                            .slots
                            .iter()
                            .min_by_key(|(x, r)| (up(x.0), r.2, x.0))
                            .map(|(x, _)| *x);
                        if let Some(ev) = ev
                            && let Some(old) = s.slots.remove(&ev)
                        {
                            s.floor = s.floor.max(old.1);
                        }
                    }
                }
                s.tick += 1;
                let (mask, last, used) = s.slots.entry(k).or_insert((0, s.floor, 0));
                *used = s.tick;
                if mark {
                    *mask |= f.method.bit();
                } else {
                    *mask &= !f.method.bit();
                }
                if roster {
                    *last = f.rpc_id;
                }
            }
            true
        });
        if ok { res } else { Err(E::Stale) }
    }
    pub fn bot_relay_reset(&mut self) {
        with_store_mut(self, |s| {
            s.generation = s.generation.wrapping_add(1).max(1);
            (s.floor, s.tick) = (0, 0);
            s.slots.clear();
            s.pending.clear();
        });
    }
    fn dispatch(
        &mut self,
        m: M,
        target: Option<&str>,
        build: impl FnOnce(bool) -> Res<Value>,
    ) -> Res<(BotRelayFence, WireRx)> {
        let slot = match target {
            Some(p) => self
                .bot_relay_slot_for(p)
                .ok_or_else(|| E::Offline(format!("No socket for '{p}'.")))?,
            None => self.slot,
        };
        let old = self.slot;
        if !self.activate(slot) {
            return Err(E::Offline("Target relay slot unavailable.".into()));
        }
        let out = self.send_active(m, build);
        self.activate(old);
        out
    }
    fn send_active(
        &mut self,
        m: M,
        build: impl FnOnce(bool) -> Res<Value>,
    ) -> Res<(BotRelayFence, WireRx)> {
        if self.phase != Phase::Online || self.pending_starts > 0 {
            return Err(E::Offline("Offline. Reconnect to the gateway.".into()));
        }
        let (slot, epoch) = (self.slot, self.sidebar_epoch);
        let (unsup, generation) = with_store(self, |st| {
            st.map_or((false, 0), |s| (s.unsup((slot, epoch), m), s.generation))
        });
        if unsup {
            return Err(E::Unsupported(format!("{} not supported.", m.as_str())));
        }
        let params = build(self.reader.modern)?;
        let (profile, url) = (
            self.profile().to_owned(),
            conn_pair(self.connection.as_ref()).1.into(),
        );
        let rx = self.agent_rpc(Some(&profile), m.as_str(), params);
        if self.phase != Phase::Online || rx.is_closed() {
            return Err(E::Offline("Transport unavailable.".into()));
        }
        let rpc_id = self.next_id;
        Ok((
            BotRelayFence {
                method: m,
                slot,
                profile,
                url,
                epoch,
                rpc_id,
                generation,
            },
            rx,
        ))
    }
    fn send_json<T>(
        &mut self,
        m: M,
        prof: Option<&str>,
        body: Res<Value>,
        parse: ParseFn<T>,
    ) -> BotRelayReply<T> {
        let sent = body.and_then(|v| self.dispatch(m, prof, |_| Ok(v)));
        BotRelayReply::from_sent(m, None, sent, parse)
    }
    pub fn bot_relay_roster_sync(
        &mut self,
        p: &BotRelayRosterSyncParams,
    ) -> BotRelayReply<BotRelayRosterSyncResult> {
        let (prof, desk) = (p.profile.as_deref(), p.desktop.as_deref());
        let cap = p.agents.as_ref().map_or(0, Vec::len) <= MAX_RELAY_AGENTS;
        let body = check_json(p, prof, desk, cap, "Roster exceeds cap.");
        self.send_json(M::RosterSync, prof, body, parse_json)
    }
    pub fn bot_relay_outbox_drain(
        &mut self,
        p: &BotRelayOutboxDrainParams,
    ) -> BotRelayReply<BotRelayOutboxDrainResult> {
        let body = check_json(p, p.profile.as_deref(), p.desktop.as_deref(), true, "");
        self.send_json(M::OutboxDrain, p.profile.as_deref(), body, parse_drain)
    }
    pub fn bot_relay_deliver(
        &mut self,
        p: &BotRelayDeliverParams,
    ) -> BotRelayReply<BotRelayDeliverResult> {
        let prof = Some(p.profile.as_str());
        let body = check_json(p, prof, None, valid_id(&p.id), "Delivery id required.");
        let sent = body.and_then(|v| {
            self.dispatch(M::Deliver, prof, |m| {
                Ok(if m { canonical_deliver_params(p) } else { v })
            })
        });
        BotRelayReply::from_sent(M::Deliver, Some(p.id.clone()), sent, parse_deliver)
    }
    pub fn bot_relay_reply(
        &mut self,
        p: &BotRelayReplyParams,
    ) -> BotRelayReply<BotRelayReplyResult> {
        let prof = p.profile.as_deref();
        let body = check_json(p, prof, None, valid_id(&p.id), "Reply id required.");
        self.send_json(M::Reply, prof, body, parse_json)
    }
    /// Records `bot_relay.outbox.pending` on the active slot (wire via `self.bot_relay_event(method, params);`
    /// in `core/events.rs`; kept `pub` like `wake_word_event` until that glue lands for zero `dead_code`).
    pub fn bot_relay_event(&mut self, method: &str, params: &Value) {
        let (p, pl) = (params, &params["payload"]);
        let ok = self.pending_starts == 0
            && self.phase == Phase::Online
            && method == "event"
            && field(p, "type") == BOT_RELAY_OUTBOX_PENDING_EVENT
            && self.in_scope(p)
            && self.in_scope(pl);
        if !ok {
            return;
        }
        let cid = |v: &Value| tok(&[&v["connection_id"], &v["connectionId"]]);
        let sig = BotRelayOutboxPending {
            slot: self.slot,
            profile: self.profile().into(),
            epoch: self.sidebar_epoch,
            connection_id: cid(pl).or_else(|| cid(p)),
            broadcast_id: tok(&[&pl["broadcast_id"], &p["broadcast_id"]]),
        };
        let url = conn_pair(self.connection.as_ref()).1.into();
        with_store_mut(self, |s| s.push(sig, url));
    }
    /// Drains queued `bot_relay.outbox.pending` signals, dropping any whose slot/epoch is stale.
    pub fn take_bot_relay_outbox_pending(&mut self) -> Vec<BotRelayOutboxPending> {
        let all = with_store_mut(self, |s| std::mem::take(&mut s.pending));
        let keep = |(s, u): &(BotRelayOutboxPending, String)| {
            self.relay_matches(s.slot, &s.profile, u, s.epoch)
        };
        all.into_iter().filter(keep).map(|x| x.0).collect()
    }
}

#[cfg(test)]
#[path = "bot_relay_tests.rs"]
mod tests;
