//! Calls nobody waits for.
//!
//! The gateway works through most calls of a socket one after the other. At a start the app asks
//! about a dozen things for parts of the window that are not in use yet; sent at once, they stand
//! before the chat that is being opened and before the first message. They leave one at a time
//! instead, and not while the answer to something the person sees is still due.
use super::*;

/// In the order in which they leave.
const LATER: &[&str] = &[
    "profiles.list",
    "groups.list_all",
    "projects.list",
    "inbox.list",
    "subagent.roster",
    "display.status",
    "wake.status",
    "provider.auth.status",
    "prompt.history.list",
];

/// What the others wait for, as they do for a message.
const FIRST: &[&str] = &[
    "session.create",
    "session.events.since",
    "session.list",
    "session.resume",
];

pub(super) fn is_first(method: &str) -> bool {
    FIRST.contains(&method)
}

/// Refusals `session.steer` / `session.redirect` return before the text reaches
/// any agent (Desktop `apps/shared/src/json-rpc-channel.ts:98`).
const UNDELIVERED_CORRECTION: &[&str] = &[
    "execution_not_ready",
    "stale_generation",
    "unsupported_control",
];

const EXECUTION_GENERATION_MARKER: &str = "\u{1}gen:";

pub(super) fn is_undelivered_correction(reason: &Value) -> bool {
    reason
        .as_str()
        .is_some_and(|r| UNDELIVERED_CORRECTION.contains(&r))
}

pub(super) fn push_correction_generation(text: &mut String, err: &Value) {
    let reason = err["data"]["reason"].as_str();
    if matches!(reason, Some("stale_generation" | "revision_conflict"))
        && let Some(g) = err["data"]["execution_generation"].as_u64()
    {
        text.push_str(EXECUTION_GENERATION_MARKER);
        text.push_str(&g.to_string());
    }
}

pub(crate) fn strip_execution_generation(message: &str) -> (&str, Option<u64>) {
    let mut text = message;
    let mut found = None;
    while let Some((head, tail)) = text.rsplit_once(EXECUTION_GENERATION_MARKER) {
        if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        let Ok(g) = tail.parse::<u64>() else {
            break;
        };
        if found.is_none() {
            found = Some(g);
        }
        text = head;
    }
    (text, found)
}

pub(super) fn strip_trailing_markers(text: &mut String) {
    loop {
        if let Some(stripped) = text
            .strip_suffix(crate::api::ADMITTED_NOTHING)
            .or_else(|| text.strip_suffix(REASON_RUNTIME_DRAINING))
        {
            text.truncate(stripped.len());
            continue;
        }
        let (head, found) = strip_execution_generation(text);
        if found.is_some() {
            let len = head.len();
            text.truncate(len);
            continue;
        }
        break;
    }
}

/// A call that waits for its answer.
pub(super) struct Pending {
    pub(super) deadline: Instant,
    pub(super) restores_questions: bool,
    pub(super) inbox_list: bool,
    pub(super) prompt_submit: bool,
    pub(super) upload: bool,
    pub(super) first: bool,
    pub(super) send: bool,
    pub(super) correction: bool,
    pub(super) group_refusal: bool,
    pub(super) model_list: bool,
    /// Reported as timed out, and still answered if the gateway gets to it.
    pub(super) late: bool,
}

/// How long the answer to a model list counts after it was reported as timed out.
const LATE_LIST: Duration = Duration::from_secs(90);

pub(super) fn is_model_list(method: &str, params: &Value) -> bool {
    method == "model.options" && params["picker_usage"] != true
}

impl Pending {
    /// Keeps listening once for a model list that is overdue. Asking again instead would give a
    /// slow gateway the same work twice.
    pub(super) fn listen_on(&mut self, now: Instant) -> bool {
        if !self.model_list || self.late {
            return false;
        }
        (self.late, self.deadline) = (true, now + LATE_LIST);
        true
    }
}

#[derive(Default)]
pub(super) struct Later {
    waiting: Vec<(usize, Command)>,
    running: Option<u64>,
}

impl Session<'_> {
    /// `cmd` unless it can wait.
    pub(super) fn put_off(&mut self, cmd: Command) -> Option<Command> {
        let rank = match &cmd {
            Command::Rpc { method, .. } if self.takes_calls() => {
                LATER.iter().position(|m| m == method)
            }
            _ => None,
        };
        let Some(rank) = rank.filter(|_| self.later.waiting.len() < MAX_PENDING_RPCS) else {
            return Some(cmd);
        };
        self.later.waiting.push((rank, cmd));
        None
    }

    /// The next call that waited, when its turn has come.
    pub(super) fn next_later(&mut self) -> Option<Value> {
        loop {
            let running = self.later.running;
            if running.is_some_and(|id| self.pending.contains_key(&id))
                || self.pending.values().any(|p| p.first || p.prompt_submit)
            {
                return None;
            }
            let waiting = &self.later.waiting;
            let at = (0..waiting.len()).min_by_key(|&i| waiting[i].0)?;
            let (_, cmd) = self.later.waiting.remove(at);
            self.later.running = match &cmd {
                Command::Rpc { id, .. } => Some(*id),
                _ => None,
            };
            // A call that may not be sent has been answered; the next one may.
            if let Some(frame) = self.outgoing(cmd) {
                return Some(frame);
            }
        }
    }

    /// The calls that never left, when the socket has ended.
    pub(super) fn never_sent(&mut self) -> impl Iterator<Item = u64> + use<> {
        let waiting = std::mem::take(&mut self.later.waiting);
        waiting.into_iter().filter_map(|(_, cmd)| match cmd {
            Command::Rpc { id, .. } => Some(id),
            _ => None,
        })
    }
}
