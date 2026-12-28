//! Live prompt tracking, post-connect quiet baseline, and notification request
//! builders extracted from `sounds_glue.rs` to stay within the 800-LOC cap.
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use gpui::Global;
use wings_i18n::generated::strings as s;
use wings_protocol::core::elsewhere::Signal;
use wings_protocol::core::error_surface::is_disk_full_message;
use wings_protocol::core::{ApprovalKind, Client, Decision, Phase, Tab};
use wings_sidebar::model::encode_fleet_agent_target;

use crate::live_bridge::native_notify::{
    ACTION_APPROVE_ID, ACTION_DENY_ID, CHOICE_APPROVE, CHOICE_DENY, NativeNotifyKind,
    NativeNotifyRequest, q_id, sanitize_body, tab_sid, truncate_session_name,
};
use crate::live_client::attention::rooms;
use crate::secret_prompt_modal::{self, model_switch};
use crate::workspace_mutations::norm_profile;

/// `DISK_FULL_NOTIFICATION_TTL_MS` (`store/notifications.ts`).
const DISK_FULL_TTL_MS: u64 = 30_000;
pub(crate) const MAX_SEEN_PROMPTS: usize = 256;
const MAX_PROMPT_OWNERS: usize = 64;
/// Post-open quiet baseline matching Desktop's `store/notify-baseline.ts` (`SEED_QUIET_MS`).
pub(crate) const SEED_QUIET_MS: u64 = 4_000;
pub(crate) const DEFAULT_ERROR_BODY: &str = "The turn ended with an error.";
pub(crate) const DEFAULT_APPROVAL_BODY: &str = "A tool action is waiting for approval.";

/// A resume allocates a new RPC binding and may also rotate the runtime id.
/// Only carry observations across that change for the very same saved chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ObservationKey {
    Local(u64),
    Saved(String, String),
}

impl ObservationKey {
    pub(crate) fn of(t: &Tab) -> Self {
        if t.chat.stored.is_empty() {
            Self::Local(t.binding)
        } else {
            Self::Saved(t.profile.clone(), t.chat.stored.clone())
        }
    }
}

/// Per-view metadata captured across all live profile slots (keyed by `view_id`, never session ID).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TabMeta {
    pub(crate) profile: Option<String>,
    pub(crate) slot: Option<u64>,
    pub(crate) view_id: u64,
    pub(crate) stored_id: Option<String>,
    pub(crate) title: String,
    pub(crate) error: String,
}

/// Observed pending prompt snapshot extracted from a live protocol tab.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ObservedPrompt {
    pub(crate) key: String,
    pub(crate) owner_key: String,
    pub(crate) kind: NativeNotifyKind,
    pub(crate) profile: Option<String>,
    pub(crate) slot: Option<u64>,
    pub(crate) view_id: Option<u64>,
    pub(crate) session_id: Option<String>,
    pub(crate) focus_session_id: Option<String>,
    pub(crate) session_title: String,
    pub(crate) prompt_id: String,
    pub(crate) approval_kind: Option<ApprovalKind>,
    pub(crate) decision: Option<Decision>,
    pub(crate) detail: String,
    /// `true` when this prompt is the tab's front answerable decision (`questions.front()`).
    pub(crate) actionable: bool,
    /// `true` when the front approval accepts the `"once"` choice (`ACTION_APPROVE_ID`).
    pub(crate) allow_approve: bool,
    /// `true` when the front approval accepts the `"deny"` choice (`ACTION_DENY_ID`).
    pub(crate) allow_deny: bool,
}

/// Stable owner connection key scoping a [`PromptTracker`] quiet baseline to one
/// `(gateway_url, profile)` slot (stable across active/parked tab switches, reset on URL moves).
pub(crate) fn prompt_owner_key(profile: &str, gateway_url: Option<&str>) -> String {
    let prof = norm_profile(profile);
    match gateway_url.map(str::trim).filter(|u| !u.is_empty()) {
        Some(url) => format!("{url}\0{prof}"),
        None => prof.to_owned(),
    }
}

