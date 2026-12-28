//! Tab close drops the transient quote, not the identity of an interrupted send.
use super::*;
use crate::api::{Command, Event};
use crate::core::Attachment;
use crate::core::queue::QueuedPrompt;
use crate::core::slash::tests::online_client;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

type Rx = UnboundedReceiver<Command>;

fn quote(id: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant", "excerpt":"same", "message_id":id})).unwrap()
}

fn file() -> Local {
    Local::read(
        Attachment::Bytes {
            name: "draft.txt".into(),
            data: b"a".to_vec(),
        },
        16,
    )
    .unwrap()
}

fn recovered(files: Vec<Local>, reply: Option<ReplyTo>) -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat.stored = "saved".into();
    c.keep_unconfirmed("direct".into(), "repeat".into(), files, reply);
    (c, rx)
}

fn edit(c: &mut Client) {
    c.queue.entries.push(QueuedPrompt {
        id: "other".into(),
        text: "repeat".into(),
        reply_to: Some(quote("row")),
        ..Default::default()
    });
    assert!(c.begin_queued_edit("other"));
}

fn rpcs(rx: &mut Rx, target: &str) -> Vec<(u64, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } if method == target => Some((id, params)),
            Command::Rpc { method, .. }
                if matches!(
                    method.as_str(),
                    "prompt.submit" | "session.steer" | "file.attach"
                ) =>
            {
                panic!("unexpected {method}")
            }
            _ => None,
        })
        .collect()
}

fn reopen(c: &mut Client, rx: &mut Rx, stow: bool) {
    c.close_confirmed(c.selected);
    if stow {
        for i in 0..34 {
            c.new_tab();
            c.chat.stored = format!("other-{i}");
            c.close_confirmed(c.selected);
        }
        c.open_session("saved");
    } else {
        assert!(c.reopen_chat(None, "saved"));
    }
    let calls = rpcs(rx, "session.resume");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["session_id"], "saved");
    c.event(Event::Result { id:calls[0].0, result:Ok(json!({"session_id":"new", "stored_session_id":"saved", "messages":[],"pending":[],"queue_held":true})) });
    assert!(rpcs(rx, "prompt.submit").is_empty());
}

#[test]
fn late_receipt_retires_only_the_reopened_draft() {
    for (editing, with_file, stow) in [
        (false, false, false),
        (true, false, false),
        (false, true, true),
        (true, true, false),
    ] {
        let files = with_file.then(file).into_iter().collect::<Vec<_>>();
        let ids = file_ids(&files);
        let (mut c, mut rx) = recovered(files, Some(quote("old")));
        if editing {
            edit(&mut c);
        }
        assert_eq!(c.replace_draft_reply_for_close(None), Some(quote("old")));
        reopen(&mut c, &mut rx, stow);
        assert_eq!(c.pending_reply(), None);
        c.sends_landed(&["other".into()].into());
        assert_eq!(c.draft, "repeat");
        assert_eq!(file_ids(c.files.items()), ids);
        let delivered = HashSet::from(["direct".into()]);
        c.sends_landed(&delivered);
        assert!(
            c.draft.is_empty() && c.files.items().is_empty(),
            "editing={editing} stow={stow}"
        );
        assert!(c.queue.kept.items.is_empty());
        if editing {
            assert_eq!(c.queue.entries.len(), 1);
            assert_eq!(c.queue.entries[0].reply_to, Some(quote("row")));
        }
        // A duplicate receipt cannot eat a newly composed identical message.
        c.draft = "repeat".into();
        c.set_pending_reply(Some(quote("old")));
        c.sends_landed(&delivered);
        assert!(c.send_checked());
        let sent = rpcs(&mut rx, "prompt.submit");
        assert_eq!(sent.len(), 1);
        assert_ne!(sent[0].1["submission_id"], "direct");
        assert_eq!(sent[0].1["reply_to"], json!(quote("old")));
    }
}

#[test]
fn close_does_not_turn_a_user_change_into_a_matching_recovery() {
    for change in [
        "remove", "replace", "add", "retype", "file", "text", "after",
    ] {
        let (mut c, mut rx) = recovered(vec![file()], (change != "add").then(|| quote("old")));
        match change {
            "remove" => {
                c.clear_pending_reply();
            }
            "replace" | "add" => c.set_pending_reply(Some(quote("new"))),
            "retype" => {
                c.clear_draft();
                c.draft = "repeat".into();
            }
            "file" => c.files.set_local(vec![file()]),
            "text" => c.draft.push(' '),
            _ => (),
        }
        let before = (c.draft.clone(), file_ids(c.files.items()));
        edit(&mut c);
        c.replace_draft_reply_for_close(None);
        reopen(&mut c, &mut rx, false);
        assert_eq!(c.pending_reply(), None);
        if change == "after" {
            c.set_pending_reply(Some(quote("old")));
        }
        c.sends_landed(&["direct".into()].into());
        assert_eq!(
            (c.draft.clone(), file_ids(c.files.items())),
            before,
            "{change}"
        );
        assert_eq!(
            c.pending_reply().cloned(),
            (change == "after").then(|| quote("old"))
        );
    }
}

#[test]
fn refused_close_restores_the_receipt_and_missing_receipt_retries_once() {
    for refused in [true, false] {
        let (mut c, mut rx) = recovered(vec![], Some(quote("old")));
        let previous = c.replace_draft_reply_for_close(None);
        if refused {
            c.chat.busy = true;
            c.close(c.selected);
            assert_eq!(c.replace_draft_reply_for_close(previous), None);
            assert_eq!(c.pending_reply(), Some(&quote("old")));
            c.sends_landed(&["direct".into()].into());
            assert!(c.draft.is_empty());
            assert_eq!(c.pending_reply(), None);
        } else {
            reopen(&mut c, &mut rx, false);
            assert!(c.send_checked());
            let sent = rpcs(&mut rx, "prompt.submit");
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].1["submission_id"], "direct");
            assert!(sent[0].1.get("reply_to").is_none());
        }
    }
}
