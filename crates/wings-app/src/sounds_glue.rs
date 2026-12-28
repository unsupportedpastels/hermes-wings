//! Live completion-sound tracking (`SoundsGlobal`) and unopened-session branch
//! dispatch kept alongside `workspace.rs` to stay within the 800-LOC cap.
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::{BorrowAppContext, Context, Global, Window};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_protocol::core::{Phase, Tab};
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::remote_owner::is_remote;
use wings_shell::model::ToastTone;
use wings_webview::guards::real_web_view_denied;

#[path = "sounds_glue_notify.rs"]
pub(crate) mod notify;
#[cfg(test)]
pub(crate) use notify::{
    DEFAULT_APPROVAL_BODY, MAX_SEEN_PROMPTS, ObservedPrompt, SEED_QUIET_MS, TabMeta,
    build_turn_request, prompt_owner_key, snapshot_live_client, snapshot_live_tabs,
};
pub(crate) use notify::{ObservationKey, PromptTracker, build_prompt_request};

use super::draft_store;
use crate::globals::{ProtocolClientGlobal as Pcg, SoundsGlobal};
use crate::live_bridge::native_notify::{
    NativeNotifyKind, NativeNotifyState, active_sid, dispatch_for_entity, notifications_suppressed,
    sanitize_body,
};
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;
use crate::live_project_rows::subagent_delegate_sync::sanitize_session_id;
use crate::tab_menu_glue::BranchTarget;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

#[cfg(test)]
#[path = "branch_owner_tests.rs"]
mod branch_owner_tests;

type C<'a> = Context<'a, WingsWorkspace>;
type ViewTurns = (Vec<(u64, String)>, Vec<(u64, String)>);
const MAX_IN_FLIGHT_BRANCHES: usize = 64;
const MAX_PROFILE_SLOTS: usize = 64;

/// Per-tab liveness snapshot consumed by [`SoundsTracker::observe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TabRunSnapshot {
    pub(crate) view_id: u64,
    pub(crate) binding: ObservationKey,
    pub(crate) session_id: String,
    pub(crate) running: bool,
    pub(crate) settled_assistant_count: usize,
    pub(crate) has_error: bool,
}

