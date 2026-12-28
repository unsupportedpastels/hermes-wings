//! Bounded per-window archive-undo stack, toast action wiring, live/fixture
//! restore execution, and `Cmd+Z` / `Ctrl+Z` root shortcut gating.
use crate::fixture_loader::SessionRecord;
use crate::globals::ProtocolClientGlobal as ClientGlobal;
use crate::live_rest::SessionMutationError;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;
use gpui::{BorrowAppContext, Context, EntityId, Focusable, Window};
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use wings_composer::model::ComposerMenu;
use wings_i18n::generated::strings;
use wings_protocol::core::Phase;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::{TabItem, ToastItem, ToastTone as Tone};
use wings_sidebar::model::{BranchClusterModel, ChatRowModel, ProjectRowModel};
const MAX_UNDO_ENTRIES: usize = 10;
const MAX_DELETED_MARKERS: usize = 64;
const MAX_WINDOWS: usize = 16;
/// Shell command that restores the most recently archived chat (shortcut/compat).
pub(crate) const CMD_UNDO_ARCHIVE: &str = "cmd:undo-archive";
/// Prefix for toast-scoped `Undo` shell commands (`cmd:undo-archive:<toast_id>`).
pub(crate) const CMD_UNDO_ARCHIVE_PREFIX: &str = "cmd:undo-archive:";
type WindowMap = HashMap<EntityId, VecDeque<ArchiveUndoEntry>>;
struct DeletedMarker {
    profile: String,
    session_id: String,
    seq: u64,
}
struct WindowDeleted {
    generation: u64,
    evicted_seq: u64,
    latest_seq: u64,
    entries: VecDeque<DeletedMarker>,
}
type DeletedMap = HashMap<EntityId, WindowDeleted>;
type Indexed<T> = Vec<(usize, T)>;
type KeyedRows = Vec<(String, Indexed<ChatRowModel>)>;
type ClusterRemoved = (Indexed<BranchClusterModel>, KeyedRows);
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
thread_local! {
    static UNDO_KEY_CLAIMS: Cell<u64> = const { Cell::new(0) };
}
#[derive(Clone, Default)]
struct ListRemoved {
    pinned: Indexed<ChatRowModel>,
    clusters: Indexed<BranchClusterModel>,
    children: KeyedRows,
    projects: KeyedRows,
}
impl ListRemoved {
    fn is_empty(&self) -> bool {
        self.pinned.is_empty()
            && self.clusters.is_empty()
            && self.children.is_empty()
            && self.projects.is_empty()
    }
}
/// Lossless fixture-mode snapshot captured when a local session is archived.
#[derive(Clone)]
pub(crate) struct FixtureSnapshot {
    session_id: String,
    record: Option<SessionRecord>,
    sidebar: ListRemoved,
    sb_agent_clusters: Vec<(String, ClusterRemoved)>,
    sb_agent_projects: Vec<(String, KeyedRows)>,
    loaded_agents: Vec<(String, ListRemoved)>,
    tab: Option<(usize, TabItem)>,
    was_active: bool,
}
/// Single undoable chat-archive record scoped to one window and connection epoch.
#[derive(Clone, Default)]
pub(crate) struct ArchiveUndoEntry {
    pub(crate) session_id: String,
    pub(crate) profile: String,
    pub(crate) generation: u64,
    pub(crate) is_live: bool,
    pub(crate) toast_id: String,
    pub(crate) fixture: Option<FixtureSnapshot>,
    seq: u64,
}
impl ArchiveUndoEntry {
    /// Creates a live-mode undo entry bound to `generation`.
    pub(crate) fn live(session_id: String, profile: String, generation: u64) -> Self {
        let mut e = Self::default();
        (e.session_id, e.profile, e.generation, e.is_live) =
            (session_id, profile, generation, true);
        e
    }
    /// Creates a fixture-mode undo entry carrying `snapshot` for local restore.
    pub(crate) fn fixture(sid: String, prof: String, gen_id: u64, snap: FixtureSnapshot) -> Self {
        let mut e = Self::default();
        (e.session_id, e.profile, e.generation, e.fixture) = (sid, prof, gen_id, Some(snap));
        e
    }
}
#[cfg(not(test))]
fn with_stacks<R>(f: impl FnOnce(&mut WindowMap) -> R) -> R {
    static STACKS: OnceLock<Mutex<WindowMap>> = OnceLock::new();
    let lock = STACKS.get_or_init(|| Mutex::new(HashMap::new()));
    f(&mut lock.lock().unwrap_or_else(|p| p.into_inner()))
}
// GPUI `TestAppContext` resets `EntityId` per test `App` (`App` is `!Send`).
#[cfg(test)]
fn with_stacks<R>(f: impl FnOnce(&mut WindowMap) -> R) -> R {
    thread_local! {
        static TEST_STACKS: Mutex<WindowMap> = Mutex::new(HashMap::new());
    }
    TEST_STACKS.with(|lock| f(&mut lock.lock().unwrap_or_else(|p| p.into_inner())))
}
#[cfg(not(test))]
fn with_deleted<R>(f: impl FnOnce(&mut DeletedMap) -> R) -> R {
    static DELETED: OnceLock<Mutex<DeletedMap>> = OnceLock::new();
    let lock = DELETED.get_or_init(|| Mutex::new(HashMap::new()));
    f(&mut lock.lock().unwrap_or_else(|p| p.into_inner()))
}
#[cfg(test)]
fn with_deleted<R>(f: impl FnOnce(&mut DeletedMap) -> R) -> R {
    thread_local! {
        static TEST_DELETED: Mutex<DeletedMap> = Mutex::new(HashMap::new());
    }
    TEST_DELETED.with(|lock| f(&mut lock.lock().unwrap_or_else(|p| p.into_inner())))
}
/// Returns a monotonically increasing sequence token for ordering live mutations vs deletes.
pub(crate) fn mutation_seq() -> u64 {
    NEXT_SEQ.fetch_add(1, Ordering::Relaxed)
}
fn record_deleted_into(map: &mut DeletedMap, id: EntityId, gen_id: u64, profile: &str, sid: &str) {
    let (seq, target) = (mutation_seq(), norm_profile(profile));
    if !map.contains_key(&id) {
        while map.len() >= MAX_WINDOWS {
            let Some(victim) = map
                .iter()
                .min_by_key(|(_, wd)| wd.latest_seq)
                .map(|(k, _)| *k)
            else {
                break;
            };
            map.remove(&victim);
        }
        map.insert(
            id,
            WindowDeleted {
                generation: gen_id,
                evicted_seq: 0,
                latest_seq: seq,
                entries: VecDeque::new(),
            },
        );
    }
    let Some(wd) = map.get_mut(&id) else { return };
    if wd.generation != gen_id {
        (wd.generation, wd.evicted_seq) = (gen_id, 0);
        wd.entries.clear();
    }
    wd.entries
        .retain(|m| m.profile != target || m.session_id != sid);
    while wd.entries.len() >= MAX_DELETED_MARKERS {
        if let Some(old) = wd.entries.pop_front() {
            wd.evicted_seq = wd.evicted_seq.max(old.seq);
        }
    }
    wd.entries.push_back(DeletedMarker {
        profile: target.to_owned(),
        session_id: sid.to_owned(),
        seq,
    });
    wd.latest_seq = seq;
}
fn was_deleted_in(
    map: &DeletedMap,
    id: EntityId,
    gen_id: u64,
    profile: &str,
    sid: &str,
    since_seq: u64,
) -> bool {
    let Some(wd) = map.get(&id).filter(|wd| wd.generation == gen_id) else {
        return false;
    };
    if wd.evicted_seq > since_seq {
        return true;
    }
    let target = norm_profile(profile);
    wd.entries
        .iter()
        .any(|m| m.seq > since_seq && m.profile == target && m.session_id == sid)
}
fn record_deleted(id: EntityId, gen_id: u64, profile: &str, sid: &str) {
    with_deleted(|m| record_deleted_into(m, id, gen_id, profile, sid));
}
/// Returns `true` if `(profile, sid)` was deleted in `id` at `gen_id` after `since_seq`
/// (or if older deletion markers were evicted past `since_seq`).
pub(crate) fn was_deleted_since(
    id: EntityId,
    gen_id: u64,
    profile: &str,
    sid: &str,
    since_seq: u64,
) -> bool {
    with_deleted(|m| was_deleted_in(m, id, gen_id, profile, sid, since_seq))
}
fn prune_stale(deque: &mut VecDeque<ArchiveUndoEntry>, gen_id: u64, live: bool) {
    deque.retain(|e| e.generation == gen_id && e.is_live == live);
}
fn push_into(map: &mut WindowMap, id: EntityId, mut entry: ArchiveUndoEntry) {
    entry.seq = mutation_seq();
    let target = norm_profile(&entry.profile);
    if let Some(deque) = map.get_mut(&id) {
        prune_stale(deque, entry.generation, entry.is_live);
        deque.retain(|e| norm_profile(&e.profile) != target || e.session_id != entry.session_id);
        while deque.len() >= MAX_UNDO_ENTRIES {
            deque.pop_front();
        }
        return deque.push_back(entry);
    }
    while map.len() >= MAX_WINDOWS {
        let Some(victim) = map
            .iter()
            .min_by_key(|(_, d)| d.back().map_or(0, |e| e.seq))
            .map(|(k, _)| *k)
        else {
            break;
        };
        map.remove(&victim);
    }
    map.insert(id, VecDeque::from([entry]));
}
fn pop_target_from(
    m: &mut WindowMap,
    id: EntityId,
    g: u64,
    live: bool,
    toast_id: Option<&str>,
) -> Option<ArchiveUndoEntry> {
    let deque = m.get_mut(&id)?;
    prune_stale(deque, g, live);
    let item = match toast_id {
        None => deque.pop_back(),
        Some("") => None,
        Some(tid) => deque
            .iter()
            .rposition(|e| e.toast_id == tid)
            .and_then(|idx| deque.remove(idx)),
    };
    if deque.is_empty() {
        m.remove(&id);
    }
    item
}
fn pop_from(m: &mut WindowMap, id: EntityId, g: u64, live: bool) -> Option<ArchiveUndoEntry> {
    pop_target_from(m, id, g, live, None)
}
fn has_target_in(
    m: &mut WindowMap,
    id: EntityId,
    g: u64,
    live: bool,
    toast_id: Option<&str>,
) -> bool {
    let Some(deque) = m.get_mut(&id) else {
        return false;
    };
    prune_stale(deque, g, live);
    let ok = deque
        .iter()
        .any(|e| toast_id.is_none_or(|tid| !tid.is_empty() && e.toast_id == tid));
    if deque.is_empty() {
        m.remove(&id);
    }
    ok
}
fn has_in(m: &mut WindowMap, id: EntityId, g: u64, live: bool) -> bool {
    has_target_in(m, id, g, live, None)
}
/// Pushes an archive-undo entry for `id`, deduplicating and capping counts.
pub(crate) fn push_entry(id: EntityId, entry: ArchiveUndoEntry) {
    with_stacks(|m| push_into(m, id, entry));
}
/// Pops the newest matching undo entry for `id`, pruning stale entries.
pub(crate) fn pop_matching(id: EntityId, gen_id: u64, live: bool) -> Option<ArchiveUndoEntry> {
    with_stacks(|m| pop_from(m, id, gen_id, live))
}
fn pop_matching_target(
    id: EntityId,
    gen_id: u64,
    live: bool,
    toast_id: Option<&str>,
) -> Option<ArchiveUndoEntry> {
    match toast_id {
        None => pop_matching(id, gen_id, live),
        Some(tid) => with_stacks(|m| pop_target_from(m, id, gen_id, live, Some(tid))),
    }
}
/// Returns `true` when `id` has a matching undo entry, pruning stale entries.
pub(crate) fn has_matching(id: EntityId, gen_id: u64, live: bool) -> bool {
    with_stacks(|m| has_in(m, id, gen_id, live))
}
fn has_matching_target(id: EntityId, gen_id: u64, live: bool, toast_id: Option<&str>) -> bool {
    with_stacks(|m| has_target_in(m, id, gen_id, live, toast_id))
}
fn remove_from(m: &mut WindowMap, id: EntityId, profile: &str, sid: &str) -> Vec<String> {
    let Some(d) = m.get_mut(&id) else {
        return Vec::new();
    };
    let (target, mut toasts) = (norm_profile(profile), Vec::new());
    d.retain(|e| {
        if norm_profile(&e.profile) == target && e.session_id == sid {
            if !e.toast_id.is_empty() {
                toasts.push(e.toast_id.clone());
            }
            false
        } else {
            true
        }
    });
    if d.is_empty() {
        m.remove(&id);
    }
    toasts
}
/// Removes matching `(profile, session_id)` undo entries for `id`, returning their toast IDs.
pub(crate) fn remove_session(id: EntityId, profile: &str, session_id: &str) -> Vec<String> {
    with_stacks(|m| remove_from(m, id, profile, session_id))
}
/// Removes all buffered archive-undo entries and deletion markers for `id`.
pub(crate) fn clear_window(id: EntityId) {
    with_stacks(|m| m.remove(&id));
    with_deleted(|m| m.remove(&id));
}
/// Formats the toast-scoped undo command for `toast_id`.
pub(crate) fn undo_archive_command(toast_id: &str) -> String {
    format!("{CMD_UNDO_ARCHIVE_PREFIX}{toast_id}")
}
/// Attaches the localized `Undo` action (`cmd:undo-archive:<id>`) to `toast`.
pub(crate) fn attach_undo_action(toast: ToastItem) -> ToastItem {
    let lbl = strings::NOTIFICATIONS_ACTIONS_UNDO_ARCHIVE;
    let cmd = if toast.id.trim().is_empty() {
        CMD_UNDO_ARCHIVE.to_owned()
    } else {
        undo_archive_command(&toast.id)
    };
    toast.with_action(lbl, cmd)
}
/// Sanitizes an error message against the active card and connection tokens.
pub(crate) fn sanitize_live_error(
    ws: &WingsWorkspace,
    err: &str,
    cx: &Context<WingsWorkspace>,
) -> Option<String> {
    ws.sanitize_toast_err(err, cx)
}
/// Formats a live archive/unarchive error for toast display with secret redaction.
pub(crate) fn archive_error_text(
    ws: &WingsWorkspace,
    err: &SessionMutationError,
    cx: &Context<WingsWorkspace>,
) -> Option<String> {
    match err {
        SessionMutationError::Conflict => {
            Some("This chat changed on the server. Try again.".into())
        }
        SessionMutationError::Failed(msg) => sanitize_live_error(ws, msg, cx),
    }
}
/// Runs `live_rest::set_session_archived` on a named worker thread to avoid blocking UI tasks.
pub(crate) fn spawn_archive_request(
    http: HttpProxyClient,
    profile: String,
    session_id: String,
    archived: bool,
) -> async_channel::Receiver<Result<(), SessionMutationError>> {
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name("wings-session-archive".into());
    let _ = b.spawn(move || {
        tx.send_blocking(crate::live_rest::set_session_archived(
            &http,
            &profile,
            &session_id,
            archived,
        ))
    });
    rx
}
/// Awaits the worker result, turning a dropped channel into a descriptive failure.
pub(crate) async fn recv_archive_result(
    rx: async_channel::Receiver<Result<(), SessionMutationError>>,
    archived: bool,
) -> Result<(), SessionMutationError> {
    let closed = if archived {
        "Archive did not complete."
    } else {
        "Connection closed before restore finished."
    };
    rx.recv()
        .await
        .unwrap_or_else(|_| Err(SessionMutationError::Failed(closed.into())))
}
/// Records `entry` in this window's undo stack and emits the `Archived` toast
/// with an inline `Undo` action.
pub(crate) fn record_and_attach(
    ws: &mut WingsWorkspace,
    mut entry: ArchiveUndoEntry,
    cx: &mut Context<WingsWorkspace>,
) {
    let tid = format!("toast-{}", ws.next_toast_id);
    ws.next_toast_id += 1;
    entry.toast_id = tid.clone();
    push_entry(cx.entity_id(), entry);
    let t = ToastItem::new(tid, strings::DESKTOP_ARCHIVED, Tone::Success);
    ws.shell.push_toast(attach_undo_action(t));
    cx.notify();
}
/// Cancels any armed TTL timer and dismisses `toast_id` when non-empty.
pub(super) fn dismiss_undo_toast(
    ws: &mut WingsWorkspace,
    toast_id: &str,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if toast_id.is_empty() {
        return false;
    }
    crate::toast_ttl::cancel(toast_id, cx);
    ws.shell.dismiss_toast(toast_id)
}
/// Pops and restores the most recently archived chat for the current window,
/// guarded by `(connection_generation, is_live_mode())`.
pub(crate) fn undo_latest_archive(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    undo_archive_target(ws, None, cx);
}
/// Pops and restores the archived chat associated with `toast_id`, if still present.
pub(crate) fn undo_archived_toast(
    ws: &mut WingsWorkspace,
    toast_id: &str,
    cx: &mut Context<WingsWorkspace>,
) {
    undo_archive_target(ws, Some(toast_id), cx);
}
fn undo_archive_target(
    ws: &mut WingsWorkspace,
    toast_id: Option<&str>,
    cx: &mut Context<WingsWorkspace>,
) {
    let (id, gen_id) = (cx.entity_id(), ws.live.connection_generation);
    let live = ws.is_live_mode();
    if live && !ws.is_live_online(cx) {
        if has_matching_target(id, gen_id, live, toast_id) {
            let msg = Some("Connect to a gateway to restore this chat.".into());
            ws.push_toast(strings::DESKTOP_UNARCHIVE_FAILED, msg, Tone::Warning);
            cx.notify();
        }
        return;
    }
    let http = if live {
        if !has_matching_target(id, gen_id, live, toast_id) {
            return;
        }
        let Some(c) = ws.secondary.upstream().http_client() else {
            let msg = Some("Gateway HTTP client is not ready.".into());
            ws.push_toast(strings::DESKTOP_UNARCHIVE_FAILED, msg, Tone::Warning);
            cx.notify();
            return;
        };
        Some(c)
    } else {
        None
    };
    let Some(entry) = pop_matching_target(id, gen_id, live, toast_id) else {
        return;
    };
    let Some(http) = http else {
        if let Some(snap) = entry.fixture {
            restore_fixture_session(ws, &entry.profile, snap);
            dismiss_undo_toast(ws, &entry.toast_id, cx);
            ws.push_toast(strings::DESKTOP_RESTORED, None, Tone::Success);
            cx.notify();
        }
        return;
    };
    let (prof, started) = (entry.profile.clone(), mutation_seq());
    let rx = spawn_archive_request(http, prof.clone(), entry.session_id.clone(), false);
    cx.spawn(async move |weak, cx| {
        let res = recv_archive_result(rx, false).await;
        let _ = weak.update(cx, |ws, cx| {
            if ws.live.connection_generation != gen_id || !ws.is_live_mode() {
                return;
            }
            if was_deleted_since(cx.entity_id(), gen_id, &prof, &entry.session_id, started) {
                if dismiss_undo_toast(ws, &entry.toast_id, cx) {
                    cx.notify();
                }
                return;
            }
            match res {
                Ok(()) => {
                    refresh_restored_live_session(ws, &prof, cx);
                    dismiss_undo_toast(ws, &entry.toast_id, cx);
                    ws.push_toast(strings::DESKTOP_RESTORED, None, Tone::Success);
                }
                Err(err) => {
                    if !err.is_not_found() {
                        push_entry(cx.entity_id(), entry);
                    } else {
                        dismiss_undo_toast(ws, &entry.toast_id, cx);
                    }
                    let msg = archive_error_text(ws, &err, cx);
                    ws.push_toast(strings::DESKTOP_UNARCHIVE_FAILED, msg, Tone::Warning);
                }
            }
            cx.notify();
        });
    })
    .detach();
}
pub(crate) fn refresh_restored_live_session(
    ws: &mut WingsWorkspace,
    prof: &str,
    cx: &mut Context<WingsWorkspace>,
) {
    let target = norm_profile(prof);
    ws.live
        .fetched_project_sessions
        .retain(|(p, _)| norm_profile(p) != target);
    (ws.live.last_projection_key, ws.live.last_timeline_rev) = (None, None);
    if cx.has_global::<ClientGlobal>() {
        cx.update_global::<ClientGlobal, _>(|g, _| {
            if g.0.phase == Phase::Online && norm_profile(g.0.profile()) == target {
                g.0.list(false);
            }
        });
    }
    crate::live_project_rows::sidebar_filter::invalidate_archived_cache_for(&ws.live);
    ws.project_client_now(cx);
}
impl WingsWorkspace {
    /// Handles `Cmd+Z` / `Ctrl+Z` on root focus when no other element, modal,
    /// menu, or connect card is active and this window has a matching entry.
    pub(crate) fn try_undo_archive_shortcut(&mut self, w: &Window, cx: &mut Context<Self>) -> bool {
        // Any focused element besides the root may be a text field that owns undo.
        let focused = w.focused(cx).is_some_and(|f| f != self.focus_handle(cx));
        let stale_cp = self.workspace.composer.focused && !self.focus.is_focused(w);
        let (sh, ws) = (&self.shell, &self.workspace);
        let blocked = focused
            || stale_cp
            || self.rename.is_some()
            || self.delete.is_some()
            || self.group_chats.create.is_some()
            || self.group_chats.disband.is_some()
            || self.show_connect()
            || sh.command_palette_open
            || sh.notifications_open
            || sh.status_bar_menu.is_some()
            || sh.context_usage_panel.is_some()
            || sh.tab_menu_open
            || ws.composer.open_menu != ComposerMenu::None
            || ws.sidebar.context_menu.is_some()
            || ws.sidebar.project_menu.is_some()
            || ws.sidebar.gateway_menu.is_some()
            || ws.sidebar.search_focused
            || !sh.active_nav.is_native();
        let gen_id = self.live.connection_generation;
        if blocked || !has_matching(cx.entity_id(), gen_id, self.is_live_mode()) {
            return false;
        }
        cx.stop_propagation();
        undo_latest_archive(self, cx);
        true
    }
    /// Number of physical undo chords the key-down path has claimed so far.
    pub(crate) fn undo_key_claims() -> u64 {
        UNDO_KEY_CLAIMS.get()
    }
    /// Marks an undo chord as owned by the key-down path, held repeats included.
    pub(crate) fn claim_undo_key() {
        UNDO_KEY_CLAIMS.set(UNDO_KEY_CLAIMS.get().wrapping_add(1));
    }
    /// Runs a deferred `Undo` menu action unless its key press was claimed after
    /// `seen` was sampled, so one press never restores two chats.
    pub(crate) fn handle_undo_action(&mut self, seen: u64, w: &Window, cx: &mut Context<Self>) {
        if Self::undo_key_claims() == seen && !self.try_undo_archive_shortcut(w, cx) {
            crate::live_bridge_ext::try_secondary_undo(self, cx);
        }
    }
    /// Removes any matching `(profile, sid)` archive-undo entry for this window,
    /// dismisses its toast, and records a live deletion marker.
    pub(crate) fn remove_archive_undo_session(
        &mut self,
        profile: &str,
        sid: &str,
        cx: &mut Context<Self>,
    ) {
        let id = cx.entity_id();
        for tid in remove_session(id, profile, sid) {
            dismiss_undo_toast(self, &tid, cx);
        }
        if self.is_live_mode() {
            record_deleted(id, self.live.connection_generation, profile, sid);
        }
    }
}
fn take_matching<T>(vec: &mut Vec<T>, pred: impl Fn(&T) -> bool) -> Indexed<T> {
    let (mut out, mut i, mut orig) = (Vec::new(), 0, 0);
    while i < vec.len() {
        if pred(&vec[i]) {
            out.push((orig, vec.remove(i)));
        } else {
            i += 1;
        }
        orig += 1;
    }
    out
}
fn restore_matching<T>(vec: &mut Vec<T>, items: Indexed<T>) {
    items
        .into_iter()
        .for_each(|(i, x)| vec.insert(i.min(vec.len()), x));
}
fn take_clusters(list: &mut Vec<BranchClusterModel>, sid: &str) -> ClusterRemoved {
    let cls = take_matching(list, |c| c.parent.id == sid);
    let kids = list.iter_mut().filter_map(|c| {
        let k = take_matching(&mut c.children, |ch| ch.id == sid);
        (!k.is_empty()).then(|| (c.parent.id.clone(), k))
    });
    (cls, kids.collect())
}
fn restore_clusters(
    l: &mut Vec<BranchClusterModel>,
    cls: Indexed<BranchClusterModel>,
    kids: KeyedRows,
) {
    restore_matching(l, cls);
    for (pid, k) in kids {
        if let Some(c) = l.iter_mut().find(|c| c.parent.id == pid) {
            restore_matching(&mut c.children, k);
        }
    }
}
fn take_projects(projects: &mut [ProjectRowModel], sid: &str) -> KeyedRows {
    let it = projects.iter_mut().filter_map(|p| {
        let rows = take_matching(&mut p.sessions, |r| r.id == sid);
        p.count = p.count.saturating_sub(rows.len());
        (!rows.is_empty()).then(|| (p.id.clone(), rows))
    });
    it.collect()
}
fn restore_projects(projects: &mut [ProjectRowModel], removed: KeyedRows) {
    for (pid, rows) in removed {
        if let Some(p) = projects.iter_mut().find(|p| p.id == pid) {
            p.count = p.count.saturating_add(rows.len());
            restore_matching(&mut p.sessions, rows);
        }
    }
}
fn take_lists(
    pin: &mut Vec<ChatRowModel>,
    cls: &mut Vec<BranchClusterModel>,
    prj: &mut [ProjectRowModel],
    sid: &str,
) -> ListRemoved {
    let (pinned, (clusters, children)) =
        (take_matching(pin, |x| x.id == sid), take_clusters(cls, sid));
    ListRemoved {
        pinned,
        clusters,
        children,
        projects: take_projects(prj, sid),
    }
}
fn take_map<V, R>(m: &mut HashMap<String, V>, f: impl Fn(&mut V) -> Option<R>) -> Vec<(String, R)> {
    m.iter_mut()
        .filter_map(|(k, v)| f(v).map(|r| (k.clone(), r)))
        .collect()
}
/// Removes a fixture-mode session and returns a snapshot if anything was removed.
pub(crate) fn take_fixture_session(ws: &mut WingsWorkspace, sid: &str) -> Option<FixtureSnapshot> {
    let record = ws.workspace.sessions.remove(sid);
    let sb = &mut ws.workspace.sidebar;
    let sidebar = take_lists(&mut sb.pinned, &mut sb.clusters, &mut sb.projects, sid);
    let sb_agent_clusters = take_map(&mut sb.agent_clusters, |l| {
        let (c, ch) = take_clusters(l, sid);
        (!c.is_empty() || !ch.is_empty()).then_some((c, ch))
    });
    let sb_agent_projects = take_map(&mut sb.agent_projects, |p| {
        let r = take_projects(p, sid);
        (!r.is_empty()).then_some(r)
    });
    let loaded_agents: Vec<_> = ws
        .workspace
        .agents
        .iter_mut()
        .filter_map(|a| {
            let r = take_lists(&mut a.pinned, &mut a.clusters, &mut a.projects, sid);
            (!r.is_empty()).then(|| (a.card.profile.clone(), r))
        })
        .collect();
    let pos = ws.shell.tabs.iter().position(|t| t.id == sid);
    let active_tab = pos.is_some_and(|i| ws.shell.tabs[i].active);
    let tab = pos.map(|i| {
        let t = ws.shell.tabs.remove(i);
        ws.shell.prune_tab_context_menu();
        if active_tab && !ws.shell.tabs.is_empty() {
            let next = i.min(ws.shell.tabs.len() - 1);
            ws.shell.tabs[next].active = true;
        }
        (i, t)
    });
    let removed = record.is_some()
        || !sidebar.is_empty()
        || !sb_agent_clusters.is_empty()
        || !sb_agent_projects.is_empty()
        || !loaded_agents.is_empty()
        || tab.is_some();
    let was_active = active_tab || ws.workspace.active_session_id.as_deref() == Some(sid);
    if was_active {
        ws.cancel_voice();
        let next = ws.shell.active_tab().map(|t| t.id.clone());
        ws.workspace
            .select_session(next.as_deref(), Some(&mut ws.shell));
    }
    removed.then(|| FixtureSnapshot {
        session_id: sid.to_owned(),
        record,
        sidebar,
        sb_agent_clusters,
        sb_agent_projects,
        loaded_agents,
        tab,
        was_active,
    })
}
fn restore_fixture_session(ws: &mut WingsWorkspace, orig_profile: &str, s: FixtureSnapshot) {
    if let Some(rec) = s.record {
        ws.workspace.sessions.insert(rec.id.clone(), rec);
    }
    for (k, r) in s.loaded_agents {
        if let Some(a) = ws.workspace.agents.iter_mut().find(|a| a.card.profile == k) {
            restore_matching(&mut a.pinned, r.pinned);
            restore_clusters(&mut a.clusters, r.clusters, r.children);
            restore_projects(&mut a.projects, r.projects);
        }
    }
    let cur = ws.workspace.active_profile.as_str();
    let sb = &mut ws.workspace.sidebar;
    if norm_profile(cur) == norm_profile(orig_profile) {
        restore_matching(&mut sb.pinned, s.sidebar.pinned);
        restore_clusters(&mut sb.clusters, s.sidebar.clusters, s.sidebar.children);
        restore_projects(&mut sb.projects, s.sidebar.projects);
        for (k, (c, ch)) in s.sb_agent_clusters {
            if let Some(l) = sb.agent_clusters.get_mut(&k) {
                restore_clusters(l, c, ch);
            }
        }
        for (k, r) in s.sb_agent_projects {
            if let Some(p) = sb.agent_projects.get_mut(&k) {
                restore_projects(p, r);
            }
        }
    } else {
        if let Some(a) = ws.workspace.agents.iter().find(|a| a.card.profile == cur) {
            (sb.projects, sb.pinned, sb.clusters) =
                (a.projects.clone(), a.pinned.clone(), a.clusters.clone());
        }
        crate::live_project_rows::sync_sidebar_agent_maps(sb, &ws.workspace.agents, cur);
    }
    if let Some((orig, mut tab)) = s.tab
        && !ws.shell.tabs.iter().any(|t| t.id == tab.id)
    {
        tab.active = false;
        ws.shell.tabs.insert(orig.min(ws.shell.tabs.len()), tab);
    }
    if s.was_active {
        ws.workspace
            .select_session(Some(&s.session_id), Some(&mut ws.shell));
        let _ = ws.shell.select_tab(&s.session_id);
    }
}
#[cfg(test)]
#[path = "archive_undo_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "archive_undo_race_tests.rs"]
mod race_tests;
