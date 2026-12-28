//! Window glue for the pin-intent journal: persisted edits, serialized writes,
//! route-locked retries, and archive cleanup shared by every window.

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::LiveState;
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::live_project::pinned as lp;
use crate::prefs;
use crate::tab_menu_glue::owner_collisions as oc;
use crate::upstream::bridge_ops::themes::{
    ensure_private_dir, is_invalid_file_tail, is_real_dir, open_regular_readonly,
};
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;
use gpui::{App, BorrowAppContext, Context, EntityId, Global, Window};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wings_protocol::pin_sync::{
    CapturedPinEdits, MAX_PIN_INTENTS, PinIntent, PinJournal, PinOwner,
};
use wings_protocol::sidebar_model::pin_intent_key;
use wings_shell::model::ToastTone;

const JOURNAL_FILE_NAME: &str = "wings-pin-intents.json";
const JOURNAL_LOCK_NAME: &str = "wings-pin-intents.lock";
const MAX_JOURNAL_BYTES: u64 = 512 * 1024;
const MAX_IN_FLIGHT: usize = 4;
const RETRY_BASE: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(300);
/// `http_proxy` transport failures: the gateway may never have seen the write.
const TRANSPORT_ERRORS: [&str; 5] = [
    "proxy request timed out",
    "proxy request failed",
    "proxy connection reset",
    "proxy connection refused",
    "failed reading response body",
];
const RETRYABLE_STATUS: [&str; 5] = ["408", "429", "502", "503", "504"];

type C<'a> = Context<'a, WingsWorkspace>;
#[cfg(test)]
type ReadHook = Box<dyn FnOnce() + Send>;

struct Backoff {
    rev: u64,
    failures: u32,
    due: Instant,
    token: u64,
}

#[derive(Clone, PartialEq, Eq)]
enum JournalOp {
    RecordLocked {
        ids: Vec<String>,
        intent: PinIntent,
        owner: PinOwner,
    },
    Settle {
        id: String,
        owner: PinOwner,
        rev: u64,
    },
    SettleCaptured(CapturedPinEdits),
}

enum ReadState {
    Loaded(PinJournal),
    Missing,
    Invalid,
}

struct JournalLock(File);

impl Drop for JournalLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// App-wide journal, in-flight writes, and retry backoff keyed by locked route.
struct PinSync {
    journal: PinJournal,
    path: Option<PathBuf>,
    pending_ops: Vec<JournalOp>,
    in_flight: HashSet<String>,
    backoff: HashMap<String, Backoff>,
    next_timer_token: u64,
    #[cfg(test)]
    fail_next_write: bool,
    #[cfg(test)]
    after_lock_read: Option<ReadHook>,
}

impl Global for PinSync {}

impl Default for PinSync {
    fn default() -> Self {
        Self::load(prefs::default_path().map(|p| p.with_file_name(JOURNAL_FILE_NAME)))
    }
}

impl PinSync {
    fn load(path: Option<PathBuf>) -> Self {
        let mut sync = Self {
            journal: PinJournal::default(),
            path,
            pending_ops: Vec::new(),
            in_flight: HashSet::new(),
            backoff: HashMap::new(),
            next_timer_token: 0,
            #[cfg(test)]
            fail_next_write: false,
            #[cfg(test)]
            after_lock_read: None,
        };
        sync.refresh();
        sync
    }

    /// Reloads the shared disk journal, re-applying any unsaved local deltas and
    /// flushing them under the cross-process lock when pending.
    fn refresh(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if !self.pending_ops.is_empty()
            && let Ok(lock) = lock_journal(&path)
        {
            self.commit_locked(&path, lock, |_| ((), None));
            return;
        }
        let Some(parent) = path.parent().filter(|p| is_real_dir(p)) else {
            return;
        };
        let lock_path = parent.join(JOURNAL_LOCK_NAME);
        let has_lock = fs::symlink_metadata(&lock_path).is_ok();
        let has_journal = fs::symlink_metadata(&path).is_ok();
        if !has_lock && !has_journal {
            self.journal.adopt(PinJournal::default());
            replay_ops(&self.pending_ops, &mut self.journal);
            self.prune_backoff();
            return;
        }
        let _lock = has_lock
            .then(|| lock_journal_shared(&lock_path).ok())
            .flatten();
        match read_journal_state(&path) {
            ReadState::Loaded(stored) => {
                self.journal.adopt(stored);
                replay_ops(&self.pending_ops, &mut self.journal);
            }
            ReadState::Missing => {
                self.journal.adopt(PinJournal::default());
                replay_ops(&self.pending_ops, &mut self.journal);
            }
            ReadState::Invalid => {}
        }
        self.prune_backoff();
    }

