//! Projecting only the running turn gives what projecting the whole chat gives.
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::{Client, Phase};
use wings_shell::model::ShellState;
use wings_ui::work;

use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::LiveState;
use crate::live_project::project_client_at;
use crate::upstream::GatewayPortalUpstream;

const NOW: i64 = 1_797_600_000;

#[path = "live_project_prepend_tests.rs"]
mod prepend;

fn event(kind: &str, payload: Value) -> Value {
    json!({"type": kind, "payload": payload})
}

fn tool(id: &str, done: bool) -> Value {
    let kind = if done { "tool.complete" } else { "tool.start" };
    let result = json!({"output": format!("saved /srv/{id}.png"), "exit_code": 0});
    event(
        kind,
        json!({"tool_id": id, "tool_call_id": id, "name": "terminal", "result": result}),
    )
}

/// Two whole turns with everything a turn can hold.
fn turns() -> Vec<Value> {
    let mut out = Vec::new();
    for turn in ["a", "b"] {
        out.push(event("message.start", json!({"turn_id": turn})));
        for part in ["think ", "more"] {
            out.push(event("reasoning.delta", json!({ "text": part })));
        }
        for part in [
            "Saved /srv/one",
            ".json and ",
            "[l](https://e.test/",
            "x)\n",
        ] {
            out.push(event("message.delta", json!({ "text": part })));
        }
        for call in ["t1", "t2"] {
            let id = format!("{turn}{call}");
            out.extend([tool(&id, false), tool(&id, true)]);
        }
        let fence = format!(
            "```html\n<html><body>{}</body></html>\n```",
            "word ".repeat(80)
        );
        for part in ["Then:\n", fence.as_str(), "\nend"] {
            out.push(event("message.delta", json!({ "text": part })));
        }
        out.push(event(
            "message.complete",
            json!({"text": "", "status": "completed"}),
        ));
        out.push(event("notice", json!({"message": "review:Note: kept"})));
        out.push(event("notice", json!({"message": "review:Note: again"})));
    }
    out
}

struct Chat {
    client: Client,
    live: LiveState,
    ws: LoadedWorkspace,
}

impl Chat {
    fn new() -> Self {
        crate::install_test_guards();
        let mut client = Client::new(unbounded_channel().0);
        client.phase = Phase::Online;
        client.tabs[0].chat.stored = "s1".into();
        client.tabs[0].chat.push("user", "Do it".into());
        Self {
            client,
            live: live(),
            ws: LoadedWorkspace::empty(None),
        }
    }

    fn project(&mut self, now: i64) {
        let mut shell = ShellState::default();
        let _ = project_client_at(&self.client, &mut self.live, &mut self.ws, &mut shell, now);
    }

    /// Projects again and compares with a projection that has nothing to reuse.
    fn check(&mut self, now: i64, step: &str) {
        self.project(now);
        self.assert_fresh(now, step);
    }

