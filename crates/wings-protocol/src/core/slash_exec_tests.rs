use super::*;
use tokio::sync::mpsc;

fn online(modern: bool) -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "synthetic".into(),
        profile: "qa".into(),
        oauth: true,
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": modern}
        }),
    });
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.chat.id = "s1".into();
    c.chat.revision = 4;
    c.chat.generation = 2;
    (c, rx)
}

fn next_rpc(rx: &mut mpsc::UnboundedReceiver<Command>) -> (u64, String, Value) {
    match rx.try_recv().expect("expected rpc") {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("expected rpc"),
    }
}

#[test]
fn blank_btw_bg_usage_steer_fallback_wire_clear_and_error_redaction() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        token: "sec-tok-99".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    fn last(c: &Client) -> &str {
        &c.chat.rows.last().unwrap().text
    }
    let set_r = |c: &mut Client, v: &str| {
        c.slash_exec_receipt(SlashExec::ReasoningSet(v.into()), &json!({"value": v}));
    };
    for (cmd, want) in [("/btw", "Usage: /btw"), ("/bg", "Usage: /background")] {
        assert!(c.execute_slash(cmd.into()) && last(&c).starts_with(want));
        assert!(c.creating_slash.is_none() && rx.try_recv().is_err());
    }
    // Busy `/steer` dispatches `session.steer` directly even while `busy_input_mode` is unread
    // (Desktop `slash-session-commands.ts:406-457`), keeping the caller's draft intact; idle queues.
    (c.chat.id, c.chat.busy, c.draft) = ("s1".into(), true, "keep".into());
    assert!(c.execute_slash("/steer nudge".into()) && c.draft == "keep");
    let (_, steer_method, steer_params) = next_rpc(&mut rx);
    assert_eq!(steer_method, "session.steer");
    assert_eq!(steer_params["text"], "nudge");
    c.chat.busy = false;
    assert!(c.execute_slash("/steer idle-nudge".into()) && c.draft == "keep");
    assert!(c.queue.entries.len() == 1 && c.queue.entries[0].text == "idle-nudge");
    c.phase = Phase::Lost;
    assert!(c.execute_slash("/steer later".into()) && last(&c).contains("Offline."));
    assert_eq!(c.draft, "keep");
    (c.phase, c.chat.effort, c.chat.effort_wire) = (Phase::Online, Some("ultra"), Some("max"));
    set_r(&mut c, "low");
    assert_eq!((c.chat.effort, c.chat.effort_wire), (Some("low"), None));
    c.chat.effort_wire = Some("low");
    set_r(&mut c, "reset");
    assert_eq!((c.chat.effort, c.chat.effort_wire), (None, None));
    c.slash_exec_failed(SlashExec::Help, "bad sec-tok-99 here");
    assert!(!last(&c).contains("sec-tok-99") && last(&c).contains("[redacted]"));
    let d = SlashExec::Dispatch {
        name: "x".into(),
        arg: String::new(),
        prior_error: Some("o sec-tok-99".into()),
    };
    c.slash_exec_failed(d, "not a quick/plugin/command");
    assert!(!last(&c).contains("sec-tok-99") && last(&c).contains("[redacted]"));
}