    fn record_locked(
        &mut self,
        ids: &[String],
        pinned: bool,
        owner: &PinOwner,
        now: u64,
    ) -> Option<PinIntent> {
        let sid = ids.first().cloned()?;
        self.commit(|j| {
            let rev = j.record(ids, pinned, owner, now);
            j.lock_route(&sid, owner, rev);
            let intent = j.find(&sid, owner).cloned();
            let op = intent.clone().map(|intent| JournalOp::RecordLocked {
                ids: ids.to_vec(),
                intent,
                owner: owner.clone(),
            });
            (intent, op)
        })
    }

    fn settle(&mut self, id: &str, owner: &PinOwner, rev: u64) -> bool {
        self.commit(|j| {
            let changed = j.settle(id, owner, rev);
            let op = changed.then(|| JournalOp::Settle {
                id: id.to_owned(),
                owner: owner.clone(),
                rev,
            });
            (changed, op)
        })
    }

    fn settle_captured(&mut self, edits: &CapturedPinEdits) -> bool {
        self.commit(|j| {
            let changed = edits.settle(j);
            let op = changed.then(|| JournalOp::SettleCaptured(edits.clone()));
            (changed, op)
        })
    }

    /// Serializes read, revision allocation/mutation, and atomic replace across
    /// processes; failed writes keep only the unapplied delta so newer disk edits survive.
    fn commit<R>(&mut self, apply: impl FnOnce(&mut PinJournal) -> (R, Option<JournalOp>)) -> R {
        let Some(path) = self.path.clone() else {
            let (out, _) = apply(&mut self.journal);
            self.prune_backoff();
            return out;
        };
        let Ok(lock) = lock_journal(&path) else {
            let (out, op) = apply(&mut self.journal);
            if let Some(op) = op {
                self.push_pending(op);
            }
            self.prune_backoff();
            return out;
        };
        self.commit_locked(&path, lock, apply)
    }

    fn commit_locked<R>(
        &mut self,
        path: &Path,
        _lock: JournalLock,
        apply: impl FnOnce(&mut PinJournal) -> (R, Option<JournalOp>),
    ) -> R {
        let mut candidate = self.journal.clone();
        let (disk_intents, apply_pending, force_pending_write) = match read_journal_state(path) {
            ReadState::Loaded(stored) => {
                let disk = stored.intents().to_vec();
                candidate.adopt(stored);
                (disk, true, false)
            }
            ReadState::Missing => {
                candidate.adopt(PinJournal::default());
                (Vec::new(), true, false)
            }
            ReadState::Invalid => {
                let prev = candidate.intents().to_vec();
                (prev, false, true)
            }
        };
        #[cfg(test)]
        if let Some(hook) = self.after_lock_read.take() {
            hook();
        }
        if apply_pending {
            replay_ops(&self.pending_ops, &mut candidate);
        }
        let (out, op) = apply(&mut candidate);
        let changed = disk_intents.as_slice() != candidate.intents()
            || (force_pending_write && !self.pending_ops.is_empty());
        let wrote = !changed || self.persist(path, &candidate).is_ok();
        self.journal = candidate;
        if wrote {
            self.pending_ops.clear();
        } else if let Some(op) = op {
            self.push_pending(op);
        }
        self.prune_backoff();
        out
    }