fn owner_key_for_prompt(p: &ObservedPrompt) -> &str {
    if !p.owner_key.is_empty() {
        p.owner_key.as_str()
    } else {
        norm_profile(p.profile.as_deref().unwrap_or(""))
    }
}

/// Returns `true` when `tab`'s owning connection slot is online (using `Client::phase_for`
/// so parked profile reconnects stay independent of the currently selected profile).
pub(crate) fn tab_is_online(client: &Client, tab: &Tab, selected_connected: bool) -> bool {
    if client.phase_for(tab) != Phase::Online {
        return false;
    }
    selected_connected || norm_profile(&tab.profile) != norm_profile(client.profile())
}

#[derive(Default)]
struct OwnerPromptState {
    seeded: bool,
    quiet_until: Option<Instant>,
    seen: VecDeque<String>,
}

impl OwnerPromptState {
    fn observe(
        &mut self,
        current: Vec<ObservedPrompt>,
        now: Instant,
        restoring: bool,
    ) -> Vec<ObservedPrompt> {
        let live: HashSet<&str> = current.iter().map(|p| p.key.as_str()).collect();
        self.seen.retain(|k| restoring || live.contains(k.as_str()));
        if !self.seeded {
            current.into_iter().for_each(|p| self.push_seen(p.key));
            self.seeded = true;
            self.quiet_until = now.checked_add(Duration::from_millis(SEED_QUIET_MS));
            return Vec::new();
        }
        if self.quiet_until.is_some_and(|until| now < until) {
            current.into_iter().for_each(|p| self.push_seen(p.key));
            return Vec::new();
        }
        self.quiet_until = None;
        let mut added = Vec::new();
        for p in current {
            if !self.seen.iter().any(|k| k == &p.key) {
                self.push_seen(p.key.clone());
                added.push(p);
            }
        }
        added
    }

    fn push_seen(&mut self, key: String) {
        if self.seen.iter().any(|k| k == &key) {
            return;
        }
        while self.seen.len() >= MAX_SEEN_PROMPTS {
            self.seen.pop_front();
        }
        self.seen.push_back(key);
    }
}

/// Tracks pending live approval/input prompts across sync ticks, holding a
/// [`SEED_QUIET_MS`] post-open baseline per workspace generation and online
/// owner connection so replayed prompts remain visible in-app without firing
/// OS alerts or disturbing unrelated online owners.
#[derive(Default)]
pub(crate) struct PromptTracker {
    generation: u64,
    owners: HashMap<String, OwnerPromptState>,
    restoring: HashSet<String>,
}

impl Global for PromptTracker {}

impl PromptTracker {
    /// A missing question while its tab is resuming is not an answer.
    pub(crate) fn observe_live(
        &mut self,
        generation: u64,
        snap: &mut LiveTabSnapshot,
        now: Instant,
    ) -> Vec<ObservedPrompt> {
        self.restoring = std::mem::take(&mut snap.restoring);
        self.observe_at(
            generation,
            true,
            &snap.online_owners,
            std::mem::take(&mut snap.prompts),
            now,
        )
    }

    /// Observes `current` for the currently online `owners` at `now`, returning
    /// only prompts newly eligible for OS notification. Owners absent from
    /// `owners` restart [`SEED_QUIET_MS`] unless their tabs are still restoring.
    pub(crate) fn observe_at(
        &mut self,
        generation: u64,
        online: bool,
        owners: &HashSet<String>,
        current: Vec<ObservedPrompt>,
        now: Instant,
    ) -> Vec<ObservedPrompt> {
        if !online || self.generation != generation {
            self.owners.clear();
            self.generation = generation;
            if !online {
                return Vec::new();
            }
        }
        self.owners
            .retain(|owner, _| owners.contains(owner) || self.restoring.contains(owner));
        if owners.is_empty() {
            return Vec::new();
        }
        let mut by_owner: HashMap<String, Vec<ObservedPrompt>> =
            HashMap::with_capacity(owners.len().min(MAX_PROMPT_OWNERS));
        for p in current {
            let key = owner_key_for_prompt(&p).to_owned();
            if owners.contains(&key) {
                by_owner.entry(key).or_default().push(p);
            }
        }
        let mut ordered: Vec<&str> = owners.iter().map(String::as_str).collect();
        ordered.sort_unstable();
        let mut added = Vec::new();
        for owner in ordered {
            let prompts = by_owner.remove(owner).unwrap_or_default();
            if !self.owners.contains_key(owner) && self.owners.len() >= MAX_PROMPT_OWNERS {
                continue;
            }
            let state = self.owners.entry(owner.to_owned()).or_default();
            added.extend(state.observe(prompts, now, self.restoring.contains(owner)));
        }
        added
    }