#[test]
fn modern_slash_status_title_and_compress_dispatch_directly() {
    let (mut c, mut rx) = online(true);
    assert!(c.reader.modern);

    // `/status` goes straight to `slash.exec` without probing `session.status`.
    assert!(c.execute_slash("/status".into()));
    let (sid, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "slash.exec");
    assert_eq!(
        p,
        json!({"session_id": "s1", "command": "status", "profile": "qa"})
    );
    c.event(Event::Result {
        id: sid,
        result: Ok(json!({"type": "exec", "output": "Session healthy"})),
    });
    assert_eq!(c.chat.rows.last().unwrap().text, "/status\nSession healthy");

    // `/title <arg>` goes straight to `slash.exec` and still falls back to `command.dispatch`.
    assert!(c.execute_slash("/title   My New Title ".into()));
    let (tid, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "slash.exec");
    assert_eq!(
        p,
        json!({"session_id": "s1", "command": "title My New Title", "profile": "qa"})
    );
    c.event(Event::Result {
        id: tid,
        result: Err("unknown method: slash.exec".into()),
    });
    let (_, dm, dp) = next_rpc(&mut rx);
    assert_eq!(dm, "command.dispatch");
    assert_eq!(
        dp,
        json!({"session_id": "s1", "name": "title", "arg": "My New Title", "profile": "qa"})
    );

    // `/compress` (no args) goes straight to `session.mutate(compress)` with closed keys.
    assert!(c.execute_slash("/compress".into()));
    let (cid, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "session.mutate");
    assert_eq!(p["session_id"], "s1");
    assert_eq!(p["operation"], "compress");
    assert_eq!(p["expected_revision"], 4);
    assert_eq!(p["expected_generation"], 2);
    assert_eq!(p["payload"], json!({}));
    assert_eq!(p["profile"], "qa");
    assert!(!p["request_id"].as_str().unwrap_or_default().is_empty());
    assert_eq!(p.as_object().unwrap().len(), 7);

    // On modern, `-32601` from `session.mutate` does not send unsupported `slash.exec("compress")`.
    c.event(Event::Result {
        id: cid,
        result: Err("unknown method: session.mutate".into()),
    });
    assert!(rx.try_recv().is_err());
    assert_eq!(
        c.chat.rows.last().unwrap().text,
        "error: unknown method: session.mutate"
    );

    // `/compact <focus>` sends `session.mutate(compress)` with `payload.focus`.
    assert!(c.execute_slash("/compact auth flow".into()));
    let (cid2, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "session.mutate");
    assert_eq!(p["operation"], "compress");
    assert_eq!(p["payload"], json!({"focus": "auth flow"}));
    c.event(Event::Result {
        id: cid2,
        result: Err("session_busy".into()),
    });
    assert!(rx.try_recv().is_err());
    assert_eq!(c.chat.rows.last().unwrap().text, "error: session_busy");
}

#[test]
fn legacy_slash_status_title_and_compress_preserve_fallback() {
    let (mut c, mut rx) = online(false);
    assert!(!c.reader.modern);

    // `/status` probes `session.status`, then falls back to `slash.exec`.
    assert!(c.execute_slash("/status".into()));
    let (sid, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "session.status");
    assert_eq!(p, json!({"session_id": "s1", "profile": "qa"}));
    c.event(Event::Result {
        id: sid,
        result: Err("unknown method: session.status".into()),
    });
    let (_, m2, p2) = next_rpc(&mut rx);
    assert_eq!(m2, "slash.exec");
    assert_eq!(
        p2,
        json!({"session_id": "s1", "command": "status", "profile": "qa"})
    );

    // `/title <arg>` probes `session.title`, then falls back to `slash.exec`.
    assert!(c.execute_slash("/title Legacy Title".into()));
    let (tid, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "session.title");
    assert_eq!(
        p,
        json!({"session_id": "s1", "title": "Legacy Title", "profile": "qa"})
    );
    c.event(Event::Result {
        id: tid,
        result: Err("unknown method: session.title".into()),
    });
    let (_, m2, p2) = next_rpc(&mut rx);
    assert_eq!(m2, "slash.exec");
    assert_eq!(
        p2,
        json!({"session_id": "s1", "command": "title Legacy Title", "profile": "qa"})
    );

    // `/compress <focus>` probes `session.compress`, then `session.mutate(compress)`, then `slash.exec`.
    assert!(c.execute_slash("/compress focus topic".into()));
    let (cid, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "session.compress");
    assert_eq!(
        p,
        json!({"session_id": "s1", "focus_topic": "focus topic", "profile": "qa"})
    );
    c.event(Event::Result {
        id: cid,
        result: Err("unknown method: session.compress".into()),
    });
    let (mid, m2, p2) = next_rpc(&mut rx);
    assert_eq!(m2, "session.mutate");
    assert_eq!(p2["operation"], "compress");
    assert_eq!(p2["expected_revision"], 4);
    assert_eq!(p2["expected_generation"], 2);
    assert_eq!(p2["payload"], json!({"focus": "focus topic"}));
    c.event(Event::Result {
        id: mid,
        result: Err("method not found: session.mutate".into()),
    });
    let (_, m3, p3) = next_rpc(&mut rx);
    assert_eq!(m3, "slash.exec");
    assert_eq!(
        p3,
        json!({"session_id": "s1", "command": "compress focus topic", "profile": "qa"})
    );

    // Bare `/compact` omits `focus_topic` and sends empty `payload` on `session.mutate` fallback.
    assert!(c.execute_slash("/compact".into()));
    let (cid2, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "session.compress");
    assert_eq!(p, json!({"session_id": "s1", "profile": "qa"}));
    c.event(Event::Result {
        id: cid2,
        result: Err("unknown method: session.compress".into()),
    });
    let (_, m2, p2) = next_rpc(&mut rx);
    assert_eq!(m2, "session.mutate");
    assert_eq!(p2["operation"], "compress");
    assert_eq!(p2["payload"], json!({}));

    // Non-missing error on legacy `session.compress` does not trigger fallback.
    assert!(c.execute_slash("/compact".into()));
    let (cid3, _, _) = next_rpc(&mut rx);
    c.event(Event::Result {
        id: cid3,
        result: Err("session_busy".into()),
    });
    assert!(rx.try_recv().is_err());
    assert_eq!(c.chat.rows.last().unwrap().text, "error: session_busy");
}

