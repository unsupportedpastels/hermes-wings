//! What an open group chat is doing, read from its log and the live rows of
//! `groups.state` (Desktop plugins/hermes-bots/group-room-status.ts). Pure and
//! clock-free: the typing rows, the status line and the Overview all read this.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::groups::CanonicalRoomMember;
use crate::groups::members::is_peer_member;
use crate::groups_room::{
    CanonicalDriverStatus, CanonicalMemberActivity, CanonicalRoomEvent, EVENT_MESSAGE_MEMBER,
    EVENT_ROOM_ACTIVITY, EVENT_ROOM_STOP_REQUESTED, EVENT_TURN_CANCELLED, EVENT_TURN_DEFERRED,
    EVENT_TURN_FAILED, parse_room_event_text,
};

/// A turn that ended.
const EVENT_TURN_SETTLED: &str = "turn.settled";
/// A running member with no sign of life for this long reads as stalled.
pub const STALL_AFTER_S: f64 = 120.0;

/// How a member's last turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberOutcome {
    Cancelled,
    Failed {
        reason: Option<String>,
        detail: Option<String>,
    },
    Passed,
    Replied,
    Unavailable,
}

/// A running member, in absolute times (epoch seconds).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BusyMember {
    pub started_at: Option<f64>,
    pub last_sign_at: Option<f64>,
    pub tool: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum MemberStatus {
    #[default]
    Idle,
    Queued,
    Working(BusyMember),
    Ended(MemberOutcome),
}

impl MemberStatus {
    pub const fn busy(&self) -> Option<&BusyMember> {
        match self {
            Self::Working(busy) => Some(busy),
            _ => None,
        }
    }
}

/// A busy member at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownBusy {
    /// Quiet for this many seconds, once that is too long.
    pub stalled_s: Option<u64>,
    pub elapsed_s: Option<u64>,
}

impl BusyMember {
    pub fn at(&self, now_s: f64) -> ShownBusy {
        let since = |t: Option<f64>| t.map(|t| (now_s - t).max(0.0));
        ShownBusy {
            stalled_s: since(self.last_sign_at)
                .filter(|quiet| *quiet >= STALL_AFTER_S)
                .map(|quiet| quiet as u64),
            elapsed_s: since(self.started_at).map(|s| s as u64),
        }
    }
}

/// `45s`, `1m20s`, `1h05m`.
pub fn format_elapsed(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// Where a member that runs on another computer stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerStatus {
    Ready,
    /// Not in the group yet.
    Missing,
    /// Its access ended.
    Expired,
    /// Its computer did not answer.
    Away,
}

/// `None` for a member of this computer.
pub fn peer_status(
    member: &CanonicalRoomMember,
    driver: Option<&CanonicalDriverStatus>,
) -> Option<PeerStatus> {
    if !is_peer_member(member) {
        return None;
    }
    let routes = driver?.peer_routes.as_deref().unwrap_or_default();
    let route = routes.iter().rfind(|r| r.member_id == member.member_id);
    Some(match route.map(|r| r.status.as_str()) {
        None | Some("missing") => PeerStatus::Missing,
        Some("ready") => PeerStatus::Ready,
        Some("needs_reauthorization") => PeerStatus::Expired,
        Some(_) => PeerStatus::Away,
    })
}

/// Where the discussion is, or how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomCycle {
    Working {
        /// 1-based.
        round: u64,
        max_rounds: Option<u64>,
        /// The running members of the thread `round` is from.
        members: Vec<String>,
    },
    Bounded,
    MessageCap,
    Settled,
    Stopped,
    StopRequested,
}

fn text<'a>(event: &'a CanonicalRoomEvent, key: &str) -> &'a str {
    event.payload.get(key).and_then(Value::as_str).unwrap_or("")
}

fn turn_over(event: &CanonicalRoomEvent) -> bool {
    matches!(
        event.kind.as_str(),
        EVENT_TURN_SETTLED | EVENT_TURN_FAILED | EVENT_TURN_CANCELLED | EVENT_TURN_DEFERRED
    )
}

/// Each thread's current discussion: the id of its newest user message.
fn thread_discussions(events: &[CanonicalRoomEvent]) -> HashMap<&str, &str> {
    events
        .iter()
        .filter(|e| e.is_user_message())
        .filter_map(|e| Some((text(e, "thread_id"), e.event_id.as_deref()?)))
        .collect()
}

