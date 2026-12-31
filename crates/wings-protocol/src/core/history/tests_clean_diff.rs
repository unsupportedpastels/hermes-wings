//! The gateway colors a diff for a terminal. Every way a diff reaches a chat stores it clean.
use super::slow_load_tests::{
    GatedServer, modern_client, omitted_resume, page_json, poll_once, read_head, take_rpc,
    write_resp,
};
use super::*;
use crate::api::{Command, Event};
use tokio::sync::mpsc::UnboundedReceiver;

/// Shaped like the gateway's own rendering (`agent/display.py`).
const RAW: &str = concat!(
    "  \u{250a} review diff\n",
    "\x1b[38;2;218;165;32ma//srv/notes/body_after.md \u{2192} b//srv/notes/body_after.md\x1b[0m\n",
    "\x1b[38;2;139;134;130m@@ -24,7 +24,7 @@\x1b[0m\n",
    "\x1b[38;2;184;134;11m - **Store outage:** access stays denied.\x1b[0m\n",
    "\x1b[38;2;255;255;255;48;2;119;20;20m-- **Docs:** old rule\x1b[0m\n",
    "\x1b[38;2;255;255;255;48;2;19;87;20m+- **Docs:** new rule\x1b[0m\n",
    "\x1b[38;2;184;134;11m \x1b[0m\n",
    "\x1b[38;2;184;134;11m ## Review fixes\x1b[0m",
);
const CLEAN: &str = concat!(
    "a//srv/notes/body_after.md \u{2192} b//srv/notes/body_after.md\n",
    "@@ -24,7 +24,7 @@\n",
    " - **Store outage:** access stays denied.\n",
    "-- **Docs:** old rule\n",
    "+- **Docs:** new rule\n",
    " \n",
    " ## Review fixes",
);

fn diff_of(rows: &[Row]) -> Option<&str> {
    let tool = rows.iter().find_map(|r| r.tool.as_ref());
    tool.expect("a tool row").inline_diff.as_deref()
}

fn live(payload: Value) -> Chat {
    let mut chat = Chat::default();
    let start = json!({"tool_id": payload["tool_id"], "name": payload["name"]});
    chat.receive(&json!({"type": "tool.start", "payload": start}));
    chat.receive(&json!({"type": "tool.complete", "payload": payload}));
    chat
}

fn stored(message: Value) -> Chat {
    Chat::snapshot(&json!({"session_id": "s", "messages": [message]}))
}

fn meta(diff: &str) -> Value {
    json!({"tool_result_metadata": {"inline_diff": diff}})
}

fn tool_message(id: u64, extra: Value) -> Value {
    let mut m = json!({"id": id, "role": "tool", "tool_call_id": "w", "name": "write_file",
        "args": {"path": "/srv/notes/body_after.md"}, "content": "saved"});
    for (k, v) in extra.as_object().unwrap() {
        m[k] = v.clone();
    }
    m
}