#[test]
fn modern_compress_mutate_receipt_refreshes_only_when_committed() {
    let run = |reply: Value| -> (Client, Option<(String, Value)>) {
        let (mut c, mut rx) = online(true);
        c.chat.stored = "s1".into();
        assert!(c.execute_slash("/compress".into()));
        let (id, method, _) = next_rpc(&mut rx);
        assert_eq!(method, "session.mutate");
        c.event(Event::Result {
            id,
            result: Ok(reply),
        });
        let next = rx.try_recv().ok().map(|cmd| match cmd {
            Command::Rpc { method, params, .. } => (method, params),
            _ => panic!("expected rpc"),
        });
        (c, next)
    };

    // Committed local `session.mutate(compress)` omits `status` and carries `message_count`.
    let (c, next) = run(json!({
        "session_id": "s1",
        "revision": 5,
        "execution_generation": 3,
        "operation": "compress",
        "target_session_id": "s2",
        "previous_target_session_id": "s1",
        "message_count": 3,
        "summary": {"headline": "Compressed: 10 → 3 messages"},
    }));
    assert_eq!(
        c.chat.rows.last().unwrap().text,
        "/compress\nCompressed: 10 → 3 messages"
    );
    let (rm, rp) = next.expect("expected session.resume");
    assert_eq!(rm, "session.resume");
    assert_eq!(rp["session_id"], "s1");

    // Messaging `session.mutate(compress)` with `status: "compressed"` also refreshes.
    let (_, next) = run(json!({
        "session_id": "s1",
        "operation": "compress",
        "status": "compressed",
        "message_count": 2,
    }));
    assert_eq!(next.expect("expected resume").0, "session.resume");

    // Non-committed, aborted, preview, unapplied, and incomplete receipts do not refresh.
    for reply in [
        json!({"session_id": "s1", "operation": "compress", "status": "noop", "summary": {"headline": "No changes"}}),
        json!({"session_id": "s1", "operation": "compress", "status": "noop", "message_count": 3}),
        json!({"session_id": "s1", "operation": "compress", "status": "aborted"}),
        json!({"session_id": "s1", "operation": "compress", "message_count": 3, "summary": {"aborted": true}}),
        json!({"session_id": "s1", "operation": "compress", "status": "preview", "lines": []}),
        json!({"session_id": "s1", "operation": "compress", "applied": false, "message_count": 3}),
        json!({"session_id": "s1", "operation": "compress"}),
    ] {
        let (_, next) = run(reply.clone());
        assert!(next.is_none(), "unexpected refresh for {reply}");
    }
}

