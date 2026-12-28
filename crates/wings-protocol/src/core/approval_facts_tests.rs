//! What a card learns from an approval payload, and which request an answer may reach.
use super::approval_facts::{
    AccessLevel, ApprovalBoundary, Availability, EffectAction, FactSource, FileScope, NetworkPolicy,
};
use super::*;
use crate::api::Command;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn boundary(paths: Value) -> Value {
    json!({"host": "tool_host", "availability": "unavailable",
        "mounts": {"scope": "listed", "source": "configured", "paths": paths, "host_access": true},
        "network": {"policy": "off", "source": "verified"}})
}

fn online() -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.tabs[0].chat.id = "chat".into();
    (c, rx)
}

fn ask(c: &mut Client, id: &str, generation: Option<u64>, data: Value) {
    c.tabs[0].chat.ask(json!(id), generation, true, data);
}

fn command(command: &str) -> Value {
    json!({"command": command, "choices": ["once", "session", "deny"]})
}

#[test]
fn every_offered_combination_is_carried_and_nothing_else() {
    for bits in 0..8u8 {
        let mut choices = vec!["deny"];
        for (bit, name) in [(1, "once"), (2, "session"), (4, "always")] {
            if bits & bit != 0 {
                choices.push(name);
            }
        }
        let facts = ApprovalFacts::from_payload(&json!({"command": "ls", "choices": choices}));
        let got = (facts.allow_once, facts.allow_session, facts.allow_always);
        assert_eq!(got, (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0), "{bits}");
    }
}

#[test]
fn a_command_carries_where_it_runs_why_it_asked_and_what_it_does() {
    let facts = ApprovalFacts::from_payload(&json!({
        "command": "git push", "choices": ["once"], "runs_on": "docker",
        "boundary": boundary(json!(["/work", "/data"])), "why": "Rule `git push` asks.",
        "effect": {"action": "send", "recipients": ["a@b.c"], "account": "me@b.c",
            "reversible": false, "unreadable": ["x.pdf"]},
    }));
    assert_eq!(facts.runs_on.as_deref(), Some("docker"));
    assert_eq!(facts.why.as_deref(), Some("Rule `git push` asks."));
    let want = ApprovalBoundary {
        on_device: false,
        availability: Availability::Unavailable,
        files: FileScope::Listed {
            paths: Some(vec!["/work".into(), "/data".into()]),
            more: 0,
        },
        files_source: FactSource::Configured,
        host_access: true,
        network: NetworkPolicy::Off,
        network_source: FactSource::Verified,
    };
    assert_eq!(facts.boundary, Some(want));
    let effect = facts.effect.expect("effect");
    assert_eq!(effect.action, EffectAction::Send);
    assert_eq!(
        (effect.recipients.len(), effect.reversible),
        (1, Some(false))
    );
    assert_eq!(effect.account.as_deref(), Some("me@b.c"));
    assert_eq!(effect.unreadable, ["x.pdf"]);
}

#[test]
fn a_folder_or_site_carries_its_target_and_risk() {
    let folder = ApprovalFacts::from_payload(&json!({"kind": "access", "path": "/home/me/site",
        "access": "read_write", "risk": " It can delete files. ", "choices": ["once"]}));
    assert_eq!(folder.kind, ApprovalKind::Folder);
    assert_eq!(folder.path, "/home/me/site");
    assert_eq!(folder.access, Some(AccessLevel::ReadWrite));
    assert_eq!(folder.risk.as_deref(), Some("It can delete files."));
    let site = ApprovalFacts::from_payload(&json!({"kind": "network", "host": "api.example.com",
        "label": "Weather", "choices": ["once"]}));
    assert_eq!(site.kind, ApprovalKind::Website);
    assert_eq!(
        (site.host.as_str(), site.label.as_deref()),
        ("api.example.com", Some("Weather"))
    );
}

#[test]
fn a_half_read_boundary_is_dropped_and_an_unreadable_list_is_not_empty() {
    let read = |b: Value| {
        ApprovalFacts::from_payload(&json!({"command": "ls", "runs_on": "docker", "boundary": b}))
            .boundary
    };
    let files = |paths| read(boundary(paths)).expect("boundary").files;
    let unread = FileScope::Listed {
        paths: None,
        more: 0,
    };
    assert_eq!(files(json!([1, 2])), unread);
    assert_eq!(files(Value::Null), unread);
    let none = FileScope::Listed {
        paths: Some(Vec::new()),
        more: 0,
    };
    assert_eq!(files(json!([])), none);
    let many: Vec<String> = (0..15).map(|i| format!("/m{i}")).collect();
    let FileScope::Listed { paths, more } = files(json!(many)) else {
        panic!("listed");
    };
    assert_eq!((paths.expect("paths").len(), more), (12, 3));
    let mut bad = boundary(json!([]));
    bad["availability"] = json!("probably");
    assert_eq!(read(bad), None);
    // Without a place to run there is nothing for the boundary to describe.
    let facts =
        ApprovalFacts::from_payload(&json!({"command": "ls", "boundary": boundary(json!([]))}));
    assert_eq!(facts.boundary, None);
}

#[test]
fn names_never_hide_what_they_contain() {
    let host = |h: &str| ApprovalFacts::from_payload(&json!({"kind": "network", "host": h})).host;
    assert_eq!(host("good.example"), "good.example");
    assert_eq!(host("evil\u{202e}moc"), "evil\\u202emoc");
    assert_eq!(host("a\u{200b}b"), "a\\u200bb");
    assert_eq!(host(" a"), "\u{2423}a");
}