    fn persist(&mut self, path: &Path, journal: &PinJournal) -> io::Result<()> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_write) {
            return Err(io::Error::other("injected journal write failure"));
        }
        write_journal(path, journal)
    }

    fn push_pending(&mut self, op: JournalOp) {
        match &op {
            JournalOp::RecordLocked { ids, intent, owner } => {
                self.pending_ops.retain(|p| {
                    !matches!(p, JournalOp::RecordLocked { intent: o, .. }
                        if ids.contains(&o.id) && o.matches_owner(owner) && o.rev <= intent.rev)
                });
                self.pending_ops.push(op);
            }
            JournalOp::Settle { id, owner, rev } => {
                let before = self.pending_ops.len();
                self.pending_ops.retain(|p| {
                    !matches!(p, JournalOp::RecordLocked { intent: i, .. }
                        if i.id == *id && i.rev == *rev && i.matches_owner(owner))
                });
                if self.pending_ops.len() == before && !self.pending_ops.contains(&op) {
                    self.pending_ops.push(op);
                }
            }
            JournalOp::SettleCaptured(_) if !self.pending_ops.contains(&op) => {
                self.pending_ops.push(op);
            }
            JournalOp::SettleCaptured(_) => {}
        }
        let cap = MAX_PIN_INTENTS.saturating_mul(2);
        if self.pending_ops.len() > cap {
            self.pending_ops.drain(..self.pending_ops.len() - cap);
        }
    }

    fn prune_backoff(&mut self) {
        self.backoff.retain(|key, b| {
            self.journal.intents().iter().any(|edit| {
                edit.rev == b.rev
                    && edit.route().is_some_and(|r| {
                        let owner = PinOwner::new(r.connection_id.as_deref(), &r.profile);
                        route_key(&owner, &edit.id) == *key
                    })
            })
        });
    }

    /// Reserves the write slot for `key`, refusing while an older write is out.
    fn begin(&mut self, key: &str) -> bool {
        self.in_flight.len() < MAX_IN_FLIGHT && self.in_flight.insert(key.to_owned())
    }

    fn is_due(&self, key: &str, now: Instant) -> bool {
        self.backoff.get(key).is_none_or(|b| now >= b.due)
    }

    /// Marks the scheduled retry as due only when the exact revision, deadline,
    /// and timer token that spawned the timer are still active.
    fn wake_backoff(&mut self, key: &str, rev: u64, due: Instant, tok: u64, now: Instant) -> bool {
        match self.backoff.get_mut(key) {
            Some(b) if b.rev == rev && b.due == due && b.token == tok => {
                b.due = b.due.min(now);
                true
            }
            _ => false,
        }
    }

    #[cfg(test)]
    fn finish(&mut self, write: &Write, result: &Result<bool, String>) -> Next {
        self.finish_reply(write, result).0
    }

    /// A superseded reply frees the slot but cannot publish a value to other windows.
    fn finish_reply(&mut self, write: &Write, result: &Result<bool, String>) -> (Next, bool) {
        self.in_flight.remove(&write.key);
        self.refresh();
        let current = self.journal.find(&write.id, &write.owner);
        let stale = current.is_none_or(|edit| edit.rev != write.rev);
        let error = result.as_ref().err();
        if let Some(e) = error.filter(|e| !stale && is_retryable(e)) {
            let prev = self.backoff.get(&write.key).filter(|b| b.rev == write.rev);
            let failures = prev.map_or(0, |b| b.failures);
            let delay = RETRY_BASE
                .saturating_mul(1 << failures.min(6))
                .min(RETRY_MAX);
            let (failures, due) = (failures.saturating_add(1), Instant::now() + delay);
            self.next_timer_token = self.next_timer_token.wrapping_add(1);
            let token = self.next_timer_token;
            let entry = Backoff {
                rev: write.rev,
                failures,
                due,
                token,
            };
            self.backoff.insert(write.key.clone(), entry);
            eprintln!("hermes-wings: pin update will be retried: {e}");
            return (Next::RetryAfter { delay, due, token }, false);
        }
        if self
            .backoff
            .get(&write.key)
            .is_some_and(|b| b.rev == write.rev)
        {
            self.backoff.remove(&write.key);
        }
        let settled = self.settle(&write.id, &write.owner, write.rev);
        let next = match error {
            Some(e) if settled => Next::Rejected(e.clone()),
            _ => Next::Settled,
        };
        (next, settled)
    }
}

/// One dispatched write, identified by its locked route and revision.
struct Write {
    key: String,
    id: String,
    rev: u64,
    owner: PinOwner,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Settled,
    RetryAfter {
        delay: Duration,
        due: Instant,
        token: u64,
    },
    Rejected(String),
}

fn replay_ops(ops: &[JournalOp], journal: &mut PinJournal) {
    for op in ops {
        match op {
            JournalOp::RecordLocked { ids, intent, owner } => {
                journal.merge_pending(ids, intent.clone(), owner);
            }
            JournalOp::Settle { id, owner, rev } => {
                journal.settle(id, owner, *rev);
            }
            JournalOp::SettleCaptured(edits) => {
                edits.settle(journal);
            }
        }
    }
}

