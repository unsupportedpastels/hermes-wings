//! Bounded, atomic persistence for unsent per-session live composer drafts.
//!
//! Stored in `wings-drafts.json` alongside `wings-prefs.json` under
//! `wings_platform::app_log::config_dir()`. Disk I/O is skipped whenever a
//! state preset or test/isolation guard is active.
use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{App, BorrowAppContext, Context, Global};
use serde_json::{Map, Value, json};
use wings_protocol::core::{Client, Tab};
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

#[path = "restored_draft.rs"]
pub(crate) mod restored;
#[path = "draft_store_unsent.rs"]
mod unsent;
use unsent::split_draft_path;
pub(crate) use unsent::{put_all, restart_saved, saved, snapshot};

type C<'a> = Context<'a, WingsWorkspace>;

/// File name storing persisted composer drafts beside `wings-prefs.json`.
pub const DRAFTS_FILE_NAME: &str = "wings-drafts.json";
/// Maximum number of session draft entries retained (oldest updated evicted first).
pub const MAX_DRAFT_ENTRIES: usize = 64;
/// A longer draft is not saved. It is never cut: half a message must not come back as a whole one.
pub const MAX_DRAFT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum byte length accepted when reading or writing `wings-drafts.json`. JSON can make a
/// draft of control characters six times longer.
pub const MAX_DRAFT_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_KEY_BYTES: usize = 256;
const MAX_SEEN_KEYS: usize = 128;
const DRAFTS_SCHEMA_VERSION: u64 = 1;
const DRAFT_SAVE_DEBOUNCE: Duration = Duration::from_millis(450);

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_BYTES && !key.contains('\0')
}

fn invalid_input(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

/// Returns `true` when persistent draft disk I/O is permitted.
pub fn io_allowed(state_preset: Option<&str>) -> bool {
    state_preset.is_none() && !os_keychain_denied() && !real_web_view_denied()
}

pub(crate) fn default_path_with(
    state_preset: Option<&str>,
    config_dir: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if !io_allowed(state_preset) {
        return None;
    }
    config_dir().map(|dir| dir.join(DRAFTS_FILE_NAME))
}

/// Default `wings-drafts.json` path, or `None` when presets or isolation guards apply.
pub fn default_path(state_preset: Option<&str>) -> Option<PathBuf> {
    default_path_with(state_preset, wings_platform::app_log::config_dir)
}

/// Bounded map of persisted unsent composer drafts, ordered oldest to newest update.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DraftStore {
    entries: Vec<(String, String)>,
}

impl DraftStore {
    /// Number of stored session drafts.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no session drafts are stored.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up the persisted draft text for `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Inserts or updates `key` (removing it when blank); the entry updated longest ago goes when
    /// there are more than 64. Returns `true` when mutated.
    pub fn set(&mut self, key: &str, text: &str) -> bool {
        if !valid_key(key) {
            return false;
        }
        if text.len() > MAX_DRAFT_BYTES {
            return false;
        }
        if text.trim().is_empty() {
            return self.remove(key);
        }
        if let Some((last_k, last_v)) = self.entries.last()
            && last_k == key
            && last_v == text
        {
            return false;
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == key) {
            self.entries.remove(pos);
        }
        self.entries.push((key.to_owned(), text.to_owned()));
        if self.entries.len() > MAX_DRAFT_ENTRIES {
            let drop_n = self.entries.len() - MAX_DRAFT_ENTRIES;
            self.entries.drain(..drop_n);
        }
        true
    }

