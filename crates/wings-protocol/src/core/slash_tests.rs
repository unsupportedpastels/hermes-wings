use super::*;
use tokio::sync::mpsc;

pub(in crate::core) fn online_client(modern: bool) -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    (c.phase, c.reader.modern) = (Phase::Online, modern);
    c.connection = Some(Connection {
        url: "http://127.0.0.1:1".into(),
        profile: "default".into(),
        ..Default::default()
    });
    (c.chat.id, c.chat.revision, c.chat.generation) = ("s1".into(), 2, 1);
    (c, rx)
}

fn next_rpc(rx: &mut mpsc::UnboundedReceiver<Command>) -> (u64, String, Value) {
    match rx.try_recv().expect("rpc") {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("expected rpc"),
    }
}

#[test]
fn slash_command_token_utf8_rows_and_case_insensitive_local_completions() {
    assert!(command("/") && command("/model openai/gpt-4o"));
    assert!(!command("/usr/local/bin") && !command("hi /model") && !command("//double"));

    // UTF-8 char column `replace_from` preserves multibyte prefix; too-small offset yields empty.
    let q = "/model café x";
    let ok = rows(
        q,
        &json!({"replace_from": 12, "items": [{"text": "extra"}]}),
    );
    assert_eq!(ok.len(), 1);
    assert_eq!(ok[0].insert, "/model café extra");
    assert!(rows(q, &json!({"replace_from": 5, "items": [{"text": "x"}]})).is_empty());
    assert!(rows("/m", &json!({"replace_from": 0, "items": [{"text": "m"}]})).is_empty());
    let bad = json!({"replace_from": 1, "items": [{"text": "bad\n"}]});
    assert!(rows("/m", &bad).is_empty());

    let (mut c, mut rx) = online_client(true);
    c.draft = "/Skin mid".into();
    c.complete_slash();
    assert_eq!(c.slash.rows.len(), 1);
    assert_eq!(c.slash.rows[0].insert, "/skin midnight");
    assert!(rx.try_recv().is_err());

    c.sessions.push(sess("sess-1", "Alpha"));
    c.draft = "/RESUME alp".into();
    c.complete_slash();
    assert_eq!(c.slash.rows[0].insert, "/resume sess-1");
    assert!(c.slash.rows[1].opens_palette);
    assert!(rx.try_recv().is_err());

    // `commands.catalog` and `complete.slash` use c78524ca closed keys, and ignore foreign profile.
    c.draft = "/".into();
    c.complete_slash();
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "commands.catalog");
    assert_eq!(p, json!({"session_id": "s1", "profile": "default"}));
    c.slash_result(Some(&json!({"profile": "other", "items": [{"text": "x"}]})));
    assert!(c.slash.rows.is_empty());

    c.draft = "/st".into();
    c.complete_slash();
    let (_, m, p) = next_rpc(&mut rx);
    let want = json!({"text": "/st", "session_id": "s1", "profile": "default"});
    assert_eq!((m.as_str(), p), ("complete.slash", want));
}