#[cfg(unix)]
fn open_nofollow() -> i32 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => 0x0100,
        ("linux", "aarch64" | "arm" | "powerpc" | "powerpc64") => 0o100000,
        ("linux", "x86_64" | "x86" | "riscv64" | "loongarch64" | "s390x") => 0o400000,
        _ => 0,
    }
}

fn lock_journal(path: &Path) -> io::Result<JournalLock> {
    let inv = |m: &str| io::Error::new(ErrorKind::InvalidInput, m);
    if !path.is_absolute() || is_invalid_file_tail(path) {
        return Err(inv("journal path is invalid"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| inv("journal path has no parent"))?;
    ensure_private_dir(parent).map_err(|m| inv(&m))?;
    let lock_path = parent.join(JOURNAL_LOCK_NAME);
    if let Ok(meta) = fs::symlink_metadata(&lock_path)
        && !meta.file_type().is_file()
    {
        return Err(inv("journal lock is not a regular file"));
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        let nofollow = open_nofollow();
        if nofollow != 0 {
            opts.custom_flags(nofollow);
        }
    }
    let file = opts.open(&lock_path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(inv("journal lock is not a regular file"));
    }
    file.lock()?;
    Ok(JournalLock(file))
}

fn lock_journal_shared(lock_path: &Path) -> io::Result<JournalLock> {
    let (file, _) = open_regular_readonly(lock_path)?;
    file.lock_shared()?;
    Ok(JournalLock(file))
}

fn read_journal_state(path: &Path) -> ReadState {
    let (file, len) = match open_regular_readonly(path) {
        Ok(pair) => pair,
        Err(e) if e.kind() == ErrorKind::NotFound => return ReadState::Missing,
        Err(_) => return ReadState::Invalid,
    };
    let mut buf = Vec::new();
    let ok = len <= MAX_JOURNAL_BYTES
        && file
            .take(MAX_JOURNAL_BYTES + 1)
            .read_to_end(&mut buf)
            .is_ok()
        && buf.len() as u64 <= MAX_JOURNAL_BYTES;
    if !ok {
        return ReadState::Invalid;
    }
    match serde_json::from_slice::<Value>(&buf) {
        Ok(value) => ReadState::Loaded(PinJournal::from_json(&value)),
        Err(_) => ReadState::Invalid,
    }
}

#[cfg(test)]
fn read_journal(path: &Path) -> Option<PinJournal> {
    match read_journal_state(path) {
        ReadState::Loaded(journal) => Some(journal),
        ReadState::Missing | ReadState::Invalid => None,
    }
}

fn write_journal(path: &Path, journal: &PinJournal) -> io::Result<()> {
    let body = serde_json::to_vec(&journal.to_json())?;
    crate::upstream::connection_store::atomic_write_0600(path, &body)
}

fn is_retryable(err: &str) -> bool {
    TRANSPORT_ERRORS.contains(&err)
        || err
            .rsplit_once("returned HTTP ")
            .is_some_and(|(_, code)| RETRYABLE_STATUS.contains(&code))
}

fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn owner_of(ws: &WingsWorkspace, profile: &str) -> PinOwner {
    PinOwner::new(Some(&ws.workspace.connection_id), norm_profile(profile))
}

/// Returns `sid` followed by every other id its conversation can be pinned under.
pub(crate) fn conversation_ids(live: &LiveState, profile: &str, sid: &str) -> Vec<String> {
    let target = norm_profile(profile);
    let listed = live.dirty_refresh.session_meta.for_profile(target).iter();
    let paged = live.cached_project_sessions.iter();
    let paged = paged.filter(|((p, _), _)| norm_profile(p) == target);
    let mut ids = vec![sid.to_owned()];
    for row in listed.chain(paged.flat_map(|(_, rows)| rows)) {
        if row.id == sid || row.pin_id() == sid || row.lineage_ids.iter().any(|id| id == sid) {
            let lineage = row.lineage_ids.iter().map(String::as_str);
            for id in [row.id.as_str(), row.pin_id()].into_iter().chain(lineage) {
                if !id.trim().is_empty() && !ids.iter().any(|known| known == id) {
                    ids.push(id.to_owned());
                }
            }
        }
    }
    ids
}

/// Journals the edit, shows it immediately, and sends it along its locked route.
pub(crate) fn set_pin(
    ws: &mut WingsWorkspace,
    profile: &str,
    sid: &str,
    pinned: bool,
    _w: &mut Window,
    cx: &mut C<'_>,
) {
    let closed = ws.workspace.sidebar.close_filter_menu();
    if ws.secondary.upstream().http_client().is_none() {
        if closed {
            cx.notify();
        }
        return;
    }
    let owner = owner_of(ws, profile);
    let ids = conversation_ids(&ws.live, profile, sid);
    let intent = cx.update_default_global::<PinSync, _>(|sync, _| {
        sync.backoff.remove(&route_key(&owner, sid));
        sync.record_locked(&ids, pinned, &owner, now_ms())
    });
    let act = &ws.workspace.active_profile;
    lp::apply_cached_pin_value(&mut ws.live, act, profile, sid, pinned);
    if let Some(intent) = intent {
        dispatch(ws, &intent, cx);
    }
    // Only the cached pin changed. A full sync would follow the globally selected
    // tab and start unrelated reads instead of keeping this window's chat.
    project_client_guarded(ws, cx);
    cx.notify();
}

fn route_key(owner: &PinOwner, sid: &str) -> String {
    pin_intent_key(owner.connection_id.as_deref(), Some(&owner.profile), sid)
}

/// Sends `intent` when this window's gateway is its locked destination and the
/// exact revision is still present in the refreshed journal.
fn dispatch(ws: &WingsWorkspace, intent: &PinIntent, cx: &mut C<'_>) {
    let connection_id = ws.workspace.connection_id.as_str();
    let route = intent
        .route()
        .filter(|r| r.is_served_by(Some(connection_id)));
    let (Some(route), Some(http)) = (route, ws.secondary.upstream().http_client()) else {
        return;
    };
    let owner = PinOwner::new(route.connection_id.as_deref(), &route.profile);
    let write = Write {
        key: route_key(&owner, &intent.id),
        id: intent.id.clone(),
        rev: intent.rev,
        owner,
    };
    let claimed = cx.update_default_global::<PinSync, _>(|sync, _| {
        sync.refresh();
        let current = sync
            .journal
            .find(&write.id, &write.owner)
            .is_some_and(|edit| edit.rev == write.rev);
        current && sync.begin(&write.key)
    });
    if !claimed {
        return;
    }
    let scope = windows::started(ws, &write, cx);
    let (gen_id, pinned) = (ws.live.connection_generation, intent.pinned);
    let (profile, sid) = (route.profile, intent.id.clone());
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name("wings-pin-toggle".into());
    let _ = b.spawn(move || tx.send_blocking(oc::send_pin(&http, &profile, &sid, pinned)));
    cx.spawn(async move |weak, cx| {
        let closed = Err("Pin update did not complete.".into());
        let result = rx.recv().await.unwrap_or(closed);
        // Settled outside the window so closing it cannot strand the write slot.
        let next = cx.update(|cx: &mut App| {
            let (next, settled) = cx
                .update_default_global::<PinSync, _>(|sync, _| sync.finish_reply(&write, &result));
            let value = settled.then(|| result.as_ref().copied().unwrap_or(!pinned));
            windows::finished(weak.entity_id(), scope.as_ref(), &write, value, cx);
            next
        });
        match &next {
            Next::Rejected(e) => {
                let _ = weak.update(cx, |ws, cx| {
                    finish_pin_err(ws, gen_id, (&write.owner.profile, &write.id, pinned), e, cx);
                });
            }
            Next::Settled | Next::RetryAfter { .. } => {
                let _ = weak.update(cx, on_sync);
            }
        }
        if let Next::RetryAfter { delay, due, token } = next {
            cx.background_executor().timer(delay).await;
            let _ = weak.update(cx, |ws, cx| {
                let woke = cx.update_default_global::<PinSync, _>(|sync, _| {
                    sync.wake_backoff(&write.key, write.rev, due, token, Instant::now())
                });
                if woke {
                    on_sync(ws, cx);
                }
            });
        }
    })
    .detach();
}

/// Project the pin change against this window's displayed view, not another
/// window's globally selected tab.
fn project_client_guarded(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    if !ws.is_live_mode() {
        return;
    }
    let displayed = ws
        .live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| displayed_view_id(ws));
    let saved = if let Some(vid) = displayed.filter(|_| cx.has_global::<Pcg>()) {
        let Some((_, prev)) =
            cx.update_global::<Pcg, _>(|g, _| focus_displayed_view_guard(&mut g.0, Some(vid)))
        else {
            return;
        };
        prev
    } else {
        None
    };
    ws.project_client_now(cx);
    if saved.is_some() && cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, saved));
    }
}

