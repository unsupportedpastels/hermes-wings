use std::path::Path;

use gpui::TestAppContext;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;

use super::*;
use crate::unsent_disk::tests::Dir;
use crate::workspace::draft_store::{DRAFTS_FILE_NAME, DraftStore, DraftStoreGlobal};

type Rx = UnboundedReceiver<Command>;

/// Starts the app with the files in `dir`, online and with chat "s1" open.
fn start_app(dir: &Path, cx: &mut TestAppContext) -> Rx {
    crate::install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://one.test".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        cx.set_global(Pcg(client));
        cx.set_global(DraftStoreGlobal::for_path(dir.join(DRAFTS_FILE_NAME)));
        start_at(dir.join(DIR_NAME), cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
            while rx.try_recv().is_ok() {}
            g.0.open_session("s1");
        });
    });
    let (id, _) = call(&mut rx, "session.resume");
    tell(
        cx,
        id,
        Ok(json!({"session_id": "s1", "stored_session_id": "s1",
        "subscription_id": "sub", "execution_generation": 1, "messages": []})),
    );
    rx
}

fn call(rx: &mut Rx, name: &str) -> (u64, Value) {
    let mut found = None;
    while let Ok(command) = rx.try_recv() {
        match command {
            Command::Rpc { id, method, params } if method == name => found = Some((id, params)),
            _ => {}
        }
    }
    found.unwrap_or_else(|| panic!("no {name}"))
}

fn tell(cx: &mut TestAppContext, id: u64, result: Result<Value, String>) {
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
        touch(cx);
    });
}

fn draft(cx: &mut TestAppContext) -> String {
    cx.update(|cx| cx.global::<Pcg>().0.draft.clone())
}

fn set_draft(cx: &mut TestAppContext, text: &str) {
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.draft = text.into()));
}

/// Ends the app without any of its quit work.
fn kill(cx: &mut TestAppContext) {
    cx.update(|cx| {
        drop(cx.remove_global::<Unsent>());
        drop(cx.remove_global::<DraftStoreGlobal>());
        drop(cx.remove_global::<SaveOrder>());
        drop(cx.remove_global::<Pcg>());
    });
}

#[gpui::test]
fn a_message_is_on_disk_before_its_draft_is_removed(cx: &mut TestAppContext) {
    let dir = Dir::new("order");
    let mut rx = start_app(&dir.0, cx);
    set_draft(cx, "hello");
    cx.update(save);
    cx.run_until_parked();
    let drafts = || DraftStore::load_from(&dir.0.join(DRAFTS_FILE_NAME));
    assert_eq!(drafts().get("default:s1"), Some("hello"));

    // The message leaves without waiting for the disk.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| assert!(g.0.send_checked()));
        save(cx);
    });
    let (_, sent) = call(&mut rx, "prompt.submit");
    assert_eq!(drafts().get("default:s1"), Some("hello"));
    cx.run_until_parked();
    assert_eq!(drafts().get("default:s1"), None);

    // The next start has it, under its id.
    kill(cx);
    let mut rx = start_app(&dir.0, cx);
    assert_eq!(draft(cx), "hello");
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| while_idle(&mut g.0)));
    let (_, again) = call(&mut rx, "prompt.submit");
    assert_eq!(again["submission_id"], sent["submission_id"]);
}

#[gpui::test]
fn restart_checkpoint_keeps_unacknowledged_text(cx: &mut TestAppContext) {
    let dir = Dir::new("restart");
    let mut rx = start_app(&dir.0, cx);
    set_draft(cx, "sent just before restart");
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| assert!(g.0.send_checked())));
    let (_, sent) = call(&mut rx, "prompt.submit");
    // No debounce tick or gateway acknowledgment before the update handoff.
    assert!(cx.update(save_for_restart));
    kill(cx);
    let mut again = start_app(&dir.0, cx);
    assert_eq!(draft(cx), "sent just before restart");
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| while_idle(&mut g.0)));
    let (_, retry) = call(&mut again, "prompt.submit");
    assert_eq!(retry["submission_id"], sent["submission_id"]);
}

#[gpui::test]
fn restart_checkpoint_rejects_a_failed_draft_write(cx: &mut TestAppContext) {
    let dir = Dir::new("restart-disk");
    let _rx = start_app(&dir.0, cx);
    let path = dir.0.join(DRAFTS_FILE_NAME);
    std::fs::create_dir(&path).unwrap();
    set_draft(cx, "still typing");
    assert!(!cx.update(save_for_restart));
    assert_eq!(draft(cx), "still typing");
    std::fs::remove_dir(path).unwrap();
    assert!(cx.update(save_for_restart));
    assert_eq!(
        DraftStore::load_from(&dir.0.join(DRAFTS_FILE_NAME)).get("default:s1"),
        Some("still typing")
    );
}

