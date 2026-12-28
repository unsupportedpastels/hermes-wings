use super::lifecycle::{MAX_REACTION_EPOCHS, ReactionEpochs};
use super::tests::{next_resume, online_client, pump_history, rest_page, spawn_history};
use super::*;
use crate::core::reactions::{ReactionAuthor, ReactionChip, ReactionScope, ReactionStore};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::mpsc,
    time::Duration,
};

fn spawn_raw_server(replies: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        for (status, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                let mut b = [0u8; 1];
                stream.read_exact(&mut b).unwrap();
                buf.push(b[0]);
            }
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });
    (url, handle)
}

fn resume_omitted(
    c: &mut Client,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    sid: &str,
    sub: &str,
    count: u64,
) {
    let (id, params) = next_resume(rx);
    assert_eq!(params["omit_messages"], true);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid,
            "stored_session_id": sid,
            "messages": [],
            "messages_omitted": true,
            "message_count": count,
            "subscription_id": sub,
            "running": false,
            "replay_epoch": "e1",
            "last_sequence": 1,
        })),
    });
    while rx.try_recv().is_ok() {}
}

#[test]
fn paged_tail_and_older_pages_emit_stored_reactions_and_skip_overlap_or_hidden() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-react";
    let tail = rest_page(
        sid,
        "default",
        json!([
            {
                "id": 10,
                "role": "user",
                "content": "hello",
                "display_metadata": {
                    "reactions": [{"emoji": "❤️", "author": "user", "at": 1.0}],
                    "unrelated": "dropped"
                }
            },
            {
                "row_id": 11,
                "role": "assistant",
                "content": "hi there",
                "display_metadata": json!({
                    "reactions": [
                        {"emoji": "👍", "author": "agent"},
                        {"emoji": " ", "author": "user"},
                        {"emoji": "❓", "author": "unknown"}
                    ]
                }).to_string()
            },
            {
                "id": 12,
                "role": "user",
                "content": "no chips",
                "display_metadata": {"reactions": []}
            },
            {
                "id": 13,
                "role": "user",
                "content": "hidden",
                "display_kind": "hidden",
                "display_metadata": {"reactions": [{"emoji": "😂", "author": "user"}]}
            },
            {
                "id": 14,
                "role": "user",
                "content": "model only",
                "display_metadata": {
                    "model_only": true,
                    "reactions": [{"emoji": "‼️", "author": "agent"}]
                }
            }
        ]),
        Some("cur-older"),
    );
    let older = rest_page(
        sid,
        "default",
        json!([
            {
                "id": 8,
                "role": "user",
                "content": "earlier",
                "display_metadata": {"reactions": [{"emoji": "😂", "author": "agent"}]}
            },
            {
                "id": 10,
                "role": "user",
                "content": "hello",
                "display_metadata": {"reactions": [{"emoji": "👎", "author": "user"}]}
            }
        ]),
        None,
    );
    let server = spawn_history(
        &mut c,
        vec![(200, tail.to_string()), (200, older.to_string())],
    );
    c.open_session(sid);
    resume_omitted(&mut c, &mut rx, sid, "sub-1", 5);
    assert!(c.reactions.take().1.is_empty());

    let (view, binding) = (c.view_id, c.binding);
    pump_history(&mut c);
    let tail_events = c.reactions.take().1;
    let (scope, rows) = c.reaction_rows(view).unwrap();
    assert_eq!(tail_events.len(), 2);
    assert_eq!(tail_events[0].scope, scope);
    assert_eq!(tail_events[0].row_id, 10);
    assert_eq!(tail_events[0].reactions[0].emoji, "❤️");
    assert_eq!(tail_events[0].reactions[0].author, ReactionAuthor::User);
    assert_eq!(tail_events[1].scope, scope);
    assert_eq!(tail_events[1].row_id, 11);
    assert_eq!(tail_events[1].reactions.len(), 1);
    assert_eq!(tail_events[1].reactions[0].emoji, "👍");
    assert_eq!(tail_events[1].reactions[0].author, ReactionAuthor::Agent);

    let mut store = ReactionStore::default();
    for ev in tail_events {
        store.apply_event(ev);
    }
    assert_eq!(
        store.chips(&scope, &rows[0]),
        vec![ReactionChip {
            emoji: "❤️".into(),
            mine: true
        }]
    );
    assert_eq!(
        store.chips(&scope, &rows[1]),
        vec![ReactionChip {
            emoji: "👍".into(),
            mine: false
        }]
    );
    assert!(store.chips(&scope, &rows[2]).is_empty());

    // Older page emits row 8 and does not overwrite/re-emit overlapping row 10.
    c.history_click(view, binding);
    pump_history(&mut c);
    let older_events = c.reactions.take().1;
    assert_eq!(older_events.len(), 1);
    assert_eq!(older_events[0].scope, scope);
    assert_eq!(older_events[0].row_id, 8);
    assert_eq!(older_events[0].reactions[0].emoji, "😂");
    for ev in older_events {
        store.apply_event(ev);
    }
    let (_, all_rows) = c.reaction_rows(view).unwrap();
    assert_eq!(
        store.chips(&scope, &all_rows[0]),
        vec![ReactionChip {
            emoji: "😂".into(),
            mine: false
        }]
    );
    assert_eq!(
        store.chips(&scope, &all_rows[1]),
        vec![ReactionChip {
            emoji: "❤️".into(),
            mine: true
        }]
    );
    server.join().unwrap();
}

