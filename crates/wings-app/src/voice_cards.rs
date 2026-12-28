//! Which blocking card of a chat may be answered by voice, and what is read aloud for it.
//!
//! When in doubt (missing `"once"`, device-host execution, multiple scheduled jobs, plugin or
//! subagent card, secret/device-consent overlay, long or oddly formatted command), the card is
//! treated as screen-only so a spoken "yes" leaves it untouched.

use std::hash::{DefaultHasher, Hash, Hasher};

use gpui::{App, BorrowAppContext, Context};
use serde_json::Value;
use wings_i18n::voice_live as t;
use wings_protocol::core::approval::{ApprovalFacts, ApprovalKind};
use wings_protocol::core::approval_facts::{FileScope, has_hidden_or_lookalike};
use wings_protocol::core::{Decision, Tab};
use wings_protocol::voice_live::cards::{Answer, Card, Kind};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::voice_start::Place;
use crate::workspace::{ConnectionMode, WingsWorkspace};

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

/// Maximum visible characters of a command, path, host, or description read aloud verbatim.
const SPOKEN_DETAIL_MAX_CHARS: usize = 160;

/// Window-level overlays (passwords, keys, device control) that must shield underlying cards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OverlayBlock {
    blocked: bool,
}

impl OverlayBlock {
    pub(super) fn of(ws: &Ws, cx: &App) -> Self {
        Self {
            blocked: ws.live.secret_prompts.is_open() || crate::device_consent::is_shown(ws, cx),
        }
    }
}

fn screen(key: String, say: &str) -> (Card, Option<Decision>) {
    let card = Card {
        key,
        kind: Kind::Screen,
        say: say.to_owned(),
        choices: Vec::new(),
    };
    (card, None)
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn is_plugin_or_subagent(data: &Value, tab_session_id: &str) -> bool {
    let plugin = non_empty_str(data, "plugin").is_some()
        || non_empty_str(data, "plugin_id").is_some()
        || non_empty_str(data, "ask_owner").is_some()
        || non_empty_str(data, "source").is_some_and(|s| s.eq_ignore_ascii_case("plugin"))
        || ["kind", "approval_kind"].into_iter().any(|k| {
            non_empty_str(data, k).is_some_and(|s| s.to_ascii_lowercase().starts_with("plugin"))
        });
    let subagent = data["subagent"] == true
        || data["is_subagent"] == true
        || non_empty_str(data, "subagent_id").is_some()
        || non_empty_str(data, "parent_session_id").is_some()
        || non_empty_str(data, "delegation_id").is_some()
        || non_empty_str(data, "source").is_some_and(|s| s.eq_ignore_ascii_case("subagent"))
        || (!tab_session_id.is_empty()
            && ["gateway_session_id", "session_id"]
                .into_iter()
                .any(|k| non_empty_str(data, k).is_some_and(|s| s != tab_session_id)));
    plugin || subagent
}

fn is_known_approval_kind(data: &Value) -> bool {
    let kind_ok = match non_empty_str(data, "kind") {
        None => true,
        Some(k) => matches!(
            k,
            "approval" | "command" | "access" | "network" | "schedule" | "schedule_edit"
        ),
    };
    let sub_ok = match non_empty_str(data, "approval_kind") {
        None => true,
        Some(k) => matches!(
            k,
            "command" | "access" | "network" | "schedule" | "schedule_edit"
        ),
    };
    kind_ok && sub_ok
}

fn is_device_approval(facts: &ApprovalFacts, data: &Value) -> bool {
    let is_dev = |s: &str| s.eq_ignore_ascii_case("device");
    facts.runs_on.as_deref().is_some_and(is_dev)
        || facts
            .boundary
            .as_ref()
            .is_some_and(|b| b.on_device || matches!(b.files, FileScope::Device))
        || non_empty_str(&data["boundary"], "host").is_some_and(is_dev)
        || non_empty_str(data, "runs_on").is_some_and(is_dev)
        || non_empty_str(data, "env_type").is_some_and(is_dev)
}

fn is_misleading(text: &str) -> bool {
    if has_hidden_or_lookalike(text) || text.contains("    ") {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    ["<system>", "</system>", "[system]", "[task "]
        .iter()
        .any(|tag| lower.contains(tag))
}

fn spoken_approval(facts: &ApprovalFacts) -> Result<String, &'static str> {
    let check_detail = |raw: &str, what: String| -> Result<String, &'static str> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(t::NEEDS_SCREEN);
        }
        if is_misleading(raw) {
            return Err(t::COMMAND_NEEDS_SCREEN);
        }
        if trimmed.chars().count() > SPOKEN_DETAIL_MAX_CHARS {
            return Err(t::LONG_COMMAND_NEEDS_SCREEN);
        }
        Ok(t::ask_approval(&what))
    };
    match facts.kind {
        ApprovalKind::Folder => check_detail(&facts.path, t::use_folder(facts.path.trim())),
        // Always read the real host, not only a potentially misleading display label.
        ApprovalKind::Website => check_detail(&facts.host, t::reach_site(facts.host.trim())),
        ApprovalKind::Command if !facts.command.trim().is_empty() => {
            // Always read the real command, never a model-written summary in `description`.
            check_detail(&facts.command, t::run_command(facts.command.trim()))
        }
        ApprovalKind::Command => check_detail(&facts.description, facts.description.trim().into()),
        ApprovalKind::Schedule | ApprovalKind::ScheduleEdit => Err(t::NEEDS_SCREEN),
    }
}