    /// Removes the draft for `key`. Returns `true` when an entry was removed.
    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(k, _)| k != key);
        self.entries.len() != before
    }

    /// Loads drafts from `path`, returning an empty store on missing, symlinked or relative input.
    /// A damaged or oversized file is kept aside first.
    pub fn load_from(path: &Path) -> Self {
        let Ok((parent, dest)) = split_draft_path(path) else {
            return Self::default();
        };
        if !is_real_dir(parent) {
            return Self::default();
        }
        crate::damaged_files::keep_aside(&dest, MAX_DRAFT_FILE_BYTES);
        let Ok((file, len)) = open_regular_readonly(&dest) else {
            return Self::default();
        };
        if len > MAX_DRAFT_FILE_BYTES {
            return Self::default();
        }
        let mut buf = Vec::new();
        if file
            .take(MAX_DRAFT_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .is_err()
            || buf.len() as u64 > MAX_DRAFT_FILE_BYTES
        {
            return Self::default();
        }
        let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&buf) else {
            return Self::default();
        };
        let mut store = Self::default();
        if let Some(items) = obj.get("entries").and_then(Value::as_array) {
            for item in items {
                if let (Some(k), Some(t)) = (
                    item.get("key").and_then(Value::as_str),
                    item.get("text").and_then(Value::as_str),
                ) {
                    let _ = store.set(k, t);
                }
            }
        }
        store
    }

    fn encode_bounded(&self) -> io::Result<Vec<u8>> {
        let mut start = 0;
        loop {
            let items: Vec<Value> = self.entries[start..]
                .iter()
                .map(|(k, t)| json!({ "key": k, "text": t }))
                .collect();
            let mut obj = Map::new();
            obj.insert("version".into(), json!(DRAFTS_SCHEMA_VERSION));
            obj.insert("entries".into(), Value::Array(items));
            let body = serde_json::to_vec(&Value::Object(obj))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if body.len() as u64 <= MAX_DRAFT_FILE_BYTES || start >= self.entries.len() {
                if body.len() as u64 > MAX_DRAFT_FILE_BYTES {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "too large"));
                }
                return Ok(body);
            }
            start += 1;
        }
    }

    /// Atomically writes the store to `path` (`0600` on Unix via sibling temp + rename).
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let body = self.encode_bounded()?;
        let (parent, dest) = split_draft_path(path)?;
        ensure_private_dir(parent).map_err(invalid_input)?;
        atomic_write_0600(&dest, &body)
    }
}

#[derive(Default)]
pub(crate) struct DraftStoreGlobal {
    pub(crate) store: DraftStore,
    path: Option<PathBuf>,
    dirty: bool,
    save_seq: u64,
    latest_seq: Arc<AtomicU64>,
    flushed_seq: Arc<AtomicU64>,
    io_lock: Arc<Mutex<()>>,
    last_gen: u64,
    seen_keys: HashMap<u64, Option<String>>,
}

impl Global for DraftStoreGlobal {}

impl DraftStoreGlobal {
    pub(crate) fn for_path(path: PathBuf) -> Self {
        Self {
            store: DraftStore::load_from(&path),
            path: Some(path),
            ..Self::default()
        }
    }
}

struct WriteJob {
    snapshot: DraftStore,
    path: PathBuf,
    seq: u64,
    flushed_seq: Arc<AtomicU64>,
    io_lock: Arc<Mutex<()>>,
}

impl WriteJob {
    fn run(self) {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        // Jobs run in order. One that was overtaken still runs: a later job may count on it.
        if self.flushed_seq.load(Ordering::Acquire) >= self.seq {
            return;
        }
        if self.snapshot.save_to(&self.path).is_ok() {
            self.flushed_seq.store(self.seq, Ordering::Release);
        }
    }
}

fn prepare_write_job(g: &mut DraftStoreGlobal) -> Option<WriteJob> {
    let path = g.path.clone()?;
    g.save_seq = g.save_seq.wrapping_add(1);
    let seq = g.save_seq;
    g.latest_seq.store(seq, Ordering::Release);
    g.dirty = false;
    Some(WriteJob {
        snapshot: g.store.clone(),
        path,
        seq,
        flushed_seq: Arc::clone(&g.flushed_seq),
        io_lock: Arc::clone(&g.io_lock),
    })
}

fn flush_sync_on_quit(cx: &mut App) {
    if !cx.has_global::<DraftStoreGlobal>() {
        return;
    }
    let job = cx.update_global::<DraftStoreGlobal, _>(|g, _| {
        let pending = g.dirty
            || g.flushed_seq.load(Ordering::Acquire) != g.latest_seq.load(Ordering::Acquire);
        pending.then(|| prepare_write_job(g)).flatten()
    });
    if let Some(job) = job {
        crate::unsent_glue::write_in_order(move || job.run(), cx);
        crate::unsent_glue::finish_writes(cx);
    }
}