impl TabRunSnapshot {
    pub(crate) fn from_tab(tab: &Tab) -> Self {
        let session_id = if !tab.chat.id.is_empty() {
            tab.chat.id.clone()
        } else {
            tab.chat.stored.clone()
        };
        let settled_assistant_count = tab
            .rows()
            .iter()
            .filter(|r| matches!(r.role, "assistant" | "model") && !r.streaming)
            .count();
        Self {
            view_id: tab.view_id,
            binding: ObservationKey::of(tab),
            session_id,
            running: tab.chat.busy,
            settled_assistant_count,
            has_error: !tab.error.is_empty(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrackedTab {
    binding: ObservationKey,
    session_id: String,
    was_running: bool,
    settled_assistant_count: usize,
}

/// Session IDs whose live turn just transitioned `running: true -> false`.
#[cfg(test)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TurnTransitions {
    pub(crate) completed: Vec<String>,
    pub(crate) errored: Vec<String>,
}

/// Tracks per-tab `running` state so completion chimes fire strictly on live
/// `true -> false` transitions (never on first load or idle ticks).
#[derive(Default)]
pub(crate) struct SoundsTracker {
    generation: u64,
    tabs: HashMap<u64, TrackedTab>,
    pub(crate) profile_slots: HashMap<String, u64>,
}

impl Global for SoundsTracker {}

impl SoundsTracker {
    /// Records the active protocol `slot` for `profile` (bounded to [`MAX_PROFILE_SLOTS`]).
    pub(crate) fn note_profile_slot(&mut self, profile: &str, slot: u64) {
        let trimmed = profile.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.profile_slots.contains_key(trimmed)
            && self.profile_slots.len() >= MAX_PROFILE_SLOTS
        {
            self.profile_slots.clear();
        }
        self.profile_slots.insert(trimmed.to_owned(), slot);
    }

    /// Updates tracked tabs for `(generation, online)` and returns session IDs
    /// whose turn just finished with a settled assistant response.
    #[cfg(test)]
    pub(crate) fn observe(
        &mut self,
        generation: u64,
        online: bool,
        tabs: &[TabRunSnapshot],
    ) -> Vec<String> {
        self.observe_transitions(generation, online, tabs).completed
    }

    /// Updates tracked tabs for `(generation, online)` and returns both clean
    /// completions and errored turn transitions.
    #[cfg(test)]
    pub(crate) fn observe_transitions(
        &mut self,
        generation: u64,
        online: bool,
        tabs: &[TabRunSnapshot],
    ) -> TurnTransitions {
        let (completed, errored) = self.observe_turns(generation, online, tabs);
        TurnTransitions {
            completed: completed.into_iter().map(|(_, sid)| sid).collect(),
            errored: errored.into_iter().map(|(_, sid)| sid).collect(),
        }
    }

    fn observe_turns(
        &mut self,
        generation: u64,
        online: bool,
        tabs: &[TabRunSnapshot],
    ) -> ViewTurns {
        if !online {
            self.tabs.clear();
            self.profile_slots.clear();
            self.generation = generation;
            return (Vec::new(), Vec::new());
        }
        if self.generation != generation {
            self.tabs.clear();
            self.profile_slots.clear();
            self.generation = generation;
        }
        let (mut completed, mut errored) = (Vec::new(), Vec::new());
        for snap in tabs {
            if let Some(prev) = self.tabs.get(&snap.view_id) {
                let same_turn = prev.binding == snap.binding
                    && (matches!(snap.binding, ObservationKey::Saved(..))
                        || prev.session_id.is_empty()
                        || prev.session_id == snap.session_id);
                if same_turn && prev.was_running && !snap.running && !snap.session_id.is_empty() {
                    if snap.has_error {
                        errored.push((snap.view_id, snap.session_id.clone()));
                    } else if snap.settled_assistant_count > prev.settled_assistant_count {
                        completed.push((snap.view_id, snap.session_id.clone()));
                    }
                }
            }
            self.tabs.insert(
                snap.view_id,
                TrackedTab {
                    binding: snap.binding.clone(),
                    session_id: snap.session_id.clone(),
                    was_running: snap.running,
                    settled_assistant_count: snap.settled_assistant_count,
                },
            );
        }
        (completed, errored)
    }
}

fn dispatch_live_notifications(
    ws: &WingsWorkspace,
    gen_id: u64,
    turns: &ViewTurns,
    profile_slots: &HashMap<String, u64>,
    cx: &mut C<'_>,
) {
    let now = Instant::now();
    let selected_connected = ws.connection_mode == ConnectionMode::Connected;
    let selected_online = selected_connected
        && cx
            .try_global::<Pcg>()
            .is_some_and(|g| g.0.phase == Phase::Online);
    if selected_online && let Some(sid) = active_sid(ws, cx) {
        cx.update_default_global::<NativeNotifyState, _>(|st, _| st.note_session(&sid));
    }
    let mut snap = cx.try_global::<Pcg>().map_or_else(Default::default, |g| {
        notify::snapshot_live_client(&g.0, selected_connected, profile_slots)
    });
    let added = cx
        .update_default_global::<PromptTracker, _>(|pt, _| pt.observe_live(gen_id, &mut snap, now));
    let (card, conn) = (ws.active_card_token(cx), ws.secondary.active_secret());
    let sec = [card.as_str(), conn.as_str()];
    let event_reqs = cx
        .update_default_global::<crate::live_bridge::native_notify::events::EventNotifyTracker, _>(
            |tr, cx| {
                cx.try_global::<Pcg>().map_or_else(Vec::new, |g| {
                    tr.observe_client(gen_id, selected_connected, &g.0, profile_slots, &sec, now)
                })
            },
        );
    let ((done, errored), meta) = (turns, &snap.meta);
    if (done.is_empty() && errored.is_empty() && added.is_empty() && event_reqs.is_empty())
        || notifications_suppressed(ws)
    {
        return;
    }
    let mut reqs = Vec::with_capacity(done.len() + errored.len() + added.len());
    for (view_id, sid) in done {
        let m = meta.get(view_id);
        let body = s::NOTIFICATIONS_NATIVE_TURN_DONE_BODY;
        reqs.push(notify::build_turn_request(
            NativeNotifyKind::TurnDone,
            sid,
            m,
            body,
            &sec,
        ));
    }
    for (view_id, sid) in errored {
        let m = meta.get(view_id);
        let err = m.map_or("", |t| t.error.as_str());
        let clean = sanitize_body(err, &sec);
        let body = if clean.is_empty() {
            notify::DEFAULT_ERROR_BODY
        } else {
            &clean
        };
        reqs.push(notify::build_turn_request(
            NativeNotifyKind::TurnError,
            sid,
            m,
            body,
            &sec,
        ));
    }
    reqs.extend(added.into_iter().map(|p| build_prompt_request(p, &sec)));
    reqs.extend(event_reqs);
    dispatch_for_entity(ws, reqs, &sec, cx);
}

/// Observes live tab transitions, plays completion chimes via [`SoundsGlobal`],
/// and dispatches native OS notifications when enabled (honoring preferences,
/// `state_preset`, and isolation guards).
pub(crate) fn on_sync(ws: &WingsWorkspace, cx: &mut C<'_>) {
    ws.sync_speak_replies(cx);
    ws.sync_wake_word(cx);
    crate::voice_conv::on_sync(ws, cx);
    let live = ws.is_live_mode();
    let selected_connected = live && ws.connection_mode == ConnectionMode::Connected;
    let gen_id = crate::live_bridge::native_notify::events::observation_epoch(cx);
    let (snapshots, active_slot, any_online) = if live {
        cx.try_global::<Pcg>().map_or_else(
            || (Vec::new(), None, false),
            |g| {
                let c = &g.0;
                let snaps: Vec<TabRunSnapshot> = c
                    .tabs
                    .iter()
                    .filter(|t| notify::tab_is_online(c, t, selected_connected))
                    .filter(|t| !c.opening_tab(t.view_id))
                    .map(TabRunSnapshot::from_tab)
                    .collect();
                let slot = (selected_connected && c.phase == Phase::Online)
                    .then(|| (c.profile().to_owned(), c.agent_slot()));
                let any = !snaps.is_empty() || slot.is_some();
                (snaps, slot, any)
            },
        )
    } else {
        (Vec::new(), None, false)
    };
    if !any_online {
        return;
    }
    let (turns, profile_slots) = cx.update_default_global::<SoundsTracker, _>(|tracker, cx| {
        // Retain a sleeping slot, not a closed tab.
        let views: HashSet<_> = cx
            .global::<Pcg>()
            .0
            .tabs
            .iter()
            .map(|t| t.view_id)
            .collect();
        tracker.tabs.retain(|id, _| views.contains(id));
        let turns = tracker.observe_turns(gen_id, true, &snapshots);
        if let Some((ref profile, slot)) = active_slot {
            tracker.note_profile_slot(profile, slot);
        }
        (turns, tracker.profile_slots.clone())
    });
    dispatch_live_notifications(ws, gen_id, &turns, &profile_slots, cx);
    let done = &turns.0;
    crate::guidance_glue::note_finished(done.iter().map(|(_, sid)| sid.as_str()), cx);
    if done.is_empty()
        || ws.options.state_preset.is_some()
        || os_keychain_denied()
        || real_web_view_denied()
        || !cx.has_global::<SoundsGlobal>()
    {
        return;
    }
    let now = Instant::now();
    cx.update_global::<SoundsGlobal, _>(|sounds, _| {
        for (_, sid) in done {
            let _ = sounds.0.turn_complete(sid, now);
        }
    });
}

#[derive(Default)]
struct BranchInFlight {
    seq: u64,
    active: HashSet<(u64, String, String)>,
}

impl Global for BranchInFlight {}

/// Revision fence extracted from a canonical `session.resume` reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResumeFence {
    pub(crate) owner_id: String,
    pub(crate) revision: u64,
    pub(crate) execution_generation: Option<u64>,
    pub(crate) subscription_id: Option<String>,
}

pub(crate) fn parse_resume_fence(
    val: &Value,
    requested_id: &str,
) -> Result<ResumeFence, &'static str> {
    let raw_owner = val["session_id"].as_str().unwrap_or(requested_id);
    let owner_id = sanitize_session_id(raw_owner)
        .ok_or("Invalid session ID returned by resume.")?
        .to_owned();
    let revision = val["revision"]
        .as_u64()
        .ok_or("Could not read session revision.")?;
    let execution_generation = val["execution_generation"].as_u64();
    let subscription_id = val["subscription_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(ResumeFence {
        owner_id,
        revision,
        execution_generation,
        subscription_id,
    })
}

