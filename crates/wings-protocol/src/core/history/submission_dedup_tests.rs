use super::*;

fn online_attached(
    sid: &str,
    busy: bool,
) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.binding = 10;
    c.next_id = 10;
    c.chat.id = sid.into();
    c.chat.stored = sid.into();
    c.chat.busy = busy;
    c.chat.generation = 1;
    c.chat.epoch = "ep-1".into();
    c.chat.subscription = "sub-1".into();
    c.busy_input_mode = Some(queue::BusyInputMode::Steer);
    (c, rx)
}

fn page_from(messages: Value, has_older: bool) -> Page {
    let conn = crate::api::Connection {
        url: "https://gateway.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    };
    let returned = messages.as_array().map_or(0, Vec::len);
    let mut pagination = json!({
        "order": "latest",
        "limit": 120,
        "returned": returned,
        "has_more": has_older,
    });
    if has_older {
        pagination["next_cursor"] = json!("cur-1");
    }
    let body = json!({
        "session_id": "s1",
        "profile": "default",
        "messages": messages,
        "pagination": pagination,
    });
    let bytes = serde_json::to_vec(&body).unwrap();
    page::parse(&conn, "s1", &[], &Kind::Tail, 120, Vec::new(), &bytes).expect("parse page")
}

fn steer_rpc(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> (u64, String) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && (method == "session.steer" || method == "session.redirect")
        {
            return (id, method);
        }
    }
    panic!("expected session.steer or session.redirect RPC");
}

#[test]
fn mid_turn_steer_dedupes_by_submission_id_and_keeps_btw_below() {
    let (mut c, mut rx) = online_attached("s1", false);
    c.chat.begin("start".into(), "sub-0".into());
    let tool_idx = c.chat.push("tool", "ls".into());
    c.chat.rows[tool_idx].call = Some(("terminal".into(), "call-1".into()));
    c.history.prefix = 0;

    c.draft = "wait".into();
    c.send();
    let (rpc_id, method) = steer_rpc(&mut rx);
    assert_eq!(method, "session.steer");
    c.event(Event::Result {
        id: rpc_id,
        result: Ok(json!({"status": "queued", "submission_id": "sub-steer-1"})),
    });

    // Narration saved later, then a /btw answer and newer unsaved narration below the steer.
    c.chat.push("assistant", "saved note".into());
    c.chat.push("system", "[btw \"why?\"]\nbecause".into());
    c.chat.push("assistant", "still thinking".into());

    let page = page_from(
        json!([
            {"row_id": 10, "role": "user", "content": "start", "display_metadata": {"submission_id": "sub-0"}},
            {"row_id": 11, "role": "assistant", "content": "", "tool_calls": [{"id": "call-1", "type": "function", "function": {"name": "terminal", "arguments": "{}"}}]},
            {"row_id": 12, "role": "tool", "tool_call_id": "call-1", "name": "terminal", "content": "ok"},
            {"row_id": 13, "role": "user", "content": "wait", "display_metadata": {"submission_id": "sub-steer-1"}},
            {"row_id": 14, "role": "assistant", "content": "saved note"}
        ]),
        false,
    );
    // Avoid the streaming deferral branch by keeping `stream` None.
    assert!(c.apply_page(&Kind::Tail, page).is_ok());

    let waits: Vec<_> = c
        .chat
        .rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.role == "user" && r.text == "wait")
        .collect();
    assert_eq!(waits.len(), 1, "mid-turn steer must appear exactly once");
    assert_eq!(waits[0].1.durable, Some(13));

    let btw_pos = c
        .chat
        .rows
        .iter()
        .position(|r| r.role == "system" && r.text.contains("[btw"))
        .expect("/btw answer must be preserved");
    let live_pos = c
        .chat
        .rows
        .iter()
        .position(|r| r.role == "assistant" && r.text == "still thinking")
        .expect("unsaved narration must be preserved");
    assert!(
        btw_pos > waits[0].0,
        "/btw must stay below the mid-turn steer"
    );
    assert!(
        live_pos > btw_pos,
        "newer unsaved narration must stay below /btw"
    );
}