#[test]
fn every_terminal_form_is_cleaned_like_desktop() {
    let cases = [
        (RAW, CLEAN),
        // 16 and 256 colors.
        (
            "\u{250a} review diff\n\x1b[36m@@ -1 +1 @@\x1b[m\n\x1b[1;31m-old\x1b[0m\n\x1b[38;5;46m+new\x1b[0m",
            "@@ -1 +1 @@\n-old\n+new",
        ),
        // Codes inside a line.
        (
            "@@ -1 +1 @@\n-keep \x1b[7mold\x1b[27m word\n+keep \x1b[4:3mnew\x1b[0m word",
            "@@ -1 +1 @@\n-keep old word\n+keep new word",
        ),
        // Cut off at the end, before a line break and before the next code.
        ("@@ -1 +1 @@\n+tail\x1b[38;2;1", "@@ -1 +1 @@\n+tail"),
        (
            "@@ -1 +1 @@\n+cut\x1b[38;2\n+next\x1b[1\x1b[0m!",
            "@@ -1 +1 @@\n+cut\n+next!",
        ),
        ("+a\x1b", "+a"),
        // OSC links, closed either way.
        (
            "@@ -1 +1 @@\n+see \x1b]8;;https://example.test/a\x07link\x1b]8;;\x07 and \x1b]8;id=1;https://example.test/b\x1b\\more\x1b]8;;\x1b\\",
            "@@ -1 +1 @@\n+see link and more",
        ),
        (
            "  \u{250a} review diff\r\n\x1b[36m@@ -1 +1 @@\x1b[0m\r\n\x1b[31m-a\x1b[0m\r\n\x1b[32m+b\x1b[0m\r\n",
            "@@ -1 +1 @@\n-a\n+b",
        ),
        ("+a\x1b(Bb\x1b7c\x1bP1$r0m\x1b\\d\x1b_apc\x07e", "+abcde"),
        ("+a\x07\x1b[0m\tb\x7f caf\u{e9}", "+a\tb caf\u{e9}"),
        ("\n  \u{250a}   Review DIFF  \n\n+x\n\n", "+x"),
        // Text that only looks like a code is file content.
        (
            "\x1b[32m+echo \"[31m\" \\x1b[0m\x1b[0m",
            "+echo \"[31m\" \\x1b[0m",
        ),
    ];
    for (raw, want) in cases {
        let chat =
            live(json!({"tool_id": "w", "name": "write_file", "result": "ok", "inline_diff": raw}));
        assert_eq!(diff_of(&chat.rows), Some(want), "{raw:?}");
        assert!(chat.rows[0].text.ends_with(&format!("\n{want}")), "{raw:?}");
    }
}

#[test]
fn a_diff_without_codes_stays_as_it_is() {
    for plain in [
        "--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,2 @@\n keep\n-old\n+new\n",
        " lead\n+tail  \n\n",
        "@@ -1 +1 @@\n-[31mred[0m\n+\\x1b[38;2;1;2;3m review diff",
        "@@ -1 +1 @@\n+  \u{250a} review diff\n+x",
    ] {
        let chat =
            live(json!({"tool_id": "w", "name": "patch", "result": "ok", "inline_diff": plain}));
        assert_eq!(diff_of(&chat.rows), Some(plain));
        let chat = stored(tool_message(
            1,
            json!({"content": json!({"diff": plain}).to_string()}),
        ));
        assert_eq!(diff_of(&chat.rows), Some(plain));
    }
}

#[test]
fn live_completion_cleans_top_level_and_result_diffs() {
    let done = |extra: Value| {
        let mut p = json!({"tool_id": "w", "name": "patch", "result": {"success": true}});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        live(p)
    };
    let chat = done(json!({"inline_diff": RAW}));
    assert_eq!(diff_of(&chat.rows), Some(CLEAN));
    assert!(!chat.rows[0].text.contains('\x1b'));
    for key in ["inline_diff", "diff"] {
        let result = json!({"success": true, key: RAW});
        assert_eq!(diff_of(&done(json!({"result": result})).rows), Some(CLEAN));
        let text = done(json!({"result": result.to_string()}));
        assert_eq!(diff_of(&text.rows), Some(CLEAN));
    }
    let chat = done(json!({"display_metadata": meta(RAW)}));
    assert_eq!(diff_of(&chat.rows), Some(CLEAN));
    // Nothing but codes is no diff, so the result's own diff is used.
    let chat = done(json!({"inline_diff": "\x1b[0m  ", "result": {"diff": "+own"}}));
    assert_eq!(diff_of(&chat.rows), Some("+own"));
}