#[test]
fn slash_exec_reasoning_model_create_alias_offline_and_wire_params() {
    let (mut c, mut rx) = online_client(true);

    // `/reasoning` splits scope flags cleanly for c78524ca `config.set`.
    assert!(c.execute_slash("/reasoning high --global".into()));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "config.set");
    assert_eq!(
        p,
        json!({"key": "reasoning", "value": "high", "scope": "global", "session_id": "s1", "profile": "default"})
    );

    assert!(c.execute_slash("/reasoning --session low".into()));
    let (_, _, p) = next_rpc(&mut rx);
    assert_eq!(p["value"], "low");
    assert_eq!(p["scope"], "session");

    // Flag-only `/reasoning --global` queries instead of sending empty/flag value.
    assert!(c.execute_slash("/reasoning --global".into()));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "config.get");
    assert_eq!(
        p,
        json!({"key": "reasoning", "session_id": "s1", "profile": "default"})
    );

    // `/reasoning reset` clears `chat.effort`.
    c.chat.effort = Some("high");
    assert!(c.execute_slash("/reasoning reset".into()));
    let (id, _, _) = next_rpc(&mut rx);
    ok(&mut c, id, json!({"key": "reasoning", "value": "reset"}));
    assert_eq!(c.chat.effort, None);

    // `/model <m> --session --provider <p>` routes through `session.mutate(model)`.
    assert!(c.execute_slash("/model gpt-4o --session --provider openai".into()));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "session.mutate");
    assert_eq!(p["operation"], "model");
    assert_eq!(
        p["payload"],
        json!({"model": "gpt-4o", "provider": "openai"})
    );

    // `slash.exec` emits closed key set with no unsupported `attachments`.
    assert!(c.execute_slash("/custom arg".into()));
    let (sid, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "slash.exec");
    assert_eq!(
        p,
        json!({"session_id": "s1", "command": "custom arg", "profile": "default"})
    );
    // Alias with leading `/` strips duplicate slash instead of failing `parse_slash`.
    ok(&mut c, sid, json!({"type": "alias", "target": "/status"}));
    let (stid, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "slash.exec");
    assert_eq!(p["command"], "status arg");
    // Foreign-profile slash receipt is ignored.
    let rows_before = c.chat.rows.len();
    ok(&mut c, stid, json!({"profile": "other", "output": "leak"}));
    assert_eq!(c.chat.rows.len(), rows_before);

    // Aborted compress does not report "Conversation compressed.".
    assert!(c.execute_slash("/compact".into()));
    let (cid, _, _) = next_rpc(&mut rx);
    ok(&mut c, cid, json!({"status": "aborted"}));
    assert!(c.chat.rows.last().unwrap().text.contains("aborted"));

    // Blank tab `session.create` omits empty/whitespace `provider`.
    c.new_tab();
    c.chat.model = Model {
        model: "gpt-test".into(),
        provider: "   ".into(),
    };
    assert!(c.execute_slash("/status".into()));
    let (_, m, p) = next_rpc(&mut rx);
    assert_eq!(m, "session.create");
    assert_eq!(p["model"], "gpt-test");
    assert!(p.get("provider").is_none());

    // Offline `/new` does not overwrite the current tab's title.
    c.chat.title = "Keep".into();
    let tabs_before = c.tabs.len();
    c.phase = Phase::Lost;
    assert!(c.execute_slash("/new Replaced".into()));
    assert_eq!(c.tabs.len(), tabs_before);
    assert_eq!(c.chat.title, "Keep");

    // `/queue` enforces `queue::MAX_QUEUED`.
    for i in 0..queue::MAX_QUEUED {
        assert!(c.execute_slash(format!("/queue item-{i}")));
    }
    assert_eq!(c.queue.entries.len(), queue::MAX_QUEUED);
    assert!(c.execute_slash("/queue overflow".into()));
    assert_eq!(c.queue.entries.len(), queue::MAX_QUEUED);
    assert!(c.error.contains("Queue is full"));
}

fn sess(id: &str, title: &str) -> Session {
    Session {
        id: id.into(),
        title: title.into(),
        detail: String::new(),
        active_at: 0.0,
        busy: false,
    }
}
fn ok(c: &mut Client, id: u64, v: Value) {
    c.event(Event::Result { id, result: Ok(v) });
}
fn err(c: &mut Client, id: u64, e: &str) {
    c.event(Event::Result {
        id,
        result: Err(e.into()),
    });
}