pub(crate) fn build_branch_mutate_params(fence: &ResumeFence, request_id: &str) -> Value {
    let mut params = json!({
        "session_id": fence.owner_id,
        "request_id": request_id,
        "expected_revision": fence.revision,
        "operation": "branch",
        "payload": {},
    });
    if let Some(gen_id) = fence.execution_generation {
        params["expected_generation"] = json!(gen_id);
    }
    params
}

pub(crate) fn parse_branched_session_id(
    val: &Value,
    requested_id: &str,
    owner_id: &str,
) -> Option<String> {
    let raw = val["branched_session_id"].as_str()?;
    let clean = sanitize_session_id(raw)?;
    (clean != requested_id && clean != owner_id).then(|| clean.to_owned())
}

fn next_branch_request_id(seq: u64) -> String {
    let pid = std::process::id();
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let h = RandomState::new().hash_one((pid, seq, ns)) as u32;
    format!("branch-{pid}-{seq}-{ns:x}-{h:08x}")
}

fn clear_in_flight(key: &(u64, String, String), cx: &mut C<'_>) {
    if cx.has_global::<BranchInFlight>() {
        cx.update_global::<BranchInFlight, _>(|state, _| {
            state.active.remove(key);
        });
    }
}

/// The temporary parent subscription belongs to the socket used to resume it.
/// Switching ordinary agents changes the front socket, not that subscription.
fn parent_rpc(
    client: &mut wings_protocol::core::Client,
    slot: u64,
    profile: &str,
    method: &'static str,
    params: Value,
) -> Option<async_channel::Receiver<Result<Value, String>>> {
    if is_remote(profile) {
        return Some(client.owned_rpc(profile, method, params));
    }
    let front = client.agent_slot();
    client.focus_slot(slot);
    let result = (client.agent_slot() == slot).then(|| client.owned_rpc(profile, method, params));
    client.focus_slot(front);
    result
}