#[test]
fn slash_send_allowed_during_pending_approval_when_not_busy_and_guards_blockers() {
    let setup = || -> (Client, mpsc::UnboundedReceiver<Command>) {
        let (mut c, mut rx) = online(true);
        c.chat.stored = "s1".into();
        c.chat.generation = 1;
        c.chat.ask(
            json!("apr_1"),
            Some(1),
            true,
            json!({"kind": "command", "command": "ls", "choices": ["once", "deny"]}),
        );
        while rx.try_recv().is_ok() {}
        assert!(!c.chat.busy && !c.idle());
        (c, rx)
    };

    // `/status` dispatches, clears error and draft, and keeps the approval pending.
    let (mut c, mut rx) = setup();
    c.error = "stale".into();
    c.draft = "/status".into();
    c.send();
    let (_, method, params) = next_rpc(&mut rx);
    assert_eq!(method, "slash.exec");
    assert_eq!(
        params,
        json!({"session_id": "s1", "command": "status", "profile": "qa"})
    );
    assert!(c.error.is_empty() && c.draft.is_empty());
    assert_eq!(c.chat.questions.len(), 1);
    assert_eq!(c.chat.questions.front().unwrap().id, json!("apr_1"));

    // Attached file rejects `/status` without emitting an RPC.
    let (mut c, mut rx) = setup();
    let (dtx, drx) = std::sync::mpsc::channel();
    let file = Attachment::Bytes {
        name: "a.txt".into(),
        data: b"hi".to_vec(),
    };
    c.stage_files_capped(c.view_id, 25, vec![file], move || _ = dtx.send(()));
    drx.recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    assert!(c.poll_files() && c.files.any());
    while rx.try_recv().is_ok() {}
    c.draft = "/status".into();
    c.send();
    assert_eq!(
        c.error,
        "Remove attachments before running a slash command."
    );
    assert!(rx.try_recv().is_err());

    // Plain text and bare `/` emit no RPC and do not fall through to submit.
    for text in ["hello", "/"] {
        let (mut c, mut rx) = setup();
        c.draft = text.into();
        c.send();
        assert!(rx.try_recv().is_err(), "unexpected rpc for {text:?}");
        assert_eq!(c.draft, text);
    }

    // Any additional non-approval blocker keeps `/status` blocked.
    for case in ["mail", "tail", "clarify", "creating", "answer"] {
        let (mut c, mut rx) = setup();
        match case {
            "mail" => {
                c.mail.version = 1;
                c.mail.items.push(mail::Run {
                    session_id: "s1".into(),
                    job_name: String::new(),
                    preview: String::new(),
                    delivered_at: 0.0,
                    running: true,
                    unread: false,
                });
                assert!(c.open_mail(1, "s1") && c.mail.read_only(&c));
                assert!(!c.protected_if(&c, false) && !c.opening());
                while rx.try_recv().is_ok() {}
            }
            "tail" => {
                c.install_snapshot(
                    &json!({
                        "session_id": "s1",
                        "stored_session_id": "s1",
                        "subscription_id": "sub1",
                        "execution_generation": 1,
                        "messages_omitted": true,
                        "messages": [],
                        "prompts": [{
                            "kind": "approval",
                            "prompt_id": "apr_1",
                            "execution_generation": 1,
                            "command": "ls"
                        }]
                    }),
                    false,
                );
                assert!(c.history.loading_tail() && !c.protected_if(&c, false));
                while rx.try_recv().is_ok() {}
            }
            "clarify" => c
                .chat
                .ask(json!("clr_1"), Some(1), false, json!({"question": "Q?"})),
            "creating" => c.creating = Some("hi".into()),
            "answer" => {
                c.answer("once");
                let (_, m, _) = next_rpc(&mut rx);
                assert_eq!(m, "approval.respond");
            }
            _ => unreachable!(),
        }
        c.draft = "/status".into();
        c.send();
        assert!(rx.try_recv().is_err(), "unexpected rpc for blocker {case}");
    }
}

#[test]
fn slash_output_drops_terminal_colors() {
    let (mut c, mut rx) = online(true);
    for (reply, want) in [
        (
            json!({"type": "exec", "output": "\x1b[1;31mUnknown command\x1b[0m"}),
            "/status\nUnknown command",
        ),
        (
            json!({"output": "\x1b[32mready\x1b[0m", "warning": "\x1b[33mold\x1b[0m"}),
            "/status\nwarning: old\nready",
        ),
        (
            json!({"output": "keep [31m as typed"}),
            "/status\nkeep [31m as typed",
        ),
    ] {
        assert!(c.execute_slash("/status".into()));
        let (id, method, _) = next_rpc(&mut rx);
        assert_eq!(method, "slash.exec");
        c.event(Event::Result {
            id,
            result: Ok(reply),
        });
        assert_eq!(c.chat.rows.last().unwrap().text, want);
    }
}