/// Answers whatever the client still asks for, then sends.
fn while_idle(c: &mut Client) {
    for id in 0..200 {
        let result = Err("method not found".into());
        c.event(Event::Result { id, result });
    }
    assert!(c.send_checked());
}

#[gpui::test]
fn a_returned_message_is_saved_without_typing(cx: &mut TestAppContext) {
    let dir = Dir::new("returned");
    let mut rx = start_app(&dir.0, cx);
    set_draft(cx, "hello");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| assert!(g.0.send_checked()));
        save(cx);
    });
    let (id, _) = call(&mut rx, "prompt.submit");
    // Refused for good: it has no id any more and is a plain draft again.
    tell(cx, id, Err("permission denied".into()));
    cx.run_until_parked();
    cx.update(save);
    cx.run_until_parked();
    assert_eq!(draft(cx), "hello");
    kill(cx);
    start_app(&dir.0, cx);
    // The draft file gives a stored chat its text when the window shows it.
    let drafts = DraftStore::load_from(&dir.0.join(DRAFTS_FILE_NAME));
    assert_eq!(drafts.get("default:s1"), Some("hello"));
}

#[gpui::test]
fn an_answered_message_leaves_the_disk(cx: &mut TestAppContext) {
    let dir = Dir::new("answered");
    let mut rx = start_app(&dir.0, cx);
    set_draft(cx, "hello");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| assert!(g.0.send_checked()));
        save(cx);
    });
    cx.run_until_parked();
    let (id, _) = call(&mut rx, "prompt.submit");
    tell(
        cx,
        id,
        Ok(
            json!({"status": "started", "admission_id": "a1", "session_id": "s1",
        "execution_generation": 1, "ref": {"session_id": "s1"}}),
        ),
    );
    cx.update(save);
    cx.run_until_parked();
    kill(cx);
    start_app(&dir.0, cx);
    assert_eq!(draft(cx), "");
}

#[gpui::test]
fn signing_out_removes_the_files(cx: &mut TestAppContext) {
    let dir = Dir::new("signout");
    let _rx = start_app(&dir.0, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.new_tab();
            g.0.draft = "a new chat".into();
        });
        save(cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.disconnect());
        save(cx);
    });
    cx.run_until_parked();
    let files = || {
        let apps = std::fs::read_dir(dir.0.join(DIR_NAME)).unwrap().flatten();
        let files = apps.filter_map(|d| std::fs::read_dir(d.path()).ok());
        let files = files.flatten().flatten();
        files
            .filter(|f| f.path().extension().is_some_and(|e| e == "json"))
            .count()
    };
    assert_eq!(files(), 1);
    signed_out("https://one.test/");
    cx.update(save);
    cx.run_until_parked();
    assert_eq!(files(), 0);
}

#[gpui::test]
fn a_new_chat_comes_back_after_the_last_chat_had_its_turn(cx: &mut TestAppContext) {
    let dir = Dir::new("newchat");
    let _rx = start_app(&dir.0, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.new_tab();
            g.0.draft = "a new chat".into();
        });
        save(cx);
    });
    cx.run_until_parked();
    kill(cx);
    let _rx = start_app(&dir.0, cx);
    let shown = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let tabs = &cx.global::<Pcg>().0.tabs;
            tabs.iter().filter(|t| t.draft == "a new chat").count()
        })
    };
    // This gateway never says whether the last chat should come back.
    cx.executor().advance_clock(DELAY * 2);
    cx.run_until_parked();
    assert_eq!(shown(cx), 0);
    for _ in 0..MAX_ROUNDS {
        cx.executor().advance_clock(DELAY);
        cx.run_until_parked();
    }
    assert_eq!(shown(cx), 1);
}