pub(crate) fn ensure_global(state_preset: Option<&str>, cx: &mut App) {
    if state_preset.is_some() || cx.has_global::<DraftStoreGlobal>() {
        return;
    }
    let Some(path) = default_path(None) else {
        return;
    };
    cx.set_global(DraftStoreGlobal::for_path(path));
    cx.on_app_quit(|cx| {
        flush_sync_on_quit(cx);
        async {}
    })
    .detach();
}

pub(crate) fn tab_draft_key(tab: &Tab) -> Option<String> {
    let sid = if !tab.chat.stored.is_empty() {
        tab.chat.stored.as_str()
    } else if !tab.chat.id.is_empty() {
        tab.chat.id.as_str()
    } else {
        return None;
    };
    Some(format!("{}:{sid}", norm_profile(&tab.profile)))
}

fn spawn_job(job: WriteJob, cx: &mut C<'_>) {
    crate::unsent_glue::write_in_order(move || job.run(), cx);
}

fn flush_if_seq(ws: &mut WingsWorkspace, seq: u64, cx: &mut C<'_>) {
    if ws.options.state_preset.is_some() || !cx.has_global::<DraftStoreGlobal>() {
        return;
    }
    let job = cx.update_global::<DraftStoreGlobal, _>(|g, _| {
        (g.dirty && g.save_seq == seq)
            .then(|| prepare_write_job(g))
            .flatten()
    });
    if let Some(job) = job {
        spawn_job(job, cx);
    }
}

fn flush_dirty_now(state_preset: Option<&str>, cx: &mut C<'_>) {
    if state_preset.is_some() || !cx.has_global::<DraftStoreGlobal>() {
        return;
    }
    let job = cx.update_global::<DraftStoreGlobal, _>(|g, _| {
        g.dirty.then(|| prepare_write_job(g)).flatten()
    });
    if let Some(job) = job {
        spawn_job(job, cx);
    }
}

fn record_and_persist(
    state_preset: Option<&str>,
    key: &str,
    text: &str,
    immediate: bool,
    cx: &mut C<'_>,
) {
    if state_preset.is_some() {
        return;
    }
    ensure_global(state_preset, cx);
    if !cx.has_global::<DraftStoreGlobal>() {
        return;
    }
    enum Action {
        None,
        Now(WriteJob),
        Debounce(u64),
    }
    let action = cx.update_global::<DraftStoreGlobal, _>(|g, _| {
        let changed = g.store.set(key, text);
        if changed {
            g.dirty = true;
            g.save_seq = g.save_seq.wrapping_add(1);
        }
        if !g.dirty {
            return Action::None;
        }
        if immediate {
            prepare_write_job(g).map_or(Action::None, Action::Now)
        } else if changed {
            Action::Debounce(g.save_seq)
        } else {
            Action::None
        }
    });
    match action {
        Action::None => {}
        Action::Now(job) => spawn_job(job, cx),
        Action::Debounce(seq) => {
            cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(DRAFT_SAVE_DEBOUNCE).await;
                let _ = weak.update(cx, |ws, cx| flush_if_seq(ws, seq, cx));
            })
            .detach();
        }
    }
}

/// Keeps a draft that belongs to no chat tab, for [`kept`]. Empty text forgets it.
pub(crate) fn keep(ws: &WingsWorkspace, key: &str, text: &str, now: bool, cx: &mut C<'_>) {
    record_and_persist(ws.options.state_preset.as_deref(), key, text, now, cx);
}

pub(crate) fn kept(ws: &WingsWorkspace, key: &str, cx: &mut C<'_>) -> Option<String> {
    ensure_global(ws.options.state_preset.as_deref(), cx);
    let global = cx.try_global::<DraftStoreGlobal>()?;
    global.store.get(key).map(str::to_owned)
}

/// Returns the `view_id` currently displayed by `ws` for the active connection
/// generation, preferring its `live_draft` binding and falling back to its
/// last projected `last_timeline_rev`.
pub(crate) fn displayed_view_id(ws: &WingsWorkspace) -> Option<u64> {
    let gen_id = ws.live.connection_generation;
    ws.live_draft
        .as_ref()
        .filter(|(pg, _, _)| *pg == gen_id)
        .map(|(_, pv, _)| *pv)
        .or_else(|| ws.live.last_timeline_rev.map(|(v, _, _)| v))
}

fn tab_for_view(client: &Client, view_id: Option<u64>) -> Option<&Tab> {
    match view_id {
        Some(vid) => client.tabs.iter().find(|t| t.view_id == vid),
        None => client.tabs.get(client.selected),
    }
}