#[path = "pin_sync_windows.rs"]
mod windows;

/// Rolls back a pin the gateway refused, unless the connection has moved on.
pub(crate) fn finish_pin_err(
    ws: &mut WingsWorkspace,
    gen_id: u64,
    (profile, sid, pinned): (&str, &str, bool),
    err: &str,
    cx: &mut C<'_>,
) {
    if ws.live.connection_generation == gen_id && ws.is_live_mode() {
        let act = &ws.workspace.active_profile;
        lp::apply_cached_pin_value(&mut ws.live, act, profile, sid, !pinned);
        let msg = ws.sanitize_toast_err(err, cx);
        ws.push_toast("Pin update failed", msg, ToastTone::Warning);
        project_client_guarded(ws, cx);
        cx.notify();
    }
}

/// Keeps unacknowledged edits visible over refreshed pin sets and sends those due.
/// Call before projecting the client.
pub(crate) fn on_sync(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    crate::workspace_actions::session_actions::project_crud::sidebar_projects::on_sync(ws, cx);
    if ws.connection_mode != ConnectionMode::Connected {
        return oc::sync_sidebar_state(ws, None, cx);
    }
    let connection_id = ws.workspace.connection_id.clone();
    let now = Instant::now();
    let pending: Vec<(PinIntent, String, bool)> =
        cx.update_default_global::<PinSync, _>(|sync, _| {
            sync.refresh();
            let mut out = Vec::new();
            for intent in sync.journal.intents() {
                let route = intent.route();
                if let Some(r) = route.filter(|r| r.is_served_by(Some(&connection_id))) {
                    let owner = PinOwner::new(r.connection_id.as_deref(), &r.profile);
                    let due = sync.is_due(&route_key(&owner, &intent.id), now);
                    out.push((intent.clone(), r.profile, due));
                }
            }
            out
        });
    for (intent, profile, due) in pending {
        if lp::cached_pinned_for(&ws.live.cached_pinned, &profile).is_some() {
            let act = &ws.workspace.active_profile;
            lp::apply_cached_pin_value(&mut ws.live, act, &profile, &intent.id, intent.pinned);
        }
        if due {
            dispatch(ws, &intent, cx);
        }
    }
    sync_sidebar_state(ws, cx);
}

