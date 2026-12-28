//! Pure inline tool-approval payloads projected by `Tab::approval_cards`.
use super::approval_facts::{
    AccessLevel, ApprovalBoundary, ApprovalEffect, access_level, backend_name, name_text, wire_text,
};
use super::chat::news::ChatNews;
use super::schedule_pick::{self, ApprovalJob};
use super::{Chat, Decision, Question, Tab, field};
use serde_json::Value;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Deref;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalKind {
    Command,
    Folder,
    Website,
    /// A new scheduled job, asked from inside the turn like a command.
    Schedule,
    /// A change to a scheduled job.
    ScheduleEdit,
}

impl ApprovalKind {
    pub fn is_schedule(self) -> bool {
        matches!(self, Self::Schedule | Self::ScheduleEdit)
    }

    fn read(data: &Value) -> Self {
        // A session prompt is always of kind `approval` and names its card in `approval_kind`.
        for key in ["approval_kind", "kind"] {
            match field(data, key) {
                "schedule" => return Self::Schedule,
                "schedule_edit" => return Self::ScheduleEdit,
                _ => {}
            }
        }
        match field(data, "kind") {
            "access" => Self::Folder,
            "network" => Self::Website,
            _ => Self::Command,
        }
    }
}

/// What the request in `data` is about, or `None` for a kind this app has no card for.
pub(super) fn subject(data: &Value) -> Option<&str> {
    Some(match field(data, "kind") {
        "network" => field(data, "host"),
        "access" => field(data, "path"),
        // A plugin rule can put the whole request in `description`; the card shows it then.
        "approval" | "command" | "" | "schedule" | "schedule_edit" => {
            match field(data, "command") {
                blank if blank.trim().is_empty() => field(data, "description"),
                command => command,
            }
        }
        _ => return None,
    })
}

/// Everything an approval card draws about its request, and the answers the gateway offers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ApprovalFacts {
    pub kind: ApprovalKind,
    pub command: String,
    pub description: String,
    /// The jobs of a card that proposes more than one; the description lists each in full.
    pub jobs: Vec<ApprovalJob>,
    pub path: String,
    pub host: String,
    /// A display name for the site, such as the Hermes tool that uses it.
    pub label: Option<String>,
    pub access: Option<AccessLevel>,
    pub risk: Option<String>,
    /// Which policy asked, with saved rules in backticks.
    pub why: Option<String>,
    /// Terminal backend the command runs under; `device` is the user's own computer.
    pub runs_on: Option<String>,
    pub boundary: Option<ApprovalBoundary>,
    pub effect: Option<ApprovalEffect>,
    pub allow_once: bool,
    pub allow_session: bool,
    pub allow_always: bool,
}

impl Default for ApprovalFacts {
    fn default() -> Self {
        Self::from_payload(&Value::Null)
    }
}

impl ApprovalFacts {
    /// Reads the facts of a raw approval payload that no gateway queue holds, such as a fixture.
    pub fn from_payload(data: &Value) -> Self {
        Self::read(&Question {
            id: Value::Null,
            generation: None,
            approval: true,
            data: data.clone(),
            answer: String::new(),
            answers: Value::Null,
            waiting: false,
        })
    }

