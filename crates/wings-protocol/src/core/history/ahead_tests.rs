//! A chat read ahead costs no request of its own, and is only read when nothing else goes on.
use super::older_tests::{Gateway, loaded_from, settle};
use super::slow_load_tests::{modern_client, omitted_resume, take_rpc};
use super::*;
use crate::api::{Command, Event};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

/// A client that has just read one chat, and has nothing left to do.
fn idle(gw: &Gateway, listed: usize) -> (Client, UnboundedReceiver<Command>) {
    let (mut c, rx) = modern_client(&gw.base, "default");
    note_row(&mut c, listed);
    c.pending.clear();
    c.reader.ahead.last_read = Some(Duration::from_millis(30));
    (c, rx)
}

fn note_row(c: &mut Client, count: usize) {
    let mark = c.row_read_mark();
    c.note_session_rows(
        "default",
        &[json!({"id": "a", "message_count": count})],
        mark,
    );
}

fn finish(c: &mut Client) {
    for _ in 0..2_000 {
        c.poll_history(|| {});
        if !c.reader.ahead.is_under_way() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("still reading ahead");
}

fn attach(c: &mut Client, rx: &mut UnboundedReceiver<Command>, total: u64) {
    let id = take_rpc(rx, "session.resume");
    c.event(Event::Result {
        id,
        result: Ok(omitted_resume("a", 1, 1, total, false, Value::Null)),
    });
    settle(c);
}

#[test]
fn chat_read_ahead_is_there_at_the_click_and_costs_no_second_read() {
    let gw = Gateway::start(300);
    let (mut c, mut rx) = idle(&gw, 300);
    assert!(c.read_ahead("a", || {}));
    finish(&mut c);
    assert!(!c.read_ahead("a", || {}), "it is there already");

    c.open_session_in_place("a");
    assert_eq!(loaded_from(&c), 270, "before anything is asked");
    attach(&mut c, &mut rx, 300);
    assert_eq!(gw.asked(), [(30, None)], "one read for hover and opening");
    assert_eq!((loaded_from(&c), c.history.has_older()), (270, true));
}

#[test]
fn chat_that_changed_after_it_was_read_ahead_is_read_again() {
    // The list says so before the click.
    let gw = Gateway::start(300);
    let (mut c, _rx) = idle(&gw, 300);
    assert!(c.read_ahead("a", || {}));
    finish(&mut c);
    gw.stored.lock().unwrap().0 = 302;
    note_row(&mut c, 302);
    c.open_session_in_place("a");
    assert!(c.chat.rows.is_empty());
    settle(&mut c);
    assert_eq!(loaded_from(&c), 272);

    // Only the opening says so.
    let (mut c, mut rx) = idle(&gw, 302);
    assert!(c.read_ahead("a", || {}));
    finish(&mut c);
    gw.stored.lock().unwrap().0 = 304;
    c.open_session_in_place("a");
    attach(&mut c, &mut rx, 304);
    assert_eq!(c.chat.rows.last().unwrap().text, "message 303");
}

#[test]
fn nothing_is_read_ahead_unless_client_and_gateway_are_at_rest() {
    let gw = Gateway::start(300);
    type Change = fn(&mut Client);
    let ways: [(&str, Change); 6] = [
        ("slow", |c| {
            c.reader.ahead.last_read = Some(Duration::from_secs(1));
        }),
        ("failed or unknown", |c| c.reader.ahead.last_read = None),
        ("a turn runs", |c| c.chat.busy = true),
        ("a call is open", |c| c.list(false)),
        ("offline", |c| c.phase = Phase::Lost),
        ("not in the list", |c| c.reader.stamps.clear()),
    ];
    for (why, change) in ways {
        let (mut c, _rx) = idle(&gw, 300);
        change(&mut c);
        assert!(!c.read_ahead("a", || {}), "{why}");
    }
    assert!(gw.asked().is_empty());

    // It gives way as soon as something else starts.
    let quiet = gw.hold.lock().unwrap();
    let (mut c, _rx) = idle(&gw, 300);
    assert!(c.read_ahead("a", || {}));
    c.poll_history(|| {});
    assert!(c.reader.ahead.is_under_way());
    c.list(false);
    c.poll_history(|| {});
    assert!(!c.reader.ahead.is_under_way());
    drop(quiet);
}

#[test]
fn chat_on_disk_is_not_read_ahead_and_one_read_ahead_is_kept_there() {
    let gw = Gateway::start(300);
    gw.tags.store(true, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("wings-ahead-{}", uuid::Uuid::new_v4()));
    for _ in 0..2 {
        let (mut c, _rx) = idle(&gw, 300);
        let chats = Arc::new(saved::SavedChats::new(dir.clone()));
        c.reader.saved = Some(Arc::clone(&chats));
        assert!(c.read_ahead("a", || {}));
        finish(&mut c);
        let account = c.connection.clone().unwrap();
        let place = chats.place(&account, "a").unwrap();
        for _ in 0..1_000 {
            if chats.load(&place).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(chats.load(&place).is_some());
    }
    assert_eq!(gw.asked().len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}