    #[cfg(test)]
    pub(crate) fn seen_len(&self) -> usize {
        self.owners.values().map(|o| o.seen.len()).sum()
    }
}

/// Snapshot of per-`view_id` metadata, online owner keys, and online pending prompts.
#[derive(Default)]
pub(crate) struct LiveTabSnapshot {
    pub(crate) meta: HashMap<u64, TabMeta>,
    pub(crate) online_owners: HashSet<String>,
    restoring: HashSet<String>,
    pub(crate) prompts: Vec<ObservedPrompt>,
}

struct TabSnapCtx {
    owner: String,
    online: bool,
    opening: bool,
}

/// Captures per-`view_id` metadata, online owner connection keys, and pending
/// prompts for tabs whose owner connection is online via `Client::phase_for`.
pub(crate) fn snapshot_live_client(
    client: &Client,
    selected_connected: bool,
    profile_slots: &HashMap<String, u64>,
) -> LiveTabSnapshot {
    let mut out = LiveTabSnapshot {
        meta: HashMap::with_capacity(client.tabs.len()),
        ..Default::default()
    };
    for t in &client.tabs {
        let ctx = TabSnapCtx {
            owner: prompt_owner_key(&t.profile, client.gateway_url_for(t)),
            online: tab_is_online(client, t, selected_connected),
            opening: client.opening_tab(t.view_id),
        };
        if !ctx.online || ctx.opening {
            out.restoring.insert(ctx.owner.clone());
        }
        collect_tab(t, ctx, profile_slots, &mut out);
        collect_secret_prompts(client, t, selected_connected, &mut out);
    }
    collect_elsewhere(client, selected_connected, &mut out);
    out
}

/// Questions in chats that are not open here, also on other machines. Each agent is an owner of
/// its own from its first answer on, so what waited before that is shown but not announced.
fn collect_elsewhere(client: &Client, connected: bool, out: &mut LiveTabSnapshot) {
    let url = client.gateway_url().unwrap_or_default();
    let own = connected && client.phase == Phase::Online;
    let mut add = |scope: &str, agent: &str, signal: &Signal| {
        let started = signal.since.map_or(0, |s| s.at);
        let chat = Some(signal.chat.clone());
        out.prompts.push(ObservedPrompt {
            key: format!("elsewhere:{scope}:{agent}:{}:{started}", signal.chat),
            owner_key: format!("elsewhere:{scope}"),
            kind: NativeNotifyKind::Input,
            profile: Some(agent.to_owned()),
            session_id: chat.clone(),
            focus_session_id: chat,
            session_title: signal.title.clone(),
            prompt_id: started.to_string(),
            ..Default::default()
        });
    };
    if own {
        let agents = client
            .heard_agents()
            .map(|a| format!("elsewhere:{url}/{a}"));
        let agents: Vec<String> = agents.collect();
        for (agent, signal) in client.waiting_elsewhere() {
            add(&format!("{url}/{agent}"), &agent, &signal);
        }
        out.online_owners.extend(agents);
    }
    for (machine, said) in client.machines() {
        for (agent, signal) in said.iter().filter(|(_, s)| s.attention.waits()) {
            add(machine, &encode_fleet_agent_target(machine, agent), signal);
        }
    }
    if own {
        let owner = |room: &str| format!("elsewhere:{url}/{}{room}", rooms::ID_PREFIX);
        out.online_owners.extend(client.heard_rooms().map(owner));
        let waits = client.waiting_rooms().iter();
        for (room, wait) in waits.filter(|(_, w)| w.only_here) {
            let id = Some(format!("{}{room}", rooms::ID_PREFIX));
            out.prompts.push(ObservedPrompt {
                key: format!("{}:{}", owner(room), wait.since.at),
                owner_key: owner(room),
                kind: NativeNotifyKind::Input,
                session_id: id.clone(),
                focus_session_id: id,
                session_title: wait.name.clone(),
                prompt_id: wait.since.at.to_string(),
                ..Default::default()
            });
        }
    }
    let machines = client.machines().keys();
    out.online_owners
        .extend(machines.map(|m| format!("elsewhere:{m}")));
}