#[test]
fn an_edit_with_no_words_is_shown_whole() {
    let edit = json!({"path": "a.txt", "old": "x", "new": "y"});
    let facts = ApprovalFacts::from_payload(&json!({"edit": edit, "choices": ["once", "deny"]}));
    let shown: Value = serde_json::from_str(&facts.command).expect("edit");
    assert_eq!(shown, edit);
}

#[test]
fn a_card_is_named_after_everything_it_shows() {
    let key = |data: Value| {
        let (mut c, _rx) = online();
        ask(&mut c, "p1", Some(0), data);
        c.tabs[0].approval_cards().remove(0).key
    };
    let base = key(command("ls"));
    assert_eq!(base, key(command("ls")));
    assert_ne!(base, key(command("ls -a")));
    assert_ne!(
        base,
        key(json!({"command": "ls", "choices": ["once", "deny"]}))
    );
    let mut moved = command("ls");
    moved["runs_on"] = json!("device");
    assert_ne!(base, key(moved));
}

#[test]
fn only_the_oldest_approval_can_be_answered_even_behind_a_question() {
    let (mut c, mut rx) = online();
    let question = json!({"question": "Which?", "choices": ["a"]});
    c.tabs[0].chat.ask(json!("q0"), Some(0), false, question);
    ask(&mut c, "p1", Some(0), command("one"));
    ask(&mut c, "p2", Some(0), command("two"));
    let cards = c.tabs[0].approval_cards();
    assert!(!c.answer_for(&cards[1].decision, "once"));
    assert!(rx.try_recv().is_err());
    assert!(!c.answer_for(&cards[0].decision, "always"), "never offered");
    assert!(rx.try_recv().is_err());
    assert!(c.answer_for(&cards[0].decision, "once"));
    let Ok(Command::Rpc { method, params, .. }) = rx.try_recv() else {
        panic!("rpc");
    };
    assert_eq!(
        (method.as_str(), &params["prompt_id"]),
        ("approval.respond", &json!("p1"))
    );
    // A second press while the first is in flight sends nothing.
    assert!(!c.answer_for(&cards[0].decision, "deny"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_denial_carries_its_reason() {
    let (mut c, mut rx) = online();
    let data = json!({"kind": "access", "path": "/x", "choices": ["once", "always", "deny"]});
    ask(&mut c, "p1", None, data);
    let decision = c.tabs[0].approval_cards()[0].decision.clone();
    assert!(c.answer_for_with_reason(&decision, "deny", Some(" use /tmp ")));
    let Ok(Command::Reply { result, .. }) = rx.try_recv() else {
        panic!("reply");
    };
    let want = json!({"choice": "deny", "all": false, "reason": "use /tmp"});
    assert_eq!(result.expect("result"), want);
}

#[test]
fn a_timed_out_request_leaves_a_line_and_a_cancelled_one_does_not() {
    let (mut c, _rx) = online();
    let chat = &mut c.tabs[0].chat;
    for (id, reason) in [("p1", "timeout"), ("p2", "answered")] {
        chat.ask(json!(id), None, true, command("ls"));
        chat.cancel_question(&json!({"id": id, "reason": reason}));
        assert!(chat.questions.is_empty());
    }
    let kinds: Vec<_> = chat.rows.iter().map(|r| r.display_kind.clone()).collect();
    assert_eq!(kinds, [Some("approval_timed_out:command".to_owned())]);
    let site = json!({"kind": "network", "host": "a.example", "choices": ["once"]});
    chat.ask(json!("p3"), None, true, site);
    chat.cancel_question(&json!({"id": "p3", "reason": "timeout"}));
    assert_eq!(chat.rows[1].text, "a.example");
}

#[test]
fn a_job_can_be_allowed_however_the_gateway_asks() {
    use crate::core::Chat;
    let label = "<cronjob_manage> (schedule \"Rent\")";
    let ask = |more: Value| {
        let mut data =
            json!({"command": label, "description": "Monthly", "choices": ["once", "deny"]});
        data.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        ApprovalFacts::from_payload(&data)
    };
    let direct = ask(json!({"kind": "schedule"}));
    assert_eq!(
        (direct.kind, direct.allow_once),
        (ApprovalKind::Schedule, true)
    );
    let prompt = ask(json!({"kind": "approval", "approval_kind": "schedule_edit"}));
    assert_eq!(
        (prompt.kind, prompt.allow_once),
        (ApprovalKind::ScheduleEdit, true)
    );
    let jobs = json!([{"index": 1, "name": "a"}, {"index": 2, "name": "b"}]);
    assert_eq!(ask(json!({"kind": "schedule", "jobs": jobs})).jobs.len(), 2);
    assert!(direct.jobs.is_empty());

    let mut chat = Chat::default();
    let status =
        |kind, text| json!({"type": "status.update", "payload": {"kind": kind, "text": text}});
    chat.receive(&status("schedule_outcome", "Saved: Rent"));
    chat.receive(&status("other", "ignored"));
    let said: Vec<_> = chat
        .rows
        .iter()
        .map(|r| (r.role, r.text.as_str()))
        .collect();
    assert_eq!(said, [("system", "Saved: Rent")]);
}