/// The thread the room is read in: the one being replied in, else the newest user message's.
pub fn focus_thread<'a>(
    events: &'a [CanonicalRoomEvent],
    reply: Option<&'a str>,
) -> Option<&'a str> {
    reply.filter(|t| !t.is_empty()).or_else(|| {
        let newest = events.iter().rev().find(|e| e.is_user_message())?;
        Some(text(newest, "thread_id"))
    })
}

fn outcome(event: &CanonicalRoomEvent) -> Option<MemberOutcome> {
    Some(match event.kind.as_str() {
        EVENT_TURN_SETTLED if event.payload.get("passed") == Some(&Value::Bool(true)) => {
            MemberOutcome::Passed
        }
        EVENT_TURN_SETTLED => MemberOutcome::Replied,
        EVENT_TURN_FAILED => {
            let error = text(event, "error");
            let first = error.lines().map(str::trim).find(|l| !l.is_empty());
            let code = Some(text(event, "reason_code")).filter(|c| !c.is_empty());
            MemberOutcome::Failed {
                reason: code.or(first).map(str::to_owned),
                detail: Some(error.to_owned()).filter(|e| !e.is_empty()),
            }
        }
        EVENT_TURN_CANCELLED => MemberOutcome::Cancelled,
        EVENT_TURN_DEFERRED if text(event, "reason") == "member_unavailable" => {
            MemberOutcome::Unavailable
        }
        _ => return None,
    })
}

/// How each member's last turn ended, per thread: a newer message in a thread replaces
/// that thread's endings, and leaves the other threads' alone.
fn member_outcomes(events: &[CanonicalRoomEvent]) -> HashMap<&str, MemberOutcome> {
    let discussions = thread_discussions(events);
    let mut outcomes = HashMap::new();
    for event in events.iter().filter(|e| turn_over(e)) {
        let member = text(event, "member_id");
        let current = discussions.get(text(event, "thread_id"));
        if member.is_empty() || current != Some(&text(event, "discussion_event_id")) {
            continue;
        }
        if let Some(ended) = outcome(event) {
            outcomes.insert(member, ended);
        }
    }
    outcomes
}

fn is_running(row: &CanonicalMemberActivity) -> bool {
    row.status != "queued"
}

fn member_status(
    member_id: &str,
    activity: &[CanonicalMemberActivity],
    outcomes: &HashMap<String, MemberOutcome>,
) -> MemberStatus {
    let mut rows = activity.iter().filter(|r| r.member_id == member_id);
    let queued = rows.clone().next().is_some();
    if let Some(row) = rows.find(|r| is_running(r)) {
        return MemberStatus::Working(BusyMember {
            started_at: row.started_at,
            last_sign_at: row.progress_at.or(row.started_at),
            tool: row.tool.clone().filter(|t| !t.is_empty()),
        });
    }
    if queued {
        return MemberStatus::Queued;
    }
    outcomes
        .get(member_id)
        .cloned()
        .map_or(MemberStatus::Idle, MemberStatus::Ended)
}

/// How `discussion` ended.
fn ended(events: &[CanonicalRoomEvent], discussion: &str) -> Option<RoomCycle> {
    let start = events
        .iter()
        .position(|e| e.event_id.as_deref() == Some(discussion))?;
    let mut last = None;
    for event in &events[start + 1..] {
        if event.kind == EVENT_ROOM_STOP_REQUESTED {
            last = Some(RoomCycle::StopRequested);
        } else if event.kind == EVENT_ROOM_ACTIVITY
            && text(event, "discussion_event_id") == discussion
        {
            last = match text(event, "status") {
                "settled" => Some(RoomCycle::Settled),
                "bounded" if text(event, "reason_code") == "max_messages" => {
                    Some(RoomCycle::MessageCap)
                }
                "bounded" => Some(RoomCycle::Bounded),
                _ => last,
            };
        }
    }
    last
}

/// Older gateways send no round: the newest one a turn of this discussion ended in, moved
/// on by one when a member already done in it works again.
fn guessed_round(events: &[CanonicalRoomEvent], discussion: Option<&str>, live: &[String]) -> u64 {
    let mut done: HashMap<u64, HashSet<&str>> = HashMap::new();
    for event in events.iter().filter(|e| turn_over(e)) {
        if discussion.is_some_and(|d| d == text(event, "discussion_event_id"))
            && let Some(round) = event.payload.get("round_index").and_then(Value::as_u64)
        {
            done.entry(round)
                .or_default()
                .insert(text(event, "member_id"));
        }
    }
    let Some(round) = done.keys().copied().max() else {
        return 0;
    };
    round + u64::from(live.iter().any(|id| done[&round].contains(id.as_str())))
}

