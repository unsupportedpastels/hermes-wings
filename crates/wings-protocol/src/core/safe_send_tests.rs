//! Sequences from the safety audit: nothing the user wrote may get lost or be sent twice.
use super::*;
use crate::core::queue::delivery::DELIVERY_UNCONFIRMED_ERROR;
use crate::core::queue::{BusyInputMode, QueuedPrompt};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn dropped() -> String {
    "Gateway network connection interrupted".into()
}

fn talk() -> Value {
    json!([
        {"role": "user", "text": "First", "row_id": 10},
        {"role": "assistant", "text": "Reply", "row_id": 11},
        {"role": "user", "text": "Second", "row_id": 12},
        {"role": "assistant", "text": "Answer", "row_id": 13},
    ])
}

fn snapshot(messages: Value) -> Value {
    json!({"session_id": "s1", "stored_session_id": "s1", "subscription_id": "sub",
        "execution_generation": 2, "messages": messages})
}

/// A chat on a line that is up.
fn online(messages: Value) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "wss://example.test/api/ws".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    c.install_snapshot(&snapshot(messages), false);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

/// The one request with `method` that went out last.
fn call(rx: &mut Rx, method: &str) -> (u64, Value) {
    let all = rpcs(rx);
    let found = all.into_iter().rfind(|(_, m, _)| m == method);
    let (id, _, params) = found.unwrap_or_else(|| panic!("no {method}"));
    (id, params)
}

fn answer(c: &mut Client, id: u64, result: Result<Value, &str>) {
    let result = result.map_err(str::to_owned);
    c.event(Event::Result { id, result });
}

/// Every place of the tab in front where the user finds `text`.
fn places(c: &Client, text: &str) -> usize {
    usize::from(c.draft == text)
        + c.failed_submissions()
            .iter()
            .filter(|f| f.text == text)
            .count()
        + c.queue.entries.iter().filter(|e| e.text == text).count()
        + c.chat.rows.iter().filter(|r| r.text == text).count()
}

/// The line is back, the chat was read again, and "Hello" goes out. Returns the id it carries.
fn back_and_send(c: &mut Client, rx: &mut Rx, running: bool) -> Option<Value> {
    c.reconnect();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let (id, _) = call(rx, "session.resume");
    let mut v = snapshot(talk());
    v["running"] = json!(running);
    if running {
        v["busy_input_mode"] = json!("interrupt");
    }
    answer(c, id, Ok(v));
    c.queue.failed_submissions.clear();
    if let Some(sent) = rpcs(rx)
        .into_iter()
        .find(|(_, m, _)| m == "prompt.submit")
        .map(|(_, _, p)| p)
    {
        assert_eq!(sent["text"], "Hello");
        return sent.get("submission_id").cloned();
    }
    c.draft = "Hello".into();
    assert!(c.send_checked());
    if running {
        // Restored busy retries queue under their retained submission_id instead of emitting an
        // un-deduplicated `session.redirect`.
        assert!(rpcs(rx).iter().all(|(_, m, _)| m != "session.redirect"));
        assert_eq!(c.queue.entries.len(), 1);
        return Some(json!(c.queue.entries[0].id));
    }
    let sent = rpcs(rx)
        .into_iter()
        .find(|(_, m, _)| m == "prompt.submit")
        .expect("prompt.submit")
        .2;
    assert_eq!(sent["text"], "Hello");
    sent.get("submission_id").cloned()
}

#[test]
fn a_message_that_was_also_added_to_a_running_answer_keeps_its_id() {
    let (mut c, mut rx) = online(talk());
    c.busy_input_mode = Some(BusyInputMode::Interrupt);
    c.draft = "Hello".into();
    assert!(c.send_checked());
    let (_, first) = call(&mut rx, "prompt.submit");
    c.event(Event::Disconnected(dropped()));
    // An answer runs now: the restored retry queues under its retained submission_id.
    assert_eq!(
        back_and_send(&mut c, &mut rx, true).as_ref(),
        Some(&first["submission_id"])
    );
    c.event(Event::Disconnected(dropped()));
    for _ in 0..3 {
        let again = back_and_send(&mut c, &mut rx, false);
        assert_eq!(again.as_ref(), Some(&first["submission_id"]));
        c.event(Event::Disconnected(dropped()));
    }
}