fn sync_target_tab<'a>(ws: &WingsWorkspace, client: &'a Client) -> Option<&'a Tab> {
    if let Some((vid, _, _)) = ws.live.last_timeline_rev {
        return client.tabs.iter().find(|t| t.view_id == vid);
    }
    let gen_id = ws.live.connection_generation;
    if let Some((_, vid, _)) = ws.live_draft.as_ref().filter(|(pg, _, _)| *pg == gen_id)
        && !client.tabs.iter().any(|t| t.view_id == *vid)
    {
        return None;
    }
    client.tabs.get(client.selected)
}

pub(crate) fn flush_live_draft(ws: &mut WingsWorkspace, immediate: bool, cx: &mut C<'_>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let gen_id = ws.live.connection_generation;
    let target_view = displayed_view_id(ws);
    let text = &ws.workspace.composer.text;
    // Beside split panes the window's own editor is dormant and its text old.
    let unchanged = ws.split_mounted() || cx
        .try_global::<Pcg>()
        .and_then(|g| tab_for_view(&g.0, target_view))
        .is_some_and(|t| {
            t.draft == *text
                && matches!(&ws.live_draft, Some((pg, pv, p)) if (*pg, *pv) == (gen_id, t.view_id) && p == text)
        });
    let preset = ws.options.state_preset.clone();
    if unchanged {
        if immediate {
            flush_dirty_now(preset.as_deref(), cx);
        }
        return;
    }
    let text_copy = text.clone();
    let updated = cx.update_global::<Pcg, _>(|g, _| {
        let at = target_view.map_or(Some(g.0.selected), |v| g.0.index_of(v))?;
        let tab = g.0.tabs.get_mut(at)?;
        if tab.draft != text_copy {
            tab.set_pane_draft(&text_copy);
            tab.clear_held_enter();
        }
        let persist = tab
            .queue
            .editing
            .as_ref()
            .map_or_else(|| text_copy.clone(), |e| e.prior_draft.clone());
        Some((tab.view_id, tab_draft_key(tab), persist))
    });
    if let Some((v, key, persist_text)) = updated {
        match &mut ws.live_draft {
            Some((pg, pv, p)) => {
                (*pg, *pv) = (gen_id, v);
                p.clone_from(&text_copy);
            }
            None => ws.live_draft = Some((gen_id, v, text_copy.clone())),
        }
        if let Some(k) = key {
            record_and_persist(preset.as_deref(), &k, &persist_text, immediate, cx);
        } else if immediate {
            flush_dirty_now(preset.as_deref(), cx);
        }
    }
}

pub(crate) fn set_live_draft_snapshot(
    ws: &mut WingsWorkspace,
    view_id: Option<u64>,
    text: String,
    cx: &mut C<'_>,
) {
    ws.live_draft = view_id.map(|v| (ws.live.connection_generation, v, text.clone()));
    ws.workspace.composer.text.clone_from(&text);
    ws.sync_composer_input(cx);
    if !ws.is_live_mode() {
        return;
    }
    if let Some(vid) = view_id {
        let preset = ws.options.state_preset.clone();
        let keys = cx.try_global::<Pcg>().and_then(|g| {
            let tab = g.0.tabs.iter().find(|t| t.view_id == vid)?;
            let prof = norm_profile(&tab.profile);
            let stored =
                (!tab.chat.stored.is_empty()).then(|| format!("{prof}:{}", tab.chat.stored));
            let runtime = (!tab.chat.id.is_empty()).then(|| format!("{prof}:{}", tab.chat.id));
            let persist = tab.queue.editing.as_ref().map(|e| e.prior_draft.clone());
            Some((tab_draft_key(tab), stored, runtime, persist))
        });
        if let Some((primary, stored, runtime, persist)) = keys {
            let disk_text = persist.as_deref().unwrap_or(text.as_str());
            if unsent::persist_snapshot_clear(cx, disk_text) {
                for extra in [stored, runtime].into_iter().flatten() {
                    if disk_text.trim().is_empty() && primary.as_deref() != Some(extra.as_str()) {
                        record_and_persist(preset.as_deref(), &extra, "", true, cx);
                    }
                }
                if let Some(k) = primary {
                    record_and_persist(preset.as_deref(), &k, disk_text, true, cx);
                }
            }
        }
        super::sounds_glue::on_sync(ws, cx);
        ws.sync_guidance(cx);
    }
}