fn room_cycle(
    events: &[CanonicalRoomEvent],
    driver: Option<&CanonicalDriverStatus>,
    focus: Option<&str>,
) -> Option<RoomCycle> {
    let discussions = thread_discussions(events);
    if discussions.is_empty() {
        return None;
    }
    let rows = driver.map_or(&[][..], |d| d.member_activity.as_slice());
    if rows.is_empty() {
        let cycle = ended(events, discussions.get(focus?)?)?;
        let stopped = driver.is_some_and(stop_confirmed);
        return Some(match cycle {
            RoomCycle::StopRequested if stopped => RoomCycle::Stopped,
            other => other,
        });
    }
    // One thread owns the line, so its round and its names agree: the focused thread when
    // it has running work, else one that does, else the focused thread's queued work.
    let within = |thread: Option<&str>| -> Vec<&CanonicalMemberActivity> {
        rows.iter()
            .filter(|r| r.thread_id.is_some() && r.thread_id.as_deref() == thread)
            .collect()
    };
    let focused = within(focus);
    let running = rows
        .iter()
        .find(|r| is_running(r) && r.thread_id.is_some())
        .and_then(|r| r.thread_id.as_deref());
    let owning = if focused.iter().any(|r| is_running(r)) {
        focused
    } else if running.is_some() {
        within(running)
    } else if !focused.is_empty() {
        focused
    } else {
        rows.iter().collect()
    };
    let members: Vec<String> = owning
        .iter()
        .filter(|r| is_running(r))
        .map(|r| r.member_id.clone())
        .collect();
    let thread = owning.iter().find_map(|r| r.thread_id.as_deref()).or(focus);
    let round = owning.iter().filter_map(|r| r.round_index).max();
    let round = round.unwrap_or_else(|| {
        let discussion = thread.and_then(|t| discussions.get(t).copied());
        guessed_round(events, discussion, &members)
    });
    Some(RoomCycle::Working {
        round: round + 1,
        max_rounds: driver.and_then(|d| d.max_rounds).filter(|m| *m > 0),
        members,
    })
}

/// Every task has settled, so a requested stop is done.
fn stop_confirmed(driver: &CanonicalDriverStatus) -> bool {
    !driver.counts.is_empty()
        && !driver.working
        && driver.member_activity.is_empty()
        && driver.pending_actions.is_empty()
        && driver.counts.iter().all(|(status, n)| {
            *n == 0 || matches!(status.as_str(), "settled" | "cancelled" | "failed")
        })
}

/// What the room waits on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoomAttention {
    pub blocked: bool,
    pub approvals: usize,
    pub others: usize,
}

impl RoomAttention {
    pub fn of(driver: Option<&CanonicalDriverStatus>) -> Self {
        let Some(d) = driver else {
            return Self::default();
        };
        let count = |key: &str| d.counts.get(key).copied().unwrap_or(0);
        let approvals = d.pending_actions.iter().filter(|a| a.kind == "approval");
        let approvals = approvals.count();
        Self {
            // A stopped task that still settles is Stop at work, not a block.
            blocked: d.blocked && (count("indeterminate") > 0 || count("stopping") == 0),
            approvals,
            others: d.pending_actions.len() - approvals,
        }
    }

    pub fn any(self) -> bool {
        self != Self::default()
    }
}

/// A member's reply that names a teammate who then took a turn in the same discussion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomHandoff {
    /// Shown after the event with this seq.
    pub after_seq: u64,
    pub from: String,
    pub to: String,
}

/// Whether `body` mentions `@handle` as a whole word.
pub fn mentions(body: &str, handle: &str) -> bool {
    if handle.is_empty() {
        return false;
    }
    let (body, needle) = (body.to_lowercase(), format!("@{}", handle.to_lowercase()));
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    body.match_indices(&needle).any(|(at, _)| {
        let before = body[..at].chars().next_back();
        let after = body[at + needle.len()..].chars().next();
        !before.is_some_and(|c| word(c) || c == '@') && !after.is_some_and(|c| word(c) || c == '-')
    })
}