/// Never infer the new child's owner from another agent's search results or current tab.
fn open_child(
    ws: &mut WingsWorkspace,
    profile: &str,
    child: &str,
    w: &mut Window,
    cx: &mut C<'_>,
) -> bool {
    let background = norm_profile(&ws.workspace.active_profile) != norm_profile(profile);
    if !background {
        ws.dismiss_sidebar_menus();
        ws.cancel_voice();
        ws.image_lightbox.clear();
        crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
        ws.flush_live_draft(cx);
        crate::bootstrap::perf_log::begin_session_switch(child);
    }
    let opened = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let previous = c.tabs.get(c.selected).map(|t| t.view_id);
        // A cold sibling agent inherits the front socket's machine when it dials.
        // This path is only for ordinary children, never a Fleet parent.
        let front = c.focus_home();
        if !c.open_session_in_new_tab(profile, child) {
            c.focus_slot(front);
            return false;
        }
        c.list(false);
        if background {
            crate::live_client::helpers::restore_view_guard(c, previous);
        }
        true
    });
    if opened {
        if background {
            ws.project_client_now(cx);
            crate::window_tabs::keep(ws, w, cx);
        } else {
            ws.sync_live_after(w, cx);
        }
    }
    opened
}

fn detach_if_unopened(
    slot: u64,
    profile: &str,
    requested_id: &str,
    owner_id: &str,
    sub_id: &str,
    cx: &mut C<'_>,
) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    cx.update_global::<Pcg, _>(|g, _| {
        let open = g.0.tabs.iter().any(|t| {
            belongs(t, profile) && (t.owns_session(owner_id) || t.owns_session(requested_id))
        });
        if !open && g.0.home_phase() == Phase::Online {
            let params = json!({ "session_id": owner_id, "subscription_id": sub_id });
            let _ = parent_rpc(&mut g.0, slot, profile, "session.detach", params);
        }
    });
}