/// Captures per-`view_id` metadata and pending prompt snapshots across `tabs` (all online).
#[cfg(test)]
pub(crate) fn snapshot_live_tabs(
    tabs: &[Tab],
    profile_slots: &HashMap<String, u64>,
) -> (HashMap<u64, TabMeta>, Vec<ObservedPrompt>) {
    let mut out = LiveTabSnapshot {
        meta: HashMap::with_capacity(tabs.len()),
        ..Default::default()
    };
    for t in tabs {
        let ctx = TabSnapCtx {
            owner: prompt_owner_key(&t.profile, None),
            online: true,
            opening: false,
        };
        collect_tab(t, ctx, profile_slots, &mut out);
    }
    (out.meta, out.prompts)
}

/// Desktop `notifyInput`: a password, secret or vault prompt names its chat. So does a
/// model switch that waits for an answer.
fn collect_secret_prompts(client: &Client, t: &Tab, connected: bool, out: &mut LiveTabSnapshot) {
    if !tab_is_online(client, t, connected) {
        return;
    }
    let Some(meta) = out.meta.get(&t.view_id).cloned() else {
        return;
    };
    let secrets = client
        .secret_prompts_of(t)
        .map(|p| (p.key.request_id(), secret_prompt_modal::notice(&p.kind)));
    let switch = t
        .pending_confirmation()
        .map(|a| (a.token.clone(), model_switch::message(a).to_owned()));
    let device = client
        .device_waits_of(t)
        .map(|wait| (format!("device-{}", wait.key), wait.title.clone()));
    for (id, detail) in secrets.chain(switch).chain(device) {
        out.prompts.push(ObservedPrompt {
            key: format!("input:{}:{}:{id}", t.view_id, t.binding),
            owner_key: prompt_owner_key(&t.profile, client.gateway_url_for(t)),
            kind: NativeNotifyKind::Input,
            profile: meta.profile.clone(),
            slot: meta.slot,
            view_id: Some(t.view_id),
            session_id: tab_sid(t),
            focus_session_id: meta.stored_id.clone(),
            session_title: meta.title.clone(),
            prompt_id: id,
            detail,
            actionable: true,
            ..Default::default()
        });
    }
}