#[test]
fn resumed_snapshot_cleans_every_metadata_form() {
    let inner = json!({"inline_diff": RAW}).to_string();
    for extra in [
        json!({"inline_diff": RAW}),
        json!({"display_metadata": meta(RAW)}),
        json!({"display_metadata": meta(RAW).to_string()}),
        json!({"display_metadata": {"tool_result_metadata": inner}}),
        json!({"display_metadata": json!({"tool_result_metadata": inner}).to_string()}),
        json!({"content": json!({"inline_diff": RAW}).to_string()}),
        json!({"content": json!({"diff": RAW}).to_string()}),
    ] {
        let chat = stored(tool_message(1, extra.clone()));
        assert_eq!(diff_of(&chat.rows), Some(CLEAN), "{extra}");
    }
}

#[test]
fn a_labelled_call_cleans_its_diff() {
    let labels = json!([{"kind": "tool", "app": "Edit", "action": "x", "text": "Edit x",
        "name": "patch", "preview": ""}]);
    let chat = live(
        json!({"tool_id": "w", "name": "tool_call", "labels": labels,
        "result": {"diff": RAW}}),
    );
    assert_eq!(diff_of(&label_rows(&chat.rows[0])), Some(CLEAN));
}

#[test]
fn workspace_changes_read_the_cleaned_diff() {
    let mut chat = live(json!({"tool_id": "a", "name": "custom", "inline_diff": "\x1b[0m"}));
    assert_eq!(chat.workspace_changes.revision(), 0);
    chat.receive(&json!({"type": "tool.complete",
        "payload": {"tool_id": "b", "name": "custom", "inline_diff": RAW}}));
    assert_eq!(chat.workspace_changes.revision(), 1);
}

fn serve(replies: Vec<String>) -> (String, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        for body in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_head(&mut stream);
            write_resp(&mut stream, "200 OK", &body);
        }
    });
    (base, handle)
}

fn resume(c: &mut Client, rx: &mut UnboundedReceiver<Command>, reply: Value) {
    let id = take_rpc(rx, "session.resume");
    c.event(Event::Result {
        id,
        result: Ok(reply),
    });
}

fn open(c: &mut Client, rx: &mut UnboundedReceiver<Command>, sid: &str, count: u64) {
    c.open_session_in_place(sid);
    let id = take_rpc(rx, "session.resume");
    poll_once(c);
    c.event(Event::Result {
        id,
        result: Ok(omitted_resume(sid, 1, 1, count, false, json!([]))),
    });
    c.poll_history(|| {});
}

fn page(sid: &str, extra: Value) -> String {
    let rows = json!([{"id": 1, "role": "user", "content": "go"}, tool_message(2, extra)]);
    page_json(sid, "default", rows)
}

#[test]
fn rest_history_cleans_every_form() {
    let inner = json!({"inline_diff": RAW}).to_string();
    let forms = [
        json!({"inline_diff": RAW}),
        json!({"display_metadata": meta(RAW)}),
        json!({"display_metadata": meta(RAW).to_string()}),
        json!({"display_metadata": {"tool_result_metadata": inner}}),
        json!({"content": json!({"diff": RAW}).to_string()}),
    ];
    let rows: Vec<Value> = forms
        .into_iter()
        .enumerate()
        .map(|(i, mut extra)| {
            extra["tool_call_id"] = json!(format!("w{i}"));
            tool_message(i as u64 + 1, extra)
        })
        .collect();
    let (base, server) = serve(vec![page_json("a", "default", json!(rows))]);
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 5);
    server.join().unwrap();
    assert_eq!(c.rows().len(), 5);
    for row in c.rows() {
        assert_eq!(diff_of(std::slice::from_ref(row)), Some(CLEAN));
        assert!(!row.text.contains('\x1b'));
    }
}

#[test]
fn reopened_chat_from_memory_keeps_the_clean_diff() {
    let other = page_json(
        "b",
        "default",
        json!([{"id": 9, "role": "user", "content": "B"}]),
    );
    let (base, server) = serve(vec![
        page("a", json!({"display_metadata": meta(RAW)})),
        other,
    ]);
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 2);
    open(&mut c, &mut rx, "b", 1);
    server.join().unwrap();
    c.open_session_in_place("a");
    assert!(!c.history.is_loading());
    assert_eq!(diff_of(c.rows()), Some(CLEAN));
}