#[gpui::test]
fn repeated_saves_across_two_tabs_of_one_agent_do_not_rewrite_files(cx: &mut TestAppContext) {
    let dir = Dir::new("two-tabs");
    let _rx = start_app(&dir.0, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].draft = "draft one".into();
            let mut t2 = wings_protocol::core::Tab::new(2);
            t2.chat.stored = "s2".into();
            t2.chat.id = "s2".into();
            t2.draft = "draft two".into();
            g.0.tabs.push(t2);
            g.0.new_tab();
            g.0.draft = "new chat".into();
        });
        save(cx);
        finish_writes(cx);
    });
    let drafts_path = dir.0.join(DRAFTS_FILE_NAME);
    let id = |p: &Path| wings_platform::file_identity(p).unwrap().index;
    let before_drafts = id(&drafts_path);
    let unsent_snapshot = || -> Vec<(std::path::PathBuf, u64)> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir.0.join(DIR_NAME))
            .into_iter()
            .flatten()
            .flatten()
        {
            for f in std::fs::read_dir(entry.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                let p = f.path();
                if p.extension().is_some_and(|e| e == "json") {
                    let id = id(&p);
                    out.push((p, id));
                }
            }
        }
        out.sort();
        out
    };
    let before_unsent = unsent_snapshot();
    assert_eq!(before_unsent.len(), 1);

    // Alternating active tab on every save (as two windows pinning different views do) must not
    // replace wings-drafts.json or any wings-unsent file.
    cx.update(|cx| {
        for i in 0..20 {
            cx.update_global::<Pcg, _>(|g, _| g.0.selected = i % 3);
            save(cx);
        }
        finish_writes(cx);
    });
    assert_eq!(
        id(&drafts_path),
        before_drafts,
        "wings-drafts.json was rewritten"
    );
    assert_eq!(
        unsent_snapshot(),
        before_unsent,
        "wings-unsent was rewritten"
    );
    cx.update(|cx| {
        drop(cx.remove_global::<Unsent>());
    });
}

fn prepare_opening(dir: &Path, cx: &mut TestAppContext) -> Rx {
    use wings_protocol::core::{Attachment, ReplyTo};
    let mut rx = start_app(dir, cx);
    let path = dir.join("file.txt");
    std::fs::write(&path, "a file").unwrap();
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let c = &mut g.0;
            c.open_session("waiting");
            let (wake, done) = std::sync::mpsc::channel();
            c.stage_files(c.view_id, vec![Attachment::Path(path)], move || {
                wake.send(()).unwrap()
            });
            done.recv_timeout(Duration::from_secs(15)).unwrap();
            assert!(c.poll_files());
            c.set_pending_reply(ReplyTo::parse(
                &json!({"author":"user","row_id":42,"excerpt":"question"}),
            ));
            c.draft = "first".into();
            assert!(c.queue_current_draft());
            c.draft = "second".into();
            assert!(c.queue_current_draft());
        });
        before_clearing(cx);
    });
    assert_eq!(call(&mut rx, "session.resume").1["session_id"], "waiting");
    rx
}

fn assert_returned(dir: &Path, cx: &mut TestAppContext) {
    kill(cx);
    let mut rx = start_app(dir, cx);
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.open_session("waiting")));
    let (id, _) = call(&mut rx, "session.resume");
    tell(
        cx,
        id,
        Ok(json!({"session_id":"waiting","messages":[],"subscription_id":"sub2"})),
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(
            c.queue
                .entries
                .iter()
                .map(|q| q.text.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert!(c.draft.is_empty() && c.queue.parked);
        assert_eq!(c.queue.entries[0].attachments.len(), 1);
        assert_eq!(
            c.queue.entries[0].reply_to.as_ref().unwrap().row_id,
            Some(42)
        );
        assert_eq!(c.unsent().len(), 2);
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|cmd| matches!(cmd,Command::Rpc{method,..} if method=="prompt.submit"))
        );
        save(cx);
        finish_writes(cx);
    });
}

#[gpui::test]
fn opening_journal_survives_immediate_process_loss(cx: &mut TestAppContext) {
    let dir = Dir::new("open-crash");
    let _rx = prepare_opening(&dir.0, cx);
    // No quit or scheduled writer turn between clearing the composer and loss.
    assert_returned(&dir.0, cx);
    assert_returned(&dir.0, cx);
}

#[gpui::test]
fn opening_journal_survives_close_disconnect_and_sign_out(cx: &mut TestAppContext) {
    for action in ["quit", "tab", "machine", "signout"] {
        let dir = Dir::new(action);
        let _rx = prepare_opening(&dir.0, cx);
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| match action {
                "tab" => g.0.close_confirmed(g.0.selected),
                "machine" | "signout" => g.0.disconnect(),
                _ => {}
            });
            if action == "signout" {
                signed_out("https://one.test/");
            }
            save(cx);
            finish_writes(cx);
        });
        assert_returned(&dir.0, cx);
        kill(cx);
    }
}