pub(crate) fn sync_live_draft(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    if ws.is_live_mode() {
        restore_live_draft(ws, cx);
        restored::sync(ws, cx);
    }
}

fn restore_live_draft(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let gen_id = ws.live.connection_generation;
    let next = cx.try_global::<Pcg>().and_then(|g| {
        let t = sync_target_tab(ws, &g.0)?;
        let keep = match &ws.live_draft {
            Some((pg, pv, p)) if (*pg, *pv) == (gen_id, t.view_id) => t.draft == *p,
            None if ws.composer_owner.is_none() => {
                t.draft.is_empty() && !ws.workspace.composer.text.is_empty()
            }
            _ => false,
        };
        let draft = (!keep).then(|| t.draft.clone());
        Some((
            t.view_id,
            draft,
            tab_draft_key(t),
            t.draft.is_empty(),
            t.queue.editing.is_some(),
        ))
    });
    let Some((v, next_draft, cur_key, tab_empty, editing_queued)) = next else {
        return;
    };
    let switching = ws.composer_owner.is_some_and(|owner| owner != (gen_id, v));
    if switching && let Some(text) = ws.pending_composer_change(cx) {
        ws.workspace.composer.text = text;
        ws.flush_live_draft(cx);
    }
    if let Some(draft) = next_draft {
        let changed = ws.workspace.composer.text != draft;
        ws.live_draft = Some((gen_id, v, draft.clone()));
        if changed {
            ws.workspace.composer.text = draft;
            if !switching {
                ws.sync_composer_input(cx);
            }
        }
    } else if ws.live_draft.is_none() {
        ws.live_draft = Some((gen_id, v, String::new()));
    }
    if ws.options.state_preset.is_some() {
        return;
    }
    ensure_global(None, cx);
    if !cx.has_global::<DraftStoreGlobal>() {
        return;
    }
    let restored = cx.update_global::<DraftStoreGlobal, _>(|g, _| {
        if g.last_gen != gen_id {
            g.last_gen = gen_id;
            g.seen_keys.clear();
        } else if g.seen_keys.len() >= MAX_SEEN_KEYS && !g.seen_keys.contains_key(&v) {
            g.seen_keys.clear();
        }
        let prev = g.seen_keys.insert(v, cur_key.clone());
        let key_changed = prev.as_ref() != Some(&cur_key);
        if !editing_queued && key_changed && tab_empty && ws.workspace.composer.text.is_empty() {
            cur_key
                .as_deref()
                .and_then(|k| g.store.get(k))
                .map(str::to_owned)
        } else {
            None
        }
    });
    if let Some(saved) = restored {
        let applied = cx.update_global::<Pcg, _>(|g, _| {
            let Some(tab) = g.0.tabs.iter_mut().find(|t| t.view_id == v) else {
                return false;
            };
            if !tab.draft.is_empty() {
                return false;
            }
            tab.set_pane_draft(&saved);
            true
        });
        if applied {
            ws.live_draft = Some((gen_id, v, saved.clone()));
            ws.workspace.composer.text = saved;
            if !switching {
                ws.sync_composer_input(cx);
            }
        }
    }
}

pub(crate) fn remove_session(ws: &WingsWorkspace, profile: &str, sid: &str, cx: &mut C<'_>) {
    let key = format!("{}:{sid}", norm_profile(profile));
    record_and_persist(ws.options.state_preset.as_deref(), &key, "", true, cx);
}

#[cfg(test)]
#[path = "draft_store_tests.rs"]
mod tests;

#[cfg(test)]
mod multi_window_tests {
    use gpui::{BorrowAppContext, TestAppContext};
    use tokio::sync::mpsc;
    use wings_protocol::api::Command;
    use wings_protocol::core::{Client, Phase, Tab};

    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{RuntimeOptions, install_test_guards};