#[test]
fn paged_reactions_scope_to_background_tab_and_parked_slot() {
    let (mut c, mut rx) = online_client("default");
    let bg_tail = rest_page(
        "s-bg",
        "default",
        json!([
            {"id": 21, "role": "user", "content": "bg", "display_metadata": {"reactions": [{"emoji": "❤️", "author": "user"}]}}
        ]),
        None,
    );
    let beta_tail = rest_page(
        "s-beta",
        "beta",
        json!([
            {"id": 99, "role": "assistant", "content": "beta", "display_metadata": {"reactions": [{"emoji": "👍", "author": "agent"}]}}
        ]),
        None,
    );
    let default_server = spawn_history(&mut c, vec![(200, bg_tail.to_string())]);
    let (beta_url, beta_server) = spawn_raw_server(vec![(200, beta_tail.to_string())]);

    // Start tail load on tab 0 ("s-bg"), then switch to a new foreground tab ("s-fg").
    c.open_session("s-bg");
    resume_omitted(&mut c, &mut rx, "s-bg", "sub-bg", 1);
    let bg_view = c.view_id;
    let (done_tx, done_rx) = mpsc::channel();
    c.poll_history(move || {
        let _ = done_tx.send(());
    });
    c.new_tab();
    c.chat.id = "s-fg".into();
    let fg_view = c.view_id;
    done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});

    let bg_scope = c.reaction_rows(bg_view).unwrap().0;
    let fg_scope = c.reaction_rows(fg_view).unwrap().0;
    assert_ne!(bg_scope, fg_scope);
    let evs = c.reactions.take().1;
    assert_eq!(evs.len(), 1);
    assert_eq!((&evs[0].scope, evs[0].row_id), (&bg_scope, 21));

    // Fork a "beta" tab on a distinct endpoint, park it behind "default", and complete its page.
    c.set_agents_for_test(vec!["default".into(), "beta".into()]);
    assert!(c.new_agent_tab("beta"));
    let beta_slot = c.slot;
    let mut beta_rx = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Fork { slot, commands } = cmd
            && slot == beta_slot
        {
            beta_rx = Some(commands);
        }
    }
    let mut beta_rx = beta_rx.expect("beta fork");
    assert!(c.redial_moved_profile("beta", beta_url, "synthetic-bearer".into(), true));
    // Two serialized dials ran (initial fork + redial), so consume both Connecting frames.
    for ev in [
        Event::Connecting(String::new()),
        Event::Connecting(String::new()),
        Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "gateway.ready",
                "payload": {"session_authority": true, "resumed_handshake": true}
            }),
        },
        Event::Connected,
    ] {
        c.event(Event::Agent {
            slot: beta_slot,
            event: Box::new(ev),
        });
    }
    assert_eq!(c.phase, Phase::Online);
    while beta_rx.try_recv().is_ok() {}
    c.open_session("s-beta");
    let beta_idx = c.selected;
    let beta_view = c.view_id;
    let (res_id, params) = next_resume(&mut beta_rx);
    assert_eq!(params["omit_messages"], true);
    c.event(Event::Agent {
        slot: beta_slot,
        event: Box::new(Event::Result {
            id: res_id,
            result: Ok(json!({
                "session_id": "s-beta",
                "stored_session_id": "s-beta",
                "messages": [],
                "messages_omitted": true,
                "message_count": 1,
                "subscription_id": "sub-beta",
                "running": false,
                "replay_epoch": "e1",
                "last_sequence": 1,
            })),
        }),
    });
    let expected_beta_scope = c.reaction_rows(beta_view).unwrap().0;
    c.select(0);
    assert_eq!(c.profile(), "default");
    pump_history(&mut c);

    let beta_evs = c.reactions.take().1;
    assert_eq!(beta_evs.len(), 1);
    assert_eq!(
        (&beta_evs[0].scope, beta_evs[0].row_id),
        (&expected_beta_scope, 99)
    );
    c.select(beta_idx);
    let (active_beta_scope, beta_rows) = c.reaction_rows(beta_view).unwrap();
    let mut store = ReactionStore::default();
    store.apply_event(beta_evs.into_iter().next().unwrap());
    assert_eq!(
        store.chips(&active_beta_scope, &beta_rows[0]),
        vec![ReactionChip {
            emoji: "👍".into(),
            mine: false
        }]
    );

    default_server.join().unwrap();
    beta_server.join().unwrap();
}