#[test]
fn chat_saved_on_disk_by_an_older_build_opens_clean() {
    let dir = std::env::temp_dir().join(format!("wings-diff-{}", uuid::Uuid::new_v4()));
    let gw = GatedServer::start(1);
    let (mut c, _rx) = modern_client(&gw.base, "default");
    let chats = Arc::new(saved::SavedChats::new(dir.clone()));
    let account = c.connection.clone().unwrap();
    let place = chats.place(&account, "a").unwrap();
    let body = page("a", json!({"display_metadata": meta(RAW).to_string()}));
    chats.save(&place, None, body.as_bytes(), &account);
    let on_disk = chats.load(&place).unwrap().body;
    assert!(String::from_utf8_lossy(&on_disk).contains("u001b[38;2;"));
    c.reader.saved = Some(chats);
    c.open_session_in_place("a");
    for _ in 0..400 {
        c.poll_history(|| {});
        if !c.chat.rows.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let shown = diff_of(&c.chat.rows).map(str::to_owned);
    drop(gw);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(shown.as_deref(), Some(CLEAN));
}

#[test]
fn merged_turn_carries_the_clean_diff_over() {
    let ask = json!({"id": 1, "role": "user", "content": "run"});
    let calls = json!({"id": 2, "role": "assistant", "tool_calls": [
        {"id": "r", "function": {"name": "read_file", "arguments": {"path": "notes.md"}}},
        {"id": "w", "function": {"name": "write_file", "arguments": {"path": "notes.md"}}},
        {"id": "s", "function": {"name": "web_search", "arguments": {"query": "birds"}}}]});
    let read = json!({"id": 3, "role": "tool", "tool_call_id": "r", "content": "text"});
    let first = page_json("work", "default", json!([ask, calls, read]));
    let end = page_json(
        "work",
        "default",
        json!([ask, calls, read,
            {"id": 4, "role": "tool", "tool_call_id": "w", "content": "saved"},
            {"id": 5, "role": "tool", "tool_call_id": "s", "content": "none"},
            {"id": 6, "role": "assistant", "content": "Done"}]),
    );
    let (base, server) = serve(vec![first, end]);
    let (mut c, mut rx) = modern_client(&base, "default");
    c.open_session_in_place("work");
    let pending = json!([{"admission_id": "a", "status": "started", "text": "run"}]);
    resume(
        &mut c,
        &mut rx,
        omitted_resume("work", 1, 3, 3, true, pending),
    );
    poll_once(&mut c);
    let push = |c: &mut Client, seq: u64, kind: &str, payload: Value| {
        let mut params = json!({"type": kind, "session_id": "rt:work",
            "subscription_id": "sub:work:1", "seq": seq, "payload": payload});
        if kind == "message.complete" {
            params["admission_id"] = json!("a");
        }
        c.event(Event::Notification {
            method: "event".into(),
            params,
        });
    };
    let args = json!({"path": "notes.md"});
    push(
        &mut c,
        4,
        "tool.start",
        json!({"tool_id": "w", "name": "write_file", "args": args}),
    );
    push(
        &mut c,
        5,
        "tool.complete",
        json!({"tool_id": "w", "name": "write_file", "args": args, "result": "saved", "inline_diff": RAW}),
    );
    // A row still held raw in memory is cleaned on the way over.
    let held = c
        .chat
        .rows
        .iter_mut()
        .rev()
        .find_map(|r| r.tool.as_mut())
        .unwrap();
    held.inline_diff = Some(RAW.into());
    push(
        &mut c,
        6,
        "tool.start",
        json!({"tool_id": "s", "name": "web_search"}),
    );
    push(&mut c, 7, "message.complete", json!({"text": "Done"}));
    poll_once(&mut c);
    server.join().unwrap();
    let row = c
        .rows()
        .iter()
        .find(|r| r.tool_name == "write_file")
        .unwrap();
    assert_eq!(row.durable, Some(4), "the stored copy took over");
    assert_eq!(diff_of(std::slice::from_ref(row)), Some(CLEAN));
}

#[test]
fn inline_resume_merge_carries_the_clean_diff_over() {
    let mut snap = json!({"session_id": "s", "execution_generation": 1, "running": false,
        "messages": [{"role": "user", "content": "go"}]});
    let mut prev = Chat::snapshot(&snap);
    prev.receive(&json!({"type": "tool.complete", "payload": {"tool_id": "w",
        "name": "write_file", "result": "saved", "inline_diff": RAW}}));
    prev.rows[1].tool.as_mut().unwrap().inline_diff = Some(RAW.into());
    snap["messages"] = json!([{"role": "user", "content": "go"},
        {"role": "tool", "tool_call_id": "w", "name": "write_file", "content": "saved"}]);
    let mut next = Chat::snapshot(&snap);
    merge::preserve_snapshot_turn_rows(&prev, &mut next, &snap);
    assert_eq!(diff_of(&next.rows), Some(CLEAN));
}

#[test]
fn whole_output_keeps_or_brings_a_clean_diff() {
    let clipped = |extra: Value| {
        let mut m = tool_message(7, extra);
        (m["content_truncated"], m["content"]) = (json!(true), json!("{\"ok\":"));
        m
    };
    let whole = |id: u64, content: String| {
        json!({"profile": "default", "session_id": "a",
            "message": {"id": id, "role": "tool", "content": content}})
        .to_string()
    };
    let mut second = clipped(json!({"tool_call_id": "x"}));
    second["id"] = json!(8);
    let rows = json!([clipped(json!({"display_metadata": meta(RAW)})), second]);
    let (base, server) = serve(vec![
        page_json("a", "default", rows),
        whole(7, "{\"ok\":true}".into()),
        whole(8, json!({"diff": RAW}).to_string()),
    ]);
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 2);
    let head = c.rows()[0].text[..c.rows()[0].preview.unwrap()].to_owned();
    assert!(head.ends_with("}\n\n"), "{head:?}");
    let view = c.view_id;
    for i in 0..2 {
        let row = c.rows()[i].snapshot().clone();
        c.expand_history(view, &row);
        poll_once(&mut c);
        assert!(c.rows()[i].tool.as_ref().unwrap().full_output);
        assert_eq!(diff_of(&c.rows()[i..]), Some(CLEAN));
    }
    server.join().unwrap();
    assert_eq!(c.rows()[0].text, format!("{head}{{\"ok\":true}}"));
}