#[test]
fn slash_alias_blocks_invalid_privileged_cycles_and_depth_limit() {
    let (mut c, mut rx) = online_client(true);
    c.approval_mode = Some("Manual");
    let alias = |t: &str| json!({"type": "alias", "target": t});
    let send_alias = |c: &mut Client, rx: &mut _, cmd: &str, target: &str| {
        assert!(c.execute_slash(cmd.into()));
        ok(c, next_rpc(rx).0, alias(target));
    };
    let long = "x".repeat(300);
    for bad in ["", "   ", "/", "//status", "a/b", "a b", "/a\tb", "a\nb"]
        .into_iter()
        .chain(["a\x00b", long.as_str()])
    {
        send_alias(&mut c, &mut rx, "/custom arg", bad);
        assert!(rx.try_recv().is_err(), "bad alias: {bad:?}");
    }
    for target in "yolo /YOLO stop steer s queue q new resume reasoning model".split(' ') {
        send_alias(&mut c, &mut rx, "/custom hi", target);
        assert!(rx.try_recv().is_err(), "blocked alias: {target}");
    }
    assert_eq!(c.approval_mode, Some("Manual"));
    for (cmd, t) in [("/custom", "btw"), ("/loop", "loop")] {
        send_alias(&mut c, &mut rx, cmd, t);
        assert!(rx.try_recv().is_err(), "alias: {t}");
    }

    // 2-cycle (including through `command.dispatch` fallback) is blocked.
    send_alias(&mut c, &mut rx, "/a", "b");
    let (bid, bm, _) = next_rpc(&mut rx);
    assert_eq!(bm, "slash.exec");
    err(&mut c, bid, "unknown method: slash.exec");
    let (did, dm, _) = next_rpc(&mut rx);
    assert_eq!(dm, "command.dispatch");
    ok(&mut c, did, alias("a"));
    assert!(rx.try_recv().is_err());

    // Chain caps at `MAX_SLASH_ALIAS_DEPTH` hops (4 hops allowed, 5th rejected).
    assert!(c.execute_slash("/h0".into()));
    let max = slash_exec::MAX_SLASH_ALIAS_DEPTH;
    for hop in 1..=max {
        ok(&mut c, next_rpc(&mut rx).0, alias(&format!("h{hop}")));
    }
    let (last_id, _, p) = next_rpc(&mut rx);
    assert_eq!(p["command"], format!("h{max}"));
    ok(&mut c, last_id, alias("x"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn slash_exec_fallback_only_on_missing_method() {
    let (mut c, mut rx) = online_client(true);
    let timeout = "Gateway request timed out; outcome unknown";
    let no_retry = format!(
        "{timeout}|permission denied|session_busy|unsupported flag --nope|unknown method; outcome unknown"
    );
    for msg in no_retry.split('|') {
        assert!(c.execute_slash("/custom x".into()));
        err(&mut c, next_rpc(&mut rx).0, msg);
        assert!(rx.try_recv().is_err(), "retry: {msg}");
    }
    for msg in "unknown method: slash.exec|method not found|-32601|unsupported method".split('|') {
        assert!(c.execute_slash("/custom x".into()));
        err(&mut c, next_rpc(&mut rx).0, msg);
        assert_eq!(next_rpc(&mut rx).1, "command.dispatch", "no retry: {msg}");
    }
}

#[test]
fn yolo_slash_flips_only_the_bound_runtime() {
    for modern in [false, true] {
        for mode in [None, Some("Manual"), Some("Smart"), Some("Off")] {
            let (mut c, mut rx) = online_client(modern);
            c.chat.stored = "stored-A".into();
            c.approval_mode = mode;
            let rev = c.approval_revision;
            for (busy, value, state) in [(false, "1", "on"), (true, "0", "off")] {
                c.chat.busy = busy;
                c.draft = "/yolo".into();
                assert!(c.send_checked());
                let (id, method, params) = next_rpc(&mut rx);
                assert_eq!(method, "config.set");
                assert_eq!(
                    params,
                    json!({"key":"yolo","session_id":"s1","profile":"default"})
                );
                ok(
                    &mut c,
                    id,
                    json!({"key":"yolo","scope":"session","value":value}),
                );
                assert_eq!(
                    c.rows().last().unwrap().text,
                    format!("YOLO {state} for this chat")
                );
                assert_eq!((c.approval_mode, c.approval_revision), (mode, rev));
                assert!(rx.try_recv().is_err());
            }
        }
    }
}

#[test]
fn complete_slash_caps_count_bytes_and_prefix() {
    let mk = |n, m: &str| {
        let v: Vec<Value> = (0..n)
            .map(|i| json!({"text": format!("c{i}"), "meta": m}))
            .collect();
        rows("/c", &json!({"replace_from": 1, "items": v}))
    };
    assert_eq!(mk(MAX_SLASH_RESULTS + 500, "").len(), MAX_SLASH_RESULTS);
    let out = mk(200, &"m".repeat(64 * 1024));
    let sum = |r: &Suggestion| r.insert.len() + r.label.len() + r.detail.len();
    let total: usize = out.iter().map(sum).sum();
    assert!(!out.is_empty() && out.len() < 200 && total <= MAX_SLASH_BYTES);

    let over = format!("/cmd {} ", "a".repeat(MAX_SLASH_PREFIX_BYTES));
    let v = json!({"replace_from": over.len(), "items": [{"text": "x"}]});
    assert!(rows(&over, &v).is_empty());
    let (mut c, mut rx) = online_client(true);
    c.draft = over;
    c.dismiss_slash();
    c.slash_result(Some(&v));
    assert!(c.slash.rows.is_empty());
    c.complete_slash();
    assert!(rx.try_recv().is_err());
}

#[test]
fn slash_resume_unicode_and_unsent_rpc_reset() {
    let (mut c, rx) = online_client(true);
    c.sessions.push(sess("s-cafe", "Café Notes"));
    c.draft = "/resume CAFÉ".into();
    c.complete_slash();
    assert_eq!(c.slash.rows[0].insert, "/resume s-cafe");

    // Closed channel without connection resets `slash` instead of stranding "Looking up commands…".
    c.connection = None;
    c.draft = "/st".into();
    drop(rx);
    c.complete_slash();
    assert!(c.slash.message.is_empty() && c.slash.query.is_empty());
}
