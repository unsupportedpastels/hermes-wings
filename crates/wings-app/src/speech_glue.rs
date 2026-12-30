//! Reads finished replies aloud: the composer toggle and turn tracking.
//!
//! Each window follows the chat it shows. A reply is spoken once, when its live turn ends;
//! opening a chat or turning the setting on never reads an older reply. A reply that lands while
//! another is playing waits, and only the newest one is kept.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui::{App, BorrowAppContext, Context, EntityId, Global, WeakEntity};
use wings_composer::model::ComposerAction;
use wings_i18n::generated::strings as s;
use wings_platform::audio_out;
use wings_protocol::api::Connection;
use wings_protocol::core::chat::Row;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::speech_text::speakable;
use wings_protocol::tts::{
    READ_ALOUD_LEASE, SpeakInput, TurnOutcomeEpoch, set_tts_lease, turn_outcome_epoch,
};
use wings_shell::model::ToastTone;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::prefs;
use crate::runtime::sanitize_error_message;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

use player::{Gateway, NO_OUTPUT_MSG, Out, play};

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

const AUTO_SPEAK_KEY: &str = "hermes.desktop.autoSpeakReplies";
const OFFLINE_MSG: &str = "Connect to a Hermes server to read replies aloud";
const MAX_WATCHED_WINDOWS: usize = 64;
const MAX_SPOKEN_KEYS: usize = 256;
const MAX_LEASE_OWNERS: usize = 64;

/// One reply to speak and the gateway that synthesizes it.
#[derive(Clone)]
pub(crate) struct SpeakJob {
    conn: Connection,
    profile: String,
    text: String,
    /// Told once the first words are heard.
    started: Option<async_channel::Sender<()>>,
}

type LeaseOwner = (String, String);
type LeaseTarget = (LeaseOwner, Connection);
type SpokenKey = (String, String, String, u64);
type LeaseSlotRef = Arc<Mutex<LeaseSlot>>;
type LeaseSpawn = (LeaseFn, LeaseSlotRef, String);

/// Window and tab scope attached to an active or waiting speech job.
#[derive(Clone)]
struct JobScope {
    owner: WeakEntity<Ws>,
    connection_id: String,
    profile: String,
    view_id: u64,
    binding: u64,
    session_id: String,
}

type QueuedJob = (SpeakJob, JobScope);

struct ActiveJob {
    started: bool,
    seq: u64,
    cancel: Arc<AtomicBool>,
    scope: JobScope,
}

#[derive(Default)]
struct LeaseSlot {
    pending: Option<(Connection, bool)>,
    running: bool,
}

struct LeaseRunningGuard(LeaseSlotRef, bool);
impl Drop for LeaseRunningGuard {
    fn drop(&mut self) {
        if self.1 {
            lock_or(&self.0).running = false;
        }
    }
}

fn lock_or<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reports once when speech ends. A closed channel means it could not run.
type SpeakFn = Arc<dyn Fn(SpeakJob, Arc<AtomicBool>) -> async_channel::Receiver<Out>>;
type LeaseFn = Arc<dyn Fn(&Connection, &str, bool) + Send + Sync>;

/// Effects behind the controller, replaceable in tests.
#[derive(Clone)]
struct SpeechIo {
    available: fn() -> bool,
    speak: SpeakFn,
    lease: LeaseFn,
}