    fn assert_fresh(&self, now: i64, step: &str) {
        let (mut fresh, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
        let _ = project_client_at(&self.client, &mut live(), &mut fresh, &mut shell, now);
        let (got, want) = (&self.ws.transcript, &fresh.transcript);
        assert_eq!(got.messages, want.messages, "{step}");
        assert_eq!(self.ws.overview.items, fresh.overview.items, "{step}");
        assert_eq!(got.artifacts, want.artifacts, "{step}");
    }
}

fn live() -> LiveState {
    LiveState::new(GatewayPortalUpstream::offline().shared_client())
}

#[test]
fn reusing_the_finished_part_gives_the_whole_chat() {
    let mut chat = Chat::new();
    chat.check(NOW, "start");
    for (i, frame) in turns().iter().enumerate() {
        let step = format!("{i}: {}", frame["type"]);
        chat.client.tabs[0].chat.receive(frame);
        chat.check(NOW, &step);
    }
    // An old row that changes is projected again, and so is every age a minute later.
    chat.client.tabs[0].chat.rows[0].text = "Do that".into();
    chat.client.tabs[0].chat.timeline_revision += 1;
    chat.check(NOW, "edit");
    chat.client.tabs[0].chat.push("user", "Next".into());
    chat.client.tabs[0].chat.timeline_revision += 1;
    chat.check(NOW + 61, "a minute later");
    // So is the whole chat when a setting changes how a row looks.
    chat.client.display_timestamps = true;
    chat.check(NOW + 61, "setting");
    chat.client.show_tool_activity = false;
    chat.check(NOW + 61, "activity off");
}

#[test]
fn renderfast_single_assistant_keeps_the_finished_reply_index() {
    let mut copies = Vec::new();
    for n in [30, 500, 5_000] {
        let mut chat = Chat::new();
        let c = &mut chat.client.tabs[0].chat;
        for i in 1..n {
            let role = if i % 2 == 0 { "assistant" } else { "user" };
            c.push(role, format!("Saved {i}"));
        }
        for row in &mut c.rows {
            row.durable_id = Some(row.key + 1_000_000);
        }
        c.receive(&event("message.start", json!({})));
        c.receive(&event("message.delta", json!({"text": "Writing"})));
        chat.check(NOW, "warm");
        let prefix = &chat.live.project_cache.finished.durable;
        assert_eq!(prefix.len(), n);
        let bytes: usize = prefix.values().map(String::len).sum();
        for text in [" one", " two", " three"] {
            let c = &mut chat.client.tabs[0].chat;
            c.receive(&event("message.delta", json!({"text": text})));
            let before = work::so_far();
            chat.project(NOW);
            let after = work::so_far();
            let copied = after.reply_targets_copied - before.reply_targets_copied;
            let rows = after.rows_projected - before.rows_projected;
            eprintln!("reply n={n} prefix_bytes={bytes} rows={rows} copies={copied}");
            copies.push(copied);
            assert_eq!(rows, 1);
            assert!(
                chat.ws
                    .transcript
                    .messages
                    .last()
                    .unwrap()
                    .content
                    .ends_with(text)
            );
            assert_eq!(chat.live.project_cache.finished.durable.len(), n);
            chat.assert_fresh(NOW, text);
        }
    }
    assert_eq!(copies, [0; 9]);
}

/// A transient tail must not enter the finished index. As it settles, quotes must still
/// resolve first-wins against both the finished rows and earlier rows in the same tail.
#[test]
fn renderfast_quotes_keep_the_full_lookup_across_cuts() {
    use wings_protocol::core::{ReplyTo, ReplyToAuthor, Tab};
    let mut chat = Chat::new();
    let c = &mut chat.client.tabs[0].chat;
    c.rows[0].durable_id = Some(101);
    let a = c.push("assistant", "Answer".into());
    c.rows[a].streaming = true;
    c.rows[a].durable_id = Some(102);
    c.busy = true;
    chat.check(NOW, "stream");
    assert!(!chat.live.project_cache.finished.durable.contains_key(&102));
    let c = &mut chat.client.tabs[0].chat;
    let stale = format!("row-{}", c.rows[0].key);
    for target in [101, 102, 999, 101] {
        let i = c.push("user", "Quote".into());
        c.rows[i].reply_to = Some(ReplyTo {
            author: ReplyToAuthor::User,
            excerpt: "Excerpt".into(),
            row_id: Some(target),
            message_id: Some(stale.clone()),
        });
        c.rows[i].durable_id = Some(101);
    }
    let before = work::so_far();
    chat.project(NOW);
    assert_eq!(
        work::so_far().reply_targets_copied - before.reply_targets_copied,
        1
    );
    chat.assert_fresh(NOW, "mixed tail");
    let raw = crate::live_project_rows::project_rows(chat.client.tabs[0].rows(), NOW);
    let got = &chat.ws.transcript.messages;
    for (shown, expected) in got.iter().zip(&raw).skip(2) {
        assert_eq!(shown.reply_to, expected.reply_to);
    }
    assert_eq!(got[2].reply_to.as_ref().unwrap().message_id, got[0].id);
    assert_eq!(got[3].reply_to.as_ref().unwrap().message_id, got[1].id);
    assert!(got[4].reply_to.as_ref().unwrap().unavailable);
    assert_eq!(got[5].reply_to.as_ref().unwrap().message_id, got[0].id);
    let c = &mut chat.client.tabs[0].chat;
    c.rows[1].streaming = false;
    c.busy = false;
    c.timeline_revision += 1;
    chat.check(NOW, "settled");
    let c = &mut chat.client.tabs[0].chat;
    c.rows.truncate(3);
    c.timeline_revision += 1;
    chat.check(NOW, "rewind");
    assert_eq!(
        chat.ws.transcript.messages[2]
            .reply_to
            .as_ref()
            .unwrap()
            .message_id,
        stale
    );
    let mut other = Tab::new(123);
    other.profile = "other".into();
    other.chat.stored = "s1".into();
    other.chat.push("user", "Different".into());
    other.chat.rows[0].durable_id = Some(101);
    chat.client.tabs.push(other);
    chat.client.selected = 1;
    chat.check(NOW, "other tab");
    chat.client.selected = 0;
    chat.check(NOW, "return");
}

/// A token projects the row it changed, whatever the length of the chat.
#[test]
fn a_token_projects_one_row() {
    let mut chat = Chat::new();
    for _ in 0..200 {
        let tab = &mut chat.client.tabs[0].chat;
        tab.push("user", "Do it".into());
        tab.push("assistant", "Done".into());
    }
    chat.client.tabs[0].chat.push("user", "Write".into());
    for text in ["one ", "two "] {
        let delta = event("message.delta", json!({ "text": text }));
        chat.client.tabs[0].chat.receive(&delta);
        chat.project(NOW);
    }
    let before = work::so_far();
    let shown = chat.ws.transcript.messages.revision();
    let delta = event("message.delta", json!({"text": "three"}));
    chat.client.tabs[0].chat.receive(&delta);
    chat.project(NOW);
    assert_eq!(work::so_far().rows_projected - before.rows_projected, 1);
    // Every other row is known to be as it was, so the view keeps what it worked out for them.
    let messages = &chat.ws.transcript.messages;
    assert_eq!(messages.changed_since(shown), Some(messages.len() - 1));
    let last = chat
        .ws
        .transcript
        .messages
        .last()
        .map(|m| m.content.as_str());
    assert_eq!(last, Some("one two three"));
}

/// Rows the user opened stay open, in the finished part and in the running turn.
#[test]
fn opened_rows_stay_open_while_the_reply_grows() {
    let mut chat = Chat::new();
    for frame in turns().iter().take(9) {
        chat.client.tabs[0].chat.receive(frame);
    }
    chat.project(NOW);
    for msg in &mut chat.ws.transcript.messages {
        msg.reasoning_expanded = true;
        for tool in &mut msg.tool_calls {
            tool.expanded = true;
        }
    }
    let open = |ws: &LoadedWorkspace| {
        let messages = ws.transcript.messages.iter();
        messages.filter(|m| m.reasoning_expanded).count()
    };
    let was = open(&chat.ws);
    for frame in turns().iter().skip(9).take(4) {
        chat.client.tabs[0].chat.receive(frame);
        chat.project(NOW);
    }
    assert_eq!(open(&chat.ws), was);
    assert!(chat.ws.transcript.messages.len() > was);
    let tools = chat
        .ws
        .transcript
        .messages
        .iter()
        .flat_map(|m| &m.tool_calls);
    assert_eq!(tools.filter(|t| t.expanded).count(), 1);
}

/// A picture made earlier in the turn is not repeated by text that is projected later.
#[test]
fn a_reply_written_after_its_picture_does_not_repeat_it() {
    let mut chat = Chat::new();
    let call = |payload: Value, kind: &str| {
        let mut all = json!({"tool_id": "p", "tool_call_id": "p", "name": "image_generate"});
        all.as_object_mut()
            .unwrap()
            .extend(payload.as_object().unwrap().clone());
        event(kind, all)
    };
    let made = json!({"result": {"success": true, "image": "/tmp/cat.png"}});
    let frames = [
        event("message.start", json!({"turn_id": "a"})),
        event("message.delta", json!({"text": "One moment."})),
        call(json!({"args": {"prompt": "a cat"}}), "tool.start"),
        call(made, "tool.complete"),
        event(
            "message.delta",
            json!({"text": "Here: ![a cat](/tmp/cat.png)"}),
        ),
        event("message.delta", json!({"text": " and more"})),
    ];
    for (i, frame) in frames.iter().enumerate() {
        chat.client.tabs[0].chat.receive(frame);
        chat.check(NOW, &format!("frame {i}"));
    }
    assert!(
        chat.live.project_cache.finished.messages > 1,
        "the picture is finished"
    );
    let last = chat.ws.transcript.messages.last().unwrap();
    assert_eq!(last.content.trim(), "Here:  and more");
}

/// What the server says about finished rows reaches them while a reply is written.
#[test]
fn a_running_reply_keeps_the_marks_of_older_messages_right() {
    use wings_protocol::core::SessionExtras;
    let mut chat = Chat::new();
    {
        let rows = &mut chat.client.tabs[0].chat;
        rows.push("assistant", "Half".into());
        rows.rows[1].interrupted = true;
        rows.push("user", "Again".into());
    }
    let word = |chat: &mut Chat, step: &str| {
        let delta = event("message.delta", json!({ "text": "word " }));
        chat.client.tabs[0].chat.receive(&delta);
        chat.check(NOW, step);
    };
    word(&mut chat, "first");
    word(&mut chat, "second");
    let messages = &chat.ws.transcript.messages;
    assert!(messages[1].facts.interrupted && messages[0].facts.rewindable);
    // An older prompt can no longer be cut out, and the chat turns out to be a branch.
    chat.client.tabs[0].chat.rows[0].archived = true;
    word(&mut chat, "archived");
    assert!(!chat.ws.transcript.messages[0].facts.rewindable);
    let rows = &mut chat.client.tabs[0].chat.rows;
    for (row, at) in rows.iter_mut().zip([100, 200, 300, 301]) {
        (row.created_at, row.created_at_ms) = (Some(at), Some(at * 1_000));
    }
    let extras = SessionExtras {
        parent_session_id: Some("s0".into()),
        created_at: 250.0,
        ..SessionExtras::default()
    };
    chat.client.session_extras.insert("s1".into(), extras);
    word(&mut chat, "branch");
    let marked = |chat: &Chat| {
        let forks = chat.ws.transcript.messages.iter().map(|m| m.fork.is_some());
        forks.collect::<Vec<_>>()
    };
    assert_eq!(marked(&chat), [false, true, false, false]);
    chat.client.session_extras.clear();
    word(&mut chat, "no branch");
    assert!(!marked(&chat).contains(&true));
}

#[test]
fn older_rows_and_replaced_saved_copy_refresh_changed_rows() {
    let mut chat = Chat::new();
    chat.client.tabs[0].chat.push("assistant", "Reply 1".into());
    chat.client.tabs[0].chat.push("user", "Prompt 2".into());
    chat.client.tabs[0].chat.push("assistant", "Reply 2".into());
    chat.check(NOW, "initial");
    let rev0 = chat.ws.transcript.messages.revision();

    // Older rows prepended above: finished projection refreshes and bumps revision for cached pane.
    let mut old_chat = wings_protocol::core::Chat::default();
    old_chat.push("user", "Old prompt".into());
    old_chat.push("assistant", "Old reply".into());
    let older = old_chat.rows;
    let total = older.len() + chat.client.tabs[0].chat.rows.len();
    chat.client.tabs[0].chat.rows.splice(..0, older);
    chat.client.tabs[0].chat.timeline_revision += 1;
    chat.check(NOW, "older prepended");
    assert_eq!(chat.ws.transcript.messages.len(), total);
    let rev1 = chat.ws.transcript.messages.revision();
    assert_ne!(rev1, rev0, "prepending older rows must bump revision");

    // Replacing a saved copy where only one row changed updates that row and bumps revision.
    let mut fresh = chat.client.tabs[0].chat.rows.clone();
    fresh[total - 2].text = "Prompt 2 edited".into();
    chat.client.tabs[0].chat.rows = fresh;
    chat.client.tabs[0].chat.timeline_revision += 1;
    chat.check(NOW, "saved copy replaced");
    assert_eq!(
        chat.ws.transcript.messages[total - 2].content,
        "Prompt 2 edited"
    );
    assert_ne!(chat.ws.transcript.messages.revision(), rev1);
}

/// A saved scheduled job in an already-finished turn stays attached to its reply's last words
/// while a later turn streams and reuses the finished prefix.
#[test]
fn a_saved_job_in_a_finished_turn_survives_streaming() {
    let mut chat = Chat::new();
    let saved =
        json!({"success": true, "name": "Rent", "saved_without_card": {"job_id": "abc123"}});
    {
        let c = &mut chat.client.tabs[0].chat;
        c.receive(&event("message.start", json!({"turn_id": "t0"})));
        c.receive(&event(
            "tool.start",
            json!({"tool_id": "c1", "tool_call_id": "c1", "name": "cronjob"}),
        ));
        c.receive(&event(
            "tool.complete",
            json!({"tool_id": "c1", "tool_call_id": "c1", "name": "cronjob", "result": saved}),
        ));
        c.receive(&event("message.delta", json!({"text": "Scheduled."})));
        c.receive(&event(
            "message.complete",
            json!({"text": "", "status": "completed"}),
        ));
        c.push("user", "Next question".into());
        c.receive(&event("message.start", json!({"turn_id": "t1"})));
    }
    for text in ["Working ", "on it"] {
        chat.client.tabs[0]
            .chat
            .receive(&event("message.delta", json!({"text": text})));
        chat.check(NOW, text);
    }
    let reply = chat
        .ws
        .transcript
        .messages
        .iter()
        .find(|m| m.content == "Scheduled.")
        .expect("finished reply");
    assert_eq!(reply.saved_jobs.len(), 1);
    assert_eq!(reply.saved_jobs[0].id, "abc123");
}