#[test]
fn a_refused_edit_stays_next_to_the_words_in_the_box() {
    let (mut c, mut rx) = online(talk());
    c.draft = "half a message".into();
    c.edit_message(c.view_id, 2, "Second, edited".into(), false);
    let (id, _) = call(&mut rx, "session.mutate");
    answer(&mut c, id, Err("revision_conflict"));
    assert_eq!(c.draft, "half a message");
    assert_eq!(places(&c, "Second, edited"), 1);
}

#[test]
fn an_edit_survives_a_dropped_line_at_every_step() {
    for (busy, method) in [(true, "session.interrupt"), (false, "session.mutate")] {
        for typed in ["", "half a message"] {
            let (mut c, mut rx) = online(talk());
            c.chat.busy = busy;
            c.draft = typed.into();
            c.edit_message(c.view_id, 2, "Second, edited".into(), false);
            call(&mut rx, method);
            c.lost(dropped());
            assert_eq!(places(&c, "Second, edited"), 1, "{method} with {typed:?}");
            assert_eq!(places(&c, "half a message"), usize::from(!typed.is_empty()));
            assert_eq!(c.chat.rows.len(), 4);
            // The old messages are back until the gateway says what is there.
            assert_eq!((places(&c, "Second"), places(&c, "Answer")), (1, 1));
            assert!(!c.chat.busy || busy);
        }
    }
}

#[test]
fn an_edit_survives_a_chat_that_is_read_again() {
    let (mut c, mut rx) = online(talk());
    c.edit_message(c.view_id, 2, "Second, edited".into(), false);
    let (id, _) = call(&mut rx, "session.mutate");
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "session.replay_gap", "session_id": "s1"}),
    });
    c.install_snapshot(&snapshot(talk()), false);
    assert_eq!(places(&c, "Second, edited"), 1);
    // The late answer changes nothing.
    answer(
        &mut c,
        id,
        Ok(json!({"session_id": "s1", "operation": "rewind"})),
    );
    assert_eq!(places(&c, "Second, edited"), 1);
}

#[test]
fn an_edit_is_kept_when_the_answer_no_longer_fits_the_chat() {
    let (mut c, mut rx) = online(talk());
    c.edit_message(c.view_id, 2, "Second, edited".into(), false);
    let (id, _) = call(&mut rx, "session.mutate");
    c.binding += 1;
    answer(
        &mut c,
        id,
        Ok(json!({"session_id": "s1", "operation": "rewind"})),
    );
    c.install_snapshot(&snapshot(talk()), false);
    assert_eq!(places(&c, "Second, edited"), 1);
}

#[test]
fn an_edit_that_cannot_start_goes_back_to_the_box() {
    let (mut c, mut rx) = online(talk());
    c.edit_message(c.view_id, 2, "Second, edited".into(), false);
    call(&mut rx, "session.mutate");
    c.edit_message(c.view_id, 0, "First, edited".into(), false);
    assert!(rpcs(&mut rx).is_empty());
    assert_eq!(places(&c, "First, edited"), 1);
}

#[test]
fn a_prompt_run_again_is_not_lost_when_the_chat_was_cut() {
    let (mut c, mut rx) = online(talk());
    c.regenerate_turn(c.view_id, 3, false);
    call(&mut rx, "session.mutate");
    c.lost(dropped());
    c.reconnected();
    // The gateway did cut the chat: the prompt is only in the box.
    let cut = json!([{"role": "user", "text": "First", "row_id": 10},
        {"role": "assistant", "text": "Reply", "row_id": 11}]);
    c.install_snapshot(&snapshot(cut), false);
    assert_eq!(places(&c, "Second"), 1, "draft {:?}", c.draft);

    // It did not: the chat still has the prompt, and no copy waits in the box.
    let (mut c, mut rx) = online(talk());
    c.regenerate_turn(c.view_id, 3, false);
    call(&mut rx, "session.mutate");
    c.lost(dropped());
    c.reconnected();
    c.install_snapshot(&snapshot(talk()), false);
    assert_eq!(places(&c, "Second"), 1, "draft {:?}", c.draft);
}