fn room_handoffs(
    events: &[CanonicalRoomEvent],
    members: &[CanonicalRoomMember],
) -> Vec<RoomHandoff> {
    let mut last_turn = HashMap::new();
    for (index, event) in events.iter().enumerate().filter(|(_, e)| turn_over(e)) {
        let member = text(event, "member_id");
        last_turn.insert((member, text(event, "discussion_event_id")), index);
        last_turn.insert((member, ""), index);
    }
    let mut out = Vec::new();
    for (index, event) in events.iter().enumerate() {
        let from = event.actor.as_ref().and_then(|a| a.id.as_deref());
        let Some(from) = from.filter(|_| event.kind == EVENT_MESSAGE_MEMBER) else {
            continue;
        };
        let body = parse_room_event_text(event);
        if !body.contains('@') {
            continue;
        }
        let discussion = text(event, "discussion_event_id");
        for to in members.iter().filter(|m| m.member_id != from) {
            let turn = last_turn.get(&(to.member_id.as_str(), discussion));
            if turn.is_some_and(|at| *at > index) && mentions(&body, &to.handle) {
                out.push(RoomHandoff {
                    after_seq: event.seq,
                    from: from.to_owned(),
                    to: to.member_id.clone(),
                });
            }
        }
    }
    out
}

/// What only the log and the roster say: read again when one of them changes, and not when a
/// member starts another tool.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoomLog {
    outcomes: HashMap<String, MemberOutcome>,
    /// By the event each is shown after.
    handoffs: HashMap<u64, Vec<RoomHandoff>>,
}

impl RoomLog {
    pub fn read(events: &[CanonicalRoomEvent], members: &[CanonicalRoomMember]) -> Self {
        let outcomes = member_outcomes(events).into_iter();
        let mut handoffs: HashMap<u64, Vec<RoomHandoff>> = HashMap::new();
        for handoff in room_handoffs(events, members) {
            handoffs.entry(handoff.after_seq).or_default().push(handoff);
        }
        Self {
            outcomes: outcomes.map(|(id, ended)| (id.to_owned(), ended)).collect(),
            handoffs,
        }
    }

    pub fn handoffs_after(&self, seq: u64) -> &[RoomHandoff] {
        self.handoffs.get(&seq).map_or(&[], Vec::as_slice)
    }
}

/// Everything an open group chat shows about its work.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoomLive {
    /// One per member, in roster order.
    pub statuses: Vec<(String, MemberStatus)>,
    pub cycle: Option<RoomCycle>,
    pub attention: RoomAttention,
    pub working: bool,
}

impl RoomLive {
    pub fn read(
        events: &[CanonicalRoomEvent],
        driver: Option<&CanonicalDriverStatus>,
        members: &[CanonicalRoomMember],
        reply_thread: Option<&str>,
    ) -> Self {
        let log = RoomLog::read(events, members);
        Self::with(&log, events, driver, members, reply_thread)
    }

    /// The same, from a log that was already read.
    pub fn with(
        log: &RoomLog,
        events: &[CanonicalRoomEvent],
        driver: Option<&CanonicalDriverStatus>,
        members: &[CanonicalRoomMember],
        reply_thread: Option<&str>,
    ) -> Self {
        let activity = driver.map_or(&[][..], |d| d.member_activity.as_slice());
        let waits = driver.is_some_and(|d| {
            !d.pending_actions.is_empty() || d.counts.get("deferred").is_some_and(|n| *n > 0)
        });
        let cycle = room_cycle(events, driver, focus_thread(events, reply_thread));
        Self {
            statuses: members
                .iter()
                .map(|m| {
                    let status = member_status(&m.member_id, activity, &log.outcomes);
                    (m.member_id.clone(), status)
                })
                .collect(),
            // "Settled" is not true while a turn waits on a person.
            cycle: cycle.filter(|c| !(waits && *c == RoomCycle::Settled)),
            attention: RoomAttention::of(driver),
            working: driver.is_some_and(|d| d.working) || !activity.is_empty(),
        }
    }

    pub fn status(&self, member_id: &str) -> &MemberStatus {
        let found = self.statuses.iter().find(|(id, _)| id == member_id);
        found.map_or(&MemberStatus::Idle, |(_, status)| status)
    }

    /// Whether any row shows a running clock.
    pub fn ticks(&self) -> bool {
        self.statuses.iter().any(|(_, s)| {
            s.busy()
                .is_some_and(|b| b.started_at.is_some() || b.last_sign_at.is_some())
        })
    }

    /// A member's last turn failed, or it could not be reached.
    pub fn failed(&self) -> bool {
        self.statuses.iter().any(|(_, s)| {
            matches!(
                s,
                MemberStatus::Ended(MemberOutcome::Failed { .. } | MemberOutcome::Unavailable)
            )
        })
    }
}

#[cfg(test)]
#[path = "groups_status_tests.rs"]
mod tests;