/// Refresh menu ownership without polling the journal or dispatching work.
pub(crate) fn sync_sidebar_state(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let keys = (ws.connection_mode == ConnectionMode::Connected).then(|| in_flight(cx));
    oc::sync_sidebar_state(ws, keys.as_ref(), cx);
}
pub(crate) fn in_flight(cx: &App) -> HashSet<String> {
    cx.try_global::<PinSync>()
        .map_or_default(|g| g.in_flight.clone())
}

/// Captures the journaled pins an archive or delete of `sid` will settle.
pub(crate) fn capture_archive_pin_edits(
    ws: &WingsWorkspace,
    profile: &str,
    sid: &str,
    cx: &mut C<'_>,
) -> CapturedPinEdits {
    let ids = conversation_ids(&ws.live, profile, sid);
    let owner = owner_of(ws, profile);
    cx.update_default_global::<PinSync, _>(|sync, _| {
        sync.refresh();
        sync.journal.capture(&ids, owner)
    })
}

/// Drops the captured pins after the archive is acknowledged (it unpins the chat),
/// keeping any edit made since.
pub(crate) fn cleanup_pin_intents_for_archive(edits: &CapturedPinEdits, cx: &mut App) {
    cx.update_default_global::<PinSync, _>(|sync, _| sync.settle_captured(edits));
}

/// Passes on a delete's reply. Once the gateway confirms it, the captured pins have nothing left
/// to write; another profile's edit, or one made since, stays.
pub(crate) fn settle_deleted<E>(
    res: Option<Result<(), E>>,
    edits: &CapturedPinEdits,
    cx: &mut App,
) -> Option<Result<(), E>> {
    if matches!(res, Some(Ok(()))) {
        cleanup_pin_intents_for_archive(edits, cx);
    }
    res
}

#[cfg(test)]
#[path = "pin_sync_delete_tests.rs"]
mod delete_tests;
#[cfg(test)]
#[path = "pin_sync_glue_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "pin_sync_windows_tests.rs"]
mod windows_tests;