#[gpui::test]
fn opening_journal_move_does_not_leave_a_second_copy_in_drafts(cx: &mut TestAppContext) {
    let dir = Dir::new("open-move");
    let mut rx = start_app(&dir.0, cx);
    let drafts = || DraftStore::load_from(&dir.0.join(DRAFTS_FILE_NAME));
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.open_session("waiting");
            g.0.draft = "moved to queue".into();
        });
        save(cx);
        finish_writes(cx);
        assert_eq!(drafts().get("default:waiting"), Some("moved to queue"));
        cx.update_global::<Pcg, _>(|g, _| assert!(g.0.queue_current_draft()));
        before_clearing(cx);
        save(cx);
    });
    // No executor turn: restoration must find it only in the journal.
    assert_eq!(drafts().get("default:waiting"), None);
    assert_eq!(call(&mut rx, "session.resume").1["session_id"], "waiting");
    kill(cx);
    let mut rx = start_app(&dir.0, cx);
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.open_session("waiting")));
    let (id, _) = call(&mut rx, "session.resume");
    tell(
        cx,
        id,
        Ok(json!({"session_id":"waiting","subscription_id":"back"})),
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.draft.is_empty() && c.queue.parked);
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].text, "moved to queue");
    });
}

#[gpui::test]
fn restart_checkpoint_keeps_opening_journal_once_and_parked(cx: &mut TestAppContext) {
    let dir = Dir::new("restart-opening");
    let drafts = || DraftStore::load_from(&dir.0.join(DRAFTS_FILE_NAME));
    let mut rx = start_app(&dir.0, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.open_session("waiting");
            g.0.draft = "queued first".into();
        });
        save(cx);
        finish_writes(cx);
        assert_eq!(drafts().get("default:waiting"), Some("queued first"));
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.queue_current_draft());
            g.0.draft = "queued second".into();
            assert!(g.0.queue_current_draft());
        });
        before_clearing(cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.draft = "still typing".into());
        assert!(save_for_restart(cx));
    });
    assert_eq!(call(&mut rx, "session.resume").1["session_id"], "waiting");
    assert_eq!(drafts().get("default:waiting"), Some("still typing"));
    kill(cx);

    let mut rx = start_app(&dir.0, cx);
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.open_session("waiting")));
    let (id, _) = call(&mut rx, "session.resume");
    tell(
        cx,
        id,
        Ok(json!({
            "session_id": "waiting",
            "messages": [],
            "pending": [],
            "queue_held": false,
            "execution_state": "idle",
            "subscription_id": "sub2"
        })),
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        let queued: Vec<&str> = c.queue.entries.iter().map(|q| q.text.as_str()).collect();
        assert_eq!(queued, ["queued first", "queued second"]);
        assert!(c.queue.parked);
        assert!(c.draft.is_empty());
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|cmd| matches!(cmd, Command::Rpc { method, .. } if method == "prompt.submit")),
            "opening journal must not auto-send after restart"
        );
    });
    assert_eq!(drafts().get("default:waiting"), Some("still typing"));
}

#[gpui::test]
fn restart_checkpoint_rejects_unwritable_opening_journal_and_saves_while_connecting(
    cx: &mut TestAppContext,
) {
    let dir = Dir::new("restart-opening-conn");
    crate::install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    cx.update(|cx| {
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://one.test".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        cx.set_global(Pcg(client));
        cx.set_global(DraftStoreGlobal::for_path(dir.0.join(DRAFTS_FILE_NAME)));
        start_at(dir.0.join(DIR_NAME), cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.open_session_in_place("waiting");
            g.0.draft = "while connecting".into();
            assert!(g.0.queue_current_draft());
        });
        // Block the opening journal file with a directory of the same name.
        let msg = cx.global::<Pcg>().0.unsent().pop().unwrap();
        let sub = std::fs::read_dir(dir.0.join(DIR_NAME))
            .unwrap()
            .filter_map(Result::ok)
            .find(|e| e.path().is_dir())
            .unwrap()
            .path();
        let blocker = sub.join(format!("{}.json", msg.file_name()));
        std::fs::create_dir(&blocker).unwrap();
        assert!(!save_for_restart(cx));
        std::fs::remove_dir(&blocker).unwrap();
        assert!(save_for_restart(cx));
    });
    assert!(
        DraftStore::load_from(&dir.0.join(DRAFTS_FILE_NAME))
            .get("default:waiting")
            .is_none()
    );
    assert!(
        !std::iter::from_fn(|| rx.try_recv().ok())
            .any(|cmd| matches!(cmd, Command::Rpc { method, .. } if method == "prompt.submit"))
    );
    kill(cx);

    let mut rx = start_app(&dir.0, cx);
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.open_session("waiting")));
    let (id, _) = call(&mut rx, "session.resume");
    tell(
        cx,
        id,
        Ok(json!({
            "session_id": "waiting",
            "messages": [],
            "subscription_id": "sub3"
        })),
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        let queued: Vec<&str> = c.queue.entries.iter().map(|q| q.text.as_str()).collect();
        assert_eq!(queued, ["while connecting"]);
        assert!(c.queue.parked && c.draft.is_empty());
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|cmd| matches!(cmd, Command::Rpc { method, .. } if method == "prompt.submit"))
        );
    });
}