    fn setup_two_tab_client(cx: &mut TestAppContext) -> mpsc::UnboundedReceiver<Command> {
        install_test_guards();
        let (tx, rx) = mpsc::unbounded_channel();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            let mut a = Tab::new(1);
            a.chat.stored = "sess-a".into();
            a.chat.id = "sess-a".into();
            a.draft = "draft-a".into();
            let mut b = Tab::new(2);
            b.chat.stored = "sess-b".into();
            b.chat.id = "sess-b".into();
            b.draft = "draft-b".into();
            client.tabs = vec![a, b];
            client.selected = 0;
            cx.set_global(Pcg(client));
        });
        rx
    }

    #[gpui::test]
    fn flush_and_sync_stay_bound_to_window_view_id_when_selected_changes(cx: &mut TestAppContext) {
        let _rx = setup_two_tab_client(cx);
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        let win_a = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            )
        });
        win_a
            .update(cx, |ws, w, cx| {
                ws.sync_live_after(w, cx);
                assert_eq!(displayed_view_id(ws), Some(1));
                assert_eq!(ws.workspace.composer.text, "draft-a");
            })
            .unwrap();

        // Another window moves global selected to tab B without reprojecting window A.
        cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.selected = 1));

        // Window A sync/render and typing stay bound to tab A; tab B stays untouched.
        win_a
            .update(cx, |ws, _, cx| {
                ws.sync_live_draft(cx);
                assert_eq!(ws.workspace.composer.text, "draft-a");
                ws.workspace.composer.text = "typed-in-a".into();
                ws.flush_live_draft(cx);
                assert!(ws.is_active_tab_online(cx));
            })
            .unwrap();
        cx.update(|cx| {
            let tabs = &cx.global::<Pcg>().0.tabs;
            assert_eq!(tabs[0].draft, "typed-in-a");
            assert_eq!(tabs[1].draft, "draft-b");
        });

        // If tab A is retrying while selected tab B is healthy, window A checks tab A.
        cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].retry = true));
        win_a
            .update(cx, |ws, _, cx| {
                assert!(!ws.is_view_online(1, cx));
                assert!(ws.is_view_online(2, cx));
                assert!(!ws.is_active_tab_online(cx));
            })
            .unwrap();

        // If tab A is closed while window A still points at it, flush refuses to overwrite tab B.
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs.remove(0);
                g.0.selected = 0;
            });
        });
        win_a
            .update(cx, |ws, _, cx| {
                ws.workspace.composer.text = "stale-a".into();
                ws.flush_live_draft(cx);
                assert!(!ws.is_active_tab_online(cx));
            })
            .unwrap();
        cx.update(|cx| {
            assert_eq!(cx.global::<Pcg>().0.tabs[0].view_id, 2);
            assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "draft-b");
        });
    }

    #[gpui::test]
    fn closed_view_does_not_rebind_on_sync_live_draft_before_projection(cx: &mut TestAppContext) {
        let _rx = setup_two_tab_client(cx);
        cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.selected = 1));
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        let win_b = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            );
            ws.sync_live_after(w, cx);
            ws.live.multi_window_pinned = true;
            ws
        });
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs.remove(1);
                g.0.selected = 0;
            });
        });
        win_b
            .update(cx, |ws, w, cx| {
                // Repaint/sync before full projection must not rebind stale B editor to A.
                ws.sync_live_draft(cx);
                assert_eq!(displayed_view_id(ws), Some(2));
                assert_eq!(ws.workspace.composer.text, "draft-b");
                ws.workspace.composer.text = "typed-under-stale-b".into();
                ws.flush_live_draft(cx);
                assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "draft-a");

                // Same when only `last_timeline_rev` holds the closed view.
                let gen_id = ws.live.connection_generation;
                ws.live_draft = None;
                ws.sync_live_draft(cx);
                assert!(ws.live_draft.is_none());
                ws.flush_live_draft(cx);
                assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "draft-a");

                // Same when only `live_draft` for the current generation holds the closed view.
                ws.live.last_timeline_rev = None;
                ws.live_draft = Some((gen_id, 2, "draft-b".into()));
                ws.sync_live_draft(cx);
                assert_eq!(displayed_view_id(ws), Some(2));
                ws.flush_live_draft(cx);
                assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "draft-a");

                // Full replacement projection rebinds transcript and editor together to A.
                ws.sync_live_after(w, cx);
                assert_eq!(displayed_view_id(ws), Some(1));
                assert_eq!(ws.workspace.composer.text, "draft-a");
            })
            .unwrap();
    }
}
