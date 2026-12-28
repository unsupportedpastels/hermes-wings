use super::PageOutcome;
use crate::api::{Command, Connection, Event};
use crate::core::Client;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn row(n: usize) -> Value {
    json!({"id": format!("c{n:03}"), "title": format!("Chat {n}"), "message_count": 2,
        "source": "desktop", "last_active": 10_000.0 - n as f64})
}

fn rows(from: usize, to: usize) -> Vec<Value> {
    (from..to).map(row).collect()
}

fn online() -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "synthetic".into(),
        profile: "qa".into(),
        oauth: false,
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    (c, rx)
}

/// Answers every waiting `session.list` with `stored` as the first page.
fn answer_list(c: &mut Client, rx: &mut UnboundedReceiver<Command>, stored: &[Value]) {
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            continue;
        };
        if method == "session.list" {
            let page = if params["scope"] == "stored" {
                stored
            } else {
                &[]
            };
            let result = Ok(json!({"sessions": page}));
            c.event(Event::Result { id, result });
        }
    }
}

fn ids(c: &Client) -> Vec<&str> {
    c.sessions.iter().map(|s| s.id.as_str()).collect()
}

#[test]
fn a_page_adds_only_new_chats_and_says_whether_it_joins_the_list() {
    let (mut c, mut rx) = online();
    answer_list(&mut c, &mut rx, &rows(0, 5));
    let out = c.apply_session_page(&rows(4, 9));
    assert_eq!((out.added, out.joined), (4, true));
    assert_eq!((c.sessions.len(), c.paged_sessions()), (9, 4));
    assert!(
        !c.apply_session_page(&rows(20, 22)).joined,
        "a gap must be reported"
    );
    // The same page again changes nothing.
    let again = c.apply_session_page(&rows(4, 9));
    assert_eq!(
        again,
        PageOutcome {
            joined: true,
            ..PageOutcome::default()
        }
    );
}

#[test]
fn a_refresh_of_the_first_page_keeps_older_chats_and_drops_deleted_ones() {
    let (mut c, mut rx) = online();
    answer_list(&mut c, &mut rx, &rows(0, 5));
    c.apply_session_page(&rows(4, 9));
    // c001 was deleted elsewhere, and three new chats pushed c003 and c004 off page one.
    c.list(false);
    let mut fresh: Vec<Value> = (0..3)
        .map(|n| {
            json!({"id": format!("new{n}"), "title": "New", "message_count": 1,
                "source": "desktop", "last_active": 20_000.0 - f64::from(n)})
        })
        .collect();
    fresh.extend([row(0), row(2)]);
    answer_list(&mut c, &mut rx, &fresh);
    assert_eq!(
        ids(&c),
        [
            "new0", "new1", "new2", "c000", "c002", "c003", "c004", "c005", "c006", "c007", "c008"
        ]
    );
}

#[test]
fn without_older_pages_a_refresh_replaces_the_list() {
    let (mut c, mut rx) = online();
    answer_list(&mut c, &mut rx, &rows(0, 5));
    c.list(false);
    answer_list(&mut c, &mut rx, &rows(0, 2));
    assert_eq!(ids(&c), ["c000", "c001"]);
}

#[test]
fn a_page_read_again_removes_deleted_chats_and_renames() {
    let (mut c, mut rx) = online();
    answer_list(&mut c, &mut rx, &rows(0, 3));
    c.apply_session_page(&rows(2, 8));
    let mut page = rows(2, 8);
    page.remove(3);
    page[1]["title"] = json!("Renamed elsewhere");
    let out = c.apply_session_page(&page);
    assert_eq!((out.added, out.removed, out.updated), (0, 1, 1));
    assert!(!c.has_session("c005"));
    let renamed = c.sessions.iter().find(|s| s.id == "c003").unwrap();
    assert_eq!(renamed.title, "Renamed elsewhere");
}

#[test]
fn hidden_archived_and_internal_rows_stay_out_and_the_tail_can_be_dropped() {
    let (mut c, mut rx) = online();
    answer_list(&mut c, &mut rx, &rows(0, 2));
    let mut page = rows(1, 6);
    page[1]["archived"] = json!(1);
    page[2]["hidden"] = json!(true);
    page[3]["source"] = json!("kanban");
    assert_eq!(c.apply_session_page(&page).added, 1);
    assert_eq!(ids(&c), ["c000", "c001", "c005"]);
    assert_eq!(c.drop_paged_after(2), 1);
    assert_eq!(ids(&c), ["c000", "c001"]);
}

#[test]
fn a_patched_older_chat_stays_through_a_refresh() {
    let (mut c, mut rx) = online();
    answer_list(&mut c, &mut rx, &rows(0, 2));
    c.apply_session_page(&rows(1, 4));
    let mut changed = row(3);
    changed["title"] = json!("Patched");
    changed["profile"] = json!("qa");
    c.apply_session_row_patch("qa", &changed);
    c.list(false);
    answer_list(&mut c, &mut rx, &rows(0, 2));
    let kept = c.sessions.iter().find(|s| s.id == "c003").unwrap();
    assert_eq!(kept.title, "Patched");
}