#[test]
fn rejected_stale_and_deferred_tail_pages_guard_reactions() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-guard";
    let foreign = rest_page(
        sid,
        "other",
        json!([{"id": 1, "role": "user", "content": "nope", "display_metadata": {"reactions": [{"emoji": "❤️", "author": "user"}]}}]),
        None,
    );
    let valid_tail = rest_page(
        sid,
        "default",
        json!([{"id": 2, "role": "user", "content": "ok"}]),
        Some("same-cur"),
    );
    let stuck_older = rest_page(
        sid,
        "default",
        json!([{"id": 1, "role": "user", "content": "old", "display_metadata": {"reactions": [{"emoji": "👎", "author": "user"}]}}]),
        Some("same-cur"),
    );
    let deferred_tail = rest_page(
        "s-mid",
        "default",
        json!([
            {"id": 5, "role": "user", "content": "prior", "display_metadata": {"reactions": [{"emoji": "❤️", "author": "user"}]}},
            {"id": 6, "role": "user", "content": "live ask"},
            {"id": 7, "role": "assistant", "content": "live reply", "display_metadata": {"reactions": [{"emoji": "👍", "author": "agent"}]}}
        ]),
        None,
    );
    let server = spawn_history(
        &mut c,
        vec![
            (200, foreign.to_string()),
            (200, valid_tail.to_string()),
            (200, stuck_older.to_string()),
            (200, deferred_tail.to_string()),
        ],
    );
    c.open_session(sid);
    resume_omitted(&mut c, &mut rx, sid, "sub-g", 1);
    let (view, binding) = (c.view_id, c.binding);

    // Wrong profile rejected -> zero reactions.
    pump_history(&mut c);
    assert!(c.history.error.is_some());
    assert!(c.reactions.take().1.is_empty());

    // Valid tail accepted (no reactions).
    c.history_click(view, binding);
    pump_history(&mut c);
    assert!(c.reactions.take().1.is_empty());

    // Non-advancing cursor rejected -> zero reactions.
    c.history_click(view, binding);
    pump_history(&mut c);
    assert_eq!(c.history.error, Some("History cursor did not advance"));
    assert!(c.reactions.take().1.is_empty());

    // Mid-turn deferred tail: emits committed prior row 5, withholds deferred trailing row 7.
    c.new_tab();
    c.open_session("s-mid");
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": "s-mid",
            "stored_session_id": "s-mid",
            "messages": [],
            "messages_omitted": true,
            "message_count": 3,
            "subscription_id": "sub-mid",
            "running": true,
            "replay_epoch": "e1",
            "last_sequence": 1,
            "pending": [{"status": "started", "text": "live ask", "admission_id": "adm-1"}]
        })),
    });
    while rx.try_recv().is_ok() {}
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.delta",
            "seq": 2,
            "session_id": "s-mid",
            "subscription_id": "sub-mid",
            "payload": {"text": "part"}
        }),
    });
    pump_history(&mut c);
    let mid_events = c.reactions.take().1;
    assert_eq!(mid_events.len(), 1);
    assert_eq!(mid_events[0].row_id, 5);

    server.join().unwrap();
}