fn push_branch_error(ws: &mut WingsWorkspace, err: &str, cx: &mut C<'_>) {
    let msg = ws.sanitize_toast_err(err, cx);
    ws.push_toast("Branch failed", msg, ToastTone::Warning);
    cx.notify();
}

/// Branches an unopened live session via Desktop's canonical gateway sequence:
/// `session.resume(omit_messages)` -> `session.mutate(branch)` -> `session.detach`.
pub(crate) fn start_branch_unopened(
    ws: &mut WingsWorkspace,
    profile: String,
    sid: String,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    if !ws.is_live_online(cx) {
        return;
    }
    let gen_id = ws.live.connection_generation;
    let flight_key = (gen_id, profile.clone(), sid.clone());
    let request_id = cx.update_default_global::<BranchInFlight, _>(|state, _| {
        state.active.retain(|(g, _, _)| *g == gen_id);
        if state.active.len() >= MAX_IN_FLIGHT_BRANCHES || !state.active.insert(flight_key.clone())
        {
            return None;
        }
        state.seq = state.seq.wrapping_add(1);
        Some(next_branch_request_id(state.seq))
    });
    let Some(request_id) = request_id else {
        return;
    };
    draft_store::flush_live_draft(ws, true, cx);
    let resume_params = json!({
        "session_id": sid,
        "defer_history": true,
        "omit_messages": true,
    });
    let (slot, resume_rx) = cx.update_global::<Pcg, _>(|g, _| {
        let slot = if is_remote(g.0.profile()) {
            0
        } else {
            g.0.agent_slot()
        };
        (
            slot,
            g.0.owned_rpc(&profile, "session.resume", resume_params),
        )
    });
    ws.push_toast(
        "Branching chat",
        Some(format!("Requested branch from {sid}.")),
        ToastTone::Neutral,
    );
    cx.spawn_in(window, async move |weak, cx| {
        let resume_res = resume_rx.recv().await;
        let next = weak.update_in(cx, |this, _, cx| {
            if this.is_stale_conn(gen_id) || !this.is_live_online(cx) {
                clear_in_flight(&flight_key, cx);
                return None;
            }
            let val = match resume_res {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => {
                    clear_in_flight(&flight_key, cx);
                    push_branch_error(this, &e, cx);
                    return None;
                }
                Err(_) => {
                    clear_in_flight(&flight_key, cx);
                    push_branch_error(this, "Branch request did not complete.", cx);
                    return None;
                }
            };
            let fence = match parse_resume_fence(&val, &sid) {
                Ok(f) => f,
                Err(e) => {
                    clear_in_flight(&flight_key, cx);
                    push_branch_error(this, e, cx);
                    return None;
                }
            };
            let mutate_params = build_branch_mutate_params(&fence, &request_id);
            let rx = cx.update_global::<Pcg, _>(|g, _| {
                parent_rpc(&mut g.0, slot, &profile, "session.mutate", mutate_params)
            });
            if rx.is_none() {
                clear_in_flight(&flight_key, cx);
            }
            rx.map(|rx| (fence, rx))
        });
        let Ok(Some((fence, mutate_rx))) = next else {
            return;
        };
        let mutate_res = mutate_rx.recv().await;
        let _ = weak.update_in(cx, |this, win, cx| {
            clear_in_flight(&flight_key, cx);
            if this.is_stale_conn(gen_id) || !this.is_live_online(cx) {
                return;
            }
            if let Some(sub_id) = fence.subscription_id.as_deref() {
                detach_if_unopened(slot, &profile, &sid, &fence.owner_id, sub_id, cx);
            }
            match mutate_res {
                Ok(Ok(val)) => {
                    if let Some(child_id) = parse_branched_session_id(&val, &sid, &fence.owner_id) {
                        if is_remote(&profile) {
                            let place = crate::remote_tabs::Place::Tab;
                            let id = child_id.clone();
                            crate::remote_tabs::open(this, &profile, id, place, win, cx);
                            fleet_machines::load_chats(this, &profile, true, cx);
                        } else if !open_child(this, &profile, &child_id, win, cx) {
                            return push_branch_error(this, "Could not open branched chat.", cx);
                        }
                        this.push_toast(
                            "Branched chat",
                            Some(format!("Created {child_id} from {sid}.")),
                            ToastTone::Success,
                        );
                        cx.notify();
                    } else {
                        push_branch_error(this, "Could not open branched chat.", cx);
                    }
                }
                Ok(Err(e)) => push_branch_error(this, &e, cx),
                Err(_) => push_branch_error(this, "Branch request did not complete.", cx),
            }
            crate::remote_chats::release(cx);
        });
    })
    .detach();
}

