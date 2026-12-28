//! Durable in-memory tests for preserving recovery receipt placement across
//! disconnect/reconnect, closed-tab eviction (`closed.len() > 32`), and tab absorption.
use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::queue::QueuedPrompt;
use crate::core::slash::tests::online_client;
use crate::core::{Attachment, uuid};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

type Rx = UnboundedReceiver<Command>;

const URL_MAIN: &str = "http://127.0.0.1:1";

fn warm() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat.stored = "saved".into();
    c.chat.epoch = "ep1".into();
    c.chat.seq = 1;
    (c, rx)
}

fn quote(id: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant","excerpt":id,"message_id":id})).unwrap()
}

fn file(bytes: &[u8]) -> Local {
    Local::read(
        Attachment::Bytes {
            name: "same.txt".into(),
            data: bytes.to_vec(),
        },
        32,
    )
    .unwrap()
}

fn is_read(method: &str) -> bool {
    matches!(
        method,
        "session.list"
            | "approval.pending"
            | "config.get"
            | "model.options"
            | "inbox.list"
            | "provider.auth.status"
            | "session.detach"
            | "agent.roster"
            | "sessions.roster"
            | "capabilities.get"
            | "session.history"
            | "session.info"
            | "process.list"
            | "subagent.list"
            | "subagent.roster"
            | "bot.delivery.list"
            | "picker.usage"
            | "server.capabilities"
            | "models.list"
            | "session.events.since"
    )
}

fn drain_writes(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && !is_read(&method)
        {
            out.push((id, method, params));
        }
    }
    out
}

fn assert_no_writes(rx: &mut Rx, ctx: &str) {
    let w = drain_writes(rx);
    assert!(w.is_empty(), "{ctx}: unexpected writes {w:?}");
}

fn next_rpc(rx: &mut Rx, expected: &str) -> (u64, Value) {
    loop {
        let cmd = rx
            .try_recv()
            .unwrap_or_else(|_| panic!("expected {expected}"));
        if let Command::Rpc { id, method, params } = cmd {
            if method != expected && is_read(&method) {
                continue;
            }
            assert_eq!(method, expected, "unexpected rpc {method}: {params}");
            return (id, params);
        }
    }
}

fn reply_ok(c: &mut Client, id: u64, value: Value) {
    c.event(Event::Result {
        id,
        result: Ok(value),
    });
}

fn snap(runtime: &str, messages: Value) -> Value {
    json!({
        "session_id": runtime,
        "stored_session_id": "saved",
        "replay_epoch": format!("ep-{runtime}"),
        "last_sequence": 10,
        "revision": 10,
        "execution_generation": 2,
        "running": false,
        "messages": messages,
        "pending": [],
        "queue_held": true,
    })
}

fn user_msg(content: &str, sid: &str) -> Value {
    json!({
        "role": "user",
        "content": content,
        "display_metadata": {"submission_id": sid},
    })
}

fn reconnect(c: &mut Client, url: &str) {
    c.connect(Connection {
        url: url.into(),
        profile: "default".into(),
        token: "tok".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true},
        }),
    });
    c.event(Event::Connected);
}

#[test]
fn disconnect_reconnect_keeps_same_text_quotes_and_typed_drafts_distinct() {
    // Two same-text unconfirmed submissions: landing sid2 removes B, keeps A and sid1.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid1".into(), "same".into(), vec![], Some(quote("A")));
    c.keep_unconfirmed("sid2".into(), "same".into(), vec![], Some(quote("B")));
    c.disconnect();
    reconnect(&mut c, URL_MAIN);
    let _ = drain_writes(&mut rx);
    c.open_session("saved");
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r2", json!([user_msg("same", "sid2")])));
    assert_no_writes(&mut rx, "p03a");
    assert_eq!(c.draft, "same");
    assert_eq!(c.pending_reply(), Some(&quote("A")));
    assert!(c.failed_submissions().is_empty());
    assert_eq!(c.resend_id("same", &[]).as_deref(), Some("sid1"));

    // Newly typed same-text draft survives when held unconfirmed sid1 lands after disconnect.
    let (mut c, mut rx) = warm();
    c.draft = "same".into();
    c.set_pending_reply(Some(quote("new")));
    c.keep_unconfirmed("sid1".into(), "same".into(), vec![], Some(quote("old")));
    c.disconnect();
    reconnect(&mut c, URL_MAIN);
    let _ = drain_writes(&mut rx);
    c.open_session("saved");
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r2", json!([user_msg("same", "sid1")])));
    assert_no_writes(&mut rx, "p03b");
    assert_eq!(c.draft, "same");
    assert_eq!(c.pending_reply(), Some(&quote("new")));
    assert!(c.failed_submissions().is_empty());
}