#[test]
fn two_equal_mid_turn_messages_keep_second_until_stored_and_handle_receipt_race() {
    let (mut c, mut rx) = online_attached("s1", true);
    let prior = c.chat.push("assistant", "prior".into());
    c.chat.rows[prior].durable = Some(5);
    c.history.prefix = 1;

    c.draft = "ping".into();
    c.send();
    let (id1, _) = steer_rpc(&mut rx);
    c.draft = "ping".into();
    c.send();
    let (id2, _) = steer_rpc(&mut rx);

    // First steer ack arrives before refresh; second arrives AFTER a refresh that already holds it.
    c.event(Event::Result {
        id: id1,
        result: Ok(json!({"status": "queued", "submission_id": "sub-a"})),
    });

    let first = page_from(
        json!([
            {"row_id": 5, "role": "assistant", "content": "prior"},
            {"row_id": 6, "role": "user", "content": "ping", "display_metadata": {"submission_id": "sub-a"}}
        ]),
        false,
    );
    assert!(c.apply_page(&Kind::Tail, first).is_ok());
    let pings: Vec<_> = c
        .chat
        .rows
        .iter()
        .filter(|r| r.role == "user" && r.text == "ping")
        .map(|r| r.durable)
        .collect();
    assert_eq!(pings, vec![Some(6), None], "second equal ping must stay");
    c.history.prefix = 2;

    let second = page_from(
        json!([
            {"row_id": 5, "role": "assistant", "content": "prior"},
            {"row_id": 6, "role": "user", "content": "ping", "display_metadata": {"submission_id": "sub-a"}},
            {"row_id": 7, "role": "user", "content": "ping", "display_metadata": {"submission_id": "sub-b"}}
        ]),
        false,
    );
    assert!(c.apply_page(&Kind::Tail, second).is_ok());
    // Receipt for sub-b arrives after the page already stored row 7.
    c.event(Event::Result {
        id: id2,
        result: Ok(json!({"status": "queued", "submission_id": "sub-b"})),
    });
    let pings: Vec<_> = c
        .chat
        .rows
        .iter()
        .filter(|r| r.role == "user" && r.text == "ping")
        .map(|r| r.durable)
        .collect();
    assert_eq!(
        pings,
        vec![Some(6), Some(7)],
        "receipt arriving after refresh must drop the unstored twin"
    );
}

#[test]
fn mid_turn_steer_dedupes_on_older_page_graft_and_goal_turn_reload() {
    let (mut c, mut rx) = online_attached("s1", true);
    let r1 = c.chat.push("user", "first".into());
    c.chat.rows[r1].durable = Some(10);
    let r2 = c.chat.push("assistant", "reply".into());
    c.chat.rows[r2].durable = Some(11);
    c.history.prefix = 2;

    // Interrupt/redirect also binds submission_id.
    c.busy_input_mode = Some(queue::BusyInputMode::Interrupt);
    c.draft = "change plan".into();
    c.send();
    let (id, method) = steer_rpc(&mut rx);
    assert_eq!(method, "session.redirect");
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "redirected", "submission_id": "sub-r1"})),
    });
    c.chat.push("system", "[btw]\nquick note".into());

    // Simulate reload during a goal turn (no active_user) via retain_live_rows.
    let mut next = Chat::default();
    next.id = "s1".into();
    next.stored = "s1".into();
    next.busy = true;
    next.generation = 1;
    next.epoch = "ep-1".into();
    let old = std::mem::take(&mut c.chat.rows);
    c.history.prefix = merge::retain_live_rows(&c.chat, &mut next, old);
    c.chat = next;
    assert_eq!(c.history.prefix, 2, "durable prefix stays at 2");

    // Tail page arrives holding stored redirect row 12.
    let tail = page_from(
        json!([
            {"row_id": 11, "role": "assistant", "content": "reply"},
            {"row_id": 12, "role": "user", "content": "change plan", "display_metadata": {"submission_id": "sub-r1"}}
        ]),
        false,
    );
    assert!(c.apply_page(&Kind::Tail, tail).is_ok());
    let changes: Vec<_> = c
        .chat
        .rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.role == "user" && r.text == "change plan")
        .collect();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].1.durable, Some(12));
    let btw = c
        .chat
        .rows
        .iter()
        .position(|r| r.text.contains("[btw]"))
        .expect("/btw preserved across goal-turn reload");
    assert!(btw > changes[0].0);

    // Older page retires a matching unstored optimistic user row while keeping a different one.
    let mut c2 = online_attached("s1", false).0;
    let a = c2.chat.push("assistant", "newer".into());
    c2.chat.rows[a].durable = Some(200);
    let o1 = c2.chat.push("user", "ping".into());
    c2.chat.rows[o1].bind_submission_id("sub-old");
    let o2 = c2.chat.push("user", "ping".into());
    c2.chat.rows[o2].bind_submission_id("sub-other");
    c2.history.ids.insert(200);
    c2.history.prefix = 1;
    let older = page_from(
        json!([
            {"row_id": 50, "role": "user", "content": "ping", "display_metadata": {"submission_id": "sub-old"}}
        ]),
        false,
    );
    assert!(c2.apply_page(&Kind::Older("c0".into()), older).is_ok());
    let pings: Vec<_> = c2
        .chat
        .rows
        .iter()
        .filter(|r| r.role == "user" && r.text == "ping")
        .map(|r| (r.durable, r.submission_ids.clone()))
        .collect();
    assert_eq!(
        pings,
        vec![
            (Some(50), vec!["sub-old".to_owned()]),
            (None, vec!["sub-other".to_owned()]),
        ]
    );
}