#[test]
fn a_send_survives_a_chat_the_gateway_lets_go() {
    let (mut c, mut rx) = online(talk());
    c.draft = "hello".into();
    assert!(c.send_checked());
    let (id, first) = call(&mut rx, "prompt.submit");
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "session.reclaimed", "session_id": "s1"}),
    });
    answer(&mut c, id, Err("session not found"));
    assert_eq!(places(&c, "hello"), 1);
    // Sent again after reopening, it has the same id.
    c.retry = false;
    c.install_snapshot(&snapshot(talk()), false);
    rpcs(&mut rx);
    c.pending.clear();
    assert_eq!(c.draft, "hello");
    assert!(c.send_checked());
    let (_, again) = call(&mut rx, "prompt.submit");
    assert_eq!(first["submission_id"], again["submission_id"]);
}

#[test]
fn an_edit_survives_a_chat_the_gateway_lets_go() {
    let (mut c, mut rx) = online(talk());
    c.edit_message(c.view_id, 2, "Second, edited".into(), false);
    call(&mut rx, "session.mutate");
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "session.reclaimed", "session_id": "s1"}),
    });
    c.install_snapshot(&snapshot(talk()), false);
    assert_eq!(places(&c, "Second, edited"), 1);
}

#[test]
fn a_returned_message_keeps_its_id_when_its_tab_is_closed() {
    let (mut c, mut rx) = online(talk());
    c.draft = "hello".into();
    assert!(c.send_checked());
    let (id, first) = call(&mut rx, "prompt.submit");
    answer(
        &mut c,
        id,
        Err("Gateway request timed out; outcome unknown"),
    );
    c.install_snapshot(&snapshot(talk()), false);
    c.pending.clear();
    c.close(0);
    assert!(c.draft.is_empty());
    c.reopen();
    assert_eq!((c.draft.as_str(), c.tabs.len()), ("hello", 1));
    c.pending.clear();
    c.install_snapshot(&snapshot(talk()), false);
    rpcs(&mut rx);
    c.pending.clear();
    assert!(c.send_checked());
    let (_, again) = call(&mut rx, "prompt.submit");
    assert_eq!(first["submission_id"], again["submission_id"]);
}

#[test]
fn a_reopened_tab_drops_the_copy_the_chat_already_has() {
    let (mut c, mut rx) = online(talk());
    c.draft = "hello".into();
    assert!(c.send_checked());
    let (id, sent) = call(&mut rx, "prompt.submit");
    answer(
        &mut c,
        id,
        Err("Gateway request timed out; outcome unknown"),
    );
    c.install_snapshot(&snapshot(talk()), false);
    c.pending.clear();
    c.close(0);
    c.reopen();
    c.pending.clear();
    let mut messages = talk();
    messages
        .as_array_mut()
        .unwrap()
        .push(json!({"role": "user", "content": "hello",
        "row_id": 14, "display_metadata": {"submission_id": sent["submission_id"]}}));
    c.install_snapshot(&snapshot(messages), false);
    assert!(c.draft.is_empty(), "{}", c.draft);
}

#[test]
fn waiting_messages_survive_a_closed_tab_and_do_not_leave_by_themselves() {
    let (mut c, mut rx) = online(talk());
    c.queue.entries.push(QueuedPrompt {
        id: "q1".into(),
        text: "later".into(),
        ..Default::default()
    });
    c.queue.parked = true;
    c.close(0);
    c.reopen();
    c.pending.clear();
    c.install_snapshot(&snapshot(talk()), false);
    assert_eq!(places(&c, "later"), 1);
    let sent = rpcs(&mut rx);
    assert!(!sent.iter().any(|(_, m, _)| m == "prompt.submit"));
}

#[test]
fn an_unconfirmed_message_says_so_after_every_kind_of_loss() {
    let (mut c, mut rx) = online(talk());
    c.draft = "hello".into();
    assert!(c.send_checked());
    call(&mut rx, "prompt.submit");
    c.lost(dropped());
    assert_eq!(c.error, DELIVERY_UNCONFIRMED_ERROR);
    assert_eq!(places(&c, "hello"), 1);
}

fn picture(name: &str) -> Attachment {
    Attachment::Bytes {
        name: name.into(),
        data: b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0".to_vec(),
    }
}

/// How many pictures lie next to `text` in the message box, or in what came back beside it.
fn pictures(c: &Client, text: &str) -> usize {
    if c.draft == text {
        return c.files.items().len();
    }
    let back = c.failed_submissions().iter().find(|f| f.text == text);
    back.map_or(0, |f| f.attachments.len())
}