#[test]
fn disconnect_and_closed_eviction_preserve_hidden_recovery_behind_edit() {
    for evict in [false, true] {
        let (mut c, mut rx) = warm();
        let row_b = uuid();
        c.queue.entries.push(QueuedPrompt {
            id: row_b.clone(),
            text: "beta".into(),
            attachments: vec![file(b"b1")],
            expanded: false,
            reply_to: Some(quote("B")),
        });
        c.keep_unconfirmed(
            "sid1".into(),
            "alpha".into(),
            vec![file(b"a1"), file(b"a2")],
            Some(quote("A")),
        );
        if evict {
            c.close_confirmed(c.selected);
            for i in 0..34 {
                c.new_tab();
                c.chat.stored = format!("dummy-{i}");
                c.close_confirmed(c.selected);
            }
        } else {
            c.disconnect();
            reconnect(&mut c, URL_MAIN);
        }
        let _ = drain_writes(&mut rx);
        c.open_session("saved");
        let (res1, _) = next_rpc(&mut rx, "session.resume");
        reply_ok(&mut c, res1, snap("r2", json!([])));
        assert_eq!(c.draft, "alpha");
        assert!(c.begin_queued_edit(&row_b));
        c.draft = "changed".into();
        c.install_snapshot(&snap("r3", json!([user_msg("alpha", "sid1")])), false);
        assert!(c.exit_queued_edit(false));
        assert_no_writes(&mut rx, if evict { "p03d" } else { "p03c" });
        assert!(c.draft.is_empty());
        assert!(c.files.items().is_empty());
        assert!(c.pending_reply().is_none());
        assert!(c.failed_submissions().is_empty());
        assert!(c.queue.kept.items.is_empty());
    }
}