#[test]
fn closed_tab_and_http_error_drop_paged_reactions() {
    let (mut c, mut rx) = online_client("default");
    let stale_tail = rest_page(
        "s-stale",
        "default",
        json!([{"id": 31, "role": "user", "content": "gone", "display_metadata": {"reactions": [{"emoji": "❤️", "author": "user"}]}}]),
        None,
    );
    let server = spawn_history(
        &mut c,
        vec![(200, stale_tail.to_string()), (403, json!({}).to_string())],
    );
    c.open_session("s-stale");
    resume_omitted(&mut c, &mut rx, "s-stale", "sub-s", 1);
    let (tx, done) = mpsc::channel();
    c.poll_history(move || {
        let _ = tx.send(());
    });
    let idx = c.selected;
    c.close(idx);
    done.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
    assert!(c.reactions.take().1.is_empty());

    c.open_session("s-denied");
    resume_omitted(&mut c, &mut rx, "s-denied", "sub-d", 1);
    pump_history(&mut c);
    assert_eq!(c.history.error, Some("History access denied"));
    assert!(c.reactions.take().1.is_empty());

    server.join().unwrap();
}

fn spawn_gated_first(
    c: &mut Client,
    replies: Vec<(u16, String)>,
) -> (
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
    std::thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    c.connection.as_mut().unwrap().url = format!("http://{}", listener.local_addr().unwrap());
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut gate = Some((arrived_tx, release_rx));
        for (status, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                let mut b = [0u8; 1];
                stream.read_exact(&mut b).unwrap();
                buf.push(b[0]);
            }
            if let Some((arrived, release)) = gate.take() {
                let _ = arrived.send(());
                release.recv_timeout(Duration::from_secs(15)).unwrap();
            }
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });
    (arrived_rx, release_tx, handle)
}

#[test]
fn inflight_history_page_drops_rows_updated_by_live_reaction_push() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-race";
    let other_sid = "s-race-other";
    let stale_tail = rest_page(
        sid,
        "default",
        json!([
            {
                "id": 10,
                "role": "user",
                "content": "hello",
                "display_metadata": {"reactions": [{"emoji": "❤️", "author": "user"}]}
            },
            {
                "id": 11,
                "role": "assistant",
                "content": "hi",
                "display_metadata": {"reactions": [{"emoji": "😂", "author": "agent"}]}
            }
        ]),
        None,
    );
    let fresh_tail = rest_page(
        sid,
        "default",
        json!([
            {
                "id": 10,
                "role": "user",
                "content": "hello",
                "display_metadata": {"reactions": [
                    {"emoji": "❤️", "author": "user"},
                    {"emoji": "‼️", "author": "agent"}
                ]}
            },
            {
                "id": 11,
                "role": "assistant",
                "content": "hi"
            }
        ]),
        None,
    );
    let (arrived_rx, release_tx, server) = spawn_gated_first(
        &mut c,
        vec![(200, stale_tail.to_string()), (200, fresh_tail.to_string())],
    );
    c.open_session(sid);
    resume_omitted(&mut c, &mut rx, sid, "sub-race", 2);
    let race_idx = c.selected;
    let race_view = c.view_id;
    let race_scope = c.reaction_rows(race_view).unwrap().0;

    // Sibling session on the same socket verifies live epochs are scoped per session.
    c.new_tab();
    c.chat.id = other_sid.into();
    c.chat.stored = other_sid.into();
    assert_ne!(race_scope, c.reaction_rows(c.view_id).unwrap().0);
    c.select(race_idx);

    let (done_tx, done_rx) = mpsc::channel();
    c.poll_history(move || {
        let _ = done_tx.send(());
    });
    arrived_rx.recv_timeout(Duration::from_secs(15)).unwrap();

    note_live_reaction_events(&[]);

    // Simulate the `events.rs` reaction hook while the tail GET is in flight.
    let live_row10 = json!({
        "type": "message.reaction",
        "session_id": sid,
        "payload": {
            "row_id": 10,
            "role": "user",
            "reactions": [
                {"emoji": "❤️", "author": "user"},
                {"emoji": "👍", "author": "agent"}
            ]
        }
    });
    let re = c.reaction_event("event", &live_row10);
    assert!(re.is_some());
    note_live_reaction_events(re.as_slice());
    c.reactions.extend(re);

    let other_row11 = json!({
        "type": "message.reaction",
        "session_id": other_sid,
        "payload": {
            "row_id": 11,
            "role": "assistant",
            "reactions": [{"emoji": "👎", "author": "agent"}]
        }
    });
    let other_re = c.reaction_event("event", &other_row11);
    assert!(other_re.is_some());
    note_live_reaction_events(other_re.as_slice());
    c.reactions.extend(other_re);

    // Drain the inbox before the GET finishes (as a render would).
    let mut store = ReactionStore::default();
    let drained = c.reactions.take().1;
    assert_eq!(drained.len(), 2);
    for ev in drained {
        store.apply_event(ev);
    }

    release_tx.send(()).unwrap();
    done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
    let tail_events = c.reactions.take().1;
    assert_eq!(tail_events.len(), 1);
    assert_eq!(
        (&tail_events[0].scope, tail_events[0].row_id),
        (&race_scope, 11)
    );
    assert_eq!(tail_events[0].reactions[0].emoji, "😂");
    for ev in tail_events {
        store.apply_event(ev);
    }
    let (_, rows) = c.reaction_rows(race_view).unwrap();
    assert_eq!(
        store.chips(&race_scope, &rows[0]),
        vec![
            ReactionChip {
                emoji: "❤️".into(),
                mine: true,
            },
            ReactionChip {
                emoji: "👍".into(),
                mine: false,
            },
        ]
    );
    assert_eq!(
        store.chips(&race_scope, &rows[1]),
        vec![ReactionChip {
            emoji: "😂".into(),
            mine: false,
        }]
    );

    // A later fetch started after the live push still emits row 10.
    c.history.prefix = c.chat.rows.len();
    c.history.request(Kind::Tail);
    pump_history(&mut c);
    let fresh_events = c.reactions.take().1;
    assert_eq!(fresh_events.len(), 1);
    assert_eq!(
        (&fresh_events[0].scope, fresh_events[0].row_id),
        (&race_scope, 10)
    );
    assert_eq!(fresh_events[0].reactions.len(), 2);
    assert_eq!(fresh_events[0].reactions[1].emoji, "‼️");
    server.join().unwrap();
}