fn uploaded(c: &mut Client, rx: &mut Rx) {
    let (id, _) = call(rx, "image.attach_bytes");
    let done = json!({"attached": true, "path": "/cache/a.png", "mime": "image/png"});
    answer(c, id, Ok(done));
}

#[test]
fn an_edit_with_a_picture_comes_back_with_it_from_every_step() {
    let edit = "Second, edited";
    for typed in ["", "half a message"] {
        for step in ["upload", "cut", "send"] {
            let (mut c, mut rx) = online(talk());
            c.draft = typed.into();
            assert!(c.resend_prompt(c.view_id, 2, edit.into(), vec![picture("a.png")], true));
            if step != "upload" {
                uploaded(&mut c, &mut rx);
            }
            if step == "send" {
                let (id, _) = call(&mut rx, "session.mutate");
                answer(&mut c, id, Ok(json!({"operation": "rewind"})));
                call(&mut rx, "prompt.submit");
            }
            c.lost(dropped());
            assert_eq!(places(&c, edit), 1, "{step} with {typed:?}");
            assert_eq!(pictures(&c, edit), 1, "{step} with {typed:?}");
            assert_eq!(places(&c, "half a message"), usize::from(!typed.is_empty()));
        }
    }
}

#[test]
fn an_edit_with_a_picture_that_plugins_stop_comes_back_with_it() {
    let (mut c, mut rx) = online(talk());
    c.set_send_gate(send_gate::SendGate::Ask);
    let edit = "Second, edited";
    assert!(c.resend_prompt(c.view_id, 2, edit.into(), vec![picture("a.png")], true));
    uploaded(&mut c, &mut rx);
    let asked = c.take_asks().remove(0);
    c.answer_ask(asked.seq, send_gate::Answer::Cancel);
    assert!(rpcs(&mut rx).iter().all(|r| r.1 != "session.mutate"));
    assert_eq!((places(&c, edit), pictures(&c, edit)), (1, 1));
}

/// Runs `command` up to its cut, whose answer never comes.
fn cut_without_answer(command: &str) -> (Client, Rx) {
    let (mut c, mut rx) = online(talk());
    c.reader.modern = true;
    assert!(c.execute_slash(command.into()));
    let (id, _) = call(&mut rx, "session.resume");
    answer(&mut c, id, Ok(json!({"revision": 3, "messages": talk()})));
    call(&mut rx, "session.mutate");
    c.lost(dropped());
    c.reconnected();
    c.reader.modern = true;
    (c, rx)
}

#[test]
fn undo_and_retry_keep_the_words_of_a_cut_without_an_answer() {
    let cut = json!([{"role": "user", "text": "First", "row_id": 10},
        {"role": "assistant", "text": "Reply", "row_id": 11}]);
    for command in ["/undo", "/retry"] {
        let (mut c, _rx) = cut_without_answer(command);
        c.install_snapshot(&snapshot(cut.clone()), false);
        assert_eq!(
            (places(&c, "Second"), &*c.draft),
            (1, "Second"),
            "{command}"
        );

        // The gateway did not cut: the chat has the words, and no copy stays in the box.
        let (mut c, _rx) = cut_without_answer(command);
        c.install_snapshot(&snapshot(talk()), false);
        assert_eq!((places(&c, "Second"), &*c.draft), (1, ""), "{command}");
    }
}

#[test]
fn a_cut_that_is_repeated_leaves_one_copy() {
    for command in ["/undo", "/retry"] {
        let (mut c, mut rx) = cut_without_answer("/undo");
        let cut = json!([{"role": "user", "text": "First", "row_id": 10},
            {"role": "assistant", "text": "Reply", "row_id": 11}]);
        c.install_snapshot(&snapshot(cut), false);
        c.pending.clear();
        rpcs(&mut rx);
        assert!(c.execute_slash(command.into()));
        let (id, _) = call(&mut rx, "session.mutate");
        answer(
            &mut c,
            id,
            Ok(json!({"operation": "rewind", "rewound_count": 1})),
        );
        assert_eq!(places(&c, "Second"), 1, "{command}: {:?}", c.draft);
        let sent = rpcs(&mut rx).iter().any(|r| r.1 == "prompt.submit");
        assert_eq!(sent, command == "/retry");
    }
}

impl Client {
    /// The line is up again.
    fn reconnected(&mut self) {
        self.dial();
        self.event(Event::Connecting(String::new()));
        self.event(Event::Connected);
        self.pending.clear();
    }
}