fn collect_tab(
    t: &Tab,
    ctx: TabSnapCtx,
    profile_slots: &HashMap<String, u64>,
    out: &mut LiveTabSnapshot,
) {
    let sid = tab_sid(t);
    let stored_id = (!t.chat.stored.is_empty()).then(|| t.chat.stored.clone());
    let profile = (!t.profile.trim().is_empty()).then(|| t.profile.trim().to_owned());
    let slot = profile
        .as_deref()
        .and_then(|p| profile_slots.get(p).copied());
    let title = t.session_title().to_owned();
    out.meta.insert(
        t.view_id,
        TabMeta {
            profile: profile.clone(),
            slot,
            view_id: t.view_id,
            stored_id: stored_id.clone(),
            title: title.clone(),
            error: t.error.clone(),
        },
    );
    if !ctx.online {
        return;
    }
    out.online_owners.insert(ctx.owner.clone());
    let front_dec = t.decision();
    let can_answer = !t.retry && !ctx.opening;
    let cards = t.approval_cards();
    for q in t.chat.questions.iter().filter(|q| q.approval && !q.waiting) {
        let dec = t.decision_for(q);
        let is_front = can_answer
            && front_dec.as_ref() == Some(&dec)
            && q.generation.is_none_or(|g| g == t.chat.generation);
        let allow_approve = is_front && q.allows(CHOICE_APPROVE);
        let allow_deny = is_front && q.allows(CHOICE_DENY);
        let actionable = allow_approve || allow_deny;
        let c = cards.iter().find(|c| c.decision == dec);
        let ak = c.map_or(ApprovalKind::Command, |c| c.kind);
        let desc = c.map_or("", |c| c.description.as_str());
        let detail = match ak {
            ApprovalKind::Folder if desc.trim().is_empty() => c.map_or("", |c| c.path.as_str()),
            ApprovalKind::Website if desc.trim().is_empty() => c.map_or("", |c| c.host.as_str()),
            _ => desc,
        };
        let qid = q_id(&q.id);
        let stage = match (allow_approve, allow_deny) {
            (true, true) => "front-ad",
            (true, false) => "front-a",
            (false, true) => "front-d",
            (false, false) => "queued",
        };
        out.prompts.push(ObservedPrompt {
            key: format!(
                "approval:{}:{:?}:{qid}:{stage}",
                t.view_id,
                ObservationKey::of(t)
            ),
            owner_key: ctx.owner.clone(),
            kind: NativeNotifyKind::Approval,
            profile: profile.clone(),
            slot,
            view_id: Some(t.view_id),
            session_id: sid.clone(),
            focus_session_id: stored_id.clone(),
            session_title: title.clone(),
            prompt_id: qid,
            approval_kind: Some(ak),
            decision: Some(dec),
            detail: detail.to_owned(),
            actionable,
            allow_approve,
            allow_deny,
        });
    }
    if t.show_question()
        && let Some(c) = t.clarify_card()
        && !c.waiting
    {
        let qid = t
            .chat
            .questions
            .iter()
            .find(|q| t.decision_for(q) == c.decision)
            .map_or_else(|| "0".into(), |q| q_id(&q.id));
        let detail = c
            .questions
            .first()
            .map_or("", |i| i.question.as_str())
            .to_owned();
        out.prompts.push(ObservedPrompt {
            key: format!("input:{}:{:?}:{qid}", t.view_id, ObservationKey::of(t)),
            owner_key: ctx.owner,
            kind: NativeNotifyKind::Input,
            profile,
            slot,
            view_id: Some(t.view_id),
            session_id: sid,
            focus_session_id: stored_id,
            session_title: title,
            prompt_id: qid,
            approval_kind: None,
            decision: Some(c.decision),
            detail,
            actionable: true,
            allow_approve: false,
            allow_deny: false,
        });
    }
}

fn format_heading(base: &str, title: &str, sec: &[&str]) -> String {
    let clean = truncate_session_name(title, sec);
    if clean.is_empty() {
        base.to_owned()
    } else {
        format!("{base} — {clean}")
    }
}

fn scoped_tag(profile: Option<&str>, id: &str) -> String {
    match profile.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("{p}:{id}"),
        None => id.to_owned(),
    }
}

/// Builds a profile- and view-scoped notification request for a finished or errored turn.
pub(crate) fn build_turn_request(
    kind: NativeNotifyKind,
    sid: &str,
    meta: Option<&TabMeta>,
    body: &str,
    sec: &[&str],
) -> NativeNotifyRequest {
    let base = if kind == NativeNotifyKind::TurnDone {
        s::NOTIFICATIONS_NATIVE_TURN_DONE_TITLE
    } else {
        s::NOTIFICATIONS_NATIVE_TURN_ERROR_TITLE
    };
    let title = meta.map_or("", |m| m.title.as_str());
    let mut req = NativeNotifyRequest::new(kind, format_heading(base, title, sec), body);
    req.profile = meta.and_then(|m| m.profile.clone());
    req.slot = meta.and_then(|m| m.slot);
    req.view_id = meta.map(|m| m.view_id);
    req.session_id = Some(sid.into());
    req.focus_session_id = meta.and_then(|m| m.stored_id.clone());
    req.tag = Some(scoped_tag(req.profile.as_deref(), sid));
    if meta.is_some_and(|m| is_disk_full_message(&m.error)) {
        // One full disk is one alert, however many chats it broke.
        let agent = req.profile.as_deref().unwrap_or_default();
        req.coalesce_key = Some(format!("disk-full:{agent}"));
        req.coalesce_ttl_ms = Some(DISK_FULL_TTL_MS);
    }
    req
}