#[test]
fn closed_tab_absorption_and_by_user_eviction_preserve_identity_without_collision() {
    // Two tabs for the same chat both evicted (with files + held failures) absorb cleanly.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed(
        "s1".into(),
        "same".into(),
        vec![file(b"1")],
        Some(quote("1")),
    );
    c.keep_unconfirmed("s2".into(), "same".into(), vec![], Some(quote("2")));
    c.close_confirmed(c.selected);
    c.new_tab();
    c.chat.stored = "saved".into();
    c.chat.id = "rt2".into();
    c.keep_unconfirmed(
        "s3".into(),
        "same".into(),
        vec![file(b"3")],
        Some(quote("3")),
    );
    c.keep_unconfirmed("s4".into(), "same".into(), vec![], Some(quote("4")));
    c.disconnect();
    reconnect(&mut c, URL_MAIN);
    let _ = drain_writes(&mut rx);
    c.open_session("saved");
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(
        &mut c,
        res,
        snap(
            "r2",
            json!([user_msg("same", "s2"), user_msg("same", "s4")]),
        ),
    );
    assert_no_writes(&mut rx, "absorb");
    assert_eq!(c.pending_reply(), Some(&quote("1")));
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].reply_to, Some(quote("3")));
    // Landing s3 removes only failed[0], keeping s1 in draft.
    c.sends_landed(&["s3".into()].into());
    assert_eq!(c.pending_reply(), Some(&quote("1")));
    assert!(c.failed_submissions().is_empty());

    // User-closed text-only eviction clears tab.draft and forgets its Draft slot.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("s-box".into(), "same".into(), vec![], None);
    c.keep_unconfirmed("s-held".into(), "other".into(), vec![], Some(quote("H")));
    c.close_confirmed(c.selected);
    for i in 0..34 {
        c.new_tab();
        c.chat.stored = format!("d-{i}");
        c.close_confirmed(c.selected);
    }
    let _ = drain_writes(&mut rx);
    c.open_session("saved");
    c.draft = "same".into();
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r2", json!([user_msg("same", "s-box")])));
    assert_no_writes(&mut rx, "by_user evict");
    assert_eq!(c.draft, "same");
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].reply_to, Some(quote("H")));

    // Unstowing into a tab with a newer same-text draft shifts both stowed draft and held entries.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed(
        "s-stowed".into(),
        "same".into(),
        vec![file(b"x")],
        Some(quote("S")),
    );
    c.keep_unconfirmed(
        "s-stowed-h".into(),
        "same".into(),
        vec![],
        Some(quote("SH")),
    );
    c.disconnect();
    reconnect(&mut c, URL_MAIN);
    let _ = drain_writes(&mut rx);
    c.open_session("saved");
    c.draft = "same".into();
    c.files.set_local(vec![file(b"live")]);
    c.set_pending_reply(Some(quote("LIVE")));
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(
        &mut c,
        res,
        snap("r2", json!([user_msg("same", "s-stowed-h")])),
    );
    assert_no_writes(&mut rx, "busy take_work");
    assert_eq!(c.pending_reply(), Some(&quote("LIVE")));
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].reply_to, Some(quote("S")));
    c.sends_landed(&["s-stowed".into()].into());
    assert_eq!(c.pending_reply(), Some(&quote("LIVE")));
    assert!(c.failed_submissions().is_empty());

    // Text-only absorb replaces older draft with newer and forgets the older Draft entry.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("s-old".into(), "same".into(), vec![], Some(quote("OLD")));
    c.close_confirmed(c.selected);
    c.new_tab();
    c.chat.stored = "saved".into();
    c.chat.id = "rt3".into();
    c.keep_unconfirmed("s-new".into(), "same".into(), vec![], Some(quote("NEW")));
    c.disconnect();
    reconnect(&mut c, URL_MAIN);
    let _ = drain_writes(&mut rx);
    c.open_session("saved");
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r2", json!([user_msg("same", "s-old")])));
    assert_no_writes(&mut rx, "text absorb");
    assert_eq!(c.pending_reply(), Some(&quote("NEW")));

    // User-closed text-only tab kept only by a waiting row forgets its Draft slot on stow.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("s-wait-box".into(), "same".into(), vec![], None);
    c.queue.entries.push(QueuedPrompt {
        id: uuid(),
        text: "queued".into(),
        attachments: vec![],
        expanded: false,
        reply_to: None,
    });
    c.close_confirmed(c.selected);
    for i in 0..34 {
        c.new_tab();
        c.chat.stored = format!("dw-{i}");
        c.close_confirmed(c.selected);
    }
    let _ = drain_writes(&mut rx);
    c.open_session("saved");
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r2", json!([])));
    assert!(c.draft.is_empty());
    c.draft = "same".into();
    c.sends_landed(&["s-wait-box".into()].into());
    assert_no_writes(&mut rx, "by_user waiting evict");
    assert_eq!(c.draft, "same");

    // Unstowing while editing a matching row must not forget the open edit's hidden prior.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("s-stowed-e".into(), "same".into(), vec![], None);
    c.disconnect();
    reconnect(&mut c, URL_MAIN);
    let _ = drain_writes(&mut rx);
    c.open_session("saved");
    c.keep_unconfirmed("s-prior-e".into(), "prior".into(), vec![], Some(quote("P")));
    let edit_row = uuid();
    c.queue.entries.push(QueuedPrompt {
        id: edit_row.clone(),
        text: "same".into(),
        attachments: vec![],
        expanded: false,
        reply_to: None,
    });
    assert!(c.begin_queued_edit(&edit_row));
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r2", json!([])));
    c.sends_landed(&["s-prior-e".into()].into());
    assert!(c.exit_queued_edit(false));
    assert_no_writes(&mut rx, "take_work while editing");
    assert!(c.draft.is_empty() && c.pending_reply().is_none());
}