#[test]
fn subagent_chat_opened_beside_its_parent_is_clean() {
    let parent = page_json(
        "p",
        "default",
        json!([{"id": 1, "role": "user", "content": "go"}]),
    );
    let (base, server) = serve(vec![
        parent,
        page("child", json!({"display_metadata": meta(RAW)})),
    ]);
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "p", 1);
    assert!(c.open_session_in_new_tab("default", "child"));
    let pending = json!([{"admission_id": "k", "status": "started", "text": "go"}]);
    resume(
        &mut c,
        &mut rx,
        omitted_resume("child", 1, 1, 2, true, pending),
    );
    poll_once(&mut c);
    server.join().unwrap();
    assert_eq!(c.tabs.len(), 2);
    assert_eq!(diff_of(c.rows()), Some(CLEAN));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "tool.complete", "session_id": "rt:child",
            "subscription_id": "sub:child:1", "seq": 2, "admission_id": "k",
            "payload": {"tool_id": "w2", "name": "patch", "result": "ok", "inline_diff": RAW}}),
    });
    let last = c.rows().iter().rfind(|r| r.tool.is_some()).unwrap();
    let tool = last.tool.as_ref().unwrap();
    assert_eq!(
        (tool.tool_call_id.as_str(), tool.inline_diff.as_deref()),
        ("w2", Some(CLEAN))
    );
}