impl Default for SpeechIo {
    fn default() -> Self {
        Self {
            available: audio_out::available,
            speak: Arc::new(start_speaking),
            lease: Arc::new(|conn, profile, active| {
                // Warm-up only saves time on the first reply; the toggle never depends on it.
                let _ = set_tts_lease(conn, Some(profile), READ_ALOUD_LEASE, active);
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Watched {
    connection_id: String,
    profile: String,
    view_id: u64,
    binding: u64,
    session_id: String,
    running: bool,
    /// Key of the newest normally completed reply when the running turn began.
    reply_key: Option<u64>,
    /// Turn-outcome epoch observed when the running turn began.
    outcome: TurnOutcomeEpoch,
}

impl Watched {
    fn same_tab(&self, o: &Self) -> bool {
        (
            self.connection_id.as_str(),
            self.profile.as_str(),
            self.view_id,
            self.binding,
        ) == (
            o.connection_id.as_str(),
            o.profile.as_str(),
            o.view_id,
            o.binding,
        )
    }
    fn lease_owner(&self) -> LeaseOwner {
        (self.connection_id.clone(), self.profile.clone())
    }
}

/// App-wide read-aloud state shared by every window.
#[derive(Default)]
struct SpeakController {
    io: SpeechIo,
    /// `None` until the saved preference is read.
    enabled: Option<bool>,
    seq: u64,
    active: Option<ActiveJob>,
    held: Option<QueuedJob>,
    watched: HashMap<EntityId, Watched>,
    window_refs: HashMap<EntityId, WeakEntity<Ws>>,
    spoken: VecDeque<SpokenKey>,
    /// The reply the user asked for with its own button.
    manual: Option<manual::Reading>,
    leased: HashMap<LeaseOwner, Connection>,
    lease_queues: HashMap<LeaseOwner, LeaseSlotRef>,
    #[cfg(test)]
    lease_threads: Vec<std::thread::JoinHandle<()>>,
}

impl Global for SpeakController {}

impl SpeakController {
    fn stop(&mut self) {
        self.held = None;
        if let Some(active) = self.active.take() {
            active.cancel.store(true, Ordering::Release);
        }
    }

    fn cancel_matching(&mut self, drop_job: impl Fn(&JobScope) -> bool) -> bool {
        if self.held.as_ref().is_some_and(|(_, s)| drop_job(s)) {
            self.held = None;
        }
        if let Some(active) = self.active.take_if(|a| drop_job(&a.scope)) {
            active.cancel.store(true, Ordering::Release);
            return self.held.is_some();
        }
        false
    }

    fn prune_dead_watched(&mut self) {
        let dead: Vec<EntityId> = self
            .window_refs
            .iter()
            .filter_map(|(&id, w)| w.upgrade().is_none().then_some(id))
            .collect();
        for id in dead {
            self.window_refs.remove(&id);
            self.watched.remove(&id);
        }
    }

    fn record_spoken(&mut self, key: SpokenKey) -> bool {
        if self.spoken.contains(&key) {
            return false;
        }
        if self.spoken.len() >= MAX_SPOKEN_KEYS {
            self.spoken.pop_front();
        }
        self.spoken.push_back(key);
        true
    }

    /// Records `next` for `window`; true when its live turn just ended normally with a new reply.
    fn turn_finished(&mut self, window: EntityId, mut next: Watched, failed: bool) -> bool {
        let mut spoken_key = None;
        if let Some(prev) = self.watched.get(&window)
            && prev.same_tab(&next)
            && (prev.session_id.is_empty() || prev.session_id == next.session_id)
            && prev.running
        {
            if next.running {
                (next.reply_key, next.outcome) = (prev.reply_key, prev.outcome);
            } else {
                let interrupted = next.outcome.interrupted > prev.outcome.interrupted
                    && next.outcome.interrupted > next.outcome.completed;
                if !failed
                    && !interrupted
                    && let Some(rk) = next.reply_key
                    && prev.reply_key != Some(rk)
                {
                    let k = (
                        next.connection_id.clone(),
                        next.profile.clone(),
                        next.session_id.clone(),
                        rk,
                    );
                    spoken_key = Some(k);
                }
            }
        }
        if self.watched.len() >= MAX_WATCHED_WINDOWS && !self.watched.contains_key(&window) {
            self.watched.clear();
            self.window_refs.clear();
        }
        self.watched.insert(window, next);
        // The same chat open in multiple windows is read once.
        spoken_key.is_some_and(|key| self.record_spoken(key))
    }

    fn enqueue_lease(&mut self, (owner, conn): LeaseTarget, active: bool) -> Option<LeaseSpawn> {
        if !self.lease_queues.contains_key(&owner) && self.lease_queues.len() >= MAX_LEASE_OWNERS {
            self.lease_queues
                .retain(|_, q| Arc::strong_count(q) > 1 || lock_or(q).running);
        }
        let slot = Arc::clone(self.lease_queues.entry(owner.clone()).or_default());
        let mut guard = lock_or(&slot);
        guard.pending = Some((conn, active));
        if guard.running {
            return None;
        }
        guard.running = true;
        drop(guard);
        Some((Arc::clone(&self.io.lease), slot, owner.1))
    }

    fn reconcile_leases(&mut self, current: Option<&LeaseTarget>) -> Vec<LeaseSpawn> {
        self.prune_dead_watched();
        let mut spawns = Vec::new();
        let stale: Vec<LeaseOwner> = self
            .leased
            .keys()
            .filter(|o| !self.watched.values().any(|w| w.lease_owner() == **o))
            .cloned()
            .collect();
        for owner in stale {
            if let Some(old) = self.leased.remove(&owner)
                && let Some(step) = self.enqueue_lease((owner, old), false)
            {
                spawns.push(step);
            }
        }
        if let Some((owner, conn)) = current {
            if let Some(existing) = self.leased.get_mut(owner) {
                if existing.url == conn.url {
                    *existing = conn.clone();
                }
            } else if self.leased.len() < MAX_LEASE_OWNERS {
                self.leased.insert(owner.clone(), conn.clone());
                if let Some(step) = self.enqueue_lease((owner.clone(), conn.clone()), true) {
                    spawns.push(step);
                }
            }
        }
        spawns
    }

    fn release_all_leases(&mut self) -> Vec<LeaseSpawn> {
        let targets: Vec<LeaseTarget> = self.leased.drain().collect();
        targets
            .into_iter()
            .filter_map(|t| self.enqueue_lease(t, false))
            .collect()
    }
}

fn tab_session_id(tab: &Tab) -> &str {
    if tab.chat.id.is_empty() {
        &tab.chat.stored
    } else {
        &tab.chat.id
    }
}

fn displayed_tab<'a>(ws: &Ws, client: &'a Client) -> Option<&'a Tab> {
    let vid = ws
        .live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| crate::workspace::draft_store::displayed_view_id(ws));
    match vid {
        Some(vid) => client.tabs.iter().find(|t| t.view_id == vid),
        None => client.tabs.get(client.selected),
    }
}

fn shared_connection_id(ws: &Ws, client: &Client) -> String {
    let clean = |raw: &str| {
        let u = crate::live_client::redact_display_url(raw);
        (!u.is_empty()).then_some(u)
    };
    client
        .gateway_url()
        .and_then(clean)
        .or_else(|| crate::voice_ctrl::active_conn(ws).and_then(|c| clean(&c.url)))
        .or_else(|| {
            let cid = ws.workspace.connection_id.trim();
            (!cid.is_empty()).then(|| cid.to_owned())
        })
        .unwrap_or_else(|| "local".to_owned())
}

fn scope_matches_watched(s: &JobScope, w: &Watched) -> bool {
    let same_sid =
        s.session_id == w.session_id || (s.session_id.is_empty() && !w.session_id.is_empty());
    s.connection_id == w.connection_id
        && s.profile == w.profile
        && s.view_id == w.view_id
        && s.binding == w.binding
        && same_sid
}

fn scope_still_valid(scope: &JobScope, cx: &App) -> bool {
    let Some(entity) = scope.owner.upgrade().filter(|_| cx.has_global::<Pcg>()) else {
        return false;
    };
    let ws = entity.read(cx);
    if !ws.is_live_mode() || ws.connection_mode != ConnectionMode::Connected {
        return false;
    }
    let client = &cx.global::<Pcg>().0;
    let Some(tab) = displayed_tab(ws, client).filter(|t| client.phase_for(t) == Phase::Online)
    else {
        return false;
    };
    scope_matches_watched(scope, &watch_tab(tab, shared_connection_id(ws, client)))
}

fn watch_tab(tab: &Tab, connection_id: String) -> Watched {
    Watched {
        connection_id,
        profile: norm_profile(&tab.profile).to_owned(),
        view_id: tab.view_id,
        binding: tab.binding,
        session_id: tab_session_id(tab).to_owned(),
        running: tab.chat.busy,
        reply_key: latest_reply_row(tab).map(|r| r.key),
        outcome: turn_outcome_epoch(tab.view_id),
    }
}

fn is_reply(role: &str) -> bool {
    matches!(role, "assistant" | "model")
}

/// The last normally completed non-empty reply after the newest user message.
///
/// Rejects partial rows stopped without `message.complete` (`completed_at_ms == None`) and
/// stopped replies and replies followed by an `"error"` or `"Stopped"` row in the same turn.
fn latest_reply_row(tab: &Tab) -> Option<&Row> {
    for row in tab.rows().iter().rev() {
        if row.role == "user" {
            return None;
        }
        if row.role == "error" || row.interrupted || (row.role == "system" && row.text == "Stopped")
        {
            return None;
        }
        if is_reply(row.role) && !row.streaming && !row.text.trim().is_empty() {
            return row.completed_at_ms.map(|_| row);
        }
    }
    None
}

/// The last settled reply after the newest user message, so paged-in history is never read.
fn latest_reply(tab: &Tab) -> Option<String> {
    latest_reply_row(tab).map(|r| r.text.trim().to_owned())
}

fn speak_job(job: &SpeakJob, cancel: &AtomicBool) -> Out {
    let voice = Gateway {
        conn: &job.conn,
        profile: Some(&job.profile),
    };
    let text = speakable(&job.text);
    if text.is_empty() {
        return Ok(());
    }
    let sink = audio_out::platform_sink().ok_or_else(|| NO_OUTPUT_MSG.to_owned())?;
    let mut frames = vec![SpeakInput::End, SpeakInput::Text(text)];
    play(&voice, sink, &mut || frames.pop(), cancel, &mut |_| {
        if let Some(started) = &job.started {
            let _ = started.try_send(());
        }
    })
}

fn start_speaking(job: SpeakJob, cancel: Arc<AtomicBool>) -> async_channel::Receiver<Out> {
    let (tx, rx) = async_channel::bounded(1);
    // A failed spawn drops `tx`, which closes the channel.
    let _ = std::thread::Builder::new()
        .name("wings-speak".into())
        .spawn(move || {
            let _ = tx.send_blocking(speak_job(&job, &cancel));
        });
    rx
}

fn launch((mut job, scope): QueuedJob, cx: &mut App) {
    let started = cx.update_default_global::<SpeakController, _>(|c, _| {
        if c.active.is_some() {
            c.held = Some((job.clone(), scope.clone()));
            return None;
        }
        c.held = None;
        c.seq = c.seq.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        c.active = Some(ActiveJob {
            started: false,
            seq: c.seq,
            cancel: Arc::clone(&cancel),
            scope: scope.clone(),
        });
        Some((c.seq, cancel, Arc::clone(&c.io.speak)))
    });
    let Some((seq, cancel, speak)) = started else {
        return;
    };
    let (owner, token) = (scope.owner, job.conn.token.clone());
    job.started = Some(manual::track_audio(owner.clone(), seq, cx));
    let rx = speak(job, cancel);
    cx.spawn(async move |cx| {
        let out = rx
            .recv()
            .await
            .unwrap_or_else(|_| Err("Speech stopped unexpectedly.".to_owned()));
        cx.update(|cx| finish(seq, out, &token, owner, cx));
    })
    .detach();
}

fn launch_next_held(cx: &mut App) {
    let Some(next) = cx.update_default_global::<SpeakController, _>(|c, _| {
        (c.active.is_none() && c.enabled == Some(true))
            .then(|| c.held.take())
            .flatten()
    }) else {
        return;
    };
    if crate::voice_ctrl::active_dictation_count(cx) == 0 && scope_still_valid(&next.1, cx) {
        launch(next, cx);
    }
}

fn finish(seq: u64, out: Out, token: &str, owner: WeakEntity<Ws>, cx: &mut App) {
    let current = cx.update_default_global::<SpeakController, _>(|c, _| {
        c.active.take_if(|a| a.seq == seq).is_some()
    });
    manual::refresh(&owner, cx);
    if !current {
        return;
    }
    if let Err(raw) = out {
        let _ = owner.update(cx, |ws, cx| {
            let card = ws.active_card_token(cx);
            let clean = sanitize_error_message(&raw, &[token, &card]);
            let msg = Some(clean).filter(|m| !m.is_empty());
            ws.push_toast("Could not read the reply aloud", msg, ToastTone::Warning);
            cx.notify();
        });
    }
    launch_next_held(cx);
}

/// Cuts any reply being read and drops the one waiting.
pub(crate) fn stop_speaking(cx: &mut App) {
    if cx.has_global::<SpeakController>() {
        cx.update_global::<SpeakController, _>(|c, _| c.stop());
    }
}

/// Sends each owner's newest TTS lease intent, one request at a time.
fn run_lease_spawns(spawns: Vec<LeaseSpawn>, cx: &mut App) {
    #[cfg(not(test))]
    let _ = cx;
    for (lease, slot, profile) in spawns {
        let worker_slot = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("wings-tts-lease".into())
            .spawn(move || {
                let mut guard = LeaseRunningGuard(Arc::clone(&worker_slot), true);
                loop {
                    let next = {
                        let mut s = lock_or(&worker_slot);
                        s.pending.take().or_else(|| {
                            (s.running, guard.1) = (false, false);
                            None
                        })
                    };
                    let Some((conn, active)) = next else { break };
                    lease(&conn, &profile, active);
                }
            });
        match spawned {
            Ok(handle) => {
                #[cfg(test)]
                cx.update_global::<SpeakController, _>(|c, _| {
                    c.lease_threads.retain(|h| !h.is_finished());
                    c.lease_threads.push(handle);
                });
                #[cfg(not(test))]
                let _ = handle;
            }
            Err(_) => lock_or(&slot).running = false,
        }
    }
}

fn persist(ws: &mut Ws, on: bool) {
    let value = Some(on.to_string());
    ws.secondary
        .shared_prefs
        .set_entry(AUTO_SPEAK_KEY.to_owned(), value.clone());
    if ws.options.state_preset.is_none()
        && !cfg!(test)
        && !os_keychain_denied()
        && let Some(path) = prefs::default_path()
    {
        let updates = BTreeMap::from([(AUTO_SPEAK_KEY.to_owned(), value)]);
        let _ = prefs::schedule_shared_ui_prefs_update(&path, &updates);
    }
}

fn saved_choice(ws: &Ws) -> bool {
    ws.options.state_preset.is_none()
        && prefs::load_shared_ui_prefs()
            .get(AUTO_SPEAK_KEY)
            .is_some_and(|v| v.trim() == "true")
}

fn enabled(ws: &Ws, cx: &mut App) -> bool {
    cx.update_default_global::<SpeakController, _>(|c, _| {
        *c.enabled.get_or_insert_with(|| saved_choice(ws))
    })
}

/// Handles the composer's "Read replies aloud" toggle.
fn toggle_speak_replies(ws: &mut Ws, cx: &mut Cx<'_>) {
    ws.workspace
        .composer
        .apply_action(ComposerAction::DismissMenu);
    ws.workspace.composer.dismiss_completions();
    cx.notify();
    let on = !enabled(ws, cx);
    if ws.connection_mode == ConnectionMode::Fixture {
        return ws.push_toast(s::NOTIFICATIONS_VOICE_UNAVAILABLE, None, ToastTone::Neutral);
    }
    if on {
        let ready = cx.global::<SpeakController>().io.available;
        let refusal = if !ws.is_live_online(cx) {
            Some((OFFLINE_MSG, ToastTone::Neutral))
        } else if !ready() {
            Some((NO_OUTPUT_MSG, ToastTone::Warning))
        } else {
            None
        };
        if let Some((msg, tone)) = refusal {
            return ws.push_toast(s::COMPOSER_SPEAK_REPLIES, Some(msg.to_owned()), tone);
        }
    }
    let spawns = cx.update_global::<SpeakController, _>(|c, _| {
        c.enabled = Some(on);
        c.watched.clear();
        c.window_refs.clear();
        if !on {
            c.held = None;
            if !c
                .manual
                .as_ref()
                .zip(c.active.as_ref())
                .is_some_and(|(r, a)| r.seq == a.seq)
            {
                c.stop();
            }
            c.release_all_leases()
        } else {
            Vec::new()
        }
    });
    ws.workspace.composer.speak_replies = on;
    persist(ws, on);
    auto_tts::mark_chosen(cx);
    run_lease_spawns(spawns, cx);
    if on {
        on_sync(ws, cx);
    }
}

/// What happens to speech when its owner stops following the chat.
#[derive(Clone, Copy)]
enum Exit {
    Page,
    Offline,
    Closed,
}

fn leave(window: EntityId, exit: Exit, cx: &mut App) {
    let Some(c) = cx.try_global::<SpeakController>() else {
        return;
    };
    let mine = |s: &JobScope| s.owner.entity_id() == window;
    let queued = c.held.as_ref().is_some_and(|(_, s)| mine(s));
    let stop = c.active.as_ref().is_some_and(|a| {
        mine(&a.scope)
            && match exit {
                Exit::Page => false,
                Exit::Offline => !a.started,
                Exit::Closed => true,
            }
    });
    if !queued && !stop && !c.watched.contains_key(&window) {
        return;
    }
    let (spawns, promote) = cx.update_global::<SpeakController, _>(|c, _| {
        c.watched.remove(&window);
        c.window_refs.remove(&window);
        if queued {
            c.held = None;
        }
        let promote = stop && c.cancel_matching(mine);
        (c.reconcile_leases(None), promote)
    });
    run_lease_spawns(spawns, cx);
    if promote {
        cx.defer(launch_next_held);
    }
}

pub(crate) fn watch_window(cx: &Cx<'_>) {
    let owner = cx.entity_id();
    cx.on_release(move |_, cx| leave(owner, Exit::Closed, cx))
        .detach();
}

/// Leaving the page drops subscriptions and held replies, not an existing player.
pub(crate) fn left_chat(ws: &Ws, cx: &mut Cx<'_>) -> bool {
    let exit = if ws.connection_mode != ConnectionMode::Connected {
        Exit::Offline
    } else if !crate::voice_start::Place::on_chat_page(ws) {
        Exit::Page
    } else {
        return false;
    };
    leave(cx.entity_id(), exit, cx);
    true
}

/// Follows the shown chat after each client sync and speaks a reply when its turn ends.
fn on_sync(ws: &Ws, cx: &mut Cx<'_>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    auto_tts::maybe_import(ws, cx);
    let on = enabled(ws, cx);
    if ws.workspace.composer.speak_replies != on {
        let owner = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = owner.update(cx, |ws, cx| {
                ws.workspace.composer.speak_replies = on;
                cx.notify();
            });
        });
    }
    if (!on && cx.global::<SpeakController>().active.is_none()) || left_chat(ws, cx) {
        return;
    }
    let (window, owner) = (cx.entity_id(), cx.weak_entity());
    let client = &cx.global::<Pcg>().0;
    let Some(tab) = displayed_tab(ws, client) else {
        return leave(window, Exit::Closed, cx);
    };
    if client.phase_for(tab) != Phase::Online {
        return leave(window, Exit::Offline, cx);
    }
    if !on {
        return manual::follow(ws, cx);
    }
    let next = watch_tab(tab, shared_connection_id(ws, client));
    let (failed, conn, reply) = (
        !tab.error.is_empty(),
        crate::voice_ctrl::active_conn(ws),
        latest_reply(tab),
    );
    let target = conn.map(|conn| (next.lease_owner(), conn));
    let (finished, spawns, promote) = cx.update_global::<SpeakController, _>(|c, _| {
        c.window_refs.insert(window, owner.clone());
        c.prune_dead_watched();
        let promote = c.cancel_matching(|s| {
            s.owner.upgrade().is_none()
                || (s.owner.entity_id() == window && !scope_matches_watched(s, &next))
        });
        let finished = c.turn_finished(window, next.clone(), failed);
        (finished, c.reconcile_leases(target.as_ref()), promote)
    });
    run_lease_spawns(spawns, cx);
    let dictating = ws.voice.is_busy() || crate::voice_ctrl::active_dictation_count(cx) > 0;
    if finished
        && !dictating
        && let (Some(text), Some((_, conn))) = (reply, target)
    {
        let scope = JobScope {
            owner,
            connection_id: next.connection_id,
            profile: next.profile.clone(),
            view_id: next.view_id,
            binding: next.binding,
            session_id: next.session_id,
        };
        launch(
            (
                SpeakJob {
                    conn,
                    profile: next.profile,
                    text,
                    started: None,
                },
                scope,
            ),
            cx,
        );
    } else if promote {
        cx.defer(launch_next_held);
    }
}

impl WingsWorkspace {
    /// Turns reading replies aloud on or off from the composer menu.
    pub fn toggle_speak_replies(&mut self, cx: &mut Context<Self>) {
        toggle_speak_replies(self, cx);
    }

    /// Speaks a reply that finished since the last client sync.
    pub fn sync_speak_replies(&self, cx: &mut Context<Self>) {
        on_sync(self, cx);
    }
}

#[path = "speech_auto_tts.rs"]
mod auto_tts;
#[path = "speech_manual.rs"]
pub(crate) mod manual;
#[path = "speech_play.rs"]
mod player;
#[cfg(test)]
#[path = "speech_glue_tests.rs"]
mod tests;
#[path = "speech_voice.rs"]
pub(crate) mod voice;