/// Whether `tab` shows a chat of agent `profile`.
fn belongs(tab: &Tab, profile: &str) -> bool {
    norm_profile(&tab.profile) == norm_profile(profile)
}

/// Fleet supplies its machine-qualified key. The ordinary sidebar menu carries its
/// owner separately, so consume it while the clicked row and anchor still match.
pub(crate) fn branch_session_of(
    ws: &mut WingsWorkspace,
    owner: Option<&str>,
    session_id: String,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let target = match owner {
        Some(profile) => Some(BranchTarget {
            profile: profile.to_owned(),
            session: session_id.clone(),
            generation: ws.live.connection_generation,
            view: None,
        }),
        None => crate::export_unopened_glue::take_branch(ws, &session_id, cx),
    };
    ws.dismiss_sidebar_menus();
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return cx.notify();
    }
    if !ws.is_live_mode() {
        let sh = Some(&mut ws.shell);
        let new_id = ws.workspace.branch_session(Some(&session_id), None, sh);
        let m = Some(format!("Created {new_id} from {session_id}."));
        ws.push_toast("Branched chat", m, ToastTone::Success);
        return cx.notify();
    }
    let Some(target) = target else {
        let why = crate::export_unopened_glue::AMBIGUOUS_SESSION_OWNER;
        return ws.toast("Branch chat", Some(why.into()), ToastTone::Warning, cx);
    };
    branch_target(ws, target, window, cx);
}

pub(crate) fn branch_target(
    ws: &mut WingsWorkspace,
    target: BranchTarget,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let Some(sid) = sanitize_session_id(target.session.trim()) else {
        return ws.toast(
            "Branch chat",
            Some("Invalid session ID.".into()),
            ToastTone::Warning,
            cx,
        );
    };
    if !ws.is_live_online(cx) {
        let m = Some("Connect to a Hermes server to branch this chat.".into());
        return ws.toast("Branch chat", m, ToastTone::Neutral, cx);
    }
    if ws.is_stale_conn(target.generation) {
        return cx.notify();
    }
    let mut tabs = cx.global::<Pcg>().0.tabs.iter().filter(|t| {
        target.view.is_none_or(|view| t.view_id == view)
            && belongs(t, &target.profile)
            && t.owns_session(sid)
    });
    if let Some(tab) = tabs.next() {
        if tabs.next().is_some() {
            return cx.notify();
        }
        let Some(row_index) = tab.rows().len().checked_sub(1) else {
            let m = Some("Send a message before branching this chat.".into());
            return ws.toast("Branch chat", m, ToastTone::Neutral, cx);
        };
        let view_id = tab.view_id;
        draft_store::flush_live_draft(ws, true, cx);
        cx.update_global::<Pcg, _>(|global, _| {
            global.0.branch_from_message(view_id, row_index);
        });
        ws.sync_live_after(window, cx);
        let m = Some(format!("Requested branch from {sid}."));
        ws.push_toast("Branching chat", m, ToastTone::Neutral);
    } else if target.view.is_some() {
        // Its original view closed or was rebound. Do not resume another chat in its place.
        return cx.notify();
    } else if os_keychain_denied() || real_web_view_denied() {
        let m = Some(format!("Open {sid} before branching a live session."));
        ws.push_toast("Branch chat", m, ToastTone::Neutral);
    } else {
        start_branch_unopened(ws, target.profile, sid.to_owned(), window, cx);
    }
    cx.notify();
}