    fn read(q: &Question) -> Self {
        let data = &q.data;
        let kind = ApprovalKind::read(data);
        let is_command = kind == ApprovalKind::Command;
        let mut command = field(data, "command").to_owned();
        let description = field(data, "description").to_owned();
        let unnamed = command.trim().is_empty() && description.trim().is_empty();
        if is_command && unnamed && data["edit"].is_object() {
            // Nothing but the edit says what is being approved, so the card shows it whole.
            command = serde_json::to_string_pretty(&data["edit"]).unwrap_or_default();
        }
        let runs_on = backend_name(&data["runs_on"]).filter(|_| is_command);
        let boundary = ApprovalBoundary::parse(&data["boundary"]).filter(|_| runs_on.is_some());
        let why = field(data, "why").to_owned();
        Self {
            kind,
            command,
            description,
            jobs: match schedule_pick::jobs(data) {
                jobs if kind.is_schedule() && jobs.len() > 1 => jobs,
                _ => Vec::new(),
            },
            path: name_text(&data["path"]).unwrap_or_default(),
            host: name_text(&data["host"]).unwrap_or_default(),
            label: name_text(&data["label"]),
            access: access_level(&data["access"]),
            risk: wire_text(&data["risk"]).filter(|_| !is_command),
            why: Some(why).filter(|s| is_command && !s.trim().is_empty()),
            runs_on,
            boundary,
            effect: ApprovalEffect::parse(&data["effect"]),
            allow_once: q.allows("once"),
            allow_session: q.allows("session"),
            allow_always: q.allows("always"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalCard {
    pub decision: Decision,
    /// Names this exact request as it is drawn: it changes with the request, its chat binding and
    /// any fact or choice on the card, so an answer given to one card never fits another.
    pub key: String,
    pub facts: ApprovalFacts,
    /// Numbers of the jobs the user unticked. Not part of `key`: the request stays the same.
    pub left_out: Vec<u64>,
    pub waiting: bool,
}

impl ApprovalCard {
    pub(super) fn new(decision: Decision, q: &Question) -> Self {
        let facts = ApprovalFacts::read(q);
        let mut hasher = DefaultHasher::new();
        (decision.id.to_string(), decision.binding, q.generation).hash(&mut hasher);
        facts.hash(&mut hasher);
        let key = format!("approval-{}-{:016x}", decision.view, hasher.finish());
        Self {
            decision,
            key,
            facts,
            left_out: Vec::new(),
            waiting: q.waiting,
        }
    }
}

/// `display_kind` prefix of the row a timed-out approval leaves; the kind follows it, and the row's
/// text names the folder or site that was not granted.
pub const TIMED_OUT_ROW: &str = "approval_timed_out:";

impl Chat {
    /// `request.cancel {id, reason}`: takes the card down, and on a timeout leaves a row that says
    /// so, because the card vanishing would otherwise be all the user sees.
    pub(in crate::core) fn cancel_question(&mut self, p: &Value) {
        let gone = self.questions.iter().position(|q| q.id == p["id"]);
        let Some(q) = gone.and_then(|i| self.questions.remove(i)) else {
            return;
        };
        if !q.approval || p["reason"] != "timeout" {
            return;
        }
        let facts = ApprovalFacts::read(&q);
        let (kind, name) = match facts.kind {
            ApprovalKind::Command => ("command", "approval".to_owned()),
            ApprovalKind::Folder => ("access", facts.path),
            ApprovalKind::Website => ("network", facts.label.unwrap_or(facts.host)),
            ApprovalKind::Schedule => ("schedule", "approval".to_owned()),
            ApprovalKind::ScheduleEdit => ("schedule_edit", "approval".to_owned()),
        };
        let kind = format!("{TIMED_OUT_ROW}{kind}");
        let news = ChatNews::ApprovalTimedOut {
            kind: kind.clone(),
            name: name.clone(),
        };
        self.news.tell(news);
        let row = self.push("system", name);
        self.rows[row].display_kind = Some(kind);
    }
}

impl Chat {
    /// `status.update {kind: schedule_outcome}`: which suggested jobs were saved or left out. The
    /// turn's text was written before the card was answered, so only this line says it.
    pub(in crate::core) fn note_schedule_outcome(&mut self, p: &Value) {
        let text = field(p, "text").trim();
        if field(p, "kind") == "schedule_outcome" && !text.is_empty() {
            self.push("system", text.to_owned());
        }
    }
}

impl Deref for ApprovalCard {
    type Target = ApprovalFacts;
    fn deref(&self) -> &ApprovalFacts {
        &self.facts
    }
}

impl Tab {
    /// Queue position of the request `decision` was taken on, while it can still be answered: the
    /// oldest approval (a question ahead of it does not hold it back), or the front question.
    pub fn answerable(&self, decision: &Decision) -> Option<usize> {
        let index = if decision.approval {
            self.chat.questions.iter().position(|q| q.approval)?
        } else {
            0
        };
        let q = self.chat.questions.get(index)?;
        (self.decision_for(q) == *decision).then_some(index)
    }
}

/// Canonical `approval.respond` `choice` values accepted by the gateway (`c78524ca`).
pub const APPROVAL_CHOICES: [&str; 4] = ["once", "session", "always", "deny"];

/// Returns `true` when `choice` is a valid `approval.respond` scope or decision.
pub fn is_valid_choice(choice: &str) -> bool {
    APPROVAL_CHOICES.contains(&choice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{Command, Connection, Event};
    use crate::core::{Client, Phase};
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;

    fn attached_client(generation: u64) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            url: "http://127.0.0.1:1".into(),
            profile: "default".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        c.install_snapshot(
            &json!({
                "session_id": "s1",
                "stored_session_id": "s1",
                "subscription_id": "sub1",
                "execution_generation": generation,
                "prompts": []
            }),
            false,
        );
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    #[test]
    fn validates_canonical_approval_choices() {
        for choice in ["once", "session", "always", "deny"] {
            assert!(is_valid_choice(choice), "{choice}");
        }
        for bad in ["", "ONCE", "allow", "reject", "forever", "skip", "once "] {
            assert!(!is_valid_choice(bad), "{bad}");
        }
    }

    #[test]
    fn approval_respond_guards_stale_generation_prompt_id_and_receipt() {
        let (mut c, mut rx) = attached_client(5);
        // Stale generation and empty prompt_id are rejected at ingestion.
        c.chat.prompt(&json!({
            "kind": "approval",
            "prompt_id": "stale",
            "execution_generation": 4,
            "command": "ls",
            "choices": ["once", "deny"]
        }));
        c.chat.prompt(&json!({
            "kind": "approval",
            "prompt_id": "",
            "execution_generation": 5,
            "command": "ls",
            "choices": ["once", "deny"]
        }));
        assert!(c.tabs[c.selected].approval_cards().is_empty());

        c.chat.prompt(&json!({
            "kind": "approval",
            "prompt_id": "p1",
            "execution_generation": 5,
            "command": "ls",
            "choices": ["once", "session", "deny"],
            "allow_permanent": false
        }));
        let card = c.tabs[c.selected].approval_cards().pop().expect("card");
        assert_eq!(card.kind, ApprovalKind::Command);
        assert!(card.allow_session);
        assert!(!card.allow_always);

        // Wrong prompt_id and disallowed scope emit nothing.
        c.approve_with_scope("wrong", "once");
        c.approve_with_scope("p1", "always");
        assert!(rx.try_recv().is_err());

        // Advancing chat generation blocks the stale decision.
        c.chat.generation = 6;
        c.answer_for(&card.decision, "once");
        assert!(rx.try_recv().is_err());
        c.chat.generation = 5;

        // Canonical payload matches c78524ca closed key set (no `reason`).
        c.answer_for_with_reason(&card.decision, "once", Some("checked"));
        let (rpc_id, method, params) = match rx.try_recv().expect("rpc") {
            Command::Rpc { id, method, params } => (id, method, params),
            _ => panic!("unexpected command"),
        };
        assert_eq!(method, "approval.respond");
        assert_eq!(
            params,
            json!({
                "session_id": "s1",
                "prompt_id": "p1",
                "execution_generation": 5,
                "choice": "once",
                "profile": "default"
            })
        );
        // Duplicate click while waiting is ignored.
        c.answer_for(&card.decision, "once");
        assert!(rx.try_recv().is_err());

        // Mismatched prompt_id receipt keeps prompt open and clears waiting.
        c.event(Event::Result {
            id: rpc_id,
            result: Ok(json!({"status": "resolved", "prompt_id": "other"})),
        });
        assert!(!c.tabs[c.selected].approval_cards()[0].waiting);

        // `already_resolved` with matching prompt_id clears the card.
        c.answer_for(&card.decision, "deny");
        let rpc_id2 = match rx.try_recv().expect("rpc2") {
            Command::Rpc { id, .. } => id,
            _ => panic!("unexpected command"),
        };
        c.event(Event::Result {
            id: rpc_id2,
            result: Ok(json!({"status": "already_resolved", "prompt_id": "p1"})),
        });
        assert!(c.tabs[c.selected].approval_cards().is_empty());
    }
}