#[test]
fn reaction_epochs_caps_entries_and_raises_floor_on_eviction() {
    let mut epochs = ReactionEpochs::default();
    let scope = ReactionScope::default();
    let before = epochs.epoch;
    epochs.bump((scope.clone(), 1));
    let first = epochs.epoch;
    assert!(first > before);
    for id in 2..=(MAX_REACTION_EPOCHS as u64) {
        epochs.bump((scope.clone(), id));
    }
    assert_eq!(
        (epochs.by_row.len(), epochs.floor),
        (MAX_REACTION_EPOCHS, 0)
    );
    // Updating an existing entry at capacity refreshes its epoch without evicting.
    epochs.bump((scope.clone(), 2));
    assert_eq!(
        (epochs.by_row.len(), epochs.floor),
        (MAX_REACTION_EPOCHS, 0)
    );
    // Inserting past capacity evicts row 1 and raises the monotonic floor.
    epochs.bump((scope.clone(), MAX_REACTION_EPOCHS as u64 + 1));
    assert_eq!(epochs.by_row.len(), MAX_REACTION_EPOCHS);
    assert!(!epochs.by_row.contains_key(&(scope.clone(), 1)));
    assert_eq!(epochs.floor, first);
    assert!(epochs.get(&scope, 1) > before);
    let after = epochs.epoch;
    assert!(epochs.get(&scope, 999_999) <= after);
    // The next eviction drops row 3 (row 2 was refreshed) and advances the floor again.
    epochs.bump((scope.clone(), MAX_REACTION_EPOCHS as u64 + 2));
    assert!(!epochs.by_row.contains_key(&(scope.clone(), 3)));
    assert!(epochs.floor > first);
}

#[test]
fn retain_history_guards_empty_tabs_and_oob_cursors() {
    let v = json!({"messages_omitted": true, "message_count": 1});
    for (keep, sel, route) in Client::oob_tab_cases() {
        let mut c = Client::new(tokio::sync::mpsc::unbounded_channel().0);
        c.tabs.truncate(keep);
        (c.selected, c.routing) = (sel, route);
        let mut next = Chat::default();
        next.begin("hi".into(), "sub".into());
        c.retain_history(&mut next, &v);
        assert!(c.profile_switch.pending_sync.is_none() && next.rows.len() == 1);
        assert!(c.tabs.first().is_none_or(|t| !t.history.expected));
    }
}