/// The card the turn waits for, and how to answer it.
pub(super) fn card(tab: &Tab, overlay: OverlayBlock) -> Option<(Card, Option<Decision>)> {
    if tab.secret_waiting || overlay.blocked {
        return Some(screen("secret".to_owned(), t::NEEDS_SCREEN));
    }
    if let Some(ask) = tab.clarify_card() {
        // Do not fall through to a later approval while a clarify answer is in flight.
        if ask.waiting {
            return None;
        }
        let raw = tab.chat.questions.front().filter(|q| !q.approval);
        let one = ask.questions.first();
        let mut hasher = DefaultHasher::new();
        format!("{:?}", ask.decision).hash(&mut hasher);
        if let Some(q) = one {
            (&q.qid, &q.question, &q.choices, q.multi_select).hash(&mut hasher);
        }
        let key = format!("question-{:016x}", hasher.finish());
        if raw.is_some_and(|q| is_plugin_or_subagent(&q.data, &tab.chat.id)) {
            return Some(screen(key, t::NEEDS_SCREEN));
        }
        let Some(q) = one.filter(|q| ask.is_canonical_single && !q.multi_select) else {
            return Some(screen(key, t::NEEDS_SCREEN));
        };
        let list: Vec<_> = q
            .choices
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{}, {c}", i + 1))
            .collect();
        let say = if list.is_empty() {
            q.question.clone()
        } else {
            t::ask_choices(&q.question, &list.join("; "))
        };
        let card = Card {
            key,
            kind: Kind::Question,
            say,
            choices: q.choices.clone(),
        };
        return Some((card, Some(ask.decision)));
    }
    let ask = tab.approval_cards().into_iter().next()?;
    if ask.waiting {
        return None;
    }
    let raw = tab
        .answerable(&ask.decision)
        .and_then(|i| tab.chat.questions.get(i))
        .map_or(&Value::Null, |q| &q.data);
    let has_jobs =
        !ask.facts.jobs.is_empty() || raw["jobs"].as_array().is_some_and(|jobs| !jobs.is_empty());
    if !ask.facts.allow_once
        || ask.facts.kind.is_schedule()
        || !is_known_approval_kind(raw)
        || is_device_approval(&ask.facts, raw)
        || has_jobs
        || is_plugin_or_subagent(raw, &tab.chat.id)
    {
        return Some(screen(ask.key, t::NEEDS_SCREEN));
    }
    match spoken_approval(&ask.facts) {
        Ok(say) => Some((
            Card {
                key: ask.key,
                kind: Kind::Permission,
                say,
                choices: Vec::new(),
            },
            Some(ask.decision),
        )),
        Err(why) => Some(screen(ask.key, why)),
    }
}

/// Answers the card with this key, if it is still shown, unblocked, and the one the turn waits for.
pub(super) fn answer_card(
    ws: &Ws,
    place: &Place,
    key: &str,
    answer: &Answer,
    cx: &mut Cx<'_>,
) -> bool {
    if ws.connection_mode != ConnectionMode::Connected || !place.is_shown(ws) {
        return false;
    }
    let overlay = OverlayBlock::of(ws, cx);
    let view = place.chat.view_id;
    cx.update_global::<Pcg, _>(|g, _| {
        let tab = g.0.tabs.iter().find(|t| t.view_id == view);
        let found = tab
            .and_then(|t| card(t, overlay))
            .filter(|(card, _)| card.key == key);
        let Some((card, Some(decision))) = found else {
            return false;
        };
        let response = match (card.kind, answer) {
            (Kind::Permission, Answer::AllowOnce) => "once",
            (Kind::Permission, Answer::Deny) => "deny",
            (Kind::Question, Answer::Text(text)) => text.as_str(),
            _ => return false,
        };
        g.0.answer_for(&decision, response)
    })
}