/// Builds a notification request for a live prompt, attaching Approve/Deny buttons
/// only for choices allowed on the front answerable decision.
pub(crate) fn build_prompt_request(p: ObservedPrompt, sec: &[&str]) -> NativeNotifyRequest {
    let detail = sanitize_body(&p.detail, sec);
    let tag = scoped_tag(p.profile.as_deref(), &p.prompt_id);
    if p.kind == NativeNotifyKind::Approval {
        let (base, ok, no) = match p.approval_kind {
            Some(ApprovalKind::Folder) => (
                s::NOTIFICATIONS_NATIVE_ACCESS_TITLE,
                s::NOTIFICATIONS_NATIVE_ALLOW_ACTION,
                s::NOTIFICATIONS_NATIVE_REJECT_ACTION,
            ),
            Some(ApprovalKind::Website) => (
                s::NOTIFICATIONS_NATIVE_NETWORK_TITLE,
                s::NOTIFICATIONS_NATIVE_ALLOW_ACTION,
                s::NOTIFICATIONS_NATIVE_REJECT_ACTION,
            ),
            Some(kind @ (ApprovalKind::Schedule | ApprovalKind::ScheduleEdit)) => (
                if kind == ApprovalKind::Schedule {
                    s::NOTIFICATIONS_NATIVE_SCHEDULE_TITLE
                } else {
                    s::NOTIFICATIONS_NATIVE_SCHEDULE_EDIT_TITLE
                },
                s::NOTIFICATIONS_NATIVE_ALLOW_ACTION,
                s::NOTIFICATIONS_NATIVE_DENY_ACTION,
            ),
            _ => (
                s::NOTIFICATIONS_NATIVE_APPROVAL_TITLE,
                s::NOTIFICATIONS_NATIVE_APPROVE_ACTION,
                s::NOTIFICATIONS_NATIVE_DENY_ACTION,
            ),
        };
        let body = if detail.is_empty() {
            DEFAULT_APPROVAL_BODY.into()
        } else {
            detail
        };
        let mut req = NativeNotifyRequest::new(
            NativeNotifyKind::Approval,
            format_heading(base, &p.session_title, sec),
            body,
        );
        (req.profile, req.slot, req.view_id) = (p.profile, p.slot, p.view_id);
        (req.session_id, req.focus_session_id) = (p.session_id, p.focus_session_id);
        (req.tag, req.coalesce_key) = (Some(tag), Some(p.key));
        if p.actionable {
            if p.allow_approve {
                req.actions.push((ACTION_APPROVE_ID.into(), ok.into()));
            }
            if p.allow_deny {
                req.actions.push((ACTION_DENY_ID.into(), no.into()));
            }
            if !req.actions.is_empty() {
                (req.approval_id, req.approval_decision) = (Some(p.prompt_id), p.decision);
            }
        }
        req
    } else {
        let body = if detail.is_empty() {
            s::NOTIFICATIONS_NATIVE_INPUT_BODY.into()
        } else {
            detail
        };
        let mut req = NativeNotifyRequest::new(
            NativeNotifyKind::Input,
            format_heading(s::NOTIFICATIONS_NATIVE_INPUT_TITLE, &p.session_title, sec),
            body,
        );
        (req.profile, req.slot, req.view_id) = (p.profile, p.slot, p.view_id);
        (req.session_id, req.focus_session_id) = (p.session_id, p.focus_session_id);
        (req.tag, req.coalesce_key) = (Some(tag), Some(p.key));
        req
    }
}
